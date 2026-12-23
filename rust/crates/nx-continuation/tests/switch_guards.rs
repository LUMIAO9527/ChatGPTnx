use nx_continuation::model::{SwitchFact, STALE_CODE};
use nx_continuation::policy::{Failure, ReviewAttempts};
use nx_continuation::presenter::{build_groups, PresenterOptions};
use nx_continuation::switch::{
    apply_commit, apply_pre_switch_pending, carry_queued, direct_review, dispatch_fence_guard,
    dispatch_fence_guard_with_evidence, late_switch_row, limit_switch, missed_index,
    pending_credentials, pre_switch_pending, prepare_missed_review, prove_old_process,
    ready_account, retire_row, CommitInput, OwnerEvidence, PreparedReview, ReviewSettings,
};
use nx_vault::credential::CredentialFacts;
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;

type EvidenceMutator = Box<dyn Fn(&mut OwnerEvidence)>;

const BEFORE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TARGET_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TARGET_CONTENT: &str = "content-b";
const TARGET_KEY: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn sha_for(value: &str) -> String {
    digest_hex(value.as_bytes())
}

fn make_fact(
    operation_id: &str,
    origin: &str,
    target: &str,
    source: &str,
    fence_ms: i64,
    started: Option<f64>,
) -> SwitchFact {
    SwitchFact {
        operation_id: operation_id.to_owned(),
        origin: origin.to_owned(),
        target: target.to_owned(),
        source: source.to_owned(),
        origin_auth_sha: sha_for(origin),
        target_auth_sha: sha_for(target),
        switch_at: fence_ms as f64 / 1000.0,
        commit_fence: fence_ms,
        expected_account_key: sha_for(&format!("account:{target}")),
        balance: false,
        models: Vec::new(),
        enabled: true,
        switch_started_at: started,
    }
}

fn base_facts(mtime_ns: u64) -> CredentialFacts {
    CredentialFacts {
        digest: TARGET_DIGEST.to_owned(),
        content: TARGET_CONTENT.to_owned(),
        email: Some("b@example.com".to_owned()),
        subject: Some("subject-b".to_owned()),
        chatgpt_user_id: None,
        workspace: Some("workspace-b".to_owned()),
        account_key: Some(TARGET_KEY.to_owned()),
        mtime_ns,
    }
}

fn target_key() -> &'static str {
    TARGET_KEY
}

#[test]
fn prove_old_process_requires_every_strict_owner_guard() {
    let fence = 1_700_000_000_123_i64;
    let first = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "manual",
        fence,
        Some(1_700_000_000.0),
    );
    let switches = vec![first.clone()];
    let valid = OwnerEvidence {
        dispatch_fence: Some(4),
        runtime: Some(4),
        claim_status: Some("live".to_owned()),
        unreconciled: Some(false),
        owner_start_ms: Some(1_699_999_999_000),
        launched_fence: Some(4),
        launched_route: Some("system".to_owned()),
        auth_mtime_ms: Some(fence),
    };
    assert!(prove_old_process(Some(&valid), &first, &switches, None));
    assert!(prove_old_process(
        Some(&valid),
        &first,
        &switches,
        Some(fence)
    ));
    // Same-byte rollback: auth mtime moved past the recorded commit fence.
    assert!(!prove_old_process(
        Some(&valid),
        &first,
        &switches,
        Some(fence + 1)
    ));
    assert!(!prove_old_process(None, &first, &switches, None));
    let mutations: Vec<EvidenceMutator> = vec![
        Box::new(|e| e.owner_start_ms = Some(900)),
        Box::new(|e| e.owner_start_ms = Some(10_000_000_000_000)),
        Box::new(move |e| e.owner_start_ms = Some(fence)),
        Box::new(|e| e.owner_start_ms = None),
        Box::new(|e| e.runtime = Some(0)),
        Box::new(|e| e.runtime = None),
        Box::new(|e| e.dispatch_fence = Some(5)),
        Box::new(|e| e.launched_fence = Some(5)),
        Box::new(|e| e.launched_fence = None),
        Box::new(|e| e.claim_status = Some("released".to_owned())),
        Box::new(|e| e.unreconciled = Some(true)),
        Box::new(|e| e.launched_route = Some("isolated".to_owned())),
        Box::new(|e| e.auth_mtime_ms = Some(1_699_999_999_000)),
        Box::new(|e| e.auth_mtime_ms = None),
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut evidence = valid.clone();
        mutate(&mut evidence);
        assert!(
            !prove_old_process(Some(&evidence), &first, &switches, None),
            "mutation {index}"
        );
    }
    // Start must be strictly after the preceding commit fence.
    let second_fence = fence + 100_000;
    let second = make_fact(
        "op-2",
        "b@example.com",
        "c@example.com",
        "manual",
        second_fence,
        Some(1_700_000_100.0),
    );
    let two = vec![first, second];
    let late_start = OwnerEvidence {
        owner_start_ms: Some(fence - 100),
        auth_mtime_ms: Some(second_fence),
        ..valid
    };
    assert!(!prove_old_process(Some(&late_start), &two[1], &two, None));
    let fresh = OwnerEvidence {
        owner_start_ms: Some(fence + 500),
        auth_mtime_ms: Some(second_fence),
        ..late_start
    };
    assert!(prove_old_process(Some(&fresh), &two[1], &two, None));
}

