use super::*;

#[derive(Clone, Copy)]
pub(super) enum RefreshFailure {
    MissingSnapshot,
    UnreadableSnapshot,
    Reauth,
    Network,
    Certificate,
    Forbidden,
    RateLimited,
    Policy,
    Service,
    Other,
}

impl RefreshFailure {
    pub(super) fn from_result(result: &Json) -> Self {
        if result.str_at("transport_error") == Some("tls_certificate") {
            return Self::Certificate;
        }
        match result.str_at("error_code") {
            Some("missing_snapshot") => Self::MissingSnapshot,
            Some("credential_unreadable" | "identity_mismatch") => Self::UnreadableSnapshot,
            Some("reauth_required") => Self::Reauth,
            Some("network" | "timeout" | "deferred") => Self::Network,
            Some("tls_certificate") => Self::Certificate,
            Some("query_policy_unavailable") => Self::Policy,
            _ => match result.int_at("error_code") {
                Some(401) => Self::Reauth,
                Some(403) => Self::Forbidden,
                Some(407) => Self::Network,
                Some(429) => Self::RateLimited,
                Some(500..=599) => Self::Service,
                _ => Self::Other,
            },
        }
    }
}

#[derive(Default)]
pub(super) struct RefreshFailures([usize; 10]);

impl RefreshFailures {
    pub(super) fn add(&mut self, failure: RefreshFailure) {
        self.0[failure as usize] += 1;
    }

    pub(super) fn reason(&self) -> Json {
        const REASONS: [&str; 10] = [
            "missing_snapshot",
            "credential_unreadable",
            "reauth_required",
            "network",
            "tls_certificate",
            "forbidden",
            "rate_limited",
            "query_policy_unavailable",
            "service_unavailable",
            "unexpected",
        ];
        self.0
            .iter()
            .enumerate()
            .max_by_key(|&(index, count)| (*count, std::cmp::Reverse(index)))
            .filter(|&(_, count)| *count > 0)
            .map_or(Json::Null, |(index, _)| REASONS[index].into())
    }
}

pub(super) fn transient(value: &Json) -> bool {
    matches!(value.str_at("error_code"), Some("network" | "timeout"))
        && value.str_at("transport_error") != Some("tls_certificate")
        || value
            .int_at("error_code")
            .is_some_and(|code| (502..=504).contains(&code))
}

