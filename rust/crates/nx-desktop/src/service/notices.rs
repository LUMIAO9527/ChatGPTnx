use super::{Json, Service};
use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};
#[derive(Default)]
pub(super) struct Notices {
    seen: HashSet<String>,
    queue: VecDeque<(&'static str, String, String, Option<(String, i64)>)>,
    next: Option<Instant>,
}
impl Notices {
    pub(super) fn record(
        &mut self,
        settings: &Json,
        email: &str,
        current: bool,
        row: &Json,
        now: i64,
    ) {
        let enabled = |k| settings.bool_at(k).unwrap_or(k != "notify_low");
        let who = email.split('@').next().unwrap_or_default();
        let mut send = |expiry: Option<i64>, kind: &'static str, key: String, msg: String| {
            if enabled(kind) && self.queue.len() < 32 && self.seen.insert(key.clone()) {
                self.queue.push_back((
                    kind,
                    email.to_owned(),
                    msg,
                    expiry.map(|ts| (nx_vault::sha256::digest_hex(key.as_bytes()), ts)),
                ))
            }
        };
        if row.bool_at("ok") != Some(true) {
            let code = match row.get("error_code") {
                Some(Json::Int(403)) => "查询被拒绝，请检查访问权限",
                Some(Json::Int(401)) => "登录已失效，请重新登录",
                _ if row.str_at("error_code") == Some("reauth_required") => {
                    "登录已失效，请重新登录"
                }
                _ => return,
            };
            send(
                None,
                "notify_credential",
                format!("{email}|{code}"),
                format!("{who} 的{code}。"),
            );
            return;
        }
        let Some(age) = row
            .number_at("fetched_at")
            .map(|v| now as f64 - v)
            .filter(|v| (0.0..=1800.0).contains(v))
        else {
            return;
        };
        let windows = row
            .get("windows")
            .and_then(Json::as_array)
            .unwrap_or_default();
        if current
            && age <= 600.0
            && windows
                .iter()
                .all(|w| w.number_at("resets_at").is_some_and(|t| t > now as f64))
            && windows
                .iter()
                .any(|w| w.number_at("used").is_some_and(|u| u >= 80.0))
        {
            let resets: Vec<_> = windows.iter().map(|w| w.number_at("resets_at")).collect();
            send(
                None,
                "notify_low",
                format!("{email}|{resets:?}"),
                "当前账号剩余额度不足，请打开面板查看下一棒。".into(),
            );
        }
        let Some(bank) = row
            .get("banked_resets")
            .filter(|b| b.int_at("available_count").unwrap_or_default() > 0)
        else {
            return;
        };
        for item in bank
            .get("items")
            .and_then(Json::as_array)
            .unwrap_or_default()
        {
            if item.str_at("status") != Some("available")
                || item.bool_at("expires_known") != Some(true)
            {
                continue;
            }
            let Some(expiry) = item.int_at("expires_at") else {
                continue;
            };
            let days = match expiry.saturating_sub(now) {
                1..=86400 => 1,
                86401..=259200 => 3,
                259201..=604800 => 7,
                _ => continue,
            };
            send(
                Some(expiry),
                "notify_reset_expiry",
                format!("{email}|{expiry}|{days}|{:?}", item.int_at("granted_at")),
                format!("{who} 的重置次数将在 {days} 天内到期。"),
            );
        }
    }
}
impl Service {
    pub(crate) fn deliver_notice(&mut self, notify: impl FnOnce(&str) -> bool) {
        let n = &mut self.notices;
        if n.next.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if let Some((kind, owner, message, reminder)) = n.queue.front() {
            let now = self.ports.clock.now_unix();
            let delivered = reminder.as_ref().is_some_and(|(key, expiry)| {
                *expiry <= now
                    || self
                        .store
                        .as_ref()
                        .and_then(|s| nx_vault::settings::read_state(&s.state_path()).ok())
                        .and_then(|state| state.get("reset_expiry_notices")?.int_at(key))
                        .is_some_and(|ts| ts > now)
            });
            let obsolete = *kind == "notify_low"
                && self
                    .store
                    .as_ref()
                    .and_then(|s| s.current_account())
                    .as_ref()
                    != Some(owner);
            if obsolete
                || delivered
                || !self.settings.bool_at(kind).unwrap_or(*kind != "notify_low")
            {
                n.queue.pop_front();
            } else if notify(message) {
                if let (Some(store), Some((key, expiry))) = (&self.store, reminder) {
                    let _ = super::operations::update_state(store, |state| {
                        let mut notices = state
                            .get("reset_expiry_notices")
                            .filter(|x| x.as_object().is_some())
                            .cloned()
                            .unwrap_or(Json::Object(vec![]));
                        if let Some(rows) = notices.as_object_mut() {
                            rows.retain(|(_, v)| v.as_i64().is_some_and(|ts| ts > now));
                            rows.truncate(499)
                        }
                        notices.set(key, Json::Int(*expiry));
                        state.set("reset_expiry_notices", notices);
                        Ok(())
                    });
                }
                n.queue.pop_front();
            }
            n.next = Some(Instant::now() + Duration::from_secs(8));
        }
    }
}
#[test]
fn low_requires_fresh_current_and_opt_in() {
    let mut n = Notices::default();
    let row =
        Json::parse(r#"{"ok":true,"fetched_at":100,"windows":[{"resets_at":2000,"used":81}]}"#)
            .unwrap();
    let settings = Json::object([("notify_low", true.into())]);
    n.record(&Json::Null, "a", true, &row, 120);
    n.record(&settings, "a", false, &row, 120);
    n.record(&settings, "a", true, &row, 900);
    assert!(n.queue.is_empty());
    for _ in 0..2 {
        n.record(&settings, "a", true, &row, 120);
    }
    assert_eq!(n.queue.len(), 1);
}
