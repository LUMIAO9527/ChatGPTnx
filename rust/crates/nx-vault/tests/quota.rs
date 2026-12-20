use nx_vault::json::Json;
use nx_vault::quota::{
    automatic_targets, balance_target, next_relay_reset_at, normalize_quota, relay_candidate,
    relay_candidates, sanitize_cached_account, AccountQuota, ExhaustionKey, ExhaustionRound,
    ModelRelay, ModelSwitchEvent, QuotaWindow, RelayCooldown,
};

fn window(label: &str, duration: Option<f64>, used: f64, resets_at: f64) -> Json {
    let mut value = Json::object([
        ("label", Json::from(label)),
        ("used", Json::Float(used)),
        ("resets_at", Json::Float(resets_at)),
    ]);
    if let Some(duration) = duration {
        value.set("duration_mins", Json::Float(duration));
    }
    value
}

fn account(
    email: &str,
    plan: &str,
    five_used: f64,
    weekly_used: f64,
    resets_at: f64,
    fetched_at: f64,
) -> AccountQuota {
    let value = Json::object([
        ("email", Json::from(email)),
        ("plan", Json::from(plan)),
        ("ok", Json::Bool(true)),
        ("fetched_at", Json::Float(fetched_at)),
        (
            "windows",
            Json::Array(vec![
                window("5h", None, five_used, resets_at),
                window("周", None, weekly_used, resets_at + 100_000.0),
            ]),
        ),
    ]);
    AccountQuota::from_json(&value).unwrap()
}

#[test]
fn normalize_windows_and_exhausted_detection() {
    let now = 1_000.0;
    let healthy = account("plus@example.com", "plus", 40.0, 10.0, 2_000.0, 990.0);
    assert!(healthy.windows_complete);
    assert_eq!(healthy.relay_plan(), "plus");
    assert!(healthy.known_windows());
    assert!(healthy.fresh_windows(now, true));
    assert!(healthy.usable_windows(now, true));
    assert!(healthy.paid_target(now));
    assert!(healthy.exhausted_windows().is_empty());
    let snapshot = normalize_quota(&healthy);
    assert_eq!(snapshot.five_hour.as_ref().unwrap().used_pct, 40.0);
    assert_eq!(snapshot.five_hour.as_ref().unwrap().remaining_pct, 60.0);
    assert_eq!(snapshot.weekly.as_ref().unwrap().used_pct, 10.0);
    assert!(!snapshot.exhausted);

    let exhausted = account("plus@example.com", "plus", 100.0, 10.0, 2_000.0, 990.0);
    assert_eq!(exhausted.exhausted_windows().len(), 1);
    assert_eq!(exhausted.relay_exhaustion().len(), 1);
    assert!(!exhausted.paid_target(now));
    assert!(normalize_quota(&exhausted).exhausted);

    // A backend allowance or usable credits outranks the percentage.
    let mut allowed = exhausted.clone();
    allowed.allowed = Some(true);
    assert!(allowed.exhausted_windows().is_empty());
    let mut credited = exhausted.clone();
    credited.allowed = Some(false);
    credited.credits_declared = Some(true);
    credited.credit_status = Some("active".to_owned());
    credited.credit_balance = Some(5.0);
    assert!(credited.credits_available());
    assert!(credited.exhausted_windows().is_empty());
    assert!(credited.refused());

    // Pro only relays on the two tracked windows; other plans on any window.
    let mut pro = account("pro@example.com", "prolite", 10.0, 10.0, 2_000.0, 990.0);
    pro.windows.push(QuotaWindow {
        label: Some("other".to_owned()),
        duration_mins: Some(60.0),
        used: 100.0,
        resets_at: 2_000.0,
    });
    assert_eq!(pro.relay_plan(), "pro");
    assert_eq!(pro.windows.len(), 3);
    // The extra window makes the parsed list invalid as a complete cache only
    // when incomplete fields are missing; here all entries are complete.
    assert!(pro.windows_complete);
    let mut extra_exhausted = pro.clone();
    extra_exhausted.windows[2].used = 100.0;
    extra_exhausted.windows[0].used = 10.0;
    extra_exhausted.windows[1].used = 10.0;
    assert_eq!(extra_exhausted.exhausted_windows().len(), 1);
    assert!(extra_exhausted.relay_exhaustion().is_empty());
}