// Python stored quota without an identity key. Reuse it for display only
// when the original workspace or credential can be verified.
pub(in crate::service) fn cached_quota(
    store: &Store,
    rows: &[Json],
    live: Option<&Json>,
    email: &str,
    is_current: bool,
) -> Option<Json> {
    let path = if is_current {
        store.auth_path().to_owned()
    } else {
        store.snapshot_path(email).ok()?
    };
    let (raw, fingerprint) = store.read_credential_file_with_fingerprint(&path).ok()?;
    let identity = crate::vault_store::credential_identity_key(&raw, email).ok()?;
    let matching = || {
        rows.iter().filter(|row| {
            row.str_at("email")
                .is_some_and(|name| name.eq_ignore_ascii_case(email))
        })
    };
    let bound = |row: &&Json| row.str_at("identity_key") == Some(identity.as_str());
    let mut current = live
        .filter(bound)
        .or_else(|| matching().find(bound))
        .cloned()
        .map(project_quota);
    let has_windows = |row: &Json| {
        row.get("windows")
            .and_then(Json::as_array)
            .is_some_and(|windows| {
                !windows.is_empty()
                    && windows.iter().all(|w| {
                        w.number_at("used")
                            .is_some_and(|n| (0.0..=100.0).contains(&n))
                            && w.number_at("resets_at")
                                .is_some_and(|n| n > 0.0 && n < 253_402_300_800.0)
                    })
            })
    };
    if current.as_ref().is_some_and(has_windows)
        || matching().any(|row| row.str_at("identity_key").is_some_and(|id| id != identity))
        || current.as_ref().is_some_and(|row| {
            row.str_at("error_code") == Some("reauth_required")
                || matches!(row.int_at("error_code"), Some(401 | 403))
        })
    {
        return current;
    }
    let mut legacy_rows = matching()
        .filter(|row| row.get("identity_key").is_none_or(Json::is_null) && has_windows(row))
        .filter_map(|row| {
            row.number_at("fetched_at")
                .filter(|&stamp| stamp > 0.0)
                .map(|stamp| (stamp, row))
        })
        .peekable();
    if legacy_rows.peek().is_none() {
        return current;
    }
    let Ok((credential_email, workspace)) = crate::vault_store::strict_login_identity(&raw) else {
        return current;
    };
    if !credential_email.eq_ignore_ascii_case(email) {
        return current;
    }
    let legacy = legacy_rows
        .filter(|(_, row)| {
            let context = [
                (row.get("workspace_id"), workspace.as_str()),
                (row.get("account_id"), workspace.as_str()),
                (row.get("quota_credential"), fingerprint.as_str()),
            ];
            let supplied = |value: Option<&Json>| value.is_some_and(|v| !v.is_null());
            context.iter().any(|(value, _)| supplied(*value))
                && context.into_iter().all(|(value, expected)| {
                    value.is_none_or(|value| value.is_null() || value.as_str() == Some(expected))
                })
        })
        .max_by(|(a, _), (b, _)| a.total_cmp(b));
    if let Some((_, legacy)) = legacy {
        let row = current.get_or_insert_with(|| Json::Object(vec![]));
        for field in ["plan", "fetched_at", "windows"] {
            if let Some(value) = legacy.get(field) {
                row.set(field, value.clone());
            }
        }
        row.set("ok", false.into());
        row.set("identity_verified", false.into());
        row.set("quota_retained", true.into());
        row.set("quota_legacy", true.into());
        row.remove("quota_credential");
    }
    current
}

fn merge_quota(previous: Option<&Json>, email: &str, identity: &str, value: &Json) -> Option<Json> {
    let last = previous.map(|row| row.get("quota_attempt").unwrap_or(row));
    let stamp = value
        .int_at("attempted_at")
        .or_else(|| value.int_at("fetched_at"));
    if last.is_some_and(|last| {
        last.int_at("attempted_at")
            .or_else(|| last.int_at("fetched_at"))
            > stamp
    }) || value
        .int_at("quota_round")
        .is_some_and(|round| last.and_then(|last| last.int_at("quota_round")) == Some(round))
    {
        return None;
    }
    let success = value.bool_at("ok") == Some(true);
    let temporary = transient(value);
    let failures = if temporary && value.bool_at("request_sent") == Some(true) {
        last.and_then(|last| last.int_at("consecutive_failures"))
            .unwrap_or(0)
            .clamp(0, 3)
            + 1
    } else {
        0
    };
    let mut attempt = Json::object([
        ("ok", success.into()),
        ("attempted_at", stamp.map_or(Json::Null, Json::Int)),
        ("transient", temporary.into()),
        ("consecutive_failures", failures.into()),
    ]);
    if let Some(stamp) = value
        .get("quota_sent_at")
        .or_else(|| last.and_then(|last| last.get("quota_sent_at")))
    {
        attempt.set("quota_sent_at", stamp.clone());
    }
    for field in [
        "error_code",
        "paused",
        "retry_at",
        "http_status",
        "transport_error",
        "phase",
        "quota_round",
    ] {
        if let Some(item) = value.get(field) {
            attempt.set(field, item.clone());
        }
    }
    // Keep the successful snapshot at the old schema's location for migration and reset updates.
    let mut row = if success {
        let mut row = value.clone();
        if row.int_at("reset_details_fetched_at").is_none() {
            if let Some(previous) =
                previous.filter(|row| row.int_at("reset_details_fetched_at").is_some())
            {
                for field in ["banked_resets", "reset_details_fetched_at"] {
                    if let Some(item) = previous.get(field) {
                        row.set(field, item.clone());
                    }
                }
            }
        }
        for field in [
            "quota_round",
            "request_sent",
            "policy_shortcut",
            "quota_sent_at",
        ] {
            row.remove(field);
        }
        row
    } else {
        previous
            .filter(|row| row.bool_at("ok") == Some(true))
            .cloned()
            .unwrap_or_else(|| Json::object([("ok", false.into())]))
    };
    row.set("email", email.into());
    row.set("identity_key", identity.into());
    row.set("quota_attempt", attempt);
    Some(row)
}

