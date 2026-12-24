//! Immutable continuation domain types, reason taxonomy and pure helpers.
use nx_vault::json::Json;
use nx_vault::sha256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ownership {
    TerminatedDispatch,
    Nx,
    OrcaNative,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReasonCode {
    SourceUnavailable,
    SourceSchemaDrift,
    SourceUnverified,
    ReviewExpired,
    SourceChanged,
    OrcaNoBinding,
    OrcaAmbiguousPlace,
    OrcaDispatchEnded,
    OrcaNoActivePlace,
    OrcaAccountHome,
    OrcaNoDeathEvidence,
    OrcaLaunchUnknown,
    OrcaUnconfirmed,
    OrcaStatePending,
    OrcaUnavailable,
    OrcaClosed,
    OrcaSubmissionUnverified,
    OrcaTurnNotLatest,
    OrcaNewInput,
    OrcaQueueReview,
    OrcaQueuePending,
    OrcaSleeping,
    OrcaDispatchUnknown,
    OrcaLiveWork,
    OrcaEndPending,
    OrcaLimitUnverified,
    OrcaResetPending,
    OrcaCancelled,
    OrcaNativeUnknown,
    OrcaNativePending,
    OrcaSchemaDrift,
    OrcaAdapterError,
    OrcaCredentialsUnconfirmed,
    OrcaCliMissing,
    UserStop,
    ModelUnknown,
    ModelNoCandidate,
    ModelSwitchLimit,
    ModelSwitchLimitGlobal,
    OwnedByOrcaNative,
    ExternalManaged,
    SystemCredentialShared,
    ResumedTurnLimit,
    ModelNotSupported,
    DesktopBridgeUnavailable,
    Unknown,
}

impl ReasonCode {
    pub const ALL: [ReasonCode; 46] = [
        Self::SourceUnavailable,
        Self::SourceSchemaDrift,
        Self::SourceUnverified,
        Self::ReviewExpired,
        Self::SourceChanged,
        Self::OrcaNoBinding,
        Self::OrcaAmbiguousPlace,
        Self::OrcaDispatchEnded,
        Self::OrcaNoActivePlace,
        Self::OrcaAccountHome,
        Self::OrcaNoDeathEvidence,
        Self::OrcaLaunchUnknown,
        Self::OrcaUnconfirmed,
        Self::OrcaStatePending,
        Self::OrcaUnavailable,
        Self::OrcaClosed,
        Self::OrcaSubmissionUnverified,
        Self::OrcaTurnNotLatest,
        Self::OrcaNewInput,
        Self::OrcaQueueReview,
        Self::OrcaQueuePending,
        Self::OrcaSleeping,
        Self::OrcaDispatchUnknown,
        Self::OrcaLiveWork,
        Self::OrcaEndPending,
        Self::OrcaLimitUnverified,
        Self::OrcaResetPending,
        Self::OrcaCancelled,
        Self::OrcaNativeUnknown,
        Self::OrcaNativePending,
        Self::OrcaSchemaDrift,
        Self::OrcaAdapterError,
        Self::OrcaCredentialsUnconfirmed,
        Self::OrcaCliMissing,
        Self::UserStop,
        Self::ModelUnknown,
        Self::ModelNoCandidate,
        Self::ModelSwitchLimit,
        Self::ModelSwitchLimitGlobal,
        Self::OwnedByOrcaNative,
        Self::ExternalManaged,
        Self::SystemCredentialShared,
        Self::ResumedTurnLimit,
        Self::ModelNotSupported,
        Self::DesktopBridgeUnavailable,
        Self::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceUnavailable => "source_unavailable",
            Self::SourceSchemaDrift => "source_schema_drift",
            Self::SourceUnverified => "source_unverified",
            Self::ReviewExpired => "review_expired",
            Self::SourceChanged => "source_changed",
            Self::OrcaNoBinding => "orca_no_binding",
            Self::OrcaAmbiguousPlace => "orca_ambiguous_place",
            Self::OrcaDispatchEnded => "orca_dispatch_ended",
            Self::OrcaNoActivePlace => "orca_no_active_place",
            Self::OrcaAccountHome => "orca_account_home",
            Self::OrcaNoDeathEvidence => "orca_no_death_evidence",
            Self::OrcaLaunchUnknown => "orca_launch_unknown",
            Self::OrcaUnconfirmed => "orca_unconfirmed",
            Self::OrcaStatePending => "orca_state_pending",
            Self::OrcaUnavailable => "orca_unavailable",
            Self::OrcaClosed => "orca_closed",
            Self::OrcaSubmissionUnverified => "orca_submission_unverified",
            Self::OrcaTurnNotLatest => "orca_turn_not_latest",
            Self::OrcaNewInput => "orca_new_input",
            Self::OrcaQueueReview => "orca_queue_review",
            Self::OrcaQueuePending => "orca_queue_pending",
            Self::OrcaSleeping => "orca_sleeping",
            Self::OrcaDispatchUnknown => "orca_dispatch_unknown",
            Self::OrcaLiveWork => "orca_live_work",
            Self::OrcaEndPending => "orca_end_pending",
            Self::OrcaLimitUnverified => "orca_limit_unverified",
            Self::OrcaResetPending => "orca_reset_pending",
            Self::OrcaCancelled => "orca_cancelled",
            Self::OrcaNativeUnknown => "orca_native_unknown",
            Self::OrcaNativePending => "orca_native_pending",
            Self::OrcaSchemaDrift => "orca_schema_drift",
            Self::OrcaAdapterError => "orca_adapter_error",
            Self::OrcaCredentialsUnconfirmed => "orca_credentials_unconfirmed",
            Self::OrcaCliMissing => "orca_cli_missing",
            Self::UserStop => "user_stop",
            Self::ModelUnknown => "model_unknown",
            Self::ModelNoCandidate => "model_no_candidate",
            Self::ModelSwitchLimit => "model_switch_limit",
            Self::ModelSwitchLimitGlobal => "model_switch_limit_global",
            Self::OwnedByOrcaNative => "owned_by_orca_native",
            Self::ExternalManaged => "external_managed",
            Self::SystemCredentialShared => "system_credential_shared",
            Self::ResumedTurnLimit => "resumed_turn_limit",
            Self::ModelNotSupported => "model_not_supported",
            Self::DesktopBridgeUnavailable => "desktop_bridge_unavailable",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == code)
    }

    pub fn note(self) -> &'static str {
        note(self.as_str()).unwrap_or("")
    }
}

