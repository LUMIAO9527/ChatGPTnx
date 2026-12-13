"""Read-only correlation for Orca 1.4.308. Only the official CLI may send."""
from __future__ import annotations

import json
import sqlite3
from pathlib import Path
from typing import NamedTuple

from .cli_resume import valid_message
from .desktop_resume import THREAD_ID, continuation_guard, latest_turn
from .history_store import read_only
from .relay_scope import OrcaProfiles, ScopeUnavailable
from .resume_policy import message_resume_eligible, turn_failure_reason
from .storage import fingerprint

SKIP = ('skipped', 'owned_by_orca_native')
STALE = ('skipped', 'orca_credentials_unconfirmed')
UNKNOWN = ('failed', 'orca_unconfirmed')
UNAVAILABLE = (ScopeUnavailable, OSError, sqlite3.Error, ValueError, TypeError,
               AttributeError, IndexError, KeyError)


class Binding(NamedTuple):
    session: str
    epoch: str
    current_account_turn: bool
    safe_to_launch: bool


def _binding(root, home, item):
    # list/show lack Codex IDs and even a dispatched worker can be kind=chat.
    # Require the exact submission in the current epoch, never a title or cwd.
    with read_only(root / 'agent-session-domain.db') as db:
        rows = db.execute("""
            SELECT a.session_id, a.epoch, a.dispatch_fence, r.record_json,
                   (SELECT count(*) FROM agent_session_tabs WHERE session_id=a.session_id),
                   EXISTS(SELECT 1 FROM agent_session_background WHERE session_id=a.session_id),
                   EXISTS(SELECT 1 FROM journal_submission_attempts b
                          WHERE b.session_id=a.session_id AND b.epoch=a.epoch AND b.ordinal>a.ordinal)
            FROM journal_submission_attempts a
            JOIN journal_chat_state USING(session_id,epoch)
            JOIN agent_session_records r USING(session_id)
            WHERE a.codex_thread_id=? AND a.codex_turn_id=?
              AND a.current=1 AND a.dispatch_state='accepted'
        """, (item['thread_id'], item['turn_id'])).fetchall()
    if len(rows) != 1:
        return None
    sid, epoch, fence, raw, tabs, background, newer = rows[0]
    if not THREAD_ID.fullmatch(sid) or tabs != 1 or background or newer:
        return None
    with read_only(root / 'orchestration.db') as db:
        owned = db.execute("""
            SELECT 1 FROM bot_conversation_acts_for WHERE session_id=?1
            UNION ALL SELECT 1 FROM dispatch_contexts
              WHERE assignee_orca_session_id=?1 OR creator_orca_session_id=?1
            UNION ALL SELECT 1 FROM runs WHERE coordinator_orca_session_id=?1
        """, (sid,)).fetchone()
    if owned:
        return None
    record = json.loads(raw)
    location = record['location']
    if (record['sessionId'] != sid or record['provider'] != 'codex'
            or location['executionHostId'] != 'local' or location.get('wslDistro')
            or record['providerHandleChain'][-1]['handle']['threadId'] != item['thread_id']):
        return None
    for account in (record, record['launchedAccount']):
        ref = account['accountHome']
        if ref['variable'] != 'CODEX_HOME' or Path(ref['path']) != Path(home):
            return None
    lease = record['lease']
    if lease['runtimeKind'] != 'native' or lease['unreconciled'] is not False:
        return None
    # This is the owner that launches codex.exe. An older owner may still
    # hold the previous account, even when auth.json verifies successfully.
    owner = lease['ownerProcess']
    fresh = (lease['claimStatus'] == 'live' and owner['hostId'] == 'local'
             and owner['processStartTimeMs'] > (home / 'auth.json').stat().st_mtime_ns // 1000000
             and lease['runtimeFence'] == record['launchedAccount']['fence'])
    death = lease.get('deathEvidence') or {}
    released = (lease['claimStatus'] == 'released' and owner is None
                and death.get('kind') in ('exit-observed', 'pid-absent')
                and death['ownerFence'] == record['launchedAccount']['fence']
                and death['ownerFence'] < lease['runtimeFence'])
    return Binding(sid, epoch, fresh and fence == lease['runtimeFence'], fresh or released)


def model_refusal_guard(home, item):
    """Do not attribute a stale Orca runtime's refusal to the disk account."""
    try:
        client = OrcaProfiles()
        binding = _binding(client.root, home, item)
        if binding:
            if not binding.current_account_turn:
                return STALE[1]
            if _system_account(client):
                return None
    except UNAVAILABLE:
        pass
    return SKIP[1]


