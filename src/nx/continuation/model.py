"""Immutable continuation domain types, reason taxonomy, and pure helpers."""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
import time

from ..quota_policy import number


class Ownership(str, Enum):
    """Single continuation ownership decision shared by ingestion and dispatch."""
    NX = 'nx'
    ORCA_NATIVE = 'orca_native'
    UNKNOWN = 'unknown'


class ReasonCode(str, Enum):
    """Unified machine-readable reason codes across adapters and scheduler."""
    SOURCE_UNAVAILABLE = 'source_unavailable'
    SOURCE_SCHEMA_DRIFT = 'source_schema_drift'
    SOURCE_UNVERIFIED = 'source_unverified'
    REVIEW_EXPIRED = 'review_expired'
    SOURCE_CHANGED = 'source_changed'
    ORCA_NO_BINDING = 'orca_no_binding'
    ORCA_AMBIGUOUS_PLACE = 'orca_ambiguous_place'
    ORCA_ACCOUNT_HOME = 'orca_account_home'
    ORCA_NO_DEATH_EVIDENCE = 'orca_no_death_evidence'
    ORCA_LAUNCH_UNKNOWN = 'orca_launch_unknown'
    ORCA_UNCONFIRMED = 'orca_unconfirmed'
    ORCA_STATE_PENDING = 'orca_state_pending'
    ORCA_UNAVAILABLE = 'orca_unavailable'
    ORCA_CLOSED = 'orca_closed'
    ORCA_SUBMISSION_UNVERIFIED = 'orca_submission_unverified'
    ORCA_TURN_NOT_LATEST = 'orca_turn_not_latest'
    ORCA_NEW_INPUT = 'orca_new_input'
    ORCA_QUEUE_REVIEW = 'orca_queue_review'
    ORCA_QUEUE_PENDING = 'orca_queue_pending'
    ORCA_SLEEPING = 'orca_sleeping'
    ORCA_DISPATCH_UNKNOWN = 'orca_dispatch_unknown'
    ORCA_LIVE_WORK = 'orca_live_work'
    ORCA_END_PENDING = 'orca_end_pending'
    ORCA_LIMIT_UNVERIFIED = 'orca_limit_unverified'
    ORCA_RESET_PENDING = 'orca_reset_pending'
    ORCA_CANCELLED = 'orca_cancelled'
    ORCA_NATIVE_UNKNOWN = 'orca_native_unknown'
    ORCA_NATIVE_PENDING = 'orca_native_pending'
    ORCA_SCHEMA_DRIFT = 'orca_schema_drift'
    ORCA_ADAPTER_ERROR = 'orca_adapter_error'
    ORCA_CREDENTIALS_UNCONFIRMED = 'orca_credentials_unconfirmed'
    ORCA_CLI_MISSING = 'orca_cli_missing'
    USER_STOP = 'user_stop'
    MODEL_UNKNOWN = 'model_unknown'
    MODEL_NO_CANDIDATE = 'model_no_candidate'
    MODEL_SWITCH_LIMIT = 'model_switch_limit'
    MODEL_SWITCH_LIMIT_GLOBAL = 'model_switch_limit_global'
    OWNED_BY_ORCA_NATIVE = 'owned_by_orca_native'
    EXTERNAL_MANAGED = 'external_managed'
    SYSTEM_CREDENTIAL_SHARED = 'system_credential_shared'
    RESUMED_TURN_LIMIT = 'resumed_turn_limit'
    MODEL_NOT_SUPPORTED = 'model_not_supported'
    DESKTOP_BRIDGE_UNAVAILABLE = 'desktop_bridge_unavailable'
    UNKNOWN = 'unknown'