#[test]
fn pre_switch_pending_never_blocks_before_the_switch() {
    let last = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        1_000_000,
        None,
    );
    let mut row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev")),
        ("state", Json::from("queued")),
        ("route", Json::from("orca")),
        ("failure_kind", Json::from("usage_limit")),
        ("origin", Json::from("a@example.com")),
        ("origin_auth_sha", Json::from(&last.origin_auth_sha)),
        ("note", Json::from("等待可用账号")),
        ("updated_at", Json::Float(900.0)),
    ]);
    let failure = Failure::excluded(STALE_CODE);
    assert!(pre_switch_pending(&row, &failure, Some(&last)));
    assert!(!pre_switch_pending(
        &row,
        &Failure::excluded("user_stop"),
        Some(&last)
    ));
    let mut stale_origin_row = row.clone();
    stale_origin_row.set("origin_auth_sha", Json::from(&last.target_auth_sha));
    stale_origin_row.set("started_at", Json::Float(500.0));
    assert!(!pre_switch_pending(
        &stale_origin_row,
        &failure,
        Some(&last)
    ));

    apply_pre_switch_pending(&mut row, Some("local_bot_home"), true, 1_000.0);
    assert_eq!(row.str_at("state"), Some("queued"));
    assert_eq!(row.str_at("reason"), Some(STALE_CODE));
    assert_eq!(row.str_at("note"), Some("待切号 · 等待核验 Orca 凭据"));
    assert_eq!(row.str_at("orca_role"), Some("local_bot_home"));
    assert_eq!(row.bool_at("paused"), Some(false));
    assert!(pending_credentials(&row));
    // Presenter reports it as waiting (queued), never as a premature block.
    let groups = build_groups(
        &[row.clone()],
        std::slice::from_ref(&last),
        1_000.0,
        &PresenterOptions {
            details: true,
            ..PresenterOptions::default()
        },
    );
    assert_eq!(groups[0].int_at("blocked"), Some(0));
    assert_eq!(groups[0].int_at("waiting"), Some(1));
    assert_eq!(groups[0].str_at("phase"), Some("queued"));

    let mut native = row.clone();
    native.set("state", Json::from("queued"));
    native.remove("reason");
    apply_pre_switch_pending(&mut native, Some("structworker"), false, 1_001.0);
    assert_eq!(native.str_at("state"), Some("delegated"));
    assert_eq!(native.str_at("reason"), Some("owned_by_orca_native"));
    assert_eq!(native.str_at("note"), Some("已换号，等待 Orca 原生接续"));
    assert_eq!(native.bool_at("paused"), Some(true));
    assert!(pending_credentials(&native));

    // Unknown failures retire with the generic 未发送 note.
    let mut retired = row.clone();
    retire_row(&mut retired, "made_up", 1_002.0);
    assert_eq!(retired.str_at("state"), Some("blocked"));
    assert_eq!(retired.str_at("reason"), Some("unknown"));
    assert_eq!(retired.str_at("note"), Some("未发送"));
    let mut retired_known = row;
    retire_row(&mut retired_known, "orca_live_work", 1_003.0);
    assert_eq!(retired_known.str_at("reason"), Some("orca_live_work"));
    assert_eq!(retired_known.str_at("note"), Some("Orca 仍有工作未结束"));
}

#[test]
fn apply_commit_pending_recovery_requires_target_owner_and_fast_path_switch() {
    let fence_ms = 1_700_000_000_123_i64;
    let live = base_facts(fence_ms as u64 * 1_000_000);
    let started_at = 1_699_999_990.0;
    let completed_at = 1_699_999_995.0;
    let detected_at = 1_699_999_998.0;
    let mut data = Json::object([
        ("version", Json::Int(1)),
        (
            "work",
            Json::object([(
                "thread-1",
                Json::object([
                    ("thread_id", Json::from("thread-1")),
                    ("turn_id", Json::from("turn-1")),
                    ("revision", Json::from("rev-1")),
                    ("state", Json::from("queued")),
                    ("route", Json::from("orca")),
                    ("failure_kind", Json::from("usage_limit")),
                    ("origin", Json::from("a@example.com")),
                    ("origin_auth_sha", Json::from(BEFORE)),
                    ("orca_role", Json::from("local_bot_home")),
                    ("reason", Json::from(STALE_CODE)),
                    ("note", Json::from("待切号 · 等待核验 Orca 凭据")),
                    ("started_at", Json::Float(started_at)),
                    ("completed_at", Json::Float(completed_at)),
                    ("detected_at", Json::Float(detected_at)),
                    ("updated_at", Json::Float(detected_at)),
                ]),
            )]),
        ),
        ("history", Json::Array(Vec::new())),
        ("switches", Json::Array(Vec::new())),
        ("legacy", Json::Array(Vec::new())),
        ("size", Json::Int(0)),
    ]);
    let consumed = |_row: &Json| false;
    let input = CommitInput {
        origin: "a@example.com",
        target: "b@example.com",
        source: "auto-limit",
        before_auth_sha: BEFORE,
        expected_content_sha: Some(TARGET_CONTENT),
        live: Some(&live),
        wanted_account_key: Some(target_key()),
        events: None,
        source_events: None,
        balance: false,
        switch_started_at: Some(1_700_000_000.0),
        enabled: true,
        operation_id: "op-new",
        now: 1_700_000_100.0,
        consumed: &consumed,
    };
    let result = apply_commit(&mut data, &input).unwrap();
    assert_eq!(result.operation_id, "op-new");
    assert_eq!(result.fact.commit_fence, fence_ms);
    assert_eq!(result.fact.switch_at, fence_ms as f64 / 1000.0);
    assert_eq!(result.fact.target_auth_sha, TARGET_DIGEST);
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.bool_at("require_target_owner"), Some(true));
    assert_eq!(row.str_at("target"), Some("b@example.com"));
    assert_eq!(row.str_at("operation_id"), Some("op-new"));
    assert_eq!(row.str_at("state"), Some("queued"));
    assert_eq!(row.int_at("commit_fence"), Some(fence_ms));
    assert_eq!(data.get("switches").unwrap().as_array().unwrap().len(), 1);
    // The persisted switch fact round-trips exactly.
    let fact =
        SwitchFact::from_json(&data.get("switches").unwrap().as_array().unwrap()[0]).unwrap();
    assert_eq!(fact, result.fact);

    // Missing before digest, mismatched content, missing live facts and wrong
    // account key all fail before any mutation.
    for mutate in [
        |input: &mut CommitInput<'_>| input.before_auth_sha = "",
        |input: &mut CommitInput<'_>| input.expected_content_sha = Some("other"),
        |input: &mut CommitInput<'_>| input.live = None,
        |input: &mut CommitInput<'_>| input.wanted_account_key = Some("wrong"),
    ] {
        let mut copy = data.clone();
        let mut bad = CommitInput {
            origin: "a@example.com",
            target: "b@example.com",
            source: "auto-limit",
            before_auth_sha: BEFORE,
            expected_content_sha: Some(TARGET_CONTENT),
            live: Some(&live),
            wanted_account_key: Some(target_key()),
            events: None,
            source_events: None,
            balance: false,
            switch_started_at: Some(1_700_000_000.0),
            enabled: true,
            operation_id: "op-bad",
            now: 1_700_000_100.0,
            consumed: &consumed,
        };
        mutate(&mut bad);
        let error = apply_commit(&mut copy, &bad).err().unwrap();
        assert!(error.to_string().contains("切换后未确认目标凭据"));
        assert_eq!(copy.get("switches").unwrap().as_array().unwrap().len(), 1);
    }
}

