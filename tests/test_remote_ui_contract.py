"""Pure Python contracts for the desktop remote pairing page and offline preview."""
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))
from build import DESKTOP_VERSION, panel, ui_source_digest
from build_explorer import build_explorer


class RemoteDesktopPageContracts(unittest.TestCase):
    def test_settings_entry(self):
        main = (ROOT/'src/ui/views/remote.js').read_text(encoding='utf-8')
        self.assertNotIn('relay-url',main)
        self.assertIn("tool('sliders','connection','连接设置'", main)
        self.assertIn("content:'配置私网',action:'connection-private'", main)
        settings = (ROOT/'src/ui/views/settings.js').read_text(encoding='utf-8')
        for marker in ('复制电脑登记信息','连接设置','手动扫码直连','测试连接','高级选项'):
            self.assertIn(marker,settings)
        self.assertNotIn('<select', settings[settings.index('window.NXConnection='):])

    def test_scan_and_devices_share_one_view(self):
        source = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        for marker in ('remote-qr-meta', 'remote-qr-timer', 'remote-qr-overlay', 'remote-power',
                       'remote-glass-panel', 'remote-devices', '暂无已配对设备',
                       'remote-device-list', 'remote-pin-code', 'remote-sharing-stop', 'remote-confirmation', 'aria-describedby="remote-permissions"'):
            self.assertIn(marker, source)
        for marker in ('remote-scrim', 'aria-modal="true"', 'remote-sharing-bar', 'remote-gear-btn', 'remote-devices-open', 'remote-devices-close', 'viewingDevices', 'remote-session', 'remote-desktop', 'remote-qr-badge'):
            self.assertNotIn(marker, source)

    def test_single_pair_copy_keeps_ticket_out_of_display(self):
        source = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        for marker in (
            'function siteAddress(value, pairing = false) {',
            "if (url.protocol !== 'http:' && url.protocol !== 'https:') return '';",
            "if (url.username || url.password) return '';",
            "url.search = '';",
            'url.hash = \'\';',
            'return url.href;',
            'const link = pairingLink();',
            'await ctx.copy(button,link);',
            '<button type="button" class="remote-address" data-action="remote-copy"',
            'title="${esc(address)}"',
            '<span class="remote-address-copy" aria-hidden="true">${icon(\'copy\')}复制链接</span>',
        ):
            self.assertIn(marker, source)
        self.assertNotIn('copy-pair', source)
        self.assertNotIn('ctx.copy(button,pair.url)', source)
        self.assertNotIn('new URL(pair.url).host', source)
        self.assertNotIn("document.querySelector('.remote-address')", source)
        live = panel(demo=False)
        self.assertIn('请刷新后重新扫码', live)
        self.assertIn('配置中继地址', live)
        self.assertIn('siteAddress', live)
        self.assertNotIn('demo-pair-ticket', live)

    def test_optical_card(self):
        css = (ROOT / 'src/ui/remote.css').read_text(encoding='utf-8')
        card = css.split('.remote-qr-card {', 1)[1].split('}', 1)[0]
        slot = css.split('.remote-qr-slot {', 1)[1].split('}', 1)[0]
        view = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        self.assertIn('--remote-qr-size: 176px', css)
        for marker in ('var(--remote-qr-size)', '--qr-inset:var(--space-6)', 'padding:var(--qr-inset)'):
            self.assertIn(marker, card)
        self.assertEqual(view.count('class="remote-qr-card surface-card'), 2)
        self.assertIn('border-radius:calc(var(--surface-radius) - var(--qr-inset))', slot)
        self.assertIn('background: var(--remote-qr-bg)', slot)
        self.assertIn('--remote-qr-bg: #ffffff', css)
        self.assertNotIn('border:', card)
        self.assertNotIn('158px', css)

    def test_demo_fragment_ticket_and_viewport_fit_contracts(self):
        demo = (ROOT / 'src/ui/demo.js').read_text(encoding='utf-8')
        self.assertIn("remote.pair={url:site+'#pair=demo-pair-ticket&k=demo-slot-key'", demo)
        self.assertIn("'remote:relay':'remote:pair'", demo)
        self.assertIn("remote.relay_url.replace(/\\/+$/,'')+'/h/demo-host/demo-slot/'", demo)
        images = (ROOT / 'src/ui/demo-qr-images.js').read_text(encoding='utf-8')
        self.assertIn('"remote:pair": "data:image/png;base64,', images)
        app = (ROOT / 'src/ui/app.js').read_text(encoding='utf-8')
        self.assertIn('app.style.width=Math.min(width, Math.max(280, window.innerWidth))', app)
        self.assertIn('app.style.height=Math.min(size[1], Math.max(96, window.innerHeight))', app)
        common = (ROOT / 'src/ui/common.css').read_text(encoding='utf-8')
        self.assertIn('body.demo { min-height: 100vh; padding: 0; display: grid;', common)
        self.assertNotIn('@media (max-width: 430px) { body.demo', common)

    def test_latest_main_home_status_dock_and_resume_fixes_remain(self):
        common = (ROOT / 'src/ui/common.css').read_text(encoding='utf-8')
        self.assertNotIn('#home:has(> .status-dock', common)
        self.assertIn('.roster ~ .footer.slim { margin-top: 3px; }', common)
        feedback = (ROOT / 'src/ui/feedback.css').read_text(encoding='utf-8')
        self.assertNotIn('#home', feedback)
        self.assertIn('bottom:var(--status-dock-bottom,var(--toast-bottom-overlay))', feedback)
        app = (ROOT / 'src/ui/app.js').read_text(encoding='utf-8')
        for marker in ("r.phase==='queued'", '暂无可用接力账号', "['switching','resuming','queued','waiting_account']"):
            self.assertIn(marker, app)

    def test_pairing_qr_image_has_four_module_quiet_zone_and_decodes(self):
        import base64
        import io
        from PIL import Image
        import zxingcpp
        from nx.remote import qr_image
        url = 'https://remote.example.invalid/'
        uri = qr_image(url)
        self.assertTrue(uri.startswith('data:image/png;base64,'))
        with Image.open(io.BytesIO(base64.b64decode(uri.split(',', 1)[1]))) as image:
            gray = image.convert('L')
        width, height = gray.size
        pixels = gray.load()
        xs = [x for y in range(height) for x in range(width) if pixels[x, y] < 128]
        ys = [y for y in range(height) for x in range(width) if pixels[x, y] < 128]
        quiet_zone = 4 * 12
        self.assertEqual((min(xs), min(ys), max(xs), max(ys)),
                         (quiet_zone, quiet_zone, width - quiet_zone - 1, height - quiet_zone - 1))
        self.assertEqual(zxingcpp.read_barcodes(gray)[0].text, url)

    def test_pairing_qr_image_rejects_all_white_bitmap(self):
        from unittest.mock import patch
        from PIL import Image
        from nx.remote import qr_image

        def blank(mode, size, data, *args, **kwargs):
            return Image.new('L', size, 255)

        with patch.object(Image, 'frombytes', side_effect=blank):
            with self.assertRaisesRegex(ValueError, '^empty qr image$'):
                qr_image('https://remote.example.invalid/')

    def test_offline_explorer_matches_current_sources(self):
        with tempfile.TemporaryDirectory() as folder:
            built = build_explorer(Path(folder) / 'explorer.html')
        root = ROOT / f'ChatGPTnx-v{DESKTOP_VERSION}.html'
        self.assertEqual(root.read_text(encoding='utf-8'), built)
        self.assertIn(f'sourceDigest="{ui_source_digest()}"', built)
        for marker in ('请刷新后重新扫码', '配置中继地址', 'siteAddress', 'remote-address-copy'):
            self.assertIn(marker, built)


if __name__ == '__main__':
    unittest.main()
