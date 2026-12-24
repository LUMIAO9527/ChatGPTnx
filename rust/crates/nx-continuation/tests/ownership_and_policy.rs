use nx_continuation::model::{
    before_json, invalid_detection, is_expired, legacy_native, reason_code, stage_timings,
    Ownership, ReasonCode, SwitchFact, TaskRow,
};
use nx_continuation::ownership::{
    classify_ownership, dispatch_ownership, is_native_role, is_nx_orca_role, is_orca_originator,
    resolve_orca_role, split_client_owned_events, DispatchContextRow, DispatchOwnership,
    OrcaDispatchSource,
};
use nx_continuation::policy::{
    explain, reason_of, recheck, source_reason, Failure, ReviewAttempts,
};
use nx_vault::json::Json;

#[test]
fn single_ownership_matrix() {
    assert!(is_native_role(Some("structworker")));
    for role in [
        "external_bot_thread",
        "local_bot_home",
        "bot_thread",
        "ordinary_chat",
    ] {
        assert!(is_nx_orca_role(Some(role)));
        assert!(!is_native_role(Some(role)));
        let decision = classify_ownership(Some("orca"), Some(role));
        assert_eq!(decision.ownership, Ownership::Nx);
        assert!(!decision.is_unknown());
    }
    let native = classify_ownership(Some("orca"), Some("structworker"));
    assert_eq!(native.ownership, Ownership::OrcaNative);
    assert!(native.is_native());
    assert_eq!(native.reason.as_deref(), Some("owned_by_orca_native"));
    assert_eq!(
        classify_ownership(Some("desktop"), None).ownership,
        Ownership::Nx
    );
    assert_eq!(
        classify_ownership(Some("cli"), None).ownership,
        Ownership::Nx
    );
    for unknown in [None, Some("unknown"), Some("unexpected_role")] {
        let decision = classify_ownership(Some("orca"), unknown);
        assert_eq!(decision.ownership, Ownership::Unknown);
        assert!(decision.is_unknown());
        assert!(!decision.is_native());
        assert_eq!(decision.reason.as_deref(), Some("orca_dispatch_unknown"));
    }
    assert!(is_orca_originator(Some(&Json::object([(
        "originator",
        Json::from("Orca_Desktop")
    )]))));
    assert!(!is_orca_originator(Some(&Json::object([(
        "originator",
        Json::from("codex_cli")
    )]))));
}

