//! Switch-fact tracking, pre-switch pending state and post-switch guards.
//!
//! Ports the exact `#133` invariants from `continuation/scheduler.py` and
//! `adapters/orca.py`:
//! - fast-path switch commits are decoupled from per-session owner proof;
//! - unconfirmed source credentials stay pending (`queued`/`delegated`), never
//!   prematurely blocked as "未发送";
//! - post-switch guards require strict target-owner evidence and reject
//!   same-byte rollback by comparing the live `auth.json` mtime fence.
use crate::model::{
    delegated_changes, invalid_detection, is_review_retry, is_review_source, is_switch_source,
    note, strictly_after, truthy_at, SwitchFact, LEGACY_NATIVE_NOTE, STALE_CODE,
};
use crate::ownership::{classify_ownership, is_native_role, is_nx_orca_role};
use crate::policy::{ContinuationError, Failure, ReviewAttempts};
use nx_vault::credential::{live_credential, CredentialFacts};
use nx_vault::json::Json;
use std::collections::{HashMap, HashSet};

fn truthy_any(row: &Json, keys: &[&str]) -> bool {
    keys.iter().any(|key| truthy_at(row, key))
}

fn nonempty_at<'a>(row: &'a Json, key: &str) -> Option<&'a str> {
    row.str_at(key).filter(|value| !value.is_empty())
}

fn json_str_vec(values: &[&str]) -> HashSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub fn pending_credentials(row: &Json) -> bool {
    if row.str_at("route") != Some("orca")
        || row.str_at("failure_kind") != Some("usage_limit")
        || truthy_at(row, "target")
    {
        return false;
    }
    let state = row.str_at("state").unwrap_or("");
    let native_delegated = state == "delegated" && is_native_role(row.str_at("orca_role"));
    (matches!(state, "queued" | "blocked") && row.str_at("reason") == Some(STALE_CODE))
        || native_delegated
}

/// True when the observed failure happened after the last committed switch.
pub fn after_origin_commit(row: &Json, last: Option<&SwitchFact>) -> bool {
    let Some(last) = last else {
        return true;
    };
    if row.str_at("origin_auth_sha") != Some(last.target_auth_sha.as_str()) {
        return true;
    }
    strictly_after(row.number_at("started_at"), Some(last.switch_at))
}

/// A late-arriving row detected inside `[switch_started_at, switch_at]`.
pub fn late_switch_row(row: &Json, fact: &SwitchFact) -> bool {
    let observed = row
        .number_at("detected_at")
        .or_else(|| row.number_at("created_at"));
    match (observed, fact.switch_started_at) {
        (Some(observed), Some(started)) => started < observed && observed <= fact.switch_at,
        _ => false,
    }
}

/// Direct post-switch review opt-in changes; `None` when not eligible.
pub fn direct_review(row: &Json, now: f64) -> Option<Json> {
    if row.str_at("route") != Some("orca")
        || row.str_at("failure_kind") != Some("usage_limit")
        || !row.str_at("source").is_some_and(is_review_source)
        || !truthy_at(row, "operation_id")
        || (truthy_at(row, "crossed") && !truthy_at(row, "missed_operation"))
        || truthy_any(
            row,
            &[
                "claim",
                "linked",
                "unresolved",
                "hidden",
                "require_cancel",
                "retry_until",
                "queue_watch",
            ],
        )
    {
        return None;
    }
    let operation = nonempty_at(row, "missed_operation")
        .or_else(|| nonempty_at(row, "operation_id"))?
        .to_owned();
    Some(Json::object([
        ("review_operation", Json::from(operation)),
        ("review_after", Json::Float(now + 3.0)),
        ("review_direct", Json::Bool(true)),
        ("paused", Json::Bool(false)),
    ]))
}

