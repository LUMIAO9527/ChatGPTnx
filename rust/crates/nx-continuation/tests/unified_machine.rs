use nx_continuation::{
    machine::*,
    presenter::attempt_row,
    store::{AppendMode, ContinuationStore},
    Ownership,
};
use nx_vault::json::Json;
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    },
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("unified-{}", nx_vault::random_hex(8)));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> ContinuationStore {
        let store = ContinuationStore::open(&self.0, 100.0).unwrap();
        assert!(!store.is_blocked());
        store
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        cut: Cut {
            target: Target {
                host: Host::Orca,
                execution_host: "local".into(),
                profile: "fixture/profile".into(),
                session: "same-session".into(),
                epoch: "epoch-a".into(),
                provider_thread: "provider-thread".into(),
                workspace: "same-cwd".into(),
            },
            old_turn: "failed-provider-turn".into(),
            host_item: Some(("failed-host-item".into(), 9)),
        },
        revision: Revision {
            cursor: "31".into(),
            owner_generation: "owner-9".into(),
            switch_operation: Some("switch-a".into()),
            configuration: 1,
        },
        instance: "binary-a".into(),
        account_route: "system".into(),
        ownership: Ownership::Nx,
        condition: TurnCondition::UsageLimit,
        competing_writer: false,
        account_ready: true,
        cancelled: false,
    }
}

fn action(snapshot: &Snapshot, strategy: Strategy) -> PreparedAction {
    PreparedAction {
        cut: snapshot.cut.clone(),
        expected: snapshot.revision.clone(),
        strategy,
    }
}

#[test]
fn concurrent_aliases_and_strategies_admit_one_claim() {
    let fixture = Fixture::new();
    fixture.open();
    let barrier = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let handles = [Strategy::SendMessage, Strategy::InvokeContinue].map(|strategy| {
            let barrier = barrier.clone();
            let fixture = &fixture;
            scope.spawn(move || {
                let mut store = fixture.open();
                let mut observation = snapshot();
                if strategy == Strategy::SendMessage {
                    observation.cut.host_item = None;
                }
                barrier.wait();
                store
                    .reserve_attempt(
                        &observation,
                        action(&observation, strategy),
                        "runtime",
                        100.0,
                    )
                    .unwrap()
                    .is_some()
            })
        });
        handles.map(|h| h.join().unwrap())
    });
    assert_ne!(results[0], results[1]);
    let store = fixture.open();
    let host_cut = snapshot().cut;
    let mut provider_cut = host_cut.clone();
    provider_cut.host_item = None;
    assert_eq!(store.attempts().count(), 1);
    assert_eq!(
        store.attempt(&host_cut).unwrap().request(),
        store.attempt(&provider_cut).unwrap().request()
    );
}

#[test]
fn an_external_file_lock_prevents_reservation_until_released() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let lock = nx_vault::exclusive_file_lock(&fixture.0.join("continuation.lock")).unwrap();
    let observation = snapshot();
    let prepared = action(&observation, Strategy::SendMessage);
    assert!(store
        .reserve_attempt(&observation, prepared.clone(), "runtime", 100.0)
        .is_err());
    assert_eq!(
        fs::metadata(fixture.0.join("send_once.jsonl"))
            .unwrap()
            .len(),
        0
    );
    drop(lock);
    assert!(store
        .reserve_attempt(&observation, prepared, "runtime", 101.0)
        .unwrap()
        .is_some());
}

