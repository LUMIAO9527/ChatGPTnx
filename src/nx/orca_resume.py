"""Read-only correlation for Orca 1.4.308. Only the official CLI may send."""
from __future__ import annotations

import json
import logging
import subprocess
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
log = logging.getLogger(__name__)
UNAVAILABLE = (ScopeUnavailable, OSError, sqlite3.Error, subprocess.SubprocessError)
SCHEMA = (ValueError, TypeError, AttributeError, IndexError, KeyError)


class Excluded(Exception):
    pass


def _reason(error, logger):
    if isinstance(error, Excluded):
        reason = error.args[0]
    elif isinstance(error, SCHEMA) or (isinstance(error, sqlite3.Error)
            and str(error).startswith(('no such column', 'no such table'))):
        reason = 'orca_schema_drift'
    else:
        reason = 'orca_unavailable'
    logger.warning('orca_resume_excluded reason=%s type=%s', reason, type(error).__name__)
    return reason


class Binding(NamedTuple):
    session: str
    epoch: str
    current_account_turn: bool
    safe_to_launch: bool
    runtime: int
    expect_evict: bool = False
    released_turn_fence: int = 0


def _idle_journal(root, sid, epoch, item, runtime):
    # A queued message may not yet have an accepted Codex turn.
    with read_only(root / 'agent-session-domain.db') as db:
        return db.execute("""
            SELECT 1 FROM journal_submission_attempts a
            JOIN journal_items original USING(session_id, epoch, item_id)
            WHERE a.session_id=?1 AND a.epoch=?2 AND a.codex_thread_id=?3
              AND a.codex_turn_id=?4 AND a.dispatch_fence=?5
              AND a.current=1 AND a.dispatch_state='accepted' AND original.message_role='user'
              AND NOT EXISTS (SELECT 1 FROM journal_items i WHERE i.session_id=?1 AND i.epoch=?2
                  AND (i.live_work OR (i.message_role='user' AND i.ordinal>original.ordinal)))
              AND NOT EXISTS (SELECT 1 FROM journal_queue_cards q WHERE q.session_id=?1 AND q.epoch=?2
                  AND COALESCE(q.state,'') NOT IN ('dispatched','withdrawn'))
            LIMIT 1
        """, (sid, epoch, item['thread_id'], item['turn_id'], runtime)).fetchone() is not None


