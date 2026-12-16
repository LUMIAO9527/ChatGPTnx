"""Reconcile one canonical task at a time against current turn and account evidence."""
import copy
import threading
import time
import uuid

from .adapters import cli, desktop, orca
from .continuation_store import LOCK, Store, stamp
from .diagnostics import exception_location
from .quota_policy import number
from .storage import account_identity_key, credential_facts, fingerprint
from .task_metadata import task_metadata
from .turns import THREAD_ID, classify, continuation_guard, latest_turn, live_credential, route

NOTES = {
    'orca_no_binding': '未找到对应的 Orca 会话绑定',
    'orca_ambiguous_place': 'Orca 会话位置不唯一或不一致',
    'orca_account_home': 'Orca 凭据目录与系统账号不符',
    'orca_no_death_evidence': 'Orca 进程交接中，尚未确认原进程退出',
    'orca_launch_unknown': '未确认 Orca 进程启动时的账号',
    'orca_unconfirmed': 'Orca 发送结果待核实',
    'orca_state_pending': '等待 Orca 会话转为空闲',
    'orca_unavailable': '未能核实 Orca 状态，恢复后可重试',
    'orca_closed': '未在 Orca 中打开，请先打开该会话',
    'orca_submission_unverified': '未确认 Orca 原提交或结束状态',
    'orca_turn_not_latest': 'Orca 已有后续提交',
    'orca_new_input': 'Orca 已有后续输入',
    'orca_queue_pending': 'Orca 有待处理的队列消息',
    'orca_live_work': 'Orca 仍有工作未结束',
    'orca_end_pending': 'Orca 尚未确认回合结束',
    'orca_limit_unverified': '未确认同一 Orca 进程的限额记录',
    'orca_reset_pending': '额度重置时间未到，等待 Orca 接续',
    'orca_cancelled': '已取消 Orca 本条待续，可手动重试',
    'orca_native_unknown': '无法排除 Orca 已在接续，未重复发送',
    'orca_schema_drift': 'Orca 接口或数据结构不兼容',
    'orca_adapter_error': 'Orca 接续出错',
    'orca_credentials_unconfirmed': '未确认 Orca 进程使用的账号',
    'orca_cli_missing': '未找到 Orca CLI',
    'user_stop': '用户已停止任务',
    'model_unknown': '未确认被拒绝的模型',
    'model_no_candidate': '暂无可用的模型接力账号',
    'model_switch_limit': '任务已达模型接力次数上限',
    'model_switch_limit_global': '已达模型接力次数上限',
    'owned_by_orca_native': '由 Orca 管理',
    'external_managed': '由外部工具管理',
    'system_credential_shared': '系统凭据由其他工具管理',
    'resumed_turn_limit': '接续后额度不足',
    'model_not_supported': '接续后模型不可用',
    'desktop_bridge_unavailable': '桌面连接不可用',
}
SWITCHES = {'auto', 'auto-limit', 'manual', 'relay', 'recovery'}
RECHECK = {'orca_live_work', 'orca_end_pending', 'orca_state_pending', 'orca_no_death_evidence'}
NATIVE_ROLES = ('structworker', 'external_bot_thread')
DELEGATED = dict(state='delegated', reason='owned_by_orca_native', note='已换号，等待 Orca 原生自动继续')
ACTIVE = ('sending', 'sent', 'queued')


def _legacy_native(row):
    return (row['state'] == 'blocked' and row.get('orca_role') in NATIVE_ROLES
            and row.get('note') == '已换号，等待 Orca 原生接续')


def _code(value):
    return value if isinstance(value, str) and value in NOTES else 'unknown'


def _sqlite_busy(exc):
    if not isinstance(exc, orca.sqlite3.OperationalError):
        return False
    code = getattr(exc, 'sqlite_errorcode', None)
    if code is not None:
        return (code & 0xff) in (orca.sqlite3.SQLITE_BUSY, orca.sqlite3.SQLITE_LOCKED)
    return str(exc).lower() in ('database is locked', 'database table is locked',
                                'database schema is locked', 'database is busy')


