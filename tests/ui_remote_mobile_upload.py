"""Chrome file transfers against a loopback desktop with an optional relay."""
from hashlib import sha256
import re
import sys
import unittest
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect

import ui_remote_mobile_rescan as network
from ui_remote_mobile_hd import SOCKETS
from ui_remote_mobile_phase4 import CATALOG, ROOT, WINDOW_ART, layout, stage


OUTPUT = ROOT / '_wip/phase4-upload-screenshots'
PAYLOAD = bytes(range(256)) * 300


def screenshot(page, name, theme):
    page.screenshot(path=OUTPUT / f'{name}-{theme}.png')


class Upload(network.Rescan):
    def start_page(self, theme, relay=False, web_locks=True):
        self.env['COMPUTERNAME'] = '工作电脑'
        if relay:
            origin, host, _, pin = self.relay()
            base = f'{origin}/h/{host}/{network.encode(bytes([31]) * 16)}/'
        else:
            pin = None
        initial = self.browser(pin)
        page = initial.context.browser.new_page(viewport={'width': 390, 'height': 844},
                                                device_scale_factor=2, is_mobile=True, has_touch=True)
        initial.close()
        page.emulate_media(color_scheme=theme, reduced_motion='reduce')
        page.set_default_timeout(10000)
        if not web_locks:
            page.add_init_script("Object.defineProperty(navigator, 'locks', {value: undefined})")
        page.add_init_script(SOCKETS.replace("  const image = await", WINDOW_ART + "  const image = await"))
        if relay:
            # Only the frame and control carriers are simulated. Pairing,
            # encrypted HTTP, the relay process and desktop writes are real.
            def media_fixture(route):
                version = parse_qs(urlsplit(route.request.url).query)['v'][0]
                source = (network.ROOT / 'src/ui/remote-mobile/relay.js').read_text(encoding='utf-8')
                source = source.replace('__NXV__', version)
                source = source.replace('export function channel(path) {', 'function realChannel(path) {')
                source += "\nexport const channel = path => new WebSocket(location.origin + '/v2/' + path);"
                route.fulfill(content_type='text/javascript', body=source)
            page.route(re.compile(r'/assets/[^/]+/relay\.js\?'), media_fixture)
            event = self.host('browser_restart_host')
            ticket = event('ticket')
            event('ready')
            fragment = '#pair=' + ticket + '&k=' + network.encode(bytes([42]) * 32)
        else:
            event = self.host('browser_direct_host')
            base = event('origin') + '/'
            fragment = '#pair=' + event('ticket')
        page.goto(base + fragment)
        page.wait_for_function('() => !!window.ctl')
        page.evaluate('deliver', CATALOG)
        stage(page)
        page.locator('#files').tap()
        return page

    def choose(self, page, name='协作记录.bin', data=PAYLOAD):
        page.locator('#fileInput').set_input_files([
            {'name': name, 'mimeType': 'application/octet-stream', 'buffer': data},
        ])
        expect(page.locator('.file-row')).to_have_count(1)
        expect(page.locator('#sendFiles')).to_be_enabled()

    def verify_bytes(self, name, data):
        path = self.root / '手机收件箱' / name
        self.assertEqual(sha256(path.read_bytes()).digest(), sha256(data).digest())
        self.assertFalse(list(path.parent.glob('.nx-upload-*.part')))

    def direct(self, theme):
        page = self.start_page(theme)
        self.choose(page)
        layout(page, theme)
        screenshot(page, '04-file-sheet', theme)
        held = []
        hold = True

        def delay_next_chunk(route):
            data = route.request.post_data_json
            if hold and data['action'] == 'chunk' and data['offset'] > 0:
                held.append(route)
            else:
                route.continue_()

        page.route('**/v2/files/upload', delay_next_chunk)
        page.locator('#sendFiles').tap()
        expect(page.locator('#fileProgressPanel')).to_be_visible()
        page.wait_for_function('() => document.querySelector("#fileCurrent").value > 0')
        self.assertLess(page.locator('#fileTotal').evaluate('progress => progress.value'), len(PAYLOAD))
        layout(page, theme)
        screenshot(page, '04-file-progress', theme)
        hold = False
        for route in held:
            route.continue_()
        expect(page.locator('#fileStatus')).to_have_text('已保存 1 个文件。')
        expect(page.locator('#fileLocation')).to_contain_text('手机收件箱')
        expect(page.locator('#savedFiles')).to_contain_text('协作记录.bin')
        layout(page, theme)
        screenshot(page, '04-file-success', theme)
        self.verify_bytes('协作记录.bin', PAYLOAD)

        self.choose(page, data=b'different data')
        page.locator('#sendFiles').tap()
        expect(page.locator('#savedFiles')).to_contain_text('协作记录 (1).bin')
        self.verify_bytes('协作记录.bin', PAYLOAD)
        self.verify_bytes('协作记录 (1).bin', b'different data')

        held.clear()
        hold = True
        self.choose(page, '取消.bin')
        page.locator('#sendFiles').tap()
        page.wait_for_function('() => document.querySelector("#fileCurrent").value > 0')
        page.locator('#cancelFiles').tap()
        expect(page.locator('#fileStatus')).to_have_text('上传已取消。')
        expect(page.locator('#fileProgressPanel')).to_be_hidden()
        self.assertFalse((self.root / '手机收件箱' / '取消.bin').exists())
        self.assertFalse(list((self.root / '手机收件箱').glob('.nx-upload-*.part')))
        for route in held:
            route.abort()
        hold = False

        self.choose(page, 'NUL.txt')
        page.locator('#sendFiles').tap()
        expect(page.locator('#fileStatus')).to_contain_text('不支持的字符')
        expect(page.locator('#savedFiles')).to_be_hidden()
        expect(page.locator('#notice')).to_be_hidden()
        page.locator('#fileInput').evaluate("""input => {
            const transfer = new DataTransfer();
            transfer.items.add(new File([new Uint8Array(25 * 1024 * 1024 + 1)], '太大.bin'));
            input.files = transfer.files;
            input.dispatchEvent(new Event('change'));
        }""")
        expect(page.locator('#fileStatus')).to_contain_text('25 MiB')
        expect(page.locator('#sendFiles')).to_be_disabled()

    def test_upload_direct_light(self):
        self.direct('light')

    def test_upload_direct_dark(self):
        self.direct('dark')

    def test_upload_through_relay(self):
        page = self.start_page('light', relay=True)
        self.choose(page, '中继校验.bin')
        page.locator('#sendFiles').tap()
        expect(page.locator('#fileProgressPanel')).to_be_visible()
        page.wait_for_function('() => document.querySelector("#fileCurrent").value > 0')
        expect(page.locator('#fileStatus')).to_have_text('已保存 1 个文件。')
        self.verify_bytes('中继校验.bin', PAYLOAD)

    def concurrent_relay_upload(self, web_locks):
        page = self.start_page('light', relay=True, web_locks=web_locks)
        name = '中继并发.bin'
        self.choose(page, name)
        held = []
        responses = []

        def hold_challenge(route):
            if not held:
                held.append(route)
            else:
                route.continue_()

        def record(response):
            path = urlsplit(response.url).path.split('/v2/')[-1]
            if path in ('files/upload', 'resume/toggle', 'status'):
                responses.append((path, response.status))

        page.route('**/v2/session', hold_challenge)
        page.on('response', record)
        with page.expect_request('**/v2/session'):
            page.locator('#sendFiles').tap()
        page.locator('#fileSheet [data-close]').tap()
        page.locator('#home' if web_locks else '#more').tap()
        toggle = (page.locator('#panel').get_by_role('switch', name='自动接续') if web_locks
                  else page.locator('#settingsResume'))
        expect(toggle).to_have_attribute('aria-checked', 'false')
        toggle.tap()
        expect(toggle).to_be_disabled()

        with page.expect_response('**/v2/resume/toggle') as resumed:
            held[0].continue_()
        self.assertEqual(resumed.value.status, 200)
        expect(toggle).to_have_attribute('aria-checked', 'true')
        expect(page.locator('#fileStatus')).to_have_text('已保存 1 个文件。')
        self.assertEqual({code for path, code in responses if path == 'files/upload'}, {200})
        self.assertLess(responses.index(('status', 200)), responses.index(('files/upload', 200)))
        self.verify_bytes(name, PAYLOAD)

    def test_relay_upload_serializes_with_resume_toggle(self):
        self.concurrent_relay_upload(web_locks=True)

    def test_relay_upload_serializes_without_web_locks(self):
        self.concurrent_relay_upload(web_locks=False)

    def test_relay_upload_abort_releases_challenge(self):
        page = self.start_page('light', relay=True)
        name = '中继取消.bin'
        self.choose(page, name)
        challenges = 0
        held = []

        def hold_after_first_chunk(route):
            nonlocal challenges
            challenges += 1
            if challenges == 3:
                held.append(route)
                page.evaluate('window.testChallengeHeld = true')
            else:
                route.continue_()

        page.route('**/v2/session', hold_after_first_chunk)
        page.locator('#sendFiles').tap()
        page.wait_for_function('() => window.testChallengeHeld === true')
        inbox = self.root / '手机收件箱'
        partial, = inbox.glob('.nx-upload-*.part')
        self.assertGreater(partial.stat().st_size, 0)
        page.locator('#cancelFiles').tap()
        expect(page.locator('#fileStatus')).to_have_text('上传已取消。')
        expect(page.locator('#fileProgressPanel')).to_be_hidden(timeout=5000)
        self.assertFalse((inbox / name).exists())
        self.assertFalse(list(inbox.glob('.nx-upload-*.part')))
        held[0].abort()

        self.choose(page, '中继重试.bin', b'retry after cancellation')
        page.locator('#sendFiles').tap()
        expect(page.locator('#fileStatus')).to_have_text('已保存 1 个文件。')
        self.verify_bytes('中继重试.bin', b'retry after cancellation')


if __name__ == '__main__':
    OUTPUT.mkdir(parents=True, exist_ok=True)
    unittest.main(argv=sys.argv if len(sys.argv) > 1 else [
        __file__, '-v', 'Upload.test_upload_direct_light',
        'Upload.test_upload_direct_dark', 'Upload.test_upload_through_relay',
        'Upload.test_relay_upload_serializes_with_resume_toggle',
        'Upload.test_relay_upload_serializes_without_web_locks',
        'Upload.test_relay_upload_abort_releases_challenge',
    ])
