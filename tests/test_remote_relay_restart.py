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

    def test_real_windows_survive_a_desktop_restart_without_a_new_scan(self):
        if not CAPTURE.is_file():
            self.skipTest('nx_capture.dll has not been built')
        windows = catalogue({})
        if not windows:
            self.skipTest('no shareable desktop window is open')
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
        page.goto(card['url'])
        self.assertFalse(page.evaluate('location.hash'))
        pending = wait(lambda: remote.request()['pending'])
        remote.request('allow', dict(id=pending[0]['id'], write=True))
        page.wait_for_selector('#link.live')
        cookie, = [c for c in page.context.cookies() if c['name'].startswith('__Host-nx_')]
        self.assertTrue(cookie['secure'] and cookie['httpOnly'] and cookie['sameSite'] == 'Strict')
        self.assertGreaterEqual(cookie['expires'] - time.time(), 34400000)
        # 1. Real enumeration reaches the phone window list, and applications
        #    the desktop has not approved never do.
        page.click('#view')
        page.wait_for_timeout(500)
        pending = remote.request()['windowApps']
        if pending:
            listed = page.eval_on_selector_all('#windows option', 'els => els.map(e => e.textContent)')
            for row in pending:
                self.assertFalse(any(row['label'] in text for text in listed),
                                 'unapproved application leaked to the phone: ' + row['label'])
        wait(lambda: (page.locator('#windows option').count() > 1) or remote.request()['windowApps'])
        # Approve whatever the phone asked for, like the desktop owner would.
        for row in remote.request()['windowApps']:
            remote.request('allow-app', dict(app=row['app']))
        wait(lambda: page.locator('#windows option').count() > 1)
        labels = page.eval_on_selector_all('#windows option',
                                           "els => els.slice(1).map(e => [e.value, e.textContent])")
        self.assertGreaterEqual(len(labels), 1)
        self.assertTrue(all(label for _, label in labels))
        self.assertNotIn('暂无可用窗口', page.locator('#windows').inner_text())
        # 2. Selecting a real window starts the frame stream for that window.
        #    Capture and desktop metrics are stubbed so the assertion does not
        #    depend on the DPI of the machine running the suite.
        from PIL import Image
        from contextlib import nullcontext
        frame = lambda: (Image.new('RGB', (400, 300), 'navy'), 1)
        metrics = ((0, 0, 400, 300), (0, 0, 400, 300), 96)
        secret_focus = patch('nx.remote_windows.focused_sensitive', return_value=False)
        secret_focus.start()
        self.addCleanup(secret_focus.stop)
        with patch('nx.remote_stream.inputs.check'), patch('nx.remote_stream.inputs.execute') as execute, \
             patch('nx.remote_stream.capture', return_value=nullcontext(frame)), \
             patch('nx.remote_stream.geometry', return_value=metrics), \
             patch('nx.remote_windows.geometry', return_value=metrics):
            page.select_option('#windows', labels[0][0])
            page.wait_for_selector('canvas', state='visible')
            self.assertEqual(remote.grant.wid, labels[0][0])
            page.click('#control')
            page.wait_for_selector('text=停止控制')
            page.tap('#pad')
            wait(lambda: execute.called)
            page.click('#control')
        # 3. A desktop restart keeps the same address and the same consent.
        remote.close()
        wait(lambda: not page.locator('#link.live').count(), 15)
        restarted = self.machine(root, resources, bridge)
        self.addCleanup(restarted.close)
        restarted.start()
        wait(lambda: restarted.supported)
        wait(lambda: restarted.routes.get('relay') and restarted.routes['relay'].link
             and restarted.routes['relay'].link.bound, 30)
        self.assertFalse(restarted.auth.ticket)  # no new scan was issued
        self.assertEqual(len(restarted.auth.sessions), 1)
        page.reload()
        page.wait_for_selector('#link.live', timeout=30000)
        page.click('#view')
        wait(lambda: page.locator('#windows option').count() > 1)
        again = page.eval_on_selector_all('#windows option',
                                          "els => els.slice(1).map(e => [e.value, e.textContent])")
        # Labels carry a positional suffix, so compare the application itself.
        app = labels[0][1].split(' \u00b7 ')[0]
        self.assertTrue(any(label.split(' \u00b7 ')[0] == app for _, label in again),
                        'the same desktop application is not offered after the restart')
        with patch('nx.remote_stream.inputs.check'), patch('nx.remote_stream.inputs.execute'), \
             patch('nx.remote_stream.capture', return_value=nullcontext(frame)), \
             patch('nx.remote_stream.geometry', return_value=metrics), \
             patch('nx.remote_windows.geometry', return_value=metrics):
            # Same window, no new consent, a fresh grant from the restored
            # session: the phone keeps working across the desktop restart.
            chosen, = [value for value, label in again if label.split(' \u00b7 ')[0] == app]
            page.select_option('#windows', chosen)
            page.wait_for_selector('canvas', state='visible')
            self.assertEqual(restarted.grant.wid, chosen)
        self.assertFalse(errors, errors)
        # 4. Removing the device cuts the phone off immediately.
        session, = restarted.auth.sessions.values()
        restarted.request('revoke', dict(deviceId=session['device']))
        wait(lambda: not restarted.auth.sessions)
        page.wait_for_timeout(1500)
        self.assertFalse(page.locator('#link.live').count())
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