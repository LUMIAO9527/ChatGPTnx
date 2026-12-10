"""Lossless continuation for Codex sessions owned by a terminal, not a window.

The official CLI replays the original local rollout, so nothing here rewrites a
rollout file, synthesizes history or summarizes a conversation. Two channels
share one decision: the generic ``codex exec resume`` call (any Codex CLI, no
shell involved) and a thin Orca worktree tab that runs the same native resume in
a shell whose quoting rules are pinned by ``--shell powershell.exe``. Both are
only entered while the caller holds the single continuation gate.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path

from .desktop_resume import THREAD_ID
from .relay_scope import OrcaProfiles, ScopeUnavailable
from .task_metadata import task_metadata

CLI_TIMEOUT = 600
CREATE_TIMEOUT = 30
_FAILURE_MARKERS = (
    ('cli_resume_unsupported', ('invalid_encrypted_content', 'encrypted content could not be decrypted',
                                'could not be decrypted or parsed')),
    ('cli_resume_auth_failed', ('401', 'unauthorized', 'sign in again', 'token could not be refreshed')),
    ('resumed_turn_limit', ('usage limit', 'usage_limit_exceeded', 'rate limit', 'quota exceeded')),
)
_CONTROL = re.compile(r'[\x00-\x1f\x7f]')
_TITLE_MAX = 40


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


def powershell_literal(value):
    """A single-quoted PowerShell literal; embedded quotes are doubled.

    Inside single quotes PowerShell expands nothing, so ``$``, backticks and
    semicolons stay literal text and a doubled quote cannot end the string.
    """
    if not valid_message(value):
        raise ValueError('resume message')
    return "'" + value.replace("'", "''") + "'"


def resume_command(thread_id, message):
    """The interactive resume typed into the Orca terminal (PowerShell)."""
    if not THREAD_ID.fullmatch(str(thread_id)):
        raise ValueError('thread id')
    return 'codex resume ' + thread_id + ' ' + powershell_literal(message)


def terminal_title(title, thread_id):
    text = _CONTROL.sub(' ', str(title or '')).strip() or str(thread_id)[-8:]
    return '任务接续：' + text[:_TITLE_MAX].strip()


def orca_worktrees(orca=None):
    """Read-only worktree list; an absent or unusable Orca simply yields none."""
    client = orca or OrcaProfiles()
    try:
        result = client.run('worktree', 'ps')
    except ScopeUnavailable:
        return []
    rows = result.get('worktrees') if isinstance(result, dict) else None
    if not isinstance(rows, list):
        return []
    return [row for row in rows if isinstance(row, dict) and isinstance(row.get('path'), str)]


def match_worktree(worktrees, cwd):
    """The worktree that owns this session folder, deepest folder first."""
    if not cwd:
        return None
    wanted = os.path.normcase(os.path.abspath(cwd))
    best, size = None, -1
    for row in worktrees or []:
        if row.get('isArchived') is True:
            continue
        path = os.path.normcase(os.path.abspath(row['path']))
        if (wanted == path or wanted.startswith(path.rstrip('\\/') + os.sep)) and len(path) > size:
            best, size = row, len(path)
    return best


def terminal_command(worktree, title, thread_id, message, executable):
    """Create one tab in the original worktree and leave every older tab alone."""
    if not executable:
        raise ScopeUnavailable('未找到 Orca CLI')
    return [str(executable), 'terminal', 'create', '--worktree', 'path:' + worktree,
            '--title', terminal_title(title, thread_id), '--shell', 'powershell.exe',
            '--keep-open', '--command', resume_command(thread_id, message), '--json']


def _texts(reply):
    found = []
    stack = [reply]
    while stack:
        node = stack.pop()
        if isinstance(node, dict):
            for key, value in node.items():
                if isinstance(value, str) and key in ('message', 'error', 'reason', 'detail', 'type'):
                    found.append(value)
                elif isinstance(value, (dict, list)):
                    stack.append(value)
        elif isinstance(node, list):
            stack.extend(item for item in node if isinstance(item, (dict, list)))
    return found


def event_texts(stdout):
    """Every diagnostic string in a JSONL event stream; raw text stays unparsed."""
    texts = []
    for line in (stdout or '').splitlines():
        line = line.strip()
        if not line.startswith(('{', '[')):
            continue
        try:
            texts.extend(_texts(json.loads(line)))
        except ValueError:
            continue
    return texts


def failure_reason(text):
    """The ledger reason for an explicit failure message, or None when clean."""
    lowered = text.lower()
    for reason, markers in _FAILURE_MARKERS:
        if any(marker in lowered for marker in markers):
            return reason
    return None


def classify(returncode, stdout='', stderr=''):
    """Map one CLI result onto the ledger vocabulary, never inventing success."""
    combined = ' '.join(event_texts(stdout))
    reason = failure_reason(combined)
    if reason:
        return 'failed', reason
    if returncode == 0:
        return 'done', 'cli_resume_started'
    if any(token in (stderr or '').lower() for token in ('not found', 'no such file')):
        return 'failed', 'cli_resume_unavailable'
    return 'failed', 'resumed_turn_failed'


def _run(command, *, cwd, home=None, timeout=CLI_TIMEOUT):
    environment = dict(os.environ)
    if home:
        environment['CODEX_HOME'] = str(home)
    return subprocess.run(command, cwd=str(cwd), env=environment, stdin=subprocess.DEVNULL,
                          capture_output=True, text=True, encoding='utf-8', errors='replace',
                          timeout=timeout)


def _task_folder(home, cwd):
    """The session's own folder, or a neutral existing one, never a guessed root."""
    for candidate in (cwd, home):
        if candidate and Path(candidate).is_dir():
            return candidate
    return Path(home)


