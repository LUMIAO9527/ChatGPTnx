//! Read-only UI projections for continuation groups, summary and items.
//!
//! Intended switch `target` and verified executed account stay separate so the
//! UI never misrepresents an unverified turn's account.
use crate::model::{legacy_native, reason_code, SwitchFact, ACTIVE, DELEGATED_NOTE};
use nx_vault::json::Json;
use std::collections::{HashMap, HashSet};

fn route_of(row: &Json) -> Option<&str> {
    row.str_at("channel").or_else(|| row.str_at("route"))
}

fn truthy_str<'a>(row: &'a Json, key: &str) -> Option<&'a str> {
    row.str_at(key).filter(|value| !value.is_empty())
}

/// Revisions whose executed account cannot be proven to match `target`.
pub fn uncertain_accounts(rows: &[Json], switches: &[SwitchFact]) -> HashSet<String> {
    let mut anchors: HashMap<String, (SwitchFact, Option<SwitchFact>)> = HashMap::new();
    for (index, fact) in switches.iter().enumerate() {
        if !fact.operation_id.is_empty() {
            anchors.insert(
                fact.operation_id.clone(),
                (fact.clone(), switches.get(index + 1).cloned()),
            );
        }
    }
    let mut uncertain = HashSet::new();
    let mut linked: HashSet<(String, String)> = HashSet::new();
    for row in rows {
        if route_of(row) != Some("orca") {
            continue;
        }
        let state = row.str_at("state").unwrap_or("");
        if !matches!(state, "done" | "failed" | "sent") {
            continue;
        }
        let operation =
            truthy_str(row, "operation_id").or_else(|| truthy_str(row, "reset_operation"));
        let anchor = operation.and_then(|key| anchors.get(key));
        let matched = anchor.is_some_and(|(fact, following)| {
            let target = truthy_str(row, "target");
            let following_ok = match following {
                None => true,
                Some(next) => match next.switch_started_at {
                    Some(began) if began.is_finite() => {
                        began > row.number_at("updated_at").unwrap_or(0.0)
                    }
                    _ => false,
                },
            };
            target.is_some_and(|target| {
                fact.target == target
                    && !fact.target_auth_sha.is_empty()
                    && (state != "done" || truthy_str(row, "linked").is_some())
                    && row.str_at("target_auth_sha") == Some(fact.target_auth_sha.as_str())
                    && following_ok
            })
        });
        if matched {
            continue;
        }
        uncertain.insert(row.str_at("revision").unwrap_or("").to_owned());
        if let Some(linked_turn) = truthy_str(row, "linked") {
            linked.insert((
                row.str_at("thread_id").unwrap_or("").to_owned(),
                linked_turn.to_owned(),
            ));
        }
    }
    for row in rows {
        if row.str_at("state") == Some("blocked")
            && linked.contains(&(
                row.str_at("thread_id").unwrap_or("").to_owned(),
                row.str_at("turn_id").unwrap_or("").to_owned(),
            ))
        {
            uncertain.insert(row.str_at("revision").unwrap_or("").to_owned());
        }
    }
    uncertain
}

/// Project one persisted row into a read-only UI item dictionary.
pub fn attempt_row(attempt: &crate::machine::Attempt) -> Json {
    use crate::machine::{Host, State};
    let state = attempt.review_state();
    let (legacy_state, note) = match state {
        State::Detected | State::Waiting => ("queued", "等待可用宿主"),
        State::Ready | State::Reserved => ("queued", "等待接续"),
        State::Delegated => ("delegated", "由宿主接续"),
        State::AwaitingStart
            if matches!(
                attempt.admission(),
                Some(crate::machine::Admission::Accepted { queued: true, .. })
            ) =>
        {
            ("sent", "已排队，等待原线程启动")
        }
        State::AwaitingStart => ("sent", "已受理，等待原线程启动"),
        State::Dispatching | State::Reconciling => ("failed", "结果待核实"),
        State::Started => ("done", "原线程已启动新回合"),
        State::Finished => ("done", "新回合已完成"),
        State::TurnFailed => ("failed", "新回合启动后失败"),
        State::SameTurnResumed => ("done", "原回合已恢复"),
        State::Superseded => ("blocked", "原回合已有新输入"),
        State::Cancelled => ("blocked", "已取消"),
        State::Blocked => ("blocked", "接续条件未满足"),
    };
    let cut = &attempt.action().cut;
    let route = match cut.target.host {
        Host::ChatGptDesktop => "desktop",
        Host::CodexCli => "cli",
        Host::Orca => "orca",
    };
    Json::object([
        ("thread_id", Json::from(&cut.target.provider_thread)),
        ("turn_id", Json::from(&cut.old_turn)),
        ("route", Json::from(route)),
        ("revision", Json::from(&attempt.request().operation)),
        ("state", Json::from(legacy_state)),
        ("continuation_state", Json::from(state.name())),
        (
            "unresolved",
            Json::Bool(matches!(state, State::Dispatching | State::Reconciling)),
        ),
        ("linked", attempt.successor().map_or(Json::Null, Json::from)),
        ("note", Json::from(note)),
        ("updated_at", Json::Int(attempt.updated_at())),
    ])
}