/// Apply a committed switch fact to a queued row (or block/delegate it).
pub fn ready_account(row: &mut Json, fact: &SwitchFact, now: f64) {
    let route_orca = row.str_at("route") == Some("orca");
    let usage_limit = row.str_at("failure_kind") == Some("usage_limit");
    if !fact.enabled || (fact.balance && !(route_orca && usage_limit)) {
        let changes = Json::object([
            ("state", Json::from("blocked")),
            ("note", Json::from("未启用本次接续")),
        ]);
        crate::model::stamp_json(row, &changes, now);
        return;
    }
    for (key, value) in fact.to_json().as_object().unwrap_or(&[]) {
        if !matches!(key.as_str(), "models" | "balance" | "enabled") {
            row.set(key, value.clone());
        }
    }
    if route_orca && truthy_at(row, "orca_asleep") {
        let mut changes = Json::object([
            ("state", Json::from("blocked")),
            ("reason", Json::from("orca_sleeping")),
            (
                "note",
                Json::from(note("orca_sleeping").unwrap_or("Orca 工作区已睡眠，等待唤醒")),
            ),
        ]);
        if let Some(review) = direct_review(row, now) {
            for (key, value) in review.as_object().unwrap_or(&[]) {
                changes.set(key, value.clone());
            }
        }
        crate::model::stamp_json(row, &changes, now);
        return;
    }
    let decision = classify_ownership(
        if route_orca {
            Some("orca")
        } else {
            row.str_at("route")
        },
        row.str_at("orca_role"),
    );
    if decision.is_native() {
        let changes = delegated_changes();
        crate::model::stamp_json(row, &changes, now);
        return;
    }
    if decision.ownership == crate::model::Ownership::TerminatedDispatch {
        let reason = "orca_dispatch_ended";
        let changes = Json::object([
            ("state", "skipped".into()),
            ("reason", reason.into()),
            ("note", note(reason).unwrap_or(reason).into()),
            ("wake_at", 0.into()),
            ("recheck_until", 0.into()),
            ("retry_until", 0.into()),
        ]);
        crate::model::stamp_json(row, &changes, now);
        return;
    }
    if decision.is_unknown() {
        let changes = Json::object([
            ("state", Json::from("blocked")),
            ("reason", Json::from("orca_dispatch_unknown")),
            (
                "note",
                Json::from(note("orca_dispatch_unknown").unwrap_or("未确认 Orca 派工结构")),
            ),
            ("wake_at", Json::Int(0)),
            ("recheck_until", Json::Int(0)),
            ("retry_until", Json::Int(0)),
        ]);
        crate::model::stamp_json(row, &changes, now);
        return;
    }
    let changes = Json::object([
        ("state", Json::from("queued")),
        ("note", Json::from("等待接续")),
        ("reason", Json::Null),
        ("wake_at", Json::Int(0)),
        ("recheck_until", Json::Int(0)),
        ("retry_until", Json::Int(0)),
    ]);
    crate::model::stamp_json(row, &changes, now);
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OwnerEvidence {
    pub dispatch_fence: Option<i64>,
    pub runtime: Option<i64>,
    pub claim_status: Option<String>,
    pub unreconciled: Option<bool>,
    pub owner_start_ms: Option<i64>,
    pub launched_fence: Option<i64>,
    pub launched_route: Option<String>,
    pub auth_mtime_ms: Option<i64>,
}

/// Strict proof that the old Orca process started before the commit fence and
/// was bound to the current `auth.json` mtime (same-byte rollbacks fail).
pub fn prove_old_process(
    evidence: Option<&OwnerEvidence>,
    last: &SwitchFact,
    switches: &[SwitchFact],
    latest_commit: Option<i64>,
) -> bool {
    let Some(evidence) = evidence else {
        return false;
    };
    let Some(start) = evidence.owner_start_ms else {
        return false;
    };
    if !(1_000_000_000_000..10_000_000_000_000).contains(&start) {
        return false;
    }
    let Some(runtime) = evidence.runtime.filter(|value| *value > 0) else {
        return false;
    };
    if evidence.dispatch_fence != Some(runtime)
        || evidence.launched_fence != Some(runtime)
        || evidence.claim_status.as_deref() != Some("live")
        || evidence.unreconciled != Some(false)
        || evidence.launched_route.as_deref() != Some("system")
    {
        return false;
    }
    let commit = last.commit_fence;
    if start >= commit {
        return false;
    }
    if switches.len() >= 2 && start <= switches[switches.len() - 2].commit_fence {
        return false;
    }
    let Some(auth_mtime) = evidence.auth_mtime_ms else {
        return false;
    };
    if start >= auth_mtime {
        return false;
    }
    let latest = latest_commit.unwrap_or(commit);
    auth_mtime == latest
}

/// Port of `_missed_index`: locate the unique switch interval that crossed
/// this historical row, rejecting ambiguous or partially proven chains.
pub fn missed_index(row: &Json, switches: &[SwitchFact]) -> Option<usize> {
    let missed = row.get("missed_origin")?.as_array()?;
    if missed.len() != 3 {
        return None;
    }
    let origin = missed[0].as_str()?;
    let digest = missed[1].as_str()?;
    let blocked = missed[2].as_number()?;
    let pending = nonempty_at(row, "review_operation");
    let indices: Vec<usize> = switches
        .iter()
        .enumerate()
        .filter(|(index, fact)| {
            if let Some(pending) = pending {
                fact.operation_id == pending
            } else {
                fact.origin == origin
                    && fact.origin_auth_sha == digest
                    && index + 1 < switches.len()
                    && strictly_after(Some(blocked), Some(fact.switch_at))
                    && strictly_after(Some(switches[index + 1].switch_at), Some(blocked))
            }
        })
        .map(|(index, _)| index)
        .collect();
    if indices.len() != 1 {
        return None;
    }
    let index = indices[0];
    let first = &switches[index];
    if first.origin != origin || first.origin_auth_sha != digest {
        return None;
    }
    let start = row.number_at("started_at")?;
    let end = row.number_at("completed_at")?;
    let detected = row.number_at("detected_at")?;
    let began = first.switch_started_at?;
    let at = first.switch_at;
    if !(start > 0.0
        && start <= end
        && end <= detected
        && detected < began
        && began < at + 0.001
        && at < blocked)
    {
        return None;
    }
    if index + 1 < switches.len()
        && !strictly_after(Some(switches[index + 1].switch_at), Some(blocked))
    {
        return None;
    }
    let mut accounts: HashSet<String> = HashSet::from([origin.to_owned()]);
    let mut operations: HashSet<String> = HashSet::new();
    let mut hashes: HashSet<String> = HashSet::from([digest.to_owned()]);
    let mut previous: Option<&SwitchFact> = None;
    for fact in &switches[index..] {
        let sources: HashSet<String> = if pending.is_some() || previous.is_some() {
            json_str_vec(&crate::model::REVIEW_SOURCES)
        } else {
            json_str_vec(&["auto-limit"])
        };
        let strings_present = [
            fact.operation_id.as_str(),
            fact.origin.as_str(),
            fact.target.as_str(),
            fact.origin_auth_sha.as_str(),
            fact.target_auth_sha.as_str(),
            fact.expected_account_key.as_str(),
        ]
        .iter()
        .all(|value| !value.is_empty());
        if !sources.contains(&fact.source)
            || !fact.enabled
            || fact.balance
            || !strings_present
            || operations.contains(&fact.operation_id)
            || accounts.contains(&fact.target)
            || hashes.contains(&fact.target_auth_sha)
            || fact.switch_at != fact.commit_fence as f64 / 1000.0
        {
            return None;
        }
        if let Some(previous) = previous {
            if let Some(started) = fact.switch_started_at {
                if !(started.is_finite()
                    && previous.switch_at < started
                    && started < fact.switch_at + 0.001)
                {
                    return None;
                }
            }
            if previous.target != fact.origin
                || previous.target_auth_sha != fact.origin_auth_sha
                || previous.commit_fence >= fact.commit_fence
            {
                return None;
            }
        }
        accounts.insert(fact.target.clone());
        operations.insert(fact.operation_id.clone());
        hashes.insert(fact.target_auth_sha.clone());
        previous = Some(fact);
    }
    Some(index)
}

/// Carry an untouched quota failure across fully proven adjacent commits.
pub fn carry_queued(
    row: &mut Json,
    switches: &[SwitchFact],
    now: f64,
    consumed: &dyn Fn(&Json) -> bool,
) -> bool {
    if switches.len() < 2
        || row.str_at("failure_kind") != Some("usage_limit")
        || !matches!(row.str_at("route"), Some("cli" | "desktop" | "orca"))
        || (row.str_at("route") == Some("orca") && !is_nx_orca_role(row.str_at("orca_role")))
        || consumed(row)
        || truthy_any(
            row,
            &[
                "hidden",
                "paused",
                "claim",
                "require_cancel",
                "linked",
                "unresolved",
                "retry_until",
                "queue_watch",
                "reason",
            ],
        )
        || invalid_detection(row, now)
    {
        return false;
    }
    let previous = &switches[switches.len() - 2];
    let strings_match = [
        ("operation_id", previous.operation_id.as_str()),
        ("source", previous.source.as_str()),
        ("origin", previous.origin.as_str()),
        ("origin_auth_sha", previous.origin_auth_sha.as_str()),
        ("target", previous.target.as_str()),
        ("target_auth_sha", previous.target_auth_sha.as_str()),
        (
            "expected_account_key",
            previous.expected_account_key.as_str(),
        ),
    ]
    .iter()
    .all(|(key, value)| !value.is_empty() && row.str_at(key) == Some(*value));
    if !strings_match
        || previous.commit_fence == 0
        || row.int_at("commit_fence") != Some(previous.commit_fence)
    {
        return false;
    }
    let mut candidate = row.clone();
    if !truthy_at(row, "missed_operation") {
        let operation = row.str_at("operation_id").unwrap_or("");
        let origin = row.get("origin").cloned().unwrap_or(Json::Null);
        let digest = row.get("origin_auth_sha").cloned().unwrap_or(Json::Null);
        let updated = row.get("updated_at").cloned().unwrap_or(Json::Null);
        candidate.set("review_operation", Json::from(operation));
        candidate.set("missed_operation", Json::from(operation));
        candidate.set("missed_origin", Json::Array(vec![origin, digest, updated]));
    }
    let Some(index) = missed_index(&candidate, switches) else {
        return false;
    };
    if switches[index].operation_id != candidate.str_at("missed_operation").unwrap_or("") {
        return false;
    }
    candidate.set("crossed", Json::Bool(row.str_at("route") == Some("orca")));
    if let Some(last) = switches.last() {
        ready_account(&mut candidate, last, now);
    }
    *row = candidate;
    true
}

fn recovery_ready(
    row: &Json,
    switches: &[SwitchFact],
    fact: &SwitchFact,
    input: &CommitInput<'_>,
    live_digest: &str,
    consumed: &dyn Fn(&Json) -> bool,
) -> bool {
    let switch_started = input.switch_started_at.unwrap_or(fact.switch_at);
    let (Some(started), Some(completed), Some(detected)) = (
        row.number_at("started_at"),
        row.number_at("completed_at"),
        row.number_at("detected_at"),
    ) else {
        return false;
    };
    let prior = if switches.len() > 1 {
        switches[switches.len() - 2].switch_at
    } else {
        0.0
    };
    let bound = switch_started.min(fact.switch_at + 0.001);
    if !(prior < started
        && started <= completed
        && completed <= detected
        && detected <= bound
        && switch_started - completed <= 600.0)
    {
        return false;
    }
    if input.origin == input.target
        || input.before_auth_sha == live_digest
        || (input.balance && input.source != "manual")
    {
        return false;
    }
    if truthy_any(
        row,
        &[
            "hidden",
            "claim",
            "unresolved",
            "linked",
            "require_cancel",
            "queue_watch",
        ],
    ) {
        return false;
    }
    !consumed(row)
}

pub struct CommitInput<'a> {
    pub origin: &'a str,
    pub target: &'a str,
    pub source: &'a str,
    pub before_auth_sha: &'a str,
    pub expected_content_sha: Option<&'a str>,
    pub live: Option<&'a CredentialFacts>,
    pub wanted_account_key: Option<&'a str>,
    pub events: Option<&'a [Json]>,
    pub source_events: Option<&'a [Json]>,
    pub balance: bool,
    pub switch_started_at: Option<f64>,
    pub enabled: bool,
    pub operation_id: &'a str,
    pub now: f64,
    pub consumed: &'a dyn Fn(&Json) -> bool,
}

