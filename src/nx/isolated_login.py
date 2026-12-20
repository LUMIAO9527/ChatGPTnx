"""A private Codex app-server, with an isolated or default browser.

The temporary Codex identity is always private to one login attempt.  The
default ``isolated`` browser keeps the original private-window behaviour.  The
explicit ``external`` option hands the validated URL to the default browser's
normal profile; that browser is never placed in the login Job, waited on,
killed or cleaned, and the URL is never persisted or logged.
"""
import json
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import threading
import time
from urllib.parse import urlsplit
import uuid

from .credentials import assert_safe_path, secure_path
from .remote import start_child, stop_child
from .storage import MAX_LOGIN_BYTES
from .version import APP_VERSION


BROWSER_ISOLATED = 'isolated'
BROWSER_EXTERNAL = 'external'
BROWSER_MODES = (BROWSER_ISOLATED, BROWSER_EXTERNAL)


def locate_codex():
    path = shutil.which('codex.exe') or shutil.which('codex.cmd')
    if not path:
        raise RuntimeError('未找到 Codex CLI')
    return path


def default_browser():
    if os.name != 'nt':
        return None
    import winreg

    associations = r'Software\Microsoft\Windows\Shell\Associations\UrlAssociations'
    for protocol in ('https', 'http'):
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, f'{associations}\\{protocol}\\UserChoice') as key:
                prog_id, _ = winreg.QueryValueEx(key, 'ProgId')
            if not isinstance(prog_id, str) or not re.fullmatch(r'[\w.-]+', prog_id):
                continue
            with winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, fr'{prog_id}\shell\open\command') as key:
                command, kind = winreg.QueryValueEx(key, '')
        except OSError:
            continue
        if not isinstance(command, str) or kind not in (winreg.REG_SZ, winreg.REG_EXPAND_SZ):
            return None
        if kind == winreg.REG_EXPAND_SZ:
            command = os.path.expandvars(command)
        match = re.match(r'^\s*(?:"([^"]+)"|([^\s"]+))(?=\s|$)', command)
        if not match:
            return None
        executable = match[1] or match[2]
        path = Path(executable)
        if (re.match(r'^[A-Za-z]:[\\/]', executable)
                and path.name.lower() in ('chrome.exe', 'msedge.exe', 'brave.exe')
                and path.is_file()):
            return str(path)
        # A resolved HTTPS handler owns the authorization URL, even if it
        # cannot use our private profile. In that case use our known fallback.
        return None
    return None


def locate_browser():
    if browser := default_browser():
        return browser
    for relative in ('Microsoft/Edge/Application/msedge.exe', 'Google/Chrome/Application/chrome.exe'):
        for key in ('ProgramFiles(x86)', 'ProgramFiles', 'ProgramW6432'):
            base = os.environ.get(key)
            if base and Path(base).is_absolute() and (path := Path(base) / relative).is_file():
                return str(path)
    raise RuntimeError('请安装 Microsoft Edge 或 Google Chrome')


def open_default_browser(url):
    """Hand the URL to the default browser's normal login state.

    The URL is passed only to the OS shell, never logged, stored, or sent to
    another process; the browser is not owned, placed in a Job, or cleaned up.
    """
    try:
        if os.name == 'nt':
            os.startfile(url)
        else:
            import webbrowser
            if not webbrowser.open(url):
                raise OSError('default browser unavailable')
    except OSError:
        raise RuntimeError('无法打开登录窗口，请重试') from None
    return True


def cleanup(root):
    for delay in (0, .1, .3, .6):
        time.sleep(delay)
        try:
            shutil.rmtree(assert_safe_path(root))
            return
        except FileNotFoundError:
            return
        except OSError:
            continue


