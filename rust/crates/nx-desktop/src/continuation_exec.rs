//! Product adapters use the same journal reservation and revision checks.
use crate::desktop_resume::{database, text};
use crate::sqlite_ro::{SqlRow, SqlValue, SqliteRead, Winsqlite3};
use nx_continuation::{
    machine::{
        Admission, Attempt, Cut, Evidence, EvidenceSource, HostEvent, PreparedAction, Revision,
        Snapshot, State, Strategy, TurnCondition,
    },
    policy::ContinuationError,
    store::ContinuationStore,
    Ownership,
};
use nx_vault::json::Json;
use std::path::Path;

pub(crate) fn reserve(
    ledger: &mut ContinuationStore,
    row: &Json,
    cut: Cut,
    condition: TurnCondition,
    owner: &str,
    cursor: &str,
    account: &str,
    runtime: &str,
    now: i64,
) -> Result<Option<Attempt>, ContinuationError> {
    let thread = &cut.target.provider_thread;
    let switch = row.str_at("operation_id");
    let revision = Revision {
        cursor: cursor.into(),
        owner_generation: owner.into(),
        switch_operation: switch.map(str::to_owned),
        configuration: 0,
    };
    let snapshot = Snapshot {
        cut: cut.clone(),
        instance: runtime.into(),
        revision: revision.clone(),
        condition,
        ownership: Ownership::Nx,
        competing_writer: false,
        account_ready: switch.is_some(),
        cancelled: false,
        account_route: account.into(),
    };
    let action = PreparedAction {
        cut: cut.clone(),
        expected: revision,
        strategy: Strategy::SendMessage,
    };
    ledger.transaction(now as f64, |ledger| {
        let current_switch = nx_continuation::SwitchFact::from_switches(&ledger.data)
            .pop()
            .is_some_and(|fact| Some(fact.operation_id.as_str()) == switch);
        if !current_switch
            || ledger.data.get_path(&["work", thread]) != Some(row)
            || row.str_at("state") != Some("queued")
        {
            return Ok(None);
        }
        ledger.reserve_attempt(&snapshot, action, runtime, now as f64)
    })
}

pub(crate) fn change(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    now: i64,
    transition: impl FnOnce(&mut Attempt) -> bool,
) -> Result<Option<Attempt>, ContinuationError> {
    ledger.update_attempt(
        &attempt.request().operation,
        attempt.revision(),
        now as f64,
        transition,
    )
}

pub(crate) fn admission(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    now: i64,
    operation: Option<&str>,
    host_request: Option<&str>,
    queued: bool,
) -> Result<Option<Attempt>, ContinuationError> {
    let admission = match operation {
        Some(operation) => Admission::Accepted {
            request: attempt.request().request.clone(),
            operation: operation.into(),
            queued,
        },
        None => Admission::Unknown {
            lookup_key: host_request.map(str::to_owned),
        },
    };
    change(ledger, attempt, now, |attempt| {
        attempt.record_host_admission(admission, host_request.map(str::to_owned))
    })
}

pub(crate) struct StartedTurn {
    pub started_at: i64,
    pub ordinal: i64,
    pub finished: Option<bool>,
}

pub(crate) fn history_start(
    home: &Path,
    thread: &str,
    turn: &str,
    since: i64,
) -> Option<StartedTurn> {
    let path = database(home, "thread_history_")?;
    let rows = Winsqlite3::system()
        .query(
            &path,
            "SELECT status,started_at,completed_at,root_turn_id,rollout_ordinal FROM thread_turns
         WHERE thread_id=?1 AND turn_id=?2 LIMIT 2",
            &[text(thread), text(turn)],
        )
        .ok()?;
    let [row] = rows.as_slice() else { return None };
    let started_at = row
        .int("started_at")
        .filter(|start| *start > 0 && *start >= since)?;
    if row.str("root_turn_id").is_some_and(|root| root != turn) {
        return None;
    }
    let finished = match row.str("status")? {
        "inProgress" if row.int("completed_at").is_none() => None,
        "completed" | "failed" | "interrupted" if row.int("completed_at")? >= started_at => {
            Some(row.str("status") != Some("completed"))
        }
        _ => return None,
    };
    Some(StartedTurn {
        started_at,
        ordinal: row.int("rollout_ordinal")?,
        finished,
    })
}

