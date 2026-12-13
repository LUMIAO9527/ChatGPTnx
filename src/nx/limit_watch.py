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
from .history_store import latest_database, read_only
from .diagnostics import exception_location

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


class UsageLimitWatcher:
    def __init__(self, codex_home: Path):
        self.codex_home = Path(codex_home)
        self.path = None
        self.completed_at = 0
        self.seen = set()
        self.available = False
        self.failure = None

    def _database(self):
        return latest_database(self.codex_home, 'thread_history_*.sqlite')

    def prime(self):
        """Startup and schema migrations never replay old failures."""
        self.available = False
        self.failure = None
        path = self._database()
        if not path:
            return False
        try:
            with read_only(path) as db:
                db.execute('BEGIN')
                newest = int(db.execute('SELECT COALESCE(MAX(completed_at),0) FROM thread_turns').fetchone()[0] or 0)
                rows = db.execute('SELECT thread_id,turn_id FROM thread_turns WHERE completed_at>=?', (newest,)).fetchall()
        except (OSError, sqlite3.Error, ValueError, TypeError) as error:
            self.failure = exception_location(error)
            return False
        self.path, self.completed_at = path, newest
        self.seen = {(str(thread),str(turn)) for thread,turn in rows}
        self.available = True
        return True

    def poll(self, consume=None):
        """Emit once. With a consumer, advance only after it returns successfully."""
        self.available = False
        self.failure = None
        path = self._database()
        if not path:
            return []
        if self.path is None or path != self.path:
            self.prime()
            return []
        try:
            with read_only(path) as db:
                db.execute('BEGIN')
                newest = int(db.execute('SELECT COALESCE(MAX(completed_at),0) FROM thread_turns').fetchone()[0] or 0)
                rows = db.execute('SELECT thread_id,turn_id,started_at,completed_at,error_json '
                    'FROM thread_turns WHERE status=? AND error_json IS NOT NULL '
                    'AND completed_at>=? ORDER BY completed_at,thread_id,turn_id',
                    ('failed',self.completed_at)).fetchall()
        except (OSError, sqlite3.Error, ValueError, TypeError) as error:
            self.failure = exception_location(error)
            return []
        self.available = True
        events, next_seen = [], set(self.seen)
        for thread,turn,started,completed,raw in rows:
            key = str(thread),str(turn)
            if key in next_seen:
                continue
            next_seen.add(key)
            try:
                error = json.loads(raw)
                code = error.get('codexErrorInfo') if isinstance(error, dict) else None
                if code in ('usageLimitExceeded', 'modelNotFound'):
                    events.append({'thread_id':key[0],'turn_id':key[1],
                                   'started_at':int(started or 0),'completed_at':int(completed or 0)})
                    if code == 'usageLimitExceeded':
                        events[-1]['failure_kind'] = 'usage_limit'
                    else:
                        events[-1].update(failure_kind='model_not_supported',
                                          rejected_model=rejected_model(self.codex_home, *key, error))
            except (TypeError, ValueError, OverflowError):
                continue
        from .desktop_resume import task_events
        events = task_events(self.codex_home, events)
        if events and consume is not None:
            consume(events)  # A failed journal write leaves the cursor untouched.
        boundary = max(newest,self.completed_at)
        keys_at_boundary = {(str(row[0]),str(row[1])) for row in rows if row[3] == boundary}
        self.seen = (next_seen if boundary == self.completed_at else keys_at_boundary)
        self.completed_at = boundary
        return events