#[test]
fn apply_commit_delegates_native_and_handles_deferred_and_late_rows() {
    let fence_ms = 2_000_000_i64;
    let live = base_facts(fence_ms as u64 * 1_000_000);
    let consumed = |_row: &Json| false;
    macro_rules! base_input {
        ($events:expr, $source_events:expr, $source:expr) => {
            CommitInput {
                origin: "a@example.com",
                target: "b@example.com",
                source: $source,
                before_auth_sha: BEFORE,
                expected_content_sha: Some(TARGET_CONTENT),
                live: Some(&live),
                wanted_account_key: Some(target_key()),
                events: $events,
                source_events: $source_events,
                balance: false,
                switch_started_at: Some(1_999.0),
                enabled: true,
                operation_id: "op-new",
                now: 2_100.0,
                consumed: &consumed,
            }
        };
    }
    let row_with = |role: &str, revision: &str, extra: Vec<(&str, Json)>| {
        let mut entries = vec![
            ("thread_id", Json::from("thread-1")),
            ("turn_id", Json::from("turn-1")),
            ("revision", Json::from(revision)),
            ("state", Json::from("queued")),
            ("route", Json::from("orca")),
            ("failure_kind", Json::from("usage_limit")),
            ("origin", Json::from("a@example.com")),
            ("origin_auth_sha", Json::from(BEFORE)),
            ("orca_role", Json::from(role)),
            ("note", Json::from("等待可用账号")),
            ("detected_at", Json::Float(1_500.0)),
            ("updated_at", Json::Float(1_500.0)),
        ];
        for (key, value) in extra {
            if let Some(existing) = entries.iter_mut().find(|(name, _)| *name == key) {
                existing.1 = value;
            } else {
                entries.push((key, value));
            }
        }
        Json::object(entries)
    };
    let make_data = |row: Json| {
        let mut work = Json::Object(Vec::new());
        work.set("thread-1", row);
        Json::object([
            ("version", Json::Int(1)),
            ("work", work),
            ("history", Json::Array(Vec::new())),
            ("switches", Json::Array(Vec::new())),
            ("legacy", Json::Array(Vec::new())),
            ("size", Json::Int(0)),
        ])
    };

    // Native structworker row is delegated, never queued for NX send.
    let mut data = make_data(row_with("structworker", "rev-1", Vec::new()));
    let checked = vec![Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("orca_role", Json::from("structworker")),
        ("orca_asleep", Json::Bool(false)),
    ])];
    let observed = checked.clone();
    apply_commit(
        &mut data,
        &base_input!(Some(&checked), Some(&observed), "auto-limit"),
    )
    .unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("delegated"));
    assert_eq!(row.str_at("reason"), Some("owned_by_orca_native"));
    assert_eq!(row.str_at("note"), Some("已换号，等待 Orca 原生自动继续"));
    assert_eq!(row.str_at("target"), Some("b@example.com"));

    // Non-managed role is queued by the fast path.
    let mut data = make_data(row_with("local_bot_home", "rev-1", Vec::new()));
    let checked_local = vec![Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("orca_role", Json::from("local_bot_home")),
        ("orca_asleep", Json::Bool(false)),
    ])];
    let observed_local = checked_local.clone();
    apply_commit(
        &mut data,
        &base_input!(Some(&checked_local), Some(&observed_local), "auto-limit"),
    )
    .unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("queued"));
    assert_eq!(row.str_at("target"), Some("b@example.com"));
    assert_eq!(row.str_at("operation_id"), Some("op-new"));

    // A reviewed row that was rejected before the switch gets a bounded direct
    // review anchor instead of being quietly dropped.
    let deferred_event = vec![Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("review_reason", Json::from("source_unavailable")),
    ])];
    let mut data = make_data(row_with("local_bot_home", "rev-1", Vec::new()));
    apply_commit(
        &mut data,
        &base_input!(Some(&[]), Some(&deferred_event), "auto-limit"),
    )
    .unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("blocked"));
    assert_eq!(row.str_at("reason"), Some("source_unavailable"));
    assert_eq!(row.str_at("review_operation"), Some("op-new"));
    assert_eq!(row.number_at("review_after"), Some(2_103.0));

    // Non-retryable deferral reasons stay plain blocked rows.
    let plain_event = vec![Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("review_reason", Json::from("owned_by_orca_native")),
    ])];
    let mut data = make_data(row_with("local_bot_home", "rev-1", Vec::new()));
    apply_commit(
        &mut data,
        &base_input!(Some(&[]), Some(&plain_event), "auto-limit"),
    )
    .unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("blocked"));
    assert_eq!(row.str_at("reason"), Some("owned_by_orca_native"));
    assert!(row.get("review_operation").is_none());

    // A late row observed inside [switch_started_at, switch_at] follows the
    // verified switch even though it was not in the triggering set.
    let mut late = row_with("local_bot_home", "rev-1", Vec::new());
    late.set("detected_at", Json::Float(1_999.5));
    let mut data = make_data(late);
    apply_commit(&mut data, &base_input!(Some(&[]), Some(&[]), "auto-limit")).unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("queued"));
    assert_eq!(row.str_at("target"), Some("b@example.com"));

    // Rows outside the late window without validation are source_changed.
    let mut outside = row_with("local_bot_home", "rev-1", Vec::new());
    outside.set("detected_at", Json::Float(1_999.0));
    let mut data = make_data(outside);
    apply_commit(&mut data, &base_input!(Some(&[]), Some(&[]), "auto-limit")).unwrap();
    let row = data.get_path(&["work", "thread-1"]).unwrap();
    assert_eq!(row.str_at("state"), Some("blocked"));
    assert_eq!(row.str_at("reason"), Some("source_changed"));
    assert_eq!(row.str_at("note"), Some("任务来源已变化"));
}