impl std::fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn note(code: &str) -> Option<&'static str> {
    Some(match code {
        "source_unavailable" => "暂时无法读取任务来源，等待复核",
        "source_schema_drift" => "任务来源数据结构不兼容",
        "source_unverified" => "未确认任务来源",
        "review_expired" => "未确认原限额任务的检测时间",
        "source_changed" => "任务来源已变化",
        "orca_no_binding" => "未找到对应的 Orca 会话绑定",
        "orca_ambiguous_place" => "Orca 会话位置不唯一或不一致",
        "orca_dispatch_ended" => "Orca 派工已结束",
        "orca_no_active_place" => "Orca 会话已关闭，请先打开该会话",
        "orca_account_home" => "Orca 凭据目录与系统账号不符",
        "orca_no_death_evidence" => "Orca 进程交接中，尚未确认原进程退出",
        "orca_launch_unknown" => "未确认 Orca 进程启动时的账号",
        "orca_unconfirmed" => "Orca 发送结果待核实",
        "orca_state_pending" => "等待 Orca 会话转为空闲",
        "orca_unavailable" => "未能核实 Orca 状态，恢复后可重试",
        "orca_closed" => "未在 Orca 中打开，请先打开该会话",
        "orca_submission_unverified" => "未确认 Orca 原提交或结束状态",
        "orca_turn_not_latest" => "Orca 已有后续提交",
        "orca_new_input" => "Orca 已有后续输入",
        "orca_queue_review" => "队列已变化，请核对撤回和原生接续状态后再决定是否重试",
        "orca_queue_pending" => "Orca 有待处理的队列消息",
        "orca_sleeping" => "Orca 工作区已睡眠，等待唤醒",
        "orca_dispatch_unknown" => "未确认 Orca 派工结构",
        "orca_live_work" => "Orca 仍有工作未结束",
        "orca_end_pending" => "Orca 尚未确认回合结束",
        "orca_limit_unverified" => "未确认同一 Orca 进程的限额记录",
        "orca_reset_pending" => "额度重置时间未到，等待 Orca 接续",
        "orca_cancelled" => "已取消 Orca 本条待续，可手动重试",
        "orca_native_unknown" => "无法排除 Orca 已在接续，未重复发送",
        "orca_native_pending" => "等待 Orca 自动继续状态明确",
        "orca_schema_drift" => "Orca 接口或数据结构不兼容",
        "orca_adapter_error" => "Orca 接续出错",
        "orca_credentials_unconfirmed" => "未确认 Orca 进程使用的账号",
        "orca_cli_missing" => "未找到 Orca CLI",
        "user_stop" => "用户已停止任务",
        "model_unknown" => "未确认被拒绝的模型",
        "model_no_candidate" => "暂无可用的模型接力账号",
        "model_switch_limit" => "任务已达模型接力次数上限",
        "model_switch_limit_global" => "已达模型接力次数上限",
        "owned_by_orca_native" => "由 Orca 管理",
        "external_managed" => "由外部工具管理",
        "system_credential_shared" => "系统凭据由其他工具管理",
        "resumed_turn_limit" => "接续后额度不足",
        "model_not_supported" => "接续后模型不可用",
        "desktop_bridge_unavailable" => "桌面连接不可用",
        "unknown" => "未确认 Orca 会话归属",
        _ => return None,
    })
}