def _orca_tab(worktree, info, item, message, folder, executable, requester, log):
    """Start the native resume in the original worktree, or report it unknown."""
    try:
        command = terminal_command(worktree['path'], info.get('title'), item['thread_id'],
                                   message, executable)
        reply = requester(command, cwd=folder, timeout=CREATE_TIMEOUT)
        payload = json.loads(getattr(reply, 'stdout', '') or '{}')
    except (OSError, ValueError, subprocess.SubprocessError):
        # A rejected tab creation may still have opened one; retrying would
        # open duplicate tabs, so the outcome stays explicitly unconfirmed.
        if log:
            log.warning('cli_resume_orca_create_unconfirmed')
        return 'failed', 'action_outcome_unknown'
    if getattr(reply, 'returncode', 1) == 0 and isinstance(payload, dict) and payload.get('ok') is True:
        if log:
            log.info('cli_resume_channel=orca_worktree')
        return 'done', 'cli_resume_started'
    if log:
        log.warning('cli_resume_orca_create_rejected')
    return 'failed', 'action_outcome_unknown'


def attempt_terminal_continuation(home, item, message, *, log=None, run=None,
                                  orca=None, worktrees=None):
    """Continue one terminal-owned task; returns ``(state, reason)``.

    A worktree match starts the native resume in a new tab and is finished as
    soon as the tab exists.  Every other case falls back to the generic CLI
    channel, and an unconfirmed CLI outage is never retried on its own.
    """
    thread_id = item.get('thread_id')
    if not THREAD_ID.fullmatch(str(thread_id)):
        return 'failed', 'invalid_task_id'
    if not valid_message(message):
        return 'failed', 'invalid_resume_message'
    info = task_metadata(home, [thread_id]).get(thread_id, {})
    task_home = info.get('codex_home') or home
    folder = _task_folder(home, info.get('cwd'))
    requester = run or _run
    client = orca or OrcaProfiles()
    executable = getattr(client, 'executable', None)
    rows = orca_worktrees(client) if worktrees is None else worktrees
    worktree = match_worktree(rows, info.get('cwd'))
    if worktree and executable:
        return _orca_tab(worktree, info, item, message, folder, executable, requester, log)
    try:
        command = codex_exec_command(thread_id, message)
    except ValueError:
        return 'failed', 'invalid_resume_message'
    try:
        reply = requester(command, cwd=folder, home=task_home, timeout=CLI_TIMEOUT)
    except subprocess.TimeoutExpired:
        # The CLI did run; a retry could start a second turn on the same thread.
        return 'failed', 'action_outcome_unknown'
    except (OSError, subprocess.SubprocessError):
        return 'failed', 'cli_resume_unavailable'
    state, reason = classify(getattr(reply, 'returncode', 1), getattr(reply, 'stdout', ''),
                             getattr(reply, 'stderr', ''))
    if log:
        log.info('cli_resume_channel=cli state=%s reason=%s', state, reason)
    return state, reason


def observed_turn(home, item):
    """The turn a CLI resume produced, so the ledger can watch its real outcome."""
    from .desktop_resume import latest_turn
    record = latest_turn(home, item.get('thread_id'))
    if not record or not THREAD_ID.fullmatch(str(record.get('turn_id', ''))):
        return None
    if record['turn_id'] == item.get('turn_id'):
        return None
    return record