//! Single-flight bot review. No CLI or SQLite work on the window thread.
use super::Service;
use crate::ports::{Clock, SystemClock};
use crate::resume_dispatch::{
    expire_orca_awaiting_starts, CliFailure, CliFailureKind, NativeOrcaCli, OrcaCliRunner,
    ResumeDispatchOptions, ResumeDispatcher,
};
use crate::vault_store::Store;
use crate::OrcaRead;
use nx_vault::json::Json;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(super) struct BotPoll {
    cli: PathBuf,
    due: Instant,
    cancelled: Arc<AtomicBool>,
    running: Option<JoinHandle<(bool, i64)>>,
    watch_until: i64,
    pending: bool,
    until: Instant,
}
#[derive(Debug, PartialEq, Eq)]
enum ReviewMode {
    Full,
    ExpiryOnly,
}

impl BotPoll {
    fn review_mode(&self, now: Instant, wall_now: i64) -> Option<ReviewMode> {
        if !self.pending || now < self.due {
            return None;
        }
        // The deadline ends host polling. The local expiry sweep still has
        // to run even if the next tick arrives long after that deadline.
        if now >= self.until && self.watch_until <= wall_now {
            Some(ReviewMode::ExpiryOnly)
        } else {
            Some(ReviewMode::Full)
        }
    }
}

impl Drop for BotPoll {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release)
    }
}

struct GuardedCli {
    inner: NativeOrcaCli,
    store: Store,
    cancelled: Arc<AtomicBool>,
    expected_digest: String,
    commit: i64,
}
impl GuardedCli {
    fn stopped() -> CliFailure {
        CliFailure {
            kind: CliFailureKind::NotSubmitted,
            message: "接续条件已变化".into(),
            reply: Json::Null,
            timed_out: false,
            request_id: None,
        }
    }
}

impl OrcaCliRunner for GuardedCli {
    fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Self::stopped());
        }
        if !args.starts_with(&["agent", "send"]) {
            return self.inner.run(args);
        }
        // Serialize just the admission with account replacement. Do not hold
        // the continuation ledger lock over CLI or filesystem calls.
        let _lock = nx_vault::exclusive_store_lock(self.store.snapshots_dir())
            .map_err(|_| Self::stopped())?;
        let _settings = nx_vault::exclusive_file_lock(
            &self
                .store
                .state_path()
                .with_extension("mobile-settings.lock"),
        )
        .map_err(|_| Self::stopped())?;
        let facts = nx_vault::credential::credential_facts(self.store.auth_path())
            .ok_or_else(Self::stopped)?;
        let settings = read_settings(&self.store).ok_or_else(Self::stopped)?;
        if self.cancelled.load(Ordering::Acquire)
            || facts.digest != self.expected_digest
            || facts.mtime_ms() != self.commit
            || settings.str_at("resume_message") != args.get(3).copied()
            || crate::account_switch::journal_requires_recovery(&self.store).unwrap_or(true)
        {
            return Err(Self::stopped());
        }
        self.inner.run(args)
    }
}

pub(crate) fn read_settings(store: &Store) -> Option<Json> {
    let path = store.state_path();
    nx_vault::atomic::assert_safe_path(&path).ok()?;
    let doc = Json::parse_bytes(&std::fs::read(&path).ok()?).ok()?;
    let raw = doc.get("settings")?;
    raw.as_object()?;
    if raw
        .get("task_continuation")
        .is_some_and(|v| v.as_bool() != Some(true))
    {
        return None;
    }
    if raw
        .get("resume_message")
        .is_some_and(|v| !nx_vault::settings::valid_setting("resume_message", v))
    {
        return None;
    }
    Some(nx_vault::settings::settings_from_state(&doc))
}