def _reason(exc, channel=None):
    if isinstance(exc, orca.ScopeUnavailable) or _sqlite_busy(exc):
        return 'orca_unavailable'
    if isinstance(exc, orca.sqlite3.Error):
        detail = str(exc).lower()
        if 'no such' in detail or detail == 'malformed json':
            return 'orca_schema_drift'
    if channel == 'orca' and not isinstance(exc, (orca.Excluded, Blocked)):
        return 'orca_adapter_error'
    return _code(exc.args[0] if exc.args else None)


def _before(value, boundary):
    # Integer history timestamps describe [s, s+1). Keep subsecond evidence when available.
    return value < (int(boundary) if type(value) is int else boundary)


def _expired(row):
    return (row.get('reason') in RECHECK | {'orca_unavailable'}
            and time.time() > row.get('recheck_until', float('inf')))


def _recheck(row, exc):
    if row.get('failure_kind') == 'usage_limit' and (
            _sqlite_busy(exc) or isinstance(exc, orca.Excluded) and exc.args[0] in RECHECK):
        now = time.time()
        until = row.get('recheck_until', now + 30)
        if now + 3 <= until:
            return dict(wake_at=now + 3, recheck_until=until)
    return {}


def explain(exc, reason):
    if isinstance(exc, Blocked):
        return str(exc)
    if isinstance(exc, orca.Excluded):
        return NOTES.get(reason, '未确认 Orca 会话归属')
    return NOTES.get(reason, '未确认接续条件')


class Blocked(Exception):
    pass


