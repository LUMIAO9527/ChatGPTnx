"""Only the indexed Codex CLI, using its managed home and a literal argv."""
import os
import re
import shutil
import subprocess
from pathlib import Path

from ..turns import THREAD_ID

_CONTROL = re.compile(r'[\x00-\x1f\x7f]')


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


def inspect(home, info, thread, message):
    executable = shutil.which('codex.exe')
    if not executable:
        raise ValueError('未找到 Codex CLI')
    folder = info.get('cwd') or home
    if not Path(folder).is_dir():
        raise ValueError('原任务目录不可用')
    return codex_exec_command(thread, message, executable), folder


def send_once(home, action):
    command, folder = action
    # exec can run for hours. It does not return a correlatable turn ID.
    subprocess.Popen(command, cwd=folder, env=dict(os.environ, CODEX_HOME=str(home)),
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                     stderr=subprocess.DEVNULL, creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    return 'failed', '已调用 CLI，请核对原任务'