#[test]
fn carry_queued_carries_only_untouched_proven_rows() {
    let first = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        1_000_000,
        Some(995.0),
    );
    let second = make_fact(
        "op-2",
        "b@example.com",
        "c@example.com",
        "auto-limit",
        2_000_000,
        Some(1_995.0),
    );
    let switches = vec![first.clone(), second];
    let row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("queued")),
        ("route", Json::from("cli")),
        ("failure_kind", Json::from("usage_limit")),
        ("operation_id", Json::from("op-1")),
        ("origin", Json::from("a@example.com")),
        ("origin_auth_sha", Json::from(&first.origin_auth_sha)),
        ("target", Json::from("b@example.com")),
        ("target_auth_sha", Json::from(&first.target_auth_sha)),
        ("source", Json::from("auto-limit")),
        ("commit_fence", Json::Int(first.commit_fence)),
        (
            "expected_account_key",
            Json::from(&first.expected_account_key),
        ),
        ("started_at", Json::Float(900.0)),
        ("completed_at", Json::Float(910.0)),
        ("detected_at", Json::Float(920.0)),
        ("updated_at", Json::Float(1_500.0)),
        ("wake_at", Json::Int(0)),
    ]);
    let not_consumed = |_row: &Json| false;
    let mut carried = row.clone();
    assert!(carry_queued(
        &mut carried,
        &switches,
        2_100.0,
        &not_consumed
    ));
    assert_eq!(carried.str_at("operation_id"), Some("op-2"));
    assert_eq!(carried.str_at("target"), Some("c@example.com"));
    assert_eq!(carried.str_at("review_operation"), Some("op-1"));
    assert_eq!(carried.str_at("missed_operation"), Some("op-1"));
    let missed_origin = carried.get("missed_origin").unwrap().as_array().unwrap();
    assert_eq!(missed_origin.len(), 3);
    assert_eq!(missed_origin[0], Json::from("a@example.com"));
    assert_eq!(missed_origin[2], Json::Float(1_500.0));
    assert_eq!(carried.bool_at("crossed"), Some(false));
    assert_eq!(carried.str_at("state"), Some("queued"));

    // Already claimed/consumed rows or paused rows never carry.
    assert!(!carry_queued(&mut row.clone(), &switches, 2_100.0, &|_| {
        true
    }));
    for key in [
        "hidden",
        "paused",
        "claim",
        "require_cancel",
        "linked",
        "unresolved",
        "queue_watch",
    ] {
        let mut blocked = row.clone();
        blocked.set(key, Json::Bool(true));
        assert!(
            !carry_queued(&mut blocked, &switches, 2_100.0, &not_consumed),
            "{key}"
        );
    }
    let mut no_detection = row.clone();
    no_detection.remove("detected_at");
    assert!(!carry_queued(
        &mut no_detection,
        &switches,
        2_100.0,
        &not_consumed
    ));
    // A mismatch with the previous switch fact is rejected.
    let mut mismatch = row;
    mismatch.set("origin", Json::from("other@example.com"));
    assert!(!carry_queued(
        &mut mismatch,
        &switches,
        2_100.0,
        &not_consumed
    ));
}