def _binding(root, home, item, *, automatic_limit=False):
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
              AND a.ordinal=(SELECT MAX(b.ordinal) FROM journal_submission_attempts b
                  WHERE b.session_id=a.session_id AND b.epoch=a.epoch
                    AND b.codex_thread_id=a.codex_thread_id AND b.codex_turn_id=a.codex_turn_id
                    AND b.current=1 AND b.dispatch_state='accepted')
        """, (item['thread_id'], item['turn_id'])).fetchall()
    if len(rows) != 1:
        raise Excluded('orca_no_binding')
    sid, epoch, fence, raw, tabs, background, newer = rows[0]
    if not THREAD_ID.fullmatch(sid) or tabs != 1 or background:
        raise Excluded('orca_ambiguous_place')
    if newer:
        raise Excluded('orca_turn_not_latest')
    with read_only(root / 'orchestration.db') as db:
        columns = {row[1] for row in db.execute('PRAGMA table_info(runs)')}
        # Orca 1.4.308 only has updated_at, no run status.
        active = ''
        if 'status' in columns:
            active = " AND COALESCE(status,'') NOT IN ('completed','failed','cancelled','stopped','done')"
        if 'completed_at' in columns:
            active += ' AND completed_at IS NULL'
        owned = db.execute("""
            SELECT 1 FROM bot_conversation_acts_for WHERE session_id=?1
            UNION ALL SELECT 1 FROM dispatch_contexts
              WHERE (assignee_orca_session_id=?1 OR creator_orca_session_id=?1)
                AND COALESCE(status, '') IN ('pending', 'dispatched')
                AND completed_at IS NULL
                AND COALESCE(julianday(dispatched_at), julianday('now')) >= julianday('now', '-1 day')
            UNION ALL SELECT 1 FROM runs WHERE coordinator_orca_session_id=?1
              AND COALESCE(julianday(updated_at), julianday('now')) >= julianday('now','-1 day')
        """ + active, (sid,)).fetchone()
    if owned:
        raise Excluded(SKIP[1])
    record = json.loads(raw)
    location = record['location']
    if (record['sessionId'] != sid or record['provider'] != 'codex'
            or location['executionHostId'] != 'local' or location.get('wslDistro')
            or record['providerHandleChain'][-1]['handle']['threadId'] != item['thread_id']):
        raise Excluded('orca_no_binding')
    launched = record.get('launchedAccount')
    for account in ((record, launched) if launched is not None else (record,)):
        ref = account['accountHome']
        if ref['variable'] != 'CODEX_HOME' or Path(ref['path']) != Path(home):
            raise Excluded('orca_account_home')
    lease = record['lease']
    if lease['runtimeKind'] != 'native' or lease['unreconciled'] is not False:
        raise Excluded(STALE[1])
    # This is the owner that launches codex.exe. An older owner may still
    # hold the previous account, even when auth.json verifies successfully.
    owner = lease['ownerProcess']
    runtime = lease['runtimeFence']
    if type(runtime) is not int or runtime <= 0:
        raise ValueError('runtimeFence')
    if lease['claimStatus'] == 'released' and owner is None:
        # exit-observed can be Orca's surface-release default, not kernel proof.
        death = lease.get('deathEvidence')
        if death is None:
            raise Excluded('orca_no_death_evidence')
        if (death['kind'] in ('exit-observed', 'pid-absent', 'kill-delivered', 'identity-mismatch')
                and type(death['ownerFence']) is int and 0 < death['ownerFence'] <= runtime):
            released = fence if type(fence) is int and fence == death['ownerFence'] else 0
            return Binding(sid, epoch, False, True, runtime, released_turn_fence=released)
    if lease['claimStatus'] != 'live' or not owner or owner['hostId'] != 'local':
        raise Excluded(STALE[1])
    start = owner['processStartTimeMs']
    if (type(start) not in (int, float) or not start > 0
            or (launched is not None and (type(launched['fence']) is not int or launched['fence'] != runtime))):
        raise Excluded(STALE[1])
    if start <= (home / 'auth.json').stat().st_mtime_ns // 1000000:
        # Only Orca can retire a usage-limited owner on the next ordinary send.
        if (not automatic_limit or type(fence) is not int or fence != runtime
                or home != (Path.home() / '.codex').resolve()
                or not _idle_journal(root, sid, epoch, item, runtime)):
            raise Excluded(STALE[1])
        return Binding(sid, epoch, False, True, runtime, expect_evict=True)
    # Older records omit launchedAccount. Require the current submission fence
    # as well as a fresh local owner and the verified system account in this case.
    if launched is None and fence != runtime:
        raise Excluded('orca_launch_unknown')
    return Binding(sid, epoch, fence == runtime, True, runtime)


def model_refusal_guard(home, item, batch=None, logger=log):
    try:
        client = OrcaProfiles()
        binding = _binding(client.root, home, item)
        if not binding.current_account_turn:
            raise Excluded(STALE[1])
        if not client.executable:
            raise Excluded('orca_cli_missing')
        if batch is None:
            batch = {}
        if client.root not in batch:
            try:
                batch[client.root] = _system_account(client)
            except UNAVAILABLE + SCHEMA as error:
                batch[client.root] = _reason(error, logger)
        result = batch[client.root]
        if result is not True:
            raise Excluded(result or SKIP[1])
    except UNAVAILABLE + SCHEMA + (Excluded,) as error:
        return _reason(error, logger)


def _idle(place, sid):
    return (place.get('orcaSessionId') == sid and place.get('hostId') == 'local'
            and place.get('kind') == 'chat' and place.get('agent') == 'codex'
            and place.get('state') == 'done' and not any(place.get(key) for key in
                ('botId', 'isBot', 'background', 'worker', 'subagent', 'subagents', 'dispatchId', 'runId')))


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
            or receipt['delivery'] not in ('admitted_submitted', 'admitted_queued')):
        return UNKNOWN
    queued = receipt['delivery'] == 'admitted_queued'
    # A CLI admission is not a turn. Correlate its operation, never just
    # take the next message (which could have come from the user).
    for _ in range(60):
        if stop.is_set() or fingerprint(home / 'auth.json') != auth:
            break
        with read_only(root / 'agent-session-domain.db') as db:
            rows = db.execute("""
                SELECT DISTINCT codex_turn_id FROM journal_submission_attempts
                WHERE session_id=? AND epoch=? AND message_id=? AND codex_thread_id=?
                  AND current=1 AND dispatch_state='accepted'
            """, (sid, epoch, chat['operationId'], item['thread_id'])).fetchall()
        if len(rows) == 1 and THREAD_ID.fullmatch(rows[0][0] or ''):
            turn = rows[0][0]
            record = latest_turn(home, item['thread_id'], turn)
            if record and record['status'] == 'failed' and not binding.expect_evict:
                item['observed_turn_id'] = turn
                return 'failed', turn_failure_reason(record.get('error'))
            if (turn != item['turn_id'] and record and record['started_at']
                    and record['status'] in ('inProgress', 'completed', 'failed')):
                # Journal admission can precede publication of the new lease.
                # Poll only the read side. Never replay an eviction-triggering send.
                try:
                    owner = _binding(root, home, item | {'turn_id': turn})
                except Excluded as error:
                    if not binding.expect_evict or error.args[0] != STALE[1]:
                        raise
                else:
                    if owner.session != sid or owner.epoch != epoch:
                        return UNKNOWN
                    confirmed = owner.current_account_turn
                    if binding.expect_evict:
                        confirmed = owner.runtime > binding.runtime and (
                            confirmed or owner.released_turn_fence > binding.runtime)
                    if confirmed:
                        item['observed_turn_id'] = turn
                        if record['status'] == 'failed':
                            return 'failed', turn_failure_reason(record.get('error'))
                        return 'done', 'orca_chat_resumed'
                    if not binding.expect_evict:
                        return UNKNOWN
        if stop.wait(.25):
            break
    return ('done', 'orca_chat_queued') if queued and not binding.expect_evict else UNKNOWN


def resume_chat(home, item, message, stop, logger=log):
    # The coordinator has durably claimed this turn before reaching here.
    client = OrcaProfiles()
    try:
        automatic_limit = item.get('automatic_limit') is True and item.get('failure_kind') == 'usage_limit'
        binding = _binding(client.root, home, item, automatic_limit=automatic_limit)
        if not client.executable:
            raise Excluded('orca_cli_missing')
        sid = binding.session
        address = 'orca_session_id:' + sid
        listing = client.run('agent', 'list')
        matches = [p for p in listing['agents'] if p.get('orcaSessionId') == sid]
        if listing['truncated'] is not False or len(matches) != 1 or not _idle(matches[0], sid):
            raise Excluded('orca_ambiguous_place')
        if not _system_account(client):
            raise Excluded(SKIP[1])
        show = client.run('agent', 'show', address)
        places = show['places']
        if (show['orcaSessionId'] != sid or show['kind'] != 'chat' or len(places) != 1
                or not _idle(places[0], sid) or places[0]['paneKey'] != matches[0]['paneKey']
                or _binding(client.root, home, item, automatic_limit=automatic_limit) != binding):
            raise Excluded('orca_ambiguous_place')
        record = latest_turn(home, item['thread_id'])
        if not record or record['turn_id'] != item['turn_id']:
            raise Excluded('orca_turn_not_latest')
        if binding.expect_evict and (record['status'] != 'failed'
                or turn_failure_reason(record.get('error')) != 'resumed_turn_limit'):
            raise Excluded(STALE[1])
        if not (record['status'] == 'interrupted' or
                record['status'] == 'failed' and message_resume_eligible(record['error'])):
            raise Excluded('orca_turn_ineligible')
        if not valid_message(message) or message.startswith(('-', '/')):
            return 'failed', 'invalid_resume_message'
        auth, _ = continuation_guard(home, item)
        if not auth or stop.is_set():
            raise Excluded('orca_stopped' if stop.is_set() else 'orca_auth_changed')
    except UNAVAILABLE + SCHEMA + (Excluded,) as error:
        return 'skipped', _reason(error, logger)
    try:
        args = ('agent', 'send', address, message)
        try:
            result = client.run(*args)
        except ScopeUnavailable as error:
            request = getattr(error, 'request_id', None)
            if binding.expect_evict or not request or stop.is_set():
                raise
            result = client.run(*args, '--retry-request', request)
            if result['receipt']['requestId'] != request:
                return UNKNOWN
        return _observe(client.root, home, item, stop, binding, result, auth)
    except UNAVAILABLE + SCHEMA + (Excluded,) as error:
        _reason(error, logger)
        return UNKNOWN