NOTES = {
    ReasonCode.SOURCE_UNAVAILABLE.value: '暂时无法读取任务来源，等待复核',
    ReasonCode.SOURCE_SCHEMA_DRIFT.value: '任务来源数据结构不兼容',
    ReasonCode.SOURCE_UNVERIFIED.value: '未确认任务来源',
    ReasonCode.REVIEW_EXPIRED.value: '未确认原限额任务的检测时间',
    ReasonCode.SOURCE_CHANGED.value: '任务来源已变化',
    ReasonCode.ORCA_NO_BINDING.value: '未找到对应的 Orca 会话绑定',
    ReasonCode.ORCA_AMBIGUOUS_PLACE.value: 'Orca 会话位置不唯一或不一致',
    ReasonCode.ORCA_ACCOUNT_HOME.value: 'Orca 凭据目录与系统账号不符',
    ReasonCode.ORCA_NO_DEATH_EVIDENCE.value: 'Orca 进程交接中，尚未确认原进程退出',
    ReasonCode.ORCA_LAUNCH_UNKNOWN.value: '未确认 Orca 进程启动时的账号',
    ReasonCode.ORCA_UNCONFIRMED.value: 'Orca 发送结果待核实',
    ReasonCode.ORCA_STATE_PENDING.value: '等待 Orca 会话转为空闲',
    ReasonCode.ORCA_UNAVAILABLE.value: '未能核实 Orca 状态，恢复后可重试',
    ReasonCode.ORCA_CLOSED.value: '未在 Orca 中打开，请先打开该会话',
    ReasonCode.ORCA_SUBMISSION_UNVERIFIED.value: '未确认 Orca 原提交或结束状态',
    ReasonCode.ORCA_TURN_NOT_LATEST.value: 'Orca 已有后续提交',
    ReasonCode.ORCA_NEW_INPUT.value: 'Orca 已有后续输入',
    ReasonCode.ORCA_QUEUE_REVIEW.value: '队列已变化，请核对撤回和原生接续状态后再决定是否重试',
    ReasonCode.ORCA_QUEUE_PENDING.value: 'Orca 有待处理的队列消息',
    ReasonCode.ORCA_SLEEPING.value: 'Orca 工作区已睡眠，等待唤醒',
    ReasonCode.ORCA_DISPATCH_UNKNOWN.value: '未确认 Orca 派工结构',
    ReasonCode.ORCA_LIVE_WORK.value: 'Orca 仍有工作未结束',
    ReasonCode.ORCA_END_PENDING.value: 'Orca 尚未确认回合结束',
    ReasonCode.ORCA_LIMIT_UNVERIFIED.value: '未确认同一 Orca 进程的限额记录',
    ReasonCode.ORCA_RESET_PENDING.value: '额度重置时间未到，等待 Orca 接续',
    ReasonCode.ORCA_CANCELLED.value: '已取消 Orca 本条待续，可手动重试',
    ReasonCode.ORCA_NATIVE_UNKNOWN.value: '无法排除 Orca 已在接续，未重复发送',
    ReasonCode.ORCA_NATIVE_PENDING.value: '等待 Orca 自动继续状态明确',
    ReasonCode.ORCA_SCHEMA_DRIFT.value: 'Orca 接口或数据结构不兼容',
    ReasonCode.ORCA_ADAPTER_ERROR.value: 'Orca 接续出错',
    ReasonCode.ORCA_CREDENTIALS_UNCONFIRMED.value: '未确认 Orca 进程使用的账号',
    ReasonCode.ORCA_CLI_MISSING.value: '未找到 Orca CLI',
    ReasonCode.USER_STOP.value: '用户已停止任务',
    ReasonCode.MODEL_UNKNOWN.value: '未确认被拒绝的模型',
    ReasonCode.MODEL_NO_CANDIDATE.value: '暂无可用的模型接力账号',
    ReasonCode.MODEL_SWITCH_LIMIT.value: '任务已达模型接力次数上限',
    ReasonCode.MODEL_SWITCH_LIMIT_GLOBAL.value: '已达模型接力次数上限',
    ReasonCode.OWNED_BY_ORCA_NATIVE.value: '由 Orca 管理',
    ReasonCode.EXTERNAL_MANAGED.value: '由外部工具管理',
    ReasonCode.SYSTEM_CREDENTIAL_SHARED.value: '系统凭据由其他工具管理',
    ReasonCode.RESUMED_TURN_LIMIT.value: '接续后额度不足',
    ReasonCode.MODEL_NOT_SUPPORTED.value: '接续后模型不可用',
    ReasonCode.DESKTOP_BRIDGE_UNAVAILABLE.value: '桌面连接不可用',
}

# Owner mandate: ONLY Orca-managed child tasks (active dispatch_contexts assignee)
# remain native to Orca. All other Orca chats, Bot Home, Bot threads, Desktop,
# and CLI tasks are resumed by NX.
NATIVE_ROLES = ('structworker',)
NX_ORCA_ROLES = ('ordinary_chat', 'local_bot_home', 'bot_thread', 'external_bot_thread')

SWITCHES = {'auto', 'auto-limit', 'manual', 'relay', 'recovery'}
RECHECK = {
    ReasonCode.ORCA_LIVE_WORK.value,
    ReasonCode.ORCA_END_PENDING.value,
    ReasonCode.ORCA_STATE_PENDING.value,
    ReasonCode.ORCA_NO_DEATH_EVIDENCE.value,
    ReasonCode.ORCA_NATIVE_PENDING.value,
}
REVIEW_RETRY = RECHECK | {
    ReasonCode.ORCA_UNAVAILABLE.value,
    ReasonCode.SOURCE_UNAVAILABLE.value,
    ReasonCode.ORCA_SLEEPING.value,
    ReasonCode.ORCA_RESET_PENDING.value,
}
REVIEW_SOURCES = ('auto-limit', 'auto', 'manual')
DELEGATED = dict(
    state='delegated',
    reason=ReasonCode.OWNED_BY_ORCA_NATIVE.value,
    note='已换号，等待 Orca 原生自动继续',
)
ACTIVE = ('sending', 'sent', 'queued')

