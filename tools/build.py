"""Build the single Relay application from source.

This project deliberately ships one product language, not runtime themes.
The builder never reads or overwrites accounts.txt, snapshots/ or _data/.
"""
from pathlib import Path
import json
import hashlib
import base64
import os
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / 'src' / 'ui'
BUILD_ROOT = Path(os.environ.get('NX_BUILD_ROOT', ROOT / '_wip' / 'build')).resolve()
RESOURCES = BUILD_ROOT / 'resources'
sys.path.insert(0, str(ROOT / 'src'))
from nx.design import PANEL_CONFIG as CONFIG
from nx.version import APP_VERSION
from desktop_version import DESKTOP_VERSION
from nx.account_meta import ALIAS_LIMIT
from screen_catalog import CASES

STYLES = ('tokens.css', 'common.css', 'feedback.css', 'material.css', 'remote.css')
SCRIPTS = ('material.js', 'usage.js', 'agent-marks.js', 'components.js', 'runtime.js', 'remote-mobile/notifications.js', 'preferences.js', 'feedback.js', 'views/accounts.js', 'views/resume.js', 'views/usage.js', 'views/settings.js', 'views/editors.js', 'views/onboarding.js', 'views/data-transfer.js', 'views/remote.js', 'motion.js', 'range-motion.js', 'local-motion.js', 'disclosure.js', 'vault.js', 'binding.js', 'app.js')


def ui_source_digest():
    """One fingerprint for capture and gallery, including injected native policy."""
    sources = sorted((ROOT / 'src/ui').rglob('*')) + [
        ROOT/'tools/screen_catalog.py', ROOT/'src/nx/design.py',
        ROOT/'src/nx/version.py', ROOT/'src/nx/account_meta.py',
        ROOT/'src/assets/nx-mark.svg', ROOT/'src/assets/support-alipay.png', ROOT/'tools/build.py']
    text_extensions = {'.css', '.html', '.js', '.license', '.py', '.svg'}
    digest = hashlib.sha256()
    for path in sources:
        if not path.is_file():
            continue
        data = path.read_bytes()
        if path.suffix.lower() in text_extensions:
            data = data.replace(b'\r\n', b'\n').replace(b'\r', b'\n')
        digest.update(data)
    return digest.hexdigest()


def panel(*, demo=False, proposal=None):
    cfg = {**CONFIG, 'demo': demo, 'version': DESKTOP_VERSION if demo else APP_VERSION, 'limits': {'alias': ALIAS_LIMIT}}
    width,height=CONFIG['sizes']['home']
    if proposal: raise ValueError('Only the maintained product layout is supported')
    css = f':root{{--panel-width:{width}px;--panel-height:{height}px;--list-page-size:{CONFIG["list_page_size"]};}}\n'+ '\n'.join((UI / name).read_text(encoding='utf-8') for name in STYLES)
    files = (['vendor/jsQR.js', 'demo-qr-images.js', 'demo-authenticator.js', 'demo.js', 'data-preview.js'] if demo else []) + list(SCRIPTS) + (['preview.js'] if demo else [])
    js = '\n'.join((UI / f).read_text(encoding='utf-8') for f in files)
    if demo:
        js = '/* jsQR 1.4.0\n' + (UI/'vendor/jsQR.LICENSE').read_text(encoding='utf-8').replace('*/','* /') + '\n*/\n' + js
    if not demo and ('@example.com' in js or 'function seed(' in js):
        raise RuntimeError('demonstration data leaked into production panel')
    brand = 'window.NX_BRAND_MARK='+json.dumps((ROOT/'src/assets/nx-mark.svg').read_text(encoding='utf-8').strip())+';\n'
    brand += 'window.NX_SUPPORT_QR='+json.dumps('data:image/png;base64,' + base64.b64encode((ROOT/'src/assets/support-alipay.png').read_bytes()).decode('ascii'))+';\n'
    catalog = 'window.NX_CATALOG='+json.dumps(CASES,ensure_ascii=False)+';\n' if demo else ''
    body_class = 'demo' if demo else 'live'
    return f'''<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>n× · ChatGPTnx</title><style>{css}</style></head>
<body class="{body_class}"><div id="app"></div><script>window.NX_CONFIG=Object.freeze({json.dumps(cfg, ensure_ascii=False)});\n{brand}{catalog}{js}</script></body></html>'''


