use nx_continuation::model::SwitchFact;
use nx_continuation::presenter::{
    build_groups, build_summary, display_item, uncertain_accounts, PresenterOptions,
};
use nx_vault::json::Json;

fn switch(
    operation_id: &str,
    origin: &str,
    target: &str,
    target_auth_sha: &str,
    switch_at: f64,
    started: Option<f64>,
) -> SwitchFact {
    SwitchFact {
        operation_id: operation_id.to_owned(),
        origin: origin.to_owned(),
        target: target.to_owned(),
        source: "auto-limit".to_owned(),
        origin_auth_sha: "origin-sha".to_owned(),
        target_auth_sha: target_auth_sha.to_owned(),
        switch_at,
        commit_fence: (switch_at * 1000.0) as i64,
        expected_account_key: "account-key".to_owned(),
        balance: false,
        models: Vec::new(),
        enabled: true,
        switch_started_at: started,
    }
}

fn done_row() -> Json {
    Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("done")),
        ("route", Json::from("orca")),
        ("failure_kind", Json::from("usage_limit")),
        ("target", Json::from("b@example.com")),
        ("operation_id", Json::from("op-1")),
        ("target_auth_sha", Json::from("target-sha")),
        ("linked", Json::from("turn-2")),
        ("note", Json::from("已在 Orca 接续")),
        ("updated_at", Json::Float(2_000.0)),
        ("seen", Json::Bool(false)),
    ])
}

#[test]
fn presenter_separates_intended_target_from_verified_account() {
    let fact = switch(
        "op-1",
        "a@example.com",
        "b@example.com",
        "target-sha",
        1_999.0,
        Some(1_990.0),
    );
    let rows = vec![done_row()];
    let switches = vec![fact.clone()];
    assert!(uncertain_accounts(&rows, &switches).is_empty());
    let options = PresenterOptions {
        details: true,
        metadata: Some(&|_thread: &str| {
            Json::object([
                ("title", Json::from("Synthetic task")),
                ("kind", Json::from("chat")),
            ])
        }),
        ..PresenterOptions::default()
    };
    let groups = build_groups(&rows, &switches, 2_100.0, &options);
    let group = &groups[0];
    assert_eq!(group.str_at("target"), Some("b@example.com"));
    assert_eq!(group.str_at("intended_target"), Some("b@example.com"));
    assert_eq!(group.str_at("verified_account"), Some("b@example.com"));
    assert_eq!(group.str_at("phase"), Some("done"));
    let item = &group.get("items").unwrap().as_array().unwrap()[0];
    assert_eq!(item.str_at("intended_target"), Some("b@example.com"));
    assert_eq!(item.str_at("verified_account"), Some("b@example.com"));
    assert!(item.get("account_unverified").is_none());
    assert_eq!(item.str_at("title"), Some("Synthetic task"));
    assert_eq!(item.str_at("open_target"), Some("thread-1"));
    assert_eq!(item.bool_at("can_ack"), Some(false));

    // A later switch that started before this row finished makes its account
    // unverifiable even though the intended target is still B.
    let mut later = switch(
        "later-op",
        "b@example.com",
        "a@example.com",
        "other-sha",
        1_999.0,
        Some(1_998.0),
    );
    later.origin_auth_sha = "target-sha".to_owned();
    let switches = vec![fact, later];
    let uncertain = uncertain_accounts(&rows, &switches);
    assert!(uncertain.contains("rev-1"));
    let groups = build_groups(&rows, &switches, 2_100.0, &options);
    let group = &groups[0];
    assert_eq!(group.str_at("target"), Some("b@example.com"));
    assert_eq!(group.str_at("intended_target"), Some("b@example.com"));
    assert!(group.get("verified_account").unwrap().is_null());
    let item = &group.get("items").unwrap().as_array().unwrap()[0];
    assert!(item.get("verified_account").unwrap().is_null());
    assert_eq!(item.bool_at("account_unverified"), Some(true));
    assert!(item.str_at("note").unwrap().contains("账号未核实"));

    // A blocked row linked to that turn is also marked unverified.
    let blocked = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-2")),
        ("revision", Json::from("rev-2")),
        ("state", Json::from("blocked")),
        ("route", Json::from("orca")),
        ("note", Json::from("接续后再次失败")),
        ("updated_at", Json::Float(2_001.0)),
    ]);
    let rows = vec![done_row(), blocked];
    assert!(uncertain_accounts(&rows, &switches).contains("rev-2"));
    // Non-Orca routes are not included in the Orca account-proof set.
    let plain = Json::object([
        ("thread_id", Json::from("t")),
        ("revision", Json::from("rev-3")),
        ("state", Json::from("done")),
        ("route", Json::from("cli")),
        ("target", Json::from("x@example.com")),
        ("updated_at", Json::Float(1.0)),
    ]);
    assert!(uncertain_accounts(&[plain], &[]).is_empty());
}