pub const NATIVE_ROLES: [&str; 1] = ["structworker"];
pub const NX_ORCA_ROLES: [&str; 4] = [
    "ordinary_chat",
    "local_bot_home",
    "bot_thread",
    "external_bot_thread",
];
pub const SWITCHES: [&str; 5] = ["auto", "auto-limit", "manual", "relay", "recovery"];
pub const REVIEW_SOURCES: [&str; 3] = ["auto-limit", "auto", "manual"];
pub const ACTIVE: [&str; 3] = ["sending", "sent", "queued"];
pub const RECHECK: [&str; 5] = [
    "orca_live_work",
    "orca_end_pending",
    "orca_state_pending",
    "orca_no_death_evidence",
    "orca_native_pending",
];
pub const REVIEW_RETRY: [&str; 9] = [
    "orca_live_work",
    "orca_end_pending",
    "orca_state_pending",
    "orca_no_death_evidence",
    "orca_native_pending",
    "orca_unavailable",
    "source_unavailable",
    "orca_sleeping",
    "orca_reset_pending",
];
pub const TIMING_STAGES: [(&str, &str, &str); 4] = [
    ("event_at", "preflight_at", "event_to_preflight_ms"),
    ("preflight_at", "cred_ready_at", "preflight_to_cred_ms"),
    ("cred_ready_at", "client_ready_at", "cred_to_ready_ms"),
    ("client_ready_at", "turn_started_at", "ready_to_turn_ms"),
];

pub const DELEGATED_STATE: &str = "delegated";
pub const DELEGATED_REASON: &str = "owned_by_orca_native";
pub const DELEGATED_NOTE: &str = "已换号，等待 Orca 原生自动继续";
pub const LEGACY_NATIVE_NOTE: &str = "已换号，等待 Orca 原生接续";
pub const STALE_CODE: &str = "orca_credentials_unconfirmed";

pub fn is_recheck(code: &str) -> bool {
    RECHECK.contains(&code)
}

pub fn is_review_retry(code: &str) -> bool {
    REVIEW_RETRY.contains(&code)
}

pub fn is_switch_source(source: &str) -> bool {
    SWITCHES.contains(&source)
}

pub fn is_review_source(source: &str) -> bool {
    REVIEW_SOURCES.contains(&source)
}

pub fn delegated_changes() -> Json {
    Json::object([
        ("state", Json::from(DELEGATED_STATE)),
        ("reason", Json::from(DELEGATED_REASON)),
        ("note", Json::from(DELEGATED_NOTE)),
    ])
}

