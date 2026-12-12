"""Windows tray, native hotkeys and one reusable WebView2 window."""
from __future__ import annotations
import ctypes
import hashlib
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from .design import PANEL_CONFIG as DEFAULT_CONFIG
from .win_compat import window_dpi

CHATGPT_DEFAULT_AUMID = 'OpenAI.Codex_2p2nqsd0c76g0!App'
RUN_KEY = r'Software\Microsoft\Windows\CurrentVersion\Run'


def due_reset_expiry_notices(accounts, seen, now):
    """One reminder per available credit at the nearest 7/3/1-day milestone."""
    due = []
    for account in accounts:
        if not account.get('ok') or not isinstance(account.get('email'), str):
            continue
        fetched = account.get('fetched_at')
        if type(fetched) not in (int, float) or not 0 <= now - fetched <= 1800:
            continue
        bank = account.get('banked_resets')
        if not isinstance(bank, dict) or not bank.get('available_count'):
            continue
        items = bank.get('items')
        if not isinstance(items, list):
            continue
        for item in items:
            if not isinstance(item, dict) or item.get('status') != 'available' or not item.get('expires_known'):
                continue
            expiry = item.get('expires_at')
            if type(expiry) is not int or not 0 < expiry - now <= 7 * 86400:
                continue
            days = 1 if expiry - now <= 86400 else 3 if expiry - now <= 3 * 86400 else 7
            identity = '|'.join(str(value) for value in (
                account['email'], item.get('granted_at'), expiry, item.get('reset_type'), days))
            key = hashlib.sha256(identity.encode('utf-8')).hexdigest()
            if key not in seen:
                due.append((key, account.get('alias') or account['email'].split('@')[0], days, expiry))
    return due


def system_prefers_dark() -> bool:
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER,
                            r'Software\Microsoft\Windows\CurrentVersion\Themes\Personalize') as key:
            return int(winreg.QueryValueEx(key, 'AppsUseLightTheme')[0]) == 0
    except (OSError, ValueError, TypeError, ImportError):
        return False


def chatgpt_running() -> bool:
    """True while the ChatGPT desktop app (ChatGPT.exe) is running.

    Toolhelp snapshot walk, cached for a few seconds: get_data() is polled.
    """
    now = time.time()
    cached = getattr(chatgpt_running, '_cache', None)
    if cached and now - cached[0] < 4:
        return cached[1]
    found = False
    try:
        if os.name == 'nt':
            k32 = ctypes.windll.kernel32
            TH32CS_SNAPPROCESS = 0x02
            class PE32(ctypes.Structure):
                _fields_ = [('dwSize', wt.DWORD), ('cntUsage', wt.DWORD), ('th32ProcessID', wt.DWORD),
                            ('th32DefaultHeapID', ctypes.POINTER(ctypes.c_ulong)), ('th32ModuleID', wt.DWORD),
                            ('cntThreads', wt.DWORD), ('th32ParentProcessID', wt.DWORD), ('pcPriClassBase', wt.LONG),
                            ('dwFlags', wt.DWORD), ('szExeFile', wt.WCHAR * 260)]
            # HANDLE is pointer-sized on Win64; ctypes otherwise truncates it.
            k32.CreateToolhelp32Snapshot.argtypes = [wt.DWORD, wt.DWORD]
            k32.CreateToolhelp32Snapshot.restype = wt.HANDLE
            k32.Process32FirstW.argtypes = [wt.HANDLE, ctypes.POINTER(PE32)]
            k32.Process32FirstW.restype = wt.BOOL
            k32.Process32NextW.argtypes = [wt.HANDLE, ctypes.POINTER(PE32)]
            k32.Process32NextW.restype = wt.BOOL
            k32.CloseHandle.argtypes = [wt.HANDLE]
            snap = k32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            if snap and snap != ctypes.c_void_p(-1).value:
                entry = PE32()
                entry.dwSize = ctypes.sizeof(PE32)
                ok = k32.Process32FirstW(snap, ctypes.byref(entry))
                while ok:
                    if entry.szExeFile.lower() == 'chatgpt.exe':
                        found = True
                        break
                    ok = k32.Process32NextW(snap, ctypes.byref(entry))
                k32.CloseHandle(snap)
    except Exception:
        found = False
    chatgpt_running._cache = (now, found)
    return found


def chatgpt_foreground() -> bool:
    """Only reclaim focus when the desktop app itself took the foreground."""
    if os.name != 'nt':
        return False
    k32, u32 = ctypes.windll.kernel32, ctypes.windll.user32
    u32.GetForegroundWindow.restype = ctypes.c_void_p
    hwnd = u32.GetForegroundWindow()
    if not hwnd:
        return False
    pid = wt.DWORD()
    u32.GetWindowThreadProcessId.argtypes = [ctypes.c_void_p, ctypes.POINTER(wt.DWORD)]
    u32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    k32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
    k32.OpenProcess.restype = ctypes.c_void_p
    k32.CloseHandle.argtypes = [ctypes.c_void_p]
    handle = k32.OpenProcess(0x1000, False, pid.value)
    if not handle:
        return False
    try:
        name = ctypes.create_unicode_buffer(32768)
        length = wt.DWORD(len(name))
        k32.QueryFullProcessImageNameW.argtypes = [ctypes.c_void_p, wt.DWORD,
                                                     wt.LPWSTR, ctypes.POINTER(wt.DWORD)]
        k32.QueryFullProcessImageNameW.restype = wt.BOOL
        if not k32.QueryFullProcessImageNameW(handle, 0, name, ctypes.byref(length)):
            return False
        return Path(name.value).name.lower() == 'chatgpt.exe'
    finally:
        k32.CloseHandle(handle)


def launch_chatgpt():
    """Ask the Windows shell to activate ChatGPT as an independent application."""
    neutral_cwd = os.environ.get('WINDIR') or os.environ.get('SystemRoot')
    aumid = getattr(launch_chatgpt, '_aumid', None)
    if not aumid:
        aumid = CHATGPT_DEFAULT_AUMID
        try:
            result = subprocess.run(['powershell.exe', '-NoLogo', '-NoProfile', '-NonInteractive',
                                     '-ExecutionPolicy', 'Bypass', '-Command',
                                     "(Get-StartApps | Where-Object { $_.Name -eq 'ChatGPT' } "
                                     "| Select-Object -First 1).AppID"],
                                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                    timeout=20, creationflags=0x08000000, cwd=neutral_cwd)
            found = result.stdout.decode('utf-8', errors='replace').strip()
            if found:
                aumid = found
                launch_chatgpt._aumid = aumid
        except Exception:
            pass
    subprocess.Popen(['explorer.exe', f'shell:AppsFolder\\{aumid}'],
                     creationflags=0x08000000, cwd=neutral_cwd)  # shell owns the app lifetime
    return {'ok': True}


def set_autostart(enable: bool):
    """Register/unregister HKCU Run. Command always targets the frozen exe when
    deployed; source runs register pythonw with the entry script."""
    import winreg
    try:
        if enable:
            if getattr(sys, 'frozen', False):
                executable = Path(os.environ.get('CHATGPTNX_LAUNCHER_EXE', sys.executable))
                command = f'"{executable}"'
            else:
                script = Path(__file__).resolve().parents[1] / 'chatgptnx.py'
                pythonw = Path(sys.executable).with_name('pythonw.exe')
                command = f'"{pythonw}" "{script}"'
            with winreg.CreateKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
                winreg.SetValueEx(key, 'ChatGPTnx', 0, winreg.REG_SZ, command)
        else:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_WRITE) as key:
                winreg.DeleteValue(key, 'ChatGPTnx')
    except OSError as error:
        return {'ok': False, 'error': f'开机自启设置失败：{type(error).__name__}'}
    return {'ok': True}


class MonitorInfo(ctypes.Structure):
    _fields_ = [('cbSize', wt.DWORD), ('rcMonitor', wt.RECT), ('rcWork', wt.RECT),
                ('dwFlags', wt.DWORD), ('szDevice', wt.WCHAR * 32)]


def popup_position(icon, work, monitor, size, gap=8, margin=8):
    """Place a popup next to a tray icon, independent of taskbar edge.

    All inputs and the returned coordinates are physical pixels. Keeping this
    calculation pure makes multi-monitor/DPI edge cases testable without a
    live Explorer process.
    """
    il, it, ir, ib = icon
    wl, wt_, wr, wb = work
    ml, mt, mr, mb = monitor
    width, height = size
    if wb < mb:
        edge = 'bottom'
    elif wt_ > mt:
        edge = 'top'
    elif wl > ml:
        edge = 'left'
    elif wr < mr:
        edge = 'right'
    else:
        cx, cy = (il + ir) / 2, (it + ib) / 2
        edge = min({'left': abs(cx - ml), 'right': abs(mr - cx),
                    'top': abs(cy - mt), 'bottom': abs(mb - cy)}, key=lambda key: {
                        'left': abs(cx - ml), 'right': abs(mr - cx),
                        'top': abs(cy - mt), 'bottom': abs(mb - cy)}[key])
    if edge == 'bottom':
        x, y = round((il + ir - width) / 2), it - gap - height
    elif edge == 'top':
        x, y = round((il + ir - width) / 2), ib + gap
    elif edge == 'left':
        x, y = ir + gap, round((it + ib - height) / 2)
    else:
        x, y = il - gap - width, round((it + ib - height) / 2)
    x = max(wl + margin, min(x, wr - width - margin))
    y = max(wt_ + margin, min(y, wb - height - margin))
    return x, y