#[test]
fn display_item_retry_ack_and_subagent_projection() {
    let row = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("blocked")),
        ("route", Json::from("orca")),
        ("target", Json::from("b@example.com")),
        ("reason", Json::from("orca_state_pending")),
        ("note", Json::from("等待 Orca 会话转为空闲")),
        ("unresolved", Json::Bool(true)),
        ("updated_at", Json::Float(1.0)),
    ]);
    let ready = |_row: &Json| true;
    let info = Json::object([
        ("kind", Json::from("subagent")),
        ("parent_id", Json::from("parent-1")),
    ]);
    let item = display_item(&row, &info, &ready, false);
    // For an Orca subagent the user opens the original session, not the parent.
    assert_eq!(item.str_at("open_target"), Some("thread-1"));
    assert!(item.get("retry_action").unwrap().is_null());
    assert_eq!(item.bool_at("can_ack"), Some(true));
    assert_eq!(item.str_at("reason"), Some("orca_state_pending"));

    let cli_row = {
        let mut copy = row.clone();
        copy.set("route", Json::from("cli"));
        copy
    };
    let item = display_item(&cli_row, &info, &ready, false);
    assert_eq!(item.str_at("open_target"), Some("parent-1"));
    assert!(item.get("retry_action").unwrap().is_null());
    assert_eq!(item.bool_at("is_subagent"), Some(true));
    // Non-subagent retry uses the same ready probe.
    let item = display_item(
        &cli_row,
        &Json::object([] as [(&str, Json); 0]),
        &ready,
        false,
    );
    assert_eq!(item.str_at("retry_action"), Some("retry"));

    // Unknown reason codes are normalized to `unknown`.
    let mut unknown_reason = cli_row.clone();
    unknown_reason.set("reason", Json::from("future_reason"));
    let item = display_item(&unknown_reason, &info, &ready, false);
    assert_eq!(item.str_at("reason"), Some("unknown"));

    // Unverified failed items append the account warning text.
    let failed = {
        let mut copy = cli_row;
        copy.set("state", Json::from("failed"));
        copy.set("note", Json::from("接续后失败"));
        copy
    };
    let item = display_item(&failed, &info, &ready, true);
    assert_eq!(item.bool_at("account_unverified"), Some(true));
    assert_eq!(item.str_at("note"), Some("接续后失败，账号未核实"));
    let done_unverified = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("done")),
        ("route", Json::from("cli")),
        ("target", Json::from("b@example.com")),
        ("note", Json::from("接续完成")),
    ]);
    let item = display_item(&done_unverified, &info, &ready, true);
    assert_eq!(item.bool_at("start_unverified"), Some(true));
    assert_eq!(item.str_at("note"), Some("原线程启动情况及账号未核实"));
    let done_linked = {
        let mut copy = done_unverified;
        copy.set("linked", Json::from("turn-2"));
        copy
    };
    let item = display_item(&done_linked, &info, &ready, true);
    assert_eq!(item.str_at("note"), Some("原线程已启动，账号未核实"));
}

#[test]
fn groups_legacy_native_summary_and_waiting_account() {
    let legacy_native = Json::object([
        ("thread_id", Json::from("thread-legacy")),
        ("revision", Json::from("rev-legacy")),
        ("state", Json::from("blocked")),
        ("orca_role", Json::from("structworker")),
        ("note", Json::from("已换号，等待 Orca 原生接续")),
        ("updated_at", Json::Float(500.0)),
    ]);
    let groups = build_groups(
        std::slice::from_ref(&legacy_native),
        &[],
        600.0,
        &PresenterOptions {
            details: true,
            ..PresenterOptions::default()
        },
    );
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].int_at("delegated"), Some(1));
    assert_eq!(groups[0].str_at("phase"), Some("done"));
    let item = &groups[0].get("items").unwrap().as_array().unwrap()[0];
    assert_eq!(item.str_at("state"), Some("delegated"));
    assert_eq!(item.str_at("reason"), Some("owned_by_orca_native"));
    assert_eq!(item.str_at("note"), Some("已换号，等待 Orca 原生自动继续"));
    assert!(build_summary(&groups, None, 600.0).is_none());

    let waiting = Json::object([
        ("thread_id", Json::from("thread-1")),
        ("revision", Json::from("rev-1")),
        ("state", Json::from("queued")),
        ("origin", Json::from("a@example.com")),
        ("operation_id", Json::from("op-1")),
        ("note", Json::from("等待可用账号")),
        ("updated_at", Json::Float(500.0)),
    ]);
    let groups = build_groups(
        std::slice::from_ref(&waiting),
        &[],
        600.0,
        &PresenterOptions::default(),
    );
    assert_eq!(groups[0].str_at("phase"), Some("queued"));
    let summary = build_summary(&groups, Some("a@example.com"), 600.0).unwrap();
    assert_eq!(summary.str_at("phase"), Some("waiting_account"));
    let mut seen = waiting.clone();
    seen.set("seen", Json::Bool(true));
    let groups = build_groups(&[seen], &[], 600.0, &PresenterOptions::default());
    assert!(build_summary(&groups, Some("a@example.com"), 600.0).is_none());
    // Another origin does not get the waiting_account treatment.
    let groups = build_groups(&[waiting], &[], 600.0, &PresenterOptions::default());
    assert!(build_summary(&groups, Some("other@example.com"), 600.0).is_none());

    // Recently completed non-delegated groups stay visible for 300 seconds.
    let done = Json::object([
        ("thread_id", Json::from("thread-2")),
        ("revision", Json::from("rev-2")),
        ("state", Json::from("done")),
        ("origin", Json::from("a@example.com")),
        ("target", Json::from("b@example.com")),
        ("operation_id", Json::from("op-2")),
        ("note", Json::from("接续完成")),
        ("updated_at", Json::Float(500.0)),
    ]);
    let groups = build_groups(
        std::slice::from_ref(&done),
        &[],
        600.0,
        &PresenterOptions::default(),
    );
    assert!(build_summary(&groups, None, 700.0).is_some());
    assert!(build_summary(&groups, None, 801.0).is_none());
    // A mixed group reports failure when blocked/failed rows exist.
    let mut failed = done.clone();
    failed.set("state", Json::from("blocked"));
    failed.set("reason", Json::from("user_stop"));
    failed.set("note", Json::from("已关闭接续"));
    let groups = build_groups(&[done, failed], &[], 600.0, &PresenterOptions::default());
    assert_eq!(groups[0].int_at("total"), Some(2));
    assert_eq!(groups[0].int_at("blocked"), Some(1));
    assert_eq!(groups[0].str_at("phase"), Some("failed"));
}