pub fn display_item(
    row: &Json,
    info: &Json,
    retry_ready: &dyn Fn(&Json) -> bool,
    uncertain: bool,
) -> Json {
    let state = row.str_at("state").unwrap_or("");
    let thread = row.str_at("thread_id").unwrap_or("");
    let sub = info.str_at("kind") == Some("subagent");
    let route = route_of(row);
    let open_target = if sub && route != Some("orca") {
        info.get("parent_id").cloned().unwrap_or(Json::Null)
    } else {
        Json::from(thread)
    };
    let retry = if state == "blocked"
        && (row.get("target").is_some_and(Json::truthy)
            || row.get("retry_source").is_some_and(Json::truthy))
        && !sub
        && retry_ready(row)
    {
        Json::from("retry")
    } else {
        Json::Null
    };
    let intended_target = row.get("target").cloned().unwrap_or(Json::Null);
    let verified_account = if state == "done"
        && intended_target.truthy()
        && !uncertain
        && (route != Some("orca") || row.get("linked").is_some_and(Json::truthy))
    {
        intended_target.clone()
    } else {
        Json::Null
    };
    let mut item = Json::object([
        ("thread_id", Json::from(thread)),
        ("route", route.map(Json::from).unwrap_or(Json::Null)),
        ("revision", Json::from(row.str_at("revision").unwrap_or(""))),
        ("state", Json::from(state)),
        ("reason", Json::from(reason_code(row.get("reason")))),
        ("note", Json::from(row.string_or("note", ""))),
        ("title", info.get("title").cloned().unwrap_or(Json::Null)),
        ("is_subagent", Json::Bool(sub)),
        (
            "parent_thread_id",
            info.get("parent_id").cloned().unwrap_or(Json::Null),
        ),
        ("open_target", open_target),
        ("retry_action", retry),
        (
            "can_ack",
            Json::Bool(
                !row.contains_key("continuation_state")
                    && row.get("unresolved").is_some_and(Json::truthy),
            ),
        ),
        ("intended_target", intended_target),
        ("verified_account", verified_account),
    ]);
    if let Some(state) = row.str_at("continuation_state") {
        item.set("continuation_state", Json::from(state));
    }
    if uncertain {
        item.set("account_unverified", Json::Bool(true));
        if state == "done" {
            if row.get("linked").is_some_and(Json::truthy) {
                item.set("note", Json::from("原线程已启动，账号未核实"));
            } else {
                item.set("start_unverified", Json::Bool(true));
                item.set("note", Json::from("原线程启动情况及账号未核实"));
            }
        } else if state == "failed" {
            let current = item.string_or("note", "");
            item.set("note", Json::from(format!("{current}，账号未核实")));
        }
    }
    item
}

#[derive(Default)]
pub struct PresenterOptions<'a> {
    pub details: bool,
    pub retry_ready: Option<&'a dyn Fn(&Json) -> bool>,
    pub metadata: Option<&'a dyn Fn(&str) -> Json>,
}

