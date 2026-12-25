use super::{ok, token, usage, Result};
use crate::login::CancelFlag;
use crate::ports::{Clock, HttpPort, SystemClock};
use crate::quota_net::{QueryMode, QuotaNet, RefreshContext, Tier, WinHttpPort};
use crate::service::{Json, Service, Store};
use nx_providers::refresh_schedule::{
    spread, PoolEvent, Queues, WindowResets, NEVER, POOL_FALLBACK_MS,
};
use nx_vault::quota::AccountQuota;
use std::collections::HashSet;
use std::sync::{mpsc, Arc};
use usage::{RefreshFailure, RefreshFailures};

#[cfg(test)]
mod tests;

const NETWORK_PROBE: [u64; 5] = [5_000, 10_000, 20_000, 40_000, 60_000];
const NEAR_LIMIT_CADENCE_MS: u64 = 20_000;

#[derive(Clone)]
struct PendingQuota {
    identity: String,
    due: u64,
    sampled: Option<u64>,
    trigger: &'static str,
    detail: bool,
    resets: WindowResets,
    success_at: Option<i64>,
    near: bool,
}

struct Delivery {
    credential: Option<String>,
    data: Json,
}

struct Running {
    email: String,
    identity: String,
    generation: u64,
    context: RefreshContext,
    cancel: CancelFlag,
    rx: mpsc::Receiver<Delivery>,
}

struct Wake {
    earliest: u64,
    next_probe: u64,
    probe: usize,
    stable_since: Option<u64>,
    current_started: bool,
    next_after: u64,
    other_after: u64,
}

impl Wake {
    fn ready(&self, tier: Tier, now: u64) -> bool {
        let stable = self.stable_since.is_some_and(|since| now >= since + 2_000);
        stable
            && now >= self.earliest
            && match tier {
                Tier::Active => true,
                Tier::NextUp => self.current_started && now >= self.next_after,
                Tier::Pool => self.current_started && now >= self.other_after,
            }
    }
}

struct Foreground {
    id: String,
    waiting: HashSet<String>,
    failed: usize,
    failures: RefreshFailures,
    updated: usize,
    completed: usize,
    all: bool,
}

impl Foreground {
    fn finish(&mut self, email: &str, failure: Option<RefreshFailure>) {
        if self.waiting.remove(email) {
            self.completed += 1;
            if let Some(failure) = failure {
                self.failed += 1;
                self.failures.add(failure);
            } else {
                self.updated += 1;
            }
        }
    }

    fn status(&self) -> Json {
        Json::object([
            ("id", self.id.as_str().into()),
            ("kind", "refresh".into()),
            ("completed", Json::Int(self.completed as i64)),
            (
                "total",
                Json::Int((self.completed + self.waiting.len()) as i64),
            ),
            (
                "phase",
                format!(
                    "正在刷新额度 {}/{}",
                    self.completed,
                    self.completed + self.waiting.len()
                )
                .into(),
            ),
        ])
    }
}

pub(in crate::service) struct QuotaJobs {
    http: Arc<dyn HttpPort + Send + Sync>,
    clock: Arc<dyn Clock + Send + Sync>,
    queue: Queues<String, PendingQuota>,
    running: [Option<Running>; 3],
    foreground: Option<Foreground>,
    details: Option<Running>,
    details_pending: HashSet<String>,
    generation: u64,
    suspended: bool,
    wake: Option<Wake>,
    next_roster: u64,
    next_floor: u64,
    last_tick: Option<(u64, i64)>,
    current: Option<String>,
    next: Option<String>,
    fallback_due: Option<u64>,
    blocked: bool,
}

impl Default for QuotaJobs {
    fn default() -> Self {
        Self {
            http: Arc::new(WinHttpPort),
            clock: Arc::new(SystemClock),
            queue: Default::default(),
            running: Default::default(),
            foreground: None,
            details: None,
            details_pending: HashSet::new(),
            generation: 0,
            suspended: false,
            wake: None,
            next_roster: 0,
            next_floor: 0,
            last_tick: None,
            current: None,
            next: None,
            fallback_due: None,
            blocked: false,
        }
    }
}

impl QuotaJobs {
    fn active(&self) -> bool {
        self.running
            .iter()
            .flatten()
            .any(|job| !job.cancel.is_cancelled())
    }