#[test]
fn limit_switch_and_dispatch_guard_reject_rollback_and_fence_changes() {
    let first = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "manual",
        1_000_000,
        Some(995.0),
    );
    let switches = vec![first.clone()];
    let mut item = first.to_json();
    item.set("thread_id", Json::from("thread-1"));
    item.set("turn_id", Json::from("turn-1"));
    item.set("route", Json::from("orca"));
    item.set("failure_kind", Json::from("usage_limit"));
    let mut copy = item.clone();
    assert_eq!(
        limit_switch(&mut copy, &switches, Some(1_000_000), None),
        Ok(true)
    );
    for (mtime, expected_code) in [
        (Some(1_000_001), STALE_CODE),
        (Some(999_999), STALE_CODE),
        (None, STALE_CODE),
    ] {
        let mut copy = item.clone();
        let error = limit_switch(&mut copy, &switches, mtime, None)
            .err()
            .unwrap();
        assert_eq!(error, Failure::excluded(expected_code));
    }
    let mut cli_item = item.clone();
    cli_item.set("route", Json::from("cli"));
    let error = limit_switch(&mut cli_item, &switches, Some(1_000_001), None)
        .err()
        .unwrap();
    assert_eq!(error, Failure::blocked("目标凭据已重写"));

    // Reset source requires the exact last operation.
    let mut reset = item.clone();
    reset.set("source", Json::from("reset"));
    reset.set("reset_operation", Json::from("op-1"));
    assert_eq!(
        limit_switch(&mut reset, &switches, Some(1_000_000), None),
        Err(Failure::excluded("orca_reset_pending"))
    );
    reset.set("reset_operation", Json::from("wrong"));
    assert_eq!(
        limit_switch(&mut reset, &switches, Some(1_000_000), None),
        Err(Failure::blocked("未确认原账号"))
    );

    // Fact binding changes fail closed.
    for mutate in [
        |row: &mut Json| row.set("source", Json::from("bogus")),
        |row: &mut Json| row.set("origin", Json::from("b@example.com")),
        |row: &mut Json| {
            row.set(
                "target_auth_sha",
                Json::from(row.str_at("origin_auth_sha").unwrap()),
            )
        },
        |row: &mut Json| row.set("operation_id", Json::from("op-other")),
        |row: &mut Json| row.set("commit_fence", Json::Int(1)),
    ] {
        let mut bad = item.clone();
        mutate(&mut bad);
        assert_eq!(
            limit_switch(&mut bad, &switches, Some(1_000_000), None),
            Err(Failure::blocked("未确认切换记录"))
        );
    }
    let mut disabled_fact = first.clone();
    disabled_fact.enabled = false;
    let mut copy = item.clone();
    assert_eq!(
        limit_switch(&mut copy, &[disabled_fact], Some(1_000_000), None),
        Err(Failure::blocked("未确认切换记录"))
    );

    // Missed operation on Orca requires strict old-process proof.
    let missed_fence = 1_700_000_000_123_i64;
    let first_missed = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        missed_fence,
        Some(1_700_000_000.0),
    );
    let second_missed = make_fact(
        "op-2",
        "b@example.com",
        "c@example.com",
        "manual",
        missed_fence + 100_000,
        Some(1_700_000_100.0),
    );
    let two = vec![first_missed.clone(), second_missed.clone()];
    let mut missed = second_missed.to_json();
    missed.set("thread_id", Json::from("thread-1"));
    missed.set("turn_id", Json::from("turn-1"));
    missed.set("route", Json::from("orca"));
    missed.set("failure_kind", Json::from("usage_limit"));
    missed.set("missed_operation", Json::from("op-1"));
    missed.set("review_operation", Json::from("op-1"));
    missed.set(
        "missed_origin",
        Json::Array(vec![
            Json::from("a@example.com"),
            Json::from(&first_missed.origin_auth_sha),
            Json::Float(1_700_000_050.0),
        ]),
    );
    missed.set("started_at", Json::Float(1_699_999_990.0));
    missed.set("completed_at", Json::Float(1_699_999_995.0));
    missed.set("detected_at", Json::Float(1_699_999_999.0));
    missed.set("updated_at", Json::Float(1_700_000_050.0));
    let latest_fence = missed_fence + 100_000;
    let evidence = OwnerEvidence {
        dispatch_fence: Some(4),
        runtime: Some(4),
        claim_status: Some("live".to_owned()),
        unreconciled: Some(false),
        owner_start_ms: Some(1_699_999_999_000),
        launched_fence: Some(4),
        launched_route: Some("system".to_owned()),
        auth_mtime_ms: Some(latest_fence),
    };
    let mut proof = missed.clone();
    assert_eq!(
        limit_switch(&mut proof, &two, Some(latest_fence), None),
        Err(Failure::blocked("未确认旧进程归属"))
    );
    let mut proof = missed.clone();
    assert_eq!(
        limit_switch(&mut proof, &two, Some(latest_fence), Some(&evidence)),
        Ok(true)
    );
    assert_eq!(proof.int_at("prior_commit_fence"), Some(0));
    assert_eq!(proof.int_at("owner_before"), Some(missed_fence));

    // Dispatch fence guard: matching digest+mtime allowed, same-byte rollback
    // (same digest, newer mtime) and digest changes rejected.
    let dispatch_switches = vec![first_missed.clone()];
    let mut row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("state", Json::from("queued")),
        ("route", Json::from("orca")),
        ("failure_kind", Json::from("usage_limit")),
        ("target", Json::from("b@example.com")),
        ("target_auth_sha", Json::from(TARGET_DIGEST)),
        ("commit_fence", Json::Int(missed_fence)),
    ]);
    let live = base_facts((missed_fence as u64) * 1_000_000);
    assert_eq!(
        dispatch_fence_guard(&row, Some(&live), Some("b@example.com"), &dispatch_switches),
        Ok(())
    );
    let rolled_back = base_facts(((missed_fence + 5) as u64) * 1_000_000);
    assert_eq!(
        dispatch_fence_guard(
            &row,
            Some(&rolled_back),
            Some("b@example.com"),
            &dispatch_switches
        ),
        Err(Failure::excluded(STALE_CODE))
    );
    let mut wrong_digest = live.clone();
    wrong_digest.digest = "c".repeat(64);
    assert_eq!(
        dispatch_fence_guard(
            &row,
            Some(&wrong_digest),
            Some("b@example.com"),
            &dispatch_switches
        ),
        Err(Failure::blocked("发送条件已变化"))
    );
    assert_eq!(
        dispatch_fence_guard(&row, Some(&live), Some("a@example.com"), &dispatch_switches),
        Err(Failure::blocked("发送条件已变化"))
    );
    assert_eq!(
        dispatch_fence_guard(&row, None, Some("b@example.com"), &dispatch_switches),
        Err(Failure::blocked("发送条件已变化"))
    );
    row.set("failure_kind", Json::from("model_not_supported"));
    row.set("commit_fence", Json::Int(missed_fence - 1));
    assert_eq!(
        dispatch_fence_guard(&row, Some(&live), Some("b@example.com"), &dispatch_switches),
        Err(Failure::excluded(STALE_CODE))
    );
    row.set("commit_fence", Json::from("not-int"));
    assert_eq!(
        dispatch_fence_guard(&row, Some(&live), Some("b@example.com"), &dispatch_switches),
        Err(Failure::excluded(STALE_CODE))
    );
}