#[test]
fn journal_replays_after_fsync_and_blocks_a_new_epoch_until_reconciled() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let projection = fixture.0.join("continuation.json");
    let stale_projection = fs::read(&projection).unwrap();
    let old = snapshot();
    let attempt = store
        .reserve_attempt(&old, action(&old, Strategy::SendMessage), "runtime", 100.0)
        .unwrap()
        .unwrap();
    let operation = &attempt.request().operation;
    let dispatch = store
        .update_attempt(operation, attempt.revision(), 101.0, Attempt::begin)
        .unwrap()
        .unwrap();
    // Keep the fsynced ledger, restore the projection from before either write.
    fs::write(&projection, stale_projection).unwrap();
    let mut reopened = fixture.open();
    let recovered = reopened.attempt(&old.cut).unwrap();
    assert_eq!(recovered.review_state(), State::Reconciling);
    assert_eq!(
        attempt_row(recovered).str_at("continuation_state"),
        Some("Reconciling")
    );
    assert!(reopened.data.get_path(&["attempts", operation]).is_some());
    for admission in [Admission::NotInvoked, Admission::RejectedBeforeAdmission] {
        assert!(reopened
            .update_attempt(operation, dispatch.revision(), 102.0, |a| {
                a.record_admission(admission)
            })
            .unwrap()
            .is_none());
    }
    assert!(reopened
        .update_attempt(operation, 0, 102.0, Attempt::begin)
        .unwrap()
        .is_none());

    let mut new = old.clone();
    new.cut.target.epoch = "epoch-b".into();
    new.cut.target.provider_thread = "new-thread".into();
    assert!(reopened
        .reserve_attempt(&new, action(&new, Strategy::InvokeContinue), "next", 102.0)
        .unwrap()
        .is_none());
    let reconcile = reopened
        .update_attempt(operation, dispatch.revision(), 103.0, Attempt::reconcile)
        .unwrap()
        .unwrap();
    let unknown = reopened
        .update_attempt(operation, reconcile.revision(), 104.0, |a| {
            a.record_admission(Admission::Unknown {
                lookup_key: Some("request-lookup".into()),
            })
        })
        .unwrap()
        .unwrap();
    assert!(reopened
        .update_attempt(operation, unknown.revision(), 105.0, |a| a
            .reserve_fallback(
                action(&old, Strategy::InvokeContinue),
                "new-request".into()
            ))
        .unwrap()
        .is_none());
    reopened
        .transaction(105.0, |store| {
            store.hide_finished_attempts();
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture.open().visible_attempts().count(), 1);
}

#[test]
fn fallback_requires_authoritative_rejection_and_confirmation_requires_causation() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let observation = snapshot();
    let attempt = store
        .reserve_attempt(
            &observation,
            action(&observation, Strategy::InvokeContinue),
            "runtime",
            100.0,
        )
        .unwrap()
        .unwrap();
    let operation = attempt.request().operation.clone();
    let mut revision = 0;
    macro_rules! advance {
        ($transition:expr) => {{
            let current = store
                .update_attempt(&operation, revision, 100.0, $transition)
                .unwrap()
                .unwrap();
            revision = current.revision();
            current
        }};
    }
    advance!(Attempt::begin);
    advance!(|a| a.record_admission(Admission::RejectedBeforeAdmission));
    let fallback = advance!(|a| a.reserve_fallback(
        action(&observation, Strategy::SendMessage),
        "fallback-request".into()
    ));
    assert_eq!(fallback.request().attempt, 2);
    advance!(Attempt::begin);
    advance!(|a| a.record_admission(Admission::Accepted {
        request: "fallback-request".into(),
        operation: "host-operation".into(),
        queued: true,
    }));
    let mut evidence = Evidence {
        cut: observation.cut.clone(),
        cursor: "33".into(),
        source: EvidenceSource::SharedTurn,
        nx_operation: operation.clone(),
        request: "fallback-request".into(),
        host_operation: "host-operation".into(),
        account_route: "system".into(),
        runtime_generation: "runtime".into(),
        event: HostEvent::Started {
            turn: "successor".into(),
        },
    };
    assert!(store
        .update_attempt(&operation, revision, 100.0, |a| a.confirm(&evidence))
        .unwrap()
        .is_none());
    evidence.source = EvidenceSource::NxExclusive;
    evidence.cut.target.epoch = "replacement-epoch".into();
    assert!(store
        .update_attempt(&operation, revision, 100.0, |a| a.confirm(&evidence))
        .unwrap()
        .is_none());
    evidence.cut = observation.cut.clone();
    assert_eq!(advance!(|a| a.confirm(&evidence)).state(), State::Started);
    evidence.cursor = "34".into();
    evidence.event = HostEvent::Finished {
        turn: "successor".into(),
        failed: true,
    };
    assert_eq!(
        advance!(|a| a.confirm(&evidence)).state(),
        State::TurnFailed
    );
    assert_eq!(revision, 7);
    store
        .transaction(108.0, |store| {
            store.hide_finished_attempts();
            Ok(())
        })
        .unwrap();
    let mut restarted = fixture.open();
    assert_eq!(restarted.visible_attempts().count(), 0);
    assert!(restarted
        .reserve_attempt(
            &observation,
            action(&observation, Strategy::SendMessage),
            "runtime",
            109.0
        )
        .unwrap()
        .is_none());
}

