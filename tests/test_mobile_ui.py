"""Phone remote layout contracts, reviewed asset pin and offline page sync."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))


class MobileAssetTests(unittest.TestCase):
    def pin_fixture(self, rust_digest=b'a' * 64):
        import sync_mobile_assets as sync

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        pins = tuple((root / path.name, prefix, suffix) for path, prefix, suffix in sync.PINS)
        paths = [path for path, _, _ in pins]
        original = (
            b"SOURCE_SHA256 = '" + b'a' * 64 + b"'",
            b"source.digest('hex') === '" + b'a' * 64 + b"'",
            b'pub const SOURCE_SHA256: &str = "' + rust_digest + b'";',
        )
        for path, content in zip(paths, original):
            path.write_bytes(content)
        self.enterContext(patch.multiple(sync, ROOT=root, PINS=pins))
        return sync, root, paths, original

    def test_sync_rejects_malformed_rust_pin_before_writing(self):
        sync, _, paths, original = self.pin_fixture(b'invalid')
        with self.assertRaisesRegex(RuntimeError, 'assets[.]rs'):
            sync.write_pins(b'b' * 64)
        self.assertEqual(tuple(path.read_bytes() for path in paths), original)

    def test_sync_recovers_from_partial_staged_write(self):
        sync, root, paths, original = self.pin_fixture()
        write_bytes = Path.write_bytes

        def partial_write(path, data):
            if path.name.startswith('.assets.rs.'):
                write_bytes(path, data[:10])
                raise OSError('injected partial write')
            return write_bytes(path, data)

        with patch.object(Path, 'write_bytes', partial_write):
            with self.assertRaisesRegex(OSError, 'injected partial write'):
                sync.write_pins(b'b' * 64)
        self.assertEqual(tuple(path.read_bytes() for path in paths), original)
        self.assertCountEqual(root.iterdir(), paths)
        self.assertEqual(sync.write_pins(b'b' * 64), [path.name for path in paths])
        sync.verify_pins(b'b' * 64)
        self.assertCountEqual(root.iterdir(), paths)

    def test_sync_rolls_back_when_final_replace_fails(self):
        sync, root, paths, original = self.pin_fixture()
        replace = sync.os.replace

        def fail_final_replace(source, destination):
            if destination == paths[-1]:
                raise OSError('injected replace failure')
            return replace(source, destination)

        with patch.object(sync.os, 'replace', fail_final_replace):
            with self.assertRaisesRegex(OSError, 'injected replace failure'):
                sync.write_pins(b'b' * 64)
        self.assertEqual(tuple(path.read_bytes() for path in paths), original)
        self.assertCountEqual(root.iterdir(), paths)
        sync.write_pins(b'b' * 64)
        sync.verify_pins(b'b' * 64)

    def test_source_pin_matches_desktop_relay_and_offline_explorer(self):
        from nx.remote_assets import FILES, SOURCE_SHA256, source_digest
        from build import ui_source_digest
        from desktop_version import DESKTOP_VERSION
        ui = ROOT / 'src/ui'
        files = {name: (ui / ('' if name == 'tokens.css' else 'remote-mobile') / name).read_bytes()
                 for name in FILES}
        files = {name: data.replace(b'\r\n', b'\n') for name, data in files.items()}
        self.assertEqual(source_digest(files), SOURCE_SHA256)
        self.assertEqual(source_digest({name: data.replace(b'\n', b'\r\n')
                                        for name, data in files.items()}), SOURCE_SHA256)
        relay = (ROOT / 'tools/nx-relay/server.mjs').read_text(encoding='utf-8')
        self.assertIn("source.digest('hex') === '" + SOURCE_SHA256 + "'", relay)
        offline = (ROOT / f'ChatGPTnx-v{DESKTOP_VERSION}.html').read_text(encoding='utf-8')
        self.assertTrue(
            'const sourceDigest="' + ui_source_digest() + '"' in offline,
            'Regenerate the offline explorer with python -B -X utf8 tools/build_explorer.py',
        )

    def test_mobile_page_keeps_remote_workspace_contract(self):
        html = (ROOT / 'src/ui/remote-mobile/index.html').read_text(encoding='utf-8')
        for control in ('refresh', 'control', 'home', 'view', 'work', 'stage',
                        'pad', 'pointer', 'hint', 'trackpad', 'kbdSheet',
                        'overlaySheet', 'filmstripTray', 'hubShell', 'consoleShell', 'anchorDrag', 'anchorScroll', 'link', 'bar', 'pick', 'mode', 'shortcuts', 'voice', 'keyboard', 'full',
                        'end', 'choices', 'notice', 'panel'):
            self.assertIn(f'id="{control}"', html)
        for token in ('__NXV__', '__SRI_tokens.css__', '__SRI_mobile.css__', '__SRI_app.js__'):
            self.assertIn(token, html)
        order = ['work', 'stage', 'grip', 'bar', 'pick', 'keyboard', 'shortcuts', 'filmstripTray', 'trackpad']
        positions = [html.index(f'id="{name}"') for name in order]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('id="shortcutSheet"', html)
        self.assertIn('id="addShortcut"', html)
        self.assertEqual(html.count('<canvas'), 1)
        self.assertEqual(html.count('<video'), 1)
        self.assertIn('id="candidateBar"',html)
        self.assertIn('id="keyRows"',html)
        for removed in ('draftInput','btn-draft-fill','btn-draft-send','<textarea','wheelStrip','pillDrag','pillScroll'):
            self.assertNotIn(removed,html)

    def test_connected_ui_has_no_manual_control_resume(self):
        source = ROOT / 'src/ui/remote-mobile'
        for name in ('index.html', 'window.js', 'control.js', 'mobile.css'):
            contents = (source / name).read_text(encoding='utf-8')
            for removed in ('恢复控制', '恢复操控', 'id="authority"', '#authority'):
                self.assertNotIn(removed, contents)

    def test_mobile_styles_cover_themes_safe_areas_feedback_and_fullscreen(self):
        css = (ROOT / 'src/ui/remote-mobile/mobile.css').read_text(encoding='utf-8')
        for token in ('env(safe-area-inset-top)', 'env(safe-area-inset-right)',
                      'env(safe-area-inset-bottom)', 'env(safe-area-inset-left)'):
            self.assertIn(token, css)
        for token in ('button:active:not(:disabled)', 'prefers-reduced-motion',
                      'aspect-ratio > 6/5', '#screen:is(:fullscreen,.immersive)',
                      'text-wrap:balance', 'min-height:44px', 'position:absolute',
                      '(aspect-ratio > 6/5) and (width >= 400px)', 'clamp(268px,48cqw,410px)', '218px',
                      '.drag-on #anchorDrag', 'var(--surface-stroke)',
                      'var(--surface-rim)', 'var(--surface-floating)', 'height: 55%'):
            self.assertIn(token, css)
        self.assertNotIn('url(data:', css)  # CSP default-src 'self'


if __name__ == '__main__':
    unittest.main()
