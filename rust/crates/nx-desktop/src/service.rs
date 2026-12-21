//! Single-threaded serialized service core.
//!
//! State lives in one place, every mutation advances a monotonic revision,
//! and asynchronous work is accepted only through an `operation_id` paired
//! with a cancellation token and the revision at which it started. Late,
//! duplicate, cancelled, or stale results are rejected instead of being
//! applied. Public snapshots are built from explicit allow-lists so secret
//! vault fields can never leak into UI state or diagnostics.

use crate::assets::PRODUCT_VERSION;
use crate::bridge;
use crate::ports::{empty_agent_usage_report, Ports};
use nx_vault::json::Json;
use nx_vault::settings::default_settings;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Actions implemented for real in C-2b-1a.
pub const IMPLEMENTED_METHODS: &[&str] = &[
    "get_data",
    "get_diagnostics",
    "get_resume_details",
    "chatgpt_status",
    "resize_panel",
    "native_appearance",
    "set_panel_focus_guard",
    "hide",
    "quit",
];

pub const MAX_TRACKED_OPERATIONS: usize = 256;
pub const OPERATION_TTL_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

impl CommandError {
    fn new(code: &'static str, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

/// Cancellation handle for one accepted asynchronous operation.
#[derive(Debug, Clone)]
pub struct CancelToken {
    operation_id: String,
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    fn new(operation_id: String) -> Self {
        Self {
            operation_id,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperationState {
    Active,
    Completed,
    Cancelled,
}

#[derive(Debug)]
struct OperationRecord {
    kind: String,
    token: CancelToken,
    source: Option<String>,
    start_revision: u64,
    started_at_ms: u64,
    state: OperationState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    AlreadyCancelled,
    AlreadyFinished,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleResult {
    UnknownOperation,
    Cancelled,
    AlreadyCompleted,
    StaleRevision { expected: u64, got: u64 },
}

impl fmt::Display for StaleResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOperation => formatter.write_str("unknown operation id"),
            Self::Cancelled => formatter.write_str("operation was cancelled"),
            Self::AlreadyCompleted => formatter.write_str("operation already completed"),
            Self::StaleRevision { expected, got } => {
                write!(
                    formatter,
                    "stale operation revision {got}, current {expected}"
                )
            }
        }
    }
}

impl std::error::Error for StaleResult {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FocusGuard {
    pub add_account_open: bool,
    pub credentials_expanded: bool,
    pub remote_open: bool,
    pub revision: i64,
}

pub struct Service {
    ports: Ports,
    revision: u64,
    settings: Json,
    view: String,
    appearance: String,
    material: String,
    focus_guard: FocusGuard,
    hidden_reason: Option<String>,
    quitting: bool,
    operations: HashMap<String, OperationRecord>,
    operation_order: Vec<String>,
    last_operation_id: Option<String>,
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

impl Service {
    /// Headless service with unavailable external ports and no live I/O.
    pub fn new() -> Self {
        Self::with_ports(Ports::headless())
    }

    pub fn with_ports(ports: Ports) -> Self {
        let mut settings = default_settings();
        settings.set("relay_pick", Json::Null);
        Self {
            ports,
            revision: 0,
            settings,
            view: "home".to_owned(),
            appearance: "light".to_owned(),
            material: "glass".to_owned(),
            focus_guard: FocusGuard::default(),
            hidden_reason: None,
            quitting: false,
            operations: HashMap::new(),
            operation_order: Vec::new(),
            last_operation_id: None,
        }
    }

    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn view(&self) -> &str {
        &self.view
    }

    pub fn appearance(&self) -> (&str, &str) {
        (&self.appearance, &self.material)
    }

    pub fn focus_guard(&self) -> FocusGuard {
        self.focus_guard
    }

    pub fn hidden_reason(&self) -> Option<&str> {
        self.hidden_reason.as_deref()
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    pub fn last_operation_id(&self) -> Option<&str> {
        self.last_operation_id.as_deref()
    }

    pub fn active_operations(&self) -> usize {
        self.operations
            .values()
            .filter(|record| record.state == OperationState::Active)
            .count()
    }

    fn chatgpt_running(&self) -> bool {
        self.ports.process.chatgpt_running().unwrap_or(false)
    }

    fn cached_agent_usage(&self) -> Json {
        project_usage_report(
            &self
                .ports
                .orca
                .cached_agent_usage()
                .unwrap_or_else(|_| empty_agent_usage_report()),
        )
    }

    /// Public state snapshot shared with the UI. Only allow-listed fields are
    /// copied; no vault secret, login token, or raw credential can appear.
    pub fn get_data(&self, initial: bool) -> Json {
        let mut data = Json::object([
            ("version", Json::from(PRODUCT_VERSION)),
            ("updated", Json::Null),
            ("accounts", Json::Array(Vec::new())),
            ("current", Json::Null),
            ("operation", Json::Null),
            ("switching", Json::Null),
            ("refreshing", Json::Bool(false)),
            ("background_refreshing", Json::Bool(false)),
            ("login", Json::Null),
            ("adding", Json::Bool(false)),
            ("add_state", Json::Null),
            ("add_login_status", Json::from("inactive")),
            ("reauth", Json::Null),
            ("login_progress", Json::Null),
            ("login_result", Json::Null),
            (
                "update",
                Json::object([
                    ("status", Json::from("idle")),
                    ("current", Json::from(PRODUCT_VERSION)),
                    ("installable", Json::Bool(false)),
                    ("message", Json::from("")),
                    ("progress", Json::Int(0)),
                ]),
            ),
            ("last_error", Json::Null),
            ("last_result", Json::Null),
            ("recent_results", Json::Array(Vec::new())),
            ("hotkeys", Json::Array(Vec::new())),
            ("settings", self.settings.clone()),
            ("relay_wait", Json::Null),
            ("terminal_relay", Json::Object(Vec::new())),
            ("relay_email", Json::Null),
            ("auto_relay_email", Json::Null),
            ("relay_order", Json::Array(Vec::new())),
            ("chatgpt_running", Json::Bool(self.chatgpt_running())),
            ("pending", Json::Null),
            ("location", Json::Null),
            ("usage_revision", Json::Int(0)),
            ("vault", Json::Array(Vec::new())),
            ("vault_error", Json::Null),
            ("mfa_pending", Json::Null),
            (
                "resume",
                self.ports
                    .orca
                    .resume_summary()
                    .ok()
                    .flatten()
                    .unwrap_or(Json::Null),
            ),
            (
                "monitor_health",
                Json::object([
                    ("state", Json::from("starting")),
                    ("failures", Json::Int(0)),
                    ("retry_at", Json::Null),
                ]),
            ),
        ]);
        if initial {
            data.set("agent_usage", self.cached_agent_usage());
        }
        data
    }

    /// Diagnostics mirror the production payload: pretty JSON text with only
    /// safe summaries, never credential, snapshot, or log bodies.
    pub fn get_diagnostics(&self) -> Json {
        let auto_relay = self
            .settings
            .get("auto_relay")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let task_continuation = self
            .settings
            .get("task_continuation")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let report = Json::object([
            ("version", Json::from(PRODUCT_VERSION)),
            ("generated_at", Json::Int(self.ports.clock.now_unix())),
            ("auto_relay", Json::Bool(auto_relay)),
            ("task_continuation", Json::Bool(task_continuation)),
            (
                "monitor",
                Json::object([
                    ("state", Json::from("starting")),
                    ("failures", Json::Int(0)),
                    ("retry_at", Json::Null),
                ]),
            ),
            ("events", Json::Array(Vec::new())),
            ("accounts", Json::Array(Vec::new())),
        ]);
        let text = report
            .to_pretty()
            .unwrap_or_else(|_| "{\"error\":\"serialization_failed\"}".to_owned());
        Json::object([("ok", Json::Bool(true)), ("text", Json::from(text))])
    }

    /// Resume groups are returned as an array directly, as the UI expects.
    pub fn get_resume_details(&self) -> Json {
        self.ports
            .orca
            .resume_details()
            .map(|value| project_resume_details(&value))
            .unwrap_or_else(|_| Json::Array(Vec::new()))
    }

    pub fn chatgpt_status(&self) -> Json {
        Json::object([("running", Json::Bool(self.chatgpt_running()))])
    }

    fn resize_panel(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let view = match args.first() {
            None => "home",
            Some(Json::Str(value)) => value.as_str(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "view must be a string",
                ))
            }
        };
        if !matches!(view, "home" | "workspace") {
            return Err(CommandError::new(
                "invalid_view",
                "panel view must be home or workspace",
            ));
        }
        if self.ports.ui.resize_panel(view).is_err() {
            return Ok(error_result("ui_unavailable"));
        }
        self.view = view.to_owned();
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn native_appearance(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let appearance = match args.first() {
            Some(Json::Str(value)) => value.clone(),
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "appearance must be a string",
                ))
            }
        };
        let material = match args.get(1) {
            None => "glass".to_owned(),
            Some(Json::Str(value)) => value.clone(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "material must be a string",
                ))
            }
        };
        if !matches!(appearance.as_str(), "light" | "dark") {
            return Err(CommandError::new(
                "invalid_appearance",
                "appearance must be light or dark",
            ));
        }
        if !matches!(material.as_str(), "glass" | "solid") {
            return Err(CommandError::new(
                "invalid_material",
                "material must be glass or solid",
            ));
        }
        if self
            .ports
            .ui
            .native_appearance(&appearance, &material)
            .is_err()
        {
            return Ok(error_result("ui_unavailable"));
        }
        self.appearance = appearance;
        self.material = material;
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn set_panel_focus_guard(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        if args.len() < 3 || args.len() > 4 {
            return Err(CommandError::new(
                "invalid_arguments",
                "expected three or four arguments",
            ));
        }
        let add_account_open = match &args[0] {
            Json::Bool(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "add_account_open must be a boolean",
                ))
            }
        };
        let credentials_expanded = match &args[1] {
            Json::Bool(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "credentials_expanded must be a boolean",
                ))
            }
        };
        let revision = match &args[2] {
            Json::Int(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "revision must be an integer",
                ))
            }
        };
        let remote_open = match args.get(3) {
            None => false,
            Some(Json::Bool(value)) => *value,
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "remote_open must be a boolean",
                ))
            }
        };
        if revision <= self.focus_guard.revision {
            return Ok(Json::object([
                ("ok", Json::Bool(true)),
                ("applied", Json::Bool(false)),
                ("revision", Json::Int(self.focus_guard.revision)),
            ]));
        }
        if self
            .ports
            .ui
            .set_panel_focus_guard(
                add_account_open,
                credentials_expanded,
                revision,
                remote_open,
            )
            .is_err()
        {
            return Ok(error_result("ui_unavailable"));
        }
        self.focus_guard = FocusGuard {
            add_account_open,
            credentials_expanded,
            remote_open,
            revision,
        };
        self.bump_revision();
        Ok(Json::object([
            ("ok", Json::Bool(true)),
            ("applied", Json::Bool(true)),
            ("revision", Json::Int(revision)),
        ]))
    }

    fn hide(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let reason = match args.first() {
            None => "user",
            Some(Json::Str(value)) if !value.is_empty() && value.len() <= 64 => value.as_str(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "hide reason must be a short non-empty string",
                ))
            }
        };
        if self.ports.ui.hide(reason).is_err() {
            return Ok(error_result("ui_unavailable"));
        }
        self.hidden_reason = Some(reason.to_owned());
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn quit(&mut self) -> Result<Json, CommandError> {
        if self.ports.ui.quit().is_err() {
            return Ok(error_result("ui_unavailable"));
        }
        self.quitting = true;
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    /// Dispatch one allow-listed method with already-resolved positional args.
    pub fn dispatch(&mut self, method: &str, args: &[Json]) -> Result<Json, CommandError> {
        match method {
            "get_data" => {
                let initial = match args.first() {
                    None => false,
                    Some(Json::Bool(value)) => *value,
                    Some(_) => {
                        return Err(CommandError::new(
                            "invalid_arguments",
                            "initial must be a boolean",
                        ))
                    }
                };
                Ok(self.get_data(initial))
            }
            "get_diagnostics" => Ok(self.get_diagnostics()),
            "get_resume_details" => Ok(self.get_resume_details()),
            "chatgpt_status" => Ok(self.chatgpt_status()),
            "resize_panel" => self.resize_panel(args),
            "native_appearance" => self.native_appearance(args),
            "set_panel_focus_guard" => self.set_panel_focus_guard(args),
            "hide" => self.hide(args),
            "quit" => self.quit(),
            other => {
                if bridge::method_spec(other).is_none() {
                    Ok(error_result_with_method("unknown_method", other))
                } else {
                    Ok(error_result_with_method("unavailable_in_stage", other))
                }
            }
        }
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
        for record in self.operations.values_mut() {
            if record.state == OperationState::Active && record.start_revision != self.revision {
                record.token.cancel();
                record.state = OperationState::Cancelled;
            }
        }
    }

    /// Accept an asynchronous action. The returned envelope is only an
    /// acknowledgement; it is never the final operation result.
    pub fn begin_operation(&mut self, kind: &str, source: Option<&str>) -> Json {
        self.prune_operations();
        self.bump_revision();
        let operation_id = nx_vault::random_hex(16);
        let record = OperationRecord {
            kind: kind.to_owned(),
            token: CancelToken::new(operation_id.clone()),
            source: source.map(str::to_owned),
            start_revision: self.revision,
            started_at_ms: self.ports.clock.monotonic_ms(),
            state: OperationState::Active,
        };
        self.operations.insert(operation_id.clone(), record);
        self.operation_order.push(operation_id.clone());
        self.last_operation_id = Some(operation_id.clone());
        self.prune_operations();
        let source_value = source.map(Json::from).unwrap_or(Json::Null);
        Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(true)),
            ("operation_id", Json::from(operation_id)),
            ("source", source_value),
        ])
    }

    fn prune_operations(&mut self) {
        self.expire_operations();
        while self.operation_order.len() > MAX_TRACKED_OPERATIONS {
            let Some(oldest) = self.operation_order.first().cloned() else {
                break;
            };
            if let Some(record) = self.operations.get(&oldest) {
                if record.state == OperationState::Active {
                    record.token.cancel();
                }
            }
            self.operation_order.remove(0);
            self.operations.remove(&oldest);
        }
    }

    /// Number of operation records retained for duplicate detection and
    /// cancellation outcomes. Always bounded by `MAX_TRACKED_OPERATIONS`.
    pub fn tracked_operations(&self) -> usize {
        self.operations.len()
    }

    /// Expire active and finished operation records older than the TTL.
    /// Active tokens are cancelled before their records are evicted.
    pub fn expire_operations(&mut self) -> usize {
        let now = self.ports.clock.monotonic_ms();
        let mut expired = Vec::new();
        for (operation_id, record) in &mut self.operations {
            if now.saturating_sub(record.started_at_ms) >= OPERATION_TTL_MS {
                if record.state == OperationState::Active {
                    record.token.cancel();
                    record.state = OperationState::Cancelled;
                }
                expired.push(operation_id.clone());
            }
        }
        for operation_id in &expired {
            self.operations.remove(operation_id);
        }
        if !expired.is_empty() {
            self.operation_order
                .retain(|operation_id| self.operations.contains_key(operation_id));
        }
        expired.len()
    }

    pub fn operation_token(&self, operation_id: &str) -> Option<CancelToken> {
        self.operations
            .get(operation_id)
            .map(|record| record.token.clone())
    }

    pub fn operation_kind(&self, operation_id: &str) -> Option<&str> {
        self.operations
            .get(operation_id)
            .map(|record| record.kind.as_str())
    }

    pub fn operation_source(&self, operation_id: &str) -> Option<&str> {
        self.operations
            .get(operation_id)
            .and_then(|record| record.source.as_deref())
    }

    pub fn is_operation_cancelled(&self, operation_id: &str) -> Option<bool> {
        self.operations
            .get(operation_id)
            .map(|record| record.token.is_cancelled())
    }

    /// Cancel one operation. Repeated cancellation is an explicit idempotent
    /// outcome rather than a second state change.
    pub fn cancel_operation(&mut self, operation_id: &str) -> CancelOutcome {
        self.expire_operations();
        let outcome = match self.operations.get_mut(operation_id) {
            None => return CancelOutcome::NotFound,
            Some(record) => match record.state {
                OperationState::Cancelled => CancelOutcome::AlreadyCancelled,
                OperationState::Completed => CancelOutcome::AlreadyFinished,
                OperationState::Active => {
                    record.token.cancel();
                    record.state = OperationState::Cancelled;
                    CancelOutcome::Cancelled
                }
            },
        };
        if outcome == CancelOutcome::Cancelled {
            self.bump_revision();
            self.prune_operations();
        }
        outcome
    }

    /// Apply the final result of an asynchronous operation. Results are
    /// accepted only for the matching id, at its exact start revision, while
    /// the token is uncancelled and the operation has not finished.
    pub fn complete_operation(
        &mut self,
        operation_id: &str,
        revision: u64,
        result: Json,
    ) -> Result<Json, StaleResult> {
        self.expire_operations();
        let current_revision = self.revision;
        let outcome = {
            let Some(record) = self.operations.get_mut(operation_id) else {
                return Err(StaleResult::UnknownOperation);
            };
            match record.state {
                OperationState::Cancelled => Err(StaleResult::Cancelled),
                OperationState::Completed => Err(StaleResult::AlreadyCompleted),
                OperationState::Active => {
                    if record.token.is_cancelled() {
                        record.state = OperationState::Cancelled;
                        Err(StaleResult::Cancelled)
                    } else if revision != current_revision || revision != record.start_revision {
                        record.token.cancel();
                        record.state = OperationState::Cancelled;
                        Err(StaleResult::StaleRevision {
                            expected: current_revision,
                            got: revision,
                        })
                    } else {
                        record.state = OperationState::Completed;
                        Ok(())
                    }
                }
            }
        };
        match outcome {
            Ok(()) => {
                self.bump_revision();
                self.prune_operations();
                Ok(result)
            }
            Err(error) => {
                self.prune_operations();
                Err(error)
            }
        }
    }
}