pub(crate) fn thread_location(home: &Path, thread: &str) -> Option<(String, String)> {
    let rows = Winsqlite3::system()
        .query(
            &database(home, "state_")?,
            "SELECT cwd,rollout_path FROM threads WHERE id=?1 AND archived=0",
            &[text(thread)],
        )
        .ok()?;
    let [row] = rows.as_slice() else { return None };
    let cwd = row.str("cwd")?;
    let rollout = row.str("rollout_path")?;
    (Path::new(cwd).is_absolute() && Path::new(rollout).is_absolute())
        .then(|| (cwd.into(), rollout.into()))
}

pub(crate) fn turn_ordinal(home: &Path, thread: &str, turn: &str) -> Option<i64> {
    let rows = Winsqlite3::system()
        .query(
            &database(home, "thread_history_")?,
            "SELECT rollout_ordinal FROM thread_turns WHERE thread_id=?1 AND turn_id=?2 LIMIT 2",
            &[text(thread), text(turn)],
        )
        .ok()?;
    let [row] = rows.as_slice() else { return None };
    row.int("rollout_ordinal")
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Successor {
    Pending,
    Only(String),
    Conflict,
}

pub(crate) fn single_successor(home: &Path, cut: &Cut, ordinal: i64) -> Option<Successor> {
    let rows = Winsqlite3::system().query(&database(home, "thread_history_")?,
        "SELECT turn_id,rollout_ordinal FROM thread_turns WHERE thread_id=?1
         AND (rollout_ordinal>=?2 OR rollout_ordinal IS NULL)
         ORDER BY rollout_ordinal LIMIT 3",
        &[text(&cut.target.provider_thread), SqlValue::Integer(ordinal)]).ok()?;
    adjacent_successor(&rows, &cut.old_turn, ordinal)
}

fn adjacent_successor(rows: &[SqlRow], old_turn: &str, ordinal: i64) -> Option<Successor> {
    let [old, tail @ ..] = rows else { return None };
    if old.str("turn_id") != Some(old_turn) || old.int("rollout_ordinal") != Some(ordinal) {
        return None;
    }
    match tail {
        [] => Some(Successor::Pending),
        [next] if next.int("rollout_ordinal") == ordinal.checked_add(1) => {
            let turn = next.str("turn_id")?;
            (turn != old_turn && crate::resume_dispatch::valid_thread_id(turn))
                .then(|| Successor::Only(turn.into()))
        }
        _ => Some(Successor::Conflict),
    }
}

pub(crate) fn supersede(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    now: i64,
) -> Option<Attempt> {
    let Some(Admission::Accepted { operation, .. }) = attempt.admission() else {
        return None;
    };
    change(ledger, attempt, now, |a| {
        a.close_admitted(operation, State::Superseded)
    })
    .ok()
    .flatten()
}

pub(crate) fn confirm(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    now: i64,
    turn: &str,
    started: &StartedTurn,
) -> Result<Option<Attempt>, ContinuationError> {
    let Some(Admission::Accepted { operation, .. }) = attempt.admission() else {
        return Ok(None);
    };
    if started.started_at < attempt.dispatched_at()
        || attempt.action().cut.target.host == nx_continuation::machine::Host::ChatGptDesktop
            && operation != turn
    {
        return Ok(None);
    }
    let mut evidence = Evidence {
        cut: attempt.action().cut.clone(),
        cursor: format!("{}:{}", started.started_at, started.ordinal),
        source: EvidenceSource::NxExclusive,
        nx_operation: attempt.request().operation.clone(),
        request: attempt.request().request.clone(),
        host_operation: operation.clone(),
        account_route: attempt.account_route().into(),
        runtime_generation: attempt.runtime_generation().into(),
        event: HostEvent::Started { turn: turn.into() },
    };
    let entered = if matches!(attempt.state(), State::AwaitingStart | State::Reconciling) {
        change(ledger, attempt, now, |a| a.confirm(&evidence))?
    } else {
        None
    };
    let current = entered.as_ref().unwrap_or(attempt);
    if let Some(failed) = started.finished {
        evidence.event = HostEvent::Finished {
            turn: turn.into(),
            failed,
        };
        if let Some(terminal) = change(ledger, current, now, |a| a.confirm(&evidence))? {
            return Ok(Some(terminal));
        }
    }
    Ok(entered)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use nx_continuation::machine::{Host, Target};
    use std::path::PathBuf;

    pub(crate) struct Fixture {
        folder: PathBuf,
        row: Json,
        pub(crate) cut: Cut,
    }

    impl Fixture {
        pub(crate) fn new(host: Host) -> Self {
            let folder =
                std::env::temp_dir().join(format!("nx-continuation-{}", nx_vault::random_hex(8)));
            std::fs::create_dir(&folder).unwrap();
            let thread = "aabbccdd-1111-2222-3333-444444444444";
            let old = "bbbbbbbb-1111-2222-3333-444444444444";
            let cut = Cut {
                target: Target {
                    host,
                    execution_host: "local".into(),
                    profile: "fixture".into(),
                    session: thread.into(),
                    epoch: "first".into(),
                    provider_thread: thread.into(),
                    workspace: "fixture-worktree".into(),
                },
                old_turn: old.into(),
                host_item: None,
            };
            let switch = nx_continuation::SwitchFact {
                operation_id: "switch-1".into(),
                origin: "a@example.invalid".into(),
                target: "b@example.invalid".into(),
                source: "manual".into(),
                origin_auth_sha: "a".repeat(64),
                target_auth_sha: "b".repeat(64),
                switch_at: 10.0,
                commit_fence: 10000,
                expected_account_key: "account".into(),
                balance: false,
                models: vec![],
                enabled: true,
                switch_started_at: None,
            };
            let row = Json::object([
                ("thread_id", thread.into()),
                ("turn_id", old.into()),
                ("operation_id", "switch-1".into()),
                ("state", "queued".into()),
            ]);
            let fixture = Self { folder, row, cut };
            fixture
                .open()
                .transaction(10.0, |ledger| {
                    ledger
                        .data
                        .set("switches", Json::Array(vec![switch.to_json()]));
                    ledger
                        .data
                        .get_mut("work")
                        .unwrap()
                        .set(thread, fixture.row.clone());
                    Ok(())
                })
                .unwrap();
            fixture
        }

        pub(crate) fn open(&self) -> ContinuationStore {
            ContinuationStore::open(&self.folder, 11.0).unwrap()
        }

        pub(crate) fn reserve(&self, ledger: &mut ContinuationStore) -> Option<Attempt> {
            reserve(
                ledger,
                &self.row,
                self.cut.clone(),
                TurnCondition::UsageLimit,
                "owner",
                "1",
                "account",
                "runtime",
                11,
            )
            .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn competing_pollers_see_one_durable_reservation() {
        let fixture = Fixture::new(Host::CodexCli);
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| fixture.reserve(&mut fixture.open()));
            let second = scope.spawn(|| fixture.reserve(&mut fixture.open()));
            [first.join().unwrap(), second.join().unwrap()]
        });
        let reserved = results.into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(reserved.len(), 1);
        let attempt = &reserved[0];
        let mut ledger = fixture.open();
        let dispatching = change(&mut ledger, attempt, 12, Attempt::begin)
            .unwrap()
            .unwrap();
        assert!(change(&mut fixture.open(), attempt, 12, Attempt::begin)
            .unwrap()
            .is_none());
        let accepted = admission(
            &mut ledger,
            &dispatching,
            12,
            Some("dedicated-child"),
            None,
            false,
        )
        .unwrap()
        .unwrap();
        let late = StartedTurn {
            started_at: 25,
            ordinal: 2,
            finished: Some(true),
        };
        let terminal = confirm(
            &mut fixture.open(),
            &accepted,
            26,
            "exact-child-turn",
            &late,
        )
        .unwrap()
        .unwrap();
        assert_eq!(terminal.state(), State::TurnFailed);
        assert_eq!(terminal.successor(), Some("exact-child-turn"));
        assert!(fixture.reserve(&mut fixture.open()).is_none());
    }

    #[test]
    fn a_single_successor_must_follow_the_exact_old_turn_without_a_gap() {
        let old = "bbbbbbbb-1111-2222-3333-444444444444";
        let human = "dddddddd-1111-2222-3333-444444444444";
        let automatic = "cccccccc-1111-2222-3333-444444444444";
        let row = |turn, ordinal| SqlRow {
            columns: vec!["turn_id".into(), "rollout_ordinal".into()],
            values: vec![text(turn), SqlValue::Integer(ordinal)],
        };
        assert_eq!(
            adjacent_successor(&[row(old, 1)], old, 1),
            Some(Successor::Pending)
        );
        assert_eq!(
            adjacent_successor(&[row(old, 1), row(automatic, 2)], old, 1),
            Some(Successor::Only(automatic.into()))
        );
        for ordinals in [[1, 2, 3], [1, 2, 2], [1, 1, 2]] {
            let [a, b, c] = ordinals;
            assert_eq!(
                adjacent_successor(&[row(old, a), row(human, b), row(automatic, c)], old, 1),
                Some(Successor::Conflict)
            );
        }
        assert_eq!(
            adjacent_successor(&[row(old, 1), row(automatic, 3)], old, 1),
            Some(Successor::Conflict)
        );
        assert_eq!(adjacent_successor(&[row(automatic, 2)], old, 1), None);
    }
}

