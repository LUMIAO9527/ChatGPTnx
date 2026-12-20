//! Error taxonomy, bounded exponential backoff and recheck scheduling.
use crate::model::{is_recheck, note, ReasonCode, STALE_CODE};
use nx_vault::json::Json;
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Excluded(String),
    SourceCredentialsPending(String),
    QueuePending {
        session: String,
        epoch: String,
        fence: i64,
    },
    ScopeUnavailable,
    SqliteBusy,
    SqliteError(String),
    Io(String),
    Schema(String),
    Blocked(String),
    TransitionPending(String),
    SourceChanged(String),
}

impl Failure {
    pub fn excluded(code: &str) -> Self {
        Self::Excluded(code.to_owned())
    }

    pub fn blocked(message: &str) -> Self {
        Self::Blocked(message.to_owned())
    }

    pub fn stale_role(role: &str) -> Self {
        Self::SourceCredentialsPending(role.to_owned())
    }

    pub fn queue_pending(session: &str, epoch: &str, fence: i64) -> Self {
        Self::QueuePending {
            session: session.to_owned(),
            epoch: epoch.to_owned(),
            fence,
        }
    }

    pub fn is_excluded(&self) -> bool {
        matches!(
            self,
            Self::Excluded(_) | Self::SourceCredentialsPending(_) | Self::QueuePending { .. }
        )
    }