#[test]
fn dispatch_ownership_and_role_resolution_fail_closed() {
    assert_eq!(dispatch_ownership(&[]), DispatchOwnership::Inactive);
    for status in ["pending", "dispatched", "circuit_broken"] {
        assert_eq!(
            dispatch_ownership(&[DispatchContextRow {
                status: status.to_owned(),
                completed_at: None,
            }]),
            DispatchOwnership::Managed
        );
    }
    for status in [
        "completed",
        "failed",
        "cancelled",
        "canceled",
        "stopped",
        "abandoned",
        "done",
    ] {
        assert_eq!(
            dispatch_ownership(&[DispatchContextRow {
                status: status.to_owned(),
                completed_at: None,
            }]),
            DispatchOwnership::Terminated
        );
    }
    assert_eq!(
        dispatch_ownership(&[DispatchContextRow {
            status: "future_state".to_owned(),
            completed_at: None,
        }]),
        DispatchOwnership::Unknown
    );
    assert_eq!(
        dispatch_ownership(&[DispatchContextRow {
            status: "dispatched".to_owned(),
            completed_at: Some(12.0),
        }]),
        DispatchOwnership::Terminated
    );

    struct Source {
        session: Option<String>,
        ownership: Option<DispatchOwnership>,
    }
    impl OrcaDispatchSource for Source {
        fn submission_session(&self, _thread_id: &str, _turn_id: &str) -> Option<String> {
            self.session.clone()
        }
        fn dispatch_ownership(&self, _session_id: &str) -> Option<DispatchOwnership> {
            self.ownership
        }
    }
    let managed = Source {
        session: Some("sid".to_owned()),
        ownership: Some(DispatchOwnership::Managed),
    };
    assert_eq!(
        resolve_orca_role(&managed, Some("t"), Some("turn"), None),
        "structworker"
    );
    let inactive = Source {
        session: Some("sid".to_owned()),
        ownership: Some(DispatchOwnership::Inactive),
    };
    let ended = Source {
        session: Some("sid".to_owned()),
        ownership: Some(DispatchOwnership::Terminated),
    };
    let role = resolve_orca_role(&ended, Some("t"), Some("turn"), Some("ordinary_chat"));
    assert_eq!(role, "terminated_structworker");
    let decision = classify_ownership(Some("orca"), Some(&role));
    assert_eq!(decision.ownership, Ownership::TerminatedDispatch);
    assert_eq!(decision.reason.as_deref(), Some("orca_dispatch_ended"));
    assert_eq!(
        resolve_orca_role(&inactive, Some("t"), Some("turn"), Some("local_bot_home")),
        "local_bot_home"
    );
    assert_eq!(
        resolve_orca_role(&inactive, Some("t"), Some("turn"), Some("unknown")),
        "ordinary_chat"
    );
    let unknown = Source {
        session: Some("sid".to_owned()),
        ownership: Some(DispatchOwnership::Unknown),
    };
    assert_eq!(
        resolve_orca_role(&unknown, Some("t"), Some("turn"), Some("local_bot_home")),
        "unknown"
    );
    let missing = Source {
        session: None,
        ownership: None,
    };
    assert_eq!(
        resolve_orca_role(&missing, Some("t"), Some("turn"), None),
        "unknown"
    );
    assert_eq!(
        resolve_orca_role(&managed, None, Some("turn"), None),
        "unknown"
    );
    assert_eq!(
        resolve_orca_role(&managed, Some("t"), None, None),
        "unknown"
    );
}

#[test]
fn split_client_owned_events_uses_single_classifier() {
    let event = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("failure_kind", Json::from("usage_limit")),
    ]);
    let events = vec![event.clone()];
    let is_orca = |_thread: &str| true;

    // Dispatch ownership is authoritative regardless of managed/non-managed
    // credential selection: non-managed selection must never send managed
    // events to NX and must never send unknown ownership anywhere.
    for (has_takeover, source) in [
        (false, "system"),
        (true, "system"),
        (false, "managed"),
        (true, "managed"),
    ] {
        for role in [
            "ordinary_chat",
            "local_bot_home",
            "bot_thread",
            "external_bot_thread",
        ] {
            let split = split_client_owned_events(&events, &is_orca, has_takeover, source, &|_| {
                role.to_owned()
            });
            assert!(split.owned.is_empty());
            assert!(split.unknown.is_empty());
            assert_eq!(split.nx_events, vec![0]);
        }
        let owned = split_client_owned_events(&events, &is_orca, has_takeover, source, &|_| {
            "structworker".to_owned()
        });
        assert_eq!(owned.owned, vec![0], "{has_takeover} {source}");
        assert!(owned.unknown.is_empty());
        assert!(owned.nx_events.is_empty());
        let unknown = split_client_owned_events(&events, &is_orca, has_takeover, source, &|_| {
            "unknown".to_owned()
        });
        assert!(unknown.owned.is_empty());
        assert_eq!(unknown.unknown, vec![0], "{has_takeover} {source}");
        assert!(unknown.nx_events.is_empty());
    }
    // Non-quota events and non-Orca originators stay with NX.
    let non_quota = vec![Json::object([
        ("thread_id", Json::from("thread-1")),
        ("failure_kind", Json::from("model_not_supported")),
    ])];
    let split = split_client_owned_events(&non_quota, &is_orca, true, "system", &|_| {
        "structworker".to_owned()
    });
    assert_eq!(split.nx_events, vec![0]);
    let split = split_client_owned_events(&events, &|_| false, true, "system", &|_| {
        "structworker".to_owned()
    });
    assert_eq!(split.nx_events, vec![0]);
}

