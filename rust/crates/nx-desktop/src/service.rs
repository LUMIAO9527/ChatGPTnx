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

const MAX_TRACKED_OPERATIONS: usize = 256;
const SECRET_FIELD_NAMES: &[&str] = &[
    "password",
    "secret",
    "exchange_code",
    "exchange_url",
    "recovery_codes",
    "access_token",
    "refresh_token",
    "id_token",
    "authorization",
];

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
        sanitize_public_fields(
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
            ("resume", Json::Null),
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
        match self.ports.orca.resume_details() {
            Ok(value @ Json::Array(_)) => sanitize_public_fields(&value),
            Ok(_) | Err(_) => Json::Array(Vec::new()),
        }
    }

    pub fn chatgpt_status(&self) -> Json {
        Json::object([("running", Json::Bool(self.chatgpt_running()))])
    }

    fn resize_panel(&mut self, args: &[Json]) -> Json {
        let view = match args.first() {
            None => "home",
            Some(Json::Str(value)) => value.as_str(),
            Some(_) => return error_result("invalid_arguments"),
        };
        if !matches!(view, "home" | "workspace") {
            return error_result("invalid_view");
        }
        if self.ports.ui.resize_panel(view).is_err() {
            return error_result("ui_unavailable");
        }
        self.view = view.to_owned();
        self.revision = self.revision.saturating_add(1);
        Json::object([("ok", Json::Bool(true))])
    }

    fn native_appearance(&mut self, args: &[Json]) -> Json {
        let appearance = match args.first() {
            Some(Json::Str(value)) => value.clone(),
            _ => return error_result("invalid_arguments"),
        };
        let material = match args.get(1) {
            None => "glass".to_owned(),
            Some(Json::Str(value)) => value.clone(),
            Some(_) => return error_result("invalid_arguments"),
        };
        if !matches!(appearance.as_str(), "light" | "dark") {
            return error_result("invalid_appearance");
        }
        if !matches!(material.as_str(), "glass" | "solid") {
            return error_result("invalid_material");
        }
        if self
            .ports
            .ui
            .native_appearance(&appearance, &material)
            .is_err()
        {
            return error_result("ui_unavailable");
        }
        self.appearance = appearance;
        self.material = material;
        self.revision = self.revision.saturating_add(1);
        Json::object([("ok", Json::Bool(true))])
    }

    fn set_panel_focus_guard(&mut self, args: &[Json]) -> Json {
        if args.len() < 3 || args.len() > 4 {
            return error_result("invalid_arguments");
        }
        let add_account_open = match &args[0] {
            Json::Bool(value) => *value,
            _ => return error_result("invalid_arguments"),
        };
        let credentials_expanded = match &args[1] {
            Json::Bool(value) => *value,
            _ => return error_result("invalid_arguments"),
        };
        let revision = match &args[2] {
            Json::Int(value) => *value,
            _ => return error_result("invalid_arguments"),
        };
        let remote_open = match args.get(3) {
            None => false,
            Some(Json::Bool(value)) => *value,
            Some(_) => return error_result("invalid_arguments"),
        };
        if revision <= self.focus_guard.revision {
            return Json::object([
                ("ok", Json::Bool(true)),
                ("applied", Json::Bool(false)),
                ("revision", Json::Int(self.focus_guard.revision)),
            ]);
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
            return error_result("ui_unavailable");
        }
        self.focus_guard = FocusGuard {
            add_account_open,
            credentials_expanded,
            remote_open,
            revision,
        };
        self.revision = self.revision.saturating_add(1);
        Json::object([
            ("ok", Json::Bool(true)),
            ("applied", Json::Bool(true)),
            ("revision", Json::Int(revision)),
        ])
    }

    fn hide(&mut self, args: &[Json]) -> Json {
        let reason = match args.first() {
            None => "user",
            Some(Json::Str(value)) if !value.is_empty() && value.len() <= 64 => value.as_str(),
            Some(_) => return error_result("invalid_arguments"),
        };
        if self.ports.ui.hide(reason).is_err() {
            return error_result("ui_unavailable");
        }
        self.hidden_reason = Some(reason.to_owned());
        self.revision = self.revision.saturating_add(1);
        Json::object([("ok", Json::Bool(true))])
    }

    fn quit(&mut self) -> Json {
        if self.ports.ui.quit().is_err() {
            return error_result("ui_unavailable");
        }
        self.quitting = true;
        self.revision = self.revision.saturating_add(1);
        Json::object([("ok", Json::Bool(true))])
    }

    /// Dispatch one allow-listed method with already-resolved positional args.
    pub fn dispatch(&mut self, method: &str, args: &[Json]) -> Json {
        match method {
            "get_data" => {
                let initial = match args.first() {
                    None => false,
                    Some(Json::Bool(value)) => *value,
                    Some(_) => return error_result("invalid_arguments"),
                };
                self.get_data(initial)
            }
            "get_diagnostics" => self.get_diagnostics(),
            "get_resume_details" => self.get_resume_details(),
            "chatgpt_status" => self.chatgpt_status(),
            "resize_panel" => self.resize_panel(args),
            "native_appearance" => self.native_appearance(args),
            "set_panel_focus_guard" => self.set_panel_focus_guard(args),
            "hide" => self.hide(args),
            "quit" => self.quit(),
            other => {
                if bridge::method_spec(other).is_none() {
                    error_result_with_method("unknown_method", other)
                } else {
                    error_result_with_method("unavailable_in_stage", other)
                }
            }
        }
    }

    /// Accept an asynchronous action. The returned envelope is only an
    /// acknowledgement; it is never the final operation result.
    pub fn begin_operation(&mut self, kind: &str, source: Option<&str>) -> Json {
        let operation_id = nx_vault::random_hex(16);
        self.revision = self.revision.saturating_add(1);
        let record = OperationRecord {
            kind: kind.to_owned(),
            token: CancelToken::new(operation_id.clone()),
            source: source.map(str::to_owned),
            start_revision: self.revision,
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
        while self.operation_order.len() > MAX_TRACKED_OPERATIONS {
            let Some(oldest) = self.operation_order.first().cloned() else {
                break;
            };
            if self
                .operations
                .get(&oldest)
                .is_some_and(|record| record.state == OperationState::Active)
            {
                break;
            }
            self.operation_order.remove(0);
            self.operations.remove(&oldest);
        }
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
            self.revision = self.revision.saturating_add(1);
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
        let Some(record) = self.operations.get_mut(operation_id) else {
            return Err(StaleResult::UnknownOperation);
        };
        match record.state {
            OperationState::Cancelled => return Err(StaleResult::Cancelled),
            OperationState::Completed => return Err(StaleResult::AlreadyCompleted),
            OperationState::Active => {
                if record.token.is_cancelled() {
                    record.state = OperationState::Cancelled;
                    return Err(StaleResult::Cancelled);
                }
                if revision != self.revision || revision != record.start_revision {
                    return Err(StaleResult::StaleRevision {
                        expected: self.revision,
                        got: revision,
                    });
                }
                record.state = OperationState::Completed;
            }
        }
        self.revision = self.revision.saturating_add(1);
        Ok(result)
    }
}

fn error_result(error: &str) -> Json {
    Json::object([("ok", Json::Bool(false)), ("error", Json::from(error))])
}

fn sanitize_public_fields(value: &Json) -> Json {
    match value {
        Json::Object(entries) => Json::Object(
            entries
                .iter()
                .filter(|(key, _)| !SECRET_FIELD_NAMES.contains(&key.as_str()))
                .map(|(key, child)| (key.clone(), sanitize_public_fields(child)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.iter().map(sanitize_public_fields).collect()),
        other => other.clone(),
    }
}

fn error_result_with_method(error: &str, method: &str) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("error", Json::from(error)),
        ("method", Json::from(method)),
    ])
}
