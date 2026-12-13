"""ChatGPTnx entry point. Runtime data stays beside the executable."""
from pathlib import Path
import argparse
import ctypes
import json
import os
import sys
import time
if __name__ == '__main__' and os.name == 'nt':
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
from nx.storage import Paths
from nx.core import Service

SINGLE_INSTANCE_NAME = 'ChatGPTnx_SingleInstance'


def acquire_single_instance(retry_seconds=0.0, name=SINGLE_INSTANCE_NAME):
    """Create and own the single-instance mutex.

    A restarted core can be launched while the previous core still holds the
    mutex for the short time it takes to exit, so wait up to *retry_seconds*
    before giving up. Returns the handle, or None when another instance still
    owns it."""
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.CreateMutexW.restype = ctypes.c_void_p
    kernel.CreateMutexW.argtypes = [ctypes.c_void_p, ctypes.c_bool, ctypes.c_wchar_p]
    kernel.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel.CloseHandle.restype = ctypes.c_bool
    deadline = time.monotonic() + max(0.0, retry_seconds)
    while True:
        # CreateMutexW does not clear the thread's last error on success, so a
        # previous ERROR_ALREADY_EXISTS must not be mistaken for this call.
        ctypes.set_last_error(0)
        mutex = kernel.CreateMutexW(None, False, name)
        if not mutex:
            raise OSError('无法创建单实例锁')
        if ctypes.get_last_error() != 183:  # ERROR_ALREADY_EXISTS
            return mutex
        kernel.CloseHandle(mutex)
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.05)


def release_single_instance(mutex):
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel.CloseHandle(mutex)