#[test]
fn reconciliation_rejects_unbound_negatives_and_persists_exact_proof() {
    for previous_unknown in [false, true] {
        let fixture = Fixture::new();
        let mut store = fixture.open();
        let snap = snapshot();
        let prepared = action(&snap, Strategy::SendMessage);
        let initial = store
            .reserve_attempt(&snap, prepared, "runtime", 100.0)
            .unwrap()
            .unwrap();
        let original = initial.request().clone();
        store
            .update_attempt(&original.operation, 0, 101.0, Attempt::begin)
            .unwrap()
            .unwrap();
        let reconciling = store
            .update_attempt(&original.operation, 1, 102.0, |a| {
                if previous_unknown {
                    a.record_admission(Admission::Unknown {
                        lookup_key: Some("original-lookup".into()),
                    })
                } else {
                    a.reconcile()
                }
            })
            .unwrap()
            .unwrap();
        drop(store);
        let mut store = fixture.open();
        for admission in [
            Admission::NotInvoked,
            Admission::RejectedBeforeAdmission,
            Admission::ConfirmedNotAdmitted {
                operation: "other".into(),
                request: original.request.clone(),
            },
            Admission::ConfirmedNotAdmitted {
                operation: original.operation.clone(),
                request: "other".into(),
            },
        ] {
            assert!(store
                .update_attempt(&original.operation, reconciling.revision(), 103.0, |a| {
                    a.record_admission(admission)
                })
                .unwrap()
                .is_none());
        }
        assert_eq!(store.attempt(&snap.cut), Some(&reconciling));
        let alternate = action(&snap, Strategy::InvokeContinue);
        assert!(store
            .update_attempt(&original.operation, reconciling.revision(), 104.0, |a| {
                a.reserve_fallback(alternate.clone(), "fallback".into())
            })
            .unwrap()
            .is_none());
        assert!(store
            .reserve_attempt(&snap, alternate.clone(), "runtime", 104.0)
            .unwrap()
            .is_none());
        let proof = Admission::ConfirmedNotAdmitted {
            operation: original.operation.clone(),
            request: original.request.clone(),
        };
        let ready = store
            .update_attempt(&original.operation, reconciling.revision(), 105.0, |a| {
                a.record_admission(proof.clone())
            })
            .unwrap()
            .unwrap();
        assert_eq!(ready.state(), State::Ready);
        let mut reopened = fixture.open();
        assert_eq!(
            reopened.attempt(&snap.cut).unwrap().admission(),
            Some(&proof)
        );
        assert!(reopened
            .update_attempt(&original.operation, ready.revision(), 106.0, |a| {
                a.reserve_fallback(alternate, "fallback".into())
            })
            .unwrap()
            .is_some());
    }
}

#[test]
fn remote_cut_survives_fence_changes_and_replays_fenced_keys() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let mut old = snapshot();
    old.cut.target.execution_host = "remote".into();
    let saved = store
        .reserve_attempt(&old, action(&old, Strategy::SendMessage), "runtime", 100.0)
        .unwrap()
        .unwrap();
    drop(store);
    let ledger = fixture.0.join("send_once.jsonl");
    let mut event = Json::parse_bytes(&fs::read(&ledger).unwrap()).unwrap();
    let mut old_key = old.cut.key().0;
    old_key.push("9".into());
    event.set(
        "cut_key",
        Json::Array(old_key.iter().map(Json::from).collect()),
    );
    let mut bytes = event.to_bytes().unwrap();
    bytes.push(b'\n');
    fs::write(&ledger, bytes).unwrap();

    let mut next = old.clone();
    next.cut.host_item.as_mut().unwrap().1 = 99;
    next.cut.target.provider_thread = "new-provider-alias".into();
    next.cut.old_turn = "new-provider-turn".into();
    assert_eq!(old.cut.key(), next.cut.key());
    let mut reopened = fixture.open();
    assert_eq!(reopened.attempt(&next.cut), Some(&saved));
    assert!(reopened
        .reserve_attempt(&next, action(&next, Strategy::SendMessage), "next", 101.0)
        .unwrap()
        .is_none());
    assert!(reopened
        .update_attempt(&saved.request().operation, 0, 102.0, Attempt::begin)
        .unwrap()
        .is_some());
}