fn error_result(error: &str) -> Json {
    Json::object([("ok", Json::Bool(false)), ("error", Json::from(error))])
}

fn field<'a>(entries: &'a [(String, Json)], name: &str) -> Option<&'a Json> {
    entries
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn scalar_copy(value: &Json) -> Option<Json> {
    match value {
        Json::Null | Json::Bool(_) | Json::Int(_) | Json::Float(_) | Json::Str(_) => {
            Some(value.clone())
        }
        _ => None,
    }
}

fn push_scalar(out: &mut Vec<(String, Json)>, entries: &[(String, Json)], name: &str) {
    if let Some(value) = field(entries, name).and_then(scalar_copy) {
        out.push((name.to_owned(), value));
    }
}

fn push_scalar_fields(out: &mut Vec<(String, Json)>, entries: &[(String, Json)], names: &[&str]) {
    for name in names {
        push_scalar(out, entries, name);
    }
}

fn project_array(value: &Json, project: fn(&Json) -> Option<Json>) -> Json {
    Json::Array(
        value
            .as_array()
            .map(|items| items.iter().filter_map(project).collect())
            .unwrap_or_default(),
    )
}

const USAGE_PLATFORMS: &[&str] = &[
    "codex",
    "antigravity",
    "dsh",
    "claude",
    "zcode",
    "opencode",
    "copilot",
    "gemini",
];
const USAGE_SUMMARY_SCALARS: &[&str] = &[
    "tokens",
    "reasoning",
    "input",
    "cached",
    "output",
    "undated",
    "cache_rate",
];
const USAGE_ROW_SCALARS: &[&str] = &[
    "id",
    "name",
    "label",
    "platform",
    "active",
    "archived",
    "included",
    "device_total",
    "cumulative_only",
    "route",
    "wallet_status",
    "wallet_at",
    "updated_at",
    "stale",
    "lifetime_tokens",
    "period_tokens",
];
const RESUME_GROUP_SCALARS: &[&str] = &[
    "id",
    "origin",
    "target",
    "intended_target",
    "verified_account",
    "scheduled_at",
    "updated_at",
    "phase",
    "total",
    "done",
    "failed",
    "blocked",
    "delegated",
    "waiting",
    "seen",
];
const RESUME_ITEM_SCALARS: &[&str] = &[
    "thread_id",
    "route",
    "revision",
    "state",
    "reason",
    "note",
    "title",
    "is_subagent",
    "parent_thread_id",
    "open_target",
    "retry_action",
    "can_ack",
    "intended_target",
    "verified_account",
    "account_unverified",
    "start_unverified",
];

