"""Read-only correlation for Orca 1.4.308 and 1.4.310. Only the official CLI may send."""
from __future__ import annotations

import json
import logging
import subprocess
import sqlite3
import time
from pathlib import Path
from typing import NamedTuple

from ..turns import THREAD_ID, latest_turn, turn_failure_reason
from ..history_store import normalized_path, read_only
from ..relay_scope import OrcaProfiles, ScopeUnavailable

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


def _same_home(value, home):
    if not isinstance(value, str) or not value:
        return False
    return normalized_path(value) == normalized_path(home)


def _columns(db, table):
    return {row[1] for row in db.execute(f'PRAGMA table_info({table})')}


def _idle_journal(root, sid, epoch, item, fence):
    with read_only(root / 'agent-session-domain.db') as db:
        db.execute('BEGIN')
        chat = _columns(db, 'journal_chat_state')
        attempts = _columns(db, 'journal_submission_attempts')
        items = _columns(db, 'journal_items')
        stops = [c if c in chat else 'NULL' for c in ('queue_manual_stop_json', 'queue_latest_stop_json')]
        sequence = 'a.accepted_sequence' if 'accepted_sequence' in attempts else 'NULL'
        pending = 'original.unverified_end' if 'unverified_end' in items else '0'
        flags = ''.join(f' AND NOT {alias}.{field}' for alias, fields, field in
                        [('a', attempts, 'signed_out'), ('original', items, 'signed_out')] if field in fields)
        rows = db.execute(f"""
            SELECT {','.join(stops)}, {sequence}, original.ordinal, {pending} FROM journal_submission_attempts a
            JOIN journal_items original USING(session_id, epoch, item_id)
            JOIN journal_chat_state USING(session_id,epoch)
            WHERE a.session_id=?1 AND a.epoch=?2 AND a.codex_thread_id=?3
              AND a.codex_turn_id=?4 AND a.dispatch_fence=?5 {flags}
              AND a.current=1 AND a.dispatch_state='accepted' AND original.message_role='user'
        """, (sid, epoch, item['thread_id'], item['turn_id'], fence)).fetchall()
        if not rows:
            raise Excluded('orca_submission_unverified')
        if db.execute("""SELECT 1 FROM journal_items WHERE session_id=? AND epoch=?
                         AND message_role='user' AND ordinal>?""", (sid, epoch, min(row[3] for row in rows))).fetchone():
            raise Excluded('orca_new_input')
        if db.execute("""SELECT 1 FROM journal_queue_cards WHERE session_id=? AND epoch=?
                         AND COALESCE(state,'') NOT IN ('dispatched','withdrawn')""", (sid, epoch)).fetchone():
            raise Excluded('orca_queue_pending')
        if db.execute('SELECT 1 FROM journal_items WHERE session_id=? AND epoch=? AND live_work',
                      (sid, epoch)).fetchone():
            raise Excluded('orca_live_work')
        for manual, latest, accepted, _, unverified in rows:
            for raw in (manual, latest):
                if raw:
                    stop = json.loads(raw)
                    event = stop['event']
                    if (raw == manual or event.get('reason') == 'user-stop') and (
                            event.get('turnId') == item['turn_id'] or not accepted or stop['sequence'] >= accepted):
                        raise Excluded('user_stop')
            if unverified != 0:
                raise Excluded('orca_end_pending')
        if _columns(db, 'journal_ended_turn_counts'):
            if db.execute('SELECT 1 FROM journal_ended_turn_counts WHERE session_id=? AND epoch=? AND count<=0',
                          (sid, epoch)).fetchone():
                raise Excluded('orca_end_pending')


