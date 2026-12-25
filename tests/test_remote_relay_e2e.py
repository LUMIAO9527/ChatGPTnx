"""Opt-in Chromium + Node 22 + desktop loopback. No system trust changes."""
import base64
import datetime
import hashlib
import hmac
import secrets
import http.client
import ipaddress
import os
from pathlib import Path
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
WINDOWSTERMINAL = r'C:\Program Files\WindowsApps\Microsoft.WindowsTerminal\WindowsTerminal.exe'
sys.path.insert(0,str(ROOT/'tools'))
from build_mobile_harness import Demo
from nx.remote import Remote
from nx.remote_assets import FILES
from nx.remote_relay import connect


def port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0))
        return sock.getsockname()[1]


def cert(folder):
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization as ser
    from cryptography.hazmat.primitives.asymmetric import ec
    key = ec.generate_private_key(ec.SECP256R1())
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME,'localhost')])
    crt = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
           .serial_number(x509.random_serial_number()).not_valid_before(now-datetime.timedelta(minutes=1))
           .not_valid_after(now+datetime.timedelta(hours=1))
           .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address('127.0.0.1'))]),False)
           .sign(key,hashes.SHA256()))
    (folder/'cert').write_bytes(crt.public_bytes(ser.Encoding.PEM))
    (folder/'key').write_bytes(key.private_bytes(ser.Encoding.PEM,ser.PrivateFormat.PKCS8,ser.NoEncryption()))
    spki = key.public_key().public_bytes(ser.Encoding.DER,ser.PublicFormat.SubjectPublicKeyInfo)
    return base64.b64encode(hashlib.sha256(spki).digest()).decode()


def wait(fn):
    for _ in range(200):
        if result:=fn():
            return result
        time.sleep(.05)
    raise AssertionError('loopback timeout')


