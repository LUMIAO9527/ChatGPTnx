"""Read indexed task identities and explicit subagent metadata, never turn text."""
from __future__ import annotations

import json
import re
import sqlite3

from .history_store import latest_database, read_only

_ID = r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}'
_THREAD_ID = re.compile(_ID + r'\Z')
_ROLLOUT_ID = re.compile(r'(?:^|[_-])(' + _ID + r')\.jsonl\Z')
_AGENT_PATH = re.compile(r'/root(?:/[A-Za-z0-9_.-]+)*\Z')
# <CODEX_HOME>/sessions/YYYY/MM/DD/rollout-<stamp>-<id>.jsonl[.zst]
_ROLLOUT_HOME = re.compile(r'(?P<home>[A-Za-z]:[\\/](?:[^<>:"|?*\x00-\x1f]{1,200}[\\/]){0,20})'
                           r'sessions[\\/]\d{4}[\\/]\d{2}[\\/]\d{2}[\\/]rollout-[^\\/]{1,200}\.jsonl(?:\.zst)?\Z',
                           re.IGNORECASE)
DESKTOP_ORIGINATORS = frozenset({'codex desktop', 'codex_desktop', 'codex_work_desktop'})


def _valid_id(value):
    return isinstance(value, str) and bool(_THREAD_ID.fullmatch(value))


def _unknown():
    return {'kind': 'unknown', 'title': None, 'parent_id': None, 'agent_path': None,
            'canonical_id': None, 'originator': None, 'cwd': None,
            'codex_home': None, 'archived': False}


def _folder(value):
    """A local absolute folder reference; never a shell fragment."""
    if not isinstance(value, str) or not value or len(value) > 1024:
        return None
    return value if re.match(r'(?:[A-Za-z]:[\\/]|\\\\[^\\/]+[\\/])', value) else None


def _archived(value):
    return value not in (0, '0', 0.0, None, False, '')


def _codex_home(rollout):
    """The CODEX_HOME that owns a rollout file, so a resume inherits its account."""
    if not isinstance(rollout, str):
        return None
    match = _ROLLOUT_HOME.match(rollout.lstrip('\\?\\'))
    return match['home'].rstrip('\\/') if match else None


def task_exclusion(info):
    """Only user-visible top-level tasks participate, whatever client owns them.

    Hidden subagent work, guardian reviews and archived rows stay out.
    Top-level Orca tasks still participate in account relay.
    """
    if info.get('kind') == 'subagent':
        return 'subagent_task'
    if info.get('kind') == 'guardian_review':
        return 'guardian_review'
    if info.get('archived'):
        return 'archived_task'
    return None


def continuation_channel(info):
    """Who can continue this task: an existing window, or a terminal.

    A row with no indexed originator keeps the historical desktop route, so an
    older record is never silently rerouted to a subprocess.
    """
    if task_exclusion(info):
        return None
    originator = (info.get('originator') or '').casefold()
    if not originator or originator in DESKTOP_ORIGINATORS:
        return 'desktop'
    return 'terminal'


def _title(name, title):
    value = next((item for item in (name, title) if isinstance(item, str) and item.strip()), None)
    return ' '.join(value.split())[:120] if value else None


def _agent_path(value):
    return value if isinstance(value, str) and len(value) <= 200 and _AGENT_PATH.fullmatch(value) else None


