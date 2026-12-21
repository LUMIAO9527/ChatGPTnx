"""Read-only, transactional detection of top-level quota and model refusals.

The same projection holds desktop, Codex CLI and Orca sessions, so one query
covers every client. Nothing here writes to the Codex databases.
"""
from __future__ import annotations
import json
import re
import sqlite3
import time
from pathlib import Path
from .history_store import latest_database, normalized_path, read_only
from .diagnostics import exception_location
from .quota_policy import number
from .task_metadata import continuation_channel, task_exclusion, task_metadata

MODEL = r'[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}'


def rejected_model(home, thread, turn, error):
    match = re.search(r"'(" + MODEL + r")'", str(error.get('message') or ''))
    if match:
        return match[1]
    # Only the rejected turn's context can identify the model. Never infer
    # it from the current default or another turn in the same conversation.
    try:
        index = latest_database(home, 'state_*.sqlite')
        if not index:
            return None
        with read_only(index) as db:
            row = db.execute('SELECT rollout_path FROM threads WHERE id=?', (thread,)).fetchone()
        if not row or not row[0]:
            return None
        path = Path(row[0]).resolve()
        if not path.is_relative_to((home / 'sessions').resolve()) or path.suffix != '.jsonl':
            return None
        with path.open('rb') as stream:
            stream.seek(max(0, path.stat().st_size - 4 * 1024 * 1024))
            for line in stream:
                if b'turn_context' not in line:
                    continue
                try:
                    entry = json.loads(line)
                except ValueError:
                    continue
                payload = entry.get('payload') or {}
                if entry.get('type') == 'turn_context' and payload.get('turn_id') == turn:
                    model = payload.get('model')
                    return model if isinstance(model, str) and re.fullmatch(MODEL, model) else None
    except (OSError, sqlite3.Error, AttributeError, TypeError, ValueError):
        pass
    return None


def relay_idle(home):
    """Check the shared desktop/CLI/Orca projection and recent rollout writes."""
    now = time.time()
    cutoff = now - 120
    path = latest_database(home, 'thread_history_*.sqlite')
    try:
        if path:
            with read_only(path) as db:
                if db.execute("""
                    SELECT 1 FROM thread_turns t
                    JOIN (SELECT thread_id, MAX(rollout_ordinal) ordinal
                          FROM thread_turns GROUP BY thread_id) l
                      ON l.thread_id = t.thread_id AND l.ordinal = t.rollout_ordinal
                    WHERE t.completed_at >= ? OR (t.status = ? AND t.started_at >= ?)
                    LIMIT 1
                """, (cutoff, 'inProgress', now - 7 * 86400)).fetchone():
                    return False
        sessions = Path(home) / 'sessions'
        # A resumed thread keeps its original date directory.
        if any(p.stat().st_mtime >= cutoff for p in sessions.rglob('rollout-*.jsonl*')):
            return False
    except (OSError, sqlite3.Error):
        return False
    return True