def windows_version():
    """Windows file properties use the same release version as the application."""
    parts = tuple(map(int, APP_VERSION.split('.')))
    version = parts + (0,) * (4 - len(parts))
    return f'''VSVersionInfo(
  ffi=FixedFileInfo(filevers={version!r}, prodvers={version!r}, mask=0x3f,
    flags=0x0, OS=0x40004, fileType=0x1, subtype=0x0, date=(0, 0)),
  kids=[StringFileInfo([StringTable('040904b0', [
    StringStruct('FileDescription', 'ChatGPTnx'),
    StringStruct('FileVersion', '{APP_VERSION}'),
    StringStruct('InternalName', 'ChatGPTnx'),
    StringStruct('OriginalFilename', 'ChatGPTnx.exe'),
    StringStruct('ProductName', 'ChatGPTnx'),
    StringStruct('ProductVersion', '{APP_VERSION}')])]),
    VarFileInfo([VarStruct('Translation', [1033, 1200])])])
'''


def build_update_helper():
    """Compile the updater without Python so it can outlive a one-file build."""
    if os.name != 'nt':
        return None
    framework = Path(os.environ.get('WINDIR', r'C:\Windows')) / 'Microsoft.NET'
    compiler = next((path / 'csc.exe' for path in (
        framework / 'Framework64' / 'v4.0.30319',
        framework / 'Framework' / 'v4.0.30319') if (path / 'csc.exe').is_file()), None)
    extensions = next((path / 'System.Web.Extensions.dll' for path in (
        framework / 'Framework64' / 'v4.0.30319',
        framework / 'Framework' / 'v4.0.30319') if (path / 'System.Web.Extensions.dll').is_file()), None)
    if not compiler or not extensions:
        raise RuntimeError('Microsoft .NET Framework compiler is required to build the updater')
    output = RESOURCES / 'ChatGPTnx.Update.exe'
    command = [str(compiler), '/nologo', '/target:exe', '/optimize+',
               '/out:' + str(output), '/r:' + str(extensions),
               str(ROOT / 'src' / 'update_common.cs'), str(ROOT / 'src' / 'update_helper.cs')]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, encoding='utf-8', errors='replace')
    if result.returncode:
        raise RuntimeError('Updater compilation failed:\n' + result.stdout[-4000:])
    return output


def check_mobile_assets(folder, relay):
    from nx.remote_assets import FILES, SOURCE_SHA256, source_digest
    if {p.name for p in folder.iterdir()} != set(FILES):
        raise RuntimeError('Unexpected mobile asset set')
    digest = source_digest({n:(folder/n).read_bytes() for n in FILES})
    if digest != SOURCE_SHA256 or "source.digest('hex') === '"+digest+"'" not in relay.read_text(encoding='utf-8'):
        raise RuntimeError('Mobile assets disagree with desktop or relay pin. Review tools/nx-relay/README.md.')


def build():
    RESOURCES.mkdir(parents=True, exist_ok=True)
    (RESOURCES / 'panel.html').write_text(panel(demo=False), encoding='utf-8')
    (RESOURCES / 'demo.html').write_text(panel(demo=True), encoding='utf-8')
    (RESOURCES / 'version.txt').write_text(windows_version(), encoding='utf-8')
    (RESOURCES / 'nx.ico').write_bytes((ROOT / 'src' / 'assets' / 'nx.ico').read_bytes())
    import sys
    sys.path.insert(0,str(ROOT/'src'))
    from nx.remote_assets import FILES
    from build_capture import build_capture
    mobile = RESOURCES/'remote-mobile'
    mobile.mkdir(exist_ok=True)
    for name in FILES:
        folder = ROOT/'src/ui' if name=='tokens.css' else ROOT/'src/ui/remote-mobile'
        (mobile/name).write_bytes((folder/name).read_bytes())
    check_mobile_assets(mobile, ROOT/'tools/nx-relay/server.mjs')
    build_capture(RESOURCES)
    from build_webrtc import build_webrtc
    build_webrtc(RESOURCES)
    for theme in ('light', 'dark'):
        (RESOURCES / f'nx-{theme}.ico').write_bytes((ROOT/'src/assets'/f'nx-{theme}.ico').read_bytes())
    (RESOURCES / 'switch_account.ps1').write_bytes((ROOT / 'src' / 'switch_account.ps1').read_bytes())
    (RESOURCES / 'continue_in_desktop.ps1').write_bytes((ROOT / 'src' / 'continue_in_desktop.ps1').read_bytes())
    (RESOURCES / 'uninstall.ps1').write_bytes((ROOT / 'src' / 'uninstall.ps1').read_bytes())
    helper = build_update_helper()
    from build_backdrop import build_backdrop
    build_backdrop(RESOURCES/'ChatGPTnx.Backdrop.dll')
    if helper:
        print('Built independent Windows updater')
    print('Built ChatGPTnx resources')


if __name__ == '__main__':
    build()