def _idle(place, sid):
    return (place.get('orcaSessionId') == sid and place.get('hostId') == 'local'
            and place.get('kind') == 'chat' and place.get('agent') == 'codex'
            and place.get('state') == 'done' and not any(place.get(key) for key in
                ('botId', 'isBot', 'background', 'worker', 'dispatchId', 'runId')))


def _system_account(client):
    settings = client.profile_settings()
    if (settings.get('automaticAccountSwitching', False) is not False or
            settings.get('experimentalSharedCodexServers', False) is not False):
        return False
    accounts = client.run('account', 'list', '--agent', 'codex')
    return accounts['activeAccountIdsByRuntime']['host'] is None


def _observe(root, home, item, stop, binding, result, auth):
    sid, epoch = binding.session, binding.epoch
    receipt = result['receipt']
    chat = receipt['chat']
    if (result['status'] != 'accepted' or receipt['kind'] != 'chat'
            or receipt['orcaSessionId'] != sid or chat['sessionId'] != sid
            or chat['epoch'] != epoch or not receipt['requestId'] or not chat['operationId']
            or receipt['delivery'] != 'admitted_submitted'):
        return UNKNOWN
    # A CLI admission is not a turn. Correlate its operation, never just
    # take the next message (which could have come from the user).
    for _ in range(60):
        if stop.is_set() or fingerprint(home / 'auth.json') != auth:
            break
        with read_only(root / 'agent-session-domain.db') as db:
            rows = db.execute("""
                SELECT codex_turn_id FROM journal_submission_attempts
                WHERE session_id=? AND epoch=? AND message_id=? AND codex_thread_id=?
                  AND current=1 AND dispatch_state='accepted'
            """, (sid, epoch, chat['operationId'], item['thread_id'])).fetchall()
        if len(rows) == 1 and THREAD_ID.fullmatch(rows[0][0] or ''):
            turn = rows[0][0]
            record = latest_turn(home, item['thread_id'], turn)
            if record and record['status'] == 'failed':
                item['observed_turn_id'] = turn
                return 'failed', turn_failure_reason(record.get('error'))
            if (turn != item['turn_id'] and record and record['started_at']
                    and record['status'] in ('inProgress', 'completed')):
                item['observed_turn_id'] = turn
                owner = _binding(root, home, item | {'turn_id': turn})
                if (owner and owner.session == sid and owner.epoch == epoch
                        and owner.current_account_turn):
                    return 'done', 'orca_chat_resumed'
                return UNKNOWN
        if stop.wait(.25):
            break
    return UNKNOWN


def resume_chat(home, item, message, stop):
    # The coordinator has durably claimed this turn before reaching here.
    client = OrcaProfiles()
    try:
        binding = _binding(client.root, home, item)
        if not binding or not client.executable:
            return SKIP
        if not binding.safe_to_launch:
            return STALE
        sid = binding.session
        address = 'orca_session_id:' + sid
        listing = client.run('agent', 'list')
        matches = [p for p in listing['agents'] if p.get('orcaSessionId') == sid]
        if listing['truncated'] is not False or len(matches) != 1 or not _idle(matches[0], sid):
            return SKIP
        if not _system_account(client):
            return SKIP
        show = client.run('agent', 'show', address)
        places = show['places']
        if (show['orcaSessionId'] != sid or show['kind'] != 'chat' or len(places) != 1
                or not _idle(places[0], sid) or places[0]['paneKey'] != matches[0]['paneKey']
                or _binding(client.root, home, item) != binding):
            return SKIP
        record = latest_turn(home, item['thread_id'])
        if not record or record['turn_id'] != item['turn_id']:
            return SKIP
        if not (record['status'] == 'interrupted' or
                record['status'] == 'failed' and message_resume_eligible(record['error'])):
            return SKIP
        if not valid_message(message) or message.startswith(('-', '/')):
            return 'failed', 'invalid_resume_message'
        auth, _ = continuation_guard(home, item)
        if not auth or stop.is_set():
            return SKIP
    except UNAVAILABLE:
        return SKIP
    try:
        result = client.run('agent', 'send', address, message)
        return _observe(client.root, home, item, stop, binding, result, auth)
    except UNAVAILABLE:
        return UNKNOWN