pub struct CommitResult {
    pub operation_id: String,
    pub fact: SwitchFact,
}

fn in_notes(code: &str) -> bool {
    code != "unknown" && note(code).is_some()
}

/// Apply one verified credential switch to the persisted document.
pub fn apply_commit(
    data: &mut Json,
    input: &CommitInput<'_>,
) -> Result<CommitResult, ContinuationError> {
    let facts = match (input.live, input.wanted_account_key) {
        (Some(facts), Some(expected_key)) if live_credential(facts, expected_key).is_ok() => facts,
        _ => {
            return Err(ContinuationError::Blocked(
                "切换后未确认目标凭据".to_owned(),
            ))
        }
    };
    let auth = facts.digest.clone();
    let content = facts.content.clone();
    if input.before_auth_sha.is_empty()
        || auth.is_empty()
        || content.is_empty()
        || input.expected_content_sha != Some(content.as_str())
    {
        return Err(ContinuationError::Blocked(
            "切换后未确认目标凭据".to_owned(),
        ));
    }
    let Some(expected_account_key) = facts.account_key.clone() else {
        return Err(ContinuationError::Blocked(
            "切换后未确认目标凭据".to_owned(),
        ));
    };
    let fence = facts.commit_fence();
    let models: Vec<Json> = input
        .events
        .unwrap_or(&[])
        .iter()
        .filter(|event| event.str_at("failure_kind") == Some("model_not_supported"))
        .filter_map(|event| {
            let thread_id = event.str_at("thread_id")?;
            let failure_kind = event.str_at("failure_kind")?;
            Some(Json::object([
                ("thread_id", Json::from(thread_id)),
                ("failure_kind", Json::from(failure_kind)),
            ]))
        })
        .collect();
    let fact = SwitchFact {
        operation_id: input.operation_id.to_owned(),
        origin: input.origin.to_owned(),
        target: input.target.to_owned(),
        source: input.source.to_owned(),
        origin_auth_sha: input.before_auth_sha.to_owned(),
        target_auth_sha: auth.clone(),
        switch_at: fence as f64 / 1000.0,
        commit_fence: fence,
        expected_account_key,
        balance: input.balance,
        models,
        enabled: input.enabled,
        switch_started_at: input.switch_started_at,
    };
    let mut switches = SwitchFact::from_switches(data);
    switches.push(fact.clone());
    data.set(
        "switches",
        Json::Array(switches.iter().map(SwitchFact::to_json).collect()),
    );

    let quota_only = input.source == "auto-limit" && input.events.is_none();
    let validated: Option<HashMap<(String, String), Json>> =
        if input.source == "auto-limit" || input.source_events.is_some() {
            let mut map = HashMap::new();
            for event in input.events.unwrap_or(&[]) {
                if let (Some(thread), Some(revision)) =
                    (event.str_at("thread_id"), event.str_at("revision"))
                {
                    map.insert((thread.to_owned(), revision.to_owned()), event.clone());
                }
            }
            Some(map)
        } else {
            None
        };
    let mut deferred: HashMap<(String, String), String> = HashMap::new();
    for event in input.source_events.unwrap_or(&[]) {
        if let (Some(thread), Some(revision), Some(reason)) = (
            event.str_at("thread_id"),
            event.str_at("revision"),
            event.str_at("review_reason"),
        ) {
            if in_notes(reason) {
                deferred.insert((thread.to_owned(), revision.to_owned()), reason.to_owned());
            }
        }
    }
    let triggered: Option<HashSet<String>> = input.source_events.map(|events| {
        events
            .iter()
            .filter_map(|event| event.str_at("thread_id").map(str::to_owned))
            .collect()
    });

    let entries = data
        .get("work")
        .and_then(Json::as_object)
        .map(<[(String, Json)]>::to_vec)
        .unwrap_or_default();
    let mut output = Vec::with_capacity(entries.len());
    for (thread, mut row) in entries {
        if !matches!(row, Json::Object(_)) {
            output.push((thread, row));
            continue;
        }
        let state = row.str_at("state").unwrap_or("").to_owned();
        let target_truthy = truthy_at(&row, "target");
        if state == "queued" && target_truthy {
            if !truthy_at(&row, "require_target_owner") {
                carry_queued(&mut row, &switches, input.now, input.consumed);
            }
            output.push((thread, row));
            continue;
        }
        if pending_credentials(&row)
            && row.str_at("origin") == Some(input.origin)
            && row.str_at("origin_auth_sha") == Some(input.before_auth_sha)
        {
            if recovery_ready(&row, &switches, &fact, input, &auth, input.consumed) {
                row.set("require_target_owner", Json::Bool(true));
                ready_account(&mut row, &fact, input.now);
            }
            output.push((thread, row));
            continue;
        }
        if quota_only {
            output.push((thread, row));
            continue;
        }
        if state == "queued"
            && !target_truthy
            && row.str_at("origin") == Some(input.origin)
            && row.str_at("origin_auth_sha") == Some(input.before_auth_sha)
        {
            if truthy_at(&row, "hidden") {
                output.push((thread, row));
                continue;
            }
            let revision = row.str_at("revision").unwrap_or("").to_owned();
            let checked = validated
                .as_ref()
                .and_then(|map| map.get(&(thread.clone(), revision.clone())));
            if let Some(checked) = checked {
                if let Some(role) = nonempty_at(checked, "orca_role") {
                    row.set("orca_role", Json::from(role));
                    row.set(
                        "orca_asleep",
                        Json::Bool(checked.bool_at("orca_asleep").unwrap_or(false)),
                    );
                }
            }
            if validated.is_some() && checked.is_none() {
                let key = (thread.clone(), revision.clone());
                if let Some(reason) = deferred.get(&key) {
                    let change = Json::object([
                        ("state", Json::from("blocked")),
                        ("reason", Json::from(reason)),
                        ("note", Json::from(note(reason).unwrap_or(""))),
                    ]);
                    let failure_kind = row.str_at("failure_kind").unwrap_or("");
                    let route = row.str_at("route").unwrap_or("");
                    if !is_review_retry(reason)
                        || failure_kind != "usage_limit"
                        || !matches!(route, "cli" | "desktop" | "orca")
                    {
                        crate::model::stamp_json(&mut row, &change, input.now);
                        output.push((thread, row));
                        continue;
                    }
                    let review = Json::object([
                        ("state", Json::from("blocked")),
                        ("reason", Json::from(reason)),
                        ("note", Json::from(note(reason).unwrap_or(""))),
                        ("review_operation", Json::from(&fact.operation_id)),
                        ("review_after", Json::Float(input.now + 3.0)),
                        (
                            "paused",
                            if input.source == "manual" {
                                Json::Bool(false)
                            } else {
                                row.get("paused").cloned().unwrap_or(Json::Null)
                            },
                        ),
                    ]);
                    crate::model::stamp_json(&mut row, &review, input.now);
                    output.push((thread, row));
                    continue;
                }
                let late = triggered
                    .as_ref()
                    .is_some_and(|threads| !threads.contains(&thread))
                    && !truthy_at(&row, "paused")
                    && late_switch_row(&row, &fact);
                if !late {
                    let change = Json::object([
                        ("state", Json::from("blocked")),
                        ("reason", Json::from("source_changed")),
                        ("note", Json::from("任务来源已变化")),
                    ]);
                    crate::model::stamp_json(&mut row, &change, input.now);
                    output.push((thread, row));
                    continue;
                }
            }
            ready_account(&mut row, &fact, input.now);
        }
        output.push((thread, row));
    }
    let mut work = Json::Object(Vec::new());
    for (thread, row) in output {
        work.set(&thread, row);
    }
    data.set("work", work);
    Ok(CommitResult {
        operation_id: fact.operation_id.clone(),
        fact,
    })
}