/// Python `number()`: int or finite float, never a boolean.
pub fn is_number(value: Option<&Json>) -> bool {
    value.and_then(Json::as_number).is_some()
}

pub fn number_at(value: &Json, key: &str) -> Option<f64> {
    value.number_at(key)
}

pub fn nonempty_str(value: Option<&Json>) -> Option<&str> {
    value.and_then(Json::as_str).filter(|text| !text.is_empty())
}

pub fn truthy_at(value: &Json, key: &str) -> bool {
    value.get(key).is_some_and(Json::truthy)
}

/// Integer history timestamps describe `[s, s+1)`. Keep subsecond evidence.
pub fn before_value(value: Option<&Json>, boundary: f64) -> bool {
    match value {
        Some(Json::Int(number)) => (*number as f64) < boundary.trunc(),
        Some(Json::Float(number)) if number.is_finite() => *number < boundary,
        _ => false,
    }
}

pub fn before_json(value: Option<&Json>, boundary: f64) -> bool {
    before_value(value, boundary)
}

pub fn strictly_after(value: Option<f64>, limit: Option<f64>) -> bool {
    matches!((value, limit), (Some(value), Some(limit)) if value > limit)
}

/// A quota estimate for the old account cannot expire a verified new target.
pub fn invalid_detection(row: &Json, now: f64) -> bool {
    match row.number_at("detected_at") {
        Some(detected) => !(detected > 0.0 && detected <= now),
        None => true,
    }
}

pub fn is_expired(row: &Json, now: f64) -> bool {
    let Some(reason) = row.str_at("reason") else {
        return false;
    };
    if !(is_recheck(reason) || reason == "orca_unavailable") {
        return false;
    }
    let until = row.number_at("recheck_until").unwrap_or(f64::INFINITY);
    now > until
}

pub fn legacy_native(row: &Json) -> bool {
    row.str_at("state") == Some("blocked")
        && row.str_at("orca_role") == Some("structworker")
        && row.str_at("note") == Some(LEGACY_NATIVE_NOTE)
}

pub fn stage_timings(marks: &Json) -> Json {
    let mut timings = Json::object([] as [(&str, Json); 0]);
    for (earlier, later, key) in TIMING_STAGES {
        let start = marks.number_at(earlier);
        let end = marks.number_at(later);
        if let (Some(start), Some(end)) = (start, end) {
            if end >= start {
                timings.set(key, Json::Int(((end - start) * 1000.0).round() as i64));
            }
        }
    }
    timings
}

pub fn explain_failure(failure: &crate::policy::Failure, reason: &str) -> String {
    crate::policy::explain(failure, reason)
}

