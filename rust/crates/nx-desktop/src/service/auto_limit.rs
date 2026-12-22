//! Only an explicit opt-in, recent desktop or local Bot failure and confirmed exhausted
//! quota can initiate a switch. Network probes never run on the UI thread.
use super::{Json, QuotaNet, QuotaState, Service, Store};
use crate::{
    desktop_resume,
    login::CancelFlag,
    ports::{Clock, NativeProcess, SystemClock},
    quota_net::{QueryMode, WinHttpPort},
    switch_timing::{utc_ms, SwitchTiming},
};
use nx_vault::{
    credential::{credential_facts, CredentialFacts},
    quota::{automatic_targets, AccountQuota},
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

mod db_watch;
use db_watch::{Database, Schedule, Signal, Wake, RETRY};

const HOT: Duration = Duration::from_secs(30);

pub(super) struct Watcher {
    home: std::path::PathBuf,
    schedule: Schedule,
    signal: Signal,
    stop: Arc<AtomicBool>,
    priority: Arc<AtomicBool>,
    job: Option<JoinHandle<(State, Option<Plan>)>>,
    state: State,
    dispatched: HashMap<FailureKey, Instant>,
    cancelled: CancelFlag,
}
impl Watcher {
    pub(super) fn new(store: &Store) -> Self {
        let now = Instant::now();
        let signal = Signal::default();
        let stop = Arc::new(AtomicBool::new(false));
        let _ = db_watch::start(
            store.codex_home().to_path_buf(),
            Database::Desktop,
            signal.clone(),
            stop.clone(),
        );
        if let Ok(root) = crate::orca_read::resolve_orca_root(None) {
            let _ = db_watch::start(root, Database::Orca, signal.clone(), stop.clone());
        }
        Self {
            home: store.codex_home().to_path_buf(),
            schedule: Schedule {
                due: now,
                cooldown: now,
                retry: None,
            },
            signal,
            stop,
            priority: Arc::default(),
            job: None,
            state: State::default(),
            dispatched: HashMap::new(),
            cancelled: CancelFlag::default(),
        }
    }
    pub(super) fn priority(&self) -> Arc<AtomicBool> {
        self.priority.clone()
    }
    pub(super) fn cancel(&mut self) {
        self.cancelled.cancel();
        self.state.candidates.clear();
        self.state.near = None;
        self.state.source_trace = None;
        self.state.source_due = None;
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.cancel();
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct State {
    candidates: HashMap<String, Candidate>,
    seen: HashMap<FailureKey, (Instant, SwitchTiming)>,
    near: Option<(String, AccountQuota)>,
    source_trace: Option<SwitchTiming>,
    source_due: Option<Instant>,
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

struct Plan {
    from: String,
    to: String,
    before: String,
    target: String,
    until: i64,
    settings: Json,
    trigger: Json,
    timing: SwitchTiming,
    candidate_expiry: Instant,
}
fn policy(store: &Store) -> Option<Json> {
    let doc = nx_vault::settings::read_state(&store.state_path()).ok()?;
    let mut settings = doc.get("settings")?.clone();
    if settings.bool_at("auto_relay") != Some(true)
        || settings.bool_at("task_continuation") != Some(true)
    {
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
fn bot_trigger(store: &Store, now: i64, digest: &str) -> Option<Json> {
    let ledger =
        nx_continuation::store::ContinuationStore::open(store.data_dir(), now as f64).ok()?;
    crate::OrcaRead::system()
        .with_store_dir(store.data_dir())
        .bot_limit_trigger(store.codex_home(), &ledger, now, digest, None)
}
fn source_quota(value: &Json, email: &str, now: i64) -> Option<AccountQuota> {
    let quota = AccountQuota::from_json(value)?;
    (value.bool_at("identity_verified") == Some(true)
        && quota.email == email
        && quota.fresh_windows(now as f64, true))
    .then_some(quota)
}

fn near_limit(quota: &AccountQuota, now: i64) -> bool {
    if !quota.fresh_windows(now as f64, true) || quota.credits_available() {
        return false;
    }
    if quota.relay_plan() == "pro" {
        return [300.0, 10080.0].into_iter().any(|duration| {
            quota
                .quota_window(duration)
                .is_some_and(|window| window.remaining() <= 10.0)
        });
    }
    quota
        .windows
        .iter()
        .any(|window| window.remaining() <= 10.0)
}

fn locate_trigger(store: &Store, now: i64, digest: &str) -> Option<Json> {
    let ledger = nx_continuation::store::ContinuationStore::open(store.data_dir(), now as f64).ok();
    desktop_resume::capture(store, &NativeProcess, now, digest)
        .into_iter()
        .rev()
        .find(|row| !ledger.as_ref().is_some_and(|l| l.consumed(row)))
        .or_else(|| bot_trigger(store, now, digest))
}

fn observe(
    state: &mut State,
    store: &Store,
    event: &Json,
    digest: &str,
    wake: Wake,
) -> Option<SwitchTiming> {
    state
        .seen
        .retain(|_, (time, _)| time.elapsed() <= Duration::from_secs(305));
    let key = FailureKey::new(event, digest)?;
    let (_, timing) = state.seen.entry(key).or_insert_with(|| {
        let at = Instant::now();
        let timing = SwitchTiming::new(store.data_dir());
        let wall = utc_ms(SystemTime::now());
        if let Some(rejected) = event
            .int_at("completed_at")
            .and_then(|v| v.checked_mul(1000))
            .or_else(|| event.int_at("completed"))
            .and_then(|v| u128::try_from(v).ok())
        {
            let stage = if event.bool_at("completion_recorded") == Some(false) {
                "submission_time_fallback"
            } else {
                "client_rejection"
            };
            // The client timestamp is wall-clock evidence only.
            timing.external(stage, rejected);
        }
        if let Wake::Event(change) | Wake::Retry(change) = wake {
            timing.at("database_change", change.at, utc_ms(change.utc));
        }
        timing.at("data_visible", at, wall);
        timing.mark("first_observation");
        (at, timing)
    });
    Some(timing.clone())
}

fn candidate_auth(store: &Store, email: &str, before: &CredentialFacts) -> Option<CredentialFacts> {
    let facts = credential_facts(&store.snapshot_path(email).ok()?)?;
    (facts.email.as_deref() == Some(email) && facts.account_key != before.account_key)
        .then_some(facts)
}

fn probe_candidate(
    store: &Store,
    net: &QuotaNet<'_, WinHttpPort, SystemClock>,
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
    state: &mut State,
    timing: &SwitchTiming,
    probe: impl Fn(&str, &CredentialFacts, usize) -> Option<Candidate> + Sync,
) -> Vec<Option<Candidate>> {
    let results =
        std::thread::scope(|scope| {
            let jobs: Vec<_> =
                list.iter()
                    .enumerate()
                    .map(|(i, (email, auth))| {
                        if let Some(hot) = state.candidates.get(email).filter(|c| {
                            c.valid(&auth.digest, Instant::now(), SystemClock.now_unix())
                        }) {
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
            state.candidates.insert(email.clone(), candidate.clone());
        }
    }
    results
}

fn prepare(
    store: &Store,
    state: &mut State,
    cancel: &CancelFlag,
    wake: Wake,
    dispatched: &HashMap<FailureKey, Instant>,
) -> Option<Plan> {
    let now = SystemClock.now_unix();
    let settings = policy(store)?;
    let before = credential_facts(store.auth_path())?;
    let from = before.email.as_ref()?;
    let mut list = store.read_accounts().ok()?;
    let picked = settings.str_at("relay_pick");
    list.sort_by_key(|email| Some(email.as_str()) != picked);
    let excluded = settings
        .get("auto_relay_excluded")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    state
        .candidates
        .retain(|email, c| list.contains(email) && c.valid(&c.digest, Instant::now(), now));
    if !list.contains(from) || excluded.contains(from) || cancel.is_cancelled() {
        return None;
    }

    let event = locate_trigger(store, now, &before.digest).filter(|event| {
        FailureKey::new(event, &before.digest).is_some_and(|key| !dispatched.contains_key(&key))
    });
    let query_state = QuotaState::new(store.clone());
    let net = QuotaNet::new(&WinHttpPort, &SystemClock, &query_state);
    let warm = state
        .near
        .as_ref()
        .is_some_and(|(digest, quota)| digest == &before.digest && near_limit(quota, now));
    let sample = event.is_none()
        && matches!(wake, Wake::Poll)
        && state.source_due.is_none_or(|t| Instant::now() >= t);
    if event.is_none() && !sample && !(warm && matches!(wake, Wake::Poll)) {
        return None;
    }

    let timing = if let Some(event) = &event {
        observe(state, store, event, &before.digest, wake)?
    } else {
        state
            .source_trace
            .get_or_insert_with(|| SwitchTiming::new(store.data_dir()))
            .clone()
    };
    let idle = event.as_ref().is_some_and(|event| {
        timing.mark("idle_check_start");
        if !desktop_resume::switch_idle(store.codex_home(), now, &NativeProcess, event) {
            timing.mark("waiting_for_idle_or_unreadable");
            return false;
        }
        if crate::account_switch::journal_requires_recovery(store).unwrap_or(true) {
            timing.mark("waiting_for_recovery");
            return false;
        }
        timing.mark("idle_ready");
        true
    });
    let mut source = None;
    if sample || idle {
        timing.mark("source_preflight_start");
        let data = net.query(from, true, QueryMode::Preflight, Some(cancel));
        timing.mark("source_preflight_end");
        let read_at = SystemClock.now_unix();
        if credential_facts(store.auth_path()).is_none_or(|facts| facts.digest != before.digest)
            || cancel.is_cancelled()
        {
            return None;
        }
        let quota = source_quota(&data, from, read_at);
        let near = quota.as_ref().is_some_and(|q| near_limit(q, read_at));
        if sample {
            timing.mark(if near {
                "near_limit_sample"
            } else {
                "source_sample"
            });
            let minutes = settings.int_at("poll_minutes").unwrap_or(10).max(1) as u64;
            state.source_due = Some(Instant::now() + Duration::from_secs(minutes.min(1440) * 60));
        }
        state.near = quota
            .filter(|_| near)
            .map(|quota| (before.digest.clone(), quota));
        if idle {
            source = exhausted(&data, from, read_at);
            if source.is_none() {
                timing.mark("source_exhaustion_unconfirmed");
            }
        }
    }
    if event.is_none() && state.near.is_none() {
        state.source_trace = None;
        return None;
    }
    let mut candidates = list
        .into_iter()
        .filter(|email| email != from && !excluded.contains(email))
        .filter_map(|email| candidate_auth(store, &email, &before).map(|auth| (email, auth)));
    let Some(source) = source else {
        let batch: Vec<_> = candidates.take(2).collect();
        candidate_batch(&batch, state, &timing, |email, auth, slot| {
            probe_candidate(store, &net, email, auth, cancel, &timing, slot)
        });
        return None;
    };
    let mut until = source
        .relay_exhaustion()
        .iter()
        .map(|w| w.resets_at as i64)
        .min()?
        .min(now + 90);
    let mut quotas = vec![source];
    loop {
        if cancel.is_cancelled() || SystemClock.now_unix() >= until {
            timing.mark("no_verified_candidate");
            return None;
        }
        let Some(first) = candidates.next() else {
            timing.mark("no_verified_candidate");
            return None;
        };
        // Honor the old sequential acceptance order. A hot first candidate
        // can win before starting a network probe for the next candidate.
        let hot_first = {
            let (email, auth) = &first;
            state.candidates.get(email).is_some_and(|c| {
                c.valid(&auth.digest, Instant::now(), SystemClock.now_unix())
                    && quotas.first().is_some_and(|source| {
                        !automatic_targets(
                            &[source.clone(), c.quota.clone()],
                            Some(from),
                            &excluded,
                            picked,
                            false,
                            SystemClock.now_unix() as f64,
                            None,
                        )
                        .is_empty()
                    })
            })
        };
        let mut batch = vec![first];
        if !hot_first {
            batch.extend(candidates.next());
        }
        let results = candidate_batch(&batch, state, &timing, |email, auth, slot| {
            probe_candidate(store, &net, email, auth, cancel, &timing, slot)
        });
        for ((_, auth), candidate) in batch.iter().zip(results) {
            let Some(candidate) =
                candidate.filter(|c| c.valid(&auth.digest, Instant::now(), SystemClock.now_unix()))
            else {
                continue;
            };
            quotas.push(candidate.quota);
            if let Some(to) = automatic_targets(
                &quotas,
                Some(from),
                &excluded,
                picked,
                false,
                SystemClock.now_unix() as f64,
                None,
            )
            .into_iter()
            .next()
            {
                let candidate = state.candidates.get(&to)?;
                until = until.min(
                    candidate
                        .quota
                        .windows
                        .iter()
                        .map(|w| w.resets_at as i64)
                        .min()?,
                );
                timing.mark("candidate_selected");
                return Some(Plan {
                    from: from.clone(),
                    to,
                    before: before.digest,
                    target: candidate.digest.clone(),
                    until,
                    settings,
                    trigger: event?,
                    timing,
                    candidate_expiry: candidate.checked + HOT,
                });
            }
        }
    }
}

struct Priority(Arc<AtomicBool>);

impl Drop for Priority {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Service {
    pub(super) fn poll_limit(&mut self) -> bool {
        let active_operations = self.active_operations();
        let busy = active_operations != 0;
        if self.settings.bool_at("auto_relay") != Some(true)
            || self.quitting
            || (busy && !(active_operations == 1 && self.full_refresh_running()))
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
        if w.job.as_ref().is_some_and(|j| !j.is_finished()) {
            return true;
        }
        if busy && w.job.is_some() {
            return true;
        }
        if let Some(job) = w.job.take() {
            if let Ok((state, plan)) = job.join() {
                if !w.cancelled.is_cancelled() {
                    w.state = state;
                }
                if let Some(p) = plan.filter(|_| !w.cancelled.is_cancelled()) {
                    let now = SystemClock.now_unix();
                    if now < p.until
                        && Instant::now() < p.candidate_expiry
                        && policy(&store).as_ref() == Some(&p.settings)
                        && store
                            .read_accounts()
                            .is_ok_and(|a| a.contains(&p.to) && a.contains(&p.from))
                        && (p.trigger.str_at("bot_proof") == Some("live_system_v1")
                            || desktop_resume::idle(store.codex_home(), now)
                                && desktop_resume::capture(
                                    &store,
                                    &*self.ports.process,
                                    now,
                                    &p.before,
                                )
                                .iter()
                                .any(|r| {
                                    r.str_at("thread_id") == p.trigger.str_at("thread_id")
                                        && r.str_at("turn_id") == p.trigger.str_at("turn_id")
                                }))
                    {
                        let key =
                            FailureKey::new(&p.trigger, &p.before).expect("verified failure key");
                        w.dispatched.insert(key, Instant::now());
                        w.schedule.cooldown = Instant::now() + Duration::from_secs(60);
                        let mut request = crate::account_switch::SwitchRequest::auto_limit(
                            &p.from, &p.to, &p.before, &p.target, p.until,
                        );
                        request.events = Some(vec![p.trigger]);
                        request.timing = Some(p.timing);
                        request.preflight_expiry = Some(p.candidate_expiry);
                        self.execute_switch_operation(request, "auto-limit");
                        return true;
                    }
                    p.timing.mark("plan_recheck_deferred");
                }
            }
        }
        if let Some(wake) = w.schedule.next(Instant::now(), &w.signal) {
            if let Wake::Event(change) = wake {
                w.schedule.retry = Some((Instant::now() + RETRY, change));
            }
            w.cancelled = CancelFlag::default();
            let cancel = w.cancelled.clone();
            let mut state = std::mem::take(&mut w.state);
            w.dispatched
                .retain(|_, at| at.elapsed() < Duration::from_secs(360));
            let dispatched = w.dispatched.clone();
            let priority = w.priority();
            priority.store(true, Ordering::Release);
            let priority = Priority(priority);
            w.job = std::thread::Builder::new()
                .name("nx-limit-check".into())
                .spawn(move || {
                    let _priority = priority;
                    let plan = prepare(&store, &mut state, &cancel, wake, &dispatched);
                    (state, plan)
                })
                .ok();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            workspace: None,
            account_key: None,
            mtime_ns: 0,
        };
        let list = [
            ("one".into(), fixture("fixture-1")),
            ("two".into(), fixture("fixture-2")),
        ];
        let barrier = std::sync::Barrier::new(2);
        let mut state = State::default();
        let begin = Instant::now();
        let mut elapsed = [Duration::ZERO; 2];
        let cold = candidate_batch(&list, &mut state, &timing, |_, auth, slot| {
            barrier.wait();
            std::thread::sleep(Duration::from_millis(if slot == 0 { 200 } else { 350 }));
            Some(Candidate {
                quota: quota.clone(),
                digest: auth.digest.clone(),
                checked: Instant::now(),
            })
        });
        elapsed[0] = begin.elapsed();
        assert!(cold.iter().all(Option::is_some));
        let begin = Instant::now();
        let hot = candidate_batch(&list, &mut state, &timing, |_, _, _| {
            panic!("hot proof must skip network")
        });
        elapsed[1] = begin.elapsed();
        assert!(hot.iter().all(Option::is_some));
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
}