/// Guard for the final dispatch step: the live target credential must still
/// match both the byte digest and the commit fence (same-byte rollbacks fail).
pub fn dispatch_fence_guard(
    row: &Json,
    facts: Option<&CredentialFacts>,
    current_account: Option<&str>,
    switches: &[SwitchFact],
) -> Result<(), Failure> {
    dispatch_fence_guard_with_evidence(row, facts, current_account, switches, None)
}

/// Same final-dispatch guard, additionally proving target-owner process
/// evidence whenever the row carries `require_target_owner`.
///
/// This is a pre-send guard only: the post-send observing path legitimately
/// sees a released claim and is not gated here.
pub fn dispatch_fence_guard_with_evidence(
    row: &Json,
    facts: Option<&CredentialFacts>,
    current_account: Option<&str>,
    switches: &[SwitchFact],
    evidence: Option<&OwnerEvidence>,
) -> Result<(), Failure> {
    let target = row.str_at("target");
    if target.is_none() || current_account != target {
        return Err(Failure::blocked("发送条件已变化"));
    }
    let Some(facts) = facts else {
        return Err(Failure::blocked("发送条件已变化"));
    };
    if row.str_at("target_auth_sha") != Some(facts.digest.as_str()) {
        return Err(Failure::blocked("发送条件已变化"));
    }
    let limited = row.str_at("failure_kind") == Some("usage_limit");
    let fence_value = row.get("commit_fence");
    if limited || fence_value.is_some() {
        let last_fence = switches.last().map(|fact| fact.commit_fence);
        let fence = fence_value.and_then(Json::as_i64);
        if fence.is_none()
            || (limited && last_fence != fence)
            || facts.mtime_ms() != fence.unwrap_or(0)
        {
            return Err(Failure::excluded(STALE_CODE));
        }
    }
    if truthy_at(row, "require_target_owner") {
        let Some(last) = switches.last() else {
            return Err(Failure::blocked("未确认旧进程归属"));
        };
        if !prove_old_process(evidence, last, switches, Some(last.commit_fence)) {
            return Err(Failure::blocked("未确认旧进程归属"));
        }
    }
    Ok(())
}