pub(in crate::service) fn project_quota(mut row: Json) -> Json {
    if let Some(attempt) = row.remove("quota_attempt") {
        if let Some(value) = attempt.get("attempted_at") {
            row.set("attempted_at", value.clone());
        }
        if let Some(value) = attempt.get("quota_sent_at") {
            row.set("quota_sent_at", value.clone());
        }
        if attempt.bool_at("ok") == Some(false) {
            let has_snapshot = row.bool_at("ok") == Some(true);
            row.set("ok", false.into());
            row.set("identity_verified", false.into());
            for field in ["error_code", "paused", "retry_at"] {
                row.set(field, attempt.get(field).cloned().unwrap_or(Json::Null));
            }
            if attempt.bool_at("transient") == Some(true) {
                row.set("quota_retained", has_snapshot.into());
                row.set(
                    "quota_failures",
                    attempt.int_at("consecutive_failures").unwrap_or(0).into(),
                );
            }
        }
    }
    row
}
use crate::quota_net::{resume_policy_at, QueryMode};
use crate::service::project_usage_report;
use std::collections::{BTreeMap, HashSet};
pub(crate) use nx_vault::account_date::day;
fn count(v: &Json) -> Option<u64> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_i64()?.try_into().ok())
}
pub(in crate::service) fn key(s: &Store, email: &str) -> Option<String> {
    let raw = if s.current_account().as_deref() == Some(email) {
        s.read_live_raw()
    } else {
        s.read_snapshot(email)
    }
    .ok()?;
    crate::vault_store::credential_identity_key(&raw, email).ok()
}
fn cached(v: &Json) -> Json {
    let mut clean = Json::Object(vec![]);
    for k in [
        "ok",
        "source",
        "scope",
        "fetched_at",
        "attempted_at",
        "identity_key",
    ] {
        if let Some(x @ (Json::Int(_) | Json::Bool(_) | Json::Str(_) | Json::Float(_))) = v.get(k) {
            clean.set(k, x.clone())
        }
    }
    let mut summary = Json::Object(vec![]);
    for k in [
        "lifetimeTokens",
        "peakDailyTokens",
        "longestRunningTurnSec",
        "currentStreakDays",
        "longestStreakDays",
    ] {
        if let Some(n) = v.get("summary").and_then(|s| s.get(k)).and_then(count) {
            summary.set(k, n.to_string().into())
        }
    }
    clean.set("summary", summary);
    clean.set(
        "dailyUsageBuckets",
        Json::Array(
            v.get("dailyUsageBuckets")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(|b| {
                    let date = b.str_at("startDate")?;
                    if date.len() != 10 || !date.bytes().all(|c| c.is_ascii_digit() || c == b'-') {
                        return None;
                    }
                    Some(Json::object([
                        ("startDate", date.into()),
                        ("tokens", count(b.get("tokens")?)?.to_string().into()),
                    ]))
                })
                .collect(),
        ),
    );
    clean
}
impl Service {
    pub(crate) fn poll_agents(&mut self) {
        if self.quitting {
            return;
        }
        let now = self.ports.clock.now_unix();
        if self
            .extra
            .last_discovery
            .is_some_and(|t| (0..15).contains(&(now - t)))
        {
            return;
        }
        self.extra.last_discovery = Some(now);
        self.poll_provider_billing();
        let (Some(store), Some(home)) = (self.store.as_ref(), self.ports.process.usage_home())
        else {
            return;
        };
        let data = store.data_dir();
        self.extra
            .agent_quota
            .refresh(&home, data, now, false, None);
        self.extra.logs.prefetch(store, now, home.clone());
        let dir = data.to_owned();
        let profile = home.clone();
        if self
            .extra
            .discovery
            .as_ref()
            .is_none_or(|h| h.is_finished())
        {
            self.extra.discovery = Some(std::thread::spawn(move || {
                logs::adapters::discover(&profile, &dir)
            }));
        }
        #[cfg(windows)]
        self.extra.dsh_wallet.refresh(&home, data, now, false, None);
        #[cfg(windows)]
        self.extra.zcode.refresh(&home, data, now, false, None);
    }

