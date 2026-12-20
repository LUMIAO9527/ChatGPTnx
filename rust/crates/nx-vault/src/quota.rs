//! Pure quota normalization and relay selection policy.
//!
//! Window parsing, exhaustion evidence, next-best account ranking, automatic
//! target constraints and anti-thrash cooldowns are deterministic and testable
//! without any HTTP, registry or filesystem access.
use crate::json::Json;
use std::collections::{BTreeMap, HashSet};

const MAX_TIMESTAMP: f64 = 253_402_300_800.0;
const FIVE_HOURS: f64 = 300.0;
const WEEKLY: f64 = 10_080.0;

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub label: Option<String>,
    pub duration_mins: Option<f64>,
    pub used: f64,
    pub resets_at: f64,
}

impl QuotaWindow {
    pub fn duration(&self) -> Option<f64> {
        if let Some(value) = self.duration_mins {
            if value != 0.0 {
                return Some(value);
            }
        }
        match self.label.as_deref() {
            Some("5h") => Some(FIVE_HOURS),
            Some("周") => Some(WEEKLY),
            _ => None,
        }
    }

    pub fn remaining(&self) -> f64 {
        100.0 - self.used
    }

    pub fn from_json(value: &Json) -> Option<Self> {
        let used = value.number_at("used")?;
        let resets_at = value.number_at("resets_at")?;
        Some(Self {
            label: value.str_at("label").map(str::to_owned),
            duration_mins: value.number_at("duration_mins"),
            used,
            resets_at,
        })
    }

    pub fn is_complete(&self) -> bool {
        (0.0..=100.0).contains(&self.used) && self.resets_at > 0.0 && self.resets_at < MAX_TIMESTAMP
    }
}

/// Cached account quota record. Only allow-listed metadata is represented.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountQuota {
    pub email: String,
    pub plan: String,
    pub windows: Vec<QuotaWindow>,
    pub windows_complete: bool,
    pub fetched_at: Option<f64>,
    pub attempted_at: Option<f64>,
    pub ok: Option<bool>,
    pub allowed: Option<bool>,
    pub limit_reached: Option<bool>,
    pub credits_declared: Option<bool>,
    pub credit_status: Option<String>,
    pub credit_balance: Option<f64>,
    pub paused: bool,
    pub locked: bool,
    pub retry_at: Option<f64>,
    pub error_code: Option<Json>,
    pub quota_credential: Option<String>,
    pub reject_reason: Option<String>,
    pub identity_key: Option<String>,
    pub workspace_id: Option<String>,
}

impl AccountQuota {
    pub fn from_json(value: &Json) -> Option<Self> {
        let email = value.str_at("email")?.to_owned();
        let raw_windows = value.get("windows").and_then(Json::as_array);
        let windows: Vec<QuotaWindow> = raw_windows
            .map(|items| items.iter().filter_map(QuotaWindow::from_json).collect())
            .unwrap_or_default();
        let windows_complete = raw_windows.is_some_and(|items| {
            !items.is_empty()
                && items.len() == windows.len()
                && windows.iter().all(QuotaWindow::is_complete)
        });
        let credit_info = value.get("credit_info");
        let credit_balance = credit_info.and_then(|info| {
            info.get("balance").and_then(|balance| {
                balance
                    .as_number()
                    .or_else(|| balance.as_str().and_then(|text| text.trim().parse().ok()))
            })
        });
        Some(Self {
            email,
            plan: value.str_at("plan").unwrap_or("unknown").to_owned(),
            windows,
            windows_complete,
            fetched_at: value.number_at("fetched_at"),
            attempted_at: value.number_at("attempted_at"),
            ok: value.bool_at("ok"),
            allowed: value.bool_at("allowed"),
            limit_reached: value.bool_at("limit_reached"),
            credits_declared: value.bool_at("credits_declared"),
            credit_status: credit_info
                .and_then(|info| info.str_at("status"))
                .map(str::to_owned),
            credit_balance,
            paused: value.bool_at("paused").unwrap_or(false),
            locked: value.bool_at("locked").unwrap_or(false),
            retry_at: value.number_at("retry_at"),
            error_code: value
                .get("error_code")
                .cloned()
                .filter(|item| !item.is_null()),
            quota_credential: value.str_at("quota_credential").map(str::to_owned),
            reject_reason: value.str_at("reject_reason").map(str::to_owned),
            identity_key: value.str_at("identity_key").map(str::to_owned),
            workspace_id: value.str_at("workspace_id").map(str::to_owned),
        })
    }