#[test]
fn timestamp_helpers_and_reason_codes() {
    assert!(before_json(Some(&Json::Int(99)), 100.501));
    assert!(!before_json(Some(&Json::Int(100)), 100.501));
    assert!(before_json(Some(&Json::Float(100.500)), 100.501));
    assert!(!before_json(Some(&Json::Float(100.502)), 100.501));
    assert!(!before_json(None, 100.0));

    assert!(invalid_detection(
        &Json::object([] as [(&str, Json); 0]),
        1000.0
    ));
    assert!(invalid_detection(
        &Json::object([("detected_at", Json::Float(1060.0))]),
        1000.0
    ));
    assert!(!invalid_detection(
        &Json::object([("detected_at", Json::Float(900.0))]),
        1000.0
    ));

    let expired = Json::object([
        ("reason", Json::from("orca_unavailable")),
        ("recheck_until", Json::Float(100.0)),
    ]);
    assert!(is_expired(&expired, 101.0));
    assert!(!is_expired(&expired, 99.0));
    assert!(!is_expired(
        &Json::object([("reason", Json::from("user_stop"))]),
        1000.0
    ));

    let legacy = Json::object([
        ("state", Json::from("blocked")),
        ("orca_role", Json::from("structworker")),
        ("note", Json::from("已换号，等待 Orca 原生接续")),
    ]);
    assert!(legacy_native(&legacy));
    assert_eq!(reason_code(Some(&Json::from("user_stop"))), "user_stop");
    assert_eq!(reason_code(Some(&Json::from("made_up"))), "unknown");
    assert_eq!(reason_code(None), "unknown");
    assert_eq!(
        ReasonCode::OrcaQueuePending.note(),
        "Orca 有待处理的队列消息"
    );
    assert_eq!(
        ReasonCode::from_code("orca_dispatch_unknown"),
        Some(ReasonCode::OrcaDispatchUnknown)
    );

    let timings = stage_timings(&Json::object([
        ("event_at", Json::Float(1.0)),
        ("preflight_at", Json::Float(1.25)),
        ("cred_ready_at", Json::from("invalid")),
        ("client_ready_at", Json::Float(2.5)),
        ("turn_started_at", Json::Float(2.75)),
    ]));
    assert_eq!(timings.int_at("event_to_preflight_ms"), Some(250));
    assert_eq!(timings.int_at("cred_to_ready_ms"), None);
    assert_eq!(timings.int_at("ready_to_turn_ms"), Some(250));
}

