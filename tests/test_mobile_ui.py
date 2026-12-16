"""Phone remote layout contracts, reviewed asset pin and offline page sync."""
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))


class MobileAssetTests(unittest.TestCase):
    def test_source_pin_matches_desktop_relay_and_offline_explorer(self):
        from nx.remote_assets import FILES, SOURCE_SHA256, source_digest
        from nx.version import APP_VERSION
        from build import ui_source_digest
        ui = ROOT / 'src/ui'
        files = {name: (ui / ('' if name == 'tokens.css' else 'remote-mobile') / name).read_bytes()
                 for name in FILES}
        files = {name: data.replace(b'\r\n', b'\n') for name, data in files.items()}
        self.assertEqual(source_digest(files), SOURCE_SHA256)
        self.assertEqual(source_digest({name: data.replace(b'\n', b'\r\n')
                                        for name, data in files.items()}), SOURCE_SHA256)
        relay = (ROOT / 'tools/nx-relay/server.mjs').read_text(encoding='utf-8')
        self.assertIn("source.digest('hex') === '" + SOURCE_SHA256 + "'", relay)
        offline = (ROOT / f'ChatGPTnx-v{APP_VERSION}.html').read_text(encoding='utf-8')
        self.assertIn('const sourceDigest="' + ui_source_digest() + '"', offline)

    def test_mobile_page_keeps_remote_workspace_contract(self):
        html = (ROOT / 'src/ui/remote-mobile/index.html').read_text(encoding='utf-8')
        for control in ('windows', 'refresh', 'control', 'home', 'view', 'work', 'stage',
                        'pad', 'pointer', 'hint', 'authority', 'trackpad', 'shortcuts',
                        'tools', 'link', 'bar', 'pick', 'mode', 'keyboard', 'keys', 'full',
                        'end', 'choices', 'notice', 'panel'):
            self.assertIn(f'id="{control}"', html)
        for token in ('__NXV__', '__SRI_tokens.css__', '__SRI_mobile.css__', '__SRI_app.js__'):
            self.assertIn(token, html)
        # The bottom bar owns the thumb actions; shortcuts stay an overlay row.
        self.assertLess(html.index('id="work"'), html.index('id="trackpad"'))
        self.assertLess(html.index('id="trackpad"'), html.index('id="bar"'))
        self.assertLess(html.index('id="shortcuts"'), html.index('id="tools"'))

    def test_mobile_styles_cover_themes_safe_areas_feedback_and_fullscreen(self):
        css = (ROOT / 'src/ui/remote-mobile/mobile.css').read_text(encoding='utf-8')
        for token in ('env(safe-area-inset-top)', 'env(safe-area-inset-right)',
                      'env(safe-area-inset-bottom)', 'env(safe-area-inset-left)'):
            self.assertIn(token, css)
        for token in ('button:active:not(:disabled)', 'prefers-reduced-motion',
                      'aspect-ratio > 6/5', '#screen:is(:fullscreen,.immersive)',
                      '.typing #trackpad{display:none}', '#notice{position:absolute',
                      'min-width:44px'):
            self.assertIn(token, css)
        for token in ('@container (aspect-ratio < 1)', '#work[data-fit="wide"] #stage',
                      '#work[data-fit="wide"] #trackpad',
                      '.typing #work[data-fit="wide"] #stage',
                      '#screen:is(:fullscreen,.immersive) #work[data-fit="wide"] #stage'):
            self.assertIn(token, css)
        for token in ('(aspect-ratio > 6/5) and (width >= 480px)',
                      'body:not(.typing) #screen:not(:fullscreen,.immersive) #work',
                      'clamp(200px,32%,360px)'):
            self.assertIn(token, css)
        self.assertNotIn('url(data:', css)  # CSP default-src 'self'


if __name__ == '__main__':
    unittest.main()