class Session:
    def __init__(self, data, browser_mode=BROWSER_ISOLATED, browser_opener=None):
        if browser_mode not in BROWSER_MODES:
            raise ValueError('浏览器打开方式无效')
        if browser_mode == BROWSER_EXTERNAL and browser_opener is not None and not callable(browser_opener):
            raise ValueError('未指定明确的浏览器打开方式')
        self.root = data / 'isolated-login' / uuid.uuid4().hex
        self.server = self.browser = self.login_id = None
        self.browser_mode = browser_mode
        self.browser_opener = browser_opener
        self.messages = queue.Queue()
        self.completed = False
        self.exited = None

    def _read(self, stream):
        try:
            for line in stream:
                message = json.loads(line)
                if isinstance(message, dict) and ('id' in message or
                        message.get('method') == 'account/login/completed'):
                    self.messages.put(message)
        except (OSError, ValueError):
            pass
        finally:
            self.messages.put(None)

    def _send(self, method, params, ident=None):
        request = dict(method=method, params=params)
        if ident is not None:
            request['id'] = ident
        stream = self.server[0].stdin
        stream.write((json.dumps(request) + '\n').encode())
        stream.flush()

    def _request(self, ident, method, params):
        self._send(method, params, ident)
        while time.monotonic() < self.deadline:
            try:
                message = self.messages.get(timeout=.2)
            except queue.Empty:
                continue
            if message is None:
                break
            if message.get('id') == ident:
                if isinstance(message.get('result'), dict):
                    return message['result']
                break
        raise RuntimeError('无法打开登录窗口，请重试')

    def start(self):
        codex = locate_codex()
        browser = locate_browser() if self.browser_mode == BROWSER_ISOLATED else None
        home, cwd = self.root / 'home', self.root / 'cwd'
        paths = [self.root.parent, self.root, home, cwd]
        if browser:
            paths.append(self.root / 'browser')
        for path in paths:
            assert_safe_path(path).mkdir(exist_ok=path == self.root.parent)
            secure_path(path)
        (home / 'config.toml').write_text('cli_auth_credentials_store = "file"\n', encoding='utf8')
        env = os.environ.copy()
        for key in ('OPENAI_API_KEY', 'CODEX_API_KEY', 'CODEX_ACCESS_TOKEN', 'OPENAI_ACCESS_TOKEN',
                    'OPENAI_IDENTITY_TOKEN_FILE', 'OPENAI_FEDERATION_RULE_ID', 'CHATGPT_ACCESS_TOKEN'):
            env.pop(key, None)
        env['CODEX_HOME'] = str(home)
        self.deadline = time.monotonic() + 20
        self.server = start_child([codex, 'app-server', '--listen', 'stdio://', '--strict-config'],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, cwd=cwd, env=env, shell=False)
        threading.Thread(target=self._read, args=(self.server[0].stdout,), daemon=True).start()
        self._request(1, 'initialize', {'clientInfo': {'name': 'chatgptnx', 'version': APP_VERSION}})
        self._send('initialized', {})
        result = self._request(2, 'account/login/start', {'type': 'chatgpt'})
        login_id, url = result.get('loginId'), result.get('authUrl')
        if result.get('type') != 'chatgpt' or not isinstance(login_id, str) or not login_id.strip():
            raise RuntimeError('登录未完成')
        self.login_id = login_id
        if not isinstance(url, str) or any(
                ord(ch) < 0x20 or 0x7f <= ord(ch) <= 0x9f or ch in '\u2028\u2029'
                for ch in url):
            raise RuntimeError('登录地址无效')
        parsed = urlsplit(url)
        if not parsed or parsed.scheme != 'https' or parsed.netloc.lower() not in ('auth.openai.com', 'chatgpt.com'):
            raise RuntimeError('登录地址无效')
        if browser:
            self.browser = start_child([browser, f'--user-data-dir={self.root / "browser"}',
                                        '--no-first-run', '--no-default-browser-check',
                                        '--new-window', url],
                                       cwd=cwd, env=env, shell=False)
        else:
            try:
                opened = (self.browser_opener or open_default_browser)(url)
            except Exception:
                raise RuntimeError('无法打开登录窗口，请重试') from None
            if opened is False:
                raise RuntimeError('无法打开登录窗口，请重试')
        self.deadline = time.monotonic() + 600

    def poll(self):
        now = time.monotonic()
        while not self.completed:
            try:
                message = self.messages.get_nowait()
            except queue.Empty:
                break
            if message is None:
                raise RuntimeError('登录未完成')
            params = message.get('params') or {}
            if message.get('method') == 'account/login/completed' and params.get('loginId') == self.login_id:
                if params.get('success') is not True:
                    raise RuntimeError('登录未完成')
                self.completed = True
                self.deadline = now + 3
        if now >= self.deadline:
            raise RuntimeError('登录未完成')
        if self.completed:
            path = assert_safe_path(self.root / 'home' / 'auth.json')
            if path.is_file():
                with path.open('rb') as stream:
                    raw = stream.read(MAX_LOGIN_BYTES + 1)
                if len(raw) > MAX_LOGIN_BYTES:
                    raise RuntimeError('登录凭据大小异常')
                json.loads(raw)
                return raw
        elif self.browser is not None and self.browser[0].poll() is not None:
            self.exited = self.exited or now
            if now - self.exited >= 1:
                raise RuntimeError('登录未完成')

    def close(self):
        if self.login_id and not self.completed:
            try:
                self._send('account/login/cancel', {'loginId': self.login_id}, 3)
            except (OSError, ValueError):
                pass
        children = (self.browser, self.server) if self.browser is not None else (self.server,)
        for child in children:
            try:
                stop_child(child)
            except (OSError, subprocess.TimeoutExpired):
                pass
        if self.server:
            for stream in (self.server[0].stdin, self.server[0].stdout):
                try:
                    stream.close()
                except OSError:
                    pass
        cleanup(self.root)
