use super::*;
use crate::{
    login::CancelFlag,
    ports::SystemClock,
    quota_net::{QueryMode, QuotaNet, QuotaState, WinHttpPort},
};
use nx_vault::{credential::credential_facts, quota::AccountQuota};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
struct Reply {
    name: String,
    key: String,
    usage: bool,
    data: Json,
}
struct Recovery {
    request: Json,
    source: String,
    target: String,
    until: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_contention_distinguishes_query_from_other_operations() {
        let mut service = Service::new();
        assert_eq!(service.query_conflict(), None);
        let (_tx, rx) = mpsc::channel();
        service.extra.operation = Some(Json::object([("kind", Json::from("refresh"))]));
        service.extra.jobs.rx = Some(rx);
        assert_eq!(service.query_conflict(), Some("refresh_in_progress"));
        service.extra.jobs.background = true;
        assert_eq!(service.query_conflict(), Some("refresh_in_progress"));
        service.begin_operation("switch", None);
        assert_eq!(service.query_conflict(), Some("busy"));
        service.stop_queries();
        assert_eq!(service.query_conflict(), Some("busy"));
    }
}
#[derive(Default)]
pub(in crate::service) struct Worker {
    rx: Option<mpsc::Receiver<Reply>>,
    cancel: CancelFlag,
    full_refresh: bool,
    pub(in crate::service) source_priority: Arc<AtomicUsize>,
    failed: usize,
    completed: usize,
    recovery: Option<std::thread::JoinHandle<Option<Recovery>>>,
    due: Option<Instant>,
    refresh_due: Option<Instant>,
    scheduled: Vec<String>,
    pub(in crate::service) background: bool,
}
fn verify(s: Store, request: Json, cancel: CancelFlag) -> Option<Recovery> {
    let origin = request.str_at("origin")?;
    let name = request.str_at("email")?;
    let source = credential_facts(s.auth_path())?;
    let target = credential_facts(&s.snapshot_path(name).ok()?)?;
    if origin == name
        || source.email.as_deref() != Some(origin)
        || target.email.as_deref() != Some(name)
        || source.account_key == target.account_key
    {
        return None;
    }
    let state = QuotaState::new(s);
    let net = QuotaNet::new(&WinHttpPort, &SystemClock, &state);
    let data = net.query(name, false, QueryMode::Preflight, Some(&cancel));
    let quota = AccountQuota::from_json(&data)?;
    use crate::ports::Clock;
    let now = SystemClock.now_unix();
    if quota.email != name
        || data.bool_at("identity_verified") != Some(true)
        || !quota.paid_target(now as f64)
    {
        return None;
    }
    let until = quota
        .windows
        .iter()
        .map(|w| w.resets_at as i64)
        .min()?
        .min(now + 60);
    Some(Recovery {
        request,
        source: source.digest,
        target: target.digest,
        until,
    })
}
impl Service {
    pub(in crate::service) fn full_refresh_running(&self) -> bool {
        (self.extra.jobs.full_refresh || self.extra.jobs.background) && self.extra.jobs.rx.is_some()
    }

    pub(in crate::service) fn stop_queries(&mut self) {
        self.extra.jobs.cancel.cancel();
        self.extra.jobs.rx = None;
        self.extra.jobs.background = false;
        self.extra.operation = None
    }

