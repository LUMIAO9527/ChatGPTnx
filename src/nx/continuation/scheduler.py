"""Focused continuation state machine, switch-fact tracking, and review loops.

Lifecycle per canonical task row:
    queued -> reserving (append-only ledger claim) -> sending
           -> sent (observing) -> done | failed | blocked | delegated
"""
from __future__ import annotations

import copy
import subprocess
import sys
import threading
import time
import uuid

from ..adapters import cli, desktop, orca
from ..continuation_store import LOCK, Store, stamp
from ..diagnostics import exception_location
from ..quota_policy import number, paid_target
from ..storage import account_identity_key, credential_facts, fingerprint
from ..task_metadata import task_metadata
from .. import turns
from ..turns import THREAD_ID, classify, continuation_guard, live_credential, route
from .model import (
    DELEGATED,
    NOTES,
    RECHECK,
    REVIEW_RETRY,
    REVIEW_SOURCES,
    SWITCHES,
    Blocked,
    SourceChanged,
    SwitchFact,
    TransitionPending,
    _before,
    _code,
    _expired,
    _invalid_detection,
    _legacy_native,
    explain as _explain_model,
)
from .ownership import classify_ownership, is_native_role, is_nx_orca_role
from .presenter import build_groups, build_summary, display_item


def _latest_turn(home, thread_id, turn_id=None, *, strict=False):
    """Resolve via package facade so existing tests patching nx.continuation.latest_turn work."""
    pkg = sys.modules.get(__package__)
    fn = getattr(pkg, 'latest_turn', turns.latest_turn) if pkg is not None else turns.latest_turn
    if fn is turns.latest_turn:
        return fn(home, thread_id, turn_id, strict=strict)
    return fn(home, thread_id, turn_id) if turn_id is not None else fn(home, thread_id)


def _live_credential(home, expected_key):
    """Resolve via package facade so tests patching nx.continuation.live_credential work."""
    pkg = sys.modules.get(__package__)
    fn = getattr(pkg, 'live_credential', turns.live_credential) if pkg is not None else turns.live_credential
    return fn(home, expected_key)


def _sqlite_busy(exc) -> bool:
    if not isinstance(exc, orca.sqlite3.OperationalError):
        return False
    code = getattr(exc, 'sqlite_errorcode', None)
    if code is not None:
        return (code & 0xff) in (orca.sqlite3.SQLITE_BUSY, orca.sqlite3.SQLITE_LOCKED)
    return str(exc).lower() in (
        'database is locked',
        'database table is locked',
        'database schema is locked',
        'database is busy',
    )


def _reason(exc, channel=None) -> str:
    if isinstance(exc, orca.ScopeUnavailable) or _sqlite_busy(exc):
        return 'orca_unavailable'
    if isinstance(exc, orca.sqlite3.Error):
        detail = str(exc).lower()
        if 'no such' in detail or detail == 'malformed json':
            return 'orca_schema_drift'
    if channel == 'orca' and not isinstance(exc, (orca.Excluded, Blocked)):
        return 'orca_adapter_error'
    return _code(exc.args[0] if exc.args else None)


def _source_reason(error, channel, reason) -> str:
    if isinstance(error, orca.Excluded):
        return reason if reason != 'unknown' else 'source_unverified'
    if isinstance(error, Blocked):
        return 'source_changed' if isinstance(error, SourceChanged) else 'source_unverified'
    if isinstance(error, (orca.ScopeUnavailable, OSError, subprocess.TimeoutExpired)) or _sqlite_busy(error):
        return 'orca_unavailable' if channel == 'orca' else 'source_unavailable'
    if isinstance(error, (KeyError, ValueError, TypeError, AttributeError, IndexError)) or reason == 'orca_schema_drift':
        return 'orca_schema_drift' if channel == 'orca' else 'source_schema_drift'
    return 'source_unverified'


def _recheck(row, exc) -> dict:
    if row.get('failure_kind') == 'usage_limit' and (
            _sqlite_busy(exc) or isinstance(exc, orca.Excluded) and exc.args[0] in RECHECK):
        now = time.time()
        until = row.get('recheck_until') or now + 30
        if now + 3 <= until:
            return dict(wake_at=now + 3, recheck_until=until)
    return {}


def explain(exc, reason: str) -> str:
    return _explain_model(exc, reason, excluded_type=orca.Excluded)