fn is_identity_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn project_usage_report(value: &Json) -> Json {
    let Some(entries) = value.as_object() else {
        return empty_agent_usage_report();
    };
    let mut out = Vec::new();
    if let Some(available) = field(entries, "available").and_then(Json::as_object) {
        let mut projected = Vec::new();
        for platform in USAGE_PLATFORMS {
            if let Some(value) = field(available, platform).and_then(Json::as_bool) {
                projected.push(((*platform).to_owned(), Json::Bool(value)));
            }
        }
        out.push(("available".to_owned(), Json::Object(projected)));
    }
    if let Some(rows) = field(entries, "rows") {
        out.push(("rows".to_owned(), project_array(rows, project_usage_row)));
    }
    if let Some(stats) = field(entries, "stats") {
        if let Some(projected) = project_usage_stats(stats) {
            out.push(("stats".to_owned(), projected));
        }
    }
    if let Some(costs) = field(entries, "costs") {
        out.push(("costs".to_owned(), project_costs(costs)));
    }
    if let Some(pending) = field(entries, "pending").and_then(Json::as_bool) {
        out.push(("pending".to_owned(), Json::Bool(pending)));
    }
    push_scalar(&mut out, entries, "total_tokens");
    if let Some(daily) = field(entries, "daily") {
        out.push(("daily".to_owned(), project_daily(daily)));
    }
    if let Some(period) = field(entries, "period").and_then(project_period) {
        out.push(("period".to_owned(), period));
    }
    if let Some(device) = field(entries, "device_usage").and_then(project_usage_row) {
        out.push(("device_usage".to_owned(), device));
    }
    Json::Object(out)
}

