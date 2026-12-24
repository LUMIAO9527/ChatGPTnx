//! Require opt-in and confirmed exhaustion. Only a proven failed turn may be replayed.
use super::{Json, QuotaNet, QuotaState, Service, Store};
use crate::{
    codex_cli_resume::CliProcesses,
    desktop_resume,
    login::CancelFlag,
    ports::{Clock, HttpPort, NativeProcess, SystemClock},
    quota_net::{QueryMode, RefreshContext, Tier, WinHttpPort},
    switch_timing::{utc_ms, SwitchTiming},
};
use nx_vault::{
    credential::{credential_facts, CredentialFacts},
    quota::{automatic_targets, AccountQuota},
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

mod db_watch;
use db_watch::{Database, Schedule, Signal, Wake};

const HOT: Duration = Duration::from_secs(30);
const FRESH_ZERO_MAX_AGE: i64 = 30;

pub(super) struct Watcher {
    home: std::path::PathBuf,
    pub(super) cli_processes: Arc<CliProcesses>,
    schedule: Schedule,
    signal: Signal,
    stop: Arc<AtomicBool>,
    listeners: Vec<JoinHandle<()>>,
    health: Vec<db_watch::Health>,
    source_job: Option<JoinHandle<(State, Option<CandidateWork>)>>,
    source_warmup: Option<mpsc::Receiver<CandidateWork>>,
    candidate_job: Option<JoinHandle<(Candidates, Option<Plan>)>>,
    queued: Option<CandidateWork>,
    candidates: Candidates,
    plan: Option<Plan>,
    state: State,
    dispatched: HashMap<FailureKey, Instant>,
    cancelled: CancelFlag,
    fresh_zero: Option<FreshZero>,
    last_zero_round: Option<i64>,
    last_admitted_round: Option<i64>,
    last_switch: Option<Instant>,
}
impl Watcher {
    pub(super) fn new(store: &Store) -> Self {
        let mut watcher = Self::with_roots(
            store.codex_home().to_path_buf(),
            crate::orca_read::resolve_orca_root(None).ok(),
        );
        watcher
            .listeners
            .extend(watcher.cli_processes.observe(watcher.stop.clone()));
        watcher
    }

    fn with_roots(home: std::path::PathBuf, orca: Option<std::path::PathBuf>) -> Self {
        let now = Instant::now();
        let signal = Signal::default();
        let stop = Arc::new(AtomicBool::new(false));
        let mut listeners = Vec::new();
        let mut health = Vec::new();
        let mut start = |root, kind| {
            let status = db_watch::Health::default();
            match db_watch::start_with_health(
                root,
                kind,
                signal.clone(),
                stop.clone(),
                status.clone(),
            ) {
                Ok(listener) => listeners.push(listener),
                Err(_) => *status.lock().unwrap() = (false, 1, None),
            }
            health.push(status);
        };
        start(home.clone(), Database::Desktop);
        if let Some(root) = orca {
            start(root, Database::Orca);
        }
        Self {
            home,
            cli_processes: Arc::default(),
            schedule: Schedule {
                due: now,
                scan_due: now,
                retry: None,
            },
            signal,
            stop,
            listeners,
            health,
            source_job: None,
            source_warmup: None,
            candidate_job: None,
            queued: None,
            candidates: Candidates::new(),
            plan: None,
            state: State::default(),
            dispatched: HashMap::new(),
            cancelled: CancelFlag::default(),
            fresh_zero: None,
            last_zero_round: None,
            last_admitted_round: None,
            last_switch: None,
        }
    }
    pub(super) fn busy(&self) -> bool {
        (self.candidate_job.is_some() || self.queued.is_some() || self.plan.is_some())
            && !self.cancelled.is_cancelled()
    }

    fn cooled(&self, now: Instant) -> bool {
        self.last_switch
            .is_none_or(|at| now.saturating_duration_since(at) >= HOT)
    }

    fn admit_fresh_zero(&mut self, store: &Store, now: i64, instant: Instant) {
        if self.cancelled.is_cancelled()
            || self.candidate_job.is_some()
            || self
                .plan
                .as_ref()
                .is_some_and(|plan| plan.fresh_zero_round.is_some())
            || !self.cooled(instant)
        {
            return;
        }
        if let Some(proof) = self
            .fresh_zero
            .as_ref()
            .filter(|proof| self.last_admitted_round != Some(proof.round))
        {
            self.last_admitted_round = Some(proof.round);
            if let Some(work) = zero_candidate_work(store, proof, now) {
                self.plan = None;
                self.queued = Some(work);
            }
        }
    }

    pub(super) fn health(&self, now: i64) -> Json {
        let status: Vec<_> = self
            .health
            .iter()
            .filter_map(|status| status.lock().ok())
            .collect();
        let failures = status.iter().map(|status| status.1).sum::<i64>();
        let retry = status.iter().filter_map(|status| status.2).min().map(|at| {
            now + at
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as i64
        });
        let state = if failures > 0 {
            "degraded"
        } else if status.iter().all(|status| status.0) {
            "healthy"
        } else {
            "starting"
        };
        super::monitor_status(state, failures, retry)
    }

    fn next_source(&mut self, now: Instant) -> Option<Wake> {
        if self.cancelled.is_cancelled() || self.source_job.is_some() {
            return None;
        }
        self.schedule.next(now, &self.signal)
    }

    pub(super) fn shutdown(&mut self) -> bool {
        self.cancel();
        self.stop.store(true, Ordering::Release);
        for thread in &self.listeners {
            thread.thread().unpark();
        }
        let mut clean = true;
        for thread in self.listeners.drain(..) {
            clean &= thread.join().is_ok();
        }
        clean
    }

    pub(super) fn cancel(&mut self) {
        self.cancelled.cancel();
        self.candidates.clear();
        self.source_warmup = None;
        self.queued = None;
        self.plan = None;
        self.fresh_zero = None;
        self.state.near = None;
        self.state.source_trace = None;
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Default)]
struct State {
    seen: HashMap<FailureKey, (Instant, SwitchTiming)>,
    near: Option<(String, AccountQuota)>,
    source_trace: Option<SwitchTiming>,
}

#[derive(PartialEq, Eq, Hash, Clone)]
struct FailureKey {
    route: String,
    thread: String,
    turn: String,
    credential: String,
}
impl FailureKey {
    fn new(event: &Json, credential: &str) -> Option<Self> {
        Some(Self {
            route: event.str_at("route")?.into(),
            thread: event.str_at("thread_id")?.into(),
            turn: event.str_at("turn_id")?.into(),
            credential: credential.into(),
        })
    }
}

#[derive(Clone)]
struct Candidate {
    quota: AccountQuota,
    digest: String,
    checked: Instant,
}
impl Candidate {
    fn valid(&self, digest: &str, at: Instant, now: i64) -> bool {
        self.digest == digest
            && at.saturating_duration_since(self.checked) < HOT
            && self.quota.paid_target(now as f64)
    }
}

type Candidates = HashMap<String, Candidate>;

#[derive(Clone)]
struct CandidateWork {
    before: CredentialFacts,
    list: Vec<String>,
    excluded: Vec<String>,
    settings: Json,
    trigger: Option<Json>,
    source: Option<AccountQuota>,
    fresh_zero_round: Option<i64>,
    timing: SwitchTiming,
    started: i64,
}

struct Plan {
    from: String,
    to: String,
    before: String,
    target: String,
    until: i64,
    settings: Json,
    trigger: Option<Json>,
    timing: SwitchTiming,
    candidate_expiry: Instant,
    fresh_zero_round: Option<i64>,
}

struct FreshZero {
    round: i64,
    stamp: i64,
    source: AccountQuota,
    credential: String,
}

fn zero_windows(quota: &AccountQuota) -> impl Iterator<Item = &nx_vault::quota::QuotaWindow> {
    [300.0, 10080.0]
        .into_iter()
        .filter_map(|duration| quota.quota_window(duration))
        .filter(|window| window.used >= 100.0)
}

fn fresh_zero(value: &Json, email: &str, now: i64, credential: String) -> Option<FreshZero> {
    let round = value.int_at("quota_round").filter(|round| *round > 0)?;
    let stamp = value.int_at("fetched_at")?;
    if !(0..FRESH_ZERO_MAX_AGE).contains(&now.saturating_sub(stamp))
        || value.bool_at("policy_shortcut") == Some(true)
    {
        return None;
    }
    let source = source_quota(value, email, now)?;
    zero_windows(&source).next()?;
    Some(FreshZero {
        round,
        stamp,
        source,
        credential,
    })
}

fn zero_candidate_work(store: &Store, proof: &FreshZero, now: i64) -> Option<CandidateWork> {
    let before = credential_facts(store.auth_path())?;
    let from = before.email.as_ref()?;
    let settings = policy(store)?;
    let list = store.read_accounts().ok()?;
    let excluded = settings
        .get("auto_relay_excluded")?
        .as_array()?
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    if before.digest != proof.credential
        || *from != proof.source.email
        || !list.contains(from)
        || excluded.contains(from)
        || !proof.source.fresh_windows(now as f64, true)
        || !(0..FRESH_ZERO_MAX_AGE).contains(&now.saturating_sub(proof.stamp))
        || !list
            .iter()
            .any(|target| target != from && !excluded.contains(target))
    {
        return None;
    }
    Some(CandidateWork {
        before,
        list,
        excluded,
        settings,
        trigger: None,
        source: Some(proof.source.clone()),
        fresh_zero_round: Some(proof.round),
        timing: SwitchTiming::new(store.data_dir()),
        started: proof.stamp,
    })
}
fn policy(store: &Store) -> Option<Json> {
    let doc = nx_vault::settings::read_state(&store.state_path()).ok()?;
    let mut settings = nx_vault::settings::settings_from_state(&doc);
    if settings.bool_at("auto_relay") != Some(true) {
        return None;
    }
    settings.set(
        "relay_pick",
        doc.get("relay_pick").cloned().unwrap_or(Json::Null),
    );
    Some(settings)
}
fn exhausted(value: &Json, email: &str, now: i64) -> Option<AccountQuota> {
    let q = AccountQuota::from_json(value)?;
    (q.email == email
        && value.bool_at("identity_verified") == Some(true)
        && q.fresh_windows(now as f64, true)
        && !q.relay_exhaustion().is_empty())
    .then_some(q)
}
fn source_quota(value: &Json, email: &str, now: i64) -> Option<AccountQuota> {
    let quota = AccountQuota::from_json(value)?;
    (value.bool_at("identity_verified") == Some(true)
        && quota.email == email
        && quota.fresh_windows(now as f64, true))
    .then_some(quota)
}

pub(super) fn near_limit(quota: &AccountQuota, now: i64) -> bool {
    if !quota.fresh_windows(now as f64, true) || quota.credits_available() {
        return false;
    }
    if quota.relay_plan() == "pro" {
        return [300.0, 10080.0].into_iter().any(|duration| {
            quota
                .quota_window(duration)
                .is_some_and(|window| window.remaining() <= 20.0)
        });
    }
    quota
        .windows
        .iter()
        .any(|window| window.remaining() <= 20.0)
}

fn locate_trigger(
    store: &Store,
    now: i64,
    digest: &str,
    dispatched: &HashMap<FailureKey, Instant>,
    cli_processes: &CliProcesses,
) -> Option<Json> {
    let ledger =
        nx_continuation::store::ContinuationStore::open(store.data_dir(), now as f64).ok()?;
    if ledger.blocked {
        return None;
    }
    let pending = |row: &Json| {
        !ledger.consumed(row)
            && FailureKey::new(row, digest).is_some_and(|key| !dispatched.contains_key(&key))
    };
    let orca = || {
        crate::OrcaRead::system()
            .with_store_dir(store.data_dir())
            .orca_limit_trigger(store.codex_home(), &ledger, now, digest, None)
            .filter(pending)
    };
    let local = || {
        desktop_resume::capture(store, &NativeProcess, now, digest)
            .into_iter()
            .chain(crate::codex_cli_resume::capture(
                store,
                now,
                digest,
                Some(cli_processes),
            ))
            .filter(pending)
            .max_by_key(|row| row.int_at("completed_at"))
    };
    let (local, orca) = std::thread::scope(|scope| {
        let job = scope.spawn(orca);
        (local(), job.join().ok().flatten())
    });
    local
        .into_iter()
        .chain(orca)
        .max_by_key(|row| client_time(row).map(|(_, ms)| ms))
}

fn observe(state: &mut State, store: &Store, event: &Json, digest: &str) -> Option<SwitchTiming> {
    state
        .seen
        .retain(|_, (time, _)| time.elapsed() <= Duration::from_secs(305));
    let key = FailureKey::new(event, digest)?;
    let (_, timing) = state.seen.entry(key).or_insert_with(|| {
        let at = Instant::now();
        let timing = SwitchTiming::new(store.data_dir());
        let wall = utc_ms(SystemTime::now());
        if let Some((stage, rejected)) = client_time(event) {
            timing.external(stage, rejected);
        }
        timing.at("data_visible", at, wall);
        timing.mark("first_observation");
        (at, timing)
    });
    Some(timing.clone())
}

fn client_time(event: &Json) -> Option<(&'static str, u128)> {
    match event.str_at("route")? {
        "desktop" | "cli" => Some((
            "client_rejection_seconds",
            u128::try_from(event.int_at("completed_at")?)
                .ok()?
                .checked_mul(1000)?,
        )),
        "orca" => {
            let stage = if event.bool_at("completion_recorded") == Some(false) {
                "submission_time_fallback_ms"
            } else {
                "client_rejection_ms"
            };
            Some((stage, u128::try_from(event.int_at("completed")?).ok()?))
        }
        _ => None,
    }
}

fn candidate_auth(store: &Store, email: &str, before: &CredentialFacts) -> Option<CredentialFacts> {
    let facts = credential_facts(&store.snapshot_path(email).ok()?)?;
    (facts.email.as_deref() == Some(email) && facts.account_key != before.account_key)
        .then_some(facts)
}

fn probe_candidate<H: HttpPort>(
    store: &Store,
    net: &QuotaNet<'_, H, SystemClock>,
    email: &str,
    auth: &CredentialFacts,
    cancel: &CancelFlag,
    timing: &SwitchTiming,
    slot: usize,
) -> Option<Candidate> {
    let [start, end] = if slot == 0 {
        ["candidate_1_start", "candidate_1_end"]
    } else {
        ["candidate_2_start", "candidate_2_end"]
    };
    timing.mark(start);
    let result = net.query(email, false, QueryMode::Preflight, Some(cancel));
    let checked = Instant::now();
    timing.mark(end);
    let now = SystemClock.now_unix();
    let quota = source_quota(&result, email, now)?;
    if !quota.paid_target(now as f64)
        || !credential_facts(&store.snapshot_path(email).ok()?)
            .is_some_and(|facts| facts.digest == auth.digest)
    {
        return None;
    }
    Some(Candidate {
        quota,
        digest: auth.digest.clone(),
        checked,
    })
}

fn candidate_batch(
    list: &[(String, CredentialFacts)],
    candidates: &mut Candidates,
    timing: &SwitchTiming,
    allowed: impl Fn(&str, &CredentialFacts) -> bool,
    probe: impl Fn(&str, &CredentialFacts, usize) -> Option<Candidate> + Sync,
) -> Vec<Option<Candidate>> {
    let results = std::thread::scope(|scope| {
        let jobs: Vec<_> = list
            .iter()
            .enumerate()
            .map(|(i, (email, auth))| {
                if !allowed(email, auth) {
                    candidates.remove(email);
                    return (None, None);
                }
                if let Some(hot) = candidates
                    .get(email)
                    .filter(|c| c.valid(&auth.digest, Instant::now(), SystemClock.now_unix()))
                {
                    timing.mark(if i == 0 {
                        "candidate_1_hot"
                    } else {
                        "candidate_2_hot"
                    });
                    return (Some(hot.clone()), None);
                }
                let probe = &probe;
                (None, Some(scope.spawn(move || probe(email, auth, i))))
            })
            .collect();
        jobs.into_iter()
            .map(|(hot, job)| hot.or_else(|| job.and_then(|job| job.join().ok().flatten())))
            .collect::<Vec<_>>()
    });
    for ((email, _), result) in list.iter().zip(&results) {
        if let Some(candidate) = result {
            candidates.insert(email.clone(), candidate.clone());
        }
    }
    results
}

fn prepare_source(
    store: &Store,
    state: &mut State,
    cancel: &CancelFlag,
    wake: Wake,
    dispatched: &HashMap<FailureKey, Instant>,
    warming: &mpsc::Sender<CandidateWork>,
    source_priority: Arc<AtomicUsize>,
    cli_processes: &CliProcesses,
) -> Option<CandidateWork> {
    let now = SystemClock.now_unix();
    let settings = policy(store)?;
    let before = credential_facts(store.auth_path())?;
    let from = before.email.as_ref()?;
    let list = store.read_accounts().ok()?;

    let excluded = settings
        .get("auto_relay_excluded")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    if !list.contains(from) || excluded.contains(from) || cancel.is_cancelled() {
        return None;
    }

    let event = locate_trigger(store, now, &before.digest, dispatched, cli_processes);
    let poll = matches!(wake, Wake::Poll);
    let cached = poll.then(|| cached_accounts(store)).flatten();
    let cached_source = cached.as_ref().and_then(|rows| {
        let key = super::operations::usage::key(store, from)?;
        rows.iter().find(|v| {
            v.str_at("email") == Some(from) && v.str_at("identity_key") == Some(key.as_str())
        })
    });
    let cached_exhausted =
        event.is_none() && cached_source.is_some_and(|row| exhausted(row, from, now).is_some());
    let query_state = QuotaState::new(store.clone());
    let net = QuotaNet::new(&WinHttpPort, &SystemClock, &query_state).scheduled(RefreshContext {
        tier: Tier::Active,
        trigger: "relay_preflight",
        recovering: false,
    });
    let cached_quota = cached_source.and_then(|v| source_quota(v, from, now));
    let warm = cached_quota.as_ref().is_some_and(|q| near_limit(q, now))
        || state
            .near
            .as_ref()
            .is_some_and(|(digest, quota)| digest == &before.digest && near_limit(quota, now));
    if event.is_none() && !cached_exhausted && !(warm && poll) {
        return None;
    }

    let timing = if let Some(event) = &event {
        observe(state, store, event, &before.digest)?
    } else {
        state
            .source_trace
            .get_or_insert_with(|| SwitchTiming::new(store.data_dir()))
            .clone()
    };
    let check_idle = || {
        timing.mark("idle_check_start");
        if !desktop_resume::switch_idle(
            store.codex_home(),
            now,
            &NativeProcess,
            event.as_ref().unwrap_or(&Json::Null),
        ) {
            timing.mark("waiting_for_idle_or_unreadable");
            return false;
        }
        if crate::account_switch::journal_requires_recovery(store).unwrap_or(true) {
            timing.mark("waiting_for_recovery");
            return false;
        }
        timing.mark("idle_ready");
        true
    };
    let idle = (event.is_some() || cached_exhausted) && check_idle();
    let mut work = CandidateWork {
        before: before.clone(),
        list,
        excluded,
        settings,
        trigger: event,
        source: None,
        fresh_zero_round: None,
        timing,
        started: now,
    };
    if idle || warm && poll {
        // Target validation can start while the source HTTP confirmation is pending.
        let _ = warming.send(work.clone());
    }
    if idle {
        // Local observation does not preempt an account-pool request.
        let _priority = Priority::enter(source_priority);
        work.timing.mark("source_preflight_start");
        let data = net.query(from, true, QueryMode::Preflight, Some(cancel));
        work.timing.mark("source_preflight_end");
        let read_at = SystemClock.now_unix();
        if credential_facts(store.auth_path()).is_none_or(|facts| facts.digest != before.digest)
            || cancel.is_cancelled()
        {
            return None;
        }
        let quota = source_quota(&data, from, read_at);
        let near = quota.as_ref().is_some_and(|q| near_limit(q, read_at));
        state.near = quota
            .filter(|_| near)
            .map(|quota| (before.digest.clone(), quota));
        work.source = exhausted(&data, from, read_at);
        if work.source.is_none() {
            work.timing.mark("source_exhaustion_unconfirmed");
        }
    }
    if work.source.is_none() && !warm && state.near.is_none() {
        state.source_trace = None;
    }
    work.source.is_some().then_some(work)
}

fn cached_accounts(store: &Store) -> Option<Vec<Json>> {
    let doc = nx_vault::settings::read_state(&store.state_path()).ok()?;
    Some(
        doc.get_path(&["cache", "accounts"])?
            .as_array()?
            .iter()
            .cloned()
            .map(super::operations::usage::project_quota)
            .collect(),
    )
}

fn prepare_candidates<H: HttpPort + Sync>(
    store: &Store,
    mut work: CandidateWork,
    cache: &mut Candidates,
    cancel: &CancelFlag,
    http: &H,
) -> Option<Plan> {
    let from = work.before.email.as_ref()?;
    let picked = work.settings.str_at("relay_pick");
    let now = SystemClock.now_unix();
    let timing = &work.timing;
    let state = QuotaState::new(store.clone());
    let net = QuotaNet::new(http, &SystemClock, &state).scheduled(RefreshContext {
        tier: Tier::NextUp,
        trigger: "relay_preflight",
        recovering: false,
    });
    let allowed = |email: &str, auth: &CredentialFacts| {
        store.snapshot_path(email).is_ok_and(|path| {
            credential_facts(&path).is_some_and(|facts| facts.digest == auth.digest)
                && net.candidate_policy_allows(email, &path)
        })
    };
    let probe = |email: &str, auth: &CredentialFacts, slot| {
        probe_candidate(store, &net, email, auth, cancel, timing, slot)
    };
    cache.retain(|email, c| work.list.contains(email) && c.valid(&c.digest, Instant::now(), now));
    if let Some(source) = &work.source {
        let mut known = vec![source.clone()];
        for row in cached_accounts(store).unwrap_or_default() {
            if let Some(q) = AccountQuota::from_json(&row) {
                if q.email != *from
                    && work.list.contains(&q.email)
                    && row.str_at("identity_key").is_some_and(|id| {
                        super::operations::usage::key(store, &q.email).as_deref() == Some(id)
                    })
                {
                    known.push(q);
                }
            }
        }
        let ordered = automatic_targets(
            &known,
            Some(from),
            &work.excluded,
            picked,
            false,
            now as f64,
            None,
        );
        work.list.sort_by_key(|email| {
            ordered
                .iter()
                .position(|e| e == email)
                .unwrap_or(usize::MAX)
        });
    } else {
        work.list
            .sort_by_key(|email| Some(email.as_str()) != picked);
    }
    let mut candidates = work
        .list
        .into_iter()
        .filter(|email| email != from && !work.excluded.contains(email))
        .filter_map(|email| candidate_auth(store, &email, &work.before).map(|auth| (email, auth)));
    let Some(source) = work.source else {
        candidate_batch(
            &candidates.take(2).collect::<Vec<_>>(),
            cache,
            timing,
            allowed,
            probe,
        );
        return None;
    };
    let exhaustion = if work.fresh_zero_round.is_some() {
        zero_windows(&source).cloned().collect()
    } else {
        source.relay_exhaustion()
    };
    let max_age = if work.fresh_zero_round.is_some() {
        FRESH_ZERO_MAX_AGE
    } else {
        90
    };
    let mut until = exhaustion
        .into_iter()
        .map(|w| w.resets_at as i64)
        .min()?
        .min(work.started + max_age);
    let prefer_pro = source.relay_plan() == "pro";
    let mut quotas = vec![source];
    let choose = |rows: &[AccountQuota]| {
        automatic_targets(
            rows,
            Some(from),
            &work.excluded,
            picked,
            false,
            SystemClock.now_unix() as f64,
            None,
        )
        .into_iter()
        .next()
    };
    let timeout = work
        .settings
        .int_at("query_timeout")
        .unwrap_or(crate::quota_net::DEFAULT_QUERY_TIMEOUT_SECONDS as i64)
        .clamp(5, 180);
    while let Some(first) = candidates.next() {
        let now = SystemClock.now_unix();
        if cancel.is_cancelled() || now >= until {
            return None;
        }
        if quotas.len() > 1 && now + timeout + 5 >= until {
            break;
        }
        let hot_first = cache.get(&first.0).is_some_and(|c| {
            c.valid(&first.1.digest, Instant::now(), now)
                && allowed(&first.0, &first.1)
                && (!prefer_pro || c.quota.relay_plan() == "pro")
                && choose(&[quotas[0].clone(), c.quota.clone()]).is_some()
        });
        let mut batch = vec![first];
        if !hot_first {
            batch.extend(candidates.next());
        }
        for candidate in candidate_batch(&batch, cache, timing, allowed, probe)
            .into_iter()
            .flatten()
        {
            quotas.push(candidate.quota);
        }
        if let Some(to) = choose(&quotas) {
            if !prefer_pro || cache.get(&to)?.quota.relay_plan() == "pro" {
                break;
            }
        }
    }
    let now = SystemClock.now_unix();
    quotas.retain(|q| {
        q.email == *from
            || cache.get(&q.email).is_some_and(|c| {
                candidate_auth(store, &q.email, &work.before).is_some_and(|auth| {
                    c.valid(&auth.digest, Instant::now(), now) && allowed(&q.email, &auth)
                })
            })
    });
    let to = choose(&quotas)?;
    let candidate = cache.get(&to)?;
    until = until.min(
        candidate
            .quota
            .windows
            .iter()
            .map(|w| w.resets_at as i64)
            .min()?,
    );
    timing.mark("candidate_selected");
    Some(Plan {
        from: from.clone(),
        to,
        before: work.before.digest,
        target: candidate.digest.clone(),
        until,
        settings: work.settings,
        trigger: work.trigger,
        timing: work.timing,
        candidate_expiry: candidate.checked + HOT,
        fresh_zero_round: work.fresh_zero_round,
    })
}

struct Priority(Arc<AtomicUsize>);

impl Priority {
    fn enter(active: Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::AcqRel);
        Self(active)
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Service {
    pub(super) fn observe_fresh_quota(&mut self, store: &Store, email: &str, value: &Json) {
        if self.settings.bool_at("auto_relay") != Some(true)
            || store.current_account().as_deref() != Some(email)
        {
            return;
        }
        let Some(round) = value.int_at("quota_round") else {
            return;
        };
        let Some(credential) = credential_facts(store.auth_path()) else {
            return;
        };
        let proof = fresh_zero(value, email, self.ports.clock.now_unix(), credential.digest);
        if proof.is_none() && self.auto_limit.is_none() {
            return;
        }
        let watcher = self.auto_limit.get_or_insert_with(|| Watcher::new(store));
        if watcher.last_zero_round.is_some_and(|seen| seen >= round) {
            return;
        }
        watcher.last_zero_round = Some(round);
        watcher.fresh_zero = proof;
    }

    pub(super) fn note_relay_switch(&mut self) {
        if let Some(watcher) = &mut self.auto_limit {
            watcher.last_switch = Some(Instant::now());
        }
    }

    pub(super) fn poll_limit(&mut self) -> bool {
        let active_operations = self.active_operations();
        let busy = active_operations != 0;
        let full_refresh_only = active_operations == 1 && self.full_refresh_running();
        let recovering = self.quota_recovering();
        if self.settings.bool_at("auto_relay") != Some(true)
            || self.quitting
            || (busy && !full_refresh_only)
            || (recovering
                && !(full_refresh_only
                    && self
                        .auto_limit
                        .as_ref()
                        .is_some_and(|watcher| watcher.fresh_zero.is_some())))
        {
            return false;
        }
        let Some(store) = self.store.clone() else {
            return false;
        };
        if self
            .auto_limit
            .as_ref()
            .is_none_or(|watcher| watcher.home != store.codex_home())
        {
            self.auto_limit = Some(Watcher::new(&store));
        }
        let w = self.auto_limit.as_mut().expect("watcher initialized");
        // Source and candidate probes have separate workers. Finishing or
        // waiting on a candidate batch cannot hold the next source admission.
        if let Some(work) = w.source_warmup.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if w.queued.is_none() {
                w.queued = Some(work);
            }
        }
        if w.source_job.as_ref().is_some_and(|j| j.is_finished()) {
            w.source_warmup = None;
            if let Ok((state, work)) = w.source_job.take().unwrap().join() {
                if !w.cancelled.is_cancelled() {
                    w.state = state;
                    if let Some(work) = work {
                        if w.queued.as_ref().is_none_or(|queued| {
                            queued.fresh_zero_round.is_none() && work.source.is_some()
                        }) {
                            w.queued = Some(work);
                        }
                    }
                }
            }
        }
        if w.candidate_job.as_ref().is_some_and(|j| j.is_finished()) {
            if let Ok((cache, plan)) = w.candidate_job.take().unwrap().join() {
                if !w.cancelled.is_cancelled() {
                    w.candidates = cache;
                    if plan.is_some() {
                        w.plan = plan;
                    }
                }
            }
        }
        if !busy
            || w.plan
                .as_ref()
                .is_some_and(|plan| plan.fresh_zero_round.is_some())
        {
            if let Some(p) = w.plan.take() {
                let now = SystemClock.now_unix();
                let failure_key = p
                    .trigger
                    .as_ref()
                    .and_then(|event| FailureKey::new(event, &p.before));
                let fresh = p.fresh_zero_round.is_none_or(|round| {
                    w.fresh_zero
                        .as_ref()
                        .is_some_and(|proof| proof.round == round)
                });
                let cooled = w.cooled(Instant::now());
                let no_desktop = p.fresh_zero_round.is_some()
                    && self
                        .ports
                        .process
                        .desktop_processes()
                        .is_ok_and(|list| list.is_empty());
                let idle = no_desktop
                    || desktop_resume::switch_idle(
                        store.codex_home(),
                        now,
                        &*self.ports.process,
                        p.trigger.as_ref().unwrap_or(&Json::Null),
                    );
                if now < p.until
                    && fresh
                    && cooled
                    && Instant::now() < p.candidate_expiry
                    && failure_key
                        .as_ref()
                        .is_none_or(|key| !w.dispatched.contains_key(key))
                    && policy(&store).as_ref() == Some(&p.settings)
                    && store
                        .read_accounts()
                        .is_ok_and(|a| a.contains(&p.to) && a.contains(&p.from))
                    && idle
                    && store.snapshot_path(&p.to).is_ok_and(|path| {
                        let qs = QuotaState::new(store.clone());
                        QuotaNet::new(&WinHttpPort, &SystemClock, &qs)
                            .candidate_policy_allows(&p.to, &path)
                    })
                {
                    let make_request = if p.trigger.is_some() {
                        crate::account_switch::SwitchRequest::auto_limit
                    } else {
                        crate::account_switch::SwitchRequest::auto
                    };
                    let label = if p.trigger.is_some() {
                        "auto-limit"
                    } else {
                        "auto"
                    };
                    let mut request = make_request(&p.from, &p.to, &p.before, &p.target, p.until);
                    request.events = p.trigger.map(|event| vec![event]);
                    request.timing = Some(p.timing);
                    request.preflight_expiry = Some(p.candidate_expiry);
                    if full_refresh_only {
                        self.pause_full_refresh_for_switch();
                    }
                    let result = self.execute_switch_operation(request, label);
                    if result.bool_at("committed") == Some(true) {
                        if let Some(key) = failure_key {
                            if let Some(w) = &mut self.auto_limit {
                                w.dispatched.insert(key, Instant::now());
                            }
                        }
                    }
                    return true;
                }
                p.timing.mark("plan_recheck_deferred");
            }
        }
        if w.source_job.is_none() && w.candidate_job.is_none() && w.cancelled.is_cancelled() {
            w.cancelled = CancelFlag::default();
        }
        w.admit_fresh_zero(&store, SystemClock.now_unix(), Instant::now());
        if let Some(wake) = (!recovering)
            .then(|| w.next_source(Instant::now()))
            .flatten()
        {
            let cancel = w.cancelled.clone();
            let mut state = std::mem::take(&mut w.state);
            let store = store.clone();
            w.dispatched
                .retain(|_, at| at.elapsed() < Duration::from_secs(360));
            let dispatched = w.dispatched.clone();
            let (warm, rx) = mpsc::channel();
            w.source_warmup = Some(rx);
            let priority = self.extra.jobs.source_priority.clone();
            let cli_processes = w.cli_processes.clone();
            w.source_job = std::thread::Builder::new()
                .name("nx-limit-source".into())
                .spawn(move || {
                    let work = prepare_source(
                        &store,
                        &mut state,
                        &cancel,
                        wake,
                        &dispatched,
                        &warm,
                        priority,
                        &cli_processes,
                    );
                    (state, work)
                })
                .ok();
        }
        if !w.cancelled.is_cancelled() && w.candidate_job.is_none() && w.plan.is_none() {
            if let Some(work) = w.queued.take() {
                let cancel = w.cancelled.clone();
                let mut cache = std::mem::take(&mut w.candidates);
                w.candidate_job = std::thread::Builder::new()
                    .name("nx-limit-candidates".into())
                    .spawn(move || {
                        let plan =
                            prepare_candidates(&store, work, &mut cache, &cancel, &WinHttpPort);
                        (cache, plan)
                    })
                    .ok();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{FakeProcess, HttpRequest, HttpResponse, PortError, Ports};
    use std::sync::Mutex;

    struct CandidateReply(Mutex<Option<HttpResponse>>);

    impl HttpPort for CandidateReply {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
            assert_eq!(request.method, "GET");
            Ok(self.0.lock().unwrap().take().expect("one candidate probe"))
        }
    }

    impl Service {
        pub(in crate::service) fn isolate_test_relay_watcher(&mut self) {
            let home = self.store.as_ref().unwrap().codex_home().to_owned();
            self.auto_limit = Some(Watcher::with_roots(home, None));
        }

        pub(in crate::service) fn prepare_test_relay_from_hot_candidate(&mut self, email: &str) {
            let store = self.store.as_ref().unwrap();
            let watcher = self.auto_limit.as_mut().unwrap();
            let now = self.ports.clock.now_unix();
            watcher.admit_fresh_zero(store, now, Instant::now());
            let work = watcher.queued.take().expect("active account's zero proof");
            let quota = AccountQuota::from_json(&self.quota_results[email]).unwrap();
            let digest = credential_facts(&store.snapshot_path(email).unwrap())
                .unwrap()
                .digest;
            watcher.candidates.insert(
                email.into(),
                Candidate {
                    quota,
                    digest,
                    checked: Instant::now(),
                },
            );
            watcher.plan = prepare_candidates(
                store,
                work,
                &mut watcher.candidates,
                &watcher.cancelled,
                &CandidateReply(Mutex::new(None)),
            );
            assert_eq!(
                watcher.plan.as_ref().map(|plan| plan.to.as_str()),
                Some(email)
            );
        }
    }

    #[test]
    fn panel_snapshot_projects_monitor_recovery_and_recent_external_ownership() {
        let root =
            std::env::temp_dir().join(format!("nx-monitor-state-{}", nx_vault::random_hex(8)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let clock = crate::ports::FakeClock::new(1000);
        let ports = Ports {
            clock: Box::new(clock.clone()),
            ..Ports::headless()
        };
        let mut service = Service::with_ports(ports).with_store(store.clone());
        service.settings.set("auto_relay", true.into());
        let mut watcher = Watcher::with_roots(store.codex_home().to_owned(), None);
        let health = Arc::new(Mutex::new((
            false,
            2,
            Some(Instant::now() + Duration::from_secs(10)),
        )));
        watcher.health = vec![health.clone()];
        service.auto_limit = Some(watcher);
        let mut ledger =
            nx_continuation::store::ContinuationStore::open(store.data_dir(), 1000.0).unwrap();
        ledger
            .transaction(1000.0, |ledger| {
                ledger.data.set(
                    "work",
                    Json::object([(
                        "fixture",
                        Json::object([
                            ("thread_id", "fixture".into()),
                            ("turn_id", "turn".into()),
                            ("state", "skipped".into()),
                            ("reason", "owned_by_orca_native".into()),
                            ("updated_at", 999.into()),
                        ]),
                    )]),
                );
                Ok(())
            })
            .unwrap();
        let data = service.get_data(false);
        let status = data.get("monitor_health").unwrap();
        assert_eq!(status.str_at("state"), Some("degraded"));
        assert_eq!(status.int_at("failures"), Some(2));
        assert!(status.int_at("retry_at").is_some_and(|time| time > 1000));
        assert_eq!(
            data.get("terminal_relay").unwrap().str_at("notice"),
            Some("Orca 正在管理此派工，ChatGPTnx 已避让")
        );
        *health.lock().unwrap() = (true, 0, None);
        clock.set(1300);
        let data = service.get_data(false);
        assert_eq!(
            data.get("monitor_health").unwrap().str_at("state"),
            Some("healthy")
        );
        assert!(data
            .get("terminal_relay")
            .unwrap()
            .str_at("notice")
            .is_none());
        drop(service);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn verified_zero_windows_commit_through_the_automatic_switch_transaction() {
        let active = "active@example.invalid";
        let standby = "standby@example.invalid";
        let auth = |email: &str| {
            let claims = nx_vault::base64::encode_url_nopad(
                format!(r#"{{"sub":"{email}","email":"{email}","https://api.openai.com/auth":{{"chatgpt_account_id":"{email}"}}}}"#).as_bytes(),
            );
            format!(
                r#"{{"tokens":{{"account_id":"{email}","access_token":"fixture","id_token":"e30.{claims}.fixture"}}}}"#
            )
        };
        for duration in [300, 10080] {
            let root =
                std::env::temp_dir().join(format!("nx-zero-switch-{}", nx_vault::random_hex(8)));
            let store = Store::new(root.join("store"), root.join("codex")).unwrap();
            store.ensure_layout().unwrap();
            store.write_live_raw(auth(active).as_bytes()).unwrap();
            store
                .write_snapshot(active, auth(active).as_bytes())
                .unwrap();
            store
                .write_snapshot(standby, auth(standby).as_bytes())
                .unwrap();
            nx_vault::accounts::write_accounts(
                store.order_path(),
                &[active.into(), standby.into()],
            )
            .unwrap();
            super::super::operations::update_state(&store, |state| {
                state.set(
                    "settings",
                    Json::object([
                        ("auto_relay", true.into()),
                        ("task_continuation", false.into()),
                    ]),
                );
                Ok(())
            })
            .unwrap();
            let now = SystemClock.now_unix();
            let reset = now + 1800;
            let value = Json::parse(&format!(
                r#"{{"email":"{active}","ok":true,"identity_verified":true,"plan":"plus","quota_round":7,
                "fetched_at":{now},"windows":[{{"duration_mins":{duration},"used":100,"resets_at":{reset}}}]}}"#
            ))
            .unwrap();
            let http = CandidateReply(Mutex::new(Some(HttpResponse {
                status: 200,
                headers: vec![],
                body: format!(
                    r#"{{"email":"{standby}","account_id":"{standby}","plan_type":"plus",
                    "rate_limit":{{"allowed":true,"primary_window":{{"used_percent":20,"limit_window_seconds":18000,"reset_at":{reset}}},
                    "secondary_window":{{"used_percent":40,"limit_window_seconds":604800,"reset_at":{reset}}}}}}}"#
                )
                .into_bytes(),
            })));
            let ports = Ports {
                clock: Box::new(SystemClock),
                process: Box::new(FakeProcess::new(false)),
                ..Ports::headless()
            };
            let mut service = Service::with_ports(ports).with_store(store.clone());
            service.auto_limit = Some(Watcher::with_roots(store.codex_home().to_owned(), None));
            service.record_quota(&store, active, value);
            let watcher = service.auto_limit.as_mut().unwrap();
            watcher.admit_fresh_zero(&store, now, Instant::now());
            let work = watcher.queued.take().expect("fresh zero admission");
            watcher.plan = prepare_candidates(
                &store,
                work,
                &mut watcher.candidates,
                &watcher.cancelled,
                &http,
            );
            assert_eq!(
                watcher.plan.as_ref().map(|plan| plan.to.as_str()),
                Some(standby)
            );
            assert!(service.poll_limit());
            assert_eq!(store.current_account().as_deref(), Some(standby));
            assert!(http.0.lock().unwrap().is_none());
            assert!(!service.auto_limit.as_ref().unwrap().cooled(Instant::now()));
            drop(service);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn delivered_zero_quota_can_only_admit_a_fresh_verified_five_hour_or_weekly_result() {
        for (duration, used, expected) in [
            (300, 100, true),
            (10080, 100, true),
            (60, 100, false),
            (300, 99, false),
        ] {
            let mut value = Json::parse(&format!(r#"{{"email":"active","ok":true,"identity_verified":true,"allowed":true,
                "plan":"plus","quota_round":7,"fetched_at":1000,"windows":[{{"duration_mins":{duration},"used":{used},"resets_at":3000}}]}}"#)).unwrap();
            let proof = |value: &Json, name, now| fresh_zero(value, name, now, "credential".into());
            assert_eq!(proof(&value, "active", 1001).is_some(), expected);
            assert!(proof(&value, "active", 1030).is_none());
            assert!(proof(&value, "other", 1001).is_none());
            value.set("policy_shortcut", true.into());
            assert!(proof(&value, "active", 1001).is_none());
            value.set("policy_shortcut", false.into());
            value.set("ok", false.into());
            assert!(proof(&value, "active", 1001).is_none());
        }
    }

    #[test]
    fn fresh_zero_candidate_admission_honors_roster_cooldown_and_deduplication() {
        let root = std::env::temp_dir().join(format!("nx-zero-quota-{}", nx_vault::random_hex(8)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let email = "active@example.invalid";
        let claims = nx_vault::base64::encode_url_nopad(
            format!(r#"{{"sub":"active","email":"{email}"}}"#).as_bytes(),
        );
        store.write_live_raw(format!(r#"{{"tokens":{{"account_id":"active","access_token":"fixture","id_token":"e30.{claims}.fixture"}}}}"#).as_bytes()).unwrap();
        let digest = credential_facts(store.auth_path()).unwrap().digest;
        let value = Json::parse(&format!(
            r#"{{"email":"{email}","ok":true,"identity_verified":true,"plan":"plus","quota_round":7,
            "fetched_at":1000,"windows":[{{"duration_mins":300,"used":100,"resets_at":3000}}]}}"#
        ))
        .unwrap();
        super::super::operations::update_state(&store, |state| {
            state.set("settings", Json::object([("auto_relay", true.into())]));
            Ok(())
        })
        .unwrap();
        nx_vault::accounts::write_accounts(store.order_path(), &[email.into()]).unwrap();
        let proof = fresh_zero(&value, email, 1000, digest).unwrap();
        assert!(zero_candidate_work(&store, &proof, 1000).is_none());
        nx_vault::accounts::write_accounts(
            store.order_path(),
            &[email.into(), "next@example.invalid".into()],
        )
        .unwrap();
        let mut watcher = Watcher::with_roots(store.codex_home().to_owned(), None);
        let instant = Instant::now();
        watcher.last_switch = Some(instant);
        watcher.fresh_zero = Some(proof);
        watcher.admit_fresh_zero(&store, 1001, instant + Duration::from_secs(1));
        assert!(watcher.queued.is_none());
        watcher.admit_fresh_zero(&store, 1001, instant + HOT);
        assert_eq!(watcher.queued.take().unwrap().fresh_zero_round, Some(7));
        watcher.admit_fresh_zero(&store, 1001, instant + HOT);
        assert!(watcher.queued.is_none());
        drop(watcher);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn require_verified_exhaustion_before_automatic_switch() {
        let mut v=Json::parse(r#"{"email":"a","ok":true,"identity_verified":true,"allowed":false,"plan":"plus","fetched_at":1000,"windows":[{"used":100,"duration_mins":300,"resets_at":3000}]}"#).unwrap();
        assert!(exhausted(&v, "a", 1001).is_some());
        assert!(exhausted(&v, "b", 1001).is_none());
        assert!(exhausted(&v, "a", 1800).is_none());
        v.set("allowed", Json::Bool(true));
        assert!(exhausted(&v, "a", 1001).is_none());
        v.set("allowed", Json::Bool(false));
        v.set("identity_verified", Json::Bool(false));
        assert!(exhausted(&v, "a", 1001).is_none());
    }

    #[test]
    fn eighty_percent_warms_the_source_without_authorizing_a_switch() {
        for (used, want_near) in [(79, false), (80, true), (100, true)] {
            let value = Json::parse(&format!(
                r#"{{"email":"a","ok":true,"identity_verified":true,
                "allowed":false,"plan":"plus","fetched_at":1000,
                "windows":[{{"used":{used},"duration_mins":300,"resets_at":3000}}]}}"#
            ))
            .unwrap();
            let quota = source_quota(&value, "a", 1001).unwrap();
            assert_eq!(near_limit(&quota, 1001), want_near);
            assert_eq!(exhausted(&value, "a", 1001).is_some(), used == 100);
            assert!(source_quota(&value, "other", 1001).is_none());
        }
    }

    #[test]
    fn candidate_preflight_is_parallel_and_hot_proof_expires() {
        let root = std::env::temp_dir();
        let timing = SwitchTiming::new(&root);
        let now = SystemClock.now_unix();
        let quota = AccountQuota::from_json(&Json::parse(&format!(
            r#"{{"email":"fixture","ok":true,"plan":"plus","fetched_at":{now},"windows":[{{"used":20,"duration_mins":300,"resets_at":{reset}}},{{"used":20,"duration_mins":10080,"resets_at":{reset}}}]}}"#,
            reset = now + 120
        )).unwrap()).unwrap();
        let fixture = |digest: &str| CredentialFacts {
            digest: digest.into(),
            content: String::new(),
            email: None,
            subject: None,
            chatgpt_user_id: None,
            workspace: None,
            account_key: None,
            mtime_ns: 0,
        };
        let list = [
            ("one".into(), fixture("fixture-1")),
            ("two".into(), fixture("fixture-2")),
        ];
        let barrier = std::sync::Barrier::new(2);
        let mut cache = Candidates::new();
        let begin = Instant::now();
        let mut elapsed = [Duration::ZERO; 2];
        let cold = candidate_batch(
            &list,
            &mut cache,
            &timing,
            |_, _| true,
            |_, auth, slot| {
                barrier.wait();
                std::thread::sleep(Duration::from_millis(if slot == 0 { 200 } else { 350 }));
                Some(Candidate {
                    quota: quota.clone(),
                    digest: auth.digest.clone(),
                    checked: Instant::now(),
                })
            },
        );
        elapsed[0] = begin.elapsed();
        assert!(cold.iter().all(Option::is_some));
        let begin = Instant::now();
        let hot = candidate_batch(
            &list,
            &mut cache,
            &timing,
            |_, _| true,
            |_, _, _| panic!("hot proof must skip network"),
        );
        elapsed[1] = begin.elapsed();
        assert!(hot.iter().all(Option::is_some));
        let blocked = candidate_batch(
            &list,
            &mut cache,
            &timing,
            |_, _| false,
            |_, _, _| panic!("a cooling-down account must neither query nor use hot proof"),
        );
        assert!(blocked.iter().all(Option::is_none));
        assert!(cache.is_empty());
        let candidate = hot[0].as_ref().unwrap();
        assert!(!candidate.valid("different-generation", candidate.checked, now));
        assert!(!candidate.valid(&candidate.digest, candidate.checked + HOT, now));
        assert!(!candidate.valid(&candidate.digest, candidate.checked, now + 120));
        eprintln!(
            "fixture candidate_cold_parallel_ms={} candidate_hot_ms={} injected_serial_ms=550",
            elapsed[0].as_millis(),
            elapsed[1].as_millis()
        );
    }

    #[test]
    fn dispatch_identity_ignores_repeat_notifications_and_captured_timestamps() {
        let mut event = Json::object([
            ("route", "desktop".into()),
            ("thread_id", "fixture-thread".into()),
            ("turn_id", "fixture-turn".into()),
        ]);
        let key = FailureKey::new(&event, "generation").unwrap();
        let mut dispatched = HashMap::new();
        dispatched.insert(key, Instant::now());
        event.set("detected_at", 42.into());
        assert!(dispatched.contains_key(&FailureKey::new(&event, "generation").unwrap()));
        assert!(!dispatched.contains_key(&FailureKey::new(&event, "next-generation").unwrap()));
    }

    #[test]
    fn event_admits_source_while_candidate_worker_is_blocked() {
        let root = std::env::temp_dir().join("nx-test-missing-history");
        let mut watcher = Watcher::with_roots(root, None);
        let (resume, blocked) = std::sync::mpsc::channel();
        watcher.candidate_job = Some(std::thread::spawn(move || {
            blocked.recv().unwrap();
            (Candidates::new(), None)
        }));
        let now = Instant::now();
        watcher.schedule.due = now + Duration::from_secs(20);
        *watcher.signal.lock().unwrap() = Some(now - Duration::from_millis(200));
        assert!(matches!(watcher.next_source(now), Some(Wake::Event)));
        assert!(!watcher.candidate_job.as_ref().unwrap().is_finished());
        resume.send(()).unwrap();
        assert!(watcher.candidate_job.take().unwrap().join().is_ok());
    }

    #[test]
    fn watching_local_events_does_not_preempt_the_account_pool() {
        let root = std::env::temp_dir().join("nx-test-missing-history");
        let mut watcher = Watcher::with_roots(root, None);
        let (resume, blocked) = mpsc::channel();
        watcher.source_job = Some(std::thread::spawn(move || {
            blocked.recv().unwrap();
            (State::default(), None)
        }));
        assert!(!watcher.busy());
        resume.send(()).unwrap();
        assert!(watcher.source_job.take().unwrap().join().is_ok());
    }

    #[test]
    fn service_shutdown_waits_for_listener_completion() {
        let root = std::env::temp_dir().join("nx-test-missing-history");
        let mut watcher = Watcher::with_roots(root, None);
        let stop = watcher.stop.clone();
        let (done, exited) = std::sync::mpsc::channel();
        watcher.listeners.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                std::thread::park_timeout(Duration::from_millis(100));
            }
            std::thread::sleep(Duration::from_millis(25));
            done.send(()).unwrap();
        }));
        let mut service = Service::new();
        service.auto_limit = Some(watcher);
        assert!(service.shutdown());
        assert!(exited.try_recv().is_ok());
        assert!(service.auto_limit.is_none());
    }

    #[test]
    fn failure_timestamp_uses_route_precision_and_never_directory_time() {
        let mut event = Json::object([
            ("route", "desktop".into()),
            ("completed_at", 123.into()),
            ("completed", 987_654.into()),
        ]);
        assert_eq!(
            client_time(&event),
            Some(("client_rejection_seconds", 123_000))
        );
        event.set("route", "orca".into());
        assert_eq!(client_time(&event), Some(("client_rejection_ms", 987_654)));
        event.set("completion_recorded", false.into());
        assert_eq!(
            client_time(&event),
            Some(("submission_time_fallback_ms", 987_654))
        );
        event.remove("completed");
        assert!(client_time(&event).is_none());
    }

    #[test]
    fn replacing_source_worker_preserves_refresh_priority_until_both_exit() {
        let service = Service::new();
        let refresh = service.extra.jobs.source_priority.clone();
        assert!(service.auto_limit.is_none());
        let old = Priority::enter(service.extra.jobs.source_priority.clone());
        let new = Priority::enter(service.extra.jobs.source_priority.clone());
        drop(old);
        assert_eq!(refresh.load(Ordering::Acquire), 1);
        drop(new);
        assert_eq!(refresh.load(Ordering::Acquire), 0);
    }
}
