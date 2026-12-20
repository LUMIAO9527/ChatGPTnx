use nx_continuation::held_notice::{
    allow_held_notice, evaluate_held_notice, CommandReceipt, HeldNoticeColumns, HeldNoticeInput,
    QueueCard,
};
use nx_vault::json::Json;

type Mutator = Box<dyn Fn(&mut Json)>;
type Edit = (&'static str, Mutator);

const SID: &str = "11111111-1111-4111-8111-111111111111";
const EPOCH: &str = "ep";
const FENCE: i64 = 1_700_000_000_000;
const SEQ: i64 = 35_861;

fn columns() -> HeldNoticeColumns {
    HeldNoticeColumns {
        queue_cards_revision: true,
        queue_cards_message_id: true,
        queue_cards_payload_json: true,
        receipts_method: true,
        receipts_accepted_at: true,
        items_sequence: true,
    }
}

fn item(source: &str) -> Json {
    Json::object([
        ("failure_kind", Json::from("usage_limit")),
        ("source", Json::from(source)),
        ("operation_id", Json::from("op-1")),
        ("commit_fence", Json::Int(FENCE)),
        ("thread_id", Json::from("thread-1")),
        ("turn_id", Json::from("turn-1")),
    ])
}

fn clean_payload(epoch: &str, sequence: i64) -> String {
    Json::object([
        (
            "queuedAt",
            Json::object([
                ("epoch", Json::from(epoch)),
                ("sequence", Json::Int(sequence)),
            ]),
        ),
        ("unattended", Json::Bool(true)),
        ("deliveryMode", Json::from("queue")),
        ("optionsAgent", Json::from("codex")),
        ("holdReason", Json::Null),
        ("returnedReason", Json::Null),
        ("returnedRejection", Json::Null),
        ("consumedAs", Json::Null),
    ])
    .to_compact()
    .unwrap()
}

fn card() -> QueueCard {
    QueueCard {
        session_id: SID.to_owned(),
        epoch: EPOCH.to_owned(),
        message_id: "notice".to_owned(),
        state: "waiting".to_owned(),
        revision: Some(1),
        payload_json: Some(clean_payload(EPOCH, SEQ)),
        receipt: Some(CommandReceipt {
            accepted_at: Some(FENCE - 10),
            caller_key: format!("trusted-local:orchestration:session:{SID}"),
            method: "agentSession.send".to_owned(),
            status: "accepted".to_owned(),
        }),
    }
}

fn evaluate(
    item: &Json,
    cards: &[QueueCard],
    configure: impl FnOnce(&mut HeldNoticeColumns, &mut bool, &mut Option<i64>, &mut bool, &mut bool),
) -> Result<nx_continuation::held_notice::HeldNotice, &'static str> {
    let mut columns = columns();
    let mut bounds = true;
    let mut sequence = Some(SEQ - 1);
    let mut manual_stop = false;
    let mut extra_user_input = false;
    configure(
        &mut columns,
        &mut bounds,
        &mut sequence,
        &mut manual_stop,
        &mut extra_user_input,
    );
    let input = HeldNoticeInput {
        session: SID,
        epoch: EPOCH,
        item,
        commit_fence: FENCE,
        columns,
        cards,
        failure_bounds_verified: bounds,
        status_sequence: sequence,
        manual_stop,
        extra_user_input,
    };
    evaluate_held_notice(&input)
}

#[test]
fn mail_gap_133_allows_single_unattended_local_orchestration_card() {
    for source in ["auto-limit", "manual"] {
        let notice = evaluate(&item(source), &[card()], |_, _, _, _, _| {}).unwrap();
        assert_eq!(notice.session, SID);
        assert_eq!(notice.epoch, EPOCH);
        assert_eq!(notice.fence, FENCE);
        assert_eq!(notice.key, "notice");
        assert_eq!(notice.sequence, SEQ);
        assert_eq!(notice.accepted, FENCE - 10);
        assert_eq!(
            notice.to_json(),
            Json::Array(vec![
                Json::from(SID),
                Json::from(EPOCH),
                Json::Int(FENCE),
                Json::from("notice"),
                Json::Int(SEQ),
                Json::Int(FENCE - 10),
            ])
        );
    }
    let input = HeldNoticeInput {
        session: SID,
        epoch: EPOCH,
        item: &item("auto-limit"),
        commit_fence: FENCE,
        columns: columns(),
        cards: &[card()],
        failure_bounds_verified: true,
        status_sequence: Some(SEQ - 1),
        manual_stop: false,
        extra_user_input: false,
    };
    assert_eq!(allow_held_notice(&input), evaluate_held_notice(&input).ok());
}