fn append_usage_summary_fields(out: &mut Vec<(String, Json)>, entries: &[(String, Json)]) {
    push_scalar_fields(out, entries, USAGE_SUMMARY_SCALARS);
    for (name, projector) in [
        ("models", project_models as fn(&Json) -> Json),
        ("daily", project_daily),
        ("costs", project_costs),
    ] {
        if let Some(value) = field(entries, name) {
            out.push((name.to_owned(), projector(value)));
        }
    }
    if let Some(period) = field(entries, "period").and_then(project_period) {
        out.push(("period".to_owned(), period));
    }
}

fn project_usage_summary(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    append_usage_summary_fields(&mut out, entries);
    Some(Json::Object(out))
}

fn project_usage_row(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(&mut out, entries, USAGE_ROW_SCALARS);
    append_usage_summary_fields(&mut out, entries);
    if let Some(quota) = field(entries, "quota").and_then(project_quota) {
        out.push(("quota".to_owned(), quota));
    }
    if let Some(cumulative) = field(entries, "cumulative").and_then(project_usage_summary) {
        out.push(("cumulative".to_owned(), cumulative));
    }
    if let Some(balances) = field(entries, "balances") {
        out.push(("balances".to_owned(), project_balances(balances)));
    }
    if let Some(wallets) = field(entries, "wallets") {
        out.push(("wallets".to_owned(), project_wallets(wallets)));
    }
    Some(Json::Object(out))
}