fn review(
    store: Store,
    cli: PathBuf,
    cancelled: Arc<AtomicBool>,
    deadline: &mut i64,
    mode: ReviewMode,
) -> bool {
    if cancelled.load(Ordering::Acquire) {
        return false;
    }
    if expire_orca_awaiting_starts(store.data_dir(), SystemClock.now_unix()).is_err() {
        return true;
    }
    if mode == ReviewMode::ExpiryOnly {
        *deadline = 0;
        return false;
    }
    if !store.data_dir().join("continuation.json").is_file()
        || crate::account_switch::journal_requires_recovery(&store).unwrap_or(true)
    {
        return false;
    }
    let Some(settings) = read_settings(&store) else {
        return false;
    };
    let Some(message) = settings.str_at("resume_message") else {
        return false;
    };
    let Some(facts) = nx_vault::credential::credential_facts(store.auth_path()) else {
        return false;
    };
    let reader = OrcaRead::system().with_store_dir(store.data_dir());
    let desktop = crate::desktop_resume::poll(&store, &reader, &settings, &cancelled).max(
        crate::codex_cli_resume::poll(&store, &reader, &settings, &cancelled),
    );
    if !cli.is_absolute() || !cli.is_file() {
        *deadline = desktop;
        return desktop > 0;
    }
    let runner = GuardedCli {
        inner: NativeOrcaCli::new(cli),
        store: store.clone(),
        cancelled: cancelled.clone(),
        commit: facts.mtime_ms(),
        expected_digest: facts.digest,
    };
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &runner,
        &SystemClock,
        store.data_dir(),
        store.codex_home(),
    )
    .with_unified_execution();
    let options = ResumeDispatchOptions::default();
    if !cancelled.load(Ordering::Acquire) && dispatcher.discover_switched_bots(&options).is_err() {
        // A busy journal can prevent discovery before the first row exists.
        // Bound this fallback to the account change, never to the last retry.
        *deadline = (*deadline)
            .max(desktop)
            .max(runner.commit.div_euclid(1000).saturating_add(5 * 3600));
        return true;
    }
    if cancelled.load(Ordering::Acquire) {
        return false;
    }
    let retry = dispatcher
        .poll_switched_bots(message, &options)
        .map_or(true, |results| {
            results.is_empty()
                || results.iter().any(|o| {
                    matches!(
                        o.reason.as_deref(),
                        Some(
                            "orca_account_pending"
                                | "orca_native_pending"
                                | "orca_runtime_pending"
                                | "orca_waiting"
                        )
                    )
                })
        });
    let Ok(until) = dispatcher.pending_bot_deadline() else {
        return true;
    };
    *deadline = desktop.max(until.unwrap_or_default());
    retry || *deadline > 0
}