class Continuation:
    def __init__(self, service):
        self.service = service
        self.paths, self.stop, self.log = service.paths, service.stop, service.log
        self.store = Store(self.paths.data)
        self.recovery_path = self.store.recovery_path
        self.wake = threading.Event()
        self.worker = None
        self.retry_pending = {}
        self.retry_cache = {}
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

    def committed(self, origin, target, source, before, expected, events, balance, *, switch_started_at=None):
        # The live credential is opened exactly once, and that open decides the
        # digest recorded, the account it names and its freshness: two reads can
        # describe two different files. `expected` is the target document's
        # content digest.
        try:
            wanted = credential_facts(self.paths.snapshot(target)) if target else None
        except ValueError:
            wanted = None
        facts, reason = live_credential(self.paths.home, wanted['account_key'] if wanted else None)
        auth = facts['digest'] if facts else None
        content = facts['content'] if facts else None
        if not before or not auth or not content or expected != content:
            self.log.info('switch_confirm_failed origin_auth=%s live_digest=%s target_content=%s guard=%s',
                          bool(before), bool(auth), bool(content) and expected == content, reason or 'ok')
            raise RuntimeError('切换后未确认目标凭据')
        identity = facts['account_key']
        # Freshness comes from the same handle as the digest and the identity.
        fence = facts['mtime_ns'] // 1000000
        models = [dict(thread_id=e['thread_id'], failure_kind=e['failure_kind']) for e in events or ()
                  if e.get('failure_kind') == 'model_not_supported']
        fact = dict(operation_id=uuid.uuid4().hex, origin=origin, target=target, source=source,
                    origin_auth_sha=before, target_auth_sha=auth, switch_at=fence / 1000,
                    commit_fence=fence, expected_account_key=identity, balance=balance, models=models,
                    enabled=self.settings()['task_continuation'])
        if switch_started_at is not None:
            fact['switch_started_at'] = switch_started_at
        # None denotes quota-only switching. An empty validated subset means
        # every trigger went stale and must be quarantined.
        quota_only = source == 'auto-limit' and events is None
        validated = {event['revision'] for event in events or ()} if source == 'auto-limit' else None
        with self.store.transaction() as data:
            data['switches'].append(fact)
            for row in data['work'].values() if not quota_only else ():
                if (row['state'] == 'queued' and not row.get('target') and row['origin'] == origin
                        and row['origin_auth_sha'] == before):
                    if validated is not None and row['revision'] not in validated:
                        stamp(row, state='blocked', note='任务来源已变化')
                        continue
                    self._ready_account(row, fact)
        self.wake.set()
        return fact['operation_id']

    def _ready_account(self, row, fact):
        if not fact['enabled'] or (fact['balance'] and not (
                row.get('route') == 'orca' and row['failure_kind'] == 'usage_limit')):
            stamp(row, state='blocked', note='未启用本次接续')
            return
        row.update({k: v for k, v in fact.items() if k not in ('models','balance','enabled')})
        if row.get('orca_role') in NATIVE_ROLES:
            stamp(row, **DELEGATED)
            return
        stamp(row, state='queued', note='等待接续', wake_at=row.get('wake_at', 0) if row.get('recheck_until') else 0)

    def recover_current(self, origin):
        with self.store.transaction() as data:
            for row in data['work'].values():
                if self.waiting(row, origin) and fingerprint(self.paths.auth) == row['origin_auth_sha']:
                    last = data['switches'][-1] if data['switches'] else {}
                    stamp(row, target=origin, source='reset', target_auth_sha=row['origin_auth_sha'],
                          reset_operation=last.get('operation_id'),
                          expected_account_key=account_identity_key(self.paths.auth, origin),
                          note='额度已恢复', wake_at=0)
        self.wake.set()
        return True

    def _current(self, row):
        home = self.paths.home
        thread = row.get('history_id', row['thread_id'])
        info = task_metadata(home, [thread])[thread]
        channel = route(home, info)
        if row.get('route') and row['route'] != channel:
            raise Blocked('任务所属客户端已变化')
        if not channel or info['canonical_id'] != row['thread_id']:
            raise Blocked('未确认任务来源')
        record = latest_turn(home, thread)
        if thread != row['thread_id']:
            canonical = latest_turn(home, row['thread_id'])
            if canonical and canonical['turn_id'] != row['turn_id']:
                raise Blocked('任务别名存在不同回合')
        if not record or record['turn_id'] != row['turn_id']:
            raise Blocked('未确认原回合仍为最新')
        with LOCK:
            switches = self.store.data['switches']
            last = switches[-1] if switches else {}
        cause = classify(home, thread, record, switch=last, channel=channel)
        if row.get('failure_kind') == 'interrupted' and any(
                not last.get(k) or last[k] != row.get(k)
                for k in ('operation_id', 'origin_auth_sha', 'target_auth_sha', 'switch_at')):
            raise Blocked('未确认中断原因')
        if not cause or any(row.get(k) != v for k, v in cause.items()):
            raise Blocked('回合状态已变化')
        return channel, info

    def _source(self, row):
        channel, _ = self._current(row)
        if not row['origin_auth_sha'] or self.store.consumed(row) or row['origin_auth_sha'] != fingerprint(self.paths.auth):
            raise Blocked('原凭据或发送权已变化')
        if channel == 'orca':
            item = dict(row, thread_id=row['history_id'])
            _, binding = orca.inspect(self.paths.home, item, source=True)
            row['orca_role'] = binding.role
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
                    and (row['started_at'] > last['switch_at'] or
                         type(row['started_at']) is int and not _before(row['started_at'], last['switch_at'])
                         and not _before(row['created_at'], last['switch_at']))):
                raise
            with LOCK:
                switches = self.store.data['switches']
                if len(switches) > 1:
                    row['prior_commit_fence'] = switches[-2]['commit_fence']
            self._ready_account(row, last)
            row['crossed'] = True

    def _diagnose(self, exc, channel, stage):
        reason = _reason(exc, channel)
        if not isinstance(exc, (orca.Excluded, orca.ScopeUnavailable, Blocked)):
            context = exception_location(exc)
            self.log.warning('continuation_error stage=%s reason=%s type=%s location=%s',
                             stage, reason, context['error_type'], context['location'])
        return reason

    def validate_sources(self, events):
        valid = []
        for event in events:
            with LOCK:
                live = self.store.data['work'].get(event.get('thread_id'))
                if (not live or live.get('paused') or not event.get('revision')
                        or live['revision'] != event['revision'] or not self.waiting(live, event['origin'])):
                    continue
                row = copy.deepcopy(live)
            try:
                self._source(row)
            except Exception as error:
                self._diagnose(error, row.get('route'), 'validate_sources')
                continue
            valid.append(row)
        return valid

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
                if previous.get('turn_id') == event['turn_id'] or self.store.consumed(dict(event,thread_id=thread)):
                    continue
                if previous.get('state') in ('sending','sent'):
                    self.wake.set()
                    continue
                if previous.get('unresolved'):
                    continue
                switches = self.store.data['switches']
                last = switches[-1] if switches else {}
            if event.get('failure_kind') == 'interrupted':
                record = latest_turn(home, raw)
                cause = classify(home, raw, record, switch=last, channel=route(home, info))
                if (cause.get('failure_kind') != 'interrupted' or record['turn_id'] != event['turn_id']
                        or origin != last['target'] or fingerprint(self.paths.auth) != last['target_auth_sha']):
                    continue
                event = dict(event, **cause)
            chain = previous.get('chain', []) if previous.get('linked') == event['turn_id'] else []
            now = time.time()
            row = dict(event, thread_id=thread, history_id=raw, route=route(home, info), origin=origin,
                       origin_auth_sha=fingerprint(self.paths.auth), chain=chain,
                       created_at=event.get('completed_at') or now, wake_at=0)
            stamp(row, state='queued', note='等待可用账号')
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
                same_second = (last and kind == 'usage_limit' and row['route'] == 'orca'
                               and type(start) is int and start == int(last['switch_at']))
                if (last and start <= last['switch_at'] and not same_second
                        and row['origin_auth_sha'] == last['target_auth_sha']):
                    if len(switches) > 1 and start <= switches[-2]['switch_at']:
                        raise Blocked('跨多次切换，未确认原账号')
                    if kind == 'interrupted' and row.get('operation') != last['operation_id']:
                        raise Blocked('未确认中断原因')
                    if kind != 'interrupted' and (route(home, info) != 'orca' or not start or
                            _before(row['created_at'], last['switch_at'])):
                        raise Blocked('未确认跨切换任务归属')
                    self._ready_account(row, last)
                    row['crossed'] = True
                elif kind == 'interrupted' or not origin or _before(start, active_since):
                    raise Blocked('未确认原账号')
                else:
                    self._check_source(row, last)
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
                if auto_enabled and (retry := _recheck(row, exc)):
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
    def waiting(row, origin):
        return row['state'] == 'queued' and row['origin'] == origin and not row.get('target')

    def has_limit_origin(self, origin):
        return any(self.waiting(r, origin) for r in self.rows())

    def has_model_failure(self, origin):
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
        self.update_wait(origin, state='blocked', note='原账号已变化')

    def cancel_active(self):
        with self.store.transaction() as data:
            for row in data['work'].values():
                if row['state'] == 'queued' and row.get('target'):
                    stamp(row, state='blocked', note='已关闭接续')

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
                self._change(row, state='blocked', note='原账号已变化')
                continue
            if not self.waiting(row, origin) or row.get('paused') or row['wake_at'] > time.time():
                continue
            if _expired(row):
                self._change(row, state='blocked', retry_source=True)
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
                if retry := _recheck(row, error):
                    self._change(row, reason=reason, note=explain(error, reason), **retry)
                    continue
                if (row.get('route') == 'orca' and row.get('failure_kind') == 'usage_limit'
                        and (reason == 'orca_unavailable' or isinstance(error, orca.Excluded)
                             and error.args[0] in RECHECK)):
                    self._change(row, state='blocked', reason=reason, note=explain(error, reason), retry_source=True)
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
        if reason == 'confirm_quota':
            delay = 15 if svc.refresh(origin, background=True).get('accepted') else 5
        elif reason == 'no_candidate':
            if not all(e.get('refreshed') for e in events):
                changes['refreshed'] = bool(svc.refresh(background=True).get('accepted'))
            else:
                reset = svc._next_relay_reset_at(svc.get_data()['accounts'], self.settings()['auto_relay_excluded'])
                changes.update(refreshed=not reset, scheduled_at=reset)
                delay = max(2, reset-time.time()+2) if reset else self.settings()['poll_minutes']*60
        elif reason in ('disabled', 'excluded'):
            changes['paused'] = True
        elif reason in ('quota_available', 'source_rejected'):
            delay = 60
        with self.store.transaction() as data:
            for event in events:
                row = data['work'].get(event['thread_id'])
                if (row and self.waiting(row, origin) and row['revision'] == event.get('revision')
                        and row['wake_at'] == event.get('wake_at')):
                    stamp(row, wake_at=time.time()+delay, **changes)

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
            if len(switches) > 1:
                item['prior_commit_fence'] = switches[-2]['commit_fence']
        return True

    def inspect(self, row):
        svc = self.service
        home = self.paths.home
        if (self.stop.is_set() or self.store.blocked or self.store.consumed(row)
                or not row.get('target_auth_sha') or not row.get('target') or svc.accounts.current() != row['target']
                or not self.settings()['task_continuation'] or svc.desktop_transitioning()):
            raise Blocked('账号或接续设置已变化')
        if svc.external_takeover():
            raise Blocked('由外部工具管理')
        channel, info = self._current(row)
        message = self.settings()['resume_message']
        if not cli.valid_message(message) or message.startswith(('-', '/')):
            raise Blocked('请检查接续消息')
        item = dict(row, thread_id=row['history_id'], settings_file=str(self.paths.data/'state.json'),
                    context_excluded_threads=[r['thread_id'] for r in self.rows()])
        if continuation_guard(home, item)[0] != row['target_auth_sha']:
            raise Blocked('未确认目标身份')
        if row['failure_kind'] == 'model_not_supported':
            target = next((a for a in svc.state.get('cache')['accounts'] if a['email'] == row['target']), None)
            if not target or not svc.model_relay.available(target, [row['rejected_model']]):
                raise Blocked('当前账号不支持该模型')
        if channel == 'orca':
            limited = row['failure_kind'] == 'usage_limit'
            chain = row.get('chain', [])
            if limited and (len(chain) >= 3 or chain[-2:] == ['usage_limit', 'usage_limit']):
                raise Blocked('已达接力次数上限')
            evict = self._limit_switch(item) if limited else False
            action = orca.inspect(home, item, evict=evict)
            if row.get('crossed') and not action[1].expect_evict:
                raise Blocked('未确认旧进程归属')
        elif channel == 'desktop':
            action = desktop.inspect(self.paths, item, self.stop, self.log)
        else:
            action = cli.inspect(home, info, item['thread_id'], message)
        if (self._current(row)[0] != channel or fingerprint(self.paths.auth) != row['target_auth_sha']
                or self.stop.is_set() or self.settings()['resume_message'] != message
                or not self.settings()['task_continuation']):
            raise Blocked('发送条件已变化')
        return channel, item, action, message

    def _change(self, row, **changes):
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
                            stamp(live, state='blocked', note='已人工核对未发送', unresolved=False,
                                  receipt=None, manual=True)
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
                            return {'ok': self._change(row, state='queued', note='等待可用账号',
                                                       wake_at=0, retry_source=False, recheck_until=retry_until)}
                        if self._change(row, state='queued', note='等待接续', wake_at=0, retry_until=retry_until,
                                        recheck_until=retry_until):
                            self.wake.set()
                            return {'ok': True}
        return {'ok': False, 'error': '接续条件已变化，请刷新记录'}

    def dispatch(self, row):
        home = self.paths.home
        with self.service.desktop_gate:
            if _expired(row):
                self._change(row, state='blocked')
                return
            try:
                channel, item, action, message = self.inspect(row)
            except Exception as exc:
                reason = self._diagnose(exc, row.get('route'), 'dispatch.inspect')
                note = explain(exc, reason)
                if isinstance(exc, orca.Excluded) and exc.args[0] == 'orca_cancelled':
                    self._change(row, state='blocked', reason=reason, note=note, require_cancel=True)
                    return
                if retry := _recheck(row, exc):
                    self._change(row, reason=reason, note=note, **retry)
                    return
                if not self.service.desktop_transitioning():
                    self._change(row, state='blocked', reason=reason, note=note)
                return
            with self.store.transaction() as data:
                live = data['work'][row['thread_id']]
                if live['revision'] != row['revision']:
                    return
                if item.get('cut_key'):
                    live.update(cut_key=item['cut_key'], native_plan=item['native_plan'], orca_role=action[1].role)
                if live['state'] != 'queued':
                    return
                if not self.store.append(live):
                    stamp(live, state='blocked', note='该回合已有发送记录')
                    return
                stamp(live, state='sending', reason=None, channel=channel, occupied_at=time.time(),
                      chain=live['chain'] + [live['failure_kind']], note='正在发送')
                row = live.copy()
            if channel == 'orca' and row['failure_kind'] == 'usage_limit':
                try:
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
                    orca.recheck_limit(home, item, *action)
                    if (self.service.accounts.current() != row['target'] or self.stop.is_set()
                            or fingerprint(self.paths.auth) != row['target_auth_sha']):
                        raise Blocked('发送条件已变化')
                except Exception as exc:
                    reason = self._diagnose(exc, channel, 'dispatch.recheck')
                    # No send was invoked. Never release a claim on a CLI send error.
                    with self.store.transaction() as data:
                        live = data['work'][row['thread_id']]
                        if live['revision'] == row['revision'] and self.store.append(live, aborted=True, reason=reason):
                            if isinstance(exc, orca.Excluded) and exc.args == ('orca_cancelled',):
                                live['require_cancel'] = True
                            retry = _recheck(live, exc)
                            stamp(live, state='queued' if retry else 'blocked', reason=reason, note=explain(exc, reason),
                                  chain=live['chain'][:-1], retry_until=0, claim=None, **retry)
                    return
            state, note = 'failed', '发送结果待核实'
            request = reason = None
            try:
                if channel == 'orca':
                    item['receipt'] = orca.send_once(*action, message)
                elif channel == 'desktop':
                    state, note = desktop.send_once(home, item, action, self.stop, self.log)
                else:
                    state, note = cli.send_once(home, action)
            except Exception as error:
                reason = self._diagnose(error, channel, 'dispatch.send')
                if reason == 'orca_unconfirmed':
                    note = NOTES[reason]
                request = getattr(error, 'request_id', None) if isinstance(error, orca.ScopeUnavailable) else None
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
            # A second instance can have reconciled 'sending' as unresolved.
            # Only the same outstanding claim can accept this late receipt.
            if live and live.get('claim') == row['claim'] and (
                    live['revision'] == row['revision'] or live.get('unresolved') and not live.get('receipt')):
                stamp(live, state=state, note=note, reason=None if receipt else reason, receipt=receipt, request_id=request, unresolved=not receipt)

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
                self._change(row, state=state, linked=turn, unresolved=not turn,
                             note=NOTES.get(note, '接续后失败' if turn and state == 'failed' else note))
                if turn and state == 'failed':
                    self.follow_up(row, turn)
                return
        if time.time() - row['occupied_at'] >= (7200 if receipt.get('queued') else 120):
            self._change(row, state='failed', note='观察超时，请核对原任务', unresolved=True)
        elif time.time() - row['occupied_at'] > 15:
            self._change(row, next_check=time.time()+30)

    def follow_up(self, row, turn):
        current = latest_turn(self.paths.home, row['history_id'])
        if current and current['turn_id'] == turn and current['status'] == 'failed':
            cause = classify(self.paths.home, row['history_id'], current)
            if cause:
                self.service._record_usage_limit_events([dict(thread_id=row['history_id'], turn_id=turn,
                    started_at=current['started_at'], completed_at=current['completed_at'], **cause)])

    def tick(self):
        for row in self.rows():
            if row['state'] == 'sent':
                if time.time() < row.get('next_check', 0):
                    continue
                self.observe(row)
            elif row['state'] == 'sending':
                self._change(row, state='failed', note='发送结果待核实', unresolved=True)
            elif row['state'] == 'queued' and row.get('target'):
                if self.service.desktop_transitioning() or row.get("wake_at", 0) > time.time():
                    continue
                self.dispatch(row)
            else:
                continue
            self.service.notify()
        self._probe_retry()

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
                self._retry_probe(row, time.time()+30)
                ready = True
            except Exception:
                ready = False
            with LOCK:
                now = time.monotonic()
                self.retry_cache = {k:v for k,v in self.retry_cache.items() if v[0] > now}
                self.retry_cache[revision] = (now + 10, ready)

    def _retry_ready(self, row):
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

    def _display(self, row, info):
        state = row['state']
        thread = row['thread_id']
        sub = info.get('kind') == 'subagent'
        target = info.get('parent_id') if sub else thread
        retry = None
        if state == 'blocked' and (row.get('target') or row.get('retry_source')) and not sub:
            try:
                if self._retry_ready(row):
                    retry = 'retry'
            except Exception:
                pass
        return dict(thread_id=thread, revision=row['revision'], state=state, reason=_code(row.get('reason')), note=row['note'],
                    title=info.get('title'), is_subagent=sub, parent_thread_id=info.get('parent_id'),
                    open_target=target, retry_action=retry, can_ack=bool(row.get('unresolved')),
                    remaining=max(0, 3-len(row.get('chain', []))))

    def groups(self, details=False):
        rows = [r for r in self.rows() if not r.get('hidden')]
        if details:
            with LOCK:
                rows += copy.deepcopy(self.store.data['history'])
        meta = task_metadata(self.paths.home, [r['thread_id'] for r in rows]) if details else {}
        groups = {}
        for r in sorted(rows, key=lambda r: r['updated_at'], reverse=True):
            if _legacy_native(r):
                r = dict(r, **DELEGATED)
            key = r.get('operation_id', r['revision'])
            group = groups.setdefault(key, dict(id=key, origin=r.get('origin'), target=r.get('target'),
                scheduled_at=r.get('scheduled_at'), updated_at=r['updated_at'], total=0, done=0,
                failed=0, blocked=0, delegated=0, waiting=0, items=[], seen=r.get('seen')))
            group['total'] += 1
            group['waiting' if r['state'] in ACTIVE else r['state']] += 1
            if details:
                group['items'].append(self._display(r, meta.get(r['thread_id'], {})))
        for g in groups.values():
            g['phase'] = (('resuming' if g['target'] else 'queued') if g['waiting'] else
                          'failed' if g['failed'] or g['blocked'] else 'done')
        return list(groups.values())

    def details(self):
        return self.groups(True)

    def summary(self, unavailable_origin=None):
        groups = [g for g in self.groups() if g['total'] > g['delegated']]
        for g in groups:
            g['total'] -= g['delegated']
        for g in groups:
            if g['waiting']:
                if g['phase'] == 'queued':
                    if not unavailable_origin or g['origin'] != unavailable_origin or g['seen']:
                        continue
                    g['phase'] = 'waiting_account'
                return g
        if groups and not groups[0]['waiting'] and not groups[0]['seen'] and time.time()-groups[0]['updated_at'] < 300:
            return groups[0]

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
                if r['state'] not in ACTIVE and not r.get('unresolved'):
                    stamp(r, hidden=True)
        return {'ok': True}


TIMING_STAGES = (('event_at', 'preflight_at', 'event_to_preflight_ms'),
                 ('preflight_at', 'cred_ready_at', 'preflight_to_cred_ms'),
                 ('cred_ready_at', 'client_ready_at', 'cred_to_ready_ms'),
                 ('client_ready_at', 'turn_started_at', 'ready_to_turn_ms'))


def stage_timings(marks):
    """Four whole-millisecond stage durations; unknown stages stay absent."""
    marks = marks if isinstance(marks, dict) else {}
    timings = {}
    for earlier, later, key in TIMING_STAGES:
        start, end = marks.get(earlier), marks.get(later)
        if number(start) and number(end) and end >= start:
            timings[key] = int(round((end - start) * 1000))
    return timings
