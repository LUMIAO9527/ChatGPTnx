//! Require opt-in and confirmed exhaustion. Only a proven failed turn may be replayed.
use super::{Json, QuotaNet, QuotaState, Service, Store};
use crate::{
    desktop_resume,
    ports::{Clock, NativeProcess, SystemClock},
    quota_net::{QueryMode, WinHttpPort},
};
use nx_vault::{
    credential::credential_facts,
    quota::{automatic_targets, AccountQuota},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) struct Watcher {
    due: Instant,
    job: Option<JoinHandle<Option<Plan>>>,
    cancelled: Arc<AtomicBool>,
}
impl Watcher {
    pub(super) fn new() -> Self {
        Self {
            due: Instant::now(),
            job: None,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(in crate::service) fn busy(&self) -> bool {
        self.job.is_some() && !self.cancelled.load(Ordering::Acquire)
    }
    pub(super) fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::Release)
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.cancel()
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
fn bot_trigger(store: &Store, now: i64, digest: &str) -> Option<Json> {
    let ledger =
        nx_continuation::store::ContinuationStore::open(store.data_dir(), now as f64).ok()?;
    crate::OrcaRead::system()
        .with_store_dir(store.data_dir())
        .bot_limit_trigger(store.codex_home(), &ledger, now, digest, None)
}
fn prepare(store: Store, cancel: Arc<AtomicBool>) -> Option<Plan> {
    let now = SystemClock.now_unix();
    let settings = policy(&store)?;
    let before = credential_facts(store.auth_path())?;
    let from = before.email?;
    let mut list = store.read_accounts().ok()?;
    let picked = settings.str_at("relay_pick");

    let excluded = settings
        .get("auto_relay_excluded")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    if !list.contains(&from) || excluded.contains(&from) || cancel.load(Ordering::Acquire) {
        return None;
    }
    let trigger = if settings.bool_at("task_continuation") == Some(true) {
        desktop_resume::capture(&store, &NativeProcess, now, &before.digest)
            .pop()
            .or_else(|| bot_trigger(&store, now, &before.digest))
    } else {
        None
    };
    // Without a failed turn, probe only after a recent identity-bound refresh indicates exhaustion.
    if trigger.is_none() {
        let doc = nx_vault::settings::read_state(&store.state_path()).ok()?;
        let id = super::operations::usage::key(&store, &from)?;
        let cached = doc
            .get_path(&["cache", "accounts"])?
            .as_array()?
            .iter()
            .find(|v| v.str_at("email") == Some(&from) && v.str_at("identity_key") == Some(&id))?;
        exhausted(cached, &from, now)?;
    }
    let trigger = trigger.unwrap_or(Json::Null);
    if !desktop_resume::switch_idle(store.codex_home(), now, &NativeProcess, &trigger)
        || crate::account_switch::journal_requires_recovery(&store).unwrap_or(true)
    {
        return None;
    }
    let state = QuotaState::new(store.clone());
    let net = QuotaNet::new(&WinHttpPort, &SystemClock, &state);
    let source = exhausted(
        &net.query(&from, true, QueryMode::Preflight, None),
        &from,
        now,
    )?;
    let mut until = source
        .relay_exhaustion()
        .iter()
        .map(|w| w.resets_at as i64)
        .min()?
        .min(now + 90);
    let mut quotas = vec![source];
    // Rank fresh identity-bound snapshots exactly as in the panel. Revalidate
    // each candidate against its current credential before committing.
    let doc = nx_vault::settings::read_state(&store.state_path()).ok()?;
    let mut known = quotas.clone();
    for row in doc
        .get_path(&["cache", "accounts"])
        .and_then(Json::as_array)
        .unwrap_or_default()
    {
        let Some(q) = AccountQuota::from_json(row) else {
            continue;
        };
        if q.email != from
            && list.contains(&q.email)
            && row.str_at("identity_key").is_some_and(|id| {
                super::operations::usage::key(&store, &q.email).as_deref() == Some(id)
            })
        {
            known.push(q)
        }
    }
    let ordered = automatic_targets(
        &known,
        Some(&from),
        &excluded,
        picked,
        false,
        now as f64,
        None,
    );
    list.sort_by_key(|email| {
        ordered
            .iter()
            .position(|e| e == email)
            .unwrap_or(usize::MAX)
    });
    let prefer_pro = quotas[0].relay_plan() == "pro";
    let mut hashes = std::collections::HashMap::new();
    for email in list {
        if cancel.load(Ordering::Acquire) || SystemClock.now_unix() >= until {
            return None;
        }
        // Do not spend a verified fallback's remaining validity on another probe.
        if quotas.len() > 1 {
            let timeout = settings
                .int_at("query_timeout")
                .unwrap_or(crate::quota_net::DEFAULT_QUERY_TIMEOUT_SECONDS as i64)
                .clamp(5, 180);
            if SystemClock.now_unix() + timeout + 5 >= until {
                break;
            }
        }
        if email == from || excluded.contains(&email) {
            continue;
        }
        let Some(path) = store.snapshot_path(&email).ok() else {
            continue;
        };
        let Some(auth) = credential_facts(&path) else {
            continue;
        };
        if auth.email.as_ref() != Some(&email) || auth.account_key == before.account_key {
            continue;
        }
        let result = net.query(&email, false, QueryMode::Preflight, None);
        let Some(q) = AccountQuota::from_json(&result) else {
            continue;
        };
        if result.bool_at("identity_verified") == Some(true)
            && q.email == email
            && q.paid_target(SystemClock.now_unix() as f64)
            && credential_facts(&path).is_some_and(|f| f.digest == auth.digest)
        {
            hashes.insert(email, auth.digest);
            quotas.push(q);
            // A second network request can outlive the first candidate's
            // verified quota. Stop as soon as the relay policy accepts one.
            if (!prefer_pro || quotas.last()?.relay_plan() == "pro")
                && !automatic_targets(
                    &quotas,
                    Some(&from),
                    &excluded,
                    picked,
                    false,
                    SystemClock.now_unix() as f64,
                    None,
                )
                .is_empty()
            {
                break;
            }
        }
    }
    let to = automatic_targets(
        &quotas,
        Some(&from),
        &excluded,
        settings.str_at("relay_pick"),
        false,
        SystemClock.now_unix() as f64,
        None,
    )
    .into_iter()
    .next()?;
    let target = hashes.remove(&to)?;
    let q = quotas.iter().find(|q| q.email == to)?;
    until = until.min(q.windows.iter().map(|w| w.resets_at as i64).min()?);
    Some(Plan {
        from,
        to,
        before: before.digest,
        target,
        until,
        settings,
        trigger,
    })
}
impl Service {
    pub(super) fn poll_limit(&mut self) -> bool {
        if self.settings.bool_at("auto_relay") != Some(true)
            || self.quitting
            || self.active_operations() != 0
        {
            return false;
        }
        let (Some(w), Some(store)) = (&mut self.auto_limit, self.store.clone()) else {
            return false;
        };
        if w.job.as_ref().is_some_and(|j| !j.is_finished()) {
            return true;
        }
        if let Some(job) = w.job.take() {
            if let Ok(Some(p)) = job.join() {
                let now = SystemClock.now_unix();
                if !w.cancelled.load(Ordering::Acquire)
                    && now < p.until
                    && policy(&store).as_ref() == Some(&p.settings)
                    && store
                        .read_accounts()
                        .is_ok_and(|a| a.contains(&p.to) && a.contains(&p.from))
                    // The transaction checks the exact Bot session under the switch lock.
                    && (p.trigger.is_null() && desktop_resume::idle(store.codex_home(),now) || p.trigger.str_at("bot_proof")==Some("live_system_v1") ||
                        !p.trigger.is_null() && desktop_resume::idle(store.codex_home(),now) &&
                        desktop_resume::capture(&store, &*self.ports.process, now, &p.before)
                            .iter()
                            .any(|r| {
                                r.str_at("thread_id") == p.trigger.str_at("thread_id")
                                    && r.str_at("turn_id") == p.trigger.str_at("turn_id")
                            })
                    )
                {
                    w.due = Instant::now() + Duration::from_secs(60);
                    if p.trigger.is_null() {
                        let request = crate::account_switch::SwitchRequest::auto(
                            &p.from, &p.to, &p.before, &p.target, p.until,
                        );
                        self.execute_switch_operation(request, "auto");
                        return true;
                    }
                    let mut request = crate::account_switch::SwitchRequest::auto_limit(
                        &p.from, &p.to, &p.before, &p.target, p.until,
                    );
                    request.events = Some(vec![p.trigger]);
                    self.execute_switch_operation(request, "auto-limit");
                    return true;
                }
            }
        }
        if Instant::now() >= w.due {
            w.due = Instant::now() + Duration::from_secs(20);
            w.cancelled = Arc::new(AtomicBool::new(false));
            let token = w.cancelled.clone();
            w.job = std::thread::Builder::new()
                .name("nx-limit-check".into())
                .spawn(move || prepare(store, token))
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
}