#[test]
fn malformed_cache_is_degraded_not_trusted() {
    let bad = Json::parse(
        r#"{"email":"a@example.com","plan":5,"ok":true,"fetched_at":"bad",
            "allowed":"yes","limit_reached":1,"credits_declared":"no",
            "reject_reason":"012345678901234567890123456789012345678901234567890123456789012345",
            "windows":[{"label":"5h","used":101,"resets_at":2000}]}"#,
    )
    .unwrap();
    let parsed = AccountQuota::from_json(&bad).unwrap();
    assert!(!parsed.windows_complete);
    assert!(!parsed.known_windows());
    let sanitized = sanitize_cached_account(&bad);
    assert_eq!(sanitized.bool_at("ok"), Some(false));
    assert!(sanitized
        .get("windows")
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(sanitized.str_at("error_code"), Some("cache_invalid"));
    assert_eq!(sanitized.str_at("plan"), Some("unknown"));
    assert!(sanitized.get("fetched_at").unwrap().is_null());
    assert!(sanitized.get("allowed").unwrap().is_null());
    assert!(sanitized.get("reject_reason").unwrap().is_null());

    let good = Json::parse(
        r#"{"email":"a@example.com","plan":"plus","ok":true,"fetched_at":990,
            "windows":[{"label":"5h","used":10,"resets_at":2000}]}"#,
    )
    .unwrap();
    let sanitized = sanitize_cached_account(&good);
    assert_eq!(sanitized.bool_at("ok"), Some(true));
    assert_eq!(
        sanitized.get("windows").unwrap().as_array().unwrap().len(),
        1
    );
}

#[test]
fn relay_ranking_prefers_healthy_plus_and_honors_origin_plan() {
    let now = 1_000.0;
    let mut accounts = vec![
        account("current@example.com", "plus", 100.0, 100.0, 500.0, 990.0),
        account("healthy@example.com", "plus", 20.0, 20.0, 2_000.0, 990.0),
        account("tight@example.com", "plus", 90.0, 50.0, 2_000.0, 990.0),
        account("emergency@example.com", "plus", 98.0, 99.0, 2_000.0, 990.0),
    ];
    // Weekly-only healthy account is a reserve below the healthy plus.
    let weekly_only = Json::object([
        ("email", Json::from("weekly@example.com")),
        ("plan", Json::from("plus")),
        ("ok", Json::Bool(true)),
        ("fetched_at", Json::Float(990.0)),
        (
            "windows",
            Json::Array(vec![window("周", None, 30.0, 100_000.0)]),
        ),
    ]);
    accounts.push(AccountQuota::from_json(&weekly_only).unwrap());
    let order: Vec<String> =
        relay_candidates(&accounts, Some("current@example.com"), &[], now, None)
            .into_iter()
            .map(|index| accounts[index].email.clone())
            .collect();
    assert_eq!(
        order,
        vec![
            "healthy@example.com",
            "weekly@example.com",
            "tight@example.com",
            "emergency@example.com"
        ]
    );
    let excluded = vec!["healthy@example.com".to_owned()];
    assert_eq!(
        relay_candidate(
            &accounts,
            Some("current@example.com"),
            Some("emergency@example.com"),
            &excluded,
            now,
            None
        )
        .map(|index| accounts[index].email.clone())
        .as_deref(),
        Some("emergency@example.com")
    );
    assert_eq!(
        relay_candidate(
            &accounts,
            Some("current@example.com"),
            Some("excluded-not-present@example.com"),
            &excluded,
            now,
            None
        )
        .map(|index| accounts[index].email.clone())
        .as_deref(),
        Some("weekly@example.com")
    );

    // A Free source only explodes into paid targets; stale cache is ignored.
    let mut free_origin = accounts.clone();
    free_origin[0].plan = "free".to_owned();
    let targets = automatic_targets(
        &free_origin,
        Some("current@example.com"),
        &[],
        None,
        false,
        now,
        None,
    );
    assert_eq!(targets, vec!["healthy@example.com", "tight@example.com"]);
    let mut stale = accounts.clone();
    stale[1].fetched_at = Some(1.0);
    assert!(
        relay_candidates(&stale, Some("current@example.com"), &[], now, None)
            .iter()
            .all(|&index| accounts[index].email != "healthy@example.com")
    );
}

#[test]
fn automatic_targets_reserve_pro_and_respect_pick_and_balance() {
    let now = 1_000.0;
    let accounts = vec![
        account("origin@example.com", "pro", 100.0, 100.0, 500.0, 990.0),
        account("pro@example.com", "pro", 20.0, 20.0, 2_000.0, 990.0),
        account("plus@example.com", "plus", 10.0, 10.0, 2_000.0, 990.0),
    ];
    // Picking a Plus cannot preempt an available Pro for a Pro source.
    let targets = automatic_targets(
        &accounts,
        Some("origin@example.com"),
        &[],
        Some("plus@example.com"),
        false,
        now,
        None,
    );
    assert_eq!(targets, vec!["pro@example.com"]);
    // Picking the Pro address keeps the explicit choice.
    let targets = automatic_targets(
        &accounts,
        Some("origin@example.com"),
        &[],
        Some("pro@example.com"),
        false,
        now,
        None,
    );
    assert_eq!(targets, vec!["pro@example.com"]);
    // An excluded picked account yields no silent fallback for non-free sources.
    let targets = automatic_targets(
        &accounts,
        Some("origin@example.com"),
        &["pro@example.com".to_owned()],
        Some("pro@example.com"),
        false,
        now,
        None,
    );
    assert!(targets.is_empty());

    let origin = account(
        "old@example.com",
        "pro",
        30.0,
        60.0,
        1_000.0 + 190_000.0,
        990.0,
    );
    let target = account(
        "new@example.com",
        "pro",
        20.0,
        40.0,
        1_000.0 + 200_000.0,
        990.0,
    );
    assert!(origin.paid_target(now));
    assert!(target.paid_target(now));
    assert!(balance_target(&origin, &target, now, None));
    let mut busy_target = target.clone();
    busy_target.windows[0].used = 81.0;
    assert!(!balance_target(&origin, &busy_target, now, None));
    let mut different_plan = target.clone();
    different_plan.plan = "plus".to_owned();
    assert!(!balance_target(&origin, &different_plan, now, None));
    assert!(!balance_target(&origin, &target, now, Some(false)));
}