    pub fn relay_plan(&self) -> String {
        let plan = self.plan.trim().to_lowercase();
        if plan == "prolite" {
            "pro".to_owned()
        } else {
            plan
        }
    }

    pub fn readable_quota(&self) -> bool {
        if self.ok == Some(true) {
            return true;
        }
        match self.error_code.as_ref() {
            Some(Json::Str(code)) => matches!(
                code.as_str(),
                "network"
                    | "timeout"
                    | "cancelled"
                    | "schema"
                    | "response_too_large"
                    | "query_policy_unavailable"
                    | "-32603"
                    | "408"
                    | "429"
            ),
            Some(Json::Int(code)) => {
                *code == -32603 || *code == 408 || *code == 429 || (500..=599).contains(code)
            }
            _ => false,
        }
    }

    pub fn known_windows(&self) -> bool {
        self.readable_quota() && self.windows_complete
    }

    pub fn usable_windows(&self, now: f64, require_timestamp: bool) -> bool {
        if !self.known_windows() {
            return false;
        }
        let max_age = if self.ok == Some(true) { 600.0 } else { 900.0 };
        match self.fetched_at {
            None if !require_timestamp => {}
            Some(stamp) if -60.0 <= now - stamp && now - stamp <= max_age => {}
            _ => return false,
        }
        self.windows.iter().all(|window| window.resets_at > now)
    }

    pub fn fresh_windows(&self, now: f64, require_timestamp: bool) -> bool {
        if self.ok != Some(true) || !self.windows_complete {
            return false;
        }
        match self.fetched_at {
            None if !require_timestamp => {}
            Some(stamp) if -60.0 <= now - stamp && now - stamp <= 600.0 => {}
            _ => return false,
        }
        self.windows.iter().all(|window| window.resets_at > now)
    }

    pub fn credits_available(&self) -> bool {
        if self.credit_status.as_deref() == Some("unlimited") {
            return true;
        }
        if self.credits_declared != Some(true) {
            return false;
        }
        self.credit_balance.is_some_and(|balance| balance > 0.0)
    }

    pub fn exhausted_windows(&self) -> Vec<QuotaWindow> {
        let windows: Vec<QuotaWindow> = self
            .windows
            .iter()
            .filter(|window| window.used >= 100.0)
            .cloned()
            .collect();
        if windows.is_empty() || self.allowed == Some(true) || self.credits_available() {
            return Vec::new();
        }
        windows
    }

    pub fn refused(&self) -> bool {
        self.allowed == Some(false) || self.limit_reached == Some(true)
    }

    pub fn quota_window(&self, minutes: f64) -> Option<&QuotaWindow> {
        self.windows
            .iter()
            .find(|window| window.duration() == Some(minutes))
    }

    pub fn relay_exhaustion(&self) -> Vec<QuotaWindow> {
        let windows = self.exhausted_windows();
        if self.relay_plan() == "pro" {
            let five = self.quota_window(FIVE_HOURS).cloned();
            let weekly = self.quota_window(WEEKLY).cloned();
            windows
                .into_iter()
                .filter(|window| Some(window) == five.as_ref() || Some(window) == weekly.as_ref())
                .collect()
        } else {
            windows
        }
    }