@unittest.skipUnless(os.getenv('NX_RELAY_E2E'),'requires Node 22, npm ci and NX_BROWSER')
class Loopback(unittest.TestCase):
    def paired(self):
        from playwright.sync_api import sync_playwright
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        pin = cert(root)
        tls = ssl.create_default_context(cafile=str(root/'cert'))
        self.enterContext(patch('nx.remote_relay.connect',lambda *a,**kw:connect(*a,ssl=tls,**kw)))
        public = root/'public'
        public.mkdir()
        for name in FILES:
            shutil.copy(ROOT/'src/ui'/('' if name=='tokens.css' else 'remote-mobile')/name,public)
        backend,front = port(),port()
        self.enterContext(patch('nx.remote_relay.public_socket',
                                side_effect=lambda _:socket.create_connection(('127.0.0.1',front),4)))
        origin = f'https://127.0.0.1:{front}'
        r = Remote(SimpleNamespace(data=root,resources=public))
        self.addCleanup(r.close)
        r.enabled = True
        r.bridge = Mock()
        r.bridge.switch.return_value = dict(ok=True)
        r.bridge.status.return_value = Demo.status(SimpleNamespace(now=int(time.time())))
        state = r.request('configure-relay',dict(relay_url=origin))
        self.assertFalse(state['error'])
        (root/'hosts.json').write_text(state['registration'])
        # Isolated TLS terminator. Pin only this ephemeral certificate in Chromium.
        script = """
        const tls=require('node:tls'),net=require('node:net'),fs=require('node:fs');
        tls.createServer({key:fs.readFileSync('key'),cert:fs.readFileSync('cert')},a=>{
          const b=net.connect(+process.env.NX_PORT,'127.0.0.1');
          a.on('error',()=>b.destroy());b.on('error',()=>a.destroy());
          a.on('close',()=>b.destroy());b.on('close',()=>a.destroy());
          a.pipe(b).pipe(a)
        }).listen(+process.env.FRONT,'127.0.0.1');
        import(process.env.SERVER)
        """
        server = Path(os.getenv('NX_SERVER',ROOT/'tools/nx-relay/server.mjs')).resolve()
        turn_key = secrets.token_hex(32)
        proc = subprocess.Popen(['node','-e',script],cwd=root,env=dict(os.environ,SERVER=server.as_uri(), NX_TURN_SECRET=turn_key,
                                NX_PORT=str(backend),NX_ORIGIN=origin,FRONT=str(front),NX_PUBLIC=str(public),
                                NX_HOSTS=str(root/'hosts.json')))
        self.addCleanup(proc.wait)
        self.addCleanup(proc.terminate)
        def get(path,headers=None):
            c = http.client.HTTPSConnection('127.0.0.1',front,context=tls,timeout=2)
            try:
                c.request('GET',path,headers=headers or {})
                return c.getresponse().status
            except OSError:
                return None
            finally:
                c.close()
        wait(lambda:get('/healthz')==200)
        self.assertEqual(get('/'),200)
        r.request('pair',dict(mode='relay'))
        card = wait(lambda:r.request()['pair'])
        base = card['url'].split('#')[0][len(origin):]
        self.assertEqual(get(base),200)
        version = hashlib.sha256(b''.join((public/n).read_bytes() for n in sorted(FILES))).hexdigest()[:12]
        self.assertEqual(get(base+'surface.js?v='+version),200)
        for asset in ('app.js','mobile.css'):
            self.assertEqual(get(base+asset+'?v=stale'),409)
            self.assertEqual(get(base+asset),409)
        self.assertEqual(get(base,{'Sec-Fetch-Site':'cross-site'}),403)
        self.assertEqual(get(base,{'Origin':'https://other.example.com'}),403)
        self.assertEqual(get(base+'?query'),403)
        self.assertEqual(get(base+'v2/session'),403)
        self.assertEqual(get(base+'v2/session',{'X-Forwarded-For':'127.0.0.1'}),403)
        pw = self.enterContext(sync_playwright())
        browser = pw.chromium.launch(executable_path=os.environ['NX_BROWSER'],args=[
            '--ignore-certificate-errors-spki-list='+pin,'--no-proxy-server'])
        self.addCleanup(browser.close)
        page = browser.new_page()
        page.set_default_timeout(10000)
        page.goto(card['url'])
        pending = wait(lambda:r.request()['pending'])
        self.assertFalse(r.auth.sessions)
        r.request('allow',dict(id=pending[0]['id'],write=True))
        page.wait_for_selector('#home .dot.ok')
        self.assertFalse(page.evaluate('location.hash'))
        # Opening the panel fetches a fresh status and replaces the cards.
        # Wait for that render before clicking the synthetic account.
        old_card = page.wait_for_selector('#panel .btn-sw',state='attached')
        page.click('#home')
        page.wait_for_function('card=>!card.isConnected',arg=old_card)
        page.locator('#panel .btn-sw').first.click()
        r.bridge.switch.assert_not_called()
        page.click('#panel .btn-cfm-ok:visible')
        page.wait_for_selector('text=已受理切换')
        r.bridge.switch.assert_called_once()
        page.locator('#accountSheet [data-close]').click()
        cookie, = page.context.cookies()
        self.assertTrue(cookie['secure'] and cookie['httpOnly'] and cookie['sameSite']=='Strict')
        self.assertEqual(cookie['path'],'/')
        self.assertEqual(get(base,{'Cookie':(cookie['name']+'='+cookie['value']+'; ')*2}),403)
        session, = r.auth.sessions.values()
        control = session['channels']['/v2/control']
        wait(lambda:control.rx>=2)
        desktop,phone = control.link.turn(session['slot'])
        self.assertEqual((len(desktop),len(phone)),(1,1))
        self.assertNotEqual(desktop[0]['username'],phone[0]['username'])
        for server in (desktop[0],phone[0]):
            username = server['username']
            self.assertAlmostEqual(int(username.split(':')[0]),time.time()+600,delta=5)
            mac = hmac.digest(turn_key.encode(),username.encode(),'sha1')
            self.assertTrue(hmac.compare_digest(server['credential'],base64.b64encode(mac).decode()))
            self.assertIn('turn:127.0.0.1:3478?transport=tcp',server['urls'])
        self.assertTrue(r.request()['devices'][0]['live'])
        return r,page,session,control,get,origin

    def test_saved_slot_reopens_and_revocation_forgets_it(self):
        remote,page,session,control,_,origin = self.paired()
        path = page.evaluate('location.pathname')
        key_name = 'nx-key:' + origin + path
        self.assertEqual(page.evaluate('localStorage.getItem("nx-last-slot")'), path)
        self.assertEqual(len(page.evaluate('key => localStorage.getItem(key)', key_name)), 43)
        for entry in ('/', '/saved-entry', '/h/old-saved-path'):
            page.goto(origin+entry)
            page.wait_for_url(origin+path)
            page.wait_for_selector('#home .dot.ok')

        remote.request('revoke', {'deviceId':session['device']})
        page.wait_for_selector('#bootState:text("授权过期或撤销")')
        self.assertIsNone(page.evaluate('key => localStorage.getItem(key)', key_name))
        self.assertIsNone(page.evaluate('localStorage.getItem("nx-last-slot")'))
        page.goto(origin+'/')
        page.get_by_text('等待配对').wait_for()
        self.assertEqual(page.url,origin+'/')
        # A stale link must not trap the user in a full-page refresh loop.
        stale = origin + '/h/' + 'A'*22 + '/' + 'A'*22 + '/'
        self.assertEqual(page.goto(stale).status, 503)
        page.get_by_text('等待配对').wait_for()
        self.assertFalse(page.locator('meta[http-equiv=refresh]').count())
        page.evaluate('window.sameDocument = true')
        page.get_by_role('button',name='重试').click()
        page.get_by_text('等待配对').wait_for()
        self.assertTrue(page.evaluate('window.sameDocument'))
        self.assertEqual(page.url,stale)
        self.assertTrue(page.get_by_role('button',name='重试').is_enabled())

    def assert_canvas_cleared(self,page):
        page.wait_for_selector('#plane canvas',state='hidden')
        self.assertFalse(page.eval_on_selector('#plane canvas',"""c=>
            c.getContext('2d').getImageData(0,0,c.width,c.height).data.some(Boolean)"""))

    def test_approved_phone_survives_network_loss(self):
        r,page,session,control,get,origin = self.paired()
        r.supported = True
        from nx import remote_windows as windows
        from nx.remote_control import State
        from nx.remote_picker import Follow
        # A missing encoder must return to the JPEG-only capture fixture.
        self.enterContext(patch('nx.remote_wss_video.encoder',side_effect=OSError))
        # Use a real Grant: a bare Mock invents follow and seq before negotiation.
        # Keep the native window, geometry and input boundaries synthetic.
        item = (11,1,4242,0,'Terminal',WINDOWSTERMINAL)
        bounds = ((),(0,0,400,300))
        gui = SimpleNamespace(GetForegroundWindow=lambda:item[0],IsWindowEnabled=lambda _:True,
                              IsWindowVisible=lambda _:True)
        api = Mock(wraps=windows.u,SetPropW=lambda *_:1,GetPropW=lambda *_:1,RemovePropW=lambda *_:1)
        self.enterContext(patch.multiple(windows,gui=gui,u=api,unlocked=lambda:None,
                           identity=lambda *a,**kw:item,geometry=lambda *_:bounds,focused_sensitive=lambda _:False))
        grant = windows.Grant(session['device'],'fixture',item,True,time.monotonic()+60)
        self.enterContext(patch('nx.remote_stream.observe'))
        self.enterContext(patch('nx.remote_stream.inputs.check'))
        self.enterContext(patch('nx.remote_stream.catalogue',return_value={'fixture':grant.item}))
        self.enterContext(patch('nx.remote_stream.inputs.acquire'))
        self.enterContext(patch('nx.remote_stream.inputs.check'))
        self.enterContext(patch('nx.remote_stream.Grant',return_value=grant))
        from PIL import Image
        from contextlib import nullcontext
        frame = lambda:(Image.new('RGB',(400,300),'navy'),1)
        with patch('nx.remote_stream.geometry',return_value=bounds), patch(
                'nx.remote_stream.capture',return_value=nullcontext(frame)):
            page.click('#pick')
            page.click('#refresh')
            page.wait_for_selector('#choices [data-target=fixture]')
            self.assertNotIn('正在读取', page.inner_text('#screen'))
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#plane canvas')
            wait(lambda:grant.stream and grant.stream.rx>=2)
            wait(lambda:grant.lease is not None)
            self.assertIsInstance(grant.follow,Follow)
            self.assertIs(r.grant,grant)
            first = grant.lease
            grant.authority.physical([('key',True)])
            page.wait_for_selector('#keyboard:disabled')
            self.assertIsNone(grant.lease)
            self.assertFalse(page.is_visible('#authority'))
            grant.authority.physical([('key',False)])
            wait(lambda:grant.lease and grant.lease != first)
            page.wait_for_selector('#keyboard:enabled')
            self.assertIs(r.grant,grant)
            old = r.routes['relay'].link
            old.ws.close()
            wait(lambda:r.grant is None)
            # stop_window clears r.grant just before closing the old authority.
            with r.lock:
                self.assertIsNone(grant.lease)
                self.assertEqual(grant.authority.state,State.TERMINATED)
            self.assertIs(next(iter(r.auth.sessions.values())),session)
            wait(lambda:session['channels'].get('/v2/control') not in (None,control))
            page.wait_for_selector('#home .dot.ok')
            self.assertIsNone(r.grant)
            self.assertIsNot(r.routes['relay'].link,old)
            self.assert_canvas_cleared(page)
            r.bridge.switch.assert_called_once()
        r.request('toggle')
        wait(lambda:get(session['slot'].base[len(origin):])==503)
        # Pausing closes the tunnel but keeps the pairing: resuming must not
        # cost the phone another scan.
        self.assertTrue(r.auth.sessions)
        self.assertFalse(r.routes)
        r.request('toggle')
        r.resume_relay()
        wait(lambda:r.routes.get('relay') and r.routes['relay'].link and r.routes['relay'].link.bound)
        wait(lambda:get(session['slot'].base[len(origin):])==200)
        page.reload()
        page.wait_for_selector('#home .dot.ok')
        self.assertIs(next(iter(r.auth.sessions.values())),session)
        self.assertIsNone(r.grant)

    @unittest.skipUnless(os.getenv('NX_WSS_E2E'),'requires WGC + Quick Sync on a desktop')
    def test_encrypted_video_and_decoder_fallback(self):
        from nx.remote_windows import identity
        from nx.remote_relay import Task
        import json
        r,page,session,control,_,_ = self.paired()
        root = Path(os.environ['NX_BUILD_ROOT'])/'resources'
        r.paths.resources = root
        page.evaluate('window.RTCPeerConnection=undefined')
        # Keep the real TLS relay and slot encryption, but never inject OS input.
        r.supported = True
        child = subprocess.Popen([sys.executable,'-B',str(ROOT/'tests/remote_wss_fixture.py')],
                                 stdout=subprocess.PIPE,stdin=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW)
        self.addCleanup(child.stdout.close)
        self.addCleanup(child.wait,timeout=5)
        self.addCleanup(child.stdin.close)
        hwnd = int(child.stdout.readline())
        item = identity(hwnd)
        self.enterContext(patch('nx.remote_stream.observe'))
        self.enterContext(patch('nx.remote_stream.catalogue',return_value={'synthetic':item}))
        self.enterContext(patch('nx.remote_stream.inputs.acquire'))
        self.enterContext(patch('nx.remote_stream.inputs.check'))
        received = []
        def execute(grant,msg):
            received.append(time.time_ns()/1e6)
            grant.seq = msg['seq']
            return True
        self.enterContext(patch('nx.remote_stream.inputs.execute',execute))
        rows = []
        send = Task.send
        def count(task,data):
            if task.request.path=='/v2/frames':
                meta = json.loads(data[4:4+int.from_bytes(data[:4],'big')])
                rows.append((time.monotonic(),meta.get('video'),len(data)+16,meta.get('encodeUs')))
            return send(task,data)
        self.enterContext(patch.object(Task,'send',count))
        page.evaluate("""()=>{
            window.draws=[];window.jpeg=[];
            const draw=CanvasRenderingContext2D.prototype.drawImage;
            CanvasRenderingContext2D.prototype.drawImage=function(source,...args){
                const value=draw.call(this,source,...args);
                if(this.canvas.closest('#plane'))(source instanceof VideoFrame?draws:jpeg).push(performance.now());
                return value;
            };
        }""")
        page.click('#pick')
        page.click('#refresh')
        page.wait_for_selector('#choices [data-target=synthetic]',state='attached')
        page.evaluate('window.begin=performance.now()')
        page.click('#choices [data-target=synthetic]')
        page.wait_for_selector('#keyboard:enabled',state='attached')
        wait(lambda:len(rows)>4)
        self.assertIn('annexb-v1',[r[1] for r in rows])
        wait(lambda:page.evaluate('draws.length>=120'))
        self.assertTrue(r.grant.overlay)
        page.wait_for_selector('#pointer',state='visible')
        self.assertIs(session['channels']['/v2/control'],control)
        self.assertIsNotNone(r.grant.lease)
        page.evaluate('''()=>{
            window.touchAt=null;
            document.querySelector('#pad').addEventListener('pointerup',()=>window.touchAt=performance.timeOrigin+performance.now(),{once:true,capture:true});
        }''')
        page.click('#pad')
        wait(lambda:received)
        print('loopback pointerup to stub input ms',round(received[0]-page.evaluate('touchAt'),1))
        draws,jpegs,start = page.evaluate('[draws,jpeg,begin]')
        video = [row for row in rows if row[1]]
        self.assertTrue(jpegs and jpegs[0]<draws[0])
        self.assertTrue(all(row[2]<=262144 for row in video))
        fps = (len(draws)-11)*1000/(draws[-1]-draws[10])
        rate = sum(row[2] for row in video[:-1])*8/(video[-1][0]-video[0][0])/1e6
        print('WSS synthetic draws',len(draws),'first JPEG/H264 ms',round(jpegs[0]-start,1),
              round(draws[0]-start,1),'fps',round(fps,2),'encrypted Mbps',round(rate,3))
        self.assertLess(rate,1.55)
        self.assertGreater(fps,14)
        # A new grant must resume H.264 after the old canvas is wiped.
        page.click('#control:visible,#end:visible')
        self.assert_canvas_cleared(page)
        before = page.evaluate('draws.length')
        page.click('#choices [data-target=synthetic]')
        page.wait_for_selector('#keyboard:enabled',state='attached')
        wait(lambda:page.evaluate('draws.length')>before)
        # Decoder failure must not close either channel or lose the existing lease.
        grant = r.grant
        lease,ws = grant.lease,grant.stream
        page.evaluate("""()=>{
            window.failAt=performance.now();
            window.before=jpeg.length;
            VideoDecoder.prototype.decode=()=>{throw Error('fixture')};
        }""")
        wait(lambda:page.evaluate('jpeg.length>=before+3'))
        print('fallback ms',page.evaluate('Math.round(jpeg[before]-failAt)'))
        self.assertIs(r.grant,grant)
        self.assertEqual(grant.lease,lease)
        self.assertIs(grant.stream,ws)
        self.assertIsNone(rows[-1][1])
        self.assertTrue(page.is_visible('#pointer'))
        r.request('revoke',dict(deviceId=session['device']))
        wait(lambda:r.grant is None)
        page.wait_for_selector('#link.live',state='detached')
        self.assert_canvas_cleared(page)

