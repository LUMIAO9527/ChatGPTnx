"""Read-only SQLite correlation (`OrcaReader`) and official CLI dispatch (`OrcaCli`)."""
from __future__ import annotations

import json
import logging
import sqlite3
import subprocess
import time
from pathlib import Path
from typing import NamedTuple

from ..continuation.ownership import classify_ownership, is_native_role, is_nx_orca_role
from ..history_store import normalized_path, read_only
from ..relay_scope import OrcaProfiles, ScopeUnavailable
from ..turns import THREAD_ID, latest_turn, turn_failure_reason
from .orca_contract import (
    Excluded,
    capabilities,
    decode,
    dispatch_ownership,
    failure,
    json_document,
    millis,
    role,
)

SKIP = ('skipped', 'owned_by_orca_native')
STALE = ('skipped', 'orca_credentials_unconfirmed')
UNKNOWN = ('failed', 'orca_unconfirmed')
log = logging.getLogger(__name__)
UNAVAILABLE = (ScopeUnavailable, OSError, sqlite3.Error, subprocess.SubprocessError)
SCHEMA = (ValueError, TypeError, AttributeError, IndexError, KeyError)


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


class SourceCredentialsPending(Excluded):
    def __init__(self, role):
        super().__init__(STALE[1])
        self.role = role


class QueuePending(Excluded):
    """Unresolved queue card found; carries read-only watch scope [sid, epoch, fence]."""

    def __init__(self, sid, epoch, fence):
        super().__init__('orca_queue_pending')
        self.scope = [sid, epoch, fence]


class Binding(NamedTuple):
    session: str
    epoch: str
    current_account_turn: bool
    safe_to_launch: bool
    runtime: int
    expect_evict: bool = False
    released_turn_fence: int = 0
    role: str = 'ordinary_chat'
    asleep: bool = False
    background: bool = False
    visible: bool = True
    profile: str = ''


def _same_home(value, home):
    if not isinstance(value, str) or not value:
        return False
    return normalized_path(value) == normalized_path(home)


def _columns(db, table):
    return {row[1] for row in db.execute(f'PRAGMA table_info({table})')}


def _stop_document(raw):
    if raw is None or isinstance(raw, str) and not raw.strip():
        return None
    stop = json_document(raw, nullable=True)
    if stop is not None and (not isinstance(stop.get('event'), dict) or type(stop.get('sequence')) is not int):
        raise Excluded('orca_schema_drift')
    return stop


def _pending_card(db, sid, epoch):
    return db.execute("""SELECT 1 FROM journal_queue_cards WHERE session_id=? AND epoch=?
                         AND COALESCE(state,'') NOT IN ('dispatched','withdrawn') LIMIT 1""",
                      (sid, epoch)).fetchone() is not None


