"""Same-profile Chrome regression against isolated Rust desktop and relay."""
import base64
from contextlib import closing
import hashlib
import http.client
import json
import os
from pathlib import Path
from queue import Queue
import subprocess
import tempfile
from threading import Thread
import unittest
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright
from test_remote_relay_e2e import FILES, ROOT, cert, port, wait


def encode(data):
    return base64.urlsafe_b64encode(data).decode().rstrip('=')


def stop(child):
    if child.poll() is None:
        child.terminate()
        child.wait(timeout=8)
    if child.stdout:
        child.stdout.close()


class Rescan(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.root / 'fixture-only').touch()
        self.debug = Path(os.environ['CARGO_TARGET_DIR']).resolve() / 'debug'
        self.env = dict(os.environ, NX_FIXTURE_ROOT=str(self.root))

    def start(self, command, env, stdout=None):
        child = subprocess.Popen(command, cwd=self.root, env=env, stdout=stdout, text=True)
        self.addCleanup(stop, child)
        return child

    def signal_rescan(self):
        # Publish a closed marker. The Windows host may remove it immediately.
        marker = self.root / 'rescan.pending'
        marker.touch()
        marker.rename(self.root / 'rescan')

    def host(self, name):
        binary = Path(os.environ['NX_RESCAN_HOST'])
        child = self.start([binary, '--ignored', '--exact', 'relay::' + name, '--nocapture'],
                           self.env, subprocess.PIPE)
        events = Queue()

        def read():
            for line in child.stdout:
                if line.startswith('fixture-'):
                    events.put(line.strip().split(maxsplit=1))

        Thread(target=read, daemon=True).start()

        def event(name):
            label, *value = events.get(timeout=12)
            self.assertEqual(label, 'fixture-' + name)
            return value[0] if value else None
        return event

    def browser(self, pin=None):
        engine = self.enterContext(sync_playwright())
        args = ['--no-proxy-server']
        if pin:
            args.append('--ignore-certificate-errors-spki-list=' + pin)
        browser = engine.chromium.launch(executable_path=os.environ['NX_BROWSER'], args=args)
        self.addCleanup(browser.close)
        page = browser.new_page(viewport={'width': 390, 'height': 750})
        page.set_default_timeout(10000)
        return page

    def relay(self, missing_asset=None):
        pin = cert(self.root)
        public = self.root / 'public'
        public.mkdir()
        for name in FILES:
            if name == missing_asset:
                continue
            source = ROOT / 'src/ui' / ('' if name == 'tokens.css' else 'remote-mobile') / name
            (public / name).write_bytes(source.read_bytes().replace(b'\r\n', b'\n'))
        host = encode(bytes([11]) * 16)
        hosts = self.root / 'hosts.json'
        hosts.write_text(json.dumps({host: encode(hashlib.sha256(bytes([22]) * 32).digest())}))
        backend, front = port(), port()
        origin = f'https://127.0.0.1:{front}'
        self.env.update(NX_PORT=str(backend), NX_BIND='127.0.0.1', NX_ORIGIN=origin,
                        NX_PUBLIC=str(public), NX_HOSTS=str(hosts),
                        NX_FIXTURE_TLS=str(front), NX_FIXTURE_ADDR=f'127.0.0.1:{backend}',
                        NX_FIXTURE_FRESH='1')
        server = Path(os.environ.get('NX_RESCAN_RELAY', self.debug / 'nx-relay.exe')).resolve()
        self.start(['node', server] if server.suffix == '.mjs' else [server], self.env)
        self.start(['node', '-e', """
            const tls=require('node:tls'),net=require('node:net'),fs=require('node:fs');
            tls.createServer({key:fs.readFileSync('key'),cert:fs.readFileSync('cert')},a=>{
              const b=net.connect(+process.env.NX_PORT,'127.0.0.1');
              a.on('error',()=>b.destroy());b.on('error',()=>a.destroy());
              a.on('close',()=>b.destroy());b.on('close',()=>a.destroy());
              a.pipe(b).pipe(a);
            }).listen(+process.env.NX_FIXTURE_TLS,'127.0.0.1');
        """], self.env)
        return origin, host, backend, pin

    def verify_rescan(self, page, url, old, new, authorization=None):
        context = page.context
        self.assertEqual(context.cookies()[0]['value'], old['value'])
        with page.expect_response(lambda response: response.url == old['url'] + 'v2/session') as probe:
            with page.expect_request(lambda request: request.url == new + 'v2/pair') as pair:
                page.goto(url)
        response = probe.value
        self.assertEqual(response.status, 403)
        if authorization:
            self.assertEqual(response.header_value('x-nx-authorization'), authorization)
        else:
            self.assertEqual(response.json()['authorization'], 'ended')
        self.assertIn('Max-Age=0', response.header_value('set-cookie') or '')
        self.assertNotIn(old['name'] + '=', pair.value.header_value('cookie') or '')
        page.wait_for_selector('#link.live', state='attached')
        self.assertEqual(page.url, new)
        self.assertNotEqual(context.cookies()[0]['value'], old['value'])
        page.reload()
        page.wait_for_selector('#link.live', state='attached')

    def test_direct_revoked_device_can_scan_again(self):
        page = self.browser()
        event = self.host('browser_direct_host')
        base = event('origin') + '/'
        ticket = event('ticket')
        page.goto(base + '#pair=' + ticket)
        page.wait_for_selector('#link.live', state='attached')
        cookie, = page.context.cookies()
        self.assertTrue(cookie['httpOnly'])
        page.goto('about:blank')
        self.signal_rescan()
        self.verify_rescan(page, base + '#pair=' + event('rescan'), dict(cookie, url=base), base)

    def test_direct_same_document_scan_survives_retry(self):
        page = self.browser()
        event = self.host('browser_direct_host')
        base = event('origin') + '/'
        page.goto(base + '#pair=' + event('ticket'))
        page.wait_for_selector('#link.live', state='attached')
        old, = page.context.cookies()
        page.evaluate('window.sameDocument = true')
        self.signal_rescan()
        replacement = event('rescan')
        page.get_by_role('heading', name='授权过期或撤销').wait_for()

        attempts = []
        def serve_pair(route):
            request = route.request.post_data_json
            if 'ticket' in request:
                attempts.append(request['ticket'] == replacement)
                if len(attempts) == 1:
                    route.fulfill(status=503)
                    return
            route.continue_()

        page.route(base + 'v2/pair', serve_pair)
        page.evaluate("(ticket) => {location.hash = 'pair=' + ticket}", replacement)
        page.get_by_role('heading', name='等待电脑').wait_for()
        self.assertEqual(attempts, [True])
        self.assertTrue(page.evaluate("(ticket) => location.hash === '#pair=' + ticket", replacement))
        page.get_by_role('button', name='重试').click()
        page.wait_for_selector('#link.live', state='attached')
        self.assertEqual(attempts, [True, True])
        self.assertTrue(page.evaluate('window.sameDocument'))
        self.assertEqual(page.url, base)
        self.assertNotEqual(page.context.cookies()[0]['value'], old['value'])

    @unittest.skipUnless(os.environ.get('NX_RESCAN_RELAY', '').endswith('.mjs'), 'requires the Node relay')
    def test_node_missing_assets_shows_chinese_and_retries(self):
        origin, host, backend, pin = self.relay(missing_asset='app.js')
        def unhealthy():
            with closing(http.client.HTTPConnection('127.0.0.1', backend, timeout=2)) as probe:
                try:
                    probe.request('GET', '/healthz')
                    return probe.getresponse().status == 503
                except OSError:
                    return False
        wait(unhealthy)
        page = self.browser(pin)
        address = f'{origin}/h/{host}/{encode(bytes([31]) * 16)}/'
        fragment = '#pair=fixture'
        initial = page.goto(address + fragment)
        self.assertEqual(initial.status, 503)
        page.get_by_role('heading', name='资源更新中', exact=True).wait_for()
        retry = page.get_by_role('button', name='重试', exact=True)
        self.assertTrue(retry.is_enabled())
        self.assertNotIn('?', page.locator('main').inner_text())
        self.assertIn('charset=utf-8', initial.header_value('content-type'))
        with page.expect_navigation() as response:
            retry.click()
        self.assertEqual(response.value.status, 503)
        self.assertEqual(urlsplit(page.url).fragment, 'pair=fixture')
        page.get_by_role('heading', name='资源更新中', exact=True).wait_for()

    def relay_rescan(self, reason):
        origin, host, backend, pin = self.relay()
        page = self.browser(pin)
        self.env['NX_FIXTURE_RESCAN'] = reason
        event = self.host('browser_restart_host')
        ticket = event('ticket')
        event('ready')
        old_path = f'/h/{host}/{encode(bytes([31]) * 16)}/'
        new = f'{origin}/h/{host}/{encode(bytes([32]) * 16)}/'
        page.goto(origin + old_path + '#pair=' + ticket + '&k=' + encode(bytes([42]) * 32))
        page.wait_for_selector('#link.live', state='attached')
        cookie, = page.context.cookies()
        self.assertTrue(cookie['httpOnly'] and cookie['secure'])
        if reason == 'revoked':
            # Keep the untagged cookie issued by the previous server version.
            cookie['value'] = cookie['value'].split('.', 1)[1]
            page.context.add_cookies([cookie])
        page.goto('about:blank')
        self.signal_rescan()
        # Wake the isolated host's relay receive loop after leaving the page.
        with closing(http.client.HTTPConnection('127.0.0.1', backend, timeout=6)) as wake:
            wake.request('GET', old_path + 'v2/session', headers={
                'Host': urlsplit(origin).netloc, 'X-NX-Box': encode(bytes(40))})
            wake.getresponse().read()
        replacement = event('rescan')
        scan = new + '#pair=' + replacement + '&k=' + encode(bytes([43]) * 32)
        if reason == 'active':
            pairs = []
            page.on('request', lambda request: pairs.append(request) if request.url.endswith('/v2/pair') else None)
            with page.expect_response(lambda response: response.url == origin + old_path + 'v2/session') as probe:
                page.goto(scan, wait_until='commit')
            self.assertEqual(probe.value.status, 200)
            page.wait_for_url(origin + old_path)
            page.wait_for_selector('#link.live', state='attached')
            self.assertEqual(page.context.cookies()[0]['value'], cookie['value'])
            self.assertEqual(pairs, [])
            return
        if reason == 'expired':
            def expired():
                with closing(http.client.HTTPConnection('127.0.0.1', backend, timeout=2)) as probe:
                    probe.request('GET', old_path + 'v2/session', headers={
                        'Host': urlsplit(origin).netloc, 'X-NX-Replacement-Slot': urlsplit(new).path.split('/')[3]})
                    response = probe.getresponse()
                    ended = response.getheader('X-NX-Authorization') == 'expired'
                    response.read()
                    return ended
            wait(expired)
        self.verify_rescan(page, scan, dict(cookie, url=origin + old_path), new, reason)
        self.assertIsNone(page.evaluate("(url)=>localStorage.getItem('nx-key:'+url)", origin + old_path))
        self.assertEqual(page.evaluate("localStorage.getItem('nx-last-slot')"), urlsplit(new).path)

    def test_relay_revoked_slot_can_scan_again(self):
        self.relay_rescan('revoked')

    def test_relay_expired_slot_can_scan_again(self):
        self.relay_rescan('expired')

    def test_relay_recovers_active_slot_before_using_new_ticket(self):
        self.relay_rescan('active')


if __name__ == '__main__':
    unittest.main()
