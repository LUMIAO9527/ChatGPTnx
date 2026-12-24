//! Single continuation ownership classifier shared by ingestion and dispatch.
//!
//! Owner mandate: ONLY Orca-managed child tasks (`structworker` / active
//! `dispatch_contexts` assignee) stay native to Orca. Unknown dispatch
//! ownership fails closed as `Ownership::Unknown` (`orca_dispatch_unknown`).
//! Everything else — `local_bot_home`, `bot_thread`, `external_bot_thread`
//! without active managed dispatch, `ordinary_chat`, background, desktop and
//! CLI — is owned and resumed by NX.
use crate::model::{Ownership, ReasonCode, NATIVE_ROLES, NX_ORCA_ROLES};
use nx_vault::json::Json;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnershipDecision {
    pub ownership: Ownership,
    pub role: Option<String>,
    pub reason: Option<String>,
}

impl OwnershipDecision {
    pub fn is_native(&self) -> bool {
        self.ownership == Ownership::OrcaNative
    }

    pub fn is_unknown(&self) -> bool {
        self.ownership == Ownership::Unknown
    }
}

pub fn is_native_role(orca_role: Option<&str>) -> bool {
    orca_role.is_some_and(|role| NATIVE_ROLES.contains(&role))
}

pub fn is_nx_orca_role(orca_role: Option<&str>) -> bool {
    orca_role.is_some_and(|role| NX_ORCA_ROLES.contains(&role))
}

/// Classify continuation ownership for any route and Orca role.
pub fn classify_ownership(route: Option<&str>, orca_role: Option<&str>) -> OwnershipDecision {
    if route == Some("orca") {
        if orca_role == Some("terminated_structworker") {
            return OwnershipDecision {
                ownership: Ownership::TerminatedDispatch,
                role: orca_role.map(str::to_owned),
                reason: Some(ReasonCode::OrcaDispatchEnded.as_str().to_owned()),
            };
        }
        if is_native_role(orca_role) {
            return OwnershipDecision {
                ownership: Ownership::OrcaNative,
                role: orca_role.map(str::to_owned),
                reason: Some(ReasonCode::OwnedByOrcaNative.as_str().to_owned()),
            };
        }
        if is_nx_orca_role(orca_role) {
            return OwnershipDecision {
                ownership: Ownership::Nx,
                role: orca_role.map(str::to_owned),
                reason: None,
            };
        }
        return OwnershipDecision {
            ownership: Ownership::Unknown,
            role: orca_role.map(str::to_owned),
            reason: Some(ReasonCode::OrcaDispatchUnknown.as_str().to_owned()),
        };
    }
    OwnershipDecision {
        ownership: Ownership::Nx,
        role: None,
        reason: None,
    }
}

pub fn is_orca_originator(info: Option<&Json>) -> bool {
    info.and_then(|value| value.str_at("originator"))
        .is_some_and(|originator| originator.to_lowercase().starts_with("orca"))
}

pub const ACTIVE_DISPATCH: [&str; 3] = ["pending", "dispatched", "circuit_broken"];
pub const TERMINAL_DISPATCH: [&str; 7] = [
    "completed",
    "failed",
    "cancelled",
    "canceled",
    "stopped",
    "abandoned",
    "done",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchOwnership {
    Managed,
    Inactive,
    Terminated,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DispatchContextRow {
    pub status: String,
    pub completed_at: Option<f64>,
}

/// Pure port of `orca_contract.dispatch_ownership`.
pub fn dispatch_ownership(rows: &[DispatchContextRow]) -> DispatchOwnership {
    if rows.is_empty() {
        return DispatchOwnership::Inactive;
    }
    if rows
        .iter()
        .any(|row| row.completed_at.is_none() && ACTIVE_DISPATCH.contains(&row.status.as_str()))
    {
        return DispatchOwnership::Managed;
    }
    if rows
        .iter()
        .any(|row| row.completed_at.is_none() && !TERMINAL_DISPATCH.contains(&row.status.as_str()))
    {
        return DispatchOwnership::Unknown;
    }
    DispatchOwnership::Terminated
}

/// Read-only lookup surface supplied by the native Orca state reader.
pub trait OrcaDispatchSource {
    fn submission_session(&self, thread_id: &str, turn_id: &str) -> Option<String>;
    fn dispatch_ownership(&self, session_id: &str) -> Option<DispatchOwnership>;
}

/// Resolve factual Orca dispatch ownership from a read-only source.
///
/// Returns `structworker` for active dispatches, `terminated_structworker` for
/// ended assignments, a known NX role when no dispatch exists, and `unknown`
/// on any missing/ambiguous binding or read error (fail-closed).
pub fn resolve_orca_role(
    source: &dyn OrcaDispatchSource,
    thread_id: Option<&str>,
    turn_id: Option<&str>,
    explicit_role: Option<&str>,
) -> String {
    let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) else {
        return "unknown".to_owned();
    };
    if thread_id.is_empty() || turn_id.is_empty() {
        return "unknown".to_owned();
    }
    let Some(session) = source.submission_session(thread_id, turn_id) else {
        return "unknown".to_owned();
    };
    match source.dispatch_ownership(&session) {
        Some(DispatchOwnership::Managed) => "structworker".to_owned(),
        Some(DispatchOwnership::Terminated) => "terminated_structworker".to_owned(),
        Some(DispatchOwnership::Inactive) => {
            if is_nx_orca_role(explicit_role) {
                explicit_role.unwrap_or("ordinary_chat").to_owned()
            } else {
                "ordinary_chat".to_owned()
            }
        }
        _ => "unknown".to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitEvents {
    pub owned: Vec<usize>,
    pub unknown: Vec<usize>,
    pub nx_events: Vec<usize>,
}

/// Split Orca quota events at ingestion strictly by the single ownership rule.
///
/// `events` are JSON event objects (`thread_id`, `failure_kind`), and
/// `originator_of` resolves the task metadata originator for a thread.
pub fn split_client_owned_events(
    events: &[Json],
    originator_of: &dyn Fn(&str) -> bool,
    _has_takeover: bool,
    _selection_source: &str,
    resolve_role: &dyn Fn(&Json) -> String,
) -> SplitEvents {
    let candidates: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.str_at("failure_kind") == Some("usage_limit")
                && event.str_at("thread_id").is_some_and(originator_of)
        })
        .map(|(index, _)| index)
        .collect();
    if candidates.is_empty() {
        return SplitEvents {
            owned: Vec::new(),
            unknown: Vec::new(),
            nx_events: (0..events.len()).collect(),
        };
    }
    // Dispatch ownership is authoritative for every credential selection
    // mode: managed/non-managed selection never changes who owns the turn.
    let mut owned = Vec::new();
    let mut unknown = Vec::new();
    let mut handled = vec![false; events.len()];
    for &index in &candidates {
        let decision = classify_ownership(Some("orca"), Some(&resolve_role(&events[index])));
        if decision.is_native() {
            owned.push(index);
            handled[index] = true;
        } else if decision.is_unknown() {
            unknown.push(index);
            handled[index] = true;
        } else if decision.ownership == Ownership::TerminatedDispatch {
            handled[index] = true;
        }
    }
    let nx_events = (0..events.len()).filter(|&index| !handled[index]).collect();
    SplitEvents {
        owned,
        unknown,
        nx_events,
    }
}
