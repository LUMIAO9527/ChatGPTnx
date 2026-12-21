"""Opt-in Chromium + Node + a real desktop catalogue across a desktop restart.

Proves the shipped chain: real window enumeration -> relay -> phone list ->
phone-chosen window -> frames, and that a paired phone resumes from the same
address with no new scan after the desktop process is restarted.
"""
import base64
import datetime
import hashlib
import ipaddress
import json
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
from unittest import mock
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))

from nx.remote import Remote
from nx.remote_assets import FILES
from nx.remote_relay import connect
from nx.remote_windows import catalogue

CAPTURE = ROOT / '_wip/build/resources/nx_capture.dll'


def port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def cert(folder):
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization as ser
    from cryptography.hazmat.primitives.asymmetric import ec
    key = ec.generate_private_key(ec.SECP256R1())
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, 'localhost')])
    crt = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
           .serial_number(x509.random_serial_number()).not_valid_before(now - datetime.timedelta(minutes=1))
           .not_valid_after(now + datetime.timedelta(hours=1))
           .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address('127.0.0.1'))]), False)
           .sign(key, hashes.SHA256()))
    (folder / 'cert').write_bytes(crt.public_bytes(ser.Encoding.PEM))
    (folder / 'key').write_bytes(key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption()))
    spki = key.public_key().public_bytes(ser.Encoding.DER, ser.PublicFormat.SubjectPublicKeyInfo)
    return base64.b64encode(hashlib.sha256(spki).digest()).decode()


def wait(fn, seconds=25):
    for _ in range(int(seconds / 0.05)):
        if result := fn():
            return result
        time.sleep(.05)
    raise AssertionError('loopback timeout')