#[test]
fn missed_index_is_unique_and_rejects_ambiguous_or_broken_chains() {
    let first = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "manual",
        1_000_000,
        Some(995.0),
    );
    let second = make_fact(
        "op-2",
        "b@example.com",
        "c@example.com",
        "auto-limit",
        2_000_000,
        Some(1_995.0),
    );
    let switches = vec![first.clone(), second];
    let row = Json::object([
        ("review_operation", Json::from("op-1")),
        (
            "missed_origin",
            Json::Array(vec![
                Json::from("a@example.com"),
                Json::from(&first.origin_auth_sha),
                Json::Float(1_500.0),
            ]),
        ),
        ("started_at", Json::Float(900.0)),
        ("completed_at", Json::Float(910.0)),
        ("detected_at", Json::Float(920.0)),
        ("updated_at", Json::Float(1_500.0)),
    ]);
    assert_eq!(missed_index(&row, &switches), Some(0));
    // Legacy chronology-only lookup (no pending operation) only follows an
    // automatic limit source; a manual first switch is not inferable.
    let mut legacy = row.clone();
    legacy.remove("review_operation");
    assert_eq!(missed_index(&legacy, &switches), None);
    let first_auto = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        1_000_000,
        Some(995.0),
    );
    let switches_auto = vec![first_auto, switches[1].clone()];
    assert_eq!(missed_index(&legacy, &switches_auto), Some(0));
    // Pending operation ambiguity: duplicate operation IDs cannot be resolved.
    let mut ambiguous = switches.clone();
    ambiguous.push(make_fact(
        "op-1",
        "a@example.com",
        "x@example.com",
        "manual",
        3_000_000,
        Some(2_995.0),
    ));
    assert_eq!(missed_index(&row, &ambiguous), None);

    // Chronology breaks fail closed.
    for (key, value) in [
        ("started_at", Json::Float(996.0)),
        ("completed_at", Json::Float(899.0)),
        ("detected_at", Json::Float(996.0)),
    ] {
        let mut broken = row.clone();
        broken.set(key, value);
        assert_eq!(missed_index(&broken, &switches), None, "{key}");
    }
    let mut missing_began = switches.clone();
    missing_began[0].switch_started_at = None;
    let mut legacy_missing = legacy.clone();
    legacy_missing.remove("review_operation");
    assert_eq!(missed_index(&legacy_missing, &missing_began), None);

    // Non-contiguous or duplicate-account chains fail closed.
    let mut wrong_origin = switches.clone();
    wrong_origin[1].origin = "x@example.com".to_owned();
    let mut pending_second = row.clone();
    pending_second.set("review_operation", Json::from("op-2"));
    let mut missed_second = pending_second.clone();
    missed_second.set(
        "missed_origin",
        Json::Array(vec![
            Json::from("b@example.com"),
            Json::from(&switches[1].origin_auth_sha),
            Json::Float(2_500.0),
        ]),
    );
    missed_second.set("started_at", Json::Float(1_900.0));
    missed_second.set("completed_at", Json::Float(1_910.0));
    missed_second.set("detected_at", Json::Float(1_920.0));
    assert_eq!(missed_index(&missed_second, &wrong_origin), None);

    let mut wrong_at = switches.clone();
    wrong_at[1].switch_at += 0.5;
    assert_eq!(missed_index(&row, &wrong_at), None);
    let mut disabled = switches.clone();
    disabled[1].enabled = false;
    assert_eq!(missed_index(&row, &disabled), None);
    let mut balance_fact = switches.clone();
    balance_fact[1].balance = true;
    assert_eq!(missed_index(&row, &balance_fact), None);
    let mut target_dup = switches.clone();
    target_dup[1].target = "b@example.com".to_owned();
    assert_eq!(missed_index(&row, &target_dup), None);
}