def folder_dialog_directory(recommended):
    """Start the native folder dialog at a folder that exists on this machine.

    The product suggests D:\\ChatGPTnx on any machine, but a missing path makes
    WinForms fall back unpredictably (typically D:\\ even without a D: drive).
    Start at the recommendation when it exists, else its nearest existing
    ancestor (the drive root for a future D: folder, the user profile for the
    default profile path), then the user profile and current directory. Never
    return a string the shell cannot resolve; the caller omits the option then."""
    for candidate in (recommended, Path.home(), Path.cwd()):
        try:
            path = Path(candidate) if candidate else None
        except (TypeError, OSError, ValueError):
            continue
        while path is not None and not path.is_dir():
            parent = path.parent
            path = parent if parent != path else None
        if path is not None:
            return str(path)
    return None


def promote_tray_icon():
    """Win11 keeps per-exe tray placement under HKCU\\...NotifyIconSettings; a
    new executable defaults to the hidden overflow area. Self-promote our entry
    to the visible tray (IsPromoted=1), retrying while Explorer registers the
    freshly created icon. Same mechanism Cove uses."""
    if not getattr(sys, 'frozen', False):
        return  # source runs share python.exe; never touch other tools' entries
    import winreg
    my_exe = str(Path(sys.executable).resolve()).lower()

    def attempt() -> int:
        found = 0
        try:
            parent = winreg.OpenKey(winreg.HKEY_CURRENT_USER, r'Control Panel\NotifyIconSettings')
        except OSError:
            return 0
        index = 0
        while True:
            try:
                sub = winreg.EnumKey(parent, index)
                index += 1
            except OSError:
                break
            try:
                with winreg.OpenKey(parent, sub, 0, winreg.KEY_READ | winreg.KEY_WRITE) as key:
                    try:
                        exe = str(winreg.QueryValueEx(key, 'ExecutablePath')[0]).lower()
                    except OSError:
                        continue
                    if exe != my_exe:
                        continue
                    try:
                        current = int(winreg.QueryValueEx(key, 'IsPromoted')[0] or 0)
                    except OSError:
                        current = 0
                    if not current:
                        winreg.SetValueEx(key, 'IsPromoted', 0, winreg.REG_DWORD, 1)
                    found += 1
            except OSError:
                continue
        return found

    for delay in (2, 4, 8, 15):
        time.sleep(delay)
        if attempt():
            return


def _find_hwnd():
    """Return the ChatGPTnx HWND without truncating it on 64-bit Windows."""
    if os.name != 'nt':
        return None
    user32 = ctypes.windll.user32
    user32.FindWindowW.restype = ctypes.c_void_p
    user32.FindWindowW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p]
    return user32.FindWindowW(None, 'ChatGPTnx')

class Hotkeys:
    def __init__(self, callback, report):
        self.callback, self.report = callback, report
        self.thread = None
        self.thread_id = None
        self.signature = None
        self.lock = threading.Lock()
        self.ready = threading.Event()

    def configure(self, assignments):
        signature = tuple((email, shortcut) for email, shortcut in assignments if shortcut)
        with self.lock:
            if signature == self.signature:
                return
            if self.thread and self.thread.is_alive():
                self.ready.wait(2)
                if self.thread_id:
                    ctypes.windll.user32.PostThreadMessageW(self.thread_id, 0x0012, 0, 0)
                self.thread.join(2)
                if self.thread.is_alive():
                    return
            self.signature = signature
            self.ready.clear()
            self.thread = threading.Thread(target=self._loop, args=(signature,), daemon=True)
            self.thread.start()

    def _loop(self, assignments):
        user = ctypes.windll.user32
        self.thread_id = ctypes.windll.kernel32.GetCurrentThreadId()
        msg = wt.MSG()
        user.PeekMessageW(ctypes.byref(msg), None, 0, 0, 0)
        self.ready.set()
        registered = {}
        try:
            for ident, (email, shortcut) in enumerate(assignments, 1):
                parts = shortcut.split('+')
                modifier = 0x4000 | sum({'alt': 1, 'ctrl': 2, 'shift': 4}[part] for part in parts[:-1])
                if user.RegisterHotKey(None, ident, modifier, ord(parts[-1])):
                    registered[ident] = email
            self.report({email: ident in registered for ident, (email, _) in enumerate(assignments, 1)})
            while user.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
                if msg.message == 0x0312 and int(msg.wParam) in registered:
                    self.callback(registered[int(msg.wParam)])
        finally:
            for ident in registered:
                user.UnregisterHotKey(None, ident)

    def close(self):
        if self.thread_id:
            ctypes.windll.user32.PostThreadMessageW(self.thread_id, 0x0012, 0, 0)