#[test]
fn legacy_unresolved_blocks_cut_aliases_and_new_epochs_without_relying_on_thread() {
    for identity in [
        "cut",
        "alias",
        "receipt",
        "retired",
        "prior_owner",
        "remote_fenced_cut",
    ] {
        let fixture = Fixture::new();
        let mut store = fixture.open();
        let mut next = snapshot();
        let mut old = Json::object([
            ("thread_id", Json::from("old-thread")),
            ("turn_id", Json::from("old-turn")),
            ("state", Json::from("failed")),
            ("failure_kind", Json::from("usage_limit")),
            ("unresolved", Json::Bool(true)),
        ]);
        if identity == "retired" {
            old.set("retired_orca_session", Json::from(&next.cut.target.session));
        } else if identity == "prior_owner" {
            old.set(
                "prior_orca_owner",
                Json::object([("session", Json::from(&next.cut.target.session))]),
            );
        } else if identity == "receipt" {
            old.set(
                "receipt",
                Json::object([(
                    "binding",
                    Json::object([("session_id", Json::from(&next.cut.target.session))]),
                )]),
            );
        } else {
            if identity == "remote_fenced_cut" {
                next.cut.target.execution_host = "remote".into();
            }
            let mut key = next.cut.key().0;
            if identity == "remote_fenced_cut" {
                key.push("4".into());
            }
            old.set("cut_key", Json::Array(key.iter().map(Json::from).collect()));
            if identity == "alias" {
                assert!(store.append(&mut old, AppendMode::Claim, 98.0).unwrap());
                old.remove("cut_key");
            }
        }
        store
            .transaction(99.0, |store| {
                store.data.set("history", Json::Array(vec![old]));
                Ok(())
            })
            .unwrap();
        assert!(store.legacy_review(&next.cut).unwrap().1);
        assert!(store
            .reserve_attempt(
                &next,
                action(&next, Strategy::SendMessage),
                "runtime",
                100.0
            )
            .unwrap()
            .is_none());
        next.cut.target.epoch = "new-epoch".into();
        next.cut.host_item = Some(("different-item".into(), 20));
        assert!(store.legacy_review(&next.cut).unwrap().1);
        assert!(store
            .reserve_attempt(
                &next,
                action(&next, Strategy::InvokeContinue),
                "runtime",
                101.0
            )
            .unwrap()
            .is_none());
        next.cut.target.session = "unrelated".into();
        assert!(store
            .reserve_attempt(
                &next,
                action(&next, Strategy::SendMessage),
                "runtime",
                102.0
            )
            .unwrap()
            .is_some());
    }
}

#[test]
fn old_orca_claim_and_hidden_unresolved_row_remain_reviewable() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let observation = snapshot();
    let mut old = Json::object([
        ("thread_id", Json::from("older-provider-alias")),
        ("turn_id", Json::from("older-turn-alias")),
        ("failure_kind", Json::from("usage_limit")),
        ("state", Json::from("failed")),
        ("hidden", Json::Bool(true)),
        ("unresolved", Json::Bool(true)),
        (
            "cut_key",
            Json::Array(
                [
                    "fixture/profile",
                    "same-session",
                    "epoch-a",
                    "failed-host-item",
                ]
                .into_iter()
                .map(Json::from)
                .collect(),
            ),
        ),
    ]);
    assert!(store.append(&mut old, AppendMode::Claim, 90.0).unwrap());
    let claim = old.str_at("claim").unwrap().to_owned();
    store
        .transaction(90.0, |store| {
            store
                .data
                .get_mut("work")
                .unwrap()
                .set("older-provider-alias", old);
            Ok(())
        })
        .unwrap();
    let mut restarted = fixture.open();
    assert_eq!(
        restarted.legacy_review(&observation.cut),
        Some((Some(claim.as_str()), true))
    );
    assert!(restarted
        .reserve_attempt(
            &observation,
            action(&observation, Strategy::SendMessage),
            "runtime",
            100.0
        )
        .unwrap()
        .is_none());
}