@unittest.skipUnless(os.getenv('NX_RELAY_E2E'), 'requires Node, NX_BROWSER and nx_capture.dll')
class Restart(unittest.TestCase):
    def machine(self, root, resources, bridge):
        remote = Remote(SimpleNamespace(data=root, resources=resources))
        remote.bridge = bridge
        bridge.status.return_value = dict(revision=1, accounts=[], current=None, nextId=None,
                                          switching={'active': False},
                                          resume=dict(enabled=False, available=False))
        bridge.switch.return_value = dict(ok=True)
        return remote

    @patch.dict(os.environ,NX_WSS_H264='0')  # This catalogue test stubs only JPEG capture.
    def test_real_windows_survive_a_desktop_restart_without_a_new_scan(self):
        if not CAPTURE.is_file():
            self.skipTest('nx_capture.dll has not been built')
        # Restrict the real Windows catalogue to our two disposable blank windows.
        import win32gui

        child = subprocess.Popen([sys.executable, '-c', """
import tkinter as tk
import ctypes
import win32gui
a=tk.Tk()
b=tk.Toplevel(a)
for i,w in enumerate((a,b)):
    w.title('NX Fixture '+str(i))
    w.geometry('400x300+'+str(420*i)+'+40')
a.update()
for w in (a,b):
    hwnd=win32gui.GetAncestor(w.winfo_id(),2)
    ctypes.windll.user32.SetClassLongPtrW(ctypes.c_void_p(hwnd),-14,ctypes.c_void_p(win32gui.LoadIcon(0,32512)))
print(a.winfo_id(), b.winfo_id(), flush=True)
a.mainloop()
"""], stdout=subprocess.PIPE, text=True)
        self.addCleanup(child.stdout.close)
        self.addCleanup(child.wait)
        self.addCleanup(child.terminate)
        handles = [win32gui.GetAncestor(int(x), 2) for x in child.stdout.readline().split()]
        self.assertEqual(len(handles), 2)
        def controlled(previous):
            return {k:v for k,v in catalogue(previous).items() if v[0] in handles}
        self.enterContext(patch('nx.remote_stream.catalogue', controlled))
        wait(lambda: len(controlled({}))==2)
        from playwright.sync_api import sync_playwright
        root = Path(self.enterContext(tempfile.TemporaryDirectory(ignore_cleanup_errors=True)))
        resources = root / 'resources'
        (resources / 'remote-mobile').mkdir(parents=True)
        shutil.copy(CAPTURE, resources / 'nx_capture.dll')
        for name in FILES:
            source = ROOT / 'src/ui' / ('' if name == 'tokens.css' else 'remote-mobile') / name
            shutil.copy(source, resources / 'remote-mobile' / name)
        public = root / 'public'
        public.mkdir()
        for name in FILES:
            shutil.copy(resources / 'remote-mobile' / name, public / name)
        pin = cert(root)
        tls = ssl.create_default_context(cafile=str(root / 'cert'))
        patcher = patch('nx.remote_relay.connect', lambda *a, **kw: connect(*a, ssl=tls, **kw))
        patcher.start()
        self.addCleanup(patcher.stop)
        backend, front = port(), port()
        self.enterContext(patch('nx.remote_relay.public_socket',
                                side_effect=lambda _:socket.create_connection(('127.0.0.1',front),4)))
        origin = f'https://127.0.0.1:{front}'
        bridge = Mock()
        remote = self.machine(root, resources, bridge)
        self.addCleanup(remote.close)
        remote.start()
        wait(lambda: remote.supported)
        state = remote.request('configure-relay', dict(relay_url=origin))
        self.assertFalse(state['error'])
        (root / 'hosts.json').write_text(state['registration'])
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
        server = ROOT / 'tools/nx-relay/server.mjs'
        proc = subprocess.Popen(['node', '-e', script], cwd=root, env=dict(
            os.environ, SERVER=server.as_uri(), NX_PORT=str(backend), NX_ORIGIN=origin,
            FRONT=str(front), NX_PUBLIC=str(public), NX_HOSTS=str(root / 'hosts.json')))
        self.addCleanup(proc.wait)
        self.addCleanup(proc.terminate)
        wait(lambda: self.healthy(front, tls))
        remote.enabled = True
        remote.save()
        remote.request('pair', dict(mode='relay'))
        card = wait(lambda: remote.request()['pair'])
        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        browser = pw.chromium.launch(executable_path=os.environ['NX_BROWSER'],
                                     args=['--ignore-certificate-errors-spki-list=' + pin, '--no-proxy-server'])
        self.addCleanup(browser.close)
        page = browser.new_page(has_touch=True)
        page.set_default_timeout(20000)
        errors = []
        page.on('pageerror', lambda e: errors.append(str(e)))
        def trace(machine):
            command = machine.command
            def logged(session, msg, *args):
                answer = command(session, msg, *args)
                g = machine.grant
                if msg['type'] not in ('ping','windows'):
                    print(msg['type'], answer and answer.get('type'), answer and answer.get('error'), 'selected', handles.index(g.item[0]) if g else None,
                          'foreground', bool(g and g.item[0]==win32gui.GetForegroundWindow()),
                          'lease', bool(g and g.lease), 'left', answer and answer.get('left'), flush=True)
                return answer
            machine.command = logged
            frames = machine.frames
            def observed(ws, hello):
                print('frames open',flush=True)
                try: return frames(ws, hello)
                except Exception as e:
                    import traceback
                    print('frames exit', type(e).__name__, traceback.extract_tb(e.__traceback__)[-2:],flush=True)
                    raise
            machine.frames=observed
        trace(remote)
        page.on('websocket',lambda ws: (print('socket open',flush=True),ws.on('close',lambda _:print('socket close',flush=True))))
        # Match the synthetic input transport: global desktop events do not
        # belong to these windows. Follow.poll still validates identity and
        # compares the selected HWND with the simulated foreground on every frame.
        self.enterContext(patch('nx.remote_stream.observe'))
        foreground = [handles[0]]
        self.enterContext(patch('win32gui.GetForegroundWindow', lambda: foreground[0]))
        def activate(g, stamp):
            foreground[0] = g.item[0]
        page.add_init_script('''{
            const draw = CanvasRenderingContext2D.prototype.drawImage;
            window.thumbnails=new Set();
            CanvasRenderingContext2D.prototype.drawImage=function(source,...rest){
                if(source instanceof HTMLCanvasElement && source.closest('#plane'))
                    thumbnails.add(this.canvas);
                return draw.call(this,source,...rest);
            };
        }''')
        page.goto(card['url'])
        self.assertFalse(page.evaluate('location.hash'))
        pending = wait(lambda: remote.request()['pending'])
        remote.request('allow', dict(id=pending[0]['id'], write=True))
        page.wait_for_selector('#link.live')
        cookie, = [c for c in page.context.cookies() if c['name'].startswith('__Host-nx_')]
        self.assertTrue(cookie['secure'] and cookie['httpOnly'] and cookie['sameSite'] == 'Strict')
        self.assertGreaterEqual(cookie['expires'] - time.time(), 34400000)
        page.wait_for_selector('#screen')
        wait(lambda: page.locator('#choices .target-item').count() > 1)
        page.wait_for_selector('#choices .win-icon canvas')
        self.assertNotIn('windowApps',remote.request())
        labels = page.eval_on_selector_all('#choices .target-item',
                                           "els => els.map(e => [e.dataset.target, e.querySelector('.target-name').textContent])")
        self.assertGreaterEqual(len(labels), 1)
        self.assertTrue(all(label for _, label in labels))
        for _, label in labels:
            self.assertNotIn('\\',label)
            self.assertNotIn('/',label)
            self.assertNotIn(os.sep,label)
        self.assertNotIn('暂无可用窗口', page.locator('#choices').inner_text())
        # 2. Selecting a real window starts the frame stream for that window.
        #    Capture and desktop metrics are stubbed so the assertion does not
        #    depend on the DPI of the machine running the suite.
        from PIL import Image
        from contextlib import nullcontext
        frame = lambda: (Image.new('RGB', (400, 300), 'navy'), 1)
        metrics = ((0, 0, 400, 300), (0, 0, 400, 300), 96)
        with patch('nx.remote_stream.inputs.acquire', side_effect=activate), patch('nx.remote_stream.inputs.check'), patch('nx.remote_stream.inputs.execute') as execute, \
             patch('nx.remote_stream.capture', return_value=nullcontext(frame)), \
             patch('nx.remote_stream.geometry', return_value=metrics), \
             patch('nx.remote_windows.geometry', return_value=metrics):
            page.locator('#choices .target-item').first.click()
            page.wait_for_selector('#plane canvas', state='visible')
            self.assertEqual(remote.grant.wid, labels[0][0])
            page.wait_for_selector('#keyboard:enabled')
            page.tap('#pad')
            wait(lambda: execute.called)
            for target in (labels[1][0],labels[0][0]):
                page.click('#pick')
                page.click(f'.fs-card[data-target="{target}"]')
                page.wait_for_selector('#keyboard:enabled')
                self.assertEqual(remote.grant.wid,target)
            page.click('#control:visible,#end:visible')
        # 3. A desktop restart keeps the same address and the same consent.
        remote.close()
        wait(lambda: not page.locator('#link.live').count(), 15)
        restarted = self.machine(root, resources, bridge)
        self.addCleanup(restarted.close)
        from nx.core import Service
        from nx.remote_bridge import MobileBridge
        import threading
        from nx.storage import Paths
        switch_paths = Paths(root / 'switch-fixture', root / 'fixture-home')
        switch_paths.ps1 = resources / 'switch_account.ps1'
        switch_paths.ps1.touch()
        switch_paths.snapshots.mkdir()
        switch_paths.snapshot('second@example.invalid').touch()
        service = SimpleNamespace(remote=restarted, lock=threading.Lock(), operation={'kind':'switch'},
                                  paths=switch_paths,
                                  accounts=SimpleNamespace(all=lambda:['second@example.invalid']))
        mobile = MobileBridge(service)
        other = dict(id=mobile.opaque('second@example.invalid'),name='Fixture B',windows=[],current=False)
        state = bridge.status.return_value
        state['accounts']=[other]
        mobile.status=bridge.status
        bridge.switch.side_effect=mobile.switch
        entered, finish = threading.Event(), threading.Event()
        def simulate(email):
            self.assertEqual(email,'second@example.invalid')
            def isolated(*args,**kwargs):
                entered.set()
                self.assertTrue(finish.wait(8))
                return SimpleNamespace(returncode=0)
            with patch('nx.core.subprocess.run',side_effect=isolated):
                Service._powershell(service,'-To',email)
            state.update(current=other,revision=2)
            return dict(ok=True)
        service.switch=simulate
        trace(restarted)
        restarted.start()
        wait(lambda: restarted.supported)
        wait(lambda: restarted.routes.get('relay') and restarted.routes['relay'].link
             and restarted.routes['relay'].link.bound, 30)
        self.assertFalse(restarted.auth.ticket)  # no new scan was issued
        self.assertEqual(len(restarted.auth.sessions), 1)
        page.reload()
        page.wait_for_selector('#link.live', timeout=30000)
        page.wait_for_selector('#screen')
        wait(lambda: page.locator('#choices .target-item').count() > 0)
        again = page.eval_on_selector_all('#choices .target-item',
                                          "els => els.map(e => [e.dataset.target, e.querySelector('.target-name').textContent])")
        # Labels carry a positional suffix, so compare the application itself.
        app = labels[0][1].split(' \u00b7 ')[0]
        self.assertTrue(any(label.split(' \u00b7 ')[0] == app for _, label in again),
                        'the same desktop application is not offered after the restart')
        with patch('nx.remote_stream.inputs.acquire', side_effect=activate), patch('nx.remote_stream.inputs.check'), patch('nx.remote_stream.inputs.execute'), \
             patch('nx.remote_stream.capture', return_value=nullcontext(frame)), \
             patch('nx.remote_stream.geometry', return_value=metrics), \
             patch('nx.remote_windows.geometry', return_value=metrics):
            # Same window, no new consent, a fresh grant from the restored
            # session: the phone keeps working across the desktop restart.
            chosen = next(value for value, label in again if label==labels[0][1])
            page.click(f'#choices [data-target="{chosen}"]')
            page.wait_for_selector('#plane canvas', state='visible')
            self.assertEqual(restarted.grant.wid, chosen)
            page.wait_for_selector('#keyboard:enabled')
            grant = restarted.grant
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#ovTabAcct')
            page.click('#ovBodyAcct .btn-sw')
            page.click('#ovBodyAcct .btn-cfm-ok')
            try:
                wait(entered.is_set,5)
                before = max(grant.frames)
                wait(lambda: max(grant.frames,default=0)>before,3)
                self.assertIs(restarted.grant,grant)
                self.assertTrue(page.is_visible('#plane canvas'))
                self.assertTrue(page.eval_on_selector('#plane canvas',
                    "c=>c.getContext('2d').getImageData(0,0,1,1).data[2]>0"))
                print('switch: frames advanced on same grant',flush=True)
            finally:
                finish.set()
            page.wait_for_selector('#keyboard:enabled')
            self.assertEqual(state['revision'],2)
            self.assertIs(restarted.grant,grant)
            # Revoke with the video session and its thumbnail cache still live.
            self.assertTrue(page.evaluate('Array.from(thumbnails).some(c=>c.width>0)'))
            session, = restarted.auth.sessions.values()
            restarted.request('revoke', dict(deviceId=session['device']))
            wait(lambda: not restarted.auth.sessions)
            page.wait_for_selector('#link.live',state='detached')
            self.assertIsNone(restarted.grant)
            self.assertTrue(page.evaluate('Array.from(thumbnails).every(c=>!c.width)'))
            self.assertFalse(page.locator('#resumeCard .preview').count())
            self.assertFalse(page.eval_on_selector('#plane canvas',
                "c=>c.getContext('2d').getImageData(0,0,c.width,c.height).data.some(Boolean)"))
            print('revoke: session, grant, preview and canvas cleared',flush=True)
        self.assertFalse(errors, errors)
        from nx import credentials
        envelope = json.loads((restarted.root / 'paired.dat').read_bytes())
        stored = json.loads(credentials.decode_credential_bytes(json.dumps(envelope).encode()))
        self.assertEqual(stored['sessions'], [])

    def healthy(self, front, tls):
        import http.client
        try:
            client = http.client.HTTPSConnection('127.0.0.1', front, context=tls, timeout=2)
            client.request('GET', '/healthz')
            return client.getresponse().status == 200
        except OSError:
            return False
        finally:
            client.close()