def _source(raw, thread_source):
    """Source is untrusted data. Inspect only known metadata keys."""
    explicit = thread_source == 'subagent'
    review = thread_source == 'guardian_review'
    parsed, malformed = None, False
    if isinstance(raw, str) and raw.strip():
        if len(raw) > 65536:
            malformed = True
        else:
            try:
                parsed = json.loads(raw)
                malformed = not isinstance(parsed, (str, dict))
            except ValueError:
                # cli/vscode/appServer and similar plain source labels are
                # indexed ordinary tasks; a damaged JSON object is unknown.
                malformed = raw.lstrip().startswith(('{', '['))
    elif raw is not None and raw != '':
        malformed = True
    if isinstance(parsed, dict) and 'subagent' in parsed:
        explicit = True
    kind = 'subagent' if explicit else 'guardian_review' if review else (
        'unknown' if malformed else 'task')
    subagent = parsed.get('subagent') if isinstance(parsed, dict) else None
    spawn = subagent.get('thread_spawn') if isinstance(subagent, dict) else None
    spawn = spawn if isinstance(spawn, dict) else {}
    parent = spawn.get('parent_thread_id')
    return kind, parent if _valid_id(parent) else None, _agent_path(spawn.get('agent_path'))


def task_metadata(home, ids, *, strict=False):
    """Map requested IDs to metadata; exact IDs and aliases must jointly be unique.

    Archived rows participate in both display and ambiguity checks and are
    reported so callers can exclude them. Only indexed metadata is read (cwd and
    the owning CODEX_HOME are passed through for terminal continuation); no title
    prefix or nickname is used to invent an identity/parent. A missing or
    unreadable index yields unknown records without a fallback scan of rollouts,
    conversation bodies, or credentials.
    """
    requested = list(dict.fromkeys(item for item in ids if isinstance(item, str)))
    result = {item: _unknown() for item in requested}
    valid = [item for item in requested if _valid_id(item)]
    if not valid:
        return result
    try:
        path = latest_database(home, 'state_*.sqlite')
        if not path:
            if strict:
                raise FileNotFoundError('thread index')
            return result
        with read_only(path) as db:
            db.execute('PRAGMA query_only=ON')
            columns = {row[1] for row in db.execute('PRAGMA table_info(threads)')}
            if 'id' not in columns:
                if strict:
                    raise ValueError('thread index schema')
                return result
            # Fetch only display/relationship metadata; never first_user_message,
            # preview, tool definitions, history item_json, or rollout contents.
            fields = ['id']
            for field in ('name', 'title', 'source', 'thread_source', 'agent_path',
                          'rollout_path', 'originator', 'cwd', 'archived'):
                fields.append(field if field in columns else 'NULL')
            rows = db.execute('SELECT ' + ','.join(fields) + ' FROM threads').fetchall()
            edge_columns = {row[1] for row in db.execute('PRAGMA table_info(thread_spawn_edges)')}
            edges = db.execute('SELECT child_thread_id,parent_thread_id FROM thread_spawn_edges').fetchall() \
                if {'child_thread_id', 'parent_thread_id'} <= edge_columns else []
    except (OSError, sqlite3.Error, ValueError, TypeError):
        if strict:
            raise
        return result
    parents = {}
    for child, parent in edges:
        if _valid_id(child) and _valid_id(parent):
            parents.setdefault(child, set()).add(parent)
    for requested_id in valid:
        matches = []
        for row in rows:
            canonical, rollout = row[0], row[6]
            alias = _ROLLOUT_ID.search(rollout) if isinstance(rollout, str) else None
            if canonical == requested_id or (alias and alias[1] == requested_id):
                matches.append(row)
        if len(matches) != 1 or not _valid_id(matches[0][0]):
            continue
        (canonical, name, title, source, thread_source, agent_path, rollout,
         originator, cwd, archived) = matches[0]
        kind, parent, source_path = _source(source, thread_source)
        candidates = parents.get(canonical, set()).copy()
        if parent:
            candidates.add(parent)
        parent = next(iter(candidates)) if len(candidates) == 1 and canonical not in candidates else None
        result[requested_id] = {'kind': kind, 'title': _title(name, title), 'parent_id': parent,
            'agent_path': _agent_path(agent_path) or source_path, 'canonical_id': canonical,
            'originator': originator.strip() if isinstance(originator, str) and len(originator) <= 80 else None,
            'cwd': _folder(cwd), 'codex_home': _codex_home(rollout),
            'archived': _archived(archived)}
    return result
