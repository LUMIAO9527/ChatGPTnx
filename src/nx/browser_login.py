"""Interactive OpenAI authorization in a visible, per-login browser profile."""
import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit


def executables():
    import winreg
    browser = None
    for name in ('msedge.exe', 'chrome.exe'):
        for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
            try:
                with winreg.OpenKey(hive, rf'SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}') as key:
                    candidate = Path(winreg.QueryValue(key, '').strip('"'))
                if candidate.is_file():
                    browser = candidate
                    break
            except OSError:
                pass
        if browser:
            break
    if not browser:
        raise RuntimeError('未找到可用的 Edge 或 Chrome')
    result = subprocess.run(['powershell.exe', '-NoProfile', '-NonInteractive', '-Command',
        "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); (Get-AppxPackage OpenAI.Codex | Select-Object -First 1).InstallLocation"],
        capture_output=True, timeout=15, creationflags=subprocess.CREATE_NO_WINDOW)
    location = result.stdout.decode('utf-8-sig').strip()
    cli = Path(location) / 'app/resources/codex.exe'
    if not location or not cli.is_file():
        found = shutil.which('codex.exe')
        if not found:
            raise RuntimeError('未找到桌面端的 Codex App Server')
        cli = Path(found)
    return cli, browser


class BrowserLogin:
    def __init__(self, paths):
        self.cli, self.browser = executables()
        self.paths = paths
        self.server = self.window = self.profile = None
        self.events = queue.Queue()
        self.login_id = self.email = None
        self.error = ''

    def send(self, ident, method, params):
        self.server.stdin.write(json.dumps(dict(id=ident, method=method, params=params)) + '\n')
        self.server.stdin.flush()

    def start(self):
        self.server = subprocess.Popen([str(self.cli), '-c', 'cli_auth_credentials_store="file"', 'app-server'],
            env={**os.environ, 'CODEX_HOME': str(self.paths.home)}, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True, encoding='utf-8', creationflags=subprocess.CREATE_NO_WINDOW)
        stream = self.server.stdout
        def read():
            try:
                for line in stream:
                    self.events.put(json.loads(line))
            finally:
                self.events.put(None)
        threading.Thread(target=read, daemon=True).start()
        for ident, method, params in [(1, 'initialize', {'clientInfo': {'name':'chatgptnx','version':'1'}}),
                                      (2, 'account/login/start', {'type':'chatgpt'})]:
            self.send(ident, method, params)
            deadline = time.monotonic() + 25
            while True:
                msg = self.events.get(timeout=max(0, deadline-time.monotonic()))
                if msg is None:
                    raise RuntimeError('授权服务已退出')
                if msg.get('id') == ident:
                    if 'error' in msg:
                        raise RuntimeError('授权服务未能启动登录')
                    break
        result = msg['result']
        url = result['authUrl']
        dest = urlsplit(url)
        if dest.scheme != 'https' or dest.hostname not in ('auth.openai.com','chatgpt.com') or dest.username:
            raise RuntimeError('授权地址无效')
        self.login_id = result['loginId']
        self.profile = Path(tempfile.mkdtemp(prefix='login-browser-', dir=self.paths.data))
        self.window = subprocess.Popen([str(self.browser), '--user-data-dir='+str(self.profile),
            '--guest','--no-first-run','--no-default-browser-check','--disable-sync','--disable-background-mode',
            '--new-window',url], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def poll(self):
        while not self.events.empty() and not self.error and not self.email:
            msg = self.events.get_nowait()
            if msg is None:
                self.error = '授权服务已退出，请取消后重试'
            elif msg.get('method') == 'account/login/completed':
                result = msg.get('params') or {}
                if result.get('loginId') == self.login_id:
                    if result.get('success'):
                        self.send(3, 'account/read', {'refreshToken':False})
                    else:
                        self.error = '授权未完成，请取消后重试'
            elif msg.get('id') == 3:
                account = (msg.get('result') or {}).get('account') or {}
                self.email = account.get('email') if account.get('type') == 'chatgpt' else None
                if not self.email:
                    self.error = '授权账号缺少可核对的邮箱'
        return self.email

    def close(self):
        if self.server:
            if self.server.poll() is None:
                self.server.terminate()
            self.server.wait(timeout=10)
        if self.window and self.window.poll() is None:
            subprocess.run(['taskkill','/PID',str(self.window.pid),'/T','/F'], capture_output=True,
                           creationflags=subprocess.CREATE_NO_WINDOW, timeout=15)
            self.window.wait(timeout=10)
        if self.profile and self.profile.exists():
            for attempt in range(10):
                try:
                    shutil.rmtree(self.profile)
                    break
                except PermissionError:
                    if attempt == 9:
                        raise
                    time.sleep(.2)