    pub fn code(&self) -> String {
        match self {
            Self::Excluded(code) => code.clone(),
            Self::SourceCredentialsPending(_) => STALE_CODE.to_owned(),
            Self::QueuePending { .. } => ReasonCode::OrcaQueuePending.as_str().to_owned(),
            Self::ScopeUnavailable | Self::SqliteBusy => {
                ReasonCode::OrcaUnavailable.as_str().to_owned()
            }
            Self::Blocked(message)
            | Self::TransitionPending(message)
            | Self::SourceChanged(message) => ReasonCode::from_code(message)
                .map(|code| code.as_str().to_owned())
                .unwrap_or_else(|| ReasonCode::Unknown.as_str().to_owned()),
            Self::SqliteError(detail) => {
                let lower = detail.to_lowercase();
                if lower.contains("no such") || lower == "malformed json" {
                    ReasonCode::OrcaSchemaDrift.as_str().to_owned()
                } else {
                    ReasonCode::Unknown.as_str().to_owned()
                }
            }
            Self::Io(_) | Self::Schema(_) => ReasonCode::Unknown.as_str().to_owned(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Excluded(code) => write!(f, "{code}"),
            Self::SourceCredentialsPending(role) => write!(f, "{STALE_CODE} ({role})"),
            Self::QueuePending { .. } => f.write_str("orca_queue_pending"),
            Self::ScopeUnavailable => f.write_str("orca_unavailable"),
            Self::SqliteBusy => f.write_str("database is locked"),
            Self::SqliteError(detail) => f.write_str(detail),
            Self::Io(detail) => f.write_str(detail),
            Self::Schema(detail) => f.write_str(detail),
            Self::Blocked(message)
            | Self::TransitionPending(message)
            | Self::SourceChanged(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Failure {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinuationError {
    Store(String),
    Blocked(String),
    SourceChanged(String),
    TransitionPending(String),
    Excluded(String),
}

impl ContinuationError {
    pub fn store(error: impl fmt::Display) -> Self {
        Self::Store(error.to_string())
    }

    pub fn failure(&self) -> Failure {
        match self {
            Self::Store(message) | Self::Blocked(message) => Failure::Blocked(message.clone()),
            Self::SourceChanged(message) => Failure::SourceChanged(message.clone()),
            Self::TransitionPending(message) => Failure::TransitionPending(message.clone()),
            Self::Excluded(code) => Failure::Excluded(code.clone()),
        }
    }
}

impl fmt::Display for ContinuationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(message)
            | Self::Blocked(message)
            | Self::SourceChanged(message)
            | Self::TransitionPending(message)
            | Self::Excluded(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ContinuationError {}

impl From<nx_vault::Error> for ContinuationError {
    fn from(error: nx_vault::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// Mirror of `_reason(exc, channel)`.
pub fn reason_of(failure: &Failure, channel: Option<&str>) -> String {
    if matches!(failure, Failure::ScopeUnavailable | Failure::SqliteBusy) {
        return ReasonCode::OrcaUnavailable.as_str().to_owned();
    }
    if let Failure::SqliteError(detail) = failure {
        let lower = detail.to_lowercase();
        if lower.contains("no such") || lower == "malformed json" {
            return ReasonCode::OrcaSchemaDrift.as_str().to_owned();
        }
    }
    if channel == Some("orca")
        && !failure.is_excluded()
        && !matches!(
            failure,
            Failure::Blocked(_) | Failure::TransitionPending(_) | Failure::SourceChanged(_)
        )
    {
        return ReasonCode::OrcaAdapterError.as_str().to_owned();
    }
    let code = failure.code();
    if ReasonCode::from_code(&code).is_some() {
        code
    } else {
        ReasonCode::Unknown.as_str().to_owned()
    }
}

/// Mirror of `_source_reason(error, channel, reason)`.
pub fn source_reason(failure: &Failure, channel: Option<&str>, reason: &str) -> String {
    if failure.is_excluded() {
        return if reason != "unknown" {
            reason.to_owned()
        } else {
            ReasonCode::SourceUnverified.as_str().to_owned()
        };
    }
    if matches!(
        failure,
        Failure::Blocked(_) | Failure::TransitionPending(_) | Failure::SourceChanged(_)
    ) {
        return if matches!(failure, Failure::SourceChanged(_)) {
            ReasonCode::SourceChanged.as_str().to_owned()
        } else {
            ReasonCode::SourceUnverified.as_str().to_owned()
        };
    }
    if matches!(
        failure,
        Failure::ScopeUnavailable | Failure::Io(_) | Failure::SqliteBusy
    ) {
        return if channel == Some("orca") {
            ReasonCode::OrcaUnavailable.as_str().to_owned()
        } else {
            ReasonCode::SourceUnavailable.as_str().to_owned()
        };
    }
    if matches!(failure, Failure::Schema(_)) || reason == "orca_schema_drift" {
        return if channel == Some("orca") {
            ReasonCode::OrcaSchemaDrift.as_str().to_owned()
        } else {
            ReasonCode::SourceSchemaDrift.as_str().to_owned()
        };
    }
    ReasonCode::SourceUnverified.as_str().to_owned()
}

fn model_note(reason: &str) -> Option<&'static str> {
    if reason == "unknown" {
        None
    } else {
        note(reason)
    }
}

/// Mirror of `explain(exc, reason)`.
pub fn explain(failure: &Failure, reason: &str) -> String {
    match failure {
        Failure::Blocked(message)
        | Failure::TransitionPending(message)
        | Failure::SourceChanged(message) => message.clone(),
        failure if failure.is_excluded() => model_note(reason)
            .unwrap_or("未确认 Orca 会话归属")
            .to_owned(),
        _ => model_note(reason).unwrap_or("未确认接续条件").to_owned(),
    }
}

/// Mirror of `_recheck(row, exc)`: bounded wait for recheckable Orca states.
pub fn recheck(row: &Json, failure: &Failure, now: f64) -> Option<Json> {
    if row.str_at("failure_kind") != Some("usage_limit") {
        return None;
    }
    let recheckable = matches!(failure, Failure::SqliteBusy)
        || matches!(failure, Failure::Excluded(code) if is_recheck(code));
    if !recheckable {
        return None;
    }
    let until = row
        .number_at("recheck_until")
        .filter(|value| *value != 0.0)
        .unwrap_or(now + 30.0);
    if now + 3.0 <= until {
        Some(Json::object([
            ("wake_at", Json::Float(now + 3.0)),
            ("recheck_until", Json::Float(until)),
        ]))
    } else {
        None
    }
}

/// Bounded exponential backoff for post-switch direct reviews.
#[derive(Debug, Clone, Default)]
pub struct ReviewAttempts {
    entries: HashMap<String, (f64, f64)>,
}

impl ReviewAttempts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prune(&mut self, active: &HashSet<String>) {
        self.entries.retain(|key, _| active.contains(key));
    }

    pub fn state(&self, key: &str) -> (f64, f64) {
        self.entries.get(key).copied().unwrap_or((3.0, 0.0))
    }

    pub fn due(&self, key: &str, now: f64) -> bool {
        now >= self.state(key).1
    }

    /// A recoverable failure schedules the next attempt after the *old* delay
    /// and doubles the stored delay, capped at 60 seconds.
    pub fn defer(&mut self, key: &str, old_delay: f64, now: f64) -> f64 {
        let next_delay = (old_delay * 2.0).min(60.0);
        self.entries
            .insert(key.to_owned(), (next_delay, now + old_delay));
        next_delay
    }

    pub fn defer_after_error(&mut self, key: &str, now: f64) -> f64 {
        let (delay, _) = self.state(key);
        self.defer(key, delay, now)
    }

    /// No owner can be inferred: re-evaluate at low frequency (60s).
    pub fn missed_index_retry(&mut self, key: &str, now: f64) {
        self.entries.insert(key.to_owned(), (60.0, now + 60.0));
    }

    pub fn delay(&self, key: &str) -> f64 {
        self.state(key).0
    }

    pub fn due_at(&self, key: &str) -> f64 {
        self.state(key).1
    }
}