def _binding(root, home, item, *, automatic_limit=False, observing=False):
    # list/show lack Codex IDs and even a dispatched worker can be kind=chat.
    # Require the exact submission in the current epoch, never a title or cwd.
    with read_only(root / 'agent-session-domain.db') as db:
        keys = _columns(db, 'journal_submission_attempts')
        order = ',a.attempt_sequence DESC' if 'attempt_sequence' in keys else ''
        if 'attempt_index' in keys:
            order += ',a.attempt_index DESC'
        rows = db.execute(f"""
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
              AND json_extract(r.record_json,'$.accountHome.variable')='CODEX_HOME'
              AND json_extract(r.record_json,'$.accountHome.path') IS NOT NULL
              AND (COALESCE(json_type(r.record_json,'$.launchedAccount'),'null')='null'
                   OR json_extract(r.record_json,'$.launchedAccount.accountHome.path') IS NOT NULL)
              AND a.ordinal=(SELECT MAX(b.ordinal) FROM journal_submission_attempts b
                  WHERE b.session_id=a.session_id AND b.epoch=a.epoch
                    AND b.codex_thread_id=a.codex_thread_id AND b.codex_turn_id=a.codex_turn_id
                    AND b.current=1 AND b.dispatch_state='accepted')
            ORDER BY a.ordinal DESC{order}
        """, (item['thread_id'], item['turn_id'])).fetchall()
    if order and len({r[:2] for r in rows}) == 1:
        rows = rows[:1]
    if len(rows) != 1:
        raise Excluded('orca_no_binding')
    sid, epoch, fence, raw, tabs, background, newer = rows[0]
    if not observing and tabs == 0:
        raise Excluded('orca_closed')
    if not observing and (not THREAD_ID.fullmatch(sid) or tabs != 1 or background):
        raise Excluded('orca_ambiguous_place')
    if newer and not observing:
        raise Excluded('orca_turn_not_latest')
    with read_only(root / 'orchestration.db') as db:
        columns = {row[1] for row in db.execute('PRAGMA table_info(runs)')}
        # Orca 1.4.308 only has updated_at, no run status.
        active = ''
        if {'coordinator_orca_session_id_generation','consumer_generation'} <= columns:
            active += ' AND coordinator_orca_session_id_generation=consumer_generation'
        if 'status' in columns:
            active += " AND COALESCE(status,'') NOT IN ('completed','failed','cancelled','stopped','done')"
        if 'completed_at' in columns:
            active += ' AND completed_at IS NULL'
        owned = db.execute("""
            SELECT 1 FROM bot_conversation_acts_for WHERE session_id=?1
            UNION ALL SELECT 1 FROM dispatch_contexts
              WHERE (assignee_orca_session_id=?1 OR creator_orca_session_id=?1)
                AND ((status IN ('pending','dispatched','circuit_broken') AND completed_at IS NULL)
                     OR COALESCE(status,'') NOT IN ('pending','dispatched','completed','failed','circuit_broken'))
            UNION ALL SELECT 1 FROM runs WHERE coordinator_orca_session_id=?1
              AND COALESCE(julianday(updated_at), julianday('now')) >= julianday('now','-1 day')
        """ + active, (sid,)).fetchone()
    if owned and not observing:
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
        if ref['variable'] != 'CODEX_HOME' or not _same_home(ref['path'], home):
            raise Excluded('orca_account_home')
    if not observing:
        _idle_journal(root, sid, epoch, item, fence)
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
                or start <= item.get('prior_commit_fence', 0)
                or start > item.get('commit_fence', float('inf'))):
            raise Excluded(STALE[1])
        return Binding(sid, epoch, False, True, runtime, expect_evict=True)
    # Older records omit launchedAccount. Require the current submission fence
    # as well as a fresh local owner and the verified system account in this case.
    if launched is None and fence != runtime:
        raise Excluded('orca_launch_unknown')
    return Binding(sid, epoch, fence == runtime, True, runtime)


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



