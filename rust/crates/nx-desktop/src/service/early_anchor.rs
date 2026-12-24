use super::{Json, Service, Store};
use crate::{
    login::CancelFlag,
    ports::{Clock, HttpRequest, HttpResponse, NativeProcess, PortError, ProcessPort, SystemClock},
    quota_net::{send_early_anchor, QuotaNet, QuotaState, WinHttpPort, EARLY_ANCHOR_URL},
    vault_store::{credential_document, token_claims},
};
use nx_vault::{atomic, credential};
use std::{fs, io::Read, thread::JoinHandle};

const WINDOW: i64 = 18_000;
const RETRY: i64 = 30;

#[derive(Default)]
pub(super) struct Scheduler {
    job: Option<JoinHandle<()>>,
    cancel: CancelFlag,
    next: i64,
}

impl Scheduler {
    pub(super) fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Service {
    pub(super) fn poll_early_anchor(&mut self) {
        let enabled = self.settings.bool_at("early_anchor") == Some(true)
            && self
                .settings
                .get("early_anchor_accounts")
                .and_then(Json::as_array)
                .is_some_and(|accounts| !accounts.is_empty());
        let busy = self.quitting
            || self.recovery_needed
            || self.switching()
            || self.login_flow.borrow().is_some()
            || self.desktop_login.is_some()
            || self.active_operations() != 0;
        if busy || !enabled {
            self.early_anchor.cancel();
            return;
        }
        let Some(store) = self.store.clone() else {
            return;
        };
        let now = self.ports.clock.now_unix();
        let scheduler = &mut self.early_anchor;
        if scheduler.job.as_ref().is_some_and(|job| !job.is_finished()) || now < scheduler.next {
            return;
        }
        if let Some(job) = scheduler.job.take() {
            let _ = job.join();
        }
        scheduler.next = now.saturating_add(RETRY);
        scheduler.cancel = CancelFlag::new();
        let cancel = scheduler.cancel.clone();
        scheduler.job = std::thread::Builder::new()
            .name("nx-early-anchor".into())
            .spawn(move || {
                let current = || credential::credential_facts(store.auth_path());
                let Some(before) = current() else { return };
                let Some(active) = before.email.as_deref() else {
                    return;
                };
                if NativeProcess.chatgpt_running() != Ok(true) || cancel.is_cancelled() {
                    return;
                }
                let work = crate::desktop_resume::capture_for_switch(
                    true,
                    &store,
                    &NativeProcess,
                    SystemClock.now_unix(),
                    &before.digest,
                );
                let Some(turn) = work.iter().find(|row| {
                    row.str_at("failure_kind") == Some("manual_restart")
                        && row.str_at("desktop_parent").is_none()
                }) else {
                    return;
                };
                let Some(thread) = turn.str_at("thread_id") else {
                    return;
                };
                let Some(turn_id) = turn.str_at("turn_id") else {
                    return;
                };
                let still_working = || {
                    !cancel.is_cancelled()
                        && current().is_some_and(|facts| facts.digest == before.digest)
                        && NativeProcess.desktop_turn_active(thread, turn_id)
                };
                let state = QuotaState::new(store.clone());
                let net = QuotaNet::new(&WinHttpPort, &SystemClock, &state);
                for email in selected(&store, active).into_iter().take(100) {
                    if !still_working() {
                        break;
                    }
                    run(
                        &store,
                        &email,
                        active,
                        &SystemClock,
                        send_early_anchor,
                        &cancel,
                        |path, before, raw| {
                            net.early_anchor_quota(&email, path, before, raw, &cancel)
                        },
                        &still_working,
                    );
                }
            })
            .ok();
    }
}

fn selected(store: &Store, active: &str) -> Vec<String> {
    let Ok(state) = nx_vault::settings::read_state(&store.state_path()) else {
        return vec![];
    };
    let settings = nx_vault::settings::settings_from_state(&state);
    if settings.bool_at("early_anchor") != Some(true) {
        return vec![];
    }
    let accounts = store.read_accounts().unwrap_or_default();
    let exclusions = settings
        .get("auto_relay_excluded")
        .and_then(Json::as_array)
        .unwrap_or_default();
    settings
        .get("early_anchor_accounts")
        .and_then(Json::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(Json::as_str)
        .filter(|email| {
            !email.eq_ignore_ascii_case(active)
                && accounts.iter().any(|name| name == *email)
                && !exclusions.iter().any(|name| name.as_str() == Some(email))
        })
        .map(str::to_owned)
        .collect()
}

fn unopened_window(value: &Json, now: i64) -> Option<i64> {
    let rate = value.get("rate_limit")?;
    let five = rate.get("primary_window")?;
    let reset = five.int_at("reset_at")?;
    let week_safe = rate.get("secondary_window").is_none_or(|week| {
        week.is_null()
            || week
                .number_at("used_percent")
                .is_some_and(|used| (0.0..100.0).contains(&used))
    });
    (value.str_at("plan_type") == Some("plus")
        && rate.bool_at("allowed") == Some(true)
        && five.int_at("limit_window_seconds") == Some(WINDOW)
        && five.number_at("used_percent") == Some(0.0)
        && five.int_at("reset_after_seconds") == Some(WINDOW)
        && (1..=WINDOW + 60).contains(&reset.saturating_sub(now))
        && week_safe)
        .then_some(reset)
}

fn records(path: &std::path::Path) -> Option<Json> {
    atomic::assert_safe_path(path).ok()?;
    let mut file = match fs::File::open(path) {
        Ok(file) => file.take(2 * 1024 * 1024 + 1),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(Json::Object(vec![]))
        }
        Err(_) => return None,
    };
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    if text.len() > 2 * 1024 * 1024 {
        return None;
    }
    let data = Json::parse(&text).ok()?;
    data.as_object()?
        .iter()
        .all(|(_, value)| value.as_object().is_some())
        .then_some(data)
}

fn run(
    store: &Store,
    email: &str,
    active: &str,
    clock: &dyn Clock,
    send: impl FnOnce(&HttpRequest, &CancelFlag, &mut dyn FnMut()) -> Result<HttpResponse, PortError>,
    cancel: &CancelFlag,
    quota: impl FnOnce(&std::path::Path, &str, &[u8]) -> Option<Json>,
    still_working: &dyn Fn() -> bool,
) -> Option<()> {
    let path = store.snapshot_path(email).ok()?;
    let (raw, before) = store.read_credential_file_with_fingerprint(&path).ok()?;
    let doc = credential_document(&raw).ok()?;
    if doc.email != email
        || doc.workspace != doc.account_id
        || token_claims(&doc.document)
            .get_path(&["https://api.openai.com/auth", "chatgpt_plan_type"])
            .and_then(Json::as_str)
            != Some("plus")
        || !selected(store, active).iter().any(|name| name == email)
        || store.current_account().as_deref() != Some(active)
        || !still_working()
    {
        return None;
    }
    let record_path = store.data_dir().join("early-anchor.json");
    let key = credential::account_identity_key(&path, email);
    let reserved = |data: &Json, now| {
        data.get(&key).is_some_and(|row| {
            row.int_at("attempt_until")
                .or_else(|| row.int_at("until"))
                .or_else(|| row.int_at("reset_at"))
                .is_some_and(|until| until > now)
                && row.str_at("status") != Some("not_sent")
        })
    };
    if reserved(&records(&record_path)?, clock.now_unix()) {
        return None;
    }
    let result = quota(&path, &before, &raw)?;
    let now = clock.now_unix();
    let reset = unopened_window(&result, now)?;
    let mut gate = Some(nx_vault::exclusive_store_lock(store.snapshots_dir()).ok()?);
    if cancel.is_cancelled()
        || !still_working()
        || store.current_account().as_deref() != Some(active)
        || !selected(store, active).iter().any(|name| name == email)
        || store.raw_fingerprint(&path).as_deref() != Some(before.as_str())
        || crate::account_switch::journal_requires_recovery(store).unwrap_or(true)
    {
        return None;
    }
    let mut data = records(&record_path)?;
    if reserved(&data, now) {
        return None;
    }
    let mut body = Json::parse(r#"{"model":"gpt-6-luna","stream":true,"store":false,"input":[{"role":"user","type":"message","content":[{"type":"input_text","text":"Reply only OK."}]}],"tool_choice":"auto","parallel_tool_calls":false,"reasoning":{"effort":"low"}}"#).ok()?;
    body.set("prompt_cache_key", nx_vault::random_hex(16).into());
    let request = HttpRequest {
        method: "POST".into(),
        url: EARLY_ANCHOR_URL.into(),
        body: body.to_bytes().ok()?,
        headers: vec![
            (
                "Authorization".into(),
                format!("Bearer {}", doc.access_token),
            ),
            ("ChatGPT-Account-Id".into(), doc.account_id),
            (
                "User-Agent".into(),
                format!("ChatGPTnx/{}", crate::assets::PRODUCT_VERSION),
            ),
            ("Originator".into(), "ChatGPTnx".into()),
            ("Content-Type".into(), "application/json".into()),
            ("Accept".into(), "text/event-stream".into()),
        ],
    };
    data.set(
        &key,
        Json::object([
            ("status", "pending".into()),
            ("at", now.into()),
            ("attempt_until", reset.into()),
        ]),
    );
    atomic::atomic_replace(&record_path, &data.to_bytes().ok()?, true).ok()?;
    let mut dispatched = false;
    let result = send(&request, cancel, &mut || {
        dispatched = true;
        drop(gate.take());
    });
    drop(gate);
    let status = match result {
        Err(_) if !dispatched => "not_sent",
        Ok(reply) if reply.status == 200 => "sent",
        Ok(reply) if matches!(reply.status, 400 | 401 | 403 | 404 | 422 | 429) => "not_sent",
        _ => "uncertain",
    };
    let _gate = nx_vault::exclusive_store_lock(store.snapshots_dir()).ok()?;
    let mut data = records(&record_path)?;
    let entry = data.get_mut(&key)?;
    if entry.int_at("at") != Some(now) || entry.str_at("status") != Some("pending") {
        return None;
    }
    entry.set("status", status.into());
    atomic::atomic_replace(&record_path, &data.to_bytes().ok()?, true).ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{FakeClock, FakeHttp, HttpPort};
    use crate::quota_net::send_early_anchor_loopback;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::{Duration, Instant},
    };

    const ACTIVE: &str = "active@example.invalid";
    const STANDBY: &str = "standby@example.invalid";

    struct Fixture {
        root: std::path::PathBuf,
        store: Store,
        clock: FakeClock,
    }

    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("nx-early-anchor-{}", nx_vault::random_hex(8)));
            let store = Store::new(root.join("store"), root.join("codex")).unwrap();
            store.ensure_layout().unwrap();
            store.write_live_raw(Self::auth(ACTIVE).as_bytes()).unwrap();
            for email in [ACTIVE, STANDBY] {
                store
                    .write_snapshot(email, Self::auth(email).as_bytes())
                    .unwrap();
            }
            nx_vault::accounts::write_accounts(
                store.order_path(),
                &[ACTIVE.into(), STANDBY.into()],
            )
            .unwrap();
            Self {
                root,
                store,
                clock: FakeClock::new(100),
            }
        }

        fn auth(email: &str) -> String {
            let claims = Json::object([
                ("sub", email.into()),
                ("email", email.into()),
                (
                    "https://api.openai.com/auth",
                    Json::object([
                        ("chatgpt_account_id", email.into()),
                        ("chatgpt_plan_type", "plus".into()),
                    ]),
                ),
            ]);
            let claims = nx_vault::base64::encode_url_nopad(&claims.to_bytes().unwrap());
            format!(
                r#"{{"tokens":{{"account_id":"{email}","access_token":"fixture","id_token":"e30.{claims}.fixture"}}}}"#
            )
        }

        fn enable(&self) {
            super::super::operations::update_state(&self.store, |state| {
                state.set(
                    "settings",
                    Json::object([
                        ("early_anchor", true.into()),
                        ("early_anchor_accounts", Json::Array(vec![STANDBY.into()])),
                    ]),
                );
                Ok(())
            })
            .unwrap();
        }

        fn status(&self) -> String {
            let key = credential::account_identity_key(
                &self.store.snapshot_path(STANDBY).unwrap(),
                STANDBY,
            );
            records(&self.store.data_dir().join("early-anchor.json"))
                .unwrap()
                .get(&key)
                .unwrap()
                .str_at("status")
                .unwrap()
                .to_owned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn quota() -> Json {
        Json::parse(r#"{"plan_type":"plus","rate_limit":{"allowed":true,"primary_window":{"limit_window_seconds":18000,"reset_after_seconds":18000,"used_percent":0,"reset_at":18100},"secondary_window":{"used_percent":25}}}"#).unwrap()
    }

    #[test]
    fn preheat_dispatch_requires_opt_in_active_work_and_unopened_quota_and_is_deduplicated() {
        let fixture = Fixture::new();
        let http = FakeHttp::new();
        http.push_response(HttpResponse {
            status: 200,
            headers: vec![],
            body: vec![],
        });
        let cancel = CancelFlag::new();
        let attempt = |working, value| {
            run(
                &fixture.store,
                STANDBY,
                ACTIVE,
                &fixture.clock,
                |request, cancel, on_dispatch| {
                    http.send_quota(request, 1000, Some(cancel), on_dispatch)
                },
                &cancel,
                |_, _, _| value,
                &|| working,
            )
        };
        assert!(attempt(true, Some(quota())).is_none());
        fixture.enable();
        assert!(attempt(false, Some(quota())).is_none());
        assert!(attempt(true, None).is_none());
        let mut running = quota();
        running
            .get_mut("rate_limit")
            .unwrap()
            .get_mut("primary_window")
            .unwrap()
            .set("reset_after_seconds", 17_999.into());
        assert!(attempt(true, Some(running)).is_none());
        assert!(attempt(true, Some(quota())).is_some());
        assert_eq!(fixture.status(), "sent");
        assert!(attempt(true, Some(quota())).is_none());
        assert_eq!(http.requests().len(), 1);
        assert_eq!(http.requests()[0].method, "POST");
    }

    #[test]
    fn early_anchor_winhttp_rejected_request_can_retry_but_lost_post_is_deduplicated() {
        let fixture = Fixture::new();
        fixture.enable();
        let cancel = CancelFlag::new();
        let rejected = run(
            &fixture.store,
            STANDBY,
            ACTIVE,
            &fixture.clock,
            |request, cancel, _| {
                let mut rejected = request.clone();
                rejected
                    .headers
                    .push(("Host".into(), "unapproved.invalid".into()));
                let result = send_early_anchor(&rejected, cancel, &mut || {
                    panic!("invalid POST was dispatched")
                });
                assert!(matches!(result, Err(PortError::Invalid(_))));
                result
            },
            &cancel,
            |_, _, _| Some(quota()),
            &|| true,
        );
        assert!(rejected.is_some());
        assert_eq!(fixture.status(), "not_sent");

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "POST did not reach WinHTTP loopback"
                        );
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("{error:?}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            assert!(request_line.starts_with("POST /backend-api/codex/responses HTTP/"));
            let mut length = None;
            let mut authorization = false;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (key, value) = line.split_once(':').unwrap();
                if key.eq_ignore_ascii_case("content-length") {
                    length = Some(value.trim().parse().unwrap());
                }
                if key.eq_ignore_ascii_case("authorization") {
                    authorization = value.trim() == "Bearer fixture";
                }
            }
            assert!(authorization);
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();
            body // Drop the socket after receiving the complete POST without returning headers.
        });
        let attempted = run(
            &fixture.store,
            STANDBY,
            ACTIVE,
            &fixture.clock,
            |request, cancel, on_dispatch| {
                let result = send_early_anchor_loopback(request, port, cancel, on_dispatch);
                assert!(result.is_err());
                result
            },
            &cancel,
            |_, _, _| Some(quota()),
            &|| true,
        );
        assert!(attempted.is_some());
        let body = Json::parse_bytes(&server.join().unwrap()).unwrap();
        assert_eq!(body.bool_at("store"), Some(false));
        assert_eq!(body.bool_at("stream"), Some(true));
        assert_eq!(fixture.status(), "uncertain");
        assert!(run(
            &fixture.store,
            STANDBY,
            ACTIVE,
            &fixture.clock,
            |_, _, _| panic!("uncertain POST was retried"),
            &cancel,
            |_, _, _| panic!("uncertain POST was admitted again"),
            &|| true,
        )
        .is_none());
    }
}