pub(crate) fn exact_writers(
    home: &Path,
    thread: &str,
    turn: &str,
    start: i64,
    end: i64,
) -> Option<Vec<String>> {
    let path = database(home, "logs_")?;
    Winsqlite3::system()
        .query(
            &path,
            "SELECT DISTINCT process_uuid FROM logs WHERE thread_id=?1 AND ts BETWEEN ?2 AND ?3
          AND target='codex_core::session::turn' AND instr(feedback_log_body,?4)>0 LIMIT 2",
            &[
                text(thread),
                SqlValue::Integer(start),
                SqlValue::Integer(end),
                text(&format!("submission.id=\"{turn}\"")),
            ],
        )
        .ok()?
        .iter()
        .map(|row| row.str("process_uuid").map(str::to_owned))
        .collect()
}

pub(crate) fn competing_submission(
    home: &Path,
    cut: &Cut,
    turn: &str,
    since: i64,
    now: i64,
) -> Option<bool> {
    let rows = Winsqlite3::system()
        .query(
            &database(home, "logs_")?,
            "SELECT 1 FROM logs WHERE thread_id=?1 AND ts BETWEEN ?2 AND ?3
          AND target='codex_core::session::turn' AND instr(feedback_log_body,'submission.id=\"')>0
          AND instr(feedback_log_body,?4)=0 AND instr(feedback_log_body,?5)=0 LIMIT 1",
            &[
                text(&cut.target.provider_thread),
                SqlValue::Integer(since),
                SqlValue::Integer(now),
                text(&format!("submission.id=\"{}\"", cut.old_turn)),
                text(&format!("submission.id=\"{turn}\"")),
            ],
        )
        .ok()?;
    Some(!rows.is_empty())
}
