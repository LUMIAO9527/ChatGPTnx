"""Resume relay-affected tasks through the user's existing ChatGPT desktop window."""
from __future__ import annotations

import os
import re
import sqlite3
import subprocess
from pathlib import Path

from .. import app_bridge
from ..turns import THREAD_ID, latest_turn, continuation_guard, turn_failure_reason
from ..history_store import latest_database, read_only as _read_only
from ..storage import fingerprint

def title_prefixes(home, thread_ids):
    """Resolve visible titles for a batch while rejecting ambiguous prefixes."""
    path = latest_database(home, 'state_*.sqlite')
    if not path:
        return {}
    try:
        with _read_only(path) as db:
            columns = {r[1] for r in db.execute('PRAGMA table_info(threads)')}
            name_column = 'name' if 'name' in columns else 'NULL'
            rows = db.execute(f'SELECT id, {name_column}, title, archived FROM threads').fetchall()
            aliases = {}
            if 'rollout_path' in columns:
                for thread, rollout in db.execute('SELECT id, rollout_path FROM threads'):
                    # Desktop keeps its visible ID while a replaced runtime gets
                    # a suffix ID in both the rollout filename and turn history.
                    match = re.search(r'_([0-9a-f-]{36})\.jsonl$', str(rollout or ''))
                    if match and THREAD_ID.fullmatch(match[1]):
                        aliases.setdefault(match[1], set()).add(thread)
    except (OSError, sqlite3.Error):
        return {}
    def prefix(title):
        if '## My request:' in title:
            title = title.split('## My request:', 1)[1].strip()
        return title.replace('\r', ' ').replace('\n', ' ')[:24]
    titles = {thread: prefix(name or title or '') for thread, name, title, archived in rows
              if isinstance(name or title, str) and (name or title)}
    active = {thread for thread, _, _, archived in rows if not archived}
    # UI Automation exposes a shortened title, not the technical thread ID.
    # Archived tasks can still be open in a desktop window. Include them in
    # collision detection, but never enqueue them as active resume targets.
    resolved = {}
    indexed = {row[0] for row in rows}
    for thread in set(thread_ids):
        matches = aliases.get(thread, set()) | ({thread} if thread in indexed else set())
        if len(matches) != 1:
            resolved[thread] = None
            continue
        canonical = next(iter(matches))
        wanted = titles.get(canonical) if canonical in active else None
        resolved[thread] = wanted if wanted and sum(t.startswith(wanted) for t in titles.values()) == 1 else None
    return resolved



def title_prefix(home, thread_id):
    return title_prefixes(home, [thread_id]).get(thread_id)


def _desktop_command(home, script, thread_id, prefix, action, settings_file=None, *, expected_auth_hash=None):
    auth_file = Path(home) / 'auth.json'
    auth_hash = expected_auth_hash or fingerprint(auth_file)
    if not auth_hash:
        return None
    command = ['powershell.exe', '-NoLogo', '-NoProfile', '-NonInteractive',
               '-ExecutionPolicy', 'Bypass', '-File', str(script),
               '-ThreadId', thread_id, '-TitlePrefix', prefix, '-Action', action,
               '-AuthFile', str(auth_file), '-ExpectedAuthHash', auth_hash]
    if settings_file:
        command.extend(['-SettingsFile', str(settings_file)])
    return command


def _invoke(command):
    return subprocess.run(command, capture_output=True, text=True,
                          encoding='utf-8', errors='replace', timeout=28,
                          creationflags=0x08000000 if os.name == 'nt' else 0)


def navigate_existing_task(home, script, thread_id, settings_file=None):
    """An explicit user request may navigate, but never launch another client."""
    if not THREAD_ID.fullmatch(str(thread_id)):
        return {'ok': False, 'error': '任务编号不合法'}
    if settings_file:
        from ..desktop_location import locate_task
        state, reason = locate_task(home, thread_id, settings_file)
        if state == 'located':
            return {'ok': True}
        if reason in ('account_changed', 'bridge_target_mismatch', 'task_navigation_unconfirmed'):
            return {'ok': False, 'error': '未确认原任务已打开，请在桌面端检查'}
    prefix = title_prefix(home, thread_id)
    if not prefix:
        return {'ok': False, 'error': '无法唯一定位原任务，请在桌面端打开'}
    command = _desktop_command(home, script, thread_id, prefix, 'failed')
    if not command:
        return {'ok': False, 'error': '无法核对当前桌面账号'}
    try:
        result = _invoke(command + ['-NavigateOnly'])
        label = (result.stdout or '').strip().splitlines()[-1:]
        if result.returncode == 0 and label == ['opened:existing_task']:
            return {'ok': True}
        errors = {'skip:desktop_not_running': '请先打开 ChatGPT 桌面端',
                  'skip:desktop_window_ambiguous': '无法确定接续目标窗口',
                  'skip:account_changed': '桌面账号已变化，请重试'}
        return {'ok': False, 'error': errors.get(label[0] if label else '',
                                                 '未定位到原任务，请在当前桌面端打开')}
    except (OSError, subprocess.TimeoutExpired):
        return {'ok': False, 'error': '当前桌面窗口暂不可操作，请在桌面端打开原任务'}



def inspect(paths, item, stop, log):
    home = paths.home
    before, reason = continuation_guard(home, item)
    if not before:
        raise ValueError(reason)
    prefix = title_prefix(home, item['thread_id'])
    if prefix and item['failure_kind'] != 'model_not_supported':
        command = _desktop_command(home, paths.desktop_resume_ps1, item['thread_id'], prefix,
                                   'interrupted', item['settings_file'], expected_auth_hash=before)
        result = _invoke(command + ['-DryRun'])
        if not result.returncode and result.stdout.strip().endswith('ready:native_continue'):
            return command
    if item['failure_kind'] == 'interrupted':
        raise ValueError('未找到唯一的继续按钮')
    state, reason = app_bridge.resume_existing(home, item, stop, log, probe=True)
    if state != 'ready':
        raise ValueError(reason)
    return None


def send_once(home, item, action, stop, log):
    if action is None:
        return app_bridge.resume_existing(home, item, stop, log)
    if not stop.is_set() and continuation_guard(home, item)[0] == item['target_auth_sha']:
        result = _invoke(action)
        if not result.returncode and result.stdout.strip().endswith('clicked:native_continue'):
            item['receipt'] = dict(turn=item['turn_id'], native=True)
            return 'sent', '已点击继续，等待启动'
    return 'failed', '点击结果待核实'


def observe(home, item, receipt):
    turn = receipt['turn']
    current = latest_turn(home, item['thread_id'], turn)
    if receipt.get('native') and (not current or current['status'] not in ('inProgress', 'completed')):
        # Native Continue may leave the original turn unchanged. Only link
        # a newer turn started since the claim (history uses whole seconds).
        latest = latest_turn(home, item['thread_id'])
        if (not latest or latest['turn_id'] == turn or not latest.get('started_at')
                or latest['started_at'] < int(item['occupied_at'])):
            return None
        current, turn = latest, latest['turn_id']
    if current and current['started_at']:
        if current['status'] in ('inProgress', 'completed'):
            return 'done', '已在桌面端接续', turn
        if current['status'] == 'failed':
            return 'failed', turn_failure_reason(current.get('error')), turn