def _limit_310(client, binding, item):
    # A provider reset time is not a promise that Orca cannot run earlier.
    required_fence = binding.runtime if binding.expect_evict else binding.released_turn_fence or None
    with read_only(client.root / 'agent-session-domain.db') as db:
        rows = db.execute("""
            SELECT json_extract(s.payload_json,'$.body.failure.usageLimit.resetsAt'), t.item_id,
                   json_extract(r.record_json,'$.usageLimitContinueCancel.turnItemId'),
                   json_extract(r.record_json,'$.usageLimitContinueCancel.resetsAt'),
                   json_type(s.payload_json,'$.body.failure.usageLimit.resetsAt'),
                   json_type(r.record_json,'$.usageLimitContinueCancel.resetsAt')
            FROM journal_items t JOIN journal_items s USING(session_id,epoch)
            JOIN agent_session_records r USING(session_id)
            JOIN journal_submission_attempts a USING(session_id,epoch)
            WHERE t.session_id=? AND t.epoch=? AND t.provider_turn_id=?
              AND t.kind='turn' AND t.lifecycle_state='completed'
              AND a.codex_thread_id=? AND a.codex_turn_id=t.provider_turn_id
              AND a.current=1 AND a.dispatch_state='accepted'
              AND t.owner_fence=a.dispatch_fence AND s.owner_fence=t.owner_fence
              AND (? IS NULL OR t.owner_fence=?)
              AND s.kind='status' AND s.ordinal>t.ordinal
              AND json_extract(s.payload_json,'$.turnScope.turnItemId')=t.item_id
              AND json_extract(s.payload_json,'$.body.failure.kind')='usageLimitReached'
        """, (binding.session, binding.epoch, item['turn_id'], item['thread_id'],
              required_fence, required_fence)).fetchall()
    if len(rows) != 1:
        raise Excluded('orca_limit_unverified')
    reset, turn, cancelled, deadline, reset_type, deadline_type = rows[0]
    settings = client.profile_settings()
    if (settings.get('automaticAccountSwitching', False) is not False
            or settings.get('experimentalSharedCodexServers', False) is not False):
        raise Excluded(SKIP[1])
    # SQLite json_extract also returns integers for JSON booleans.
    if (cancelled == turn and reset_type == deadline_type == 'integer'
            and type(reset) is int and reset > 0
            and type(deadline) is int and deadline == reset):
        # Cancellation alone is not consent. Only a fresh, explicit NX retry
        # may take over this exact cut, after both journal checks.
        if item.get('require_cancel') and item.get('retry_until', 0) > time.time():
            return
        raise Excluded('orca_cancelled')
    if item.get('require_cancel'):
        raise Excluded('orca_native_unknown')
    if (settings.get('nativeChatAutoContinueAfterUsageLimitDefaultedOn') is not True
            or settings.get('nativeChatAutoContinueAfterUsageLimit') is not False):
        if type(reset) in (float, int) and reset > time.time() * 1000:
            raise Excluded('orca_reset_pending')
        raise Excluded('orca_native_unknown')
    if cancelled == turn:  # Same turn but a different reset cannot grant permission.
        raise Excluded('orca_native_unknown')


def inspect(home, item, *, evict=False, source=False):
    client = OrcaProfiles()
    binding = _binding(client.root, home, item, automatic_limit=evict)
    if source and not binding.current_account_turn:
        raise Excluded(STALE[1])
    if (item.get('source') == 'reset' and not binding.current_account_turn
            and not binding.released_turn_fence):
        raise Excluded(STALE[1])
    if not client.executable:
        raise Excluded('orca_cli_missing')
    # Source inspection only attributes the failure. Every send, including
    # same-account recovery, requires positive native continuation evidence.
    check_limit = not source and item.get('failure_kind') == 'usage_limit'
    if check_limit:
        _verify_version(client)
        _limit_310(client, binding, item)
    sid = binding.session
    listing = client.run('agent', 'list')
    matches = [p for p in listing['agents'] if p.get('orcaSessionId') == sid]
    if listing['truncated'] is not False or len(matches) != 1 or not _idle(matches[0], sid):
        raise Excluded('orca_ambiguous_place')
    show = client.run('agent', 'show', 'orca_session_id:' + sid)
    if not _system_account(client):
        raise Excluded(SKIP[1])
    places = show['places']
    if (show['orcaSessionId'] != sid or show['kind'] != 'chat' or len(places) != 1
            or not _idle(places[0], sid) or places[0]['paneKey'] != matches[0]['paneKey']
            or _binding(client.root, home, item, automatic_limit=evict) != binding):
        raise Excluded('orca_ambiguous_place')
    if check_limit:
        _limit_310(client, binding, item)
    return client, binding