    pub(super) fn recovering(&self) -> bool {
        self.suspended
            || self.wake.as_ref().is_some_and(|wake| {
                !wake.current_started || wake.next_after > self.last_tick.map_or(0, |tick| tick.0)
            })
    }

    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for job in self.running.iter().flatten().chain(self.details.iter()) {
            job.cancel.cancel();
        }
        self.details_pending.clear();
    }

    fn restore(&mut self, now: u64, unix: i64) {
        self.cancel();
        self.suspended = false;
        self.wake = Some(Wake {
            earliest: now + 3_000,
            next_probe: now,
            probe: 0,
            stable_since: None,
            current_started: false,
            next_after: now + 6_000,
            other_after: now + 60_000,
        });
        self.next_floor = 0;
        self.fallback_due = Some(now + POOL_FALLBACK_MS);
        let waiting = self.foreground.as_ref().map(|job| &job.waiting);
        for tier in Tier::ALL {
            for (email, item) in &mut self.queue[tier.index()] {
                item.sampled = None;
                item.resets.recover(unix);
                item.due = if tier == Tier::Pool {
                    let success_at = if waiting.is_some_and(|names| names.contains(email)) {
                        None
                    } else {
                        item.success_at
                    };
                    PoolEvent::Recover
                        .due(&item.identity, now, unix, success_at)
                        .unwrap_or(NEVER)
                } else {
                    now
                };
                item.trigger = "wake";
            }
        }
    }

    fn observe_network(&mut self, now: u64, online: impl FnOnce() -> bool) {
        let Some(wake) = &mut self.wake else { return };
        if now < wake.next_probe {
            return;
        }
        if online() {
            wake.stable_since.get_or_insert(now);
            wake.next_probe = now + 1_000;
        } else {
            wake.stable_since = None;
            wake.next_probe = now + NETWORK_PROBE[wake.probe];
            wake.probe = (wake.probe + 1).min(NETWORK_PROBE.len() - 1);
        }
    }

    fn reconcile(
        &mut self,
        accounts: &Json,
        current: Option<&str>,
        next: Option<&str>,
        now: u64,
        unix: i64,
    ) {
        let mut previous = std::mem::take(&mut self.queue);
        for row in accounts.as_array().unwrap_or_default() {
            let Some(email) = row.str_at("email") else {
                continue;
            };
            let identity = row.str_at("identity_key").unwrap_or(email);
            let tier = Tier::for_account(email, current, next);
            let index = tier.index();
            let old = previous.take(&email.to_owned());
            let reassigned = old
                .as_ref()
                .is_none_or(|(former, item)| *former != tier || item.identity != identity);
            let mut item = if let Some((former, mut item)) =
                old.filter(|(_, item)| item.identity == identity)
            {
                if former != tier {
                    item.due = if tier == Tier::Pool { NEVER } else { now };
                    item.trigger = if tier == Tier::Active {
                        "switch"
                    } else {
                        "candidate"
                    };
                }
                item
            } else {
                let due = if tier != Tier::Pool {
                    now
                } else if let Some(wake) = &self.wake {
                    PoolEvent::Recover
                        .due(
                            &identity,
                            wake.other_after - 60_000,
                            unix,
                            row.int_at("fetched_at"),
                        )
                        .unwrap_or(NEVER)
                } else {
                    NEVER
                };
                PendingQuota {
                    identity: identity.to_owned(),
                    due,
                    sampled: None,
                    trigger: "initial",
                    detail: false,
                    resets: WindowResets::default(),
                    near: false,
                    success_at: None,
                }
            };
            item.success_at = row.int_at("fetched_at");
            let resets = row
                .get("windows")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(|w| w.int_at("resets_at"));
            let covered_through = row.int_at("quota_sent_at").or(item.success_at);
            item.resets
                .observe(&item.identity, now, unix, covered_through, resets);
            self.queue[index].insert(email.to_owned(), item);
            if reassigned
                && self
                    .foreground
                    .as_ref()
                    .is_some_and(|job| job.waiting.contains(email))
            {
                self.raise(email, now, "manual_one", false);
            }
        }
        if let Some((email, row)) = current.and_then(|email| {
            accounts
                .as_array()?
                .iter()
                .find(|row| row.str_at("email") == Some(email))
                .map(|row| (email, row))
        }) {
            self.observe_current(row, email, now, unix);
        }
        for job in self.running.iter().flatten() {
            let same_identity = |item: &PendingQuota| item.identity == job.identity;
            let valid = if job.context.trigger == "manual_all" {
                self.queue
                    .iter()
                    .any(|queue| queue.get(&job.email).is_some_and(same_identity))
            } else {
                self.queue[job.context.tier.index()]
                    .get(&job.email)
                    .is_some_and(same_identity)
            };
            if !valid {
                job.cancel.cancel();
            }
        }
        if current.is_none() {
            if let Some(wake) = &mut self.wake {
                wake.current_started = true;
            }
        }
        if let (Some(previous), Some(current)) = (self.current.as_deref(), current) {
            if current != previous {
                self.pool_event(PoolEvent::Switch, now, unix);
                if let Some(next) = next {
                    self.raise(next, now, "switch", false);
                }
            }
        }
        self.current = current.map(str::to_owned);
        self.next = next.map(str::to_owned);
        self.fallback_due.get_or_insert(now + POOL_FALLBACK_MS);
    }

    fn observe_current(&mut self, row: &Json, email: &str, now: u64, unix: i64) {
        if row.bool_at("quota_retained") == Some(true) {
            // A failed read does not cross the threshold again or reschedule its retry.
            return;
        }
        let Some(quota) = AccountQuota::from_json(row) else {
            return;
        };
        let item = self.queue[Tier::Active.index()].get_mut(email).unwrap();
        let near = super::super::auto_limit::near_limit(&quota, unix);
        let crossed = near && !item.near;
        item.near = near;
        if crossed && self.wake.is_none() {
            item.due = item.due.min(now + 15_000);
            item.trigger = "near_limit";
            for next in self.queue[Tier::NextUp.index()].values_mut() {
                next.due = next.due.min(now + 3_000 + spread(&next.identity, 2_001));
                next.trigger = "near_limit";
            }
        }
    }

    fn pool_event(&mut self, event: PoolEvent, now: u64, unix: i64) {
        self.fallback_due = Some(now + POOL_FALLBACK_MS);
        for item in self.queue[Tier::Pool.index()].values_mut() {
            if let Some(due) = event
                .due(&item.identity, now, unix, item.success_at)
                .filter(|&due| due < item.due)
            {
                item.due = due;
                item.trigger = match event {
                    PoolEvent::Switch => "switch_pool",
                    PoolEvent::Panel => "panel_pool",
                    PoolEvent::Recover => "wake",
                };
            }
        }
    }

    fn fallback(&mut self, now: u64) {
        if self.fallback_due.is_none_or(|due| now < due) {
            return;
        }
        self.fallback_due = Some(now + POOL_FALLBACK_MS);
        if let Some(item) = self.queue[Tier::Pool.index()]
            .values_mut()
            .min_by_key(|item| (item.success_at, item.sampled))
        {
            if item.due > now {
                item.due = now;
                item.trigger = "fallback";
            }
        }
    }

    fn raise(&mut self, email: &str, now: u64, trigger: &'static str, detail: bool) {
        for tier in Tier::ALL {
            let index = tier.index();
            let Some(item) = self.queue[index].get_mut(email) else {
                continue;
            };
            if self.running[index].as_ref().is_none_or(|job| {
                job.email != email || job.identity != item.identity || job.cancel.is_cancelled()
            }) {
                let due = if tier == Tier::Pool {
                    self.wake.as_ref().map_or(now, |wake| {
                        wake.other_after + spread(&item.identity, 30_001)
                    })
                } else {
                    now
                };
                item.due = item.due.min(due);
                item.trigger = trigger;
            }
            item.detail |= detail;
        }
    }

    fn foreground(&mut self, names: Vec<String>, now: u64, all: bool) -> Result<Json> {
        let mut out = ok();
        out.set("accepted", (!names.is_empty()).into());
        if names.is_empty() {
            return Ok(out);
        }
        if let Some(batch) = self.foreground.as_ref().filter(|batch| batch.all) {
            out.set("operation_id", batch.id.as_str().into());
            return Ok(out);
        }
        let id = if let Some(job) = &self.foreground {
            job.id.clone()
        } else {
            token()?
        };
        if all {
            // Free the background slots for the explicit batch.
            self.cancel();
        } else {
            for name in &names {
                for job in self
                    .running
                    .iter()
                    .flatten()
                    .filter(|job| &job.email == name)
                {
                    if job.context.trigger != "manual_one" {
                        job.cancel.cancel();
                    }
                }
                self.raise(name, now, "manual_one", true);
            }
        }
        let job = self.foreground.get_or_insert_with(|| Foreground {
            id: id.clone(),
            waiting: HashSet::new(),
            failed: 0,
            failures: RefreshFailures::default(),
            updated: 0,
            completed: 0,
            all,
        });
        job.all |= all;
        job.waiting.extend(names);
        out.set("operation_id", id.into());
        Ok(out)
    }

    fn selected(&self, tier: Tier, now: u64) -> Option<String> {
        if self.suspended
            || self.running[tier.index()].is_some()
            || self
                .wake
                .as_ref()
                .is_some_and(|wake| !wake.ready(tier, now))
            || (tier == Tier::NextUp && now < self.next_floor)
        {
            return None;
        }
        self.queue.select(
            tier,
            now,
            |item| {
                (
                    item.due.min(item.resets.due().unwrap_or(NEVER)),
                    item.success_at,
                    item.sampled,
                )
            },
            |email| !self.running.iter().flatten().any(|job| &job.email == email),
        )
    }

    fn launch(&mut self, service: &Service, store: &Store, tier: Tier, email: String, now: u64) {
        let index = tier.index();
        let item = self.queue[index].get_mut(&email).unwrap();
        let manual = self
            .foreground
            .as_ref()
            .is_some_and(|job| !job.all && job.waiting.contains(&email));
        let trigger = if manual {
            "manual_one"
        } else if item
            .resets
            .due()
            .is_some_and(|due| due <= now && due <= item.due)
        {
            "window_reset"
        } else {
            item.trigger
        };
        let context = RefreshContext {
            tier,
            trigger,
            recovering: self.wake.is_some(),
        };
        let job = self.spawn(service, store, email.clone(), context, false, None);
        self.running[index] = job;
        let item = self.queue[index].get_mut(&email).unwrap();
        if self.running[index].is_none() {
            item.due = item.due.max(now + 1_000);
            item.resets.defer_until(now + 1_000);
            return;
        }
        item.sampled = Some(now);
        item.due = if tier == Tier::Active && item.near {
            now + NEAR_LIMIT_CADENCE_MS
        } else {
            tier.cadence().map_or(NEVER, |ms| now + ms)
        };
        if tier == Tier::Pool {
            self.fallback_due = Some(now + POOL_FALLBACK_MS);
        }
        item.trigger = "periodic";
        if tier == Tier::Active && self.running[index].is_some() {
            self.next_floor = if trigger == "switch" && self.wake.is_none() {
                now
            } else {
                now + 3_000 + spread(&item.identity, 2_001)
            };
            if let Some(wake) = &mut self.wake {
                if !wake.current_started {
                    wake.current_started = true;
                    wake.next_after = self.next_floor;
                    wake.other_after = wake.other_after.max(now + 60_000);
                    for item in self.queue[Tier::Pool.index()].values_mut() {
                        if item.due != NEVER {
                            item.due = item
                                .due
                                .max(wake.other_after + spread(&item.identity, 30_001));
                        }
                    }
                }
            }
        }
    }

    fn launch_foreground(&mut self, service: &Service, store: &Store, now: u64) {
        if self.suspended {
            return;
        }
        for slot in 0..self.running.len() {
            if self.running[slot].is_some() {
                continue;
            }
            let Some(batch) = &self.foreground else {
                return;
            };
            let Some((tier, email)) = Tier::ALL.iter().find_map(|&tier| {
                self.queue[tier.index()]
                    .iter()
                    .filter(|(email, _)| {
                        batch.waiting.contains(*email)
                            && !self
                                .running
                                .iter()
                                .flatten()
                                .any(|job| &job.email == *email)
                    })
                    .min_by_key(|(email, item)| (item.success_at, *email))
                    .map(|(email, _)| (tier, email.clone()))
            }) else {
                break;
            };
            let context = RefreshContext {
                tier,
                trigger: "manual_all",
                recovering: false,
            };
            self.running[slot] =
                self.spawn(service, store, email.clone(), context, false, Some(slot));
            if self.running[slot].is_some() {
                let item = self.queue[tier.index()].get_mut(&email).unwrap();
                item.sampled = Some(now);
                item.due = if tier == Tier::Active && item.near {
                    now + NEAR_LIMIT_CADENCE_MS
                } else {
                    tier.cadence().map_or(NEVER, |ms| now + ms)
                };
            } else if let Some(batch) = &mut self.foreground {
                batch.finish(&email, Some(RefreshFailure::Other));
            }
        }
    }

    fn spawn(
        &self,
        service: &Service,
        store: &Store,
        email: String,
        context: RefreshContext,
        details: bool,
        foreground_slot: Option<usize>,
    ) -> Option<Running> {
        let current = store.current_account().as_deref() == Some(&email);
        let identity = usage::key(store, &email).unwrap_or_default();
        let path = if current {
            store.auth_path().to_path_buf()
        } else {
            store.snapshot_path(&email).ok()?
        };
        let credential = store.raw_fingerprint(&path);
        let state = service.quota_state.as_ref()?.clone();
        let http = self.http.clone();
        let clock = self.clock.clone();
        let cancel = CancelFlag::new();
        let worker_cancel = cancel.clone();
        let worker_email = email.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(format!("nx-quota-{}", context.tier.index()))
            .spawn(move || {
                let net = QuotaNet::new(&*http, &*clock, &state).scheduled(context);
                let net = if let Some(slot) = foreground_slot {
                    net.foreground(slot)
                } else {
                    net
                };
                let mut delivered_credential = None;
                let data = if details {
                    net.reset_details(&worker_email, current, &worker_cancel)
                } else {
                    net.query_with_delivery(
                        &worker_email,
                        current,
                        QueryMode::Preflight,
                        Some(&worker_cancel),
                        &mut delivered_credential,
                    )
                };
                let _ = tx.send(Delivery {
                    credential: delivered_credential.or(credential),
                    data,
                });
            })
            .ok()?;
        Some(Running {
            email,
            identity,
            generation: self.generation,
            context,
            cancel,
            rx,
        })
    }

    fn accepted(&self, store: &Store, job: &Running, delivery: &Delivery) -> bool {
        let current = store.current_account().as_deref() == Some(&job.email);
        let credential = if current {
            store.raw_fingerprint(store.auth_path())
        } else {
            store
                .snapshot_path(&job.email)
                .ok()
                .and_then(|path| store.raw_fingerprint(&path))
        };
        job.generation == self.generation
            && !job.cancel.is_cancelled()
            && delivery.credential == credential
            && usage::key(store, &job.email).as_deref().unwrap_or_default() == job.identity
    }

    fn complete(&mut self, service: &mut Service, store: &Store, slot: usize, now: u64, unix: i64) {
        let Some(job) = &self.running[slot] else {
            return;
        };
        let delivery = match job.rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let job = self.running[slot].take().unwrap();
        let explicit = job.context.trigger == "manual_all";
        let tier = if explicit {
            Tier::ALL
                .into_iter()
                .find(|tier| self.queue[tier.index()].contains_key(&job.email))
                .unwrap_or(job.context.tier)
        } else {
            job.context.tier
        };
        let index = tier.index();
        let Some(data) = delivery
            .filter(|delivery| self.accepted(store, &job, delivery))
            .map(|delivery| delivery.data)
        else {
            if explicit && job.generation == self.generation && !job.cancel.is_cancelled() {
                if let Some(batch) = &mut self.foreground {
                    batch.finish(&job.email, Some(RefreshFailure::Other));
                }
            }
            if let Some(item) = self.queue[index]
                .get_mut(&job.email)
                .filter(|item| item.identity == job.identity)
            {
                if job.generation == self.generation {
                    item.due = item.due.min(now + 1_000);
                    item.resets.defer_until(now + 1_000);
                }
            }
            return;
        };
        let success = data.bool_at("ok") == Some(true);
        let temporary = usage::transient(&data);
        let retained = service.record_quota(store, &job.email, data.clone());
        let item = self.queue[index].get_mut(&job.email);
        if let Some(item) = item {
            if success {
                item.success_at = data.int_at("fetched_at");
            }
            if data.str_at("error_code") == Some("deferred") && !explicit {
                item.due = now + 1_000;
                item.resets.defer_until(item.due);
                return;
            }
            let retry_due = data
                .int_at("retry_at")
                .filter(|&retry| retry > unix)
                .map(|retry| now + (retry - unix) as u64 * 1_000);
            if let Some(sent_at) = data.int_at("quota_sent_at") {
                item.resets.settled(sent_at);
            } else {
                item.resets.defer_until(retry_due.unwrap_or(now + 60_000));
            }
            if let Some(due) = retry_due {
                if data.bool_at("policy_shortcut") == Some(true) {
                    item.due = due.max(now + 1_000);
                } else if tier != Tier::Pool {
                    item.due = item.due.max(due);
                }
            }
            if std::mem::take(&mut item.detail) && (success || retained) {
                self.details_pending.insert(job.email.clone());
            }
        }
        if let Some(state) = &service.quota_state {
            let result = data
                .get("error_code")
                .filter(|code| !code.is_null())
                .cloned()
                .unwrap_or_else(|| "ok".into());
            state.diagnose(
                &job.email,
                job.context,
                Json::object([
                    (
                        "round",
                        data.get("quota_round").cloned().unwrap_or(Json::Null),
                    ),
                    ("phase", "delivery".into()),
                    ("result", result),
                    (
                        "request_sent",
                        data.bool_at("request_sent").unwrap_or(false).into(),
                    ),
                    ("retained_snapshot", retained.into()),
                    (
                        "policy_shortcut",
                        data.bool_at("policy_shortcut").unwrap_or(false).into(),
                    ),
                ]),
            );
        }
        if !explicit
            && tier == Tier::Active
            && temporary
            && data.bool_at("request_sent") == Some(true)
        {
            if let Some(wake) = &mut self.wake {
                let delay = NETWORK_PROBE[wake.probe];
                wake.probe = (wake.probe + 1).min(NETWORK_PROBE.len() - 1);
                wake.current_started = false;
                wake.stable_since = None;
                wake.next_probe = now + delay.saturating_sub(2_000);
                if let Some(item) = self.queue[index].get_mut(&job.email) {
                    item.due = now + delay;
                    item.trigger = "wake";
                }
            }
        }
        if let Some(manual) = &mut self.foreground {
            if explicit || !manual.all {
                manual.finish(
                    &job.email,
                    (!success).then(|| RefreshFailure::from_result(&data)),
                );
            }
        }
        self.next_roster = 0;
        service.bump_revision();
    }

    fn poll_details(&mut self, service: &mut Service, store: &Store, blocked: bool) {
        if let Some(job) = &self.details {
            let delivery = match job.rx.try_recv() {
                Ok(value) => Some(value),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            let job = self.details.take().unwrap();
            if let Some(delivery) = delivery.filter(|delivery| self.accepted(store, &job, delivery))
            {
                if service.record_quota_details(store, &job.email, &delivery.data) {
                    service.bump_revision();
                }
            }
        }
        if blocked || self.suspended || self.recovering() {
            return;
        }
        let Some(email) = self.details_pending.iter().next().cloned() else {
            return;
        };
        self.details_pending.remove(&email);
        let tier = Tier::ALL
            .into_iter()
            .find(|tier| self.queue[tier.index()].contains_key(&email));
        if let Some(tier) = tier {
            self.details = self.spawn(
                service,
                store,
                email,
                RefreshContext {
                    tier,
                    trigger: "details",
                    recovering: false,
                },
                true,
                None,
            );
        }
    }
}