#[test]
fn model_relay_refusals_caps_and_state_roundtrip() {
    let now = 1_000_000.0;
    let mut relay = ModelRelay::new();
    let account = account("pro@example.com", "pro", 10.0, 10.0, now + 10_000.0, now);
    assert!(relay.available(&account, None, now));
    relay.reject(&account, "gpt-5", Some("turn-1"), now);
    assert!(!relay.available(&account, None, now));
    assert!(!relay.available(&account, Some(&["gpt-5".to_owned()]), now));
    assert!(relay.available(&account, Some(&["gpt-6".to_owned()]), now));
    // Duplicate turn rejection does not extend the refusal window.
    let saved = relay.clone();
    relay.reject(&account, "gpt-5", Some("turn-1"), now + 10.0);
    assert_eq!(relay.refused_until, saved.refused_until);
    // Expired refusals are pruned on sync.
    assert!(relay.available(&account, None, now + 86_401.0));
    let state = saved.to_state();
    let restored = ModelRelay::from_state(&state, now);
    assert_eq!(restored.refused_until, saved.refused_until);
    assert!(ModelRelay::from_state(&state, now + 90_000.0)
        .refused_until
        .is_empty());

    let event = ModelSwitchEvent {
        thread_id: "thread-a".to_owned(),
        failure_kind: "model_not_supported".to_owned(),
    };
    relay.switched(std::slice::from_ref(&event), Some(now), now);
    relay.switched(std::slice::from_ref(&event), Some(now + 1.0), now + 1.0);
    assert!(relay.capped("thread-a", now + 2.0));
    assert!(!relay.global_capped(now + 2.0));
    relay.switched(&[event], Some(now + 2.0), now + 2.0);
    assert!(relay.global_capped(now + 3.0));
    assert!(!relay.global_capped(now + 3_700.0));
}

#[test]
fn cooldown_and_exhaustion_round_stop_thrashing() {
    let mut cooldown = RelayCooldown::new();
    assert!(cooldown.allow_auto(0.0));
    cooldown.arm_auto_retry(100.0, 60.0);
    assert!(!cooldown.allow_auto(159.0));
    assert!(cooldown.allow_auto(160.0));
    cooldown.arm_balance(100.0, 600.0);
    assert!(!cooldown.allow_balance(699.0));
    assert!(cooldown.allow_balance(700.0));
    cooldown.arm_recovery_attempt(100.0);
    assert!(!cooldown.allow_recovery(159.0));
    assert!(cooldown.allow_recovery(160.0));
    cooldown.arm_refresh(100.0);
    assert!(!cooldown.allow_refresh(159.9));
    assert!(cooldown.allow_refresh(160.0));

    let windows = vec![QuotaWindow {
        label: Some("5h".to_owned()),
        duration_mins: None,
        used: 100.0,
        resets_at: 2_000.0,
    }];
    let key = ExhaustionKey::new("a@example.com", &windows);
    let mut round = ExhaustionRound::new();
    assert!(round.accept(key.clone()));
    assert!(!round.accept(key));
    let other = ExhaustionKey::new(
        "a@example.com",
        &[QuotaWindow {
            label: Some("5h".to_owned()),
            duration_mins: None,
            used: 100.0,
            resets_at: 3_000.0,
        }],
    );
    assert!(round.accept(other));
}

#[test]
fn next_relay_reset_uses_earliest_fully_reset_account() {
    let now = 1_000.0;
    let first = AccountQuota::from_json(&Json::object([
        ("email", Json::from("a@example.com")),
        ("plan", Json::from("plus")),
        ("ok", Json::Bool(true)),
        ("fetched_at", Json::Float(990.0)),
        (
            "windows",
            Json::Array(vec![
                window("5h", None, 100.0, 1_500.0),
                window("周", None, 10.0, 2_000.0),
            ]),
        ),
    ]))
    .unwrap();
    let second = AccountQuota::from_json(&Json::object([
        ("email", Json::from("b@example.com")),
        ("plan", Json::from("plus")),
        ("ok", Json::Bool(true)),
        ("fetched_at", Json::Float(990.0)),
        (
            "windows",
            Json::Array(vec![
                window("5h", None, 100.0, 1_200.0),
                window("周", None, 100.0, 1_300.0),
            ]),
        ),
    ]))
    .unwrap();
    let excluded = vec!["b@example.com".to_owned()];
    assert_eq!(
        next_relay_reset_at(&[first.clone(), second.clone()], &[], now),
        Some(1_300.0)
    );
    assert_eq!(
        next_relay_reset_at(&[first, second], &excluded, now),
        Some(1_500.0)
    );
}