class Bridge:
    def __init__(self, service, host):
        self._service, self._host = service, host
        from .credential_import import CredentialImport
        self._credential_import = CredentialImport(service)
    def get_data(self, initial=False):
        data = self._service.get_data()
        if initial:
            data['agent_usage'] = self._service.multi_agent_usage.cached_report()
        return data
    def get_diagnostics(self): return self._service.get_diagnostics()
    def retry_query(self, email): return self._service.retry_query(email)
    def dismiss_error(self, error_id): return self._service.dismiss_error(error_id)
    def get_resume_details(self): return self._service.get_resume_details()
    def clear_resume_history(self): return self._service.clear_resume_history()
    def mark_resume_seen(self, session_id): return self._service.mark_resume_seen(session_id)
    def retry_resume_task(self, session_id, thread_id):
        return self._service.retry_resume_task(session_id, thread_id)
    def open_resume_task(self, thread_id):
        from .desktop_resume import THREAD_ID, navigate_existing_task
        if not THREAD_ID.fullmatch(str(thread_id)):
            return {'ok': False, 'error': '任务编号不合法'}
        items = [item for session in self._service.get_resume_details() for item in session['items']]
        matched = next((item for item in items if item['thread_id'] == thread_id or
                        (item.get('is_subagent') and item.get('parent_thread_id') == thread_id)), None)
        if not matched:
            return {'ok': False, 'error': '任务记录已过期'}
        if matched.get('is_subagent'):
            thread_id = matched.get('parent_thread_id')
            if not THREAD_ID.fullmatch(str(thread_id)):
                return {'ok': False, 'error': '无法确认所属主任务，请在桌面端查看'}
        if not self._service.desktop_gate.acquire(blocking=False):
            return {'ok': False, 'error': '正在切换或接续，请稍后打开'}
        try:
            return navigate_existing_task(self._service.paths.home,
                                          self._service.paths.desktop_resume_ps1, thread_id,
                                          self._service.paths.data / 'state.json')
        finally:
            self._service.desktop_gate.release()
    def refresh(self): return self._service.refresh()
    def refresh_one(self, email): return self._service.refresh(email)
    def switch(self, email): return self._service.switch(email)
    def relay(self, email=None): return self._service.relay(email)
    def remove(self, email): return self._service.remove(email)
    def add_start(self, email=None): return self._service.add_start(email)
    def adopt_current(self): return self._service.adopt_current()
    def choose_program_folder(self): return self._host.choose_program_folder()
    def keep_current_location(self): return self._service.keep_current_location()
    def install_location(self, target): return self._service.install_location(target)
    def add_cancel(self): return self._service.add_cancel()
    def add_finish(self): return self._service.add_finish()
    def reauth_start(self, email): return self._service.reauth_start(email)
    def reauth_cancel(self): return self._service.reauth_cancel()
    def reauth_finish(self): return self._service.reauth_finish()
    def vault_secret(self, payload): return self._service.vault_secret(payload)
    def vault_import(self, payload): return self._service.vault_import(payload)
    def vault_forget(self, payload): return self._service.vault_forget(payload)
    def vault_save(self, payload): return self._service.vault_save(payload)
    def vault_fill_preview(self, payload): return self._service.vault_fill_preview(payload)
    def vault_fill_apply(self, payload): return self._service.vault_fill_apply(payload)
    def vault_open_exchange(self, payload): return self._service.vault_open_exchange(payload)
    def authenticator_preview(self, payload): return self._service.authenticator_preview(payload)
    def authenticator_commit(self, payload): return self._service.authenticator_commit(payload)
    def authenticator_cancel(self, token=None): return self._service.authenticator_cancel(token)
    def authenticator_choose(self):
        chosen = self._host.choose_authenticator_images()
        if not chosen.get('ok') or chosen.get('cancelled'):
            return chosen
        return self._service.authenticator_preview({'paths': chosen['paths']})
    def mfa_preview(self, payload): return self._service.mfa_preview(payload)
    def mfa_choose(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        chosen = self._host.choose_authenticator_images()
        if not chosen.get('ok') or chosen.get('cancelled'):
            return chosen
        return self._service.mfa_preview_images({'email': payload.get('email'), 'paths': chosen['paths']})

    def mfa_clipboard(self, payload):
        from PIL import Image, ImageGrab
        payload = payload if isinstance(payload, dict) else {}
        try:
            picture = ImageGrab.grabclipboard()
        except OSError:
            return {'ok': False, 'error': '剪贴板暂时无法读取，请重试'}
        email = payload.get('email')
        if isinstance(picture, Image.Image):
            with picture:
                return self._service.mfa_preview_images({'email': email, 'paths': [picture]})
        if isinstance(picture, list) and picture:
            return self._service.mfa_preview_images({'email': email, 'paths': picture})
        return {'ok': False, 'error': '剪贴板中没有截图，请先复制截图'}

    def mfa_commit(self, payload): return self._service.mfa_commit(payload)
    def mfa_cancel(self, payload): return self._service.mfa_cancel(payload)
    def read_account_clipboard(self):
        import win32clipboard
        from win32con import CF_UNICODETEXT
        try:
            win32clipboard.OpenClipboard()
            try:
                text = win32clipboard.GetClipboardData(CF_UNICODETEXT)
                if isinstance(text, str) and len(text) <= 8192:
                    return text
            finally:
                win32clipboard.CloseClipboard()
        except OSError:
            pass
        return ''

    def copy_text(self, text):
        if not isinstance(text, str) or not text or '\x00' in text:
            return {'ok': False, 'error': '没有可复制的内容'}
        try:
            import win32clipboard
            from win32con import CF_UNICODETEXT
            form = self._host._form()
            if not form or not form.IsHandleCreated:
                return {'ok': False, 'error': '剪贴板暂时无法使用，请重试'}
            win32clipboard.OpenClipboard(form.Handle.ToInt64())
            try:
                win32clipboard.EmptyClipboard()
                win32clipboard.SetClipboardText(text, CF_UNICODETEXT)
            finally:
                win32clipboard.CloseClipboard()
        except Exception:
            return {'ok': False, 'error': '剪贴板暂时无法使用，请重试'}
        return {'ok': True}

    def check_update(self): return self._service.check_update()
    def open_github(self):
        try:
            from .updater import REPOSITORY
            os.startfile('https://github.com/' + REPOSITORY)
            return {'ok': True}
        except OSError:
            return {'ok': False, 'error': '未能打开浏览器，请稍后重试'}
    def download_update(self): return self._service.download_update()
    def cancel_update_download(self): return self._service.cancel_update_download()
    def install_update(self):
        result = self._service.install_update()
        if result.get('ok'):
            self._host.shutdown_for_update()
        return result
    def _backup_call(self, method, *args):
        try:
            with self._service.backup_lock:
                return getattr(self._service.backups, method)(*args)
        except ValueError as error:
            return {'ok':False,'error':str(error)}
        except Exception:
            return {'ok':False,'error':'备份操作未完成，请检查文件后重试'}
    def backup_info(self): return self._backup_call('info')
    def backup_choose(self):
        chosen=self._host.choose_backup_file(False)
        if not chosen.get('ok') or chosen.get('cancelled'):return chosen
        return self._backup_call('select',chosen['path'])
    def backup_unlock(self,password): return self._backup_call('unlock',password)
    def backup_clear(self): return self._backup_call('clear')
    def backup_import(self,options): return self._backup_call('import_selected',options)
    def _credential_import_call(self, method, *args):
        from .credential_import import ImportProblem
        try:
            with self._service.backup_lock:
                return getattr(self._credential_import, method)(*args)
        except ImportProblem as error:
            return {'ok': False, 'error': str(error)}
        except Exception:
            return {'ok': False, 'error': '凭据导入未完成，请重试'}

    def credential_import_choose(self):
        chosen = self._host.choose_credential_files()
        if not chosen.get('ok') or chosen.get('cancelled'):
            return chosen
        return self._credential_import_call('review', chosen['paths'])

    def credential_import_save(self):
        return self._credential_import_call('save')

    def credential_import_clear(self):
        return self._credential_import_call('clear')

    # ---- one account, from its own detail page -------------------------
    def _account_transfer(self, method, payload):
        payload = payload if isinstance(payload, dict) else {}
        try:
            with self._service.backup_lock:
                return getattr(self._service, method)(payload)
        except Exception:
            return {'ok': False, 'error': '操作未完成，请重试'}

    def _save_account_file(self, text, filename, file_type):
        chosen = self._host.choose_export_file(filename, file_type)
        if not chosen.get('ok') or chosen.get('cancelled'):
            return chosen
        from pathlib import Path
        from .storage import atomic_bytes
        path = Path(chosen['path'])
        try:
            atomic_bytes(path, str(text).encode('utf-8'), private=True)
        except OSError:
            return {'ok': False, 'error': '文件未能保存，请换个位置重试'}
        return {'ok': True, 'filename': path.name}

    def account_export_credential(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        result = self._account_transfer('account_credential_text', payload)
        if not result.get('ok'):
            return result
        from .account_transfer import filename
        return self._save_account_file(result['document'],
                                       filename(payload.get('email'), 'json'), '登录凭据 (*.json)')

    def account_copy_login(self, payload):
        result = self._account_transfer('account_login_line', payload)
        if not result.get('ok'):
            return result
        return self.copy_text(result['text'])

    def account_save_login(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        result = self._account_transfer('account_login_line', payload)
        if not result.get('ok'):
            return result
        from .account_transfer import filename
        return self._save_account_file(result['text'],
                                       filename(payload.get('email'), 'txt'), '文本文件 (*.txt)')

    def account_import_login(self, payload):
        return self._account_transfer('account_import_login', payload)

    def account_import_credential(self, payload):
        payload = dict(payload) if isinstance(payload, dict) else {}
        chosen = self._host.choose_credential_files()
        if not chosen.get('ok') or chosen.get('cancelled'):
            return chosen
        payload['paths'] = chosen['paths']
        return self._account_transfer('account_import_credential', payload)

    def backup_export(self,options,password):
        chosen=self._host.choose_backup_file(True)
        if not chosen.get('ok') or chosen.get('cancelled'):return chosen
        return self._backup_call('export',chosen['path'],options,password)
    def uninstall_app(self,keep=True):
        try:
            from .installation import start_uninstall
            result=start_uninstall(self._service,keep)
        except ValueError as error:return {'ok':False,'error':str(error)}
        except Exception:return {'ok':False,'error':'卸载准备未完成，请重试'}
        if result.get('ok'):self._host.shutdown_for_update()
        return result
    def set_account_hotkey(self, email, shortcut=None): return self._service.set_account_hotkey(email, shortcut)
    def set_relay_pick(self, email=None): return self._service.set_relay_pick(email)
    def cancel_relay_pick(self, email): return self._service.cancel_relay_pick(email)
    def consume_reset(self, email, credit_id, request_id):
        return self._service.consume_reset(email, credit_id, request_id)
    def set_auto_relay_account(self, email, enabled): return self._service.set_auto_relay_account(email, enabled)
    def set_early_anchor_account(self, email, enabled): return self._service.set_early_anchor_account(email, enabled)
    def set_preferences(self, changes):
        if not isinstance(changes, dict):
            return {'ok': False, 'error': '设置格式不合法'}
        changes = dict(changes)
        autostart = changes.pop('autostart', None)
        if autostart is not None and type(autostart) is not bool:
            return {'ok': False, 'error': '开机自启需要布尔值'}
        result = self._service.set_preferences(changes)
        if not result.get('ok'):
            return result
        if autostart is not None:
            result = set_autostart(bool(autostart))
            if result.get('ok'):
                self._service.state.setting(autostart=bool(autostart))
                self._service.notify()
        return result
    def remote_connection(self, action='status', payload=None):
        remote = self._service.remote
        if action == 'export-wifi-certificate':
            selected = self._host.choose_wifi_certificate()
            if not selected.get('path'):
                return {**remote.request(desktop_running=chatgpt_running()),
                        **({'error': selected['error']} if selected.get('error') else {})}
            payload = selected
        return remote.request(action, payload, desktop_running=chatgpt_running())

    def launch_chatgpt(self):
        return launch_chatgpt()
    def chatgpt_status(self):
        return {'running': chatgpt_running()}
    def update_account_meta(self, email, changes):
        return self._service.update_account_meta(email, changes)

    def set_account_meta(self, email, alias='', subscription_date=None):
        return self._service.set_account_meta(email, alias, subscription_date)
    def get_usage(self, email, force=False): return self._service.get_usage(email, force)
    def read_usage(self, email): return self._service.read_usage(email)
    def get_archives(self): return self._service.get_archives()
    def restore(self, key): return self._service.restore(key)
    def get_usage_all(self, force=False): return self._service.get_usage_all(force)
    def read_usage_all(self, days=30): return self._service.read_usage_all(days)
    def read_agent_usage(self, days=30, platform='all', account=None, force=False, include_activity=True):
        return self._service.read_agent_usage(days, platform, account, force, include_activity)
    def refresh_usage_scope(self, email=None): return self._service.refresh_usage_scope(email)
    def get_subscription(self, email, force=False): return self._service.get_subscription(email, force)
    def resize_panel(self, view='home'):
        if view not in ('home', 'workspace'):
            return {'ok': False, 'error': '窗口状态不合法'}
        self._host.view = view
        self._host.layout()
        return {'ok': True}
    def native_appearance(self, appearance, material='glass'):
        if appearance not in ('light', 'dark') or material not in ('glass', 'solid'):
            return {'ok': False}
        self._host._dispatch_ui(lambda: self._host._set_native_appearance(appearance, material))
        return {'ok': True}
    def set_panel_focus_guard(self, add_account_open, credentials_expanded, revision):
        if type(add_account_open) is not bool or type(credentials_expanded) is not bool or type(revision) is not int:
            return {'ok': False}
        queued = self._host._dispatch_ui(
            lambda: self._host._set_panel_focus_guard(add_account_open, credentials_expanded, revision))
        return {'ok': queued}
    def hide(self, reason='user'):
        self._host.hide(reason=reason)
        return {'ok': True}
    def quit(self):
        self._host.quit()
        return {'ok': True}

class Desktop:
    def __init__(self, service, startup_ready=None, initial_page=None):
        self.service = service
        self.initial_page = initial_page
        self.window = None
        self.native_dialog = False
        self.icon = None
        self.visible = False
        self.view = 'home'
        self._shown_at = 0.0
        self.config = DEFAULT_CONFIG
        self.closing = False
        self.ready = threading.Event()
        self.last_layout = None
        self.last_notice = None
        self.last_auto_relay = None
        self.noticed = set()  # dedupe keys for one-shot balloon notices
        self._add_ready_seen = False
        self._login_flow = None
        self._login_result_seen = None
        self.startup_ready = startup_ready
        self._corner_edges = None
        self._corner_form = None
        self._native_appearance = None
        self._native_material = None
        self._window_material = None
        self._hide_token = 0  # show() invalidates pending blur-confirm timers
        self._add_account_open = False
        self._credentials_expanded = False
        self._focus_guard_revision = 0
        self._relay_restore = None
        self._relay_pinned = False
        self.tray_monitor = None  # HMONITOR remembered from the last tray click
        self.changed = threading.Event()
        self.hotkeys = Hotkeys(self.hotkey_switch, self.registered)
        self.service.listeners.append(self._on_service_change)

    def _on_service_change(self):
        self.changed.set()
        flow = self._login_workflow()
        if flow != getattr(self, '_login_flow', None):
            previous = getattr(self, '_login_flow', None)
            self._login_flow = flow
            if self.visible:
                if flow:
                    self._dispatch_ui(lambda: self._set_panel_topmost(True) if self.visible else None)
                elif previous and not self._relay_restore:
                    self._dispatch_ui(lambda: self._set_panel_topmost(False)
                                      if self.visible and not self._credentials_expanded else None)
        operation = self.service.operation
        if (operation and operation.get('kind') == 'switch' and self.visible
                and not self._relay_restore):
            self._relay_restore = {'id': operation['id'], 'visible': True,
                                   'scheduled': False, 'pinned': False}
        guard = self._relay_restore
        if not guard:
            return
        if operation and operation.get('id') == guard['id']:
            return
        result = self.service.last_result
        if result and result.get('id') == guard['id']:
            guard['result_ok'] = result.get('ok')
            guard['session_id'] = result.get('resume_session_id')
        if guard.get('result_ok'):
            session_id = guard.get('session_id')
            if not session_id:
                self.hide(reason='complete')
                return
            with self.service.resumer.lock:
                session = next((item for item in self.service.resumer.sessions
                                if item['id'] == session_id), None)
                phase = session.get('phase') if session else None
            if phase == 'done' or session is None:
                self.hide(reason='complete')
                return
        if guard['scheduled']:
            return
        guard['scheduled'] = True
        guard['deadline'] = time.monotonic() + 8
        timer = threading.Timer(1.8, self._restore_after_relay, args=(guard['id'],))
        timer.daemon = True
        timer.start()

    def registered(self, status):
        self.service.hotkey_status = status
        self.service.notify()

    def hotkey_switch(self, email):
        # Use the same coordinator as the button: an interruptible refresh
        # yields to a deliberate switch; another account transaction does not.
        result = self.service.switch(email)
        if not result.get('ok') and self.icon:
            self.icon.notify(result.get('error', '暂时无法切换'), 'ChatGPTnx')

    def choose_program_folder(self):
        try:
            import webview
            directory = folder_dialog_directory(self.service._recommended_location())
            options = {'directory': directory} if directory else {}
            result = self.window.create_file_dialog(webview.FOLDER_DIALOG, **options)
        except Exception:
            return {'ok': False, 'error': '无法打开文件夹选择'}
        path = result[0] if result else None
        return {'ok': True, 'path': str(path) if path else None}

    def choose_authenticator_images(self):
        return self._choose_files('二维码图片 (*.png;*.jpg;*.jpeg;*.webp;*.bmp)', '无法打开二维码图片选择')

    def choose_credential_files(self):
        return self._choose_files('登录凭据 (*.json)', '无法打开凭据文件选择')

    def choose_export_file(self, filename, file_type):
        self.native_dialog = True
        try:
            import webview
            result = self.window.create_file_dialog(webview.SAVE_DIALOG,
                save_filename=str(filename), file_types=(str(file_type),))
            path = result if isinstance(result, str) else result[0] if result else None
            return {'ok': True, 'path': str(path)} if path else {'ok': True, 'cancelled': True}
        except Exception:
            return {'ok': False, 'error': '无法打开保存文件选择'}
        finally:
            self.native_dialog = False

    def _choose_files(self, file_type, error):
        self.native_dialog = True
        try:
            import webview
            result = self.window.create_file_dialog(webview.OPEN_DIALOG, allow_multiple=True,
                file_types=(file_type,))
            if not result:
                return {'ok': True, 'cancelled': True}
            return {'ok': True, 'paths': [result] if isinstance(result, str) else list(result)}
        except Exception:
            return {'ok': False, 'error': error}
        finally:
            self.native_dialog = False

    def choose_wifi_certificate(self):
        self.native_dialog = True
        try:
            import webview
            result = self.window.create_file_dialog(webview.SAVE_DIALOG, save_filename='ChatGPTnx-WiFi.cer',
                                                    file_types=('Wi-Fi 证书 (*.cer)',))
            path = result if isinstance(result,str) else result[0] if result else None
            return {'path':str(path)} if path else {}
        except Exception:
            return {'error':'无法保存 Wi-Fi 证书'}
        finally:
            self.native_dialog = False

    def choose_backup_file(self,save):
        self.native_dialog=True
        try:
            import webview
            from datetime import date
            options={'file_types':('NX 备份 (*.nxbackup)',)}
            if save:options['save_filename']='ChatGPTnx-'+date.today().isoformat()+'.nxbackup'
            result=self.window.create_file_dialog(webview.SAVE_DIALOG if save else webview.OPEN_DIALOG,**options)
            path=result if isinstance(result,str) else result[0] if result else None
            return {'ok':True,'path':str(path)} if path else {'ok':True,'cancelled':True}
        except Exception:
            return {'ok':False,'error':'无法打开备份文件选择'}
        finally:
            self.native_dialog=False

    def layout(self):
        if not self.window or not self.ready.is_set() or not self.visible:
            return
        width, height = self.config['sizes'].get(self.view, self.config['sizes']['home'])
        key = (width, height)
        if key == self.last_layout:
            return
        self.last_layout = key
        self._dispatch_ui(self._apply_layout)

    def _dispatch_ui(self, callback):
        """Queue Python work onto WinForms without waiting for it.

        pywebview's public window methods use synchronous Control.Invoke. A
        tray/query thread can then hold the GIL while the UI thread waits for
        it, freezing both sides. BeginInvoke returns immediately and removes
        that circular wait.
        """
        try:
            from System import Action
            from webview.platforms.winforms import BrowserView
            form = BrowserView.instances.get(self.window.uid) if self.window else None
            if not form or form.IsDisposed:
                return False
            def guarded():
                try:
                    callback()
                except Exception as error:
                    self.service.log.warning('ui_dispatch_failed type=%s', type(error).__name__)
            form.BeginInvoke(Action(guarded))
            return True
        except Exception as error:
            self.service.log.warning('ui_dispatch_queue_failed type=%s', type(error).__name__)
            return False

    def _form(self):
        from webview.platforms.winforms import BrowserView
        return BrowserView.instances.get(self.window.uid) if self.window else None

    def _post_script(self, script):
        form = self._form()
        if form and getattr(form, 'browser', None) and getattr(form.browser, 'webview', None):
            form.browser.webview.ExecuteScriptAsync(script)

    def _physical_size(self, hwnd):
        width, height = self.config['sizes'].get(self.view, self.config['sizes']['home'])
        dpi = window_dpi(hwnd)
        return round(width * dpi / 96), round(height * dpi / 96)

    def _apply_layout(self):
        hwnd = _find_hwnd()
        if not hwnd or not self.visible:
            return
        width, height = self._physical_size(hwnd)
        self._place_at_tray(width, height)
        if not self._apply_native_shape():
            self.hide(reason='shape')

    def _apply_native_shape(self):
        """Use a smooth shared radius without exposing the WebView host color."""
        hwnd = _find_hwnd()
        if not hwnd:
            return False
        version = getattr(sys, 'getwindowsversion', None)
        if self._native_material is not None:
            try:
                form = self._form()
                if not form:
                    return False
                if form.InvokeRequired:
                    return self._dispatch_ui(self._apply_native_shape)
                if self._window_material is None:
                    from .window_material import WindowMaterial
                    self._window_material = WindowMaterial(self.service.log, self.service.paths.resources)
                    try:
                        self._window_material.bind_policy_changes(form, lambda: self._dispatch_ui(self._apply_native_shape))
                    except Exception as error:
                        self.service.log.warning('window_material_events_failed type=%s', type(error).__name__)
                mode = self._window_material.apply(form, hwnd, dark=self._native_appearance == 'dark',
                                                   requested=self._native_material == 'glass')
                try:
                    self._post_script('window.nxNativeBackdrop?.(...' +
                                      json.dumps([mode, self._window_material.outline]) + ')')
                except Exception:
                    # show() synchronizes the material after WebView2 loads.
                    pass
                if mode != 'solid' or not version or version().build < 22621:
                    from .window_corners import WindowCorners
                    from .window_material import edge_color
                    if self._corner_edges is None:
                        self._corner_edges = WindowCorners()
                    self._bind_corner_events(form)
                    radius=max(1,round(self.config['radius'] * window_dpi(hwnd) / 96))
                    dark = self._native_appearance == 'dark'
                    color = edge_color(dark) if mode != 'solid' else ((29,29,29) if dark else (255,255,255))
                    self._corner_edges.apply(hwnd,radius,color)
                    return True
            except Exception as error:
                self.service.log.warning('window_material_failed type=%s', type(error).__name__)
        if not version or version().build < 22621:
            return self._apply_native_region()
        try:
            form = self._form()
            if not form:
                return False
            if form.InvokeRequired:
                return self._dispatch_ui(self._apply_native_shape)
            dwm = ctypes.windll.dwmapi
            dwm.DwmSetWindowAttribute.argtypes = [ctypes.c_void_p, wt.DWORD,
                                                   ctypes.c_void_p, wt.DWORD]
            dwm.DwmSetWindowAttribute.restype = ctypes.c_long
            # 33=DWMWA_WINDOW_CORNER_PREFERENCE, 1=DWMWCP_DONOTROUND.
            # WindowCorners supplies the shared radius and pixel-alpha edges.
            # 34=DWMWA_BORDER_COLOR, COLOR_NONE suppresses the frame;
            # 38=DWMWA_SYSTEMBACKDROP_TYPE, 1=DWMSBT_NONE.
            for attribute, setting in ((33, ctypes.c_int(1)),
                                       (34, ctypes.c_uint(0xFFFFFFFE)),
                                       (38, ctypes.c_int(1))):
                result = dwm.DwmSetWindowAttribute(
                    hwnd, attribute, ctypes.byref(setting), ctypes.sizeof(setting))
                if result:
                    self.service.log.warning('window_dwm_shape_failed attribute=%s hresult=%#x',
                                             attribute, result & 0xFFFFFFFF)
                    return False
            from .window_corners import WindowCorners
            if self._corner_edges is None:
                self._corner_edges = WindowCorners()
            self._bind_corner_events(form)
            dpi = window_dpi(hwnd)
            radius = max(1, round(self.config['radius'] * dpi / 96))
            if self._native_appearance is None:
                dark = self._appearance_dark(self.service.state.get('settings'))
            else:
                dark = self._native_appearance == 'dark'
            self._corner_edges.apply(hwnd, radius, (29, 29, 29) if dark else (255, 255, 255))
            return True
        except Exception as error:
            self.service.log.warning('window_dwm_shape_failed type=%s',
                                     type(error).__name__)
            return False

    def _bind_corner_events(self, form):
        if self._corner_form is form:
            return
        self._corner_form = form
        def move(*args):
            try:
                if self._corner_edges:
                    self._corner_edges.move(visible=bool(form.Visible))
            except Exception as error:
                self.service.log.warning('window_corner_move_failed type=%s', type(error).__name__)
                self.hide(reason='shape')
        def resize(*args):
            if not self._apply_native_shape() and self.visible:
                self.hide(reason='shape')
        def close(*args):
            if self._corner_edges:
                self._corner_edges.close()
        form.LocationChanged += move
        form.VisibleChanged += move
        form.SizeChanged += resize
        form.HandleDestroyed += close
        self._corner_callbacks = (move, resize, close)

    def _set_native_appearance(self, appearance, material=None):
        if self._native_appearance == appearance and (material is None or self._native_material == material):
            return
        self._native_appearance = appearance
        if material is not None:
            self._native_material = material
        if not self._apply_native_shape() and self.visible:
            self.hide(reason='shape')

    def _apply_native_region(self):
        """Clip the HWND to the same radius used by the CSS surface geometry."""
        region = None
        stage = 'bind'
        try:
            user32 = ctypes.windll.user32
            gdi32 = ctypes.windll.gdi32
            user32.GetWindowRect.argtypes = [ctypes.c_void_p, ctypes.POINTER(wt.RECT)]
            user32.GetWindowRect.restype = wt.BOOL
            user32.SetWindowRgn.argtypes = [ctypes.c_void_p, ctypes.c_void_p, wt.BOOL]
            user32.SetWindowRgn.restype = ctypes.c_int
            gdi32.CreateRoundRectRgn.argtypes = [ctypes.c_int] * 6
            gdi32.CreateRoundRectRgn.restype = ctypes.c_void_p
            gdi32.DeleteObject.argtypes = [ctypes.c_void_p]
            gdi32.DeleteObject.restype = wt.BOOL
            hwnd = _find_hwnd()
            if not hwnd:
                return False
            stage = 'GetWindowRect'
            rect = wt.RECT()
            if not user32.GetWindowRect(hwnd, ctypes.byref(rect)):
                raise OSError
            width, height = rect.right - rect.left, rect.bottom - rect.top
            if width <= 0 or height <= 0:
                return False
            stage = 'GetDpiForWindow'
            dpi = window_dpi(hwnd)
            radius = max(1, round(float(self.config.get('radius', 16)) * dpi / 96))
            stage = 'CreateRoundRectRgn'
            region = gdi32.CreateRoundRectRgn(0, 0, width + 1, height + 1,
                                               radius * 2, radius * 2)
            if not region:
                raise OSError
            stage = 'SetWindowRgn'
            if not user32.SetWindowRgn(hwnd, region, True):
                raise OSError
            # Ownership transfers only on success. Never delete that handle.
            region = None
            return True
        except Exception as error:
            self.service.log.warning('window_shape_failed stage=%s type=%s',
                                     stage, type(error).__name__)
            return False
        finally:
            if region:
                gdi32.DeleteObject(region)

    def _remove_from_taskbar(self):
        """The panel belongs to the tray icon: no taskbar button, no Alt+Tab.
        WS_EX_APPWINDOW wins over WS_EX_TOOLWINDOW, so the former must be
        cleared too. Win32-only (thread-safe): this also runs on the tray
        thread; the Form.ShowInTaskbar property is touched only from the UI
        thread in _style_window(), because pythonnet rejects cross-thread
        control access."""
        hwnd = _find_hwnd()
        if not hwnd:
            return
        try:
            user32 = ctypes.windll.user32
            user32.GetWindowLongPtrW.restype = ctypes.c_longlong
            user32.GetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int]
            user32.SetWindowLongPtrW.restype = ctypes.c_longlong
            user32.SetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_longlong]
            style = user32.GetWindowLongPtrW(hwnd, -20)  # GWL_EXSTYLE
            user32.SetWindowLongPtrW(hwnd, -20, (style | 0x80) & ~0x40000)
        except Exception as error:
            self.service.log.warning('taskbar_style set failed: %s', type(error).__name__)

    def _monitor_info(self, icon_rect=None):
        """Monitor and work area containing the tray icon."""
        user32 = ctypes.windll.user32
        user32.MonitorFromRect.argtypes = [ctypes.POINTER(wt.RECT), wt.DWORD]
        user32.MonitorFromRect.restype = ctypes.c_void_p
        user32.MonitorFromPoint.argtypes = [wt.POINT, wt.DWORD]
        user32.MonitorFromPoint.restype = ctypes.c_void_p
        user32.GetMonitorInfoW.argtypes = [ctypes.c_void_p, ctypes.POINTER(MonitorInfo)]
        user32.GetMonitorInfoW.restype = wt.BOOL
        hmon = None
        if icon_rect:
            box = wt.RECT(icon_rect[0], icon_rect[1], icon_rect[2], icon_rect[3])
            hmon = user32.MonitorFromRect(ctypes.byref(box), 2)  # MONITOR_DEFAULTTONEAREST
        if not hmon:
            hmon = self.tray_monitor
        if not hmon:
            pt = wt.POINT()
            if user32.GetCursorPos(ctypes.byref(pt)):
                hmon = user32.MonitorFromPoint(pt, 2)  # MONITOR_DEFAULTTONEAREST
        if not hmon:
            hmon = user32.MonitorFromPoint(wt.POINT(0, 0), 1)  # MONITOR_DEFAULTTOPRIMARY
        info = MonitorInfo()
        info.cbSize = ctypes.sizeof(MonitorInfo)
        if not hmon or not user32.GetMonitorInfoW(hmon, ctypes.byref(info)):
            return None
        return info

    def _place_at_tray(self, width, height):
        """Anchor the panel to the actual notification icon rectangle."""
        try:
            icon = self.icon.rect() if self.icon else None
            info = self._monitor_info(icon)
            if info is None:
                return
            hwnd = _find_hwnd()
            if not hwnd:
                return
            if not icon:
                pt = wt.POINT()
                ctypes.windll.user32.GetCursorPos(ctypes.byref(pt))
                icon = (pt.x - 8, pt.y - 8, pt.x + 8, pt.y + 8)
            work = (info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom)
            monitor = (info.rcMonitor.left, info.rcMonitor.top,
                       info.rcMonitor.right, info.rcMonitor.bottom)
            x, y = popup_position(icon, work, monitor, (width, height))
            flags = 0x0004 | 0x0010  # NOZORDER | NOACTIVATE
            user32 = ctypes.windll.user32
            user32.SetWindowPos.argtypes = [ctypes.c_void_p, ctypes.c_void_p,
                                            ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                            ctypes.c_int, wt.UINT]
            user32.SetWindowPos.restype = wt.BOOL
            if not user32.SetWindowPos(hwnd, 0, x, y, width, height, flags):
                self.service.log.warning('panel_position_failed')
        except Exception:
            pass

    def _style_window(self):
        """Set tray-only styling; corner creation queues onto the owner UI thread."""
        self._remove_from_taskbar()
        return self._apply_native_shape()

    def _style_at_birth(self):
        """Root fix for the blank-taskbar-window bug: the panel HWND is born
        with WinForms defaults (APPWINDOW). ready() runs before the window
        exists, so this one-shot thread waits for the handle to appear and
        styles it in the first instant of its life - before anything can show
        it. No repair loops afterwards; the watchdog stays only as a fuse."""
        for _ in range(150):  # ~15 s, one-shot wait, then give up
            if self.closing:
                return
            hwnd = _find_hwnd()
            if hwnd and self._style_window():
                self.service.log.info('panel_style_set_at_birth')
                return
            time.sleep(0.1)

    def _account_switch_active(self):
        operation = self.service.operation
        return bool(operation and operation.get('kind') == 'switch')

    def _login_workflow(self):
        operation = getattr(self.service, 'operation', None)
        if operation and operation.get('kind') in ('add_start', 'reauth_start'):
            return operation['id']
        state = getattr(self.service, 'state', None)
        if not state:
            return None
        pending = state.get('reauth') or state.get('adding')
        if not pending or pending.get('phase') == 'ready':
            return None
        return pending.get('id') or ('login', pending.get('email'), pending.get('previous'))

    def _set_panel_topmost(self, enabled, hwnd=None):
        """Keep a visible relay panel above ChatGPT without taking keyboard focus."""
        hwnd = hwnd or _find_hwnd()
        if not hwnd or os.name != 'nt':
            return False
        user32 = ctypes.windll.user32
        user32.SetWindowPos.argtypes = [ctypes.c_void_p, ctypes.c_void_p,
                                        ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                        ctypes.c_int, wt.UINT]
        user32.SetWindowPos.restype = wt.BOOL
        # NOMOVE | NOSIZE | NOACTIVATE | NOOWNERZORDER. Do change Z order.
        flags = 0x0002 | 0x0001 | 0x0010 | 0x0200
        if not user32.SetWindowPos(hwnd, ctypes.c_void_p(-1 if enabled else -2),
                                    0, 0, 0, 0, flags):
            return False
        if getattr(self, '_corner_edges', None):
            try:
                self._corner_edges.move()
            except Exception as error:
                self.service.log.warning('window_corner_order_failed type=%s', type(error).__name__)
                return False
        user32.GetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int]
        user32.GetWindowLongPtrW.restype = ctypes.c_longlong
        return bool(user32.GetWindowLongPtrW(hwnd, -20) & 0x00000008) == enabled

    def _setup_active(self):
        return bool(getattr(self.service, 'location_setup', False))

    def _setup_busy(self):
        """A location transaction is committing and the bootstrap must stay.

        Closing now would stop the service between copy, markers and launch and
        leave a folder that later reads as a broken install. `operation` covers
        the transaction itself; the gate covers the moment begin() has taken it
        but has not published the operation yet."""
        if not self._setup_active():
            return False
        if getattr(self.service, 'operation', None):
            return True
        gate = getattr(self.service, 'gate', None)
        try:
            return bool(gate is not None and gate.locked())
        except Exception:
            return False

    def _refuse_setup_close(self):
        self.service.log.info('setup_close_refused reason=busy')
        if self.icon:
            try:
                self.icon.notify('请等待安装完成', 'ChatGPTnx')
            except Exception:
                pass

    def _close_setup(self, close_window=True):
        """Bootstrap close: no tray limbo, the temporary process must end.

        Normal desktops hide to the tray; a first-run bootstrap has no useful
        hidden state, so an explicit close (Alt+F4, Escape, tray click) ends the
        process and lets the launcher remove its temporary folder. While a
        location transaction is committing the close is refused instead.
        Returns False when the close was refused."""
        if self._setup_busy():
            self._refuse_setup_close()
            return False
        if self.closing:
            return True
        self.service.log.info('shutdown_requested source=setup_close')
        self.closing = True
        self.service.stop.set()
        try:
            self.hotkeys.close()
        except Exception:
            pass
        try:
            if self.icon:
                self.icon.stop()
        except Exception:
            pass
        if not close_window:
            return True  # the framework is already closing this window

        def close():
            form = self._form()
            if form is not None and not form.IsDisposed:
                form.Close()
                return
            try:
                if self.window:
                    self.window.destroy()
            except Exception:
                pass

        if not self._dispatch_ui(close):
            close()
        return True

    def _set_panel_focus_guard(self, add_account_open, credentials_expanded, revision):
        if revision <= self._focus_guard_revision:
            return
        self._focus_guard_revision = revision
        self._add_account_open = self.visible and add_account_open
        self._credentials_expanded = self.visible and credentials_expanded
        if self._credentials_expanded:
            self._set_panel_topmost(True)

    def hide(self, *args, reason='user'):
        if (reason in ('blur', 'focus', 'outside')
                and (getattr(self, 'native_dialog', False) or getattr(self, '_add_account_open', False)
                     or getattr(self, '_credentials_expanded', False)
                     or self._login_workflow())):
            return
        # The first-run bootstrap panel must outlive every automatic foreground
        # or style change: the native folder dialog takes the foreground while
        # the choice is made, and a shape or repair pass must never hide the only
        # setup surface. Only an explicit user close ends the bootstrap, and
        # even that waits until a running location transaction commits.
        if self._setup_active():
            if reason == 'user':
                self._close_setup()
            return
        if reason in ('blur', 'focus'):
            if self._account_switch_active():
                return
            if self._relay_restore and chatgpt_foreground():
                return
            token = self._hide_token
            revision = self._focus_guard_revision
            def confirm():
                if token != self._hide_token or revision != self._focus_guard_revision or not self.visible:
                    return
                rect = self.icon.rect() if self.icon else None
                point = wt.POINT()
                if rect and ctypes.windll.user32.GetCursorPos(ctypes.byref(point)):
                    if rect[0] <= point.x < rect[2] and rect[1] <= point.y < rect[3]:
                        return  # Let the tray click decide whether to show or hide.
                if self._account_switch_active():
                    return
                if self._login_workflow():
                    return
                if self._relay_restore and chatgpt_foreground():
                    return
                ctypes.windll.user32.GetForegroundWindow.restype = ctypes.c_void_p
                if ctypes.windll.user32.GetForegroundWindow() == _find_hwnd():
                    return
                self.hide(reason='outside')
            timer = threading.Timer(.15, confirm)
            timer.daemon = True
            timer.start()
            return
        if reason in ('user', 'blur', 'focus', 'outside', 'complete'):
            self._relay_restore = None
        if not self.window or (not self.visible and reason != 'repair'):
            return
        self.visible = False
        self._add_account_open = False
        self._credentials_expanded = False
        self._hide_token += 1
        token = self._hide_token
        self._shown_at = 0.0
        def apply():
            if token != self._hide_token:
                return
            form = self._form()
            if form:
                form.Hide()
            cleared = self._set_panel_topmost(False)
            if self._relay_pinned and not cleared:
                self.service.log.warning('panel_topmost_clear_unverified')
            self._relay_pinned = False
            self._post_script('window.nxHidden && window.nxHidden()')
            self.service.log.info('panel_hidden reason=%s', reason)
        self._dispatch_ui(apply)

    def show(self, *args, relay_operation_id=None):
        # A single presentation, including upgrades from old compact settings.
        self._show_view('home', "window.nxShown && window.nxShown()",
                        relay_operation_id=relay_operation_id)

    def show_uninstall(self):
        self._show_view('workspace',"window.nxOpenUninstall && window.nxOpenUninstall()")

    def show_update(self):
        self._show_view('workspace',"window.nxOpenUpdate && window.nxOpenUpdate()")

    def watch_application_requests(self):
        from .installation import REQUEST
        request=self.service.paths.data/REQUEST
        while not self.service.stop.wait(.5):
            try:
                if request.exists():
                    request.unlink()
                    self.show_uninstall()
            except OSError:
                pass

    def tray_menu(self):
        data = self.service.get_data()
        candidate = next((a for a in data['accounts'] if a['email'] == data.get('relay_email')), None)
        label = '下一棒' + (f" · {candidate.get('alias') or candidate['email'].split('@')[0]}" if candidate else '')
        return [
            {'label': label, 'enabled': bool(candidate) and not self.service.operation,
             'action': lambda: self.service.relay(candidate['email']) if candidate else None},
            {'label': '开机自启', 'checked': bool(data['settings'].get('autostart')),
             'action': self.toggle_autostart},
            {'label': '退出 ChatGPTnx', 'action': self.quit},
        ]

    def toggle_autostart(self):
        enabled = not bool(self.service.state.get('settings').get('autostart'))
        result = set_autostart(enabled)
        if result.get('ok'):
            self.service.state.setting(autostart=enabled)
            self.service.notify()
        elif self.icon:
            self.icon.notify(result.get('error', '开机自启设置失败'), 'ChatGPTnx')

    def _show_view(self, view, script, relay_operation_id=None):
        if not self.window:
            return
        self.visible = True
        self._shown_at = time.time()
        self._hide_token += 1  # cancel any blur confirmation still pending
        token = self._hide_token
        self.view = view
        self.last_layout = None
        def apply():
            if token != self._hide_token or not self.visible:
                return
            if (relay_operation_id and
                    (not self._relay_restore or self._relay_restore['id'] != relay_operation_id)):
                return
            if relay_operation_id and not chatgpt_foreground():
                # The user switched elsewhere while this UI work was queued.
                self._relay_restore = None
                ctypes.windll.user32.GetForegroundWindow.restype = ctypes.c_void_p
                if ctypes.windll.user32.GetForegroundWindow() != _find_hwnd():
                    self.hide(reason='focus')
                return
            self._style_window()
            hwnd = _find_hwnd()
            form = self._form()
            if not hwnd or not form:
                if relay_operation_id:
                    self._retry_relay_restore(relay_operation_id)
                return
            if not relay_operation_id:
                self._set_panel_topmost(True, hwnd)
                self._relay_pinned = False
            width, height = self._physical_size(hwnd)
            self._place_at_tray(width, height)
            if not self._apply_native_shape():
                self.hide(reason='shape')
                if relay_operation_id:
                    self._retry_relay_restore(relay_operation_id)
                return
            form.Show()
            # A recreated HWND does not inherit the old window's region.
            shown_hwnd = _find_hwnd()
            if shown_hwnd != hwnd:
                if not shown_hwnd or not self._apply_native_shape():
                    self.hide(reason='shape')
                    if relay_operation_id:
                        self._retry_relay_restore(relay_operation_id)
                    return
                hwnd = shown_hwnd
            form.Activate()
            self._post_script(script)
            user32 = ctypes.windll.user32
            user32.SetForegroundWindow.argtypes = [ctypes.c_void_p]
            user32.SetForegroundWindow.restype = wt.BOOL
            user32.SetForegroundWindow(hwnd)
            if relay_operation_id:
                # Show() may recreate the HWND; pin the current visible handle.
                hwnd = _find_hwnd() or hwnd
                pinned = self._set_panel_topmost(True, hwnd)
                self._relay_pinned = pinned
                guard = self._relay_restore
                if guard and guard['id'] == relay_operation_id:
                    guard['pinned'] = pinned
                ctypes.windll.user32.GetForegroundWindow.restype = ctypes.c_void_p
                foreground = ctypes.windll.user32.GetForegroundWindow() == hwnd
                self.service.log.info('panel_reclaimed_after_relay visible=%s foreground=%s topmost=%s',
                                      bool(ctypes.windll.user32.IsWindowVisible(hwnd)),
                                      foreground, pinned)
                if not pinned and not foreground:
                    self.service.log.warning('panel_reclaim_unverified')
                if not pinned:
                    self._retry_relay_restore(relay_operation_id)
            self.service.log.info('panel_shown view=%s', view)
        if not self._dispatch_ui(apply):
            self.service.log.warning('panel_show_not_queued')
            if relay_operation_id:
                self._retry_relay_restore(relay_operation_id)

    def _retry_relay_restore(self, operation_id):
        guard = self._relay_restore
        if not guard or guard['id'] != operation_id or guard.get('pinned'):
            return
        if time.monotonic() >= guard.get('deadline', 0):
            # Stop presentation retries, but retain the workflow until its
            # continuation finishes or the user dismisses/leaves the panel.
            return
        timer = threading.Timer(.6, self._restore_after_relay, args=(operation_id,))
        timer.daemon = True
        timer.start()

    def _restore_after_relay(self, operation_id):
        guard = self._relay_restore
        if not guard or guard['id'] != operation_id:
            return
        if self.closing or not guard['visible']:
            self._relay_restore = None
            return
        if guard.get('pinned'):
            return
        if chatgpt_foreground():
            self.show(relay_operation_id=operation_id)
        elif time.monotonic() < guard.get('deadline', 0):
            self._retry_relay_restore(operation_id)
        else:
            return  # The presentation deadline is not a workflow deadline.

    def watch_focus(self):
        """Event-driven blur fallback, zero idle cost. The WebView 'blur' DOM
        event is unreliable under WinForms (taskbar/desktop clicks often fire
        nothing). SetWinEventHook(EVENT_SYSTEM_FOREGROUND) calls back only when
        the OS foreground actually changes. Confirmation and style repair run
        on plain threading.Timer objects: in this process WM_TIMER never gets
        delivered out of the pump thread's GetMessageW loop (observed: the
        hook callback fires while GetMessageW never returns), so nothing may
        depend on timer messages here."""
        if os.name != 'nt':
            return
        user32 = ctypes.windll.user32
        user32.GetForegroundWindow.restype = ctypes.c_void_p
        user32.SetWinEventHook.restype = ctypes.c_void_p
        user32.SetWinEventHook.argtypes = [wt.UINT, wt.UINT, wt.HINSTANCE,
                                           ctypes.c_void_p, wt.DWORD, wt.DWORD, wt.DWORD]
        EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT = 0x0003, 0

        def ours():
            panel = _find_hwnd()
            tray = user32.FindWindowW('ChatGPTnxTrayWnd', None)
            return panel, tray

        def confirm_hide(token):
            if token != self._hide_token:
                return  # a show() happened after this confirmation was armed
            if self._setup_active() or self.native_dialog:
                return  # the setup panel owns the foreground while it is open
            if not self.visible or not self.window:
                return
            foreground = user32.GetForegroundWindow()
            panel, tray = ours()
            if foreground and foreground not in (panel, tray):
                self.hide(reason='focus')

        def reassert_style():
            """WinForms may recreate the panel HWND and revert the taskbar
            style / visibility; repair on every foreground change."""
            hwnd = _find_hwnd()
            if not hwnd:
                return
            user32.GetWindowLongPtrW.restype = ctypes.c_longlong
            user32.GetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int]
            user32.SetWindowLongPtrW.restype = ctypes.c_longlong
            user32.SetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_longlong]
            ex = user32.GetWindowLongPtrW(hwnd, -20)
            if not (ex & 0x80) or (ex & 0x40000):
                self.service.log.info('panel_style_reasserted')
                user32.SetWindowLongPtrW(hwnd, -20, (ex | 0x80) & ~0x40000)
            if not self.visible and user32.IsWindowVisible(hwnd):
                self.service.log.info('panel_visibility_reasserted')
                self.hide(reason='repair')
            elif self.visible and (self._credentials_expanded or self._login_workflow()):
                self._set_panel_topmost(True, hwnd)

        def on_foreground(_hook, event, hwnd, _ido, _idc, _tid, _time):
            try:
                if not self.window:
                    return
                reassert_style()
                if not self.visible:
                    return
                panel, tray = ours()
                if not hwnd or hwnd in (panel, tray):
                    return
                token = self._hide_token
                confirm_hide(token)
            except Exception:
                pass

        WINEVENTPROC = ctypes.WINFUNCTYPE(None, ctypes.c_void_p, wt.DWORD, ctypes.c_void_p,
                                          wt.LONG, wt.LONG, wt.DWORD, wt.DWORD)
        proc = WINEVENTPROC(on_foreground)
        msg = wt.MSG()
        user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 0)  # force a message queue
        hook = user32.SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None,
                                      proc, 0, 0, WINEVENT_OUTOFCONTEXT)
        if not hook:
            self.service.log.warning('foreground_hook_failed')
            return
        while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            user32.TranslateMessage(ctypes.byref(msg))
            user32.DispatchMessageW(ctypes.byref(msg))
        user32.UnhookWinEvent(hook)
    def toggle(self, *args):
        """Tray default action: click opens, click again hides."""
        icon_rect = self.icon.rect() if self.icon else None
        pt = wt.POINT()
        if icon_rect:
            pt.x = (icon_rect[0] + icon_rect[2]) // 2
            pt.y = (icon_rect[1] + icon_rect[3]) // 2
        if icon_rect or ctypes.windll.user32.GetCursorPos(ctypes.byref(pt)):
            user32 = ctypes.windll.user32
            user32.MonitorFromPoint.argtypes = [wt.POINT, wt.DWORD]
            user32.MonitorFromPoint.restype = ctypes.c_void_p
            monitor = user32.MonitorFromPoint(pt, 2)
            self.tray_monitor = monitor or None
        if self.visible:
            self.hide()
            return
        self.show()

    def _appearance_dark(self, settings):
        mode = (settings or {}).get('appearance', 'system')
        return mode == 'dark' or (mode == 'system' and system_prefers_dark())

    def update(self):
        while not self.service.stop.is_set():
            # State changes wake this immediately; otherwise update the tray
            # summary only every 60 s.  The old 1 s loop repeatedly reparsed all
            # credential snapshots even while the panel was hidden.
            self.changed.wait(60)
            self.changed.clear()
            data = self.service.get_data()
            # Explicit hiding is respected. Login completion never reopens a
            # dismissed panel, and it is announced even if normal notices are off.
            login_result = data.get('login_result')
            if login_result and login_result.get('id') != self._login_result_seen:
                self._login_result_seen = login_result['id']
                if self.icon and not self.visible:
                    self.icon.notify(login_result['message'], 'ChatGPTnx')
            settings = data['settings']
            self._notify_update()
            self.hotkeys.configure([(item['email'], item['shortcut']) for item in data['hotkeys']])
            account = next((a for a in data['accounts'] if a['email'] == data['current']), None)
            title = 'ChatGPTnx'
            low = False
            if account:
                title += ' · ' + (account.get('alias') or account['email'].split('@')[0])
                if account.get('ok'):
                    title += ' | ' + ' · '.join(f"{w['label']} 剩{100-w['used']:g}%" for w in account.get('windows', []))
                    fresh = time.time() - (account.get('fetched_at') or 0) <= 600
                    valid = all(w['resets_at'] > time.time() for w in account.get('windows', []))
                    low = bool(fresh and valid and any(w['used'] >= 80 for w in account.get('windows', [])))
            self.icon.title = title[:127]
            key = (data['current'], tuple((w['label'], w['resets_at']) for w in (account or {}).get('windows', [])))
            if settings.get('notify_low') and low and key != self.last_notice:
                self.icon.notify('当前账号有窗口剩余额度不足。打开面板查看下一棒。', 'ChatGPTnx')
                self.last_notice = key
            if settings.get('notify_credential', True):
                self._notify_stale_credentials(data)
            if settings.get('notify_reset_expiry', True):
                self._notify_reset_expiry(data)
            relay = data.get('operation') or data.get('last_result') or {}
            if relay.get('source') == 'auto' and relay['id'] != self.last_auto_relay:
                self.last_auto_relay = relay['id']
                if self.icon:
                    self.icon.notify('当前账号额度已用完，已触发自动接力。', 'ChatGPTnx')
            if data.get('last_error'):
                self.icon.title = ('ChatGPTnx · 操作未完成 · ' + data['last_error']['message'])[:127]

    def _notify_update(self):
        if not self.icon:
            return
        notice = self.service.updater.pending_notification()
        if notice:
            try:
                if self.icon.notify(f'发现 ChatGPTnx {notice["version"]} 更新，点击查看。', 'ChatGPTnx', action=self.show_update):
                    self.service.updater.mark_notified(notice['key'])
            except Exception as error:
                self.service.log.warning('update_notice_failed type=%s', type(error).__name__)

    def _notify_stale_credentials(self, data):
        """Notify auth loss and access denial separately, without guessing bans."""
        fresh = time.time() - (data.get('updated') or 0) <= 1800
        if not fresh:
            return
        for account in data['accounts']:
            code = account.get('error_code')
            if code not in (401, 403, 'reauth_required'):
                continue
            who = account.get('alias') or account['email'].split('@')[0]
            note_key = ('credential', account['email'], code)
            if note_key in self.noticed:
                continue
            self.noticed.add(note_key)
            message = (f'账号 {who} 的查询被拒绝，已暂停；确认权限后可恢复查询。'
                       if code == 403 else f'账号 {who} 的登录凭据已失效，请重新登录后刷新。')
            self.icon.notify(message, 'ChatGPTnx')
            self.service.log.info('credential_stale_notified account_index=%d', data['accounts'].index(account))

    def _notify_reset_expiry(self, data):
        if not self.icon:
            return
        now = time.time()
        seen = self.service.state.get('reset_expiry_notices', {})
        # Expired credits no longer need deduplication entries.
        seen = {key: expiry for key, expiry in seen.items() if expiry > now}
        due = due_reset_expiry_notices(data['accounts'], seen, now)
        for key, who, days, expiry in due:
            self.icon.notify(f'{who} 的重置次数将在 {days} 天内到期。', 'ChatGPTnx')
            seen[key] = expiry
        if due or len(seen) != len(self.service.state.get('reset_expiry_notices', {})):
            self.service.state.update(reset_expiry_notices=dict(list(seen.items())[-500:]))

    def quit(self, *args):
        if self._setup_busy():
            self._refuse_setup_close()
            return
        if self.service.operation or self.service.state.get('adding') or self.service.state.get('reauth'):
            self.icon.notify('请先完成当前操作，或取消登录以恢复原账号。', 'ChatGPTnx')
            return
        self.service.log.info('shutdown_requested source=tray')
        self.service.stop.set()
        self.hotkeys.close()
        self.icon.stop()
        self.closing = True
        def close_window():
            form = self._form()
            if form:
                form.Close()
        self._dispatch_ui(close_window)

    def shutdown_for_update(self):
        """Called only after the coordinator freezes and the helper starts."""
        self.service.log.info('shutdown_requested source=update')
        self.service.stop.set()
        self.closing = True
        for cleanup in (self.hotkeys.close, self.icon.stop):
            try:
                cleanup()
            except Exception as error:
                self.service.log.warning('update_shutdown_cleanup_failed type=%s', type(error).__name__)
        def close_window():
            form = self._form()
            if form:
                form.Close()
            elif self.window:
                self.window.destroy()
        if not self._dispatch_ui(close_window) and self.window:
            self.window.destroy()

    def on_closing(self):
        if self.closing:
            return True
        if self._setup_active():
            # Alt+F4 on the setup panel must end the bootstrap, not hide it -
            # unless a location transaction is still committing, in which case
            # the close is vetoed and the only setup surface stays visible.
            return True if self._close_setup(close_window=False) else False
        self.hide()
        return False

    def _acknowledge_startup(self):
        if not self.startup_ready or not self.ready.wait(15):
            return
        deadline = time.monotonic() + 15
        try:
            while time.monotonic() < deadline and not self.closing:
                if self._form() and self.window.evaluate_js(
                        "Boolean(document.getElementById('app')?.children.length && window.pywebview?.api)"):
                    self.startup_ready()
                    return
                time.sleep(.1)
        except Exception as error:
            self.service.log.warning('update_startup_not_ready type=%s', type(error).__name__)

    def run(self):
        import webview
        settings = self.service.state.get('settings')
        panel = (self.service.paths.resources / 'panel.html').read_text(encoding='utf-8')
        setup = self.service.location_bootstrap()
        if setup:
            # First render must already be the folder choice; the temporary
            # bootstrap owns all state until the location is confirmed.
            panel = panel.replace(
                '<script>window.NX_CONFIG=',
                '<script>window.NX_SETUP=' + json.dumps(setup, ensure_ascii=False) + ';window.NX_CONFIG=',
                1)
        size = self.config['sizes']['home']
        dark = settings.get('appearance', 'system') == 'dark' or (
            settings.get('appearance', 'system') == 'system' and system_prefers_dark())
        self._native_appearance = 'dark' if dark else 'light'
        self._native_material = settings.get('window_material', 'glass')
        background = '#1d1d1d' if dark else self.config['background']
        # HTML injection instead of serving the app folder; snapshots are never
        # exposed through a local file server.
        self.window = webview.create_window('ChatGPTnx', html=panel, js_api=Bridge(self.service, self),
                                            width=size[0], height=size[1], min_size=(300, 96),
                                            frameless=True, easy_drag=False, shadow=False,
                                            hidden=True, resizable=False, transparent=False,
                                            on_top=True,
                                            background_color=background)
        self.window.events.closing += self.on_closing
        if self.startup_ready:
            self.window.events.loaded += self._acknowledge_startup
        if os.environ.get('CHATGPTNX_SHOW'):
            self.window.events.loaded += self.show
        if self.initial_page=='uninstall':self.window.events.loaded += self.show_uninstall
        # No events.shown hook: its Python callback needs the GIL on the UI
        # thread during Show(), which deadlocks with the tray thread's
        # cross-thread Invoke. First-show styling is handled by show() itself
        # plus the foreground-event repair in watch_focus().
        from .trayicon import TrayIcon
        self.icon = TrayIcon(str(self.service.paths.resources / 'nx.ico'), 'ChatGPTnx',
                             self.toggle, self.tray_menu, log=self.service.log,
                             light_icon_path=str(self.service.paths.resources / 'nx-light.ico'),
                             dark_icon_path=str(self.service.paths.resources / 'nx-dark.ico'))
        self.icon.run_detached()
        self.service.start_poll()
        # Style the panel the instant its HWND exists (ready() is too early).
        threading.Thread(target=self._style_at_birth, daemon=True).start()
        def ready():
            self.ready.set()
            self._remove_from_taskbar()
            self._apply_native_shape()
            threading.Thread(target=promote_tray_icon, daemon=True).start()
            self.layout()
            threading.Thread(target=self.update, daemon=True).start()
            threading.Thread(target=self.watch_focus, daemon=True).start()
            if getattr(sys,'frozen',False):threading.Thread(target=self.watch_application_requests,daemon=True).start()
            self.changed.set()
        try:
            webview.start(ready, gui='edgechromium', debug=False, private_mode=True)
        finally:
            self.service.log.info('desktop_loop_ended closing=%s', bool(self.closing))
