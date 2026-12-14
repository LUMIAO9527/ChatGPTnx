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
    def test_approved_phone_survives_network_loss(self):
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
        self.assertEqual(get('/'),403)
        r.request('pair',dict(mode='relay'))
        card = wait(lambda:r.request()['pair'])
        base = card['url'].split('#')[0][len(origin):]
        self.assertEqual(get(base),200)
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
        self.assertFalse(page.evaluate('location.hash'))
        pending = wait(lambda:r.request()['pending'])
        self.assertFalse(r.auth.sessions)
        r.request('allow',dict(id=pending[0]['id'],write=True))
        page.wait_for_selector('#link.live')
        page.locator('#panel button.primary').first.click()
        page.wait_for_selector('text=已受理切换')
        r.bridge.switch.assert_called_once()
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
        r.supported = True
        from nx.remote_control import Authority
        grant = Mock(pause=0,authority=Authority(),wid='fixture',item=(11,1,4242,0,'Terminal',WINDOWSTERMINAL),lease=None,
                     stream=None,control=True,deadline=time.monotonic()+60,frames={},bounds=None)
        grant.close.side_effect = grant.authority.terminate
        self.enterContext(patch('nx.remote_stream.catalogue',return_value={'fixture':grant.item}))
        self.enterContext(patch('nx.remote_stream.inputs.acquire'))
        self.enterContext(patch('nx.remote_stream.inputs.check'))
        self.enterContext(patch('nx.remote_stream.Grant',return_value=grant))
        from PIL import Image
        from contextlib import nullcontext
        frame = lambda:(Image.new('RGB',(400,300),'navy'),1)
        with patch('nx.remote_stream.geometry',return_value=((),(0,0,400,300))), patch(
                'nx.remote_stream.capture',return_value=nullcontext(frame)):
            page.evaluate("document.querySelector('#view').click()")
            page.wait_for_selector('#windows option[value=fixture]',state='attached',timeout=1000)
            self.assertNotIn('正在读取', page.inner_text('#screen'))
            page.select_option('#windows','fixture')
            page.wait_for_selector('canvas')
            wait(lambda:grant.stream and grant.stream.rx>=2)
            old = r.routes['relay'].link
            old.ws.close()
            wait(lambda:r.grant is None)
            self.assertIs(next(iter(r.auth.sessions.values())),session)
            wait(lambda:session['channels'].get('/v2/control') not in (None,control))
            page.wait_for_selector('#link.live')
            self.assertIsNone(r.grant)
            self.assertIsNot(r.routes['relay'].link,old)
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
        page.wait_for_selector('#link.live')