#[test]
fn same_turn_resume_keeps_generation_without_claiming_a_successor() {
    let fixture = Fixture::new();
    let mut store = fixture.open();
    let observation = snapshot();
    let attempt = store
        .reserve_attempt(
            &observation,
            action(&observation, Strategy::InvokeContinue),
            "runtime",
            100.0,
        )
        .unwrap()
        .unwrap();
    let request = attempt.request();
    store
        .update_attempt(&request.operation, 0, 101.0, Attempt::begin)
        .unwrap()
        .unwrap();
    store
        .update_attempt(&request.operation, 1, 102.0, |a| {
            a.record_admission(Admission::Accepted {
                request: request.request.clone(),
                operation: "native-action".into(),
                queued: false,
            })
        })
        .unwrap()
        .unwrap();
    store
        .update_attempt(&request.operation, 2, 103.0, |a| {
            a.confirm(&Evidence {
                cut: observation.cut.clone(),
                cursor: "34".into(),
                source: EvidenceSource::NxExclusive,
                nx_operation: request.operation.clone(),
                request: request.request.clone(),
                host_operation: "native-action".into(),
                account_route: "system".into(),
                runtime_generation: "runtime".into(),
                event: HostEvent::SameTurnResumed {
                    generation: "generation-b".into(),
                },
            })
        })
        .unwrap()
        .unwrap();
    let reopened = fixture.open();
    let recovered = reopened.attempt(&observation.cut).unwrap();
    assert_eq!(recovered.state(), State::SameTurnResumed);
    assert_eq!(recovered.resumed_generation(), Some("generation-b"));
    assert_eq!(recovered.successor(), None);
}

struct CountedHost {
    snapshot: Snapshot,
    writes: AtomicUsize,
}

impl ReadAdapter for CountedHost {
    fn probe(&self, target: &Target) -> Capabilities {
        let capability = ChannelCapability {
            command: true,
            parameters: true,
            reachable: true,
            attributable_confirmation: true,
            preserves_context: true,
            conditional_write: true,
            ..Default::default()
        };
        Capabilities {
            target: target.clone(),
            instance: self.snapshot.instance.clone(),
            owner_generation: self.snapshot.revision.owner_generation.clone(),
            account_route: self.snapshot.account_route.clone(),
            inspected_at: 100,
            valid_until: 101,
            send_message: capability,
            invoke_continue: capability,
        }
    }

    fn observe(&self, _: &Target, _: Option<&str>) -> Result<Observation, Ineligible> {
        Ok(Observation {
            snapshot: self.snapshot.clone(),
            events: Vec::new(),
        })
    }

    fn prepare(
        &self,
        snapshot: &Snapshot,
        strategy: Strategy,
    ) -> Result<PreparedAction, Ineligible> {
        Ok(action(snapshot, strategy))
    }

    fn confirm(&self, _: &Target, _: &Request, _: &Admission, _: Option<&str>) -> Vec<Evidence> {
        Vec::new()
    }
}

impl WriteAdapter for CountedHost {
    fn send_message(&self, _: &PreparedAction, _: &Request, _: &str) -> Admission {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Admission::Unknown { lookup_key: None }
    }
    fn invoke_continue(&self, _: &PreparedAction, _: &Request) -> Admission {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Admission::Unknown { lookup_key: None }
    }
}

#[test]
fn shadow_is_read_only_even_when_both_channels_are_ready() {
    let host = CountedHost {
        snapshot: snapshot(),
        writes: AtomicUsize::new(0),
    };
    for strategy in [Strategy::SendMessage, Strategy::InvokeContinue] {
        let assessment = shadow(&host, &host.snapshot.cut.target, None, 100, strategy).unwrap();
        assert_eq!(assessment.state, State::Ready);
        assert_eq!(assessment.prepared.unwrap().strategy, strategy);
    }
    assert_eq!(
        shadow(
            &host,
            &host.snapshot.cut.target,
            None,
            101,
            Strategy::SendMessage
        )
        .unwrap()
        .state,
        State::Blocked
    );
    assert_eq!(host.writes.load(Ordering::SeqCst), 0);
}