#[test]
fn error_taxonomy_recheck_and_bounded_backoff() {
    assert_eq!(
        reason_of(&Failure::ScopeUnavailable, Some("orca")),
        "orca_unavailable"
    );
    assert_eq!(
        reason_of(&Failure::SqliteError("no such column".to_owned()), None),
        "orca_schema_drift"
    );
    assert_eq!(
        reason_of(&Failure::Io("boom".to_owned()), Some("orca")),
        "orca_adapter_error"
    );
    assert_eq!(
        reason_of(&Failure::Io("boom".to_owned()), Some("cli")),
        "unknown"
    );
    assert_eq!(
        reason_of(&Failure::excluded("orca_state_pending"), Some("orca")),
        "orca_state_pending"
    );
    assert_eq!(
        source_reason(
            &Failure::excluded("orca_schema_drift"),
            Some("orca"),
            "orca_schema_drift"
        ),
        "orca_schema_drift"
    );
    assert_eq!(
        source_reason(&Failure::Io("timeout".to_owned()), Some("cli"), "unknown"),
        "source_unavailable"
    );
    assert_eq!(
        source_reason(
            &Failure::Schema("KeyError".to_owned()),
            Some("orca"),
            "unknown"
        ),
        "orca_schema_drift"
    );
    assert_eq!(
        source_reason(
            &Failure::SourceChanged("changed".to_owned()),
            Some("orca"),
            "unknown"
        ),
        "source_changed"
    );
    assert_eq!(
        explain(&Failure::blocked("发送条件已变化"), "unknown"),
        "发送条件已变化"
    );
    assert_eq!(
        explain(
            &Failure::excluded("orca_state_pending"),
            "orca_state_pending"
        ),
        "等待 Orca 会话转为空闲"
    );

    let row = Json::object([
        ("failure_kind", Json::from("usage_limit")),
        ("detected_at", Json::Float(900.0)),
    ]);
    let first = recheck(&row, &Failure::excluded("orca_state_pending"), 1000.0).unwrap();
    assert_eq!(first.number_at("wake_at"), Some(1003.0));
    assert_eq!(first.number_at("recheck_until"), Some(1030.0));
    let with_until = Json::object([
        ("failure_kind", Json::from("usage_limit")),
        ("recheck_until", Json::Float(1005.0)),
    ]);
    assert!(recheck(&with_until, &Failure::excluded("orca_live_work"), 1000.0).is_some());
    assert!(recheck(&with_until, &Failure::excluded("orca_live_work"), 1003.0).is_none());
    assert!(recheck(&row, &Failure::excluded("user_stop"), 1000.0).is_none());
    assert!(recheck(
        &Json::object([("failure_kind", Json::from("model_not_supported"))]),
        &Failure::SqliteBusy,
        1000.0
    )
    .is_none());

    let mut attempts = ReviewAttempts::new();
    assert_eq!(attempts.state("k"), (3.0, 0.0));
    assert!(attempts.due("k", 0.0));
    // One recoverable failure schedules after the old delay and doubles it.
    let mut now = 100.0;
    let mut delay = 3.0;
    for expected_next in [6.0, 12.0, 24.0, 48.0, 60.0, 60.0] {
        let old = delay;
        delay = attempts.defer("k", old, now);
        assert_eq!(delay, expected_next);
        assert!(!attempts.due("k", now + old - 0.001));
        assert!(attempts.due("k", now + old));
        now += old;
    }
    attempts.missed_index_retry("missing", 100.0);
    assert!(!attempts.due("missing", 159.0));
    assert!(attempts.due("missing", 160.0));
    assert_eq!(attempts.delay("missing"), 60.0);
    let active: std::collections::HashSet<String> = ["k".to_owned()].into_iter().collect();
    attempts.prune(&active);
    assert_eq!(attempts.state("missing"), (3.0, 0.0));
}

#[test]
fn task_row_and_switch_fact_serde_compatibility() {
    let row = TaskRow::from_dict(&Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev")),
        ("state", Json::from("queued")),
        ("failure_kind", Json::from("usage_limit")),
        ("custom_field", Json::from("preserved")),
    ]))
    .unwrap();
    assert_eq!(row.thread_id(), "thread-1");
    assert_eq!(row.state(), "queued");
    assert_eq!(row.as_json().str_at("custom_field"), Some("preserved"));
    assert!(TaskRow::from_dict(&Json::object([("state", Json::from("queued"))])).is_err());

    let fact = SwitchFact {
        operation_id: "op".to_owned(),
        origin: "a@example.com".to_owned(),
        target: "b@example.com".to_owned(),
        source: "manual".to_owned(),
        origin_auth_sha: "a".repeat(64),
        target_auth_sha: "b".repeat(64),
        switch_at: 1_700_000_000.123,
        commit_fence: 1_700_000_000_123,
        expected_account_key: "b".repeat(64),
        balance: false,
        models: vec![Json::object([
            ("thread_id", Json::from("t")),
            ("failure_kind", Json::from("model_not_supported")),
        ])],
        enabled: true,
        switch_started_at: Some(1_700_000_000.0),
    };
    let json = fact.to_json();
    assert_eq!(SwitchFact::from_json(&json).unwrap(), fact);
    let mut without_started = json.clone();
    without_started.remove("switch_started_at");
    let parsed = SwitchFact::from_json(&without_started).unwrap();
    assert_eq!(parsed.switch_started_at, None);
    assert!(SwitchFact::from_json(&Json::object([] as [(&str, Json); 0])).is_err());
}