TIMING_STAGES = (
    ('event_at', 'preflight_at', 'event_to_preflight_ms'),
    ('preflight_at', 'cred_ready_at', 'preflight_to_cred_ms'),
    ('cred_ready_at', 'client_ready_at', 'cred_to_ready_ms'),
    ('client_ready_at', 'turn_started_at', 'ready_to_turn_ms'),
)


class Blocked(Exception):
    """Expected non-retryable or guarded continuation block."""


class TransitionPending(Blocked):
    """Defer to the operation completion pulse, even if it has already fired."""


class SourceChanged(Blocked):
    """A positive mismatch, distinct from missing or unreadable evidence."""


@dataclass(frozen=True)
class SwitchFact:
    """Immutable record of one verified account switch commit."""
    operation_id: str
    origin: str
    target: str
    source: str
    origin_auth_sha: str
    target_auth_sha: str
    switch_at: float
    commit_fence: int
    expected_account_key: str
    balance: bool
    models: tuple[dict, ...]
    enabled: bool
    switch_started_at: float | None = None

    def to_dict(self) -> dict:
        data = {
            'operation_id': self.operation_id,
            'origin': self.origin,
            'target': self.target,
            'source': self.source,
            'origin_auth_sha': self.origin_auth_sha,
            'target_auth_sha': self.target_auth_sha,
            'switch_at': self.switch_at,
            'commit_fence': self.commit_fence,
            'expected_account_key': self.expected_account_key,
            'balance': self.balance,
            'models': list(self.models),
            'enabled': self.enabled,
        }
        if self.switch_started_at is not None:
            data['switch_started_at'] = self.switch_started_at
        return data

    @classmethod
    def from_dict(cls, raw: dict) -> SwitchFact:
        return cls(
            operation_id=raw['operation_id'],
            origin=raw['origin'],
            target=raw['target'],
            source=raw['source'],
            origin_auth_sha=raw['origin_auth_sha'],
            target_auth_sha=raw['target_auth_sha'],
            switch_at=raw['switch_at'],
            commit_fence=raw['commit_fence'],
            expected_account_key=raw['expected_account_key'],
            balance=bool(raw.get('balance')),
            models=tuple(raw.get('models') or ()),
            enabled=bool(raw.get('enabled')),
            switch_started_at=raw.get('switch_started_at'),
        )


@dataclass(frozen=True)
class TaskRow:
    """Immutable view of one persisted continuation row."""
    thread_id: str
    turn_id: str
    revision: str
    state: str
    route: str | None = None
    failure_kind: str | None = None
    origin: str | None = None
    target: str | None = None
    orca_role: str | None = None
    reason: str | None = None
    note: str = ''
    operation_id: str | None = None
    updated_at: float = 0.0
    unresolved: bool = False
    linked: str | None = None

    @classmethod
    def from_dict(cls, row: dict) -> TaskRow:
        return cls(
            thread_id=row['thread_id'],
            turn_id=row.get('turn_id', ''),
            revision=row.get('revision', ''),
            state=row['state'],
            route=row.get('route'),
            failure_kind=row.get('failure_kind'),
            origin=row.get('origin'),
            target=row.get('target'),
            orca_role=row.get('orca_role'),
            reason=row.get('reason'),
            note=row.get('note', ''),
            operation_id=row.get('operation_id'),
            updated_at=row.get('updated_at', 0.0),
            unresolved=bool(row.get('unresolved')),
            linked=row.get('linked'),
        )


def _code(value) -> str:
    return value if isinstance(value, str) and value in NOTES else ReasonCode.UNKNOWN.value


def _before(value, boundary) -> bool:
    """Integer history timestamps describe [s, s+1). Keep subsecond evidence when available."""
    return value < (int(boundary) if type(value) is int else boundary)


def _invalid_detection(row: dict) -> bool:
    """A quota estimate for the old account cannot expire a verified new target.

    Revalidate the original turn, identity, and native plan instead.
    """
    detected = row.get('detected_at')
    return not number(detected) or not 0 < detected <= time.time()


def _expired(row: dict) -> bool:
    return (row.get('reason') in RECHECK | {ReasonCode.ORCA_UNAVAILABLE.value}
            and time.time() > row.get('recheck_until', float('inf')))


def _legacy_native(row: dict) -> bool:
    return (row['state'] == 'blocked' and row.get('orca_role') in NATIVE_ROLES
            and row.get('note') == '已换号，等待 Orca 原生接续')


def explain(exc, reason: str, excluded_type=None) -> str:
    if isinstance(exc, Blocked):
        return str(exc)
    if excluded_type is not None and isinstance(exc, excluded_type):
        return NOTES.get(reason, '未确认 Orca 会话归属')
    return NOTES.get(reason, '未确认接续条件')


def stage_timings(marks) -> dict[str, int]:
    """Four whole-millisecond stage durations; unknown stages stay absent."""
    marks = marks if isinstance(marks, dict) else {}
    timings = {}
    for earlier, later, key in TIMING_STAGES:
        start, end = marks.get(earlier), marks.get(later)
        if number(start) and number(end) and end >= start:
            timings[key] = int(round((end - start) * 1000))
    return timings