fn project_usage_stats(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    for platform in USAGE_PLATFORMS {
        if let Some(summary) = field(entries, platform).and_then(project_usage_summary) {
            out.push(((*platform).to_owned(), summary));
        }
    }
    if let Some(accounts) = field(entries, "codex_accounts").and_then(Json::as_object) {
        let mut projected = Vec::new();
        for (key, value) in accounts {
            if is_identity_key(key) {
                if let Some(summary) = project_usage_summary(value) {
                    projected.push((key.clone(), summary));
                }
            }
        }
        out.push(("codex_accounts".to_owned(), Json::Object(projected)));
    }
    if let Some(models) = field(entries, "models") {
        out.push(("models".to_owned(), project_models(models)));
    }
    Some(Json::Object(out))
}

fn project_quota(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    if let Some(groups) = field(entries, "groups").and_then(Json::as_array) {
        let projected = groups
            .iter()
            .filter_map(|group| {
                let group = group.as_object()?;
                let mut out = Vec::new();
                push_scalar(&mut out, group, "name");
                if let Some(buckets) = field(group, "buckets").and_then(Json::as_array) {
                    let buckets = buckets
                        .iter()
                        .filter_map(|bucket| {
                            let bucket = bucket.as_object()?;
                            let mut out = Vec::new();
                            push_scalar_fields(
                                &mut out,
                                bucket,
                                &["window", "remaining_fraction", "reset_time"],
                            );
                            Some(Json::Object(out))
                        })
                        .collect();
                    out.push(("buckets".to_owned(), Json::Array(buckets)));
                }
                Some(Json::Object(out))
            })
            .collect();
        out.push(("groups".to_owned(), Json::Array(projected)));
    }
    push_scalar_fields(&mut out, entries, &["updated_at", "stale"]);
    Some(Json::Object(out))
}