    pub fn paid_target(&self, now: f64) -> bool {
        if !matches!(self.relay_plan().as_str(), "plus" | "pro") || !self.fresh_windows(now, true) {
            return false;
        }
        if self.refused()
            || self.paused
            || self.locked
            || self.retry_at.is_some_and(|retry| retry > now)
        {
            return false;
        }
        if self.plan.trim().to_lowercase() == "prolite" && self.quota_window(FIVE_HOURS).is_none() {
            let weekly_used = self
                .quota_window(WEEKLY)
                .map_or(100.0, |window| window.used);
            return self.windows.len() == 1 && weekly_used < 100.0;
        }
        [FIVE_HOURS, WEEKLY].into_iter().all(|minutes| {
            self.quota_window(minutes)
                .map_or(100.0, |window| window.used)
                < 100.0
        })
    }
}

pub fn balance_target(
    origin: &AccountQuota,
    target: &AccountQuota,
    now: f64,
    model_relay_available: Option<bool>,
) -> bool {
    if model_relay_available == Some(false) {
        return false;
    }
    let plan = origin.relay_plan();
    if target.relay_plan() != plan
        || !origin.paid_target(now)
        || !target.paid_target(now)
        || !all_windows(origin)
        || !all_windows(target)
    {
        return false;
    }
    let Some(target_five) = target.quota_window(FIVE_HOURS) else {
        return false;
    };
    if target_five.used > 80.0 {
        return false;
    }
    let (Some(current), Some(other)) = (origin.quota_window(WEEKLY), target.quota_window(WEEKLY))
    else {
        return false;
    };
    let minimum_gap = if plan == "pro" { 10.0 } else { 16.0 };
    if current.used - other.used < minimum_gap {
        return false;
    }
    let left = current.resets_at - now;
    let remaining = other.resets_at - now;
    if left <= 0.0 || remaining <= 0.0 {
        return false;
    }
    !(left < remaining && left <= 86_400.0)
        && (100.0 - current.used) / left < (100.0 - other.used) / remaining
}