/// Guard used before any send for a row carrying switch facts.
pub fn limit_switch(
    item: &mut Json,
    switches: &[SwitchFact],
    auth_mtime_ms: Option<i64>,
    evidence: Option<&OwnerEvidence>,
) -> Result<bool, Failure> {
    let last = switches.last();
    let source = item.str_at("source").unwrap_or("").to_owned();
    if source == "reset" {
        let matches = last.is_some_and(|last| {
            item.str_at("reset_operation") == Some(last.operation_id.as_str())
                && !last.operation_id.is_empty()
        });
        if !matches {
            return Err(Failure::blocked("未确认原账号"));
        }
        return Err(Failure::excluded("orca_reset_pending"));
    }
    let (Some(last), Some(origin), Some(target), Some(origin_sha), Some(target_sha)) = (
        last,
        nonempty_at(item, "origin"),
        nonempty_at(item, "target"),
        nonempty_at(item, "origin_auth_sha"),
        nonempty_at(item, "target_auth_sha"),
    ) else {
        return Err(Failure::blocked("未确认切换记录"));
    };
    if !is_switch_source(&source) || origin == target || origin_sha == target_sha || !last.enabled {
        return Err(Failure::blocked("未确认切换记录"));
    }
    let strings_match = [
        ("operation_id", last.operation_id.as_str()),
        ("origin", last.origin.as_str()),
        ("target", last.target.as_str()),
        ("origin_auth_sha", last.origin_auth_sha.as_str()),
        ("target_auth_sha", last.target_auth_sha.as_str()),
        ("source", last.source.as_str()),
    ]
    .iter()
    .all(|(key, value)| !value.is_empty() && item.str_at(key) == Some(*value));
    if !strings_match
        || last.commit_fence == 0
        || item.int_at("commit_fence") != Some(last.commit_fence)
    {
        return Err(Failure::blocked("未确认切换记录"));
    }
    let missed = nonempty_at(item, "missed_operation").map(str::to_owned);
    let mut index_for_proof = None;
    if missed.is_some() {
        let Some(index) = missed_index(item, switches) else {
            return Err(Failure::blocked("未确认原切换记录"));
        };
        if Some(switches[index].operation_id.as_str()) != missed.as_deref() {
            return Err(Failure::blocked("未确认原切换记录"));
        }
        let prior = if index > 0 {
            switches[index - 1].commit_fence
        } else {
            0
        };
        item.set("prior_commit_fence", Json::Int(prior));
        item.set("owner_before", Json::Int(switches[index].commit_fence));
        index_for_proof = Some(index);
    } else if switches.len() > 1 {
        item.set(
            "prior_commit_fence",
            Json::Int(switches[switches.len() - 2].commit_fence),
        );
    }
    if auth_mtime_ms != Some(last.commit_fence) {
        return if item.str_at("route") == Some("orca") {
            Err(Failure::excluded(STALE_CODE))
        } else {
            Err(Failure::blocked("目标凭据已重写"))
        };
    }
    let require_owner_proof = truthy_at(item, "require_target_owner")
        || (item.str_at("route") == Some("orca") && index_for_proof.is_some());
    if require_owner_proof {
        let (first, chain) = match index_for_proof {
            Some(index) => (&switches[index], &switches[..=index]),
            None => (last, switches),
        };
        if !prove_old_process(evidence, first, chain, Some(last.commit_fence)) {
            return Err(Failure::blocked("未确认旧进程归属"));
        }
    }
    Ok(true)
}