def main():
    if os.name == 'nt':
        # Explicit AppUserModelID: Explorer binds tray/taskbar identity to it.
        # Tauri apps (Cove) get this from their bundle identifier; without one
        # Windows falls back to exe path + window class, which is less stable.
        ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID('nx.chatgptnx.app')
    parser = argparse.ArgumentParser(description='ChatGPTnx')
    parser.add_argument('--once', action='store_true', help='query once and print redacted status')
    parser.add_argument('--uninstall', action='store_true', help='open the application uninstall page')
    parser.add_argument('--home', type=Path, help='application data root; defaults beside executable')
    parser.add_argument('--selfcheck-report', type=Path, help='new diagnostic journal path (refuses to reuse an existing file)')
    parser.add_argument('--locate-task', metavar='TARGET', help='open an existing task by ID only; never send or start the service')
    parser.add_argument('--acceptance-relay', metavar='THREAD', help='explicit one-relay test; requires exactly this one active task')
    parser.add_argument('--update-ack', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--update-token', help=argparse.SUPPRESS)
    parser.add_argument('--launcher-executable', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--launcher-pid', type=int, help=argparse.SUPPRESS)
    parser.add_argument('--runtime-check-report', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--location-setup', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--location-root', type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if bool(args.update_ack) != bool(args.update_token):
        parser.error('update startup parameters must be paired')
    if args.location_setup and (not args.location_root or not args.home
                                or args.once or args.acceptance_relay or args.locate_task
                                or args.runtime_check_report):
        parser.error('location setup requires only --home and --location-root')
    if args.acceptance_relay and (not args.home or not args.selfcheck_report or args.once or args.locate_task):
        parser.error('relay acceptance requires --home and --selfcheck-report, without other actions')
    if args.locate_task:
        if not args.home or not args.selfcheck_report:
            parser.error('location check requires --home and --selfcheck-report; no message selfcheck')
        from nx.desktop_location import locate_task
        from nx.storage import atomic_bytes
        with args.selfcheck_report.open('x', encoding='utf-8') as stream:
            json.dump({'state': 'started', 'sent': False}, stream)
        home = Path(os.environ.get('CODEX_HOME', str(Path.home() / '.codex')))
        state, reason = locate_task(home, args.locate_task, args.home / '_data' / 'state.json')
        atomic_bytes(args.selfcheck_report, json.dumps(
            {'state': state, 'reason': reason, 'sent': False}).encode('utf-8'))
        return
    frozen = getattr(sys, 'frozen', False)
    root = args.home or Path(os.environ.get('CHATGPTNX_HOME') or (Path(sys.executable).parent if frozen else Path(__file__).resolve().parents[1]))
    resources = Path(getattr(sys, '_MEIPASS', root / '_wip' / 'build' / 'resources'))
    if args.runtime_check_report:
        # Build acceptance runs before the single-instance mutex and account
        # initialization, so the installed application can keep running.
        report = args.runtime_check_report.resolve()
        if (root.resolve() / '_wip') not in report.parents:
            parser.error('runtime report must be inside the isolated home/_wip')
        from nx.version import APP_VERSION
        from nx.win_compat import desktop_runtime_issue
        with report.open('x', encoding='utf-8') as stream:
            json.dump({'phase': 'dependencies'}, stream)
        from nx.storage import atomic_bytes
        result = {'version': APP_VERSION, 'runtime': str(resources),
                  'temporary': os.environ.get('TEMP', ''),
                  'launcher': str(args.launcher_executable), 'dependencies_ready': False}
        try:
            issue = desktop_runtime_issue()
            if issue:
                raise RuntimeError(issue)
            import win32api
            import webview.platforms.winforms
            from nx.backup import seal,unseal
            import cryptography
            result['backup_crypto_version'] = cryptography.__version__
            sample={'schema':1,'accounts':[{'email':'runtime-check@invalid.local','credential':None}]}
            if unseal(seal(sample,'runtime-check-password'),'runtime-check-password')!=sample:
                raise RuntimeError('backup runtime check failed')
            import zxingcpp
            from PIL import Image
            bitmap = zxingcpp.create_barcode('NX runtime check', zxingcpp.BarcodeFormat.QRCode).to_image(scale=4)
            view = memoryview(bitmap)
            with Image.frombytes('L', (view.shape[1], view.shape[0]), bytes(view)) as picture:
                codes = zxingcpp.read_barcodes(picture)
            if len(codes) != 1 or codes[0].text != 'NX runtime check':
                raise RuntimeError('authenticator image reader check failed')
            result['authenticator_reader_ready'] = True
            import zstandard
            token_sample = b'{"type":"assistant/message"}\n'
            if zstandard.ZstdDecompressor().decompress(zstandard.ZstdCompressor().compress(token_sample)) != token_sample:
                raise RuntimeError('compressed usage reader check failed')
            result['compressed_usage_ready'] = True
            required = ('panel.html', 'nx.ico', 'nx-light.ico', 'nx-dark.ico', 'switch_account.ps1',
                        'continue_in_desktop.ps1', 'ChatGPTnx.Update.exe', 'uninstall.ps1',
                        )
            from nx.remote_assets import FILES
            from nx.remote_capture import library
            from nx.remote import qr_image
            import websockets.sync.server
            import websockets.speedups
            if not all((resources / name).is_file() for name in required) or not all(
                    (resources / 'remote-mobile' / name).is_file() for name in FILES):
                raise RuntimeError('runtime resources missing')
            if not qr_image('https://example.invalid/nx').startswith('data:image/png;base64,'):
                raise RuntimeError('QR selfcheck failed')
            result['remote_version'] = websockets.__version__
            result['wgc'] = bool((resources/'nx_capture.dll').exists() and library(resources).capability())
            ctypes.windll.user32.GetThreadDpiAwarenessContext.restype = ctypes.c_void_p
            result['pmv2'] = bool(ctypes.windll.user32.AreDpiAwarenessContextsEqual(
                ctypes.c_void_p(ctypes.windll.user32.GetThreadDpiAwarenessContext()),ctypes.c_void_p(-4)))
            awareness = ctypes.c_int()
            ctypes.windll.shcore.GetProcessDpiAwareness(None,ctypes.byref(awareness))
            result['dpi_awareness'] = awareness.value
            result['dependencies_ready'] = True
        except Exception as error:
            result.update(error_type=type(error).__name__, error=str(error))
        atomic_bytes(report, json.dumps(result).encode('utf-8'))
        return
    mutex = None
    if os.name == 'nt':
        # A restarted core can arrive while the old core is still exiting.
        # print() is invisible in a winexe, so the user gets a MessageBox.
        mutex = acquire_single_instance(0.0 if args.once else 5.0)
        if mutex is None:
            if args.uninstall:
                from nx.installation import request_uninstall
                request_uninstall(root)
            elif args.once:
                print('ChatGPTnx 已在运行；请通过托盘打开。')
            elif args.location_setup:
                ctypes.windll.user32.MessageBoxW(
                    None, 'ChatGPTnx 已在运行。请先从托盘退出正在运行的程序，再重新打开下载的文件完成首次设置。',
                    'ChatGPTnx', 0x40)
            else:
                ctypes.windll.user32.MessageBoxW(
                    None, 'ChatGPTnx 已在运行；请通过托盘打开。', 'ChatGPTnx', 0x40)
            return
    elif not args.once:
        raise SystemExit('桌面应用需要 Windows + WebView2；浏览器预览请打开 demo.html。')
    if os.name == 'nt' and not (args.once or args.acceptance_relay):
        from nx.win_compat import desktop_runtime_issue
        issue = desktop_runtime_issue()
        if issue:
            ctypes.windll.user32.MessageBoxW(None, issue, 'ChatGPTnx · 运行环境', 0x10)
            raise SystemExit(1)
    launcher_executable = (args.launcher_executable or Path(sys.executable)).resolve()
    if args.launcher_executable:
        os.environ['CHATGPTNX_LAUNCHER_EXE'] = str(launcher_executable)
    paths = Paths(root, resource_root=resources)
    from nx.credentials import protect_store
    try:
        protect_store(paths)
    except Exception:
        # No error interpolation: file/OS errors may contain account filenames.
        if os.name == 'nt':
            ctypes.windll.user32.MessageBoxW(None,
                '凭据保护未完成，程序已停止。请保留现有文件，检查目录权限后重试。',
                'ChatGPTnx', 0x10)
        raise SystemExit('Credential protection failed; no service started') from None
    service = Service(paths, executable=launcher_executable,
                      update_parent_pid=args.launcher_pid,
                      location_setup=args.location_setup,
                      location_root=args.location_root)
    if args.acceptance_relay:
        from nx.acceptance import relay_once
        relay_once(service, args.acceptance_relay, args.selfcheck_report)
    elif args.once:
        service.refresh()
        while service.operation:
            time.sleep(.1)
        data = service.get_data()
        print(json.dumps({'version': data.get('version'),
                          'account_count': len(data.get('accounts', [])),
                          'current_account_detected': bool(data.get('current'))},
                         ensure_ascii=False))
    else:
        from nx.desktop import Desktop
        if frozen and not args.location_setup:
            from nx.installation import register_application
            try:register_application(launcher_executable)
            except OSError:service.log.warning('application_registration_failed')
        startup_ready = None
        if args.update_ack:
            from nx.updater import startup_ack
            startup_ready = lambda: startup_ack(root, launcher_executable, args.update_ack, args.update_token)
        if not args.location_setup and not args.uninstall:
            service.remote.start()
        try:
            Desktop(service, startup_ready=startup_ready,initial_page='uninstall' if args.uninstall else None).run()
        finally:
            service.remote.close()
    if mutex:
        release_single_instance(mutex)

if __name__ == '__main__':
    main()