fn all_windows(account: &AccountQuota) -> bool {
    [FIVE_HOURS, WEEKLY]
        .into_iter()
        .all(|minutes| account.quota_window(minutes).is_some())
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowQuota {
    pub window: String,
    pub duration_mins: f64,
    pub used_pct: f64,
    pub remaining_pct: f64,
    pub resets_at: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaSnapshot {
    pub plan: String,
    pub five_hour: Option<WindowQuota>,
    pub weekly: Option<WindowQuota>,
    pub other: Vec<WindowQuota>,
    pub exhausted: bool,
}

fn summarize(label: &str, minutes: f64, window: &QuotaWindow) -> WindowQuota {
    WindowQuota {
        window: label.to_owned(),
        duration_mins: minutes,
        used_pct: window.used,
        remaining_pct: window.remaining(),
        resets_at: window.resets_at,
    }
}

/// Normalize an account's 5-hour and weekly windows for quota presentation.
pub fn normalize_quota(account: &AccountQuota) -> QuotaSnapshot {
    let five_hour = account
        .quota_window(FIVE_HOURS)
        .map(|window| summarize("5h", FIVE_HOURS, window));
    let weekly = account
        .quota_window(WEEKLY)
        .map(|window| summarize("weekly", WEEKLY, window));
    let other = account
        .windows
        .iter()
        .filter(|window| window.duration() != Some(FIVE_HOURS) && window.duration() != Some(WEEKLY))
        .map(|window| {
            summarize(
                window.label.as_deref().unwrap_or("other"),
                window.duration().unwrap_or(0.0),
                window,
            )
        })
        .collect();
    QuotaSnapshot {
        plan: account.relay_plan(),
        five_hour,
        weekly,
        other,
        exhausted: !account.exhausted_windows().is_empty(),
    }
}

/// Port of `sanitize_cached_account`: malformed window data is degraded to an
/// explicitly invalid cache rather than trusted as a percentage.
pub fn sanitize_cached_account(account: &Json) -> Json {
    let mut account = account.clone();
    if !matches!(account, Json::Object(_)) {
        return Json::object([("email", Json::Null)]);
    }
    let raw_windows = account
        .get("windows")
        .and_then(Json::as_array)
        .map(<[Json]>::to_vec);
    let complete = raw_windows.as_ref().is_some_and(|items| {
        !items.is_empty()
            && items.iter().filter_map(QuotaWindow::from_json).count() == items.len()
            && items
                .iter()
                .filter_map(QuotaWindow::from_json)
                .all(|window| window.is_complete())
    });
    if !complete {
        account.set("ok", Json::Bool(false));
        account.set("windows", Json::Array(Vec::new()));
        account.set("err", Json::from("额度缓存需要重新读取"));
        account.set("error_code", Json::from("cache_invalid"));
    } else {
        let ok = account.bool_at("ok") == Some(true);
        account.set("ok", Json::Bool(ok));
    }
    if account.number_at("fetched_at").is_none() {
        account.set("fetched_at", Json::Null);
    }
    if account.str_at("plan").is_none() {
        account.set("plan", Json::from("unknown"));
    }
    for key in ["allowed", "limit_reached", "credits_declared"] {
        if let Some(value) = account.get(key) {
            if value.as_bool().is_none() {
                account.set(key, Json::Null);
            }
        }
    }
    if let Some(value) = account.get("reject_reason") {
        let invalid = value.as_str().is_none_or(|text| text.chars().count() > 64);
        if invalid {
            account.set("reject_reason", Json::Null);
        }
    }
    account
}

fn remaining(account: &AccountQuota, minutes: f64) -> Option<f64> {
    account.quota_window(minutes).map(QuotaWindow::remaining)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RankKey {
    tier: i64,
    floor: f64,
    has_five: i64,
    reset_rank: f64,
    five: f64,
    week: f64,
    fresh: i64,
}

fn rank_key(account: &AccountQuota, now: f64) -> RankKey {
    let five = remaining(account, FIVE_HOURS);
    let week = remaining(account, WEEKLY);
    let floor = account
        .windows
        .iter()
        .map(QuotaWindow::remaining)
        .fold(f64::INFINITY, f64::min);
    let has_five = five.is_some();
    let tier = if has_five && floor >= 50.0 {
        5
    } else if has_five && floor >= 20.0 {
        4
    } else if !has_five && floor >= 20.0 {
        3
    } else if floor >= 5.0 {
        2
    } else {
        1
    };
    let limiting_reset = account
        .windows
        .iter()
        .filter(|window| (window.remaining() - floor).abs() < f64::EPSILON)
        .map(|window| window.resets_at)
        .fold(None, |current: Option<f64>, value| {
            Some(current.map_or(value, |existing| existing.min(value)))
        });
    RankKey {
        tier,
        floor,
        has_five: i64::from(has_five),
        reset_rank: limiting_reset.map_or(f64::NEG_INFINITY, |value| -value),
        five: five.unwrap_or(-1.0),
        week: week.unwrap_or(-1.0),
        fresh: i64::from(account.fresh_windows(now, true)),
    }
}

fn compare_rank(left: RankKey, right: RankKey) -> std::cmp::Ordering {
    left.tier
        .cmp(&right.tier)
        .then(left.floor.total_cmp(&right.floor))
        .then(left.has_five.cmp(&right.has_five))
        .then(left.reset_rank.total_cmp(&right.reset_rank))
        .then(left.five.total_cmp(&right.five))
        .then(left.week.total_cmp(&right.week))
        .then(left.fresh.cmp(&right.fresh))
}

fn usable(account: &AccountQuota, now: f64) -> bool {
    account.relay_plan() != "free"
        && account.usable_windows(now, true)
        && !account.refused()
        && account.exhausted_windows().is_empty()
}

/// One ordering shared by automatic switching and the UI suggestion.
pub fn relay_candidates(
    accounts: &[AccountQuota],
    current: Option<&str>,
    excluded: &[String],
    now: f64,
    model_relay: Option<&ModelRelay>,
) -> Vec<usize> {
    let excluded: HashSet<&str> = excluded.iter().map(String::as_str).collect();
    let mut candidates: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, account)| {
            Some(account.email.as_str()) != current
                && !excluded.contains(account.email.as_str())
                && usable(account, now)
                && model_relay.is_none_or(|relay| relay.available(account, None, now))
        })
        .map(|(index, _)| index)
        .collect();
    candidates.sort_by(|&left, &right| {
        compare_rank(
            rank_key(&accounts[left], now),
            rank_key(&accounts[right], now),
        )
        .reverse()
    });
    let origin_plan = current
        .and_then(|email| accounts.iter().find(|account| account.email == email))
        .map(AccountQuota::relay_plan)
        .unwrap_or_default();
    if origin_plan == "free" {
        candidates.retain(|&index| accounts[index].paid_target(now));
    } else if origin_plan == "pro" {
        candidates.retain(|&index| matches!(accounts[index].relay_plan().as_str(), "pro" | "plus"));
        candidates.sort_by_key(|&index| accounts[index].relay_plan() != "pro");
    }
    candidates
}

pub fn relay_candidate(
    accounts: &[AccountQuota],
    current: Option<&str>,
    picked: Option<&str>,
    excluded: &[String],
    now: f64,
    model_relay: Option<&ModelRelay>,
) -> Option<usize> {
    let candidates = relay_candidates(accounts, current, excluded, now, model_relay);
    picked
        .and_then(|email| {
            candidates
                .iter()
                .copied()
                .find(|&index| accounts[index].email == email)
        })
        .or_else(|| candidates.first().copied())
}

/// Apply source-specific constraints before the pick and one fallback.
pub fn automatic_targets(
    accounts: &[AccountQuota],
    current: Option<&str>,
    excluded: &[String],
    picked: Option<&str>,
    balance: bool,
    now: f64,
    model_relay: Option<&ModelRelay>,
) -> Vec<String> {
    let origin = current.and_then(|email| accounts.iter().find(|account| account.email == email));
    let origin_plan = origin.map(AccountQuota::relay_plan).unwrap_or_default();
    let mut ranked = relay_candidates(accounts, current, excluded, now, model_relay);
    if balance {
        let Some(origin) = origin else {
            return Vec::new();
        };
        ranked.retain(|&index| {
            balance_target(
                origin,
                &accounts[index],
                now,
                model_relay.map(|relay| relay.available(&accounts[index], None, now)),
            )
        });
    }
    if let Some(picked) = picked.filter(|value| !value.is_empty()) {
        if origin_plan == "pro"
            && ranked
                .first()
                .is_some_and(|&index| accounts[index].relay_plan() == "pro")
            && accounts
                .iter()
                .any(|account| account.email == picked && account.relay_plan() == "plus")
        {
            return ranked
                .iter()
                .filter(|&&index| accounts[index].relay_plan() == "pro")
                .take(2)
                .map(|&index| accounts[index].email.clone())
                .collect();
        }
        let selected: Vec<String> = ranked
            .iter()
            .filter(|&&index| accounts[index].email == picked)
            .map(|&index| accounts[index].email.clone())
            .collect();
        if !selected.is_empty() || origin_plan != "free" {
            return selected;
        }
    }
    ranked
        .iter()
        .take(2)
        .map(|&index| accounts[index].email.clone())
        .collect()
}

/// Earliest known time when every exhausted window of one account resets.
pub fn next_relay_reset_at(
    accounts: &[AccountQuota],
    excluded: &[String],
    now: f64,
) -> Option<f64> {
    let excluded: HashSet<&str> = excluded.iter().map(String::as_str).collect();
    let mut resets = Vec::new();
    for account in accounts {
        if excluded.contains(account.email.as_str()) {
            continue;
        }
        let exhausted: Vec<&QuotaWindow> = account
            .windows
            .iter()
            .filter(|window| window.used >= 100.0)
            .collect();
        if exhausted.is_empty() {
            continue;
        }
        let Some(reset_at) = exhausted
            .iter()
            .map(|window| window.resets_at)
            .reduce(f64::max)
        else {
            continue;
        };
        let checked_at = account
            .fetched_at
            .unwrap_or(0.0)
            .max(account.attempted_at.unwrap_or(0.0));
        if reset_at > now {
            resets.push(reset_at);
        } else if checked_at < reset_at {
            resets.push(now);
        }
    }
    resets.into_iter().reduce(f64::min)
}

/// Persistent wall-clock refusals and model-switch caps restored from commits.
#[derive(Debug, Clone, Default)]
pub struct ModelRelay {
    pub refused_until: BTreeMap<(String, String), f64>,
    pub identities: BTreeMap<String, (String, String)>,
    pub switches: BTreeMap<String, Vec<f64>>,
    pub global_switches: Vec<f64>,
    pub rejections: HashSet<String>,
}

impl ModelRelay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_state(rows: &Json, now: f64) -> Self {
        let mut relay = Self::new();
        let Some(items) = rows.as_array() else {
            return relay;
        };
        for row in items {
            let Some(values) = row.as_array() else {
                continue;
            };
            if values.len() != 5 {
                continue;
            }
            let Some(end) = values[4].as_number() else {
                continue;
            };
            let strings: Option<Vec<String>> = values[..4]
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect();
            let Some(strings) = strings else {
                continue;
            };
            if !(now < end && end <= now + 86_400.0) {
                continue;
            }
            let email = strings[0].clone();
            relay
                .identities
                .insert(email.clone(), (strings[2].clone(), strings[3].clone()));
            relay.refused_until.insert((email, strings[1].clone()), end);
        }
        relay
    }

    pub fn to_state(&self) -> Json {
        Json::Array(
            self.refused_until
                .iter()
                .map(|((email, model), end)| {
                    let (plan, workspace) = self
                        .identities
                        .get(email)
                        .cloned()
                        .unwrap_or_else(|| (String::new(), String::new()));
                    Json::Array(vec![
                        Json::from(email),
                        Json::from(model),
                        Json::from(plan),
                        Json::from(workspace),
                        Json::Float(*end),
                    ])
                })
                .collect(),
        )
    }

    fn sync(&mut self, account: &AccountQuota, now: f64) -> String {
        let email = account.email.to_lowercase();
        let plan = account.plan.trim().to_lowercase();
        let workspace = account
            .identity_key
            .as_deref()
            .or(account.workspace_id.as_deref())
            .unwrap_or("")
            .to_owned();
        let (old_plan, old_workspace) = self
            .identities
            .get(&email)
            .cloned()
            .unwrap_or_else(|| (String::new(), String::new()));
        let changed = (!plan.is_empty() && !old_plan.is_empty() && plan != old_plan)
            || (!workspace.is_empty() && !old_workspace.is_empty() && workspace != old_workspace);
        self.identities.insert(
            email.clone(),
            (
                if plan.is_empty() { old_plan } else { plan },
                if workspace.is_empty() {
                    old_workspace
                } else {
                    workspace
                },
            ),
        );
        let before = self.refused_until.len();
        self.refused_until
            .retain(|(owner, _), end| *end > now && !(changed && *owner == email));
        if self.refused_until.len() != before {
            // Persistence callers observe the retained map through to_state().
        }
        email
    }

    pub fn reject(&mut self, account: &AccountQuota, model: &str, turn: Option<&str>, now: f64) {
        let email = self.sync(account, now);
        if let Some(turn) = turn.filter(|value| !value.is_empty()) {
            let (plan, workspace) = self
                .identities
                .get(&email)
                .cloned()
                .unwrap_or_else(|| (String::new(), String::new()));
            let key = format!("{email}\u{0}{plan}\u{0}{workspace}\u{0}{model}\u{0}{turn}");
            if !self.rejections.insert(key) {
                return;
            }
        }
        self.refused_until
            .insert((email, model.to_owned()), now + 86_400.0);
    }

    pub fn available(&self, account: &AccountQuota, models: Option<&[String]>, now: f64) -> bool {
        let email = account.email.to_lowercase();
        if !matches!(account.relay_plan().as_str(), "pro" | "plus") {
            return false;
        }
        !self.refused_until.iter().any(|((owner, model), end)| {
            *owner == email
                && *end > now
                && models.is_none_or(|list| list.iter().any(|item| item == model))
        })
    }

    pub fn global_capped(&self, now: f64) -> bool {
        self.global_switches
            .iter()
            .filter(|time| **time > now - 600.0)
            .count()
            >= 3
            || self
                .global_switches
                .iter()
                .filter(|time| **time > now - 3600.0)
                .count()
                >= 6
    }

    pub fn capped(&self, thread: &str, now: f64) -> bool {
        self.switches
            .get(thread)
            .is_some_and(|times| times.iter().filter(|time| **time > now - 600.0).count() >= 2)
    }

    pub fn switched(&mut self, events: &[ModelSwitchEvent], at: Option<f64>, now: f64) {
        let at = at.unwrap_or(now);
        if events
            .iter()
            .any(|event| event.failure_kind == "model_not_supported")
        {
            self.global_switches.push(at);
            let length = self.global_switches.len();
            if length > 6 {
                self.global_switches.drain(..length - 6);
            }
        }
        self.switches
            .retain(|_, times| times.last().is_some_and(|last| *last > at - 600.0));
        let threads: HashSet<&str> = events
            .iter()
            .filter(|event| event.failure_kind == "model_not_supported")
            .map(|event| event.thread_id.as_str())
            .collect();
        for thread in threads {
            let entry = self.switches.entry(thread.to_owned()).or_default();
            entry.push(at);
            let length = entry.len();
            if length > 2 {
                entry.drain(..length - 2);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitchEvent {
    pub thread_id: String,
    pub failure_kind: String,
}

/// Anti-thrash cooldown gate for automatic/recovery/balance attempts.
#[derive(Debug, Clone, Default)]
pub struct RelayCooldown {
    pub retry_after: f64,
    pub balance_after: f64,
    pub wait_attempt_after: f64,
    pub refresh_after: f64,
}

impl RelayCooldown {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_auto(&self, now: f64) -> bool {
        now >= self.retry_after
    }

    pub fn arm_auto_retry(&mut self, now: f64, delay: f64) {
        self.retry_after = now + delay;
    }

    pub fn allow_balance(&self, now: f64) -> bool {
        now >= self.balance_after
    }

    pub fn arm_balance(&mut self, now: f64, delay: f64) {
        self.balance_after = now + delay;
    }

    pub fn allow_recovery(&self, now: f64) -> bool {
        now >= self.wait_attempt_after
    }

    pub fn arm_recovery_attempt(&mut self, now: f64) {
        self.wait_attempt_after = now + 60.0;
    }

    pub fn allow_refresh(&self, now: f64) -> bool {
        now >= self.refresh_after
    }

    pub fn arm_refresh(&mut self, now: f64) {
        self.refresh_after = now + 60.0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExhaustionKey {
    pub email: String,
    pub windows: Vec<(String, i64)>,
}

impl ExhaustionKey {
    pub fn new(email: &str, windows: &[QuotaWindow]) -> Self {
        let mut labels: Vec<(String, i64)> = windows
            .iter()
            .map(|window| {
                (
                    window.label.clone().unwrap_or_default(),
                    window.resets_at as i64,
                )
            })
            .collect();
        labels.sort();
        Self {
            email: email.to_owned(),
            windows: labels,
        }
    }
}

/// One relay round per exhausted window; stops re-triggering until the window
/// resets or a different exhaustion is observed.
#[derive(Debug, Clone, Default)]
pub struct ExhaustionRound {
    pub last_attempt: Option<ExhaustionKey>,
}

impl ExhaustionRound {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn accept(&mut self, key: ExhaustionKey) -> bool {
        if self.last_attempt.as_ref() == Some(&key) {
            return false;
        }
        self.last_attempt = Some(key);
        true
    }
}