THREAD_ID = re.compile(r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$')


def task_events(home, events, *, require_origin=False):
    """Scope shared history to top-level tasks, whichever client owns them.

    Codex CLI and Orca sessions live in the same read-only projection as the
    desktop ones, so they are real continuation candidates now. Hidden agent
    work, guardian reviews and archived rows are still dropped here, and a
    legacy record without an indexed identity stays locatable by ID alone.
    """
    events = list(events)
    if not events:
        return events
    metadata = task_metadata(home, [event.get('thread_id') for event in events])
    result = []
    for event in events:
        info = metadata.get(event.get('thread_id'), {})
        if not task_exclusion(info) and (not require_origin or info.get('originator')):
            result.append(event)
    return result


def _history(home):
    return latest_database(home, 'thread_history_*.sqlite')


def latest_turn(home, thread_id, turn_id=None, *, strict=False):
    """Read the latest turn, or one exact observed turn even after later messages."""
    if not THREAD_ID.fullmatch(str(thread_id)):
        return None
    path = _history(home)
    if not path:
        if strict:
            raise FileNotFoundError('history')
        return None
    try:
        with read_only(path) as db:
            query = ('SELECT turn_id, status, error_json, started_at, completed_at '
                     'FROM thread_turns WHERE thread_id = ? ')
            args = (thread_id,)
            if turn_id is not None:
                query += 'AND turn_id = ? '
                args += (turn_id,)
            else:
                query += 'AND rollout_ordinal=(SELECT MAX(rollout_ordinal) FROM thread_turns WHERE thread_id=?)'
                args += (thread_id,)
            rows = db.execute(query, args).fetchmany(2)
            row = rows[0] if len(rows) == 1 else None
    except (OSError, sqlite3.Error):
        if strict:
            raise
        return None
    if not row:
        return None
    try:
        error = json.loads(row[2]) if row[2] is not None else None
    except (TypeError, ValueError):
        if strict:
            raise
        return None
    return {'turn_id': row[0], 'status': row[1], 'error': error,
            'started_at': row[3], 'completed_at': row[4]}


def live_credential(home, expected_key):
    """One read of the live credential, if its byte digest names the expected account.

    One read is the whole point: a digest and an identity taken by two reads can
    describe two different files, which is how a credential replaced inside the
    confirmation window used to pass as the target. Returns (facts, reason) and
    never a token string.
    """
    from .storage import credential_facts
    facts = credential_facts(Path(home) / 'auth.json')
    if (not facts or not facts['subject'] or not facts['email'] or not facts['workspace']
            or not isinstance(expected_key, str) or not re.fullmatch(r'[0-9a-f]{64}', expected_key)):
        return None, 'account_guard_unavailable'
    if facts['account_key'] != expected_key:
        return None, 'account_changed'
    return facts, ''


def continuation_guard(home, item):
    """Bind an action to the queued account identity, not just a stable file."""
    facts, reason = live_credential(home, item.get('expected_account_key'))
    return (facts['digest'] if facts else None), reason


def turn_failure_reason(error):
    """Classify a confirmed failed turn without recording its private message."""
    if not isinstance(error, dict):
        return 'resumed_turn_failed'
    code = str(error.get('codexErrorInfo') or '')
    message = str(error.get('message') or '').lower()
    if '401' in message or 'unauthorized' in message:
        return 'resume_auth_failed'
    if code == 'modelNotFound':
        return 'model_not_supported'
    if code == 'usageLimitExceeded':
        return 'resumed_turn_limit'
    if code == 'serverOverloaded' or 'at capacity' in message:
        return 'resumed_turn_overloaded'
    if code == 'other' and 'network' in message:
        return 'resumed_turn_network'
    return 'resumed_turn_failed'


def message_resume_eligible(error):
    return turn_failure_reason(error) in ('resumed_turn_limit', 'model_not_supported')


def _stop_or_unreadable(home, thread, turn):
    """A turn_aborted event may be the only stop evidence in desktop history."""
    try:
        with read_only(latest_database(home, 'state_*.sqlite')) as db:
            if 'rollout_path' not in {r[1] for r in db.execute('PRAGMA table_info(threads)')}:
                return False
            row = db.execute('SELECT rollout_path FROM threads WHERE id=?', (thread,)).fetchone()
        if not row or not row[0]:
            return False
        path = normalized_path(row[0])
        if not path.is_relative_to(normalized_path(Path(home) / 'sessions')) or path.suffix != '.jsonl':
            return True
        with path.open('rb') as stream:
            stream.seek(max(0, path.stat().st_size - 1024 * 1024))
            for line in stream:
                if b'turn_aborted' not in line:
                    continue
                entry = json.loads(line)
                payload = entry.get('payload') or {}
                if (entry.get('type') == 'event_msg' and payload.get('type') == 'turn_aborted'
                        and payload.get('turn_id') in (None, turn)):
                    return True
    except (OSError, sqlite3.Error, AttributeError, TypeError, ValueError):
        return True
    return False


def classify(home, thread, record, *, switch=None, channel=None):
    if not record:
        return {}
    error = record.get('error')
    if record['status'] == 'interrupted':
        if channel != 'desktop' or not switch or not switch.get('operation_id'):
            return {}
        # Stop-App precedes the auth write. Older facts only have its mtime.
        start, at, end = record.get('started_at'), switch.get('switch_at'), record.get('completed_at')
        began = switch.get('switch_started_at')
        if not all(number(t) for t in (start, at, end)):
            return {}
        if began is not None and (not number(began) or not 0 < began <= at + .001):
            return {}
        window_start = began - 2 if began is not None else at - 15
        if (error not in (None, {}, {'switchOperationId': switch['operation_id']})
                or not 0 < start <= at or not max(start, window_start) <= end <= at + 10
                or not switch.get('origin_auth_sha') or not switch.get('target_auth_sha')
                or switch['origin_auth_sha'] == switch['target_auth_sha']
                or not switch.get('origin') or switch['origin'] == switch.get('target')
                or _stop_or_unreadable(home, thread, record['turn_id'])):
            return {}
        return dict(failure_kind='interrupted', operation=switch['operation_id'],
                    started_at=start, completed_at=end)
    if record['status'] != 'failed' or not message_resume_eligible(error):
        return {}
    if turn_failure_reason(error) == 'model_not_supported':
        return dict(failure_kind='model_not_supported',
                    rejected_model=rejected_model(home, thread, record['turn_id'], error))
    return dict(failure_kind='usage_limit')


def route(home, info):
    if info.get('kind') != 'task' or task_exclusion(info) or info.get('parent_id'):
        return None
    if info.get('codex_home') and Path(info['codex_home']).resolve() != Path(home).resolve():
        return None
    source = (info.get('originator') or '').casefold()
    if source in ('orca', 'orca_desktop', 'orca desktop'):
        return 'orca'
    if source in ('codex_cli_rs', 'codex_cli', 'codex cli', 'codex_exec'):
        return 'cli'
    if source and continuation_channel(info) == 'desktop':
        return 'desktop'


class UsageLimitWatcher:
    """Commit the cursor after durable consumption. Duplicate delivery is safe."""
    def __init__(self, codex_home, store=None):
        self.codex_home = Path(codex_home)
        self.store = store
        self.path = self.failure = None
        self.available = False
        self.discovered = False
        self.audit = 0

    def _save(self, path, boundary, seen):
        if self.store:
            self.store.cursor(dict(path=str(path), inode=path.stat().st_ino,
                                   boundary=boundary, seen=sorted(seen)))
        self.path, self.completed_at, self.seen = path, boundary, seen

    def prime(self):
        self.poll(baseline=True)
        return self.available

    def poll(self, consume=None, baseline=False):
        self.available, self.failure = False, None
        try:
            path = latest_database(self.codex_home, 'thread_history_*.sqlite', strict=True)
            if path is None:
                if self.discovered:
                    raise FileNotFoundError('history_database_missing')
                return []
            self.discovered = True
            inode = path.stat().st_ino
            initial = baseline or (path, inode) != (self.path, getattr(self, 'inode', None))
            saved = self.store.data.get('cursor', {}) if self.store else {}
            if initial and saved.get('path') == str(path) and saved.get('inode') == inode:
                self.path, self.inode = path, inode
                self.completed_at = saved['boundary']
                self.seen = {tuple(pair) for pair in saved['seen']}
                self.available = True
                return []
            audit = initial or time.monotonic() >= self.audit
            with read_only(path) as db:
                db.execute('BEGIN')
                newest = db.execute('SELECT COALESCE(MAX(completed_at),0) FROM thread_turns').fetchone()[0]
                rows = db.execute("""
                    SELECT thread_id,turn_id,started_at,completed_at,error_json,status
                    FROM thread_turns t WHERE completed_at>=?
                    AND status IN ('failed','interrupted')
                    AND rollout_ordinal=(SELECT MAX(rollout_ordinal) FROM thread_turns
                                         WHERE thread_id=t.thread_id)
                    ORDER BY completed_at,thread_id,turn_id
                """, (0 if audit else self.completed_at - 5,)).fetchall()
        except (OSError, sqlite3.Error, ValueError, TypeError) as error:
            self.failure = exception_location(error)
            return []
        seen = set() if initial else self.seen.copy()
        events = []
        for thread, turn, start, end, raw, status in rows:
            key = thread, turn
            if key in seen:
                continue
            if initial:
                seen.add(key)
                continue
            try:
                error = json.loads(raw) if raw is not None else None
            except (TypeError, ValueError):
                continue
            # Consumption takes the desktop gate. The commit may still be
            # in flight here, so defer attribution until inside that gate.
            cause = (dict(failure_kind='interrupted') if status == 'interrupted' and self.store
                     else classify(self.codex_home, thread, dict(turn_id=turn, status=status, error=error)))
            if cause:
                events.append(dict(thread_id=thread, turn_id=turn, started_at=start or 0,
                                   completed_at=end, **cause))
            seen.add(key)
        events = task_events(self.codex_home, events)
        if events and consume:
            consume(events)
        if initial or newest != self.completed_at or seen != self.seen:
            self._save(path, newest, seen)
        if audit:
            self.audit = time.monotonic() + 60
        self.inode, self.available = inode, True
        return events