    fn activity(&self, s: &Store, days: i64, scope: Option<&str>) -> Result<Json> {
        let now = self.ports.clock.now_unix();
        let all = days == i64::MAX;
        let days = if all {
            now.div_euclid(86400) + 1
        } else {
            days.clamp(1, 3650)
        };
        let start = day(now - (days - 1) * 86400);
        let end = day(now);
        let state = raw_state(s)?;
        let mut rows = vec![];
        let mut seen = HashSet::new();
        let mut sum = 0u128;
        let mut included = 0usize;
        let mut dates = BTreeMap::<String, (u128, usize)>::new();
        for account in self.public_accounts().as_array().unwrap_or_default() {
            let email = account.str_at("email").ok_or("invalid_account")?;
            if scope.is_some_and(|v| v != email) {
                continue;
            }
            let id = key(s, email).unwrap_or_else(|| format!("email:{email}"));
            let mut value = self
                .usage_results
                .get(email)
                .or_else(|| state.get("usage")?.get(email))
                .map(cached)
                .unwrap_or(Json::Null);
            let duplicate = !seen.insert(id.clone());
            let status = if duplicate {
                "duplicate"
            } else if value == Json::Null {
                "pending"
            } else if value.str_at("identity_key") != Some(&id) {
                value = Json::Null;
                "identity_changed"
            } else if value.bool_at("ok") != Some(true)
                || value.str_at("source") != Some("account/usage/read")
            {
                "unavailable"
            } else if value
                .get_path(&["summary", "lifetimeTokens"])
                .and_then(count)
                .is_none()
            {
                "missing_total"
            } else {
                "ready"
            };
            let mut subtotal = 0u128;
            let mut n = 0usize;
            let tokens = value
                .get_path(&["summary", "lifetimeTokens"])
                .and_then(count);
            if status == "ready" {
                sum += tokens.unwrap_or_default() as u128;
                included += 1
            }
            if matches!(status, "ready" | "missing_total") {
                let mut unique = HashSet::new();
                for b in value
                    .get("dailyUsageBuckets")
                    .and_then(Json::as_array)
                    .unwrap_or_default()
                {
                    let date = b.str_at("startDate").unwrap_or("");
                    if date < start.as_str() || date > end.as_str() || !unique.insert(date) {
                        continue;
                    }
                    let amount = b.get("tokens").and_then(count).unwrap_or_default() as u128;
                    let e = dates.entry(date.to_owned()).or_default();
                    e.0 += amount;
                    e.1 += 1;
                    subtotal += amount;
                    n += 1;
                }
            }
            rows.push(Json::object([
                ("email", email.into()),
                ("alias", account.str_at("alias").unwrap_or("").into()),
                ("plan", account.str_at("plan").unwrap_or("unknown").into()),
                ("status", status.into()),
                ("identity_key", id.into()),
                ("included", (status == "ready").into()),
                ("tokens", tokens.map(|n| n.to_string()).into()),
                ("period_days", n.into()),
                (
                    "period_tokens",
                    (n > 0).then(|| subtotal.to_string()).into(),
                ),
                (
                    "fetched_at",
                    value.get("fetched_at").cloned().unwrap_or(Json::Null),
                ),
                ("usage", value),
            ]))
        }
        let total = dates.values().map(|e| e.0).sum::<u128>();
        let complete =
            !all && dates.len() == days as usize && dates.values().all(|e| e.1 == seen.len());
        // For all-time reports the first observed day, not the scan lower
        // bound, determines the length of the chart.
        let span = if all {
            dates.keys().next().map_or(0, |first| {
                let (mut lo, mut hi) = (0, days - 1);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if day(now - mid * 86400).as_str() > first.as_str() {
                        lo = mid + 1
                    } else {
                        hi = mid
                    }
                }
                lo + 1
            })
        } else {
            days
        };
        let period = Json::object([
            ("days", if all { "all".into() } else { days.into() }),
            (
                "start",
                if all {
                    dates.keys().next().cloned().into()
                } else {
                    start.into()
                },
            ),
            ("end", end.into()),
            ("span_days", span.into()),
            ("complete", complete.into()),
            (
                "recorded_tokens",
                (!dates.is_empty()).then(|| total.to_string()).into(),
            ),
        ]);
        let daily = dates
            .into_iter()
            .map(|(date, (tokens, n))| {
                Json::object([
                    ("date", date.into()),
                    ("tokens", tokens.to_string().into()),
                    ("accounts", n.into()),
                    ("complete", (n == seen.len()).into()),
                ])
            })
            .collect();
        Ok(Json::object([
            ("ok", true.into()),
            ("source", "account/usage/read".into()),
            ("scope", "chatgpt_account_activity".into()),
            ("rows", Json::Array(rows)),
            ("daily", Json::Array(daily)),
            ("period", period),
            (
                "total_tokens",
                (included > 0).then(|| sum.to_string()).into(),
            ),
            ("unique_accounts", seen.len().into()),
            ("included_accounts", included.into()),
            (
                "total_complete",
                (included > 0 && seen.len() == included).into(),
            ),
            ("generated_at", now.into()),
        ]))
    }
    pub(super) fn usage_operation(
        &mut self,
        s: &Store,
        m: &str,
        args: &[Json],
        email: &str,
    ) -> Result<Json> {
        let mut out = ok();
        let now = self.ports.clock.now_unix();
        if m == "dismiss_error" {
            if self.extra.error.as_ref().and_then(|e| e.str_at("id")) == Some(email) {
                self.extra.error = None
            }
            return Ok(out);
        }
        let days = if args.first().and_then(Json::as_str) == Some("all") {
            i64::MAX
        } else {
            args.first().and_then(Json::as_i64).unwrap_or(30)
        };
        if m == "read_usage_all" {
            return self.activity(s, days, None);
        }
        if m == "read_agent_usage" {
            let mut report = self.cached_agent_usage();
            if report
                .get("rows")
                .and_then(Json::as_array)
                .is_none_or(|a| a.is_empty())
            {
                let home = self.ports.process.usage_home();
                if let Some(root) = home.as_ref() {
                    #[cfg(windows)]
                    if matches!(
                        args.get(1).and_then(Json::as_str),
                        None | Some("all" | "zcode")
                    ) {
                        self.extra.zcode.refresh(
                            root,
                            s.data_dir(),
                            now,
                            args.get(3) == Some(&Json::Bool(true)),
                            args.get(2).and_then(Json::as_str),
                        );
                    }
                    #[cfg(windows)]
                    if matches!(
                        args.get(1).and_then(Json::as_str),
                        None | Some("all" | "dsh")
                    ) {
                        self.extra.dsh_wallet.refresh(
                            root,
                            s.data_dir(),
                            now,
                            args.get(3) == Some(&Json::Bool(true)),
                            args.get(2).and_then(Json::as_str),
                        );
                    }
                    if matches!(
                        args.get(1).and_then(Json::as_str),
                        None | Some("all" | "antigravity")
                    ) {
                        self.extra.agent_quota.refresh(
                            root,
                            s.data_dir(),
                            now,
                            args.get(3) == Some(&Json::Bool(true)),
                            args.get(2).and_then(Json::as_str),
                        );
                    }
                }
                report = self.extra.logs.read(
                    s,
                    if days == i64::MAX {
                        now.div_euclid(86400) + 1
                    } else {
                        days.clamp(1, 3650)
                    },
                    now,
                    args.get(3) == Some(&Json::Bool(true)),
                    home,
                );
                if report
                    .get("rows")
                    .and_then(Json::as_array)
                    .is_none_or(|rows| rows.is_empty())
                {
                    let period = if days == i64::MAX {
                        "all".to_owned()
                    } else {
                        days.to_string()
                    };
                    if let Some(saved) = crate::legacy_profile::cached_usage(s.data_dir(), &period)
                    {
                        report = project_usage_report(&saved);
                    }
                }
                logs::enrich(&mut report, s.data_dir());
            }
            let platform = args.get(1).and_then(Json::as_str).unwrap_or("all");
            let scope = args.get(2).and_then(Json::as_str);
            if let Some(rows) = report.get("rows").and_then(Json::as_array) {
                report.set(
                    "rows",
                    Json::Array(
                        rows.iter()
                            .filter(|r| {
                                (platform == "all" || r.str_at("platform") == Some(platform))
                                    && scope.is_none_or(|v| {
                                        r.str_at("id") == Some(v)
                                            || r.str_at("email") == Some(v)
                                            || r.str_at("account") == Some(v)
                                    })
                            })
                            .cloned()
                            .collect(),
                    ),
                )
            }
            if platform != "all" || scope.is_some() {
                let mut stats = Json::Object(vec![]);
                if scope.is_none() {
                    if let Some(value) = report.get("stats").and_then(|v| v.get(platform)) {
                        stats.set(platform, value.clone())
                    }
                }
                if let Some(email) = scope {
                    if let Some(mut summary) = key(s, email)
                        .and_then(|k| report.get_path(&["stats", "codex_accounts", &k]))
                        .filter(|_| matches!(platform, "codex" | "all"))
                        .cloned()
                    {
                        stats.set("codex", summary.clone());
                        summary.set("platform", "codex".into());
                        summary.set("email", email.into());
                        summary.set("id", format!("agent:codex:{email}").into());
                        summary.set("included", true.into());
                        report.set("rows", Json::Array(vec![summary]));
                    }
                }
                report.set("stats", stats);
                report.set("costs", Json::Array(vec![]));
                report.remove("device_usage");
            }
            if args.get(4).and_then(Json::as_bool) != Some(false)
                && matches!(platform, "all" | "codex")
            {
                report.set("activity", self.activity(s, days, scope)?)
            }
            return Ok(report);
        }
        let mut accounts = s.read_accounts().map_err(|_| "accounts_unavailable")?;
        let current = s.current_account();
        if !email.is_empty() {
            accounts.retain(|e| e == email);
            if accounts.is_empty() {
                return Err("账号不存在");
            }
        } else if matches!(m, "retry_query" | "get_subscription" | "read_usage") {
            return Err("账号不存在");
        }
        accounts.sort_by_key(|e| Some(e) != current.as_ref());
        if m == "read_usage" {
            let data = self.activity(s, days, Some(email))?;
            return Ok(data
                .get("rows")
                .and_then(Json::as_array)
                .and_then(|r| r.first())
                .and_then(|r| r.get("usage"))
                .cloned()
                .unwrap_or(Json::Null));
        }
        if m == "retry_query" {
            resume_policy_at(
                self.quota_state.as_ref().ok_or("policy_unavailable")?,
                email,
                now as f64,
            )
            .map_err(|_| "policy_unavailable")?;
        }
        if m == "get_subscription" {
            let id = key(s, email).ok_or("invalid_login")?;
            let previous = self.extra.subscriptions.get(email).filter(|v| {
                v.str_at("identity_key") == Some(&id)
                    && v.int_at("checked_at")
                        .is_some_and(|t| (0..21600).contains(&now.saturating_sub(t)))
            });
            let mut value =
                if let Some(v) = previous.filter(|_| args.get(1) != Some(&Json::Bool(true))) {
                    v.clone()
                } else {
                    self.quota_net_result(|n| {
                        n.query(
                            email,
                            current.as_deref() == Some(email),
                            QueryMode::Subscription,
                            None,
                        )
                    })
                    .ok_or("network_unavailable")?
                };
            if value.bool_at("ok") != Some(true) {
                return Ok(value);
            }
            value.set("identity_key", id.into());
            self.extra
                .subscriptions
                .insert(email.to_owned(), value.clone());
            out.set("subscription", value);
            out.set("accepted", false.into());
            return Ok(out);
        }
        #[cfg(windows)]
        if self.extra.quota_jobs.is_some() {
            if m == "get_usage_all" || m == "refresh_usage_scope" {
                let result = self.start_usage_queries(
                    s,
                    accounts.clone(),
                    m == "refresh_usage_scope" || args.first() == Some(&Json::Bool(true)),
                )?;
                if m == "refresh_usage_scope" {
                    self.enqueue_quota(accounts, email.is_empty(), false)?;
                }
                return Ok(result);
            }
            return self.enqueue_quota(accounts, email.is_empty(), true);
        }
        if m == "refresh" {
            let completed = accounts.len();
            let mut failures = RefreshFailures::default();
            let mut updated = 0usize;
            for name in accounts {
                let result = self.refresh_one(&[name.into()]);
                if result.bool_at("ok") == Some(true) {
                    updated += 1;
                } else {
                    failures.add(RefreshFailure::from_result(&result));
                }
            }
            out.set("accepted", false.into());
            out.set("ok", (updated > 0).into());
            out.set("failed", (completed - updated).into());
            out.set("completed", completed.into());
            out.set("updated", updated.into());
            out.set("failure_reason", failures.reason());
            return Ok(out);
        }
        let mut failed = 0usize;
        let count = accounts.len() * if m == "refresh_usage_scope" { 2 } else { 1 };
        for name in accounts {
            if matches!(m, "get_usage_all" | "refresh_usage_scope") {
                let force = m == "refresh_usage_scope" || args.first() == Some(&Json::Bool(true));
                let v = self.get_usage(&[Json::from(&name), force.into()]);
                if v.bool_at("ok") == Some(false) {
                    failed += 1
                }
            }
            if m != "get_usage_all" {
                let result = self.refresh_one(&[Json::from(&name)]);
                if result.bool_at("ok") == Some(false) && !transient(&result) {
                    failed += 1;
                    self.extra.error = Some(Json::object([
                        ("id", token()?.into()),
                        ("email", name.into()),
                        ("message", "额度查询失败".into()),
                    ]))
                }
            }
        }
        out.set("accepted", false.into());
        if failed > 0 && failed == count {
            return Err("查询失败");
        }
        out.set("failed", failed.into());
        Ok(out)
    }
    pub(in crate::service) fn record_quota(&mut self, s: &Store, email: &str, value: Json) -> bool {
        let Some(identity) = key(s, email) else {
            return false;
        };
        if value.str_at("email") != Some(email)
            || matches!(
                value.str_at("error_code"),
                Some("cancelled" | "identity_mismatch" | "deferred")
            )
            || value.bool_at("policy_shortcut") == Some(true)
                && value.str_at("error_code") != Some("reauth_required")
        {
            return false;
        }
        let mut saved = None;
        if update_state(s, |state| {
            if key(s, email).as_deref() != Some(&identity) {
                return Ok(());
            }
            let mut cache = state
                .get("cache")
                .filter(|x| x.as_object().is_some())
                .cloned()
                .unwrap_or(Json::Object(vec![]));
            let mut rows = cache
                .get("accounts")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .to_vec();
            let same_email = |row: &Json| {
                row.str_at("email")
                    .is_some_and(|name| name.eq_ignore_ascii_case(email))
            };
            let previous = rows
                .iter()
                .find(|row| same_email(row) && row.str_at("identity_key") == Some(&identity));
            let replaced_identity = rows.iter().any(|row| {
                same_email(row) && row.str_at("identity_key").is_some_and(|id| id != identity)
            });
            let Some(row) = merge_quota(previous, email, &identity, &value) else {
                return Ok(());
            };
            rows.retain(|row| {
                !same_email(row)
                    || !replaced_identity
                        && value.bool_at("ok") != Some(true)
                        && row.get("identity_key").is_none_or(Json::is_null)
            });
            rows.insert(0, row.clone());
            cache.set("accounts", Json::Array(rows));
            if let Some(ts) = value.get("fetched_at") {
                cache.set("updated", ts.clone());
            }
            state.set("cache", cache);
            saved = Some(row);
            Ok(())
        })
        .is_err()
        {
            self.extra.error = Some(Json::object([
                ("id", "quota-cache".into()),
                ("message", "本次额度未能保存，重启后请重新刷新".into()),
            ]));
            return false;
        }
        let Some(row) = saved else { return false };
        #[cfg(windows)]
        self.observe_fresh_quota(s, email, &value);
        self.notices.record(
            &self.settings,
            email,
            s.current_account().as_deref() == Some(email),
            &value,
            self.ports.clock.now_unix(),
        );
        let retained = value.bool_at("ok") == Some(false) && row.bool_at("ok") == Some(true);
        self.quota_results.insert(email.to_owned(), row);
        retained
    }
    pub(in crate::service) fn record_usage(&mut self, s: &Store, email: &str, mut value: Json) {
        if value.bool_at("ok") != Some(true) {
            return;
        }
        let Some(id) = key(s, email) else { return };
        value.set("identity_key", id.into());
        let _ = update_state(s, |state| {
            let mut usage = state.get("usage").cloned().unwrap_or(Json::Object(vec![]));
            usage.set(email, value.clone());
            state.set("usage", usage);
            Ok(())
        });
        self.usage_results.insert(email.to_owned(), value);
        self.extra.usage_revision += 1;
    }

    #[cfg(windows)]
    pub(super) fn record_quota_details(&mut self, s: &Store, email: &str, value: &Json) -> bool {
        let Some(identity) = key(s, email) else {
            return false;
        };
        let mut saved = None;
        let result = update_state(s, |state| {
            let Some(Json::Array(rows)) = state
                .get_mut("cache")
                .and_then(|cache| cache.get_mut("accounts"))
            else {
                return Ok(());
            };
            let Some(row) = rows.iter_mut().find(|row| {
                row.str_at("email") == Some(email)
                    && row.str_at("identity_key") == Some(&identity)
                    && row.bool_at("ok") == Some(true)
            }) else {
                return Ok(());
            };
            if value.bool_at("ok") == Some(true) {
                for field in ["banked_resets", "reset_details_fetched_at"] {
                    if let Some(item) = value.get(field) {
                        row.set(field, item.clone());
                    }
                }
            } else if value.str_at("error_code") == Some("reauth_required") {
                if let Some(failed) = merge_quota(Some(row), email, &identity, value) {
                    *row = failed;
                }
            } else {
                return Ok(());
            }
            saved = Some(row.clone());
            Ok(())
        });
        if let (Ok(()), Some(row)) = (result, saved) {
            self.quota_results.insert(email.to_owned(), row);
            return true;
        }
        false
    }
}