#[test]
fn post_switch_review_selects_only_eligible_unclaimed_rows() {
    let first = make_fact(
        "op-1",
        "b@example.com",
        "c@example.com",
        "auto-limit",
        2_000_000,
        Some(1_995.0),
    );
    let switches = vec![first];
    let row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("blocked")),
        ("route", Json::from("orca")),
        ("failure_kind", Json::from("usage_limit")),
        ("orca_role", Json::from("local_bot_home")),
        ("origin", Json::from("b@example.com")),
        ("origin_auth_sha", Json::from(&switches[0].origin_auth_sha)),
        ("reason", Json::from("source_unavailable")),
        ("note", Json::from("暂时无法读取任务来源，等待复核")),
        ("review_operation", Json::from("op-1")),
        ("review_after", Json::Float(2_010.0)),
        ("started_at", Json::Float(1_900.0)),
        ("completed_at", Json::Float(1_910.0)),
        ("detected_at", Json::Float(1_920.0)),
        ("updated_at", Json::Float(2_500.0)),
        ("wake_at", Json::Int(0)),
    ]);
    let not_consumed = |_row: &Json| false;
    let settings = ReviewSettings {
        task_continuation: true,
        store_blocked: false,
        desktop_transitioning: false,
        stop: false,
    };
    let mut attempts = ReviewAttempts::new();
    match prepare_missed_review(
        &row,
        &switches,
        2_100.0,
        &settings,
        &attempts,
        &not_consumed,
    ) {
        PreparedReview::Ready {
            row: prepared,
            index,
            key,
            delay,
        } => {
            assert_eq!(index, 0);
            assert_eq!(key, "op-1:rev-1");
            assert_eq!(delay, 3.0);
            assert_eq!(prepared.str_at("target"), Some("c@example.com"));
            assert_eq!(prepared.str_at("missed_operation"), Some("op-1"));
            assert_eq!(prepared.bool_at("crossed"), Some(true));
            assert_eq!(prepared.bool_at("orca_asleep"), Some(false));
            assert_eq!(prepared.str_at("state"), Some("queued"));
            let missed_origin = prepared.get("missed_origin").unwrap().as_array().unwrap();
            assert_eq!(missed_origin[0], Json::from("b@example.com"));
        }
        other => panic!("expected ready review, got {other:?}"),
    }
    // Backoff: after one deferral the same key waits until `now + old_delay`.
    let next_delay = attempts.defer_after_error("op-1:rev-1", 2_100.0);
    assert_eq!(next_delay, 6.0);
    assert!(matches!(
        prepare_missed_review(
            &row,
            &switches,
            2_102.0,
            &settings,
            &attempts,
            &not_consumed
        ),
        PreparedReview::Wait
    ));

    // Unclaimed guard: claimed/linked/unresolved/paused/hidden rows are skipped.
    for key in [
        "claim",
        "linked",
        "unresolved",
        "paused",
        "hidden",
        "queue_watch",
        "require_cancel",
    ] {
        let mut blocked = row.clone();
        blocked.set(key, Json::Bool(true));
        assert!(
            matches!(
                prepare_missed_review(
                    &blocked,
                    &switches,
                    2_200.0,
                    &settings,
                    &attempts,
                    &not_consumed
                ),
                PreparedReview::Skip
            ),
            "{key}"
        );
    }
    assert!(matches!(
        prepare_missed_review(&row, &switches, 2_200.0, &settings, &attempts, &|_| true),
        PreparedReview::Skip
    ));
    // Invalid detection expires the review instead of resending.
    let fresh_attempts = ReviewAttempts::new();
    let mut expired = row.clone();
    expired.set("detected_at", Json::Float(2_600.0));
    assert!(matches!(
        prepare_missed_review(
            &expired,
            &switches,
            2_100.0,
            &settings,
            &fresh_attempts,
            &not_consumed
        ),
        PreparedReview::Expired
    ));
    let mut missing_detection = row.clone();
    missing_detection.remove("detected_at");
    assert!(matches!(
        prepare_missed_review(
            &missing_detection,
            &switches,
            2_100.0,
            &settings,
            &fresh_attempts,
            &not_consumed
        ),
        PreparedReview::Expired
    ));
    // Stop/blocked/disabled settings skip everything.
    for broken in [
        ReviewSettings {
            task_continuation: false,
            ..settings
        },
        ReviewSettings {
            store_blocked: true,
            ..settings
        },
        ReviewSettings {
            desktop_transitioning: true,
            ..settings
        },
        ReviewSettings {
            stop: true,
            ..settings
        },
    ] {
        assert!(matches!(
            prepare_missed_review(&row, &switches, 2_100.0, &broken, &attempts, &not_consumed),
            PreparedReview::Skip
        ));
    }

    // Direct review opt-in and late-switch helper.
    let mut direct_row = row.clone();
    direct_row.set("operation_id", Json::from("op-1"));
    direct_row.set("source", Json::from("auto-limit"));
    direct_row.set("state", Json::from("blocked"));
    assert!(direct_review(&direct_row, 100.0).is_some());
    direct_row.set("crossed", Json::Bool(true));
    assert!(direct_review(&direct_row, 100.0).is_none());
    direct_row.set("missed_operation", Json::from("op-0"));
    assert!(direct_review(&direct_row, 100.0).is_some());
    let fact = &switches[0];
    assert!(late_switch_row(
        &Json::object([("detected_at", Json::Float(1_999.5))]),
        fact
    ));
    assert!(!late_switch_row(
        &Json::object([("detected_at", Json::Float(1_990.0))]),
        fact
    ));
    // ready_account with asleep Orca blocks with orca_sleeping.
    let mut asleep = direct_row;
    asleep.set("route", Json::from("orca"));
    asleep.set("orca_asleep", Json::Bool(true));
    asleep.set("state", Json::from("queued"));
    asleep.set("target", Json::Null);
    ready_account(&mut asleep, &switches[0], 100.0);
    assert_eq!(asleep.str_at("state"), Some("blocked"));
    assert_eq!(asleep.str_at("reason"), Some("orca_sleeping"));
}