fn project_costs(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(
                    &mut out,
                    entries,
                    &[
                        "currency",
                        "price_version",
                        "millionth_amount",
                        "millionth_min",
                        "amount",
                        "amount_min",
                        "amount_max",
                        "pricing_status",
                    ],
                );
                if let Some(models) = field(entries, "unpriced_models").and_then(Json::as_array) {
                    out.push((
                        "unpriced_models".to_owned(),
                        Json::Array(
                            models
                                .iter()
                                .filter_map(|model| model.as_str().map(Json::from))
                                .collect(),
                        ),
                    ));
                }
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_models(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["name", "tokens"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_daily(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["date", "tokens", "complete"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_period(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(
        &mut out,
        entries,
        &["start", "end", "span_days", "recorded_tokens", "days"],
    );
    Some(Json::Object(out))
}

fn project_balances(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["currency", "amount"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_wallets(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(
                    &mut out,
                    entries,
                    &["kind", "currency", "amount", "status", "updated_at"],
                );
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_resume_item(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(&mut out, entries, RESUME_ITEM_SCALARS);
    Some(Json::Object(out))
}

fn project_resume_details(value: &Json) -> Json {
    let Some(groups) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        groups
            .iter()
            .filter_map(|group| {
                let entries = group.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, RESUME_GROUP_SCALARS);
                let items = field(entries, "items")
                    .and_then(Json::as_array)
                    .map(|items| items.iter().filter_map(project_resume_item).collect())
                    .unwrap_or_default();
                out.push(("items".to_owned(), Json::Array(items)));
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn error_result_with_method(error: &str, method: &str) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("error", Json::from(error)),
        ("method", Json::from(method)),
    ])
}