impl Service {
    pub fn enable_quota_schedule(&mut self) {
        self.extra.quota_jobs.get_or_insert_with(QuotaJobs::default);
    }

    pub(in crate::service) fn quota_refreshing(&self) -> bool {
        self.extra
            .quota_jobs
            .as_ref()
            .is_some_and(QuotaJobs::active)
    }

    pub(in crate::service) fn quota_pending(&self, email: &str) -> bool {
        self.extra.quota_jobs.as_ref().is_some_and(|jobs| {
            jobs.foreground
                .as_ref()
                .is_some_and(|job| job.waiting.contains(email))
                || jobs
                    .running
                    .iter()
                    .flatten()
                    .any(|job| job.email == email && !job.cancel.is_cancelled())
        })
    }

    pub(in crate::service) fn quota_recovering(&self) -> bool {
        self.extra
            .quota_jobs
            .as_ref()
            .is_some_and(QuotaJobs::recovering)
    }

    pub(in crate::service) fn full_refresh_running(&self) -> bool {
        self.extra
            .quota_jobs
            .as_ref()
            .and_then(|jobs| jobs.foreground.as_ref())
            .is_some_and(|batch| batch.all)
    }

    pub(in crate::service) fn pause_full_refresh_for_switch(&mut self) {
        if let Some(jobs) = &mut self.extra.quota_jobs {
            // Keep the batch and its completed rows. Fence in-flight deliveries and
            // rebuild the roster before the remaining queries resume after the switch.
            jobs.cancel();
            jobs.next_roster = 0;
        }
    }

