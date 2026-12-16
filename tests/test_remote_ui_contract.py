"""Pure Python contracts for the desktop remote pairing page and offline preview."""
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))
from build import APP_VERSION, panel, ui_source_digest
from build_explorer import build_explorer


class RemoteDesktopPageContracts(unittest.TestCase):
    def test_qr_card_owns_refresh_countdown_and_concise_failure_copy(self):
        source = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        card = source[source.index('<div class="remote-qr-card"'):source.index('<button type="button" class="control secondary remote-address"')]
        for marker in (
            '<div class="remote-qr-slot">',
            '<span class="remote-qr-failed" role="status">二维码生成失败，请刷新后重新扫码。</span>',
            '<div class="remote-duration" data-warn="${warn}">',
            "tool('refresh','remote-pair','刷新二维码',refreshLocked)",
            '<span data-remote-seconds aria-label="配对码有效时间"${failed?\' hidden\':\'\'}>${seconds()}</span>',
            '<div class="remote-qr-expired" data-action="remote-pair">',
        ):
            self.assertIn(marker, card)
        self.assertIn('const failed = Boolean(pair) && !qr && !pending;', source)
        self.assertNotIn('二维码生成失败，请复制链接或刷新', source)
        self.assertNotIn('remote-pair-tools', source)
        self.assertIn("if (action==='pair') {", source)
        self.assertIn("return perform(ctx,'pair',{mode});", source)
        self.assertIn('data-action="remote-config">中继设置</button>', source)
        self.assertNotIn('data-action="remote-config">中继地址</button>', source)

    def test_address_box_shows_and_copies_site_url_without_pairing_ticket(self):
        source = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        for marker in (
            'function siteAddress(value) {',
            "if (url.protocol !== 'http:' && url.protocol !== 'https:') return '';",
            "if (url.username || url.password) return '';",
            "url.search = '';",
            'url.hash = \'\';',
            'return url.href;',
            'const address = siteAddress(pair?.url);',
            'await ctx.copy(button,address);',
            '<button type="button" class="control secondary remote-address" data-action="remote-copy"',
            '<span class="remote-address-text">${esc(address)}</span>',
            '<span class="remote-address-copy" aria-hidden="true">${icon(\'copy\')}</span>',
        ):
            self.assertIn(marker, source)
        self.assertNotIn('ctx.copy(button,pair.url)', source)
        self.assertNotIn('new URL(pair.url).host', source)
        self.assertNotIn("document.querySelector('.remote-address')", source)
        live = panel(demo=False)
        self.assertIn('二维码生成失败，请刷新后重新扫码。', live)
        self.assertIn('中继设置', live)
        self.assertIn('siteAddress', live)
        self.assertNotIn('demo-pair-ticket', live)

    def test_remote_css_keeps_equal_width_card_address_and_in_card_tools(self):
        css = (ROOT / 'src/ui/remote.css').read_text(encoding='utf-8')
        pair_content = css.split('.remote-pair-content {', 1)[1].split('}', 1)[0]
        self.assertIn('width:min(100%,188px)', pair_content)
        self.assertIn('gap:var(--space-2)', pair_content)
        self.assertIn('--remote-pair-radius:14px', pair_content)
        card = css.split('.remote-qr-card {', 1)[1].split('}', 1)[0]
        self.assertIn('gap:4px', card)
        self.assertIn('padding:7px 10px 5px', card)
        self.assertIn('--remote-qr-ink:#252932', card)
        self.assertIn('border-radius:var(--remote-pair-radius)', card)
        expired = css.split('.remote-qr-expired {', 1)[1].split('}', 1)[0]
        self.assertIn('border-radius:calc(var(--remote-pair-radius) - 1px)', expired)
        self.assertNotIn('border-radius:var(--remote-pair-radius)', expired)
        slot = css.split('.remote-qr-slot {', 1)[1].split('}', 1)[0]
        self.assertIn('width:166px', slot)
        self.assertNotIn('border-radius:4px', slot)
        address = css.split('\n.remote-address {', 1)[1].split('}', 1)[0]
        self.assertIn('width:100%', address)
        self.assertIn('justify-content:flex-start', address)
        self.assertIn('border-radius:var(--remote-pair-radius)', address)
        duration = css.split('\n.remote-duration {', 1)[1].split('}', 1)[0]
        self.assertIn('justify-content:center', duration)
        self.assertIn('gap:6px', duration)
        tool = css.split('\n.remote-duration .tool {', 1)[1].split('}', 1)[0]
        self.assertIn('--interaction-shadow:none', tool)
        self.assertIn('color:var(--remote-qr-ink)', tool)
        tool_focus = css.split('\n.remote-duration .tool:focus-visible {', 1)[1].split('}', 1)[0]
        self.assertIn('outline:2px solid var(--remote-qr-ink)', tool_focus)
        self.assertIn('outline-offset:1px', tool_focus)
        text = css.split('.remote-address-text {', 1)[1].split('}', 1)[0]
        for marker in ('overflow:hidden', 'text-overflow:ellipsis', 'white-space:nowrap'):
            self.assertIn(marker, text)
        self.assertIn('.remote-address-copy {', css)
        self.assertIn('.remote-qr-failed {', css)
        stage = css.split('.remote-stage {', 1)[1].split('}', 1)[0]
        self.assertIn('display:grid', stage)
        self.assertIn('align-items:center', stage)
        self.assertNotIn('grid-template-rows', stage)
        self.assertNotIn('grid-template-rows:270px', css)
        self.assertIn('#remote-trust { height:16px; margin-top:var(--space-2);', css)
        self.assertNotIn('remote-pair-tools', css)
        routes = css.split('.remote-routes .control {', 1)[1].split('}', 1)[0]
        self.assertIn('padding-inline:4px', routes)

    def test_remote_header_matches_icon_and_single_line_copy(self):
        source = (ROOT / 'src/ui/views/remote.js').read_text(encoding='utf-8')
        self.assertIn("connected:['手机扫码连接','允许后可在手机端切号与远程控屏。']", source)
        self.assertNotIn('允许后可切号、修改接续设置，操控窗口或整个屏幕。', source)
        css = (ROOT / 'src/ui/remote.css').read_text(encoding='utf-8')
        shared = css.split('.remote-desktop, .remote-route-detail', 1)[1].split('}', 1)[0]
        self.assertIn('align-items:center', shared)
        desktop = css.split('\n.remote-desktop {', 1)[1].split('}', 1)[0]
        self.assertIn('height:54px', desktop)
        self.assertIn('padding:7px var(--space-6)', desktop)
        mark = css.split('\n.remote-mark {', 1)[1].split('}', 1)[0]
        for marker in ('width:40px', 'height:40px', 'flex:0 0 40px', 'border-radius:50%'):
            self.assertIn(marker, mark)
        mark_icon = css.split('\n.remote-mark .icon {', 1)[1].split('}', 1)[0]
        self.assertIn('width:20px', mark_icon)
        self.assertIn('height:20px', mark_icon)
        hint = css.split('\n.remote-desktop .remote-copy small {', 1)[1].split('}', 1)[0]
        for marker in ('overflow:hidden', 'text-overflow:ellipsis', 'white-space:nowrap'):
            self.assertIn(marker, hint)

    def test_demo_fragment_ticket_and_viewport_fit_contracts(self):
        demo = (ROOT / 'src/ui/demo.js').read_text(encoding='utf-8')
        self.assertIn("remote.pair={url:site+'#pair=demo-pair-ticket&k=demo-slot-key'", demo)
        self.assertIn("qr:window.NX_DEMO_IMAGES['remote:pair']", demo)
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
        self.assertIn('#home:has(> .status-dock:not([hidden])) .roster,', common)
        self.assertIn('#home:has(> .status-dock:not([hidden])) .account-list { margin-bottom:0; scroll-padding-bottom:8px; }', common)
        self.assertIn('.roster ~ .footer.slim { margin-top: 3px; }', common)
        feedback = (ROOT / 'src/ui/feedback.css').read_text(encoding='utf-8')
        self.assertIn('#home:has(> .status-dock:not([hidden])) .roster .account-list:not(:has(> .roster-empty))', feedback)
        self.assertIn('#home:not(.is-onboarding) > .status-dock:not([hidden])', feedback)
        app = (ROOT / 'src/ui/app.js').read_text(encoding='utf-8')
        for marker in ("r.phase==='queued'", '暂无可用接力账号', "['switching','resuming','queued','waiting_account']"):
            self.assertIn(marker, app)

    def test_pairing_qr_image_is_borderless_and_decodes(self):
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
        self.assertEqual((min(xs), min(ys), max(xs), max(ys)), (0, 0, width - 1, height - 1))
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
        root = ROOT / f'ChatGPTnx-v{APP_VERSION}.html'
        self.assertEqual(root.read_text(encoding='utf-8'), built)
        self.assertIn(f'sourceDigest="{ui_source_digest()}"', built)
        for marker in ('二维码生成失败，请刷新后重新扫码。', '中继设置', 'siteAddress', 'remote-address-copy'):
            self.assertIn(marker, built)


if __name__ == '__main__':
    unittest.main()