def _held_notice(db, sid, epoch, item, fence):
    """Allow one unedited, unattended, pre-commit local orchestration card behind this cut."""
    if (item.get('failure_kind') != 'usage_limit' or item.get('source') not in ('auto-limit', 'manual')
            or not item.get('operation_id') or item.get('queue_watch') or item.get('target_review')
            or item.get('missed_operation') or item.get('require_cancel')
            or not {'revision', 'message_id', 'payload_json'} <= _columns(db, 'journal_queue_cards')
            or not {'method', 'accepted_at'} <= _columns(db, 'agent_session_command_receipts')
            or 'sequence' not in _columns(db, 'journal_items')):
        return None
    cards = db.execute("""
        SELECT c.message_id,c.state,c.revision,r.accepted_at,
               CASE WHEN json_valid(c.payload_json) THEN json_extract(c.payload_json,'$.queuedAt.sequence') END,
               CASE WHEN json_valid(c.payload_json) THEN
                 json_extract(c.payload_json,'$.queuedAt.epoch')=c.epoch
                 AND json_type(c.payload_json,'$.unattended')='true'
                 AND json_extract(c.payload_json,'$.deliveryMode')='queue'
                 AND json_extract(c.payload_json,'$.optionsAgent')='codex'
                 AND json_type(c.payload_json,'$.holdReason')='null'
                 AND json_type(c.payload_json,'$.returnedReason')='null'
                 AND json_type(c.payload_json,'$.returnedRejection')='null'
                 AND json_type(c.payload_json,'$.consumedAs')='null' END
        FROM journal_queue_cards c LEFT JOIN agent_session_command_receipts r
          ON r.session_id=c.session_id AND r.operation_id=c.message_id
          AND r.caller_key='trusted-local:orchestration:session:'||c.session_id
          AND r.method='agentSession.send' AND r.status='accepted'
        WHERE c.session_id=? AND c.epoch=? AND COALESCE(c.state,'') NOT IN ('dispatched','withdrawn')
        LIMIT 2""", (sid, epoch)).fetchall()
    if len(cards) != 1:
        return None
    key, state, revision, accepted, seq, clean = cards[0]
    if (state != 'waiting' or revision != 1 or clean != 1 or not key
            or type(accepted) is not int or type(seq) is not int
            or not accepted < item['commit_fence']):
        return None
    _, _, end = failure(db, sid, epoch, item['thread_id'], item['turn_id'], fence, bounds=True)
    status = db.execute("""SELECT sequence FROM journal_items
        WHERE session_id=? AND epoch=? AND ordinal=? AND kind='status' AND owner_fence=?""",
        (sid, epoch, end, fence)).fetchall()
    if status != [(seq - 1,)]:
        return None
    return (sid, epoch, fence, key, seq, accepted)


