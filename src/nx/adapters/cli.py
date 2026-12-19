"""Only the indexed Codex CLI, using its managed home and a literal argv."""
import json
import os
import re
import shutil
import subprocess
import threading
from pathlib import Path

from ..storage import fingerprint
from ..turns import THREAD_ID

_CONTROL = re.compile(r'[\x00-\x1f\x7f]')
WARNING_LIMIT = 4
_spawn = threading.local()


def valid_message(value):
    """One printable line, exactly as the settings page validates it."""
    return (isinstance(value, str) and value == value.strip() and 1 <= len(value) <= 200
            and value.isprintable() and not _CONTROL.search(value))


def codex_exec_command(thread_id, message, executable='codex'):
    """The generic channel: an argument array, never a command string."""
    if not THREAD_ID.fullmatch(str(thread_id)):
        raise ValueError('thread id')
    if not valid_message(message):
        raise ValueError('resume message')
    return [executable, 'exec', 'resume', thread_id, message, '--json', '--skip-git-repo-check']


def locate_codex():
    """Resolve a trusted native codex.exe, never a .cmd/.ps1 shell shim."""
    found = shutil.which('codex.exe')
    if found and str(found).lower().endswith('.exe'):
        return found
    if os.name != 'nt':
        return None
    home = Path.home()
    roaming = Path(os.getenv('APPDATA') or home / 'AppData' / 'Roaming')
    local = Path(os.getenv('LOCALAPPDATA') or home / 'AppData' / 'Local')
    for prefix in (roaming / 'npm', local / 'npm'):
        package = prefix / 'node_modules' / '@openai' / 'codex'
        if not package.is_dir():
            continue
        for pattern in (
            'node_modules/@openai/codex-*/vendor/*/bin/codex.exe',
            'vendor/*/bin/codex.exe',
            'node_modules/@openai/codex-*/vendor/*/codex.exe',
            'vendor/*/codex.exe',
            'bin/codex.exe',
        ):
            for candidate in sorted(package.glob(pattern)):
                if candidate.is_file():
                    return str(candidate)
        for root in (package / 'node_modules' / '@openai', package / 'vendor'):
            if not root.is_dir():
                continue
            for candidate in sorted(root.rglob('codex.exe')):
                if candidate.is_file():
                    return str(candidate)
    return None


def inspect(home, info, thread, message):
    executable = locate_codex()
    if not executable:
        raise ValueError('未找到 Codex CLI')
    folder = info.get('cwd') or home
    if not Path(folder).is_dir():
        raise ValueError('原任务目录不可用')
    return codex_exec_command(thread, message, executable), folder


def _known_warning(event):
    if event.get('type') != 'item.completed':
        return False
    item = event.get('item')
    return (isinstance(item, dict) and item.get('type') == 'error'
            and item.get('severity') == 'warning')


def _watch(process, thread, ready, started):
    # Only the dedicated child's ordered JSON events identify our execution.
    # Keep draining after the decision so long tasks cannot block on stdout.
    try:
        pipe = process.stdout
        try:
            stage = 0
            warnings = 0
            while True:
                line = pipe.readline(65537)
                if not isinstance(line, bytes) or not line.endswith(b'\n') or len(line) > 65536:
                    return
                event = json.loads(line.decode('utf-8'))
                if not isinstance(event, dict):
                    return
                if 'thread_id' in event and event.get('thread_id') != thread:
                    return
                kind = event.get('type')
                if stage == 0:
                    if kind != 'thread.started' or 'thread_id' not in event:
                        return
                    stage = 1
                    continue
                if kind == 'turn.started':
                    started.set()
                    break
                if _known_warning(event) and warnings < WARNING_LIMIT:
                    warnings += 1
                    continue
                return
        finally:
            ready.set()
            with pipe:
                while isinstance(chunk := pipe.read(65536), bytes) and chunk:
                    pass
    except (ValueError, OSError, RecursionError):
        pass


class _SpawnWindow:
    def __init__(self, after_spawn=None, expected_auth=None):
        self.after_spawn = after_spawn
        self.expected_auth = expected_auth

    def __enter__(self):
        self.previous = (
            getattr(_spawn, 'after_spawn', None),
            getattr(_spawn, 'expected_auth', None),
        )
        _spawn.after_spawn = self.after_spawn
        _spawn.expected_auth = self.expected_auth
        return self

    def __exit__(self, *exc):
        _spawn.after_spawn, _spawn.expected_auth = self.previous
        return False


def spawn_window(*, after_spawn=None, expected_auth=None):
    return _SpawnWindow(after_spawn, expected_auth)


def send_once(home, action):
    command, folder = action
    auth = Path(home) / 'auth.json'
    before = fingerprint(auth)
    expected = getattr(_spawn, 'expected_auth', None)
    if expected is not None and (not before or before != expected):
        return 'failed', '未确认目标账号'
    process = subprocess.Popen(
        command,
        cwd=folder,
        env=dict(os.environ, CODEX_HOME=str(home)),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0),
    )
    hook = getattr(_spawn, 'after_spawn', None)
    if hook is not None:
        _spawn.after_spawn = None
        hook()
    ready, started = threading.Event(), threading.Event()
    threading.Thread(target=_watch, args=(process, command[3], ready, started), daemon=True).start()
    if ready.wait(8) and started.is_set() and before and fingerprint(auth) == before:
        return 'done', 'CLI 已在原任务启动接续'
    return 'failed', '已调用 CLI，请核对原任务'