impl Service {
    /// Enabled by the installed desktop only. Headless checks and synthetic
    /// test services never discover a user's Orca installation.
    pub fn enable_bot_poll(&mut self, cli: PathBuf) {
        #[cfg(windows)]
        {
            self.auto_limit = self.store.as_ref().map(super::auto_limit::Watcher::new);
        }
        self.bot_resume = Some(BotPoll {
            cli,
            due: Instant::now(),
            cancelled: Arc::new(AtomicBool::new(false)),
            running: None,
            watch_until: 0,
            pending: true,
            until: Instant::now() + Duration::from_secs(180),
        });
    }
    pub(super) fn cancel_bot_poll(&mut self) {
        #[cfg(windows)]
        if let Some(w) = &mut self.auto_limit {
            w.cancel()
        }
        if let Some(task) = &mut self.bot_resume {
            task.cancelled.store(true, Ordering::Release);
            task.due = Instant::now();
            task.pending = true;
            task.watch_until = 0;
            task.until = Instant::now() + Duration::from_secs(180);
        }
    }
    pub(crate) fn poll_bot_resume(&mut self) -> bool {
        self.poll_codex_download();
        #[cfg(windows)]
        self.poll_early_anchor();
        if self.poll_desktop_login() {
            return true;
        }
        if self.login_flow.borrow().is_some() {
            #[cfg(windows)]
            self.poll_queries();
            let now = self.ports.clock.monotonic_ms();
            let due = self
                .login_flow
                .borrow_mut()
                .as_mut()
                .and_then(|flow| flow.ready(now).then(|| flow.kind()));
            if let Some(kind) = due {
                let result = self.finish_login(kind);
                if result.bool_at("ok") == Some(false) && self.login_flow.borrow().is_none() {
                    self.extra.error = Some(result);
                }
            }
            return true;
        }
        let options = self.resume_dispatch_options();
        if options.blocked
            || self.switching()
            || self.continuation_paused()
            || self.remote_input_paused()
        {
            #[cfg(windows)]
            return self.poll_queries();
            #[cfg(not(windows))]
            return false;
        }
        #[cfg(windows)]
        let watching = {
            let querying = self.poll_queries();
            let watching = !self.quota_recovering() && self.poll_limit();
            querying || watching
        };
        #[cfg(not(windows))]
        let watching = false;
        if !options.enabled {
            return watching;
        }
        let (Some(task), Some(store)) = (&mut self.bot_resume, self.store.clone()) else {
            return watching;
        };
        if task.running.as_ref().is_some_and(|job| !job.is_finished()) {
            return true;
        }
        if let Some(done) = task.running.take() {
            let was_cancelled = task.cancelled.load(Ordering::Acquire);
            let (pending, deadline) = done.join().unwrap_or((true, task.watch_until));
            if !was_cancelled {
                task.pending = pending;
                task.watch_until = deadline;
                self.update_switch_resume_notice();
            }
        }
        let task = self.bot_resume.as_mut().unwrap();
        let now = Instant::now();
        let Some(mode) = task.review_mode(now, SystemClock.now_unix()) else {
            return watching || task.pending;
        };
        task.due = now + Duration::from_secs(15);
        task.cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = task.cancelled.clone();
        let cli = task.cli.clone();
        let mut deadline = task.watch_until;
        task.running = std::thread::Builder::new()
            .name("nx-bot-review".into())
            .spawn(move || (review(store, cli, cancelled, &mut deadline, mode), deadline))
            .ok();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::continuation_exec::{self as exec, tests::Fixture};
    use crate::ports::FakeClock;
    use nx_continuation::machine::{Attempt, Host, State, TurnCondition};

    #[test]
    fn resume_dispatch_reconciles_after_polling_sleeps_past_the_deadline() {
        for pause in [31, 86_400] {
            let fixture = Fixture::new(Host::Orca);
            let mut ledger = fixture.open();
            let reserved = fixture.reserve(&mut ledger).unwrap();
            let pending = exec::change(&mut ledger, &reserved, 12, Attempt::begin)
                .unwrap()
                .unwrap();
            let accepted = exec::admission(
                &mut ledger,
                &pending,
                12,
                Some("operation"),
                Some("request"),
                true,
            )
            .unwrap()
            .unwrap();
            let deadline = accepted.dispatched_at() + 5 * 3600;
            let dir = ledger.path.parent().unwrap();
            expire_orca_awaiting_starts(dir, deadline - 1).unwrap();
            assert_eq!(
                fixture.open().attempt(&fixture.cut).unwrap().state(),
                State::AwaitingStart
            );

            let start = Instant::now();
            let poll = BotPoll {
                cli: PathBuf::new(),
                due: start + Duration::from_secs(15),
                cancelled: Arc::new(AtomicBool::new(false)),
                running: None,
                watch_until: deadline,
                pending: true,
                until: start + Duration::from_secs(180),
            };
            let wake = deadline + pause;
            assert_eq!(
                poll.review_mode(start + Duration::from_secs(5 * 3600 + pause as u64), wake),
                Some(ReviewMode::ExpiryOnly)
            );
            expire_orca_awaiting_starts(dir, wake).unwrap();

            let mut restarted = fixture.open();
            let saved = restarted.attempt(&fixture.cut).unwrap();
            assert_eq!(saved.state(), State::Reconciling);
            assert_eq!(saved.host_request(), Some("request"));
            assert_eq!(saved.successor(), None);
            assert!(fixture.reserve(&mut restarted).is_none());
        }
    }

    #[test]
    fn resume_dispatch_keeps_crossed_deadline_when_another_attempt_finishes() {
        let fixture = Fixture::new(Host::Orca);
        let mut ledger = fixture.open();
        let mut other_cut = fixture.cut.clone();
        let other_thread = "eeeeeeee-1111-2222-3333-444444444444";
        other_cut.target.session = other_thread.into();
        other_cut.target.provider_thread = other_thread.into();
        let mut other_row = ledger.work_rows().pop().unwrap();
        other_row.set("thread_id", other_thread.into());
        ledger
            .transaction(11.0, |store| {
                store
                    .data
                    .get_mut("work")
                    .unwrap()
                    .set(other_thread, other_row.clone());
                Ok(())
            })
            .unwrap();
        let first = fixture.reserve(&mut ledger).unwrap();
        let other = exec::reserve(
            &mut ledger,
            &other_row,
            other_cut.clone(),
            TurnCondition::UsageLimit,
            "owner",
            "1",
            "account",
            "runtime",
            11,
        )
        .unwrap()
        .unwrap();
        let mut admit = |reserved: &Attempt, at, operation, request| {
            let pending = exec::change(&mut ledger, reserved, at, Attempt::begin)
                .unwrap()
                .unwrap();
            exec::admission(
                &mut ledger,
                &pending,
                at,
                Some(operation),
                Some(request),
                true,
            )
            .unwrap()
            .unwrap()
        };
        let first = admit(&first, 12, "operation-a", "request-a");
        let other = admit(&other, 30, "operation-b", "request-b");
        let deadline = first.dispatched_at() + 5 * 3600;
        let clock = FakeClock::new(deadline - 1);
        let store_path = ledger.path.clone();
        let dir = store_path.parent().unwrap();
        let reader = OrcaRead::with_paths(dir, dir);
        let cli = NativeOrcaCli::new(dir.join("unused-orca.exe"));
        let dispatcher =
            ResumeDispatcher::new(&reader, &cli, &clock, dir, dir).with_unified_execution();

        // A has no start evidence when it is visited in the current review.
        expire_orca_awaiting_starts(dir, clock.now_unix()).unwrap();
        assert_eq!(
            fixture.open().attempt(&fixture.cut).unwrap().state(),
            State::AwaitingStart
        );
        // The same review obtains a terminal receipt for B as the clock crosses A's deadline.
        clock.set(deadline + 1);
        let finished = exec::StartedTurn {
            started_at: other.dispatched_at(),
            ordinal: 2,
            finished: Some(false),
        };
        let completed = exec::confirm(
            &mut ledger,
            &other,
            clock.now_unix(),
            "successor-b",
            &finished,
        )
        .unwrap()
        .unwrap();
        assert_eq!(completed.state(), State::Finished);
        let watch_until = dispatcher
            .pending_bot_deadline()
            .unwrap()
            .unwrap_or_default();
        let now = Instant::now();
        let poll = BotPoll {
            cli: PathBuf::new(),
            due: now,
            cancelled: Arc::new(AtomicBool::new(false)),
            running: None,
            watch_until,
            pending: watch_until > 0,
            until: now,
        };
        assert_eq!(
            poll.review_mode(now, clock.now_unix()),
            Some(ReviewMode::ExpiryOnly)
        );
        assert_eq!(watch_until, deadline);
        expire_orca_awaiting_starts(dir, clock.now_unix()).unwrap();

        let mut reopened = fixture.open();
        let saved = reopened.attempt(&fixture.cut).unwrap();
        assert_eq!(saved.state(), State::Reconciling);
        assert_eq!(saved.host_request(), Some("request-a"));
        assert!(fixture.reserve(&mut reopened).is_none());
        assert_eq!(
            reopened.attempt(&other_cut).unwrap().state(),
            State::Finished
        );
        assert_eq!(dispatcher.pending_bot_deadline().unwrap(), None);
    }
}