#[test]
fn unknown_dispatch_ownership_is_blocked_and_never_queued() {
    let fact = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        1_000_000,
        Some(995.0),
    );
    for role in [None, Some("unknown"), Some("unexpected_role")] {
        let mut row = Json::object([
            ("thread_id", Json::from("thread-1")),
            ("turn_id", Json::from("turn-1")),
            ("revision", Json::from("rev-1")),
            ("state", Json::from("queued")),
            ("route", Json::from("orca")),
            ("failure_kind", Json::from("usage_limit")),
            ("origin", Json::from("a@example.com")),
            ("origin_auth_sha", Json::from(&fact.origin_auth_sha)),
            ("reason", Json::from(STALE_CODE)),
        ]);
        if let Some(role) = role {
            row.set("orca_role", Json::from(role));
        }
        ready_account(&mut row, &fact, 1_000.0);
        assert_eq!(row.str_at("state"), Some("blocked"), "{role:?}");
        assert_eq!(
            row.str_at("reason"),
            Some("orca_dispatch_unknown"),
            "{role:?}"
        );
        assert_eq!(row.str_at("note"), Some("未确认 Orca 派工结构"));
        assert_ne!(row.str_at("state"), Some("queued"));
    }
}

#[test]
fn require_target_owner_requires_process_evidence_without_missed_operation() {
    let fence_ms = 1_700_000_000_123_i64;
    let fact = make_fact(
        "op-1",
        "a@example.com",
        "b@example.com",
        "auto-limit",
        fence_ms,
        Some(1_700_000_000.0),
    );
    let switches = vec![fact.clone()];
    let mut row = fact.to_json();
    row.set("thread_id", Json::from("thread-1"));
    row.set("turn_id", Json::from("turn-1"));
    row.set("route", Json::from("orca"));
    row.set("failure_kind", Json::from("usage_limit"));
    row.set("require_target_owner", Json::Bool(true));
    assert!(row.get("missed_operation").is_none());

    let mut without_owner = row.clone();
    assert_eq!(
        limit_switch(&mut without_owner, &switches, Some(fence_ms), None),
        Err(Failure::blocked("未确认旧进程归属"))
    );
    let evidence = OwnerEvidence {
        dispatch_fence: Some(4),
        runtime: Some(4),
        claim_status: Some("live".to_owned()),
        unreconciled: Some(false),
        owner_start_ms: Some(1_699_999_999_000),
        launched_fence: Some(4),
        launched_route: Some("system".to_owned()),
        auth_mtime_ms: Some(fence_ms),
    };
    let mut with_owner = row.clone();
    assert_eq!(
        limit_switch(&mut with_owner, &switches, Some(fence_ms), Some(&evidence)),
        Ok(true)
    );
    let mut released = evidence.clone();
    released.claim_status = Some("released".to_owned());
    let mut with_released = row.clone();
    assert_eq!(
        limit_switch(
            &mut with_released,
            &switches,
            Some(fence_ms),
            Some(&released)
        ),
        Err(Failure::blocked("未确认旧进程归属"))
    );

    let mut live = base_facts((fence_ms as u64) * 1_000_000);
    live.digest = fact.target_auth_sha.clone();
    assert_eq!(
        dispatch_fence_guard(&row, Some(&live), Some("b@example.com"), &switches),
        Err(Failure::blocked("未确认旧进程归属"))
    );
    assert_eq!(
        dispatch_fence_guard_with_evidence(
            &row,
            Some(&live),
            Some("b@example.com"),
            &switches,
            None
        ),
        Err(Failure::blocked("未确认旧进程归属"))
    );
    assert_eq!(
        dispatch_fence_guard_with_evidence(
            &row,
            Some(&live),
            Some("b@example.com"),
            &switches,
            Some(&released)
        ),
        Err(Failure::blocked("未确认旧进程归属"))
    );
    assert_eq!(
        dispatch_fence_guard_with_evidence(
            &row,
            Some(&live),
            Some("b@example.com"),
            &switches,
            Some(&evidence)
        ),
        Ok(())
    );

    // Rows that never requested target-owner proof keep their prior behavior.
    let mut no_requirement = row.clone();
    no_requirement.remove("require_target_owner");
    assert_eq!(
        dispatch_fence_guard(
            &no_requirement,
            Some(&live),
            Some("b@example.com"),
            &switches
        ),
        Ok(())
    );
    let mut no_requirement_limit = no_requirement;
    assert_eq!(
        limit_switch(&mut no_requirement_limit, &switches, Some(fence_ms), None),
        Ok(true)
    );
}