@unittest.skipUnless(os.getenv('NX_RUST_RESTART_TEST'), 'requires Rust debug and release mobile_relay_e2e binaries')
class RustRestart(unittest.TestCase):
    def test_restart(self):
        """Chrome keeps the same profile across Rust host exits and Node restarts."""
        from playwright.sync_api import sync_playwright
        evidence_path = os.getenv('NX_RUST_RESTART_EVIDENCE')
        evidence = Path(evidence_path) if evidence_path else None
        if evidence is not None:
            evidence.mkdir(parents=True, exist_ok=True)
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root/'fixture-only').touch()
        pin = cert(root)
        public = root/'public'
        public.mkdir()
        for name in FILES:
            src = ROOT/'src/ui'/('' if name=='tokens.css' else 'remote-mobile')/name
            (public/name).write_bytes(src.read_bytes().replace(b'\r\n',b'\n'))
        def enc(b):
            return base64.urlsafe_b64encode(b).decode().rstrip('=')
        host = enc(bytes([11])*16)
        (root/'hosts.json').write_text('{"'+host+'":"'+enc(hashlib.sha256(bytes([22])*32).digest())+'"}')
        backend,front = port(),port()
        origin = f'https://127.0.0.1:{front}'
        script = """
        const tls=require('node:tls'),net=require('node:net'),fs=require('node:fs');
        const front=tls.createServer({key:fs.readFileSync('key'),cert:fs.readFileSync('cert')},a=>{
          const b=net.connect(+process.env.NX_PORT,'127.0.0.1');
          a.on('error',()=>b.destroy());b.on('error',()=>a.destroy());
          a.on('close',()=>b.destroy());b.on('close',()=>a.destroy());
          a.pipe(b).pipe(a)
        }).listen(+process.env.FRONT,'127.0.0.1',()=>{
          const {address,port}=front.address();
          console.log('TLS fixture listening on',address,'port',port);
        });
        import(process.env.SERVER)
        """
        def stop(child):
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=8)
            if child.stdout:
                child.stdout.close()
        def relay():
            child = subprocess.Popen(['node','-e',script],cwd=root,env=dict(os.environ,
                SERVER=(ROOT/'tools/nx-relay/server.mjs').as_uri(),NX_PORT=str(backend),NX_BIND='127.0.0.1',
                FRONT=str(front),NX_ORIGIN=origin,NX_PUBLIC=str(public),NX_HOSTS=str(root/'hosts.json')))
            self.addCleanup(stop,child)
            def healthy():
                c=http.client.HTTPConnection('127.0.0.1',backend,timeout=1)
                try:
                    c.request('GET','/healthz')
                    return c.getresponse().status==200
                except OSError:
                    return False
                finally:
                    c.close()
            wait(healthy)
            return child
        exe = root/'fixture.exe'
        def install(profile):
            path=Path(os.environ['CARGO_TARGET_DIR'])/profile
            binary,=path.rglob('mobile_relay_e2e-*.exe')
            shutil.copyfile(binary,root/'next.exe')
            os.replace(root/'next.exe',exe)
        def start(fresh=False):
            child=subprocess.Popen([exe,'--ignored','--exact','relay::browser_restart_host','--nocapture'],
                cwd=root,env=dict(os.environ,NX_FIXTURE_ROOT=str(root),NX_FIXTURE_ADDR=f'127.0.0.1:{backend}',
                NX_FIXTURE_TLS=str(front),NX_FIXTURE_FRESH=str(int(fresh))),stdout=subprocess.PIPE,text=True)
            self.addCleanup(stop,child)
            return child
        node=relay()
        install('debug')
        child=start(True)
        ticket=next(line.split()[-1] for line in child.stdout if 'fixture-ticket ' in line)
        engine=self.enterContext(sync_playwright())
        browser=engine.chromium.launch(executable_path=os.environ['NX_BROWSER'],
            args=['--ignore-certificate-errors-spki-list='+pin,'--no-proxy-server'])
        self.addCleanup(browser.close)
        page=browser.new_page(viewport={'width':390,'height':750})
        page.set_default_timeout(18000)
        pairs=[]
        page.on('request',lambda req:pairs.append(True) if req.url.endswith('/v2/pair') else None)
        page.goto(origin+'/h/'+host+'/'+enc(bytes([31])*16)+'/#pair='+ticket+'&k='+enc(bytes([42])*32))
        def live():
            page.wait_for_selector('#home .dot.ok')
            page.wait_for_timeout(500)
            self.assertTrue(page.locator('#home .dot.ok').is_visible())
        def offline():
            page.wait_for_selector('#home .dot.ok',state='detached')
        def capture(stage):
            if evidence is not None:
                page.screenshot(path=evidence / f'{stage}.png')
            print(f'{stage}: pairing requests={len(pairs)}', flush=True)
        live()
        initial=len(pairs)
        self.assertGreaterEqual(initial,2)
        capture('01-debug-paired')
        stop(child)
        offline()
        capture('02-host-stopped')
        child=start()
        live()
        self.assertEqual(len(pairs),initial)
        capture('03-host-reconnected')
        stop(node)
        offline()
        capture('04-relay-stopped')
        node=relay()
        live()
        self.assertEqual(len(pairs),initial)
        capture('05-relay-reconnected')
        stop(child)
        offline()
        page.reload()
        page.wait_for_selector('body[data-mode=waiting]')
        page.get_by_role('heading',name='正在等待电脑上线').wait_for()
        capture('06-offline-reload')
        install('release')
        child=start()
        live()
        self.assertEqual(len(pairs),initial)
        self.assertIsNone(child.poll())
        capture('07-release-reconnected')