class Continuation:
    """Reconcile one canonical task at a time against current turn and account evidence."""

    def __init__(self, service):
        self.service = service
        self.paths, self.stop, self.log = service.paths, service.stop, service.log
        self.store = Store(self.paths.data)
        self.recovery_path = self.store.recovery_path
        self.wake = threading.Event()
        self.worker = None
        self.retry_pending = {}
        self.retry_cache = {}
        self.inflight = {}
        self.review_attempts = {}
        self.queue_due = {}
        for fact in self.store.data['switches']:
            service.model_relay.switched(fact['models'], fact['switch_at'])
            if fact['balance'] or fact['models']:
                remaining = fact['switch_at'] + 600 - time.time()
                if remaining > 0:
                    service._balance_after['desktop'] = time.monotonic() + remaining

    def rows(self):
        with LOCK:
            return copy.deepcopy(list(self.store.data['work'].values()))

    def settings(self):
        return self.service.state.get('settings')

    # ---- switch commits and queued carry-over ---------------------------

    def committed(self, origin, target, source, before, expected, events, balance, *,
                  switch_started_at=None, source_events=None):
        # Open the live credential exactly once so digest, account identity,
        # and freshness describe the same file handle.
        try:
            wanted = credential_facts(self.paths.snapshot(target)) if target else None
        except ValueError:
            wanted = None
        facts, reason = _live_credential(self.paths.home, wanted['account_key'] if wanted else None)
        auth = facts['digest'] if facts else None
        content = facts['content'] if facts else None
        if not before or not auth or not content or expected != content:
            self.log.info(
                'switch_confirm_failed origin_auth=%s live_digest=%s target_content=%s guard=%s',
                bool(before), bool(auth), bool(content) and expected == content, reason or 'ok',
            )
            raise RuntimeError('切换后未确认目标凭据')
        identity = facts['account_key']
        fence = facts['mtime_ns'] // 1000000
        models = tuple(
            dict(thread_id=e['thread_id'], failure_kind=e['failure_kind'])
            for e in events or ()
            if e.get('failure_kind') == 'model_not_supported'
        )
        fact = SwitchFact(
            operation_id=uuid.uuid4().hex,
            origin=origin,
            target=target,
            source=source,
            origin_auth_sha=before,
            target_auth_sha=auth,
            switch_at=fence / 1000,
            commit_fence=fence,
            expected_account_key=identity,
            balance=bool(balance),
            models=models,
            enabled=bool(self.settings()['task_continuation']),
            switch_started_at=switch_started_at,
        ).to_dict()
        # None denotes quota-only switching. An empty validated subset means
        # every trigger went stale and must be quarantined.
        quota_only = source == 'auto-limit' and events is None
        validated = (
            {(e['thread_id'], e['revision']): e for e in events or ()}
            if source == 'auto-limit' or source_events is not None
            else None
        )
        deferred = {
            (e['thread_id'], e['revision']): e['review_reason']
            for e in source_events or ()
            if e.get('review_reason') in NOTES
        }
        triggered = (
            {event.get('thread_id') for event in source_events}
            if source_events is not None
            else None
        )
        with self.store.transaction() as data:
            data['switches'].append(fact)
            for row in data['work'].values():
                if row['state'] == 'queued' and row.get('target'):
                    if not row.get('require_target_owner'):
                        self._carry_queued(row, data['switches'])
                    continue
                if (self._pending_credentials(row) and row['origin'] == origin
                        and row['origin_auth_sha'] == before):
                    # Bind this recovery to the commit that replaced the recorded origin.
                    started = switch_started_at or fact['switch_at']
                    times = [row.get(k) for k in ('started_at', 'completed_at', 'detected_at')]
                    prior = data['switches'][-2]['switch_at'] if len(data['switches']) > 1 else 0
                    if (not all(number(t) for t in times)
                            or not prior < times[0] <= times[1] <= times[2] <= min(started, fact['switch_at'] + .001)
                            or started - times[1] > 600
                            or origin == target or before == auth or (balance and source != 'manual')
                            or row.get('hidden') or row.get('claim') or row.get('unresolved')
                            or row.get('linked') or row.get('require_cancel') or row.get('queue_watch')
                            or self.store.consumed(row)):
                        continue
                    row['require_target_owner'] = True
                    self._ready_account(row, fact)
                    continue
                if quota_only:
                    continue
                if (row['state'] == 'queued' and not row.get('target') and row['origin'] == origin
                        and row['origin_auth_sha'] == before):
                    if row.get('hidden'):
                        continue
                    checked = validated and validated.get((row['thread_id'], row['revision']))
                    if checked and checked.get('orca_role'):
                        row.update(
                            orca_role=checked['orca_role'],
                            orca_asleep=checked.get('orca_asleep', False),
                        )
                    if validated is not None and not checked:
                        defer_reason = deferred.get((row['thread_id'], row['revision']))
                        if defer_reason and (
                            defer_reason not in REVIEW_RETRY
                            or row['failure_kind'] != 'usage_limit'
                            or row.get('route') not in ('cli', 'desktop', 'orca')
                        ):
                            stamp(row, state='blocked', reason=defer_reason, note=NOTES[defer_reason])
                            continue
                        if defer_reason:
                            stamp(
                                row,
                                state='blocked',
                                reason=defer_reason,
                                note=NOTES[defer_reason],
                                review_operation=fact['operation_id'],
                                review_after=time.time() + 3,
                                paused=False if source == 'manual' else row.get('paused', False),
                            )
                            continue
                        late = (
                            triggered is not None
                            and row['thread_id'] not in triggered
                            and not row.get('paused')
                            and self._late_switch_row(row, fact)
                        )
                        if not late:
                            stamp(row, state='blocked', reason='source_changed', note='任务来源已变化')
                            continue
                    self._ready_account(row, fact)
        self.wake.set()
        return fact['operation_id']

    def _carry_queued(self, row, switches):
        # The worker may never have seen the previous settled target. Carry
        # only an untouched quota failure across fully proven adjacent commits.
        if (len(switches) < 2 or row.get('failure_kind') != 'usage_limit'
                or row.get('route') not in ('cli', 'desktop', 'orca')
                or row['route'] == 'orca' and not is_nx_orca_role(row.get('orca_role'))
                or self.store.consumed(row)
                or any(row.get(k) for k in ('hidden', 'paused', 'claim', 'require_cancel', 'linked',
                                             'unresolved', 'retry_until', 'queue_watch', 'reason'))
                or _invalid_detection(row)):
            return
        previous = switches[-2]
        if any(not previous.get(k) or row.get(k) != previous[k] for k in (
                'operation_id', 'source', 'origin', 'origin_auth_sha', 'target',
                'target_auth_sha', 'commit_fence', 'expected_account_key')):
            return
        candidate = row.copy()
        if not row.get('missed_operation'):
            candidate.update(
                review_operation=row['operation_id'],
                missed_operation=row['operation_id'],
                missed_origin=[row['origin'], row['origin_auth_sha'], row.get('updated_at')],
            )
        index = self._missed_index(candidate, switches)
        if index is None or switches[index]['operation_id'] != candidate['missed_operation']:
            return
        candidate['crossed'] = row['route'] == 'orca'
        self._ready_account(candidate, switches[-1])
        row.update(candidate)

    @staticmethod
    def _direct_review(row):
        # Opt in only at a verified switch or its first pre-send inspection.
        if (row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                and row.get('source') in REVIEW_SOURCES and row.get('operation_id')
                and (not row.get('crossed') or row.get('missed_operation'))
                and not any(row.get(k) for k in ('claim', 'linked', 'unresolved', 'hidden',
                                                 'require_cancel', 'retry_until', 'queue_watch'))):
            return dict(
                review_operation=row.get('missed_operation') or row['operation_id'],
                review_after=time.time() + 3,
                review_direct=True,
                paused=False,
            )
        return {}

    def _ready_account(self, row, fact):
        if not fact['enabled'] or (fact['balance'] and not (
                row.get('route') == 'orca' and row['failure_kind'] == 'usage_limit')):
            stamp(row, state='blocked', note='未启用本次接续')
            return
        row.update({k: v for k, v in fact.items() if k not in ('models', 'balance', 'enabled')})
        if row.get('route') == 'orca' and row.get('orca_asleep'):
            stamp(
                row,
                state='blocked',
                reason='orca_sleeping',
                note=NOTES['orca_sleeping'],
                **self._direct_review(row),
            )
            return
        if classify_ownership(row.get('route'), row.get('orca_role')).is_native:
            stamp(row, **DELEGATED)
            return
        stamp(
            row,
            state='queued',
            note='等待接续',
            reason=None,
            wake_at=0,
            recheck_until=0,
            retry_until=0,
        )

    def recover_current(self, origin):
        with self.store.transaction() as data:
            for row in data['work'].values():
                if self.waiting(row, origin) and fingerprint(self.paths.auth) == row['origin_auth_sha']:
                    if self._pending_credentials(row) and row['state'] != 'delegated':
                        stamp(row, state='blocked', reason='orca_reset_pending', note=NOTES['orca_reset_pending'])
                        continue
                    last = data['switches'][-1] if data['switches'] else {}
                    stamp(
                        row,
                        target=origin,
                        source='reset',
                        target_auth_sha=row['origin_auth_sha'],
                        reset_operation=last.get('operation_id'),
                        expected_account_key=account_identity_key(self.paths.auth, origin),
                        note='额度已恢复',
                        wake_at=0,
                    )
        self.wake.set()
        return True

    # ---- source verification & switch-fence guards ----------------------

    def _current(self, row):
        home = self.paths.home
        thread = row.get('history_id', row['thread_id'])
        info = task_metadata(home, [thread], strict=True)[thread]
        if not info.get('canonical_id'):
            raise orca.Excluded('source_unverified')
        channel = route(home, info)
        if row.get('route') and row['route'] != channel:
            raise SourceChanged('任务所属客户端已变化')
        if not channel or info['canonical_id'] != row['thread_id']:
            raise Blocked('未确认任务来源')
        record = _latest_turn(home, thread, strict=True)
        if not record:
            raise orca.Excluded('source_unverified')
        if row.get('missed_operation') and any(
                record.get(k) != row.get(k) for k in ('started_at', 'completed_at')):
            raise SourceChanged('未确认原失败时间')
        if thread != row['thread_id']:
            canonical = _latest_turn(home, row['thread_id'], strict=True)
            if canonical and canonical['turn_id'] != row['turn_id']:
                raise SourceChanged('任务别名存在不同回合')
        if record['turn_id'] != row['turn_id']:
            raise SourceChanged('未确认原回合仍为最新')
        if row.get('queue_watch') and any(
                record.get(k) != row.get(k) for k in ('started_at', 'completed_at')):
            raise SourceChanged('未确认原失败时间')
        with LOCK:
            switches = self.store.data['switches']
            last = switches[-1] if switches else {}
        cause = classify(home, thread, record, switch=last, channel=channel)
        if row.get('failure_kind') == 'interrupted' and any(
                not last.get(k) or last[k] != row.get(k)
                for k in ('operation_id', 'origin_auth_sha', 'target_auth_sha', 'switch_at')):
            raise Blocked('未确认中断原因')
        if not cause or any(row.get(k) != v for k, v in cause.items()):
            raise SourceChanged('回合状态已变化')
        return channel, info

    def _source(self, row):
        channel, _ = self._current(row)
        if (not row['origin_auth_sha'] or self.store.consumed(row)
                or row['origin_auth_sha'] != fingerprint(self.paths.auth)):
            raise SourceChanged('原凭据或发送权已变化')
        if channel == 'orca':
            item = dict(row, thread_id=row['history_id'])
            _, binding = orca.inspect(self.paths.home, item, source=True)
            row['orca_role'] = binding.role
            row['orca_asleep'] = binding.asleep
        return channel

    def _check_source(self, row, last):
        try:
            self._source(row)
        except orca.Excluded as exc:
            # A new turn may have started on the old owner after NX switched.
            # Never attribute that failure to the new account or switch again.
            if not (exc.args[0] == orca.STALE[1] and row['route'] == 'orca'
                    and row['failure_kind'] == 'usage_limit' and last
                    and last['source'] in SWITCHES and last['origin'] != last['target']
                    and self.settings()['task_continuation'] and row['origin'] == last['target']
                    and row['origin_auth_sha'] == last['target_auth_sha']
                    and self._strictly_after(row.get('started_at'), last['switch_at'])
                    and self._strictly_after(row.get('created_at'), last['switch_at'])):
                raise
            with LOCK:
                switches = self.store.data['switches']
            if not self._prove_old_process(row, last, switches):
                raise
            if len(switches) > 1:
                row['prior_commit_fence'] = switches[-2]['commit_fence']
            self._ready_account(row, last)
            row['crossed'] = True

    @staticmethod
    def _strictly_after(value, limit) -> bool:
        return (type(value) in (int, float) and type(limit) in (int, float)
                and value > limit)

    def _prove_old_process(self, row, last, switches, *, latest_commit=None) -> bool:
        evidence = orca.owner_evidence(self.paths.home, dict(row, thread_id=row['history_id']))
        return self._old_process(evidence, last, switches, latest_commit=latest_commit)

    @staticmethod
    def _late_switch_row(row, fact) -> bool:
        observed = row.get('detected_at')
        if observed is None:
            observed = row.get('created_at')
        started, switch_at = fact.get('switch_started_at'), fact.get('switch_at')
        return (type(observed) in (int, float) and type(started) in (int, float)
                and type(switch_at) in (int, float)
                and started < observed <= switch_at)

    @staticmethod
    def _old_process(evidence, last, switches, *, latest_commit=None) -> bool:
        if not evidence:
            return False
        start, runtime, commit = (
            evidence.get('owner_start_ms'),
            evidence.get('runtime'),
            last.get('commit_fence'),
        )
        auth_mtime = evidence.get('auth_mtime_ms')
        latest = commit if latest_commit is None else latest_commit
        return (type(start) is int and 10**12 <= start < 10**13
                and type(runtime) is int and runtime > 0
                and evidence.get('dispatch_fence') == runtime
                and evidence.get('launched_fence') == runtime
                and evidence.get('claim_status') == 'live'
                and evidence.get('unreconciled') is False
                and evidence.get('launched_route') == 'system'
                and type(commit) is int and start < commit
                and (len(switches) < 2 or start > switches[-2]['commit_fence'])
                and type(auth_mtime) is int and start < auth_mtime
                and type(latest) is int and auth_mtime == latest)

    def _diagnose(self, exc, channel, stage) -> str:
        reason = _reason(exc, channel)
        if not isinstance(exc, (orca.Excluded, orca.ScopeUnavailable, Blocked)):
            context = exception_location(exc)
            self.log.warning(
                'continuation_error stage=%s reason=%s type=%s location=%s',
                stage, reason, context['error_type'], context['location'],
            )
        return reason

    def validate_batch(self, origin, source, triggers, *, target=None):
        # Sibling turns may sit on different wake timers; they can follow a
        # verified switch, but cannot independently authorize one.
        if source != 'manual' and not triggers:
            return (), None, None
        candidates = {}
        for event in triggers:
            candidates.setdefault(event['thread_id'], event)
        triggering = set(candidates)
        for row in self.rows():
            if self.waiting(row, origin) and not row.get('hidden'):
                candidates.setdefault(row['thread_id'], row)
        observed = [dict(e) for e in candidates.values()]
        valid = self.validate_sources(observed, manual=source == 'manual')
        if source == 'auto-limit' and target is not None:
            relay = self.service.model_relay
            by_thread = {r['thread_id']: r for r in observed}
            eligible = []
            for row in valid:
                thread = row['thread_id']
                if thread not in triggering and row['failure_kind'] == 'model_not_supported':
                    if relay.capped(thread):
                        reason = 'model_switch_limit'
                    elif relay.global_capped():
                        reason = 'model_switch_limit_global'
                    elif (not row.get('rejected_model') or not paid_target(target, time.time())
                          or not relay.available(target, [row['rejected_model']])):
                        reason = 'model_not_supported'
                    else:
                        reason = None
                    if reason:
                        by_thread[thread]['review_reason'] = reason
                        continue
                eligible.append(row)
            valid = eligible
        switch_events = {r['thread_id']: r for r in valid if r['thread_id'] in triggering}
        if source == 'auto-limit':
            # A credential-bound limit can authorize selection without granting send authority.
            for row in self.rows():
                trigger = candidates.get(row['thread_id'])
                if (row['thread_id'] in triggering and row['thread_id'] not in switch_events
                        and row['revision'] == trigger.get('revision')
                        and self._pending_limit_trigger(row, origin)):
                    switch_events[row['thread_id']] = row
        return list(switch_events.values()), valid, observed

    def validate_sources(self, events, *, manual=False):
        valid = []
        for event in events:
            event.pop('review_reason', None)
            with LOCK:
                live = self.store.data['work'].get(event.get('thread_id'))
                if (not live or live.get('hidden') or (live.get('paused') and not manual) or _expired(live)
                        or not event.get('revision')
                        or live['revision'] != event['revision'] or not self.waiting(live, event['origin'])):
                    continue
                row = copy.deepcopy(live)
            if self._pending_credentials(row):
                continue
            try:
                role = row.get('orca_role')
                self._source(row)
                if role and row.get('orca_role') != role:
                    continue
            except Exception as error:
                reason = self._diagnose(error, row.get('route'), 'validate_sources')
                event['review_reason'] = _source_reason(error, row.get('route'), reason)
                continue
            valid.append(row)
        return valid

    # ---- event ingestion ------------------------------------------------

    def note_limit_events(self, events, origin, auto_enabled, *, active_since=0, obstacle=None):
        home = self.paths.home
        metadata = task_metadata(home, [e['thread_id'] for e in events])
        for event in events:
            raw = event['thread_id']
            info = metadata.get(raw, {})
            thread = info.get('canonical_id') or raw
            if not all(THREAD_ID.fullmatch(str(v)) for v in (thread, event['turn_id'])):
                continue
            with LOCK:
                previous = self.store.data['work'].get(thread, {})
                if previous.get('turn_id') == event['turn_id'] or self.store.consumed(dict(event, thread_id=thread)):
                    continue
                if previous.get('state') in ('sending', 'sent'):
                    self.wake.set()
                    continue
                if previous.get('unresolved'):
                    continue
                switches = self.store.data['switches']
                last = switches[-1] if switches else {}
            if event.get('failure_kind') == 'interrupted':
                record = _latest_turn(home, raw)
                cause = classify(home, raw, record, switch=last, channel=route(home, info))
                if (cause.get('failure_kind') != 'interrupted' or record['turn_id'] != event['turn_id']
                        or origin != last['target'] or fingerprint(self.paths.auth) != last['target_auth_sha']):
                    continue
                event = dict(event, **cause)
            chain = previous.get('chain', []) if previous.get('linked') == event['turn_id'] else []
            now = time.time()
            row = dict(
                event,
                thread_id=thread,
                history_id=raw,
                route=route(home, info),
                origin=origin,
                origin_auth_sha=fingerprint(self.paths.auth),
                chain=chain,
                created_at=event.get('completed_at') or now,
                detected_at=now,
                wake_at=0,
            )
            stamp(row, state='queued', note='等待可用账号')
            checking_source = False
            try:
                if obstacle:
                    raise Blocked(NOTES.get(obstacle, '由其他工具管理'))
                if (len(chain) >= 3 or len(chain) >= 2 and chain[-1] == chain[-2] == row['failure_kind']) and not (
                        row['route'] == 'orca' and row['failure_kind'] == 'usage_limit'):
                    raise Blocked('已达接力次数上限')
                kind = row['failure_kind']
                if kind == 'model_not_supported' and not row.get('rejected_model'):
                    raise Blocked(NOTES['model_unknown'])
                start = row.get('started_at') or 0
                if (last and type(start) in (int, float) and start < int(last['switch_at'])
                        and row['origin_auth_sha'] == last['target_auth_sha']):
                    if len(switches) > 1 and start <= switches[-2]['switch_at']:
                        raise Blocked('跨多次切换，未确认原账号')
                    if kind == 'interrupted' and row.get('operation') != last['operation_id']:
                        raise Blocked('未确认中断原因')
                    if kind != 'interrupted' and (route(home, info) != 'orca' or not start
                            or _before(row['created_at'], last['switch_at'])):
                        raise Blocked('未确认跨切换任务归属')
                    if row.get('route') == 'orca' and not self._prove_old_process(row, last, switches):
                        raise orca.Excluded(orca.STALE[1])
                    self._ready_account(row, last)
                    row['crossed'] = True
                elif kind == 'interrupted' or not origin or _before(start, active_since):
                    raise Blocked('未确认原账号')
                else:
                    checking_source = True
                    self._check_source(row, last)
                    checking_source = False
                    if kind == 'usage_limit' and not row.get('target') and is_native_role(row.get('orca_role')):
                        stamp(row, **{**DELEGATED, 'note': '等待 Orca 原生接续'})
                    if kind == 'model_not_supported':
                        account = next((a for a in self.service.state.get('cache')['accounts']
                                        if a.get('email') == origin), origin)
                        self.service.model_relay.reject(account, row['rejected_model'], row['turn_id'])
                    if not auto_enabled and not row.get('target'):
                        row['paused'] = True
                        row['note'] = '自动接力未启用，等待切换账号'
            except Exception as exc:
                reason = self._diagnose(exc, row.get('route'), 'note_limit_events')
                note = explain(exc, reason)
                if (checking_source and isinstance(exc, orca.Excluded) and exc.args[0] == orca.STALE[1]
                        and row.get('route') == 'orca' and row['failure_kind'] == 'usage_limit'
                        and self._after_origin_commit(row, last)):
                    role = getattr(exc, 'role', None)
                    stamp(row, orca_role=role, paused=not auto_enabled,
                          reason=orca.STALE[1], note='待切号 · 等待核验 Orca 凭据')
                    if is_native_role(role):
                        stamp(row, **{**DELEGATED, 'note': '等待 Orca 原生接续'})
                elif auto_enabled and (retry := _recheck(row, exc)):
                    stamp(row, reason=reason, note=note, **retry)
                elif (auto_enabled and row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                      and reason == 'orca_unavailable'):
                    stamp(row, state='blocked', reason=reason, note=note, retry_source=True)
                else:
                    stamp(row, state='blocked', reason=reason, note=note)
            with self.store.transaction() as data:
                if data['work'].get(thread, {}) != previous:
                    raise RuntimeError('stale revision')
                if previous and not previous.get('hidden'):
                    history = previous.copy()
                    if history.get('linked') == event['turn_id']:
                        history.update(state='failed', note='接续后再次失败')
                    data['history'].append(history)
                data['work'][thread] = row
        self.wake.set()

    def retire_events(self, events, origin, reason):
        with self.store.transaction() as data:
            for event in events:
                row = data['work'].get(event['thread_id'])
                if row and self.waiting(row, origin) and event.get('turn_id') == row['turn_id']:
                    stamp(row, state='blocked', reason=_code(reason), note=NOTES.get(reason, '未发送'))

    def note_external_avoidance(self, events, origin, reason):
        self.note_limit_events(events, origin, False, obstacle=reason)
        self.retire_events(events, origin, reason)

    @staticmethod
    def _after_origin_commit(row, last) -> bool:
        return (not last or row['origin_auth_sha'] != last['target_auth_sha']
                or Continuation._strictly_after(row.get('started_at'), last['switch_at']))

    @staticmethod
    def _pending_credentials(row) -> bool:
        return (row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                and not row.get('target') and (
                    row['state'] in ('queued', 'blocked') and row.get('reason') == orca.STALE[1]
                    or row['state'] == 'delegated' and is_native_role(row.get('orca_role'))))

    @staticmethod
    def _account_reset_due(row, now) -> bool:
        reset = row.get('account_reset_at')
        return number(reset) and 0 < reset <= now

    def _pending_limit_trigger(self, row, origin, *, allow_reset=False) -> bool:
        now = time.time()
        end = row.get('completed_at')
        reset_due = self._account_reset_due(row, now)
        if reset_due and not allow_reset:
            return False
        if (not self._pending_credentials(row) or not origin or row['origin'] != origin
                or row.get('hidden') or row.get('paused') or row.get('unresolved') or row.get('claim')
                or row.get('linked') or row.get('require_cancel') or row.get('queue_watch')
                or not number(end) or end > now + 60
                or (not reset_due and end < now - 600)
                or not row.get('origin_auth_sha') or row['origin_auth_sha'] != fingerprint(self.paths.auth)
                or self.store.consumed(row)):
            return False
        with LOCK:
            switches = self.store.data['switches']
            if switches and not self._after_origin_commit(row, switches[-1]):
                return False
        try:
            self._current(row)
        except Exception as exc:
            self._diagnose(exc, row.get('route'), 'limit_trigger')
            return False
        return True

    @staticmethod
    def waiting(row, origin) -> bool:
        return (row['origin'] == origin and not row.get('target')
                and (row['state'] == 'queued' or Continuation._pending_credentials(row)))

    def has_limit_origin(self, origin) -> bool:
        return any(self.waiting(r, origin) for r in self.rows())

    def has_model_failure(self, origin) -> bool:
        return any(self.waiting(r, origin) and r['failure_kind'] == 'model_not_supported' for r in self.rows())

    def update_wait(self, origin, **changes):
        with self.store.transaction() as data:
            for row in data['work'].values():
                if self.waiting(row, origin):
                    stamp(row, **changes)

    def set_limit_enabled(self, origin, enabled):
        self.update_wait(origin, paused=not enabled, wake_at=0)

    def set_auto_enabled(self, enabled, excluded=()):
        for origin in {r['origin'] for r in self.rows()}:
            self.set_limit_enabled(origin, enabled and origin not in excluded)

    def discard_origin(self, origin):
        self.update_wait(origin, state='blocked', reason=None, note='原账号已变化')

    def cancel_active(self):
        with self.store.transaction() as data:
            for row in data['work'].values():
                if row['state'] == 'blocked' and (row.get('review_operation') or (
                        not row.get('reason') and row.get('note') == NOTES['source_changed']
                        and row.get('refreshed') is True)):
                    stamp(row, review_operation=None, queue_watch=None, reason='user_stop', note='已关闭接续')
                elif row['state'] == 'blocked' and row.get('queue_watch'):
                    stamp(row, queue_watch=None, reason=None, note='已关闭接续')
                elif row['state'] == 'queued' and row.get('target'):
                    stamp(row, state='blocked', note='已关闭接续')

    # ---- auto-relay polling ---------------------------------------------

    def relay_due(self):
        svc = self.service
        # Do not inspect the intermediate account between installation and committed().
        if not svc.desktop_gate.acquire(blocking=False):
            return
        try:
            origin = svc.accounts.current()
            events = self._due_sources(origin)
        finally:
            svc.desktop_gate.release()
        if events:
            self._relay(origin, events)

    def _due_sources(self, origin):
        events = []
        for row in self.rows():
            if self.waiting(row, row['origin']) and origin != row['origin']:
                self._change(row, state='blocked', reason=None, note='原账号已变化')
                continue
            if not self.waiting(row, origin) or row.get('paused') or row['wake_at'] > time.time():
                continue
            if _expired(row):
                self._change(row, state='blocked', retry_source=True)
                continue
            if self._pending_credentials(row):
                if self._pending_limit_trigger(row, origin, allow_reset=True):
                    events.append(row)
                continue
            try:
                with LOCK:
                    switches = self.store.data['switches']
                    last = switches[-1] if switches else {}
                revision = row['revision']
                self._check_source(row, last)
                if row.get('crossed'):
                    with self.store.transaction() as data:
                        live = data['work'][row['thread_id']]
                        if live['revision'] == revision:
                            data['work'][row['thread_id']] = row
                    continue
                events.append(row)
            except Exception as error:
                reason = self._diagnose(error, row.get('route'), 'due_sources')
                if (isinstance(error, orca.SourceCredentialsPending)
                        and row.get('route') == 'orca' and row['failure_kind'] == 'usage_limit'
                        and self._after_origin_commit(row, last)):
                    changes = dict(orca_role=error.role, reason=orca.STALE[1], note='待切号 · 等待核验 Orca 凭据')
                    if is_native_role(error.role):
                        changes.update(DELEGATED, note='等待 Orca 原生接续')
                    self._change(row, **changes)
                    continue
                if retry := _recheck(row, error):
                    self._change(row, reason=reason, note=explain(error, reason), **retry)
                    continue
                if (row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                        and (reason == 'orca_unavailable' or isinstance(error, orca.Excluded)
                             and error.args[0] in RECHECK)):
                    self._change(
                        row, state='blocked', reason=reason,
                        note=explain(error, reason), retry_source=True,
                    )
                    continue
                self.retire_events([row], origin, reason)
        return events

    def _relay(self, origin, events):
        svc = self.service
        result = svc.auto_relay_on_usage_limit(origin, events)
        reason = result.get('reason')
        if result.get('accepted') or reason == 'busy':
            return
        changes = {}
        delay = 5
        reset_checks = {event['thread_id'] for event in events if not event.get('refreshed')
                        and self._pending_credentials(event) and self._account_reset_due(event, time.time())}
        refreshed = False
        if reason == 'confirm_quota' or (reason == 'quota_available' and reset_checks):
            refreshed = bool(svc.refresh(origin, background=True).get('accepted'))
            delay = 15 if refreshed else 5
        elif reason == 'no_candidate':
            if not all(e.get('refreshed') for e in events):
                changes['refreshed'] = bool(svc.refresh(background=True).get('accepted'))
            else:
                reset = svc._next_relay_reset_at(
                    svc.get_data()['accounts'],
                    self.settings()['auto_relay_excluded'],
                )
                changes.update(refreshed=not reset, scheduled_at=reset)
                delay = max(2, reset - time.time() + 2) if reset else self.settings()['poll_minutes'] * 60
        elif reason in ('disabled', 'excluded'):
            changes['paused'] = True
        elif reason in ('quota_available', 'source_rejected'):
            delay = 60
        with self.store.transaction() as data:
            for event in events:
                row = data['work'].get(event['thread_id'])
                if (row and self.waiting(row, origin) and row['revision'] == event.get('revision')
                        and row['wake_at'] == event.get('wake_at')):
                    row_changes = {**changes, 'refreshed': True} if refreshed and row['thread_id'] in reset_checks else changes
                    stamp(row, wake_at=time.time() + delay, **row_changes)

    # ---- inspection, reservation, dispatch, observation -----------------

    def _limit_switch(self, item):
        with LOCK:
            switches = self.store.data['switches']
            last = switches[-1] if switches else {}
            if item['source'] == 'reset':
                if item.get('reset_operation') != last.get('operation_id'):
                    raise Blocked('未确认原账号')
                raise orca.Excluded('orca_reset_pending')
            if (item['source'] not in SWITCHES or item['origin'] == item['target']
                    or item['origin_auth_sha'] == item['target_auth_sha'] or not last.get('enabled') or any(
                        not last.get(k) or last[k] != item.get(k) for k in (
                            'operation_id', 'origin', 'target', 'origin_auth_sha', 'target_auth_sha',
                            'commit_fence', 'source'))):
                raise Blocked('未确认切换记录')
            if item.get('missed_operation'):
                index = self._missed_index(item, switches)
                if index is None or switches[index]['operation_id'] != item['missed_operation']:
                    raise Blocked('未确认原切换记录')
                first = switches[index]
                item['prior_commit_fence'] = switches[index - 1]['commit_fence'] if index else 0
                item['owner_before'] = first['commit_fence']
            elif len(switches) > 1:
                item['prior_commit_fence'] = switches[-2]['commit_fence']
        try:
            auth_mtime = self.paths.auth.stat().st_mtime_ns // 1000000
        except OSError:
            raise Blocked('未确认目标凭据') from None
        if type(last.get('commit_fence')) is not int or auth_mtime != last['commit_fence']:
            if item.get('route') == 'orca':
                raise orca.Excluded(orca.STALE[1])
            raise Blocked('目标凭据已重写')
        if (item.get('missed_operation') and item['route'] == 'orca'
                and not self._prove_old_process(
                    item, first, switches[:index + 1], latest_commit=last.get('commit_fence')
                )):
            raise Blocked('未确认旧进程归属')
        return True

    def inspect(self, row):
        svc = self.service
        home = self.paths.home
        if svc.desktop_transitioning():
            raise TransitionPending('账号操作进行中')
        if (self.stop.is_set() or self.store.blocked or self.store.consumed(row)
                or not row.get('target_auth_sha') or not row.get('target') or svc.accounts.current() != row['target']
                or not self.settings()['task_continuation']):
            raise Blocked('账号或接续设置已变化')
        if svc.external_takeover():
            raise Blocked('由外部工具管理')
        channel, info = self._current(row)
        message = self.settings()['resume_message']
        if not cli.valid_message(message) or message.startswith(('-', '/')):
            raise Blocked('请检查接续消息')
        item = dict(
            row,
            thread_id=row['history_id'],
            settings_file=str(self.paths.data / 'state.json'),
            context_excluded_threads=[r['thread_id'] for r in self.rows()],
        )
        if continuation_guard(home, item)[0] != row['target_auth_sha']:
            raise Blocked('未确认目标身份')
        if row['failure_kind'] == 'model_not_supported':
            target = next((a for a in svc.state.get('cache')['accounts'] if a['email'] == row['target']), None)
            if not target or not svc.model_relay.available(target, [row['rejected_model']]):
                raise Blocked('当前账号不支持该模型')
        if row.get('missed_operation') and _invalid_detection(row):
            raise orca.Excluded('review_expired')
        if channel != 'orca' and (row.get('missed_operation') or (
                row['failure_kind'] == 'usage_limit' and row.get('operation_id')
                and row.get('source') in REVIEW_SOURCES)):
            # Returning to the same credential cannot revive a stale operation.
            self._limit_switch(item)
        if channel == 'orca':
            limited = row['failure_kind'] == 'usage_limit'
            chain = row.get('chain', [])
            if limited and (len(chain) >= 3 or chain[-2:] == ['usage_limit', 'usage_limit']):
                raise Blocked('已达接力次数上限')
            evict = self._limit_switch(item) if limited else False
            if (row.get('missed_operation') and is_native_role(row.get('orca_role'))
                    and (row['state'] == 'delegated' or row.get('queue_watch'))):
                action = orca.review_managed(home, item)
            else:
                action = orca.inspect(home, item, evict=evict)
            if row.get('missed_operation') and action[1].role != row.get('orca_role'):
                raise SourceChanged('任务角色已变化')
            if row.get('crossed') and not action[1].expect_evict:
                raise Blocked('未确认旧进程归属')
        elif channel == 'desktop':
            action = desktop.inspect(self.paths, item, self.stop, self.log)
        else:
            action = cli.inspect(home, info, item['thread_id'], message)
        if row.get('missed_operation') and _invalid_detection(row):
            raise orca.Excluded('review_expired')
        if (self._current(row)[0] != channel or fingerprint(self.paths.auth) != row['target_auth_sha']
                or self.stop.is_set() or self.settings()['resume_message'] != message
                or not self.settings()['task_continuation']):
            raise Blocked('发送条件已变化')
        return channel, item, action, message

    def _change(self, row, **changes) -> bool:
        with self.store.transaction() as data:
            live = data['work'].get(row['thread_id'])
            if live and live['revision'] == row['revision']:
                stamp(live, **changes)
                return True
        return False

    def _retry_probe(self, row, until):
        if row.get('target'):
            return self.inspect(dict(row, retry_until=until))
        settings = self.settings()
        if (not row.get('retry_source') or row.get('route') != 'orca' or row.get('unresolved')
                or row.get('failure_kind') != 'usage_limit' or self.store.blocked or self.stop.is_set()
                or not settings['task_continuation'] or not settings['auto_relay']
                or row['origin'] in settings['auto_relay_excluded']
                or self.service.accounts.current() != row['origin'] or self.service.external_takeover()):
            raise Blocked('接力来源已变化')
        self._source(row)

    def retry_task(self, revision, thread, confirm=False):
        with self.service.desktop_gate:
            with LOCK:
                self.retry_cache.pop(revision, None)
                row = self.store.data['work'].get(thread, {}).copy()
            if row.get('revision') == revision and revision and not row.get('hidden'):
                if confirm is True and row.get('unresolved'):
                    with self.store.transaction() as data:
                        live = data['work'][thread]
                        if live['revision'] == revision and self.store.append(live, ack=True):
                            stamp(
                                live,
                                state='blocked',
                                note='已人工核对未发送',
                                unresolved=False,
                                receipt=None,
                                manual=True,
                            )
                            self.log.info('continuation manual_ack claim=%s', live['claim'])
                            return {'ok': True}
                if row['state'] == 'blocked' and not confirm and not _legacy_native(row):
                    retry_until = time.time() + 30
                    try:
                        self._retry_probe(row, retry_until)
                    except Exception:
                        pass
                    else:
                        if not row.get('target'):
                            # Retry only the source. Only committed() may assign a new target.
                            return {'ok': self._change(
                                row,
                                state='queued',
                                note='等待可用账号',
                                wake_at=0,
                                retry_source=False,
                                recheck_until=retry_until,
                            )}
                        if self._change(
                            row,
                            state='queued',
                            note='等待接续',
                            wake_at=0,
                            retry_until=retry_until,
                            recheck_until=retry_until,
                        ):
                            self.wake.set()
                            return {'ok': True}
        return {'ok': False, 'error': '接续条件已变化，请刷新记录'}

    def dispatch(self, row, *, background_cli=False):
        home = self.paths.home
        gate = self.service.desktop_gate
        gate.acquire()
        gate_held = True
        try:
            if _expired(row):
                self._change(row, state='blocked', **self._direct_review(row))
                return
            try:
                channel, item, action, message = self.inspect(row)
            except TransitionPending:
                return
            except Exception as exc:
                reason = self._diagnose(exc, row.get('route'), 'dispatch.inspect')
                note = explain(exc, reason)
                if reason in ('orca_sleeping', 'orca_reset_pending') and (review := self._direct_review(row)):
                    self._change(row, state='blocked', reason=reason, note=note, **review)
                    return
                if isinstance(exc, orca.QueuePending) and self._direct_review(row):
                    self._change(row, state='blocked', reason=reason, note=note, queue_watch=exc.scope)
                    return
                if isinstance(exc, orca.Excluded) and exc.args[0] == 'orca_cancelled':
                    self._change(row, state='blocked', reason=reason, note=note, require_cancel=True)
                    return
                if (isinstance(exc, orca.Excluded) and exc.args[0] == 'owned_by_orca_native'
                        and row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                        and row.get('target')):
                    # Managed workers stay with Orca: never race the native timer.
                    self._change(row, orca_role='structworker', **DELEGATED)
                    return
                if retry := _recheck(row, exc):
                    self._change(row, reason=reason, note=note, **retry)
                    return
                if not self.service.desktop_transitioning():
                    review = self._direct_review(row) if reason in REVIEW_RETRY else {}
                    self._change(row, state='blocked', reason=reason, note=note, **review)
                return
            # Reserve send authority in the append-only ledger before invoking any adapter.
            with self.store.transaction() as data:
                live = data['work'].get(row['thread_id'])
                if (not live or live['revision'] != row['revision'] or live.get('hidden')
                        or live['state'] != 'queued' or self.service.desktop_transitioning()):
                    return
                if item.get('cut_key'):
                    live.update(cut_key=item['cut_key'], native_plan=item['native_plan'], orca_role=action[1].role)
                if not self.store.append(live):
                    stamp(live, state='blocked', note='该回合已有发送记录')
                    return
                stamp(
                    live,
                    state='sending',
                    reason=None,
                    channel=channel,
                    occupied_at=time.time(),
                    chain=live['chain'] + [live['failure_kind']],
                    note='正在发送',
                )
                row = live.copy()
            if channel == 'orca':
                limited = row['failure_kind'] == 'usage_limit'
                try:
                    if limited:
                        self._limit_switch(item)
                    with LOCK:
                        live = self.store.data['work'].get(row['thread_id'])
                        if (not live or live['revision'] != row['revision'] or live['state'] != 'sending'
                                or live.get('claim') != row['claim'] or self.store.blocked):
                            raise Blocked('发送条件已变化')
                    if (self._current(row)[0] != channel or self.stop.is_set()
                            or not self.settings()['task_continuation'] or self.settings()['resume_message'] != message
                            or self.service.accounts.current() != row['target']
                            or continuation_guard(home, item)[0] != row['target_auth_sha']):
                        raise Blocked('发送条件已变化')
                    if limited:
                        orca.recheck_limit(home, item, *action)
                    else:
                        orca.recheck(home, item, *action)
                    facts = credential_facts(self.paths.auth)
                    if (self.service.accounts.current() != row['target'] or self.stop.is_set()
                            or not facts or facts['digest'] != row['target_auth_sha']):
                        raise Blocked('发送条件已变化')
                    fence = row.get('commit_fence')
                    if limited or fence is not None:
                        with LOCK:
                            switches = self.store.data['switches']
                            last_fence = switches[-1].get('commit_fence') if switches else None
                        if (type(fence) is not int or (limited and last_fence != fence)
                                or facts['mtime_ns'] // 1000000 != fence):
                            raise orca.Excluded(orca.STALE[1])
                except Exception as exc:
                    reason = self._diagnose(exc, channel, 'dispatch.recheck')
                    # No send was invoked. Never release a claim on a CLI send error.
                    with self.store.transaction() as data:
                        live = data['work'][row['thread_id']]
                        if live['revision'] == row['revision'] and self.store.append(live, aborted=True, reason=reason):
                            if isinstance(exc, orca.Excluded) and exc.args == ('orca_cancelled',):
                                live['require_cancel'] = True
                            retry = _recheck(live, exc)
                            if isinstance(exc, orca.QueuePending) and self._direct_review(dict(live, claim=None)):
                                # The aborted reservation is durable. Observe only.
                                live['queue_watch'] = exc.scope
                            stamp(
                                live,
                                state='queued' if retry else 'blocked',
                                reason=reason,
                                note=explain(exc, reason),
                                chain=live['chain'][:-1],
                                retry_until=0,
                                claim=None,
                                **retry,
                            )
                    return
            state, note = 'failed', '发送结果待核实'
            request = reason = None
            try:
                if channel == 'orca':
                    item['receipt'] = orca.send_once(*action, message)
                elif channel == 'desktop':
                    state, note = desktop.send_once(home, item, action, self.stop, self.log)
                else:
                    target_auth = row.get('target_auth_sha')
                    if not target_auth or fingerprint(self.paths.auth) != target_auth:
                        raise Blocked('发送条件已变化')

                    def release_after_spawn():
                        nonlocal gate_held
                        if gate_held:
                            gate.release()
                            gate_held = False

                    with cli.spawn_window(after_spawn=release_after_spawn, expected_auth=target_auth):
                        state, note = cli.send_once(home, action)
            except Exception as error:
                reason = self._diagnose(error, channel, 'dispatch.send')
                if reason == 'orca_unconfirmed':
                    note = NOTES[reason]
                request = getattr(error, 'request_id', None) if isinstance(error, orca.ScopeUnavailable) else None
        finally:
            if gate_held:
                gate.release()
        # Replay is only a lookup on the same caller/host, outside the switch gate.
        if request and channel == 'orca' and not action[1].expect_evict and not self.stop.is_set():
            try:
                item['receipt'] = orca.send_once(*action, message, request=request)
            except Exception as error:
                self._diagnose(error, channel, 'dispatch.receipt')
        receipt = item.get('receipt')
        if receipt:
            state, note = 'sent', '排队中' if receipt.get('queued') else '已受理，等待启动'
        with self.store.transaction() as data:
            live = data['work'].get(row['thread_id'])
            # Only the same outstanding claim can accept this late receipt.
            if live and live.get('claim') == row['claim'] and (
                    live['revision'] == row['revision'] or live.get('unresolved') and not live.get('receipt')):
                stamp(
                    live,
                    state=state,
                    note=note,
                    reason=None if receipt else reason,
                    receipt=receipt,
                    request_id=request,
                    unresolved=not receipt and state != 'done',
                )

    def observe(self, row):
        receipt = row['receipt']
        home = self.paths.home
        if fingerprint(self.paths.auth) == row['target_auth_sha']:
            adapter = orca if row['channel'] == 'orca' else desktop
            try:
                outcome = adapter.observe(home, dict(row, thread_id=row['history_id']), receipt)
            except Exception as error:
                self._diagnose(error, row['channel'], 'observe')
                outcome = None
            if outcome and fingerprint(self.paths.auth) == row['target_auth_sha']:
                state, note, turn = outcome
                self._change(
                    row,
                    state=state,
                    linked=turn,
                    unresolved=not turn,
                    note=NOTES.get(note, '接续后失败' if turn and state == 'failed' else note),
                )
                if turn and state == 'failed':
                    self.follow_up(row, turn)
                return
        if time.time() - row['occupied_at'] >= (7200 if receipt.get('queued') else 120):
            self._change(row, state='failed', note='观察超时，请核对原任务', unresolved=True)
        elif time.time() - row['occupied_at'] > 15:
            self._change(row, next_check=time.time() + 30)

    def follow_up(self, row, turn):
        current = _latest_turn(self.paths.home, row['history_id'])
        if current and current['turn_id'] == turn and current['status'] == 'failed':
            cause = classify(self.paths.home, row['history_id'], current)
            if cause:
                self.service._record_usage_limit_events([dict(
                    thread_id=row['history_id'],
                    turn_id=turn,
                    started_at=current['started_at'],
                    completed_at=current['completed_at'],
                    **cause,
                )])

    def _dispatch_cli_async(self, row):
        done = threading.Event()
        error = [None]
        with LOCK:
            if row['thread_id'] in self.inflight:
                return None
            self.inflight[row['thread_id']] = (row['revision'], done, error)

        def run():
            try:
                self.dispatch(row, background_cli=True)
            except BaseException as failure:
                error[0] = failure
                self.log.warning('continuation cli dispatch error type=%s', type(failure).__name__)
            finally:
                with LOCK:
                    current = self.inflight.get(row['thread_id'])
                    if current and current[1] is done:
                        self.inflight.pop(row['thread_id'], None)
                done.set()
                self.wake.set()

        threading.Thread(target=run, name='nx-cli-continuation', daemon=True).start()
        return done, error

    # ---- missed-switch direct review & queue watch ----------------------

    @staticmethod
    def _missed_index(row, switches):
        # Keep the original identity separate from the final switch's origin.
        origin, digest, blocked = row['missed_origin']
        pending = row.get('review_operation')
        # A pending operation has an exact persisted anchor. Legacy rows have
        # only identity and chronology, so require a unique matching interval.
        indices = [
            i for i, fact in enumerate(switches)
            if (fact.get('operation_id') == pending if pending else
                fact.get('origin') == origin and fact.get('origin_auth_sha') == digest
                and i + 1 < len(switches) and Continuation._strictly_after(blocked, fact.get('switch_at'))
                and Continuation._strictly_after(switches[i + 1].get('switch_at'), blocked))
        ]
        if len(indices) != 1:
            return None
        index, = indices
        first = switches[index]
        if first.get('origin') != origin or first.get('origin_auth_sha') != digest:
            return None
        start, end, detected, began, at = (
            row.get('started_at'),
            row.get('completed_at'),
            row.get('detected_at'),
            first.get('switch_started_at'),
            first.get('switch_at'),
        )
        if not all(number(t) for t in (start, end, detected, began, at, blocked)):
            return None
        if not (0 < start <= end <= detected < began < at + .001 and at < blocked):
            return None
        if index + 1 < len(switches) and not Continuation._strictly_after(switches[index + 1].get('switch_at'), blocked):
            return None
        accounts, operations, hashes = {origin}, set(), {digest}
        previous = None
        for fact in switches[index:]:
            sources = REVIEW_SOURCES if pending or previous else ('auto-limit',)
            if (fact.get('source') not in sources
                    or fact.get('enabled') is not True or fact.get('balance') is not False
                    or not all(isinstance(fact.get(k), str) and fact[k] for k in (
                        'operation_id', 'origin', 'target', 'origin_auth_sha', 'target_auth_sha',
                        'expected_account_key'))
                    or fact['operation_id'] in operations or fact['target'] in accounts
                    or fact['target_auth_sha'] in hashes
                    or type(fact.get('commit_fence')) is not int
                    or fact.get('switch_at') != fact['commit_fence'] / 1000):
                return None
            if previous and 'switch_started_at' in fact:
                began = fact['switch_started_at']
                if not number(began) or not previous['switch_at'] < began < fact['switch_at'] + .001:
                    return None
            if previous and (previous['target'] != fact['origin']
                             or previous['target_auth_sha'] != fact['origin_auth_sha']
                             or previous['commit_fence'] >= fact['commit_fence']):
                return None
            accounts.add(fact['target'])
            operations.add(fact['operation_id'])
            hashes.add(fact['target_auth_sha'])
            previous = fact
        return index

    def _review_missed(self):
        with LOCK:
            switches = tuple(self.store.data['switches'])
        if (not switches or not switches[-1].get('operation_id') or switches[-1].get('source') not in REVIEW_SOURCES
                or self.service.desktop_transitioning() or self.stop.is_set() or self.store.blocked
                or not self.settings()['task_continuation']):
            return
        last = switches[-1]
        rows = self.rows()
        active = {(last.get('operation_id'), r['revision']) for r in rows}
        self.review_attempts = {k: v for k, v in self.review_attempts.items() if k in active}
        # Prevent sleeping rows from starving later eligible rows.
        if self.review_attempts:
            rows.sort(key=lambda r: self.review_attempts.get((last.get('operation_id'), r['revision']), (0, 0))[1])
        for row in rows:
            # Only an explicit pre-send deferral can re-open a reviewed row.
            if row.get('queue_watch') or row.get('require_cancel'):
                continue
            pending = row.get('review_operation')
            resumed = row.get('missed_operation')
            if resumed and not (pending == resumed and row.get('review_direct') and row.get('missed_origin')):
                continue
            if pending:
                if (row.get('reason') not in REVIEW_RETRY or not number(row.get('review_after'))
                        or time.time() < row['review_after']):
                    continue
            elif (row.get('note') != NOTES['source_changed'] or row.get('reason')
                  or row.get('refreshed') is not True):
                continue
            if (row['state'] != 'blocked' or row.get('paused') or row.get('claim')
                    or row.get('target') and not (pending and row.get('review_direct')
                                                  and (resumed or row.get('operation_id') == pending))
                    or row.get('unresolved') or row.get('linked')
                    or row.get('failure_kind') != 'usage_limit'
                    or not ((pending and row.get('route') in ('cli', 'desktop')) or
                            (row.get('route') == 'orca' and (
                                is_native_role(row.get('orca_role')) or is_nx_orca_role(row.get('orca_role')))))
                    or row.get('hidden') or self.store.consumed(row)):
                continue
            revision = row['revision']
            key = (last.get('operation_id'), revision)
            delay, due = self.review_attempts.get(key, (3, 0))
            if time.monotonic() < due:
                continue
            original = row.copy()
            if _invalid_detection(row):
                self._change(original, reason='review_expired', note=NOTES['review_expired'], review_operation=None)
                continue
            if not resumed:
                row['missed_origin'] = [row['origin'], row['origin_auth_sha'], row.get('updated_at')]
            index = self._missed_index(row, switches)
            if index is None:
                # No owner can be inferred. Re-evaluate only on a new commit or at low frequency.
                self.review_attempts[key] = (60, time.monotonic() + 60)
                continue
            if not self.service.desktop_gate.acquire(blocking=False):
                return
            try:
                self._review_one(original, row, switches, index, key, delay)
            finally:
                self.service.desktop_gate.release()
            return  # At most one expensive adapter check per tick.

    def _review_one(self, original, row, switches, index, key, delay):
        last = switches[-1]
        row.pop('review_direct', None)
        row.update(missed_operation=switches[index]['operation_id'], crossed=row['route'] == 'orca')
        # A fresh binding must independently confirm an awake workspace.
        row['orca_asleep'] = False
        self._ready_account(row, last)
        try:
            self.inspect(row)
        except TransitionPending:
            return
        except Exception as exc:
            reason = self._diagnose(exc, row['route'], 'review_missed')
            reason = _source_reason(exc, row['route'], reason)
            if reason in REVIEW_RETRY:
                self.review_attempts[key] = (min(60, delay * 2), time.monotonic() + delay)
                return
            if isinstance(exc, orca.QueuePending):
                # Even if the card is later removed, only the read-only reviewer may follow it.
                stamp(row, state='blocked', reason=reason, note=NOTES[reason], queue_watch=exc.scope)
            else:
                self._change(original, review_operation=None, reason=reason, note=explain(exc, reason))
                return
        with self.store.transaction() as data:
            live = data['work'].get(row['thread_id'])
            if (live and not live.get('hidden') and not live.get('claim') and not live.get('unresolved')
                    and live['revision'] == original['revision'] and not self.store.consumed(live)
                    and data['switches'] and data['switches'][-1] == last):
                if 'seen' in live:
                    row['seen'] = live['seen']
                data['work'][row['thread_id']] = row

    def _review_queue(self, rows):
        # Opt in only at the original dispatch, never by matching historical notes.
        # Poll one due session per tick without delaying sends or holding the switch
        # gate during the metadata query. No ledger claim or automatic retry here.
        if self.stop.is_set() or self.store.blocked:
            return
        with LOCK:
            switches = self.store.data['switches']
            latest = switches[-1].get('operation_id') if switches else None
        now = time.monotonic()
        due = {}
        for row in rows:
            if (row['state'] == 'blocked' and row.get('queue_watch') and not row.get('hidden')
                    and row.get('reason') in REVIEW_RETRY | {'orca_queue_pending'}
                    and latest and row.get('operation_id') == latest
                    and not row.get('claim') and not row.get('unresolved') and not self.store.consumed(row)):
                due[row['revision']] = self.queue_due.get(row['revision'], (now, 5))
        self.queue_due = due
        if not due or not self.settings()['task_continuation']:
            return
        revision = min(due, key=due.get)
        when, delay = due[revision]
        if now < when:
            return
        row = next(r for r in rows if r['revision'] == revision)
        due[revision] = now + delay, min(60, delay * 2)
        try:
            if orca.queue_pending(row['queue_watch']):
                return
        except (OSError, orca.sqlite3.Error, orca.ScopeUnavailable):
            return
        if not self.service.desktop_gate.acquire(blocking=False):
            return
        changed = False
        try:
            with LOCK:
                live = self.store.data['work'].get(row['thread_id'])
                if (not live or live['revision'] != revision or live.get('hidden') or live.get('claim')
                        or self.store.consumed(live)):
                    return
            if self.service.desktop_transitioning():
                return
            try:
                channel, _, action, _ = self.inspect(row)
                binding = action[1]
                if (channel != 'orca' or binding.role != row.get('orca_role')
                        or [binding.session, binding.epoch, binding.runtime] != row['queue_watch']):
                    raise Blocked('未确认原会话归属')
            except TransitionPending:
                return
            except Exception as exc:
                reason = self._diagnose(exc, 'orca', 'review_queue')
                if reason in ('orca_queue_pending', 'orca_unavailable'):
                    return
                if reason in REVIEW_RETRY:
                    # Keep the same read-only watch while another blocker clears.
                    if reason != row.get('reason'):
                        self._change(row, reason=reason, note=explain(exc, reason))
                    return
                changed = self._change(row, reason=reason, note=explain(exc, reason), queue_watch=None)
            else:
                # Withdrawal, dispatch, and disappearance never authorize a send.
                result = DELEGATED if is_native_role(row.get('orca_role')) else dict(
                    reason='orca_queue_review', note=NOTES['orca_queue_review'],
                )
                changed = self._change(row, **result, queue_watch=None, review_operation=None)
        finally:
            self.service.desktop_gate.release()
        if changed:
            self.service.notify()

    # ---- worker loop & retry probes -------------------------------------

    def tick(self):
        self._review_missed()
        rows = self.rows()
        pending = []
        for row in rows:
            if row['state'] == 'sent':
                if time.time() < row.get('next_check', 0):
                    continue
                self.observe(row)
            elif row['state'] == 'sending':
                with LOCK:
                    active = row['thread_id'] in self.inflight
                if active:
                    continue
                self._change(row, state='failed', note='发送结果待核实', unresolved=True)
            elif row['state'] == 'queued' and row.get('target'):
                if row.get('hidden') or self.service.desktop_transitioning() or row.get('wake_at', 0) > time.time():
                    continue
                if row.get('route') == 'cli':
                    event = self._dispatch_cli_async(row)
                    if event is not None:
                        pending.append(event)
                else:
                    self.dispatch(row)
            else:
                continue
            self.service.notify()
        if pending:
            deadline = time.monotonic() + 0.25
            for done, _ in pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                done.wait(remaining)
            for done, error in pending:
                if done.is_set() and error[0] is not None:
                    failure, error[0] = error[0], None
                    raise failure
        self._probe_retry()
        self._review_queue(rows)

    def _probe_retry(self):
        # One requested probe per worker tick, after queued sends.
        with LOCK:
            if not self.retry_pending:
                return
            revision = next(iter(self.retry_pending))
            thread = self.retry_pending[revision]
        with self.service.desktop_gate:
            with LOCK:
                self.retry_pending.pop(revision, None)
                row = self.store.data['work'].get(thread, {}).copy()
            if row.get('revision') != revision or row['state'] != 'blocked':
                return
            try:
                self._retry_probe(row, time.time() + 30)
                ready = True
            except Exception:
                ready = False
            with LOCK:
                now = time.monotonic()
                self.retry_cache = {k: v for k, v in self.retry_cache.items() if v[0] > now}
                self.retry_cache[revision] = (now + 10, ready)

    def _retry_ready(self, row) -> bool:
        if row.get('queue_watch'):
            return False
        revision = row['revision']
        with LOCK:
            if self.store.data['work'].get(row['thread_id'], {}).get('revision') != revision:
                return False
            if row.get('route') != 'cli':
                expiry, ready = self.retry_cache.get(revision, (0, False))
                if expiry <= time.monotonic():
                    if revision not in self.retry_pending:
                        self.retry_pending[revision] = row['thread_id']
                        self.wake.set()
                    return False
                return (ready and not self.stop.is_set() and not self.service.desktop_transitioning()
                        and self.settings()['task_continuation']
                        and fingerprint(self.paths.auth) == (row['target_auth_sha'] if row.get('target')
                                                              else row['origin_auth_sha']))
        self.inspect(row)
        return True

    def start(self):
        if self.worker or self.store.blocked:
            return

        def run():
            while not self.stop.is_set():
                self.wake.wait(1)
                self.wake.clear()
                try:
                    self.tick()
                except Exception as error:
                    self.log.warning('continuation paused type=%s', type(error).__name__)

        self.worker = threading.Thread(target=run, daemon=True)
        self.worker.start()

    # ---- read-only projections & user controls --------------------------

    def _display(self, row, info):
        return display_item(row, info, retry_ready=self._retry_ready)

    def groups(self, details=False):
        with LOCK:
            rows = [r for r in self.rows() if not r.get('hidden')]
            switches = tuple(self.store.data['switches'])
            if details:
                rows += copy.deepcopy(self.store.data['history'])
        return build_groups(
            self.paths.home,
            rows,
            switches,
            details=details,
            retry_ready=self._retry_ready,
        )

    def details(self):
        return self.groups(True)

    def summary(self, unavailable_origin=None):
        return build_summary(self.groups(False), unavailable_origin=unavailable_origin)

    def mark_seen(self, key):
        with self.store.transaction() as data:
            for r in data['work'].values():
                if r.get('operation_id', r['revision']) == key:
                    r['seen'] = True
        return {'ok': True}

    def clear_history(self):
        with self.store.transaction() as data:
            data['history'].clear()
            for r in data['work'].values():
                if r['state'] not in ('sending', 'sent', 'queued') and not r.get('unresolved'):
                    stamp(r, hidden=True)
        return {'ok': True}