/// Group persisted rows by operation/revision for summary or detail display.
pub fn build_groups(
    rows: &[Json],
    switches: &[SwitchFact],
    _now: f64,
    options: &PresenterOptions<'_>,
) -> Vec<Json> {
    let uncertain = if options.details {
        uncertain_accounts(rows, switches)
    } else {
        HashSet::new()
    };
    let mut sorted: Vec<&Json> = rows.iter().collect();
    sorted.sort_by(|left, right| {
        right
            .number_at("updated_at")
            .unwrap_or(0.0)
            .total_cmp(&left.number_at("updated_at").unwrap_or(0.0))
    });
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, Json> = HashMap::new();
    for original in sorted {
        let owned;
        let row = if legacy_native(original) {
            owned = {
                let mut clone = original.clone();
                clone.set("state", Json::from("delegated"));
                clone.set("reason", Json::from("owned_by_orca_native"));
                clone.set("note", Json::from(DELEGATED_NOTE));
                clone
            };
            &owned
        } else {
            original
        };
        let revision = row.str_at("revision").unwrap_or("");
        let key = truthy_str(row, "operation_id")
            .map(str::to_owned)
            .unwrap_or_else(|| revision.to_owned());
        if !grouped.contains_key(&key) {
            order.push(key.clone());
            grouped.insert(
                key.clone(),
                Json::object([
                    ("id", Json::from(&key)),
                    ("origin", row.get("origin").cloned().unwrap_or(Json::Null)),
                    ("target", row.get("target").cloned().unwrap_or(Json::Null)),
                    (
                        "intended_target",
                        row.get("target").cloned().unwrap_or(Json::Null),
                    ),
                    ("verified_account", Json::Null),
                    (
                        "scheduled_at",
                        row.get("scheduled_at").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "updated_at",
                        row.get("updated_at").cloned().unwrap_or(Json::Null),
                    ),
                    ("total", Json::Int(0)),
                    ("done", Json::Int(0)),
                    ("failed", Json::Int(0)),
                    ("blocked", Json::Int(0)),
                    ("delegated", Json::Int(0)),
                    ("waiting", Json::Int(0)),
                    ("items", Json::Array(Vec::new())),
                    ("seen", row.get("seen").cloned().unwrap_or(Json::Null)),
                ]),
            );
        }
        let group = grouped.get_mut(&key).expect("inserted group");
        let total = group.int_at("total").unwrap_or(0) + 1;
        group.set("total", Json::Int(total));
        let state = row.str_at("state").unwrap_or("");
        let counter = if ACTIVE.contains(&state) {
            "waiting"
        } else if state == "skipped" {
            "blocked"
        } else {
            state
        };
        if let Some(value) = group.int_at(counter) {
            group.set(counter, Json::Int(value + 1));
        }
        if options.details {
            let info = options
                .metadata
                .map(|lookup| lookup(row.str_at("thread_id").unwrap_or("")))
                .unwrap_or_else(|| Json::object([] as [(&str, Json); 0]));
            let retry_ready: &dyn Fn(&Json) -> bool = options.retry_ready.unwrap_or(&|_| false);
            let item = display_item(row, &info, retry_ready, uncertain.contains(revision));
            if let Some(items) = group.get_mut("items").and_then(Json::as_array_mut) {
                items.push(item);
            }
        }
    }
    let mut output = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut group) = grouped.remove(&key) else {
            continue;
        };
        let waiting = group.int_at("waiting").unwrap_or(0);
        let target = group.get("target").is_some_and(Json::truthy);
        let phase = if waiting > 0 {
            if target {
                "resuming"
            } else {
                "queued"
            }
        } else if group.int_at("failed").unwrap_or(0) > 0
            || group.int_at("blocked").unwrap_or(0) > 0
        {
            "failed"
        } else {
            "done"
        };
        group.set("phase", Json::from(phase));
        if options.details && target {
            let target_json = group.get("target").cloned().unwrap_or(Json::Null);
            let items = group.get("items").and_then(Json::as_array).unwrap_or(&[]);
            let verified: Vec<&Json> = items
                .iter()
                .filter(|item| item.str_at("state") == Some("done"))
                .map(|item| item.get("verified_account").unwrap_or(&Json::Null))
                .collect();
            if !verified.is_empty() && verified.iter().all(|value| **value == target_json) {
                group.set("verified_account", target_json);
            }
        }
        output.push(group);
    }
    output
}

/// Pick the active or recently completed non-delegated continuation summary.
pub fn build_summary(groups: &[Json], unavailable_origin: Option<&str>, now: f64) -> Option<Json> {
    let mut visible: Vec<Json> = groups
        .iter()
        .filter(|group| group.int_at("total").unwrap_or(0) > group.int_at("delegated").unwrap_or(0))
        .cloned()
        .collect();
    for group in &mut visible {
        let total = group.int_at("total").unwrap_or(0) - group.int_at("delegated").unwrap_or(0);
        group.set("total", Json::Int(total));
    }
    for group in &mut visible {
        if group.int_at("waiting").unwrap_or(0) > 0 {
            if group.str_at("phase") == Some("queued") {
                let hide = match unavailable_origin {
                    Some(origin) => {
                        group.str_at("origin") != Some(origin)
                            || group.get("seen").is_some_and(Json::truthy)
                    }
                    None => false,
                };
                if hide {
                    continue;
                }
                group.set("phase", Json::from("waiting_account"));
            }
            return Some(group.clone());
        }
    }
    if let Some(first) = visible.first() {
        if first.int_at("waiting").unwrap_or(0) == 0
            && !first.get("seen").is_some_and(Json::truthy)
            && now - first.number_at("updated_at").unwrap_or(0.0) < 300.0
        {
            return Some(first.clone());
        }
    }
    None
}

/// `_code(value)` used by the presenter and row notes.
pub fn row_reason_code(value: Option<&Json>) -> String {
    reason_code(value)
}