#[test]
fn held_notice_rejects_every_unsafe_item_and_schema_guard() {
    let safe_card = [card()];
    for source in ["relay", "recovery", "auto"] {
        assert_eq!(
            evaluate(&item(source), &safe_card, |_, _, _, _, _| {}),
            Err("item_precondition")
        );
    }
    let mutations: Vec<Mutator> = vec![
        Box::new(|row| row.set("failure_kind", Json::from("model_not_supported"))),
        Box::new(|row| {
            row.remove("operation_id");
        }),
        Box::new(|row| row.set("operation_id", Json::from(""))),
        Box::new(|row| row.set("queue_watch", Json::Bool(true))),
        Box::new(|row| row.set("target_review", Json::Bool(true))),
        Box::new(|row| row.set("missed_operation", Json::from("op-0"))),
        Box::new(|row| row.set("require_cancel", Json::Bool(true))),
    ];
    for (index, mutate) in mutations.iter().enumerate() {
        let mut row = item("auto-limit");
        mutate(&mut row);
        assert_eq!(
            evaluate(&row, &safe_card, |_, _, _, _, _| {}),
            Err("item_precondition"),
            "mutation {index}"
        );
    }
    for index in 0..6 {
        let error = evaluate(
            &item("auto-limit"),
            &safe_card,
            |columns, _, _, _, _| match index {
                0 => columns.queue_cards_revision = false,
                1 => columns.queue_cards_message_id = false,
                2 => columns.queue_cards_payload_json = false,
                3 => columns.receipts_method = false,
                4 => columns.receipts_accepted_at = false,
                _ => columns.items_sequence = false,
            },
        );
        assert_eq!(error, Err("schema_drift"));
    }
    assert_eq!(
        evaluate(&item("auto-limit"), &safe_card, |_, _, _, manual, _| {
            *manual = true
        }),
        Err("manual_stop")
    );
    assert_eq!(
        evaluate(&item("auto-limit"), &safe_card, |_, _, _, _, extra| {
            *extra = true
        }),
        Err("extra_user_input")
    );
    assert_eq!(
        evaluate(&item("auto-limit"), &safe_card, |_, bounds, _, _, _| {
            *bounds = false
        }),
        Err("failure_bounds")
    );
    for bad_sequence in [None, Some(SEQ), Some(SEQ - 2)] {
        assert_eq!(
            evaluate(
                &item("auto-limit"),
                &safe_card,
                |_, bounds, sequence, _, _| {
                    *bounds = true;
                    *sequence = bad_sequence;
                }
            ),
            Err("status_sequence")
        );
    }
}

#[test]
fn held_notice_rejects_mixed_queues_manual_pauses_and_unknown_cards() {
    let safe_card = [card()];
    assert_eq!(
        evaluate(&item("auto-limit"), &[], |_, _, _, _, _| {}),
        Err("queue_count")
    );
    let mut second = card();
    second.message_id = "human".to_owned();
    second.receipt = Some(CommandReceipt {
        accepted_at: Some(FENCE - 5),
        caller_key: "user:manual".to_owned(),
        method: "agentSession.send".to_owned(),
        status: "accepted".to_owned(),
    });
    assert_eq!(
        evaluate(
            &item("auto-limit"),
            &[card(), second.clone()],
            |_, _, _, _, _| {}
        ),
        Err("queue_count")
    );
    // Cards from another session or epoch are outside the query scope.
    let mut other_session = card();
    other_session.session_id = "other".to_owned();
    assert_eq!(
        evaluate(&item("auto-limit"), &[other_session], |_, _, _, _, _| {}),
        Err("queue_count")
    );
    let mut other_epoch = card();
    other_epoch.epoch = "other".to_owned();
    assert_eq!(
        evaluate(&item("auto-limit"), &[other_epoch], |_, _, _, _, _| {}),
        Err("queue_count")
    );
    // Withdrawn/dispatched cards are excluded from the pending query.
    for state in ["withdrawn", "dispatched"] {
        let mut row = card();
        row.state = state.to_owned();
        assert_eq!(
            evaluate(&item("auto-limit"), &[row], |_, _, _, _, _| {}),
            Err("queue_count")
        );
    }
    // A paused/duplicate/edited card never qualifies as the one held notice.
    for state in ["paused", "waiting"] {
        let mut row = card();
        row.state = state.to_owned();
        if state == "waiting" {
            row.revision = Some(2);
        }
        assert_eq!(
            evaluate(&item("auto-limit"), &[row], |_, _, _, _, _| {}),
            Err("card_state")
        );
    }
    let mut no_id = card();
    no_id.message_id.clear();
    assert_eq!(
        evaluate(&item("auto-limit"), &[no_id], |_, _, _, _, _| {}),
        Err("card_state")
    );
    for bad_receipt in [
        None,
        Some(CommandReceipt {
            accepted_at: Some(FENCE - 10),
            caller_key: "unknown".to_owned(),
            method: "agentSession.send".to_owned(),
            status: "accepted".to_owned(),
        }),
        Some(CommandReceipt {
            accepted_at: Some(FENCE - 10),
            caller_key: format!("trusted-local:orchestration:session:{SID}"),
            method: "agentSession.queue".to_owned(),
            status: "accepted".to_owned(),
        }),
        Some(CommandReceipt {
            accepted_at: Some(FENCE - 10),
            caller_key: format!("trusted-local:orchestration:session:{SID}"),
            method: "agentSession.send".to_owned(),
            status: "rejected".to_owned(),
        }),
        Some(CommandReceipt {
            accepted_at: None,
            caller_key: format!("trusted-local:orchestration:session:{SID}"),
            method: "agentSession.send".to_owned(),
            status: "accepted".to_owned(),
        }),
    ] {
        let mut row = card();
        row.receipt = bad_receipt;
        assert_eq!(
            evaluate(&item("auto-limit"), &[row], |_, _, _, _, _| {}),
            Err("receipt")
        );
    }
    // Receipts accepted at or after the commit fence are not pre-commit.
    for accepted in [FENCE, FENCE + 1] {
        let mut row = card();
        row.receipt.as_mut().unwrap().accepted_at = Some(accepted);
        assert_eq!(
            evaluate(&item("auto-limit"), &[row], |_, _, _, _, _| {}),
            Err("fence")
        );
    }
    assert_eq!(
        evaluate(&item("auto-limit"), &[card(), card()], |_, _, _, _, _| {}),
        Err("queue_count")
    );
    assert_eq!(
        evaluate(&item("auto-limit"), &safe_card, |_, _, _, _, _| {}),
        Ok(evaluate(&item("auto-limit"), &safe_card, |_, _, _, _, _| {}).unwrap())
    );
}