/// Pre-switch pending predicate: an unconfirmed Orca credential for a usage
/// limit after the origin commit must wait for the switch, never fail early.
pub fn pre_switch_pending(row: &Json, failure: &Failure, last: Option<&SwitchFact>) -> bool {
    failure.code() == STALE_CODE
        && row.str_at("route") == Some("orca")
        && row.str_at("failure_kind") == Some("usage_limit")
        && after_origin_commit(row, last)
}

/// Keep the row pending (queued) or delegated to Orca native continuation.
pub fn apply_pre_switch_pending(row: &mut Json, role: Option<&str>, auto_enabled: bool, now: f64) {
    let changes = Json::object([
        ("orca_role", role.map(Json::from).unwrap_or(Json::Null)),
        ("paused", Json::Bool(!auto_enabled)),
        ("reason", Json::from(STALE_CODE)),
        ("note", Json::from("待切号 · 等待核验 Orca 凭据")),
    ]);
    crate::model::stamp_json(row, &changes, now);
    if is_native_role(role) {
        let mut changes = delegated_changes();
        changes.set("note", Json::from(LEGACY_NATIVE_NOTE));
        crate::model::stamp_json(row, &changes, now);
    }
}

/// Retire a row without sending; unknown reasons keep the generic "未发送" note.
pub fn retire_row(row: &mut Json, reason: &str, now: f64) {
    let code = if in_notes(reason) { reason } else { "unknown" };
    let message = if reason != "unknown" {
        note(reason).unwrap_or("未发送")
    } else {
        "未发送"
    };
    let changes = Json::object([
        ("state", Json::from("blocked")),
        ("reason", Json::from(code)),
        ("note", Json::from(message)),
    ]);
    crate::model::stamp_json(row, &changes, now);
}