    fn query_conflict(&self) -> Option<&'static str> {
        let active = self.active_operations();
        match (self.login_flow.is_some(), active) {
            (false, 0) => None,
            (false, 1) if self.extra.operation.is_some() && self.extra.jobs.rx.is_some() => {
                Some("refresh_in_progress")
            }
            _ => Some("busy"),
        }
    }

    pub(super) fn start_queries(
        &mut self,
        s: &Store,
        m: &str,
        mut accounts: Vec<String>,
        force: bool,
        full_refresh: bool,
    ) -> Result<Json> {
        if let Some(code) = self.query_conflict() {
            return Err(code);
        }
        let now = self.ports.clock.now_unix();
        if m == "get_usage_all" && !force {
            accounts.retain(|email| {
                !self.usage_results.get(email).is_some_and(|v| {
                    v.int_at("fetched_at")
                        .is_some_and(|t| (0..600).contains(&now.saturating_sub(t)))
                        && v.str_at("identity_key") == usage::key(s, email).as_deref()
                })
            })
        }
        let mut out = ok();
        out.set("accepted", (!accounts.is_empty()).into());
        if accounts.is_empty() {
            return Ok(out);
        }
        let priority = self.extra.jobs.source_priority.clone();
        let id = token()?;
        out.set("operation_id", Json::from(&id));
        let usage = matches!(m, "refresh_usage_scope" | "get_usage_all");
        let quota = m != "get_usage_all";
        let store = s.clone();
        let cancel = self.extra.jobs.cancel.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("nx-query".into())
            .spawn(move || {
                let state = QuotaState::new(store.clone());
                let net = QuotaNet::new(&WinHttpPort, &SystemClock, &state);
                for name in accounts {
                    for is_usage in [true, false] {
                        while full_refresh && priority.load(Ordering::Acquire) != 0 {
                            if cancel.is_cancelled() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        if cancel.is_cancelled() {
                            return;
                        }
                        if if is_usage { !usage } else { !quota } {
                            continue;
                        }
                        let key = usage::key(&store, &name).unwrap_or_default();
                        let current = store.current_account().as_deref() == Some(&name);
                        let data = if is_usage {
                            net.query_usage(&name, current, Some(&cancel))
                        } else {
                            net.refresh(&name, current, Some(&cancel))
                        };
                        if tx
                            .send(Reply {
                                name: name.clone(),
                                key,
                                usage: is_usage,
                                data,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            })
            .map_err(|_| "worker_failed")?;
        self.extra.operation = Some(Json::object([
            ("id", id.into()),
            ("kind", if usage { "usage" } else { "refresh" }.into()),
            (
                "phase",
                match (usage, quota) {
                    (true, true) => "正在刷新用量和额度…",
                    (true, false) => "正在刷新用量…",
                    _ => "正在刷新账号状态…",
                }
                .into(),
            ),
        ]));
        self.extra.jobs.rx = Some(rx);
        self.extra.jobs.full_refresh = full_refresh;
        self.extra.jobs.failed = 0;
        self.extra.jobs.completed = 0;
        Ok(out)
    }
    pub(in crate::service) fn poll_queries(&mut self) -> bool {
        if self.quitting || self.bot_resume.is_none() {
            return false;
        }
        let Some(s) = self.store.clone() else {
            return false;
        };
        if self.extra.jobs.rx.is_none()
            && self.extra.operation.is_none()
            && self.login_flow.is_none()
            && !self.switching()
            && self.active_operations() == 0
            && self.updates.is_some()
        {
            let now = Instant::now();
            let due = self
                .extra
                .jobs
                .refresh_due
                .get_or_insert(now + Duration::from_secs(10));
            if now >= *due && self.extra.jobs.scheduled.is_empty() {
                *due = now
                    + Duration::from_secs(
                        self.settings
                            .int_at("poll_minutes")
                            .unwrap_or(10)
                            .clamp(1, 1440) as u64
                            * 60,
                    );
                let mut names = s.read_accounts().unwrap_or_default();
                let current = s.current_account();
                names.sort_by_key(|e| Some(e) == current.as_ref());
                self.extra.jobs.scheduled = names;
            }
            if !self.auto_limit.as_ref().is_some_and(|watch| watch.busy()) {
                if let Some(name) = self.extra.jobs.scheduled.pop() {
                    if s.read_accounts().is_ok_and(|a| a.contains(&name))
                        && self
                            .start_queries(&s, "refresh_all", vec![name], false, true)
                            .is_ok()
                    {
                        self.extra.jobs.background = true;
                    }
                }
            }
        }
        if let Some(rx) = self.extra.jobs.rx.as_ref() {
            match rx.try_recv() {
                Ok(v) => {
                    self.extra.jobs.completed += 1;
                    if !v.key.is_empty()
                        && usage::key(&s, &v.name).as_ref() == Some(&v.key)
                        && s.read_accounts().is_ok_and(|a| a.contains(&v.name))
                    {
                        if v.data.bool_at("ok") != Some(true) {
                            self.extra.jobs.failed += 1
                        }
                        if v.usage {
                            self.record_usage(&s, &v.name, v.data)
                        } else {
                            self.record_quota(&s, &v.name, v.data);
                        }
                    } else {
                        self.extra.jobs.failed += 1
                    }
                    self.bump_revision()
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.extra.jobs.rx = None;
                    if std::mem::take(&mut self.extra.jobs.background) {
                        self.extra.operation = None;
                        self.bump_revision();
                        return true;
                    }
                    let id = self
                        .extra
                        .operation
                        .take()
                        .and_then(|v| v.get("id").cloned())
                        .unwrap_or(Json::Null);
                    let failed = self.extra.jobs.failed;
                    self.extra.result = Some(Json::object([
                        ("id", id.clone()),
                        ("ok", (failed < self.extra.jobs.completed).into()),
                        ("failed", failed.into()),
                    ]));
                    if failed > 0 || self.extra.jobs.completed == 0 {
                        self.extra.error = Some(Json::object([
                            ("id", id),
                            ("message", "部分账号未能完成查询".into()),
                        ]))
                    }
                    self.bump_revision()
                }
                _ => {}
            }
            return true;
        }
        if self.login_flow.is_some() || self.active_operations() != 0 || self.switching() {
            return false;
        }
        if let Some(job) = self.extra.jobs.recovery.as_ref() {
            if !job.is_finished() {
                return true;
            }
            if let Some(v) = self
                .extra
                .jobs
                .recovery
                .take()
                .and_then(|j| j.join().ok().flatten())
            {
                let now = self.ports.clock.now_unix();
                if now < v.until
                    && self.relay_wait() == v.request
                    && crate::desktop_resume::idle(s.codex_home(), now)
                {
                    let from = v.request.str_at("origin").unwrap_or_default();
                    let to = v.request.str_at("email").unwrap_or_default();
                    if self
                        .switch_automatic(from, to, &v.source, &v.target, v.until, false)
                        .bool_at("ok")
                        == Some(true)
                    {
                        let _ = self.roster(&s, "cancel_relay_pick", to, None);
                    }
                }
            }
        }
        if self.extra.jobs.due.is_none_or(|t| Instant::now() >= t) {
            self.extra.jobs.due = Some(Instant::now() + Duration::from_secs(5));
            let request = self.relay_wait();
            if let (Some(origin), Some(target)) =
                (request.str_at("origin"), request.str_at("email"))
            {
                if let Some(current) = s.current_account() {
                    if current == target
                        || s.read_accounts()
                            .is_ok_and(|a| !a.iter().any(|n| n == target))
                    {
                        let _ = self.roster(&s, "cancel_relay_pick", target, None);
                    } else if current != origin {
                        let _ = update_state(&s, |state| {
                            if let Some(mut row) = state
                                .get("relay_wait")
                                .filter(|v| v.str_at("id") == request.str_at("id"))
                                .cloned()
                            {
                                row.set("origin", current.into());
                                state.set("relay_wait", row)
                            }
                            Ok(())
                        });
                    } else {
                        self.extra.jobs.due = Some(Instant::now() + Duration::from_secs(60));
                        let cancel = self.extra.jobs.cancel.clone();
                        self.extra.jobs.recovery =
                            Some(std::thread::spawn(move || verify(s, request, cancel)));
                        return true;
                    }
                }
            }
        }
        false
    }
}