def _verify_version(client):
    version = subprocess.run([client.executable, '--version'], capture_output=True, timeout=8,
                             creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    if version.returncode != 0 or version.stdout.strip() != b'1.4.310':
        raise Excluded('orca_schema_drift')


def recheck_limit(home, item, client, binding):
    # Repeat official placement, version and account checks after reservation.
    # Keep the exact cancellation requirement set by the first inspection.
    checked, current = inspect(home, item, evict=binding.expect_evict)
    if current != binding or checked.root != client.root or checked.executable != client.executable:
        raise Excluded('orca_ambiguous_place')


def send_once(client, binding, message, request=None):
    args = ('agent', 'send', 'orca_session_id:' + binding.session, message)
    if request:
        if binding.expect_evict:
            raise Excluded('orca_unconfirmed')
        args += ('--retry-request', request)
    result = client.run(*args)
    receipt = result['receipt']
    chat = receipt['chat']
    if (result['status'] != 'accepted' or receipt['kind'] != 'chat'
            or receipt['orcaSessionId'] != binding.session or chat['sessionId'] != binding.session
            or chat['epoch'] != binding.epoch
            or not all(isinstance(v, str) and 0 < len(v) <= 128 and v.isprintable()
                       for v in (receipt['requestId'], chat['operationId']))
            or request and receipt['requestId'] != request
            or receipt['delivery'] not in ('admitted_submitted', 'admitted_queued')):
        raise Excluded('orca_unconfirmed')
    return dict(binding=binding._asdict(), operation=chat['operationId'], request=receipt['requestId'],
                queued=receipt['delivery'] == 'admitted_queued')


def observe(home, item, receipt):
    root = OrcaProfiles().root
    before = Binding(**receipt['binding'])
    key = before.session, before.epoch, receipt['operation']
    with read_only(root / 'agent-session-domain.db') as db:
        if 'message_id' in _columns(db, 'journal_queue_cards') and db.execute("""
            SELECT 1 FROM journal_queue_cards WHERE session_id=? AND epoch=? AND message_id=?
            AND state='withdrawn'""", key).fetchone():
            return 'failed', '已撤回', None
        rows = db.execute("""
            SELECT DISTINCT codex_turn_id,dispatch_fence FROM journal_submission_attempts
            WHERE session_id=? AND epoch=? AND message_id=? AND codex_thread_id=?
              AND current=1 AND dispatch_state='accepted'
        """, (*key, item['thread_id'])).fetchall()
    if len(rows) != 1:
        return
    turn, fence = rows[0]
    if not THREAD_ID.fullmatch(turn or '') or turn == item['turn_id']:
        return
    record = latest_turn(home, item['thread_id'], turn)
    if not record or not record['started_at']:
        return
    owner = _binding(root, home, item | {'turn_id': turn}, observing=True)
    if (owner.session != before.session or owner.epoch != before.epoch
            or not (owner.current_account_turn and owner.runtime == fence
                    or owner.released_turn_fence == fence and fence > before.runtime)
            or before.expect_evict and fence <= before.runtime):
        return
    if record['status'] == 'failed':
        return 'failed', turn_failure_reason(record.get('error')), turn
    if record['status'] in ('inProgress', 'completed'):
        return 'done', '已在 Orca 接续', turn