pub struct ReviewSettings {
    pub task_continuation: bool,
    pub store_blocked: bool,
    pub desktop_transitioning: bool,
    pub stop: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreparedReview {
    Skip,
    Wait,
    Expired,
    IndexUnresolved {
        key: String,
    },
    Ready {
        row: Json,
        index: usize,
        key: String,
        delay: f64,
    },
}

/// Post-switch re-evaluation of eligible unclaimed latest-failed-turn rows.
pub fn prepare_missed_review(
    row: &Json,
    switches: &[SwitchFact],
    now: f64,
    settings: &ReviewSettings,
    attempts: &ReviewAttempts,
    consumed: &dyn Fn(&Json) -> bool,
) -> PreparedReview {
    if !settings.task_continuation
        || settings.store_blocked
        || settings.desktop_transitioning
        || settings.stop
        || switches.is_empty()
    {
        return PreparedReview::Skip;
    }
    let Some(last) = switches.last() else {
        return PreparedReview::Skip;
    };
    if last.operation_id.is_empty() || !is_review_source(&last.source) {
        return PreparedReview::Skip;
    }
    if truthy_at(row, "queue_watch") || truthy_at(row, "require_cancel") {
        return PreparedReview::Skip;
    }
    let pending = nonempty_at(row, "review_operation");
    let resumed = nonempty_at(row, "missed_operation");
    if resumed.is_some()
        && !(pending == resumed
            && truthy_at(row, "review_direct")
            && truthy_at(row, "missed_origin"))
    {
        return PreparedReview::Skip;
    }
    if pending.is_some() {
        if !row.str_at("reason").is_some_and(is_review_retry)
            || row.number_at("review_after").is_none()
            || now < row.number_at("review_after").unwrap_or(f64::INFINITY)
        {
            return PreparedReview::Skip;
        }
    } else {
        let note_ok =
            row.str_at("note") == Some(note("source_changed").unwrap_or("任务来源已变化"));
        let refreshed = row.get("refreshed") == Some(&Json::Bool(true));
        if !note_ok || truthy_at(row, "reason") || !refreshed {
            return PreparedReview::Skip;
        }
    }
    let target_allowed = if truthy_at(row, "target") {
        pending.is_some()
            && truthy_at(row, "review_direct")
            && (resumed.is_some() || nonempty_at(row, "operation_id") == pending)
    } else {
        true
    };
    let route = row.str_at("route");
    let role = row.str_at("orca_role");
    let route_ok = (pending.is_some() && matches!(route, Some("cli" | "desktop")))
        || (route == Some("orca") && (is_native_role(role) || is_nx_orca_role(role)));
    if row.str_at("state") != Some("blocked")
        || truthy_at(row, "paused")
        || truthy_at(row, "claim")
        || !target_allowed
        || truthy_at(row, "unresolved")
        || truthy_at(row, "linked")
        || row.str_at("failure_kind") != Some("usage_limit")
        || !route_ok
        || truthy_at(row, "hidden")
        || consumed(row)
    {
        return PreparedReview::Skip;
    }
    let revision = row.str_at("revision").unwrap_or("");
    let key = format!("{}:{revision}", last.operation_id);
    if !attempts.due(&key, now) {
        return PreparedReview::Wait;
    }
    if invalid_detection(row, now) {
        return PreparedReview::Expired;
    }
    let mut candidate = row.clone();
    if resumed.is_none() {
        let origin = row.get("origin").cloned().unwrap_or(Json::Null);
        let digest = row.get("origin_auth_sha").cloned().unwrap_or(Json::Null);
        let updated = row.get("updated_at").cloned().unwrap_or(Json::Null);
        candidate.set("missed_origin", Json::Array(vec![origin, digest, updated]));
    }
    let Some(index) = missed_index(&candidate, switches) else {
        return PreparedReview::IndexUnresolved { key };
    };
    candidate.remove("review_direct");
    candidate.set(
        "missed_operation",
        Json::from(&switches[index].operation_id),
    );
    candidate.set("crossed", Json::Bool(row.str_at("route") == Some("orca")));
    candidate.set("orca_asleep", Json::Bool(false));
    ready_account(&mut candidate, last, now);
    let (delay, _) = attempts.state(&key);
    PreparedReview::Ready {
        row: candidate,
        index,
        key,
        delay,
    }
}