/// Mirror of `_code(value)`: only known reason codes survive, else `unknown`.
pub fn reason_code(value: Option<&Json>) -> String {
    match value.and_then(Json::as_str) {
        Some(text) if text != "unknown" && note(text).is_some() => text.to_owned(),
        _ => "unknown".to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchFact {
    pub operation_id: String,
    pub origin: String,
    pub target: String,
    pub source: String,
    pub origin_auth_sha: String,
    pub target_auth_sha: String,
    pub switch_at: f64,
    pub commit_fence: i64,
    pub expected_account_key: String,
    pub balance: bool,
    pub models: Vec<Json>,
    pub enabled: bool,
    pub switch_started_at: Option<f64>,
}

impl SwitchFact {
    pub fn from_json(raw: &Json) -> Result<Self, &'static str> {
        if !matches!(raw, Json::Object(_)) {
            return Err("switch fact must be an object");
        }
        let text = |key: &str| -> Result<String, &'static str> {
            raw.str_at(key)
                .map(str::to_owned)
                .ok_or("switch fact field missing")
        };
        Ok(Self {
            operation_id: text("operation_id")?,
            origin: text("origin")?,
            target: text("target")?,
            source: text("source")?,
            origin_auth_sha: text("origin_auth_sha")?,
            target_auth_sha: text("target_auth_sha")?,
            switch_at: raw.number_at("switch_at").ok_or("switch_at missing")?,
            commit_fence: raw
                .int_at("commit_fence")
                .ok_or("commit_fence must be an integer")?,
            expected_account_key: text("expected_account_key")?,
            balance: raw.bool_at("balance").unwrap_or(false),
            models: raw
                .get("models")
                .and_then(Json::as_array)
                .map(<[Json]>::to_vec)
                .unwrap_or_default(),
            enabled: raw.bool_at("enabled").unwrap_or(false),
            switch_started_at: raw.number_at("switch_started_at"),
        })
    }

    pub fn to_json(&self) -> Json {
        let mut data = Json::object([
            ("operation_id", Json::from(&self.operation_id)),
            ("origin", Json::from(&self.origin)),
            ("target", Json::from(&self.target)),
            ("source", Json::from(&self.source)),
            ("origin_auth_sha", Json::from(&self.origin_auth_sha)),
            ("target_auth_sha", Json::from(&self.target_auth_sha)),
            ("switch_at", Json::Float(self.switch_at)),
            ("commit_fence", Json::Int(self.commit_fence)),
            (
                "expected_account_key",
                Json::from(&self.expected_account_key),
            ),
            ("balance", Json::Bool(self.balance)),
            ("models", Json::Array(self.models.clone())),
            ("enabled", Json::Bool(self.enabled)),
        ]);
        if let Some(started) = self.switch_started_at {
            data.set("switch_started_at", Json::Float(started));
        }
        data
    }

    pub fn from_switches(data: &Json) -> Vec<Self> {
        data.get("switches")
            .and_then(Json::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| Self::from_json(item).ok())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Thin JSON-backed row wrapper preserving every persisted field verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    value: Json,
}

impl TaskRow {
    pub fn new(value: Json) -> Result<Self, &'static str> {
        if !matches!(value, Json::Object(_)) {
            return Err("task row must be an object");
        }
        if value.str_at("thread_id").is_none() || value.str_at("state").is_none() {
            return Err("task row requires thread_id and state");
        }
        Ok(Self { value })
    }

    pub fn from_dict(row: &Json) -> Result<Self, &'static str> {
        Self::new(row.clone())
    }

    pub fn as_json(&self) -> &Json {
        &self.value
    }

    pub fn as_json_mut(&mut self) -> &mut Json {
        &mut self.value
    }

    pub fn into_json(self) -> Json {
        self.value
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.value.get(key)
    }

    pub fn set(&mut self, key: &str, value: Json) {
        self.value.set(key, value);
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        self.value.remove(key)
    }

    pub fn thread_id(&self) -> &str {
        self.value.str_at("thread_id").unwrap_or("")
    }

    pub fn turn_id(&self) -> &str {
        self.value.str_at("turn_id").unwrap_or("")
    }

    pub fn revision(&self) -> &str {
        self.value.str_at("revision").unwrap_or("")
    }

    pub fn state(&self) -> &str {
        self.value.str_at("state").unwrap_or("")
    }

    pub fn route(&self) -> Option<&str> {
        self.value.str_at("route")
    }

    pub fn target(&self) -> Option<&str> {
        self.value.str_at("target")
    }

    pub fn stamp(&mut self, changes: &Json, now: f64) {
        stamp_json(&mut self.value, changes, now);
    }
}

const STAMP_FREE_KEYS: [&str; 5] = ["wake_at", "refreshed", "scheduled_at", "seen", "note"];

/// Mirrors `stamp(row, **changes)`: display/scheduling changes keep the
/// revision, everything else rotates it and always updates `updated_at`.
pub fn stamp_json(row: &mut Json, changes: &Json, now: f64) {
    let rotate = !matches!(row.get("revision"), Some(Json::Str(value)) if !value.is_empty())
        || changes.as_object().is_some_and(|entries| {
            entries
                .iter()
                .any(|(key, _)| !STAMP_FREE_KEYS.contains(&key.as_str()))
        });
    if rotate {
        row.set("revision", Json::from(nx_vault::random_hex(16)));
    }
    if let Some(entries) = changes.as_object() {
        for (key, value) in entries {
            row.set(key, value.clone());
        }
    }
    row.set("updated_at", Json::Float(now));
}

/// SHA-256 of a turn ID, used by the legacy consumed ledger.
pub fn turn_digest(turn: &str) -> String {
    sha256::digest_hex(turn.as_bytes())
}