class OrcaReader:
    """Isolated read-only SQLite probing against installed Orca state databases."""

    def __init__(self, root: Path):
        self.root = Path(root)

    def pending_card(self, sid: str, epoch: str) -> bool:
        with read_only(self.root / 'agent-session-domain.db') as db:
            return _pending_card(db, sid, epoch)

    def idle_journal(self, sid, epoch, item, fence, *, notice=False):
        with read_only(self.root / 'agent-session-domain.db') as db:
            db.execute('BEGIN')
            chat = _columns(db, 'journal_chat_state')
            attempts = _columns(db, 'journal_submission_attempts')
            items = _columns(db, 'journal_items')
            stops = [c if c in chat else 'NULL' for c in ('queue_manual_stop_json', 'queue_latest_stop_json')]
            sequence = 'a.accepted_sequence' if 'accepted_sequence' in attempts else 'NULL'
            pending = 'original.unverified_end' if 'unverified_end' in items else '0'
            limited = item.get('failure_kind') == 'usage_limit'
            steer = 'a.steer_turn_item_id' if limited and 'steer_turn_item_id' in attempts else 'NULL'
            scope = "json_extract(original.payload_json,'$.turnScope.turnItemId')" if limited else 'NULL'
            owner = 'original.owner_fence' if limited else 'NULL'
            flags = ''.join(f' AND NOT {alias}.{field}' for alias, fields, field in
                            [('a', attempts, 'signed_out'), ('original', items, 'signed_out')] if field in fields)
            rows = db.execute(f"""
                SELECT {','.join(stops)}, {sequence}, original.ordinal, {pending},
                       original.item_id, {steer}, {scope}, {owner}
                FROM journal_submission_attempts a
                JOIN journal_items original USING(session_id, epoch, item_id)
                JOIN journal_chat_state USING(session_id,epoch)
                WHERE a.session_id=?1 AND a.epoch=?2 AND a.codex_thread_id=?3
                  AND a.codex_turn_id=?4 AND a.dispatch_fence=?5 {flags}
                  AND a.current=1 AND a.dispatch_state='accepted' AND original.message_role='user'
                ORDER BY original.ordinal
            """, (sid, epoch, item['thread_id'], item['turn_id'], fence)).fetchall()
            if not rows:
                raise Excluded('orca_submission_unverified')
            first = rows[0][3]
            owned = {(first, rows[0][5])}
            if limited and rows[0][6:8] != (None, None):
                raise Excluded('orca_new_input')
            if limited and len(rows) > 1:
                turn, opened, failed = failure(db, sid, epoch, item['thread_id'], item['turn_id'], fence, bounds=True)
                # The opener can precede the owner handoff. Only steers share the turn fence.
                if first >= opened:
                    raise Excluded('orca_new_input')
                for _, _, _, ordinal, _, key, target, scope_id, owner_fence in rows[1:]:
                    if not (opened < ordinal < failed and target == scope_id == turn and owner_fence == fence):
                        raise Excluded('orca_new_input')
                    owned.add((ordinal, key))
            users = db.execute("""SELECT ordinal,item_id FROM journal_items WHERE session_id=? AND epoch=?
                                  AND message_role='user' AND ordinal>=?""", (sid, epoch, first))
            if any(user not in owned for user in users):
                raise Excluded('orca_new_input')
            queued = _pending_card(db, sid, epoch)
            if db.execute('SELECT 1 FROM journal_items WHERE session_id=? AND epoch=? AND live_work',
                          (sid, epoch)).fetchone():
                raise QueuePending(sid, epoch, fence) if queued else Excluded('orca_live_work')
            for manual, latest, accepted, _, unverified, *_ in rows:
                for is_manual, raw in ((True, manual), (False, latest)):
                    stop = _stop_document(raw)
                    if stop is None:
                        continue
                    event = stop['event']
                    if (is_manual or event.get('reason') == 'user-stop') and (
                            event.get('turnId') == item['turn_id'] or not accepted or stop['sequence'] >= accepted):
                        raise Excluded('user_stop')
                if unverified != 0:
                    raise QueuePending(sid, epoch, fence) if queued else Excluded('orca_end_pending')
            if _columns(db, 'journal_ended_turn_counts'):
                if db.execute('SELECT 1 FROM journal_ended_turn_counts WHERE session_id=? AND epoch=? AND count<=0',
                              (sid, epoch)).fetchone():
                    raise QueuePending(sid, epoch, fence) if queued else Excluded('orca_end_pending')
            card = _held_notice(db, sid, epoch, item, fence) if queued and notice else None
            if queued and not card:
                raise QueuePending(sid, epoch, fence)
            if notice and item.setdefault('_held_notice', card) != card:
                raise Excluded('orca_queue_review')

    def binding(self, home, item, *, automatic_limit=False, observing=False, client=None, source=False):
        # list/show lack Codex IDs and even a dispatched worker can be kind=chat.
        # Require the exact submission in the current epoch, never a title or cwd.
        if not observing and client is None:
            client = OrcaProfiles()
        with read_only(self.root / 'agent-session-domain.db') as db:
            keys = _columns(db, 'journal_submission_attempts')
            order = ',a.attempt_sequence DESC' if 'attempt_sequence' in keys else ''
            if 'attempt_index' in keys:
                order += ',a.attempt_index DESC'
            rank = ','.join('a.' + k for k in ('attempt_sequence', 'attempt_index') if k in keys)
            rows = db.execute(f"""
                SELECT a.session_id, a.epoch, a.dispatch_fence, r.record_json,
                       (SELECT count(*) FROM agent_session_tabs WHERE session_id=a.session_id),
                       EXISTS(SELECT 1 FROM agent_session_background WHERE session_id=a.session_id),
                       EXISTS(SELECT 1 FROM journal_submission_attempts b
                              WHERE b.session_id=a.session_id AND b.epoch=a.epoch AND b.ordinal>a.ordinal)
                       {',' + rank if rank else ''}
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
            rows = [r[:7] for r in rows if r[7:] == rows[0][7:]]
        if len(rows) != 1:
            raise Excluded('orca_no_binding')
        sid, epoch, fence, raw, tabs, background, newer = rows[0]
        limited = item.get('failure_kind') == 'usage_limit'
        record = json_document(raw)
        kind, asleep = 'ordinary_chat', False
        details = {}
        if not observing:
            try:
                kind, asleep = role(client, sid, record)
            except (Excluded, *SCHEMA, *UNAVAILABLE) as error:
                if isinstance(error, Excluded) and error.args[0] == 'orca_dispatch_unknown':
                    raise
                if limited and not source:
                    raise
                kind, asleep = 'unknown', False
                try:
                    with read_only(client.root / 'orchestration.db') as db:
                        ownership = dispatch_ownership(db, sid)
                except (OSError, sqlite3.Error):
                    raise Excluded('orca_dispatch_unknown') from None
                if ownership == 'unknown':
                    raise Excluded('orca_dispatch_unknown')
                if not limited:
                    if ownership == 'managed':
                        raise Excluded(SKIP[1])
                    kind = 'external_bot_thread' if record.get('connectorClaim') else 'ordinary_chat'
                    try:
                        with read_only(self.root / 'agent-session-domain.db') as db:
                            if db.execute("""SELECT 1 FROM journal_connector_replies
                                             WHERE session_id=? AND sent_at IS NULL""", (sid,)).fetchone():
                                kind = 'external_bot_thread'
                    except (OSError, sqlite3.Error):
                        pass
            profile = client._profile_settings()[0] if limited else ''
            details = dict(
                background=bool(background),
                role=kind,
                asleep=asleep,
                visible=bool(tabs or background),
                profile=profile,
            )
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
            decision = classify_ownership('orca', kind)
            if decision.is_unknown:
                raise Excluded(decision.reason or 'orca_dispatch_unknown')
            if not source:
                if decision.is_native:
                    if asleep:
                        raise Excluded('orca_sleeping')
                    raise Excluded(decision.reason or SKIP[1])
                if asleep:
                    raise Excluded('orca_sleeping')
        if not observing and not (source and limited) and tabs == 0 and not background:
            raise Excluded('orca_closed')
        if not observing and (not THREAD_ID.fullmatch(sid) or not limited and tabs > 1):
            raise Excluded('orca_ambiguous_place')
        if newer and not observing and (item.get('missed_operation') or not (limited and source)):
            raise Excluded('orca_turn_not_latest')
        if not observing and not (source and limited):
            self.idle_journal(
                sid,
                epoch,
                item,
                fence,
                notice=bool(
                    automatic_limit and limited
                    and kind == item.get('orca_role')
                    and is_nx_orca_role(kind)
                ),
            )
        lease = record['lease']
        if lease['runtimeKind'] != 'native' or lease['unreconciled'] is not False:
            raise Excluded(STALE[1])
        owner = lease['ownerProcess']
        runtime = lease['runtimeFence']
        if type(runtime) is not int or runtime <= 0:
            raise ValueError('runtimeFence')
        if lease['claimStatus'] == 'released' and owner is None:
            if not observing and item.get('require_target_owner'):
                raise Excluded(STALE[1])
            death = lease.get('deathEvidence')
            if death is None:
                raise Excluded('orca_no_death_evidence')
            if (death['kind'] in ('exit-observed', 'pid-absent', 'kill-delivered', 'identity-mismatch')
                    and type(death['ownerFence']) is int and 0 < death['ownerFence'] <= runtime):
                released = fence if type(fence) is int and fence == death['ownerFence'] else 0
                current = False
                if source and limited and released and launched and launched.get('fence') == released:
                    with read_only(self.root / 'agent-session-domain.db') as db:
                        first, = db.execute("""SELECT min(submitted_at) FROM journal_submission_attempts
                            WHERE session_id=? AND epoch=? AND dispatch_fence=?""", (sid, epoch, released)).fetchone()
                    current = millis(first) > (home / 'auth.json').stat().st_mtime_ns // 1000000
                return Binding(sid, epoch, current, True, runtime, released_turn_fence=released, **details)
        if lease['claimStatus'] != 'live' or not owner or owner['hostId'] != 'local':
            raise Excluded(STALE[1])
        start = owner['processStartTimeMs']
        if (type(start) is not int or not 10**12 <= start < 10**13
                or (launched is not None and (type(launched['fence']) is not int or launched['fence'] != runtime))):
            raise Excluded(STALE[1])
        if start <= (home / 'auth.json').stat().st_mtime_ns // 1000000:
            if source and limited:
                raise SourceCredentialsPending(kind)
            # Only Orca can retire a usage-limited owner on the next ordinary send.
            if (item.get('require_target_owner') or not automatic_limit or type(fence) is not int or fence != runtime
                    or home != (Path.home() / '.codex').resolve()
                    or start <= item.get('prior_commit_fence', 0)
                    or start > item.get('commit_fence', float('inf'))
                    or start >= item.get('owner_before', float('inf'))):
                raise Excluded(STALE[1])
            return Binding(sid, epoch, False, True, runtime, expect_evict=True, **details)
        # Older records omit launchedAccount. Require current submission fence
        # plus fresh local owner and verified system account.
        if launched is None and fence != runtime:
            raise Excluded('orca_launch_unknown')
        return Binding(sid, epoch, fence == runtime, True, runtime, **details)

    def owner_evidence(self, home, item):
        """Read-only launch/fence/account-home evidence for one exact submission."""
        try:
            with read_only(self.root / 'agent-session-domain.db') as db:
                rows = db.execute("""
                    SELECT a.dispatch_fence, r.record_json
                    FROM journal_submission_attempts a
                    JOIN journal_chat_state USING(session_id,epoch)
                    JOIN agent_session_records r USING(session_id)
                    WHERE a.codex_thread_id=? AND a.codex_turn_id=?
                      AND a.current=1 AND a.dispatch_state='accepted'
                      AND a.ordinal=(SELECT MAX(b.ordinal) FROM journal_submission_attempts b
                          WHERE b.session_id=a.session_id AND b.epoch=a.epoch
                            AND b.codex_thread_id=a.codex_thread_id AND b.codex_turn_id=a.codex_turn_id
                            AND b.current=1 AND b.dispatch_state='accepted')
                    ORDER BY a.ordinal DESC LIMIT 2
                """, (item['thread_id'], item['turn_id'])).fetchall()
            if len(rows) != 1:
                return None
            record = json_document(rows[0][1])
            lease = record['lease']
            owner = lease.get('ownerProcess')
            launched = record.get('launchedAccount')
            auth = home / 'auth.json'
            return {
                'dispatch_fence': rows[0][0],
                'runtime': lease.get('runtimeFence'),
                'claim_status': lease.get('claimStatus'),
                'unreconciled': lease.get('unreconciled'),
                'owner_start_ms': owner.get('processStartTimeMs') if isinstance(owner, dict) else None,
                'launched_fence': launched.get('fence') if isinstance(launched, dict) else None,
                'launched_route': launched.get('route') if isinstance(launched, dict) else None,
                'auth_mtime_ms': auth.stat().st_mtime_ns // 1000000 if auth.exists() else None,
            }
        except (OSError, sqlite3.Error, KeyError, TypeError, ValueError, AttributeError, Excluded):
            return None

    def limit_plan(self, client, binding, item, plan=None):
        required = binding.runtime if binding.expect_evict else binding.released_turn_fence or None
        with read_only(self.root / 'agent-session-domain.db') as db:
            db.execute('BEGIN')
            cut = failure(db, binding.session, binding.epoch, item['thread_id'], item['turn_id'], required)
            session = db.execute('SELECT record_json FROM agent_session_records WHERE session_id=?',
                                 (binding.session,)).fetchone()
            if session is None:
                raise Excluded('orca_no_binding')
            latest = db.execute("""SELECT item_id FROM journal_items WHERE session_id=? AND epoch=?
                                   AND kind='turn' AND root=1 AND hidden=0 ORDER BY ordinal DESC LIMIT 1""",
                                (binding.session, binding.epoch)).fetchone()
            # Count the uninterrupted suffix of accepted native continuations.
            chain = 0
            for caller, in db.execute("""
                SELECT r.caller_key FROM journal_submission_attempts a
                LEFT JOIN agent_session_command_receipts r
                  ON r.session_id=a.session_id AND r.operation_id=a.message_id AND r.status='accepted'
                WHERE a.session_id=? AND a.epoch=? AND a.current=1 AND a.dispatch_state='accepted'
                ORDER BY a.ordinal DESC LIMIT 5""", (binding.session, binding.epoch)):
                if caller != 'trusted-local:usage-limit-continue':
                    break
                chain += 1
            if latest != (cut[0],):
                raise Excluded('orca_turn_not_latest')
        record = json_document(session[0])
        stored = record.get('usageLimitContinue') or {}
        if plan and any(k in plan and plan[k] != v for k, v in stored.items()):
            raise Excluded('orca_native_pending')
        plan = {**stored, **(plan or {})}
        plan.setdefault('chain', chain)
        if type(plan['chain']) is not int or plan['chain'] < chain:
            raise Excluded('orca_native_pending')
        return decode(client.profile_settings(), record, cut, binding.asleep, binding.visible, plan)

    def observe_receipt(self, home, item, receipt):
        before = Binding(**receipt['binding'])
        operation = receipt['operation']
        key = before.session, before.epoch, operation
        queued_receipt = receipt.get('queued') is True
        with read_only(self.root / 'agent-session-domain.db') as db:
            queue_columns = _columns(db, 'journal_queue_cards')
            attempt_columns = _columns(db, 'journal_submission_attempts')
            cards = []
            if 'message_id' in queue_columns:
                card_payload = 'payload_json' if 'payload_json' in queue_columns else 'NULL AS payload_json'
                cards = db.execute(f"""
                    SELECT message_id,state,{card_payload} FROM journal_queue_cards
                    WHERE session_id=? AND epoch=? AND message_id=?""", key).fetchall()
                if any(card[1] == 'withdrawn' for card in cards):
                    return 'failed', '已撤回', None
            payload_column = 'payload_json' if 'payload_json' in attempt_columns else 'NULL AS payload_json'
            attempts = db.execute(f"""
                SELECT message_id,{payload_column},codex_turn_id,dispatch_fence
                FROM journal_submission_attempts
                WHERE session_id=? AND epoch=? AND codex_thread_id=?
                  AND current=1 AND dispatch_state='accepted'
            """, (before.session, before.epoch, item['thread_id'])).fetchall()
        consumed = set()
        for _, _, raw in cards:
            try:
                card = json.loads(raw) if raw else {}
            except (TypeError, ValueError):
                card = {}
            if isinstance(card, dict) and isinstance(card.get('consumedAs'), str) and card['consumedAs']:
                consumed.add(card['consumedAs'])
        matched = set()
        for message_id, raw, turn, fence in attempts:
            try:
                payload = json.loads(raw) if raw else {}
            except (TypeError, ValueError):
                payload = {}
            if not isinstance(payload, dict):
                payload = {}
            queued_id = payload.get('queuedMessageId')
            if queued_receipt:
                if queued_id != operation:
                    continue
                if cards and message_id not in consumed:
                    continue
                if not cards and message_id == operation:
                    continue
            else:
                if message_id != operation or queued_id not in (None, operation):
                    continue
            matched.add((turn, fence))
        if len(matched) != 1:
            return None
        turn, fence = matched.pop()
        if not THREAD_ID.fullmatch(turn or '') or turn == item['turn_id']:
            return None
        record = latest_turn(home, item['thread_id'], turn)
        if not record or not record['started_at']:
            return None
        owner = self.binding(home, item | {'turn_id': turn}, observing=True)
        same_process = owner.current_account_turn and owner.runtime == fence
        released = owner.released_turn_fence == fence
        if not (same_process or released):
            return None
        if before.expect_evict:
            if fence <= before.runtime:
                return None
        elif fence < before.runtime:
            return None
        if owner.session != before.session or owner.epoch != before.epoch:
            return None
        if record['status'] == 'failed':
            return 'failed', turn_failure_reason(record.get('error')), turn
        if record['status'] in ('inProgress', 'completed'):
            return 'done', '已在 Orca 接续', turn
        return None


class OrcaCli:
    """Official installed Orca CLI wrapper (`orca.exe --json`)."""

    def __init__(self, client: OrcaProfiles | None = None):
        self.client = client or OrcaProfiles()

    @property
    def root(self) -> Path:
        return self.client.root

    @property
    def executable(self):
        return self.client.executable

    def require_cli(self):
        if not self.client.executable:
            raise Excluded('orca_cli_missing')

    def verify_capabilities(self):
        capabilities(self.client)

    def system_account_blocker(self) -> str | None:
        settings = self.client.profile_settings()
        if settings.get('automaticAccountSwitching', False) is not False:
            return 'external_managed'
        if settings.get('experimentalSharedCodexServers', False) is not False:
            return 'system_credential_shared'
        accounts = self.client.run('account', 'list', '--agent', 'codex')
        if accounts['activeAccountIdsByRuntime']['host'] is not None:
            return 'external_managed'
        return None

    def system_account(self) -> bool:
        return self.system_account_blocker() is None

    def list_agents(self):
        return self.client.run('agent', 'list')

    def show_agent(self, sid: str):
        return self.client.run('agent', 'show', 'orca_session_id:' + sid)

    def send_once(self, binding: Binding, message: str, request=None):
        args = ('agent', 'send', 'orca_session_id:' + binding.session, message)
        if request:
            if binding.expect_evict:
                raise Excluded('orca_unconfirmed')
            args += ('--retry-request', request)
        result = self.client.run(*args)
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
        return dict(
            binding=binding._asdict(),
            operation=chat['operationId'],
            request=receipt['requestId'],
            queued=receipt['delivery'] == 'admitted_queued',
        )


def _eligible_place(place, sid):
    return (place.get('orcaSessionId') == sid and place.get('hostId') == 'local'
            and place.get('kind') == 'chat' and place.get('agent') == 'codex'
            and place.get('state') in ('done', 'working', 'waiting') and not any(place.get(key) for key in
                ('botId', 'isBot', 'background', 'worker', 'subagent', 'subagents', 'dispatchId', 'runId')))


def _system_account(client):
    return OrcaCli(client).system_account()


def queue_pending(scope):
    """Advisory read-only check. A missing card cannot authorize submission."""
    return OrcaReader(OrcaProfiles().root).pending_card(scope[0], scope[1])


def _idle_journal(root, sid, epoch, item, fence, *, notice=False):
    return OrcaReader(root).idle_journal(sid, epoch, item, fence, notice=notice)


def _binding(root, home, item, *, automatic_limit=False, observing=False, client=None, source=False):
    return OrcaReader(root).binding(
        home,
        item,
        automatic_limit=automatic_limit,
        observing=observing,
        client=client,
        source=source,
    )


def owner_evidence(home, item):
    return OrcaReader(OrcaProfiles().root).owner_evidence(home, item)


def limit_plan(client, binding, item, plan=None):
    return OrcaReader(client.root).limit_plan(client, binding, item, plan=plan)


def permit(plan, item):
    if plan.cancelled:
        if item.get('require_cancel') and item.get('retry_until', 0) > time.time():
            return
        raise Excluded('orca_cancelled')
    if item.get('require_cancel') or plan.native_enabled is None:
        raise Excluded('orca_native_unknown')
    if plan.native_state == 'unknown' and plan.native_enabled:
        raise Excluded('orca_native_pending')
    if plan.native_state in ('failed', 'unknown', 'cancelled') or plan.asleep or not plan.visible:
        raise Excluded('orca_native_unknown')
    if plan.native_enabled:
        if plan.native_state != 'scheduled' or plan.chain >= 5:
            raise Excluded('orca_native_unknown')
        if time.time() * 1000 >= plan.effective_deadline_ms - 180_000:
            raise Excluded('orca_reset_pending')


def review_managed(home, item):
    client = OrcaProfiles()
    cli = OrcaCli(client)
    reader = OrcaReader(client.root)
    binding = reader.binding(home, item, automatic_limit=True, client=client, source=True)
    if binding.asleep:
        raise Excluded('orca_sleeping')
    if not is_native_role(binding.role) or not binding.expect_evict or not cli.system_account():
        raise Excluded(STALE[1])
    reader.idle_journal(binding.session, binding.epoch, item, binding.runtime)
    permit(reader.limit_plan(client, binding, item), item)
    return client, binding


def inspect(home, item, *, evict=False, source=False):
    client = OrcaProfiles()
    cli = OrcaCli(client)
    cli.require_cli()
    reader = OrcaReader(client.root)
    limited = item.get('failure_kind') == 'usage_limit'
    binding = reader.binding(home, item, automatic_limit=evict, client=client, source=source)
    if source and not binding.current_account_turn:
        if limited:
            raise SourceCredentialsPending(binding.role)
        raise Excluded(STALE[1])
    if limited and source:
        if blocker := cli.system_account_blocker():
            raise Excluded(SKIP[1] if is_native_role(binding.role) else blocker)
        return client, binding
    if limited:
        if not evict:
            raise Excluded(STALE[1])
        cli.verify_capabilities()
    sid = binding.session
    listing = cli.list_agents()
    matches = [p for p in listing['agents'] if p.get('orcaSessionId') == sid]

    def eligible(place):
        place = dict(place)
        if binding.role in ('local_bot_home', 'bot_thread', 'external_bot_thread'):
            for key in ('isBot', 'botId'):
                place.pop(key, None)
        if place.get('background') and binding.background:
            place.pop('background')
        if limited:
            place.pop('runId', None)
        return _eligible_place(place, sid)

    if listing['truncated'] is not False or len(matches) != 1 or not eligible(matches[0]):
        raise Excluded('orca_ambiguous_place')
    show = cli.show_agent(sid)
    if blocker := cli.system_account_blocker():
        raise Excluded(SKIP[1] if is_native_role(binding.role) else blocker)
    places = show['places']
    if (show['orcaSessionId'] != sid or show['kind'] != 'chat' or len(places) != 1
            or not eligible(places[0]) or places[0]['paneKey'] != matches[0]['paneKey']
            or reader.binding(home, item, automatic_limit=evict, client=client) != binding):
        raise Excluded('orca_ambiguous_place')
    if limited:
        plans = [p['usageLimitContinue'] for p in (show, places[0], matches[0]) if p.get('usageLimitContinue')]
        if any(p != plans[0] for p in plans):
            raise Excluded('orca_native_pending')
        plan = reader.limit_plan(client, binding, item, plans[0] if plans else None)
        permit(plan, item)
        item['native_plan'] = plan._asdict()
        key = [str(client.root.resolve()).casefold() + '/' + binding.profile, sid, binding.epoch, plan.turn]
        if item.get('cut_key', key) != key:
            raise Excluded('orca_limit_unverified')
        item['cut_key'] = key
    if any(p['state'] != 'done' for p in (matches[0], places[0])):
        raise Excluded('orca_state_pending')
    return client, binding


def recheck(home, item, client, binding, *, evict=False):
    """Repeat official placement, ownership, and account checks after reservation."""
    checked, current = inspect(home, item, evict=evict)
    if current != binding or checked.root != client.root or checked.executable != client.executable:
        raise Excluded('orca_ambiguous_place')


def recheck_limit(home, item, client, binding):
    """Repeat official placement, capability, and account checks after reservation."""
    recheck(home, item, client, binding, evict=True)


def send_once(client, binding, message, request=None):
    return OrcaCli(client).send_once(binding, message, request=request)


def observe(home, item, receipt):
    return OrcaReader(OrcaProfiles().root).observe_receipt(home, item, receipt)