#[test]
fn held_notice_rejects_every_edited_or_human_payload_variant() {
    let edits: Vec<Edit> = vec![
        (
            "unattended",
            Box::new(|payload| payload.set("unattended", Json::Bool(false))),
        ),
        (
            "holdReason",
            Box::new(|payload| payload.set("holdReason", Json::from("manual"))),
        ),
        (
            "deliveryMode",
            Box::new(|payload| payload.set("deliveryMode", Json::from("steer"))),
        ),
        (
            "optionsAgent",
            Box::new(|payload| payload.set("optionsAgent", Json::from("human"))),
        ),
        (
            "queuedAt.epoch",
            Box::new(|payload| {
                payload
                    .get_mut("queuedAt")
                    .unwrap()
                    .set("epoch", Json::from("other"));
            }),
        ),
        (
            "returnedReason",
            Box::new(|payload| payload.set("returnedReason", Json::from("manual"))),
        ),
        (
            "returnedRejection",
            Box::new(|payload| payload.set("returnedRejection", Json::from("rejected"))),
        ),
        (
            "consumedAs",
            Box::new(|payload| payload.set("consumedAs", Json::from("turn-1"))),
        ),
        (
            "missing holdReason key",
            Box::new(|payload| {
                payload.remove("holdReason");
            }),
        ),
        (
            "missing sequence",
            Box::new(|payload| {
                payload.get_mut("queuedAt").unwrap().remove("sequence");
            }),
        ),
    ];
    for (label, edit) in edits {
        let mut payload = Json::parse(&clean_payload(EPOCH, SEQ)).unwrap();
        edit(&mut payload);
        let mut row = card();
        row.payload_json = Some(payload.to_compact().unwrap());
        assert_eq!(
            evaluate(&item("auto-limit"), &[row], |_, _, _, _, _| {}),
            Err("payload"),
            "{label}"
        );
    }
    let mut broken = card();
    broken.payload_json = Some("broken".to_owned());
    assert_eq!(
        evaluate(&item("auto-limit"), &[broken], |_, _, _, _, _| {}),
        Err("payload")
    );
    let mut missing = card();
    missing.payload_json = None;
    assert_eq!(
        evaluate(&item("auto-limit"), &[missing], |_, _, _, _, _| {}),
        Err("payload")
    );
}

#[test]
fn held_notice_rejects_minimum_sequence_without_integer_underflow() {
    let mut row = card();
    row.payload_json = Some(clean_payload(EPOCH, i64::MIN));
    for status_sequence in [None, Some(i64::MAX), Some(i64::MIN)] {
        let input = HeldNoticeInput {
            session: SID,
            epoch: EPOCH,
            item: &item("auto-limit"),
            commit_fence: FENCE,
            columns: columns(),
            cards: std::slice::from_ref(&row),
            failure_bounds_verified: true,
            status_sequence,
            manual_stop: false,
            extra_user_input: false,
        };
        assert_eq!(
            evaluate_held_notice(&input),
            Err("status_sequence"),
            "{status_sequence:?}"
        );
    }
}