    pub(in crate::service) fn stop_quota_schedule(&mut self) {
        if let Some(jobs) = &mut self.extra.quota_jobs {
            jobs.cancel();
        }
    }

    pub(crate) fn quota_environment(&mut self, power: Option<bool>, changed: bool, opened: bool) {
        let Some(mut jobs) = self.extra.quota_jobs.take() else {
            return;
        };
        let now = self.ports.clock.monotonic_ms();
        let unix = self.ports.clock.now_unix();
        if power == Some(false) {
            jobs.suspended = true;
            jobs.cancel();
        } else if power == Some(true) || changed && !jobs.suspended {
            jobs.restore(now, unix);
        }
        if opened {
            self.quota_roster(&mut jobs, now, unix);
            if let Some(email) = jobs.current.clone() {
                if jobs.queue[Tier::Active.index()]
                    .get(&email)
                    .is_some_and(|item| {
                        item.success_at
                            .is_none_or(|stamp| unix.saturating_sub(stamp) >= 60)
                    })
                {
                    jobs.raise(&email, now, "panel", false);
                }
            }
            jobs.pool_event(PoolEvent::Panel, now, unix);
        }
        self.extra.quota_jobs = Some(jobs);
    }

    fn quota_roster(&self, jobs: &mut QuotaJobs, now: u64, unix: i64) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let mut accounts = self.public_accounts();
        let current = store.current_account();
        let (recommended, _, order, _) = self.relay_view(&accounts, current.as_deref());
        let excluded = self
            .settings
            .get("auto_relay_excluded")
            .and_then(Json::as_array)
            .unwrap_or_default();
        let eligible = |name: &str| {
            Some(name) != current.as_deref()
                && !excluded.iter().any(|item| item.as_str() == Some(name))
        };
        let mut next = recommended
            .as_str()
            .filter(|email| eligible(email))
            .or_else(|| {
                order
                    .as_array()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(Json::as_str)
                    .find(|email| eligible(email))
            })
            .map(str::to_owned);
        if let Some(previous) = jobs.next.as_deref().filter(|email| eligible(email)) {
            if jobs.current == current
                && self
                    .settings
                    .str_at("relay_pick")
                    .is_none_or(|pick| pick == previous)
                && accounts.as_array().unwrap_or_default().iter().any(|row| {
                    row.str_at("email") == Some(previous)
                        && row.bool_at("quota_retained") == Some(true)
                        && row.int_at("quota_failures").unwrap_or(0) < 3
                })
            {
                next = Some(previous.to_owned());
            }
        }
        if let Json::Array(rows) = &mut accounts {
            for row in rows
                .iter_mut()
                .filter(|row| row.str_at("identity_key").is_none())
            {
                if let Some(key) = row
                    .str_at("email")
                    .and_then(|email| usage::key(store, email))
                {
                    row.set("identity_key", key.into());
                }
            }
        }
        jobs.reconcile(&accounts, current.as_deref(), next.as_deref(), now, unix);
    }

    pub(in crate::service) fn enqueue_quota(
        &mut self,
        accounts: Vec<String>,
        all: bool,
        foreground: bool,
    ) -> Result<Json> {
        let Some(mut jobs) = self.extra.quota_jobs.take() else {
            return Err("network_unavailable");
        };
        let result = (|| {
            if foreground && self.active_operations() != 0 && jobs.foreground.is_none() {
                return Err("busy");
            }
            let now = self.ports.clock.monotonic_ms();
            self.quota_roster(&mut jobs, now, self.ports.clock.now_unix());
            if !foreground {
                for name in accounts {
                    let pool = all && jobs.queue[Tier::Pool.index()].contains_key(&name);
                    jobs.raise(
                        &name,
                        now,
                        if pool { "manual_pool" } else { "manual" },
                        !all,
                    );
                }
                return Ok(ok());
            }
            let response = jobs.foreground(accounts, now, all)?;
            if let Some(job) = &jobs.foreground {
                self.extra.operation = Some(job.status());
            }
            Ok(response)
        })();
        self.extra.quota_jobs = Some(jobs);
        self.poll_quota_schedule(super::super::quota_network_online);
        result
    }

    pub(in crate::service) fn poll_quota_schedule(&mut self, online: impl FnOnce() -> bool) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let Some(mut jobs) = self.extra.quota_jobs.take() else {
            return;
        };
        let now = self.ports.clock.monotonic_ms();
        let unix = self.ports.clock.now_unix();
        if jobs.last_tick.is_some_and(|(previous, stamp)| {
            now.saturating_sub(previous) >= 30_000 || unix.saturating_sub(stamp) >= 30
        }) && !jobs.suspended
        {
            jobs.restore(now, unix);
        }
        jobs.last_tick = Some((now, unix));
        jobs.observe_network(now, online);
        let blocked = self.quitting || self.switching() || self.login_flow.borrow().is_some();
        if blocked && !jobs.blocked {
            jobs.cancel();
        }
        if !blocked && jobs.blocked {
            jobs.next_roster = 0;
            if let Some(email) = jobs.current.clone() {
                jobs.raise(&email, now, "credentials_changed", false);
            }
        }
        jobs.blocked = blocked;
        if !blocked && now >= jobs.next_roster {
            self.quota_roster(&mut jobs, now, unix);
            jobs.next_roster = now + 250;
        }
        for slot in 0..jobs.running.len() {
            jobs.complete(self, &store, slot, now, unix);
        }
        if let Some(job) = &mut jobs.foreground {
            let missing: Vec<_> = job
                .waiting
                .iter()
                .filter(|email| !jobs.queue.iter().any(|queue| queue.contains_key(*email)))
                .cloned()
                .collect();
            for email in missing {
                job.finish(&email, Some(RefreshFailure::MissingSnapshot));
            }
        }
        let full_batch = jobs.foreground.as_ref().is_some_and(|job| job.all);
        if full_batch && !blocked {
            jobs.launch_foreground(self, &store, now);
        }
        if let Some(job) = &jobs.foreground {
            if job.waiting.is_empty() {
                let job = jobs.foreground.take().unwrap();
                self.extra.operation = None;
                self.extra.result = Some(Json::object([
                    ("id", job.id.into()),
                    ("ok", (job.failed == 0 || job.updated > 0).into()),
                    ("failed", Json::Int(job.failed as i64)),
                    ("completed", Json::Int(job.completed as i64)),
                    ("updated", Json::Int(job.updated as i64)),
                    ("failure_reason", job.failures.reason()),
                    (
                        "quota_waiting",
                        (job.updated == 0 && job.failed == 0).into(),
                    ),
                ]));
                self.bump_revision();
            } else {
                self.extra.operation = Some(job.status());
            }
        }
        if !blocked && !full_batch {
            jobs.fallback(now);
            for tier in [Tier::Active, Tier::NextUp] {
                if let Some(email) = jobs.selected(tier, now) {
                    if let Some(low) = &jobs.running[Tier::Pool.index()] {
                        low.cancel.cancel();
                    }
                    jobs.launch(self, &store, tier, email, now);
                }
            }
            let busy_high = jobs.running[..Tier::Pool.index()]
                .iter()
                .any(Option::is_some);
            let low_allowed = self
                .quota_state
                .as_ref()
                .is_some_and(|state| state.low_ready_at(now) <= now);
            let automatic_busy = self
                .extra
                .jobs
                .source_priority
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
                || self.auto_limit.as_ref().is_some_and(|watch| watch.busy());
            if automatic_busy {
                if let Some(low) = &jobs.running[Tier::Pool.index()] {
                    low.cancel.cancel();
                }
            }
            if !busy_high && low_allowed && !automatic_busy {
                if let Some(email) = jobs.selected(Tier::Pool, now) {
                    jobs.launch(self, &store, Tier::Pool, email, now);
                }
            }
            if !busy_high
                && jobs
                    .wake
                    .as_ref()
                    .is_some_and(|wake| wake.ready(Tier::Pool, now))
            {
                jobs.wake = None;
            }
        }
        jobs.poll_details(self, &store, blocked || full_batch);
        self.extra.quota_jobs = Some(jobs);
    }
}
