use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::{Duration, Instant};

use nx_desktop::mobile_http::{handle, Desktop, Direct, Mobile, Mode, Request, Response};
use nx_desktop::mobile_ws::{send, Frames, Listener};
use nx_vault::json::Json;

const ORIGIN: &str = "http://127.0.0.1:8767";
const HOST: &str = "127.0.0.1:8767";

#[derive(Default)]
struct FixtureDesktop {
    writes: usize,
    resume: bool,
    mismatch: bool,
    provider_refreshes: usize,
    inbox: Option<std::path::PathBuf>,
}
impl Desktop for FixtureDesktop {
    fn file_inbox(&self) -> Option<std::path::PathBuf> {
        self.inbox.clone()
    }
    fn snapshot(&mut self) -> Json {
        Json::parse(&format!(
            r#"{{"current":"alpha@example.invalid","accounts":[{{"email":"alpha@example.invalid","alias":"private@example.invalid","plan":"plus","windows":[{{"duration_mins":300,"used":20,"resets_at":1000}}]}},{{"email":"beta@example.invalid"}}],"settings":{{"task_continuation":{}}}}}"#,
            self.resume
        )).unwrap()
    }
    fn switch(&mut self, email: &str) -> Json {
        assert_eq!(email, "beta@example.invalid");
        self.writes += 1;
        Json::parse(r#"{"ok":true,"accepted":true}"#).unwrap()
    }
    fn refresh_provider(&mut self, id: &str) -> Json {
        assert_eq!(id, "0123456789abcdef0123456789abcdef");
        self.provider_refreshes += 1;
        Json::object([("ok", true.into())])
    }
    fn set_resume(&mut self, enabled: bool) -> Option<bool> {
        if !self.mismatch {
            self.resume = enabled;
        }
        Some(self.resume)
    }
}

mod service_regressions {
    use super::*;
    use nx_desktop::ports::{
        FakeClock, FakeFiles, FakeHttp, FakeOrcaRead, FakeProcess, FakeUi, HttpResponse, Ports,
    };
    use nx_desktop::relay_client::{encode, Client, Counters, Rejected, Slot, Wire};
    use nx_desktop::service::Service;
    use nx_desktop::vault_store::Store;
    use nx_desktop::webview_host::{DynamicWebView2Host, WebViewConfig, WebViewHost};
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(name: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("nx-mobile-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fake_ports(http: FakeHttp) -> Ports {
        Ports {
            clock: Box::new(FakeClock::new(1_700_000_000)),
            files: Box::new(FakeFiles::new()),
            process: Box::new(FakeProcess::new(false)),
            http: Box::new(http),
            orca: Box::new(FakeOrcaRead::new()),
            ui: Box::new(FakeUi::new()),
        }
    }

    fn remote(service: &mut Service, action: &str, payload: Json) -> Json {
        service
            .dispatch("remote_connection", &[Json::from(action), payload])
            .unwrap()
    }

    #[test]
    fn test_relay_action_reports_steps_or_structured_error() {
        let http = FakeHttp::new();
        let mut service = Service::with_ports(fake_ports(http.clone()));
        let empty = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"   "}"#).unwrap(),
        );
        assert_eq!(empty.str_at("error"), Some("请先配置自建中继地址"));
        assert_ne!(empty.str_at("error"), Some("unknown_remote_action"));
        let invalid = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"http://relay.example.invalid"}"#).unwrap(),
        );
        assert_eq!(invalid.str_at("error"), Some("请检查 HTTPS 来源及电脑凭据"));
        assert!(http.requests().is_empty());

        http.push_response(HttpResponse {
            status: 101,
            headers: Vec::new(),
            body: b"ready".to_vec(),
        });
        let result = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid/"}"#).unwrap(),
        );
        assert_eq!(result.str_at("error"), None);
        let steps = result.get("steps").unwrap().as_array().unwrap();
        let steps: Vec<&str> = steps.iter().filter_map(Json::as_str).collect();
        assert_eq!(steps[0], "公网连接正常");
        assert_eq!(steps[1], "证书有效");
        assert_eq!(steps[2], "WSS 正常");
        assert!(steps.contains(&"电脑待登记"));
        let requests = http.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].url, "wss://relay.example.invalid/_relay/host");

        http.push_response(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
        });
        let unhealthy = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
        );
        assert_eq!(unhealthy.str_at("error"), Some("检查 WSS 转发与子协议"));
        let down = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
        );
        assert_eq!(down.str_at("error"), Some("检查公网地址、DNS 与端口"));

        let configured = remote(
            &mut service,
            "configure-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
        );
        assert!(configured
            .str_at("registration")
            .is_some_and(|value| !value.is_empty()));
        http.push_response(HttpResponse {
            status: 101,
            headers: Vec::new(),
            body: b"ready".to_vec(),
        });
        let registered = remote(
            &mut service,
            "test-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
        );
        let steps = registered.get("steps").unwrap().as_array().unwrap();
        assert!(steps
            .iter()
            .filter_map(Json::as_str)
            .any(|step| step == "已登记"));
    }

    #[cfg(windows)]
    #[test]
    fn registered_legacy_relay_survives_upgrade_but_not_explicit_clear() {
        use nx_desktop::relay_client::{
            identity_path, load_identity, save_identity, RelayIdentity,
        };
        let dir = TestDir::new("upgrade");
        let store = Store::new(dir.path().join("root"), dir.path().join("codex")).unwrap();
        let root = store.data_dir();
        let old = root.join("remote/v2");
        let origin = "https://relay.example.invalid";
        let id = RelayIdentity::generate(origin).unwrap();
        save_identity(&old, &id).unwrap();
        fs::rename(identity_path(&old, origin), old.join("relay.dat")).unwrap();
        fs::write(
            old.join("devices.json"),
            br#"{"enabled":true,"relay_url":"https://relay.example.invalid"}"#,
        )
        .unwrap();
        fs::write(root.join("mobile.json"), br#"{"enabled":false}"#).unwrap();
        assert!(load_identity(root, "https://wrong.example.invalid").is_none());
        let mut service = Service::new().with_store(store.clone());
        let status = remote(&mut service, "status", Json::Null);
        assert_eq!(status.bool_at("enabled"), Some(false));
        assert_eq!(status.bool_at("using_default"), Some(true));
        assert!(status.str_at("registration") == Some(id.registration().as_str()));
        assert!(!identity_path(root, origin).exists());
        remote(
            &mut service,
            "configure-relay",
            Json::parse(r#"{"relay_url":""}"#).unwrap(),
        );
        fs::write(
            root.join("mobile.json"),
            br#"{"enabled":false,"relay_url":""}"#,
        )
        .unwrap();
        let mut next = Service::new().with_store(store.clone());
        assert_eq!(
            remote(&mut next, "status", Json::Null).str_at("relay_url"),
            Some("")
        );
        let reset = remote(
            &mut next,
            "configure-relay",
            Json::parse(r#"{"profile":"default"}"#).unwrap(),
        );
        assert_eq!(reset.str_at("relay_url"), Some(origin));
        remote(
            &mut next,
            "clear",
            Json::parse(r#"{"mode":"wifi"}"#).unwrap(),
        );
        let mut restarted = Service::new().with_store(store.clone());
        assert_eq!(
            remote(&mut restarted, "status", Json::Null).str_at("preferred_mode"),
            Some("wifi")
        );
        fs::write(identity_path(root, origin), b"damaged").unwrap();
        assert!(load_identity(root, origin).is_none());
        assert!(save_identity(root, &id).is_err());
    }

    #[test]
    fn configure_relay_returns_real_registration_status() {
        let mut service = Service::new();
        let configured = remote(
            &mut service,
            "configure-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid/"}"#).unwrap(),
        );
        assert_eq!(
            configured.str_at("relay_url"),
            Some("https://relay.example.invalid")
        );
        let registration = configured
            .str_at("registration")
            .expect("configure-relay must return registration status");
        assert!(!registration.is_empty());
        let document = Json::parse(registration).unwrap();
        let entries = document.as_object().unwrap();
        assert_eq!(entries.len(), 1);
        let (host, digest) = &entries[0];
        assert_eq!(nx_vault::base64::decode_url(host).unwrap().len(), 16);
        assert_eq!(
            nx_vault::base64::decode_url(digest.as_str().unwrap())
                .unwrap()
                .len(),
            32
        );
        let status = remote(&mut service, "status", Json::Null);
        assert_eq!(status.str_at("registration"), Some(registration));
        let again = remote(
            &mut service,
            "configure-relay",
            Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
        );
        assert_eq!(again.str_at("registration"), Some(registration));
        let reset = remote(
            &mut service,
            "configure-relay",
            Json::parse(r#"{"relay_url":""}"#).unwrap(),
        );
        assert_eq!(reset.str_at("relay_url"), Some(""));
        assert_eq!(reset.str_at("registration"), Some(""));

        #[cfg(windows)]
        {
            let dir = TestDir::new("relay-registration");
            let store = Store::new(dir.path().join("root"), dir.path().join("codex")).unwrap();
            store.ensure_layout().unwrap();
            let mut first = Service::new().with_store(store.clone());
            let result = remote(
                &mut first,
                "configure-relay",
                Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap(),
            );
            let expected = result.str_at("registration").unwrap().to_owned();
            assert!(!expected.is_empty());
            let mut second = Service::new().with_store(store);
            let status = remote(&mut second, "status", Json::Null);
            assert_eq!(
                status.str_at("relay_url"),
                Some("https://relay.example.invalid")
            );
            assert_eq!(status.str_at("registration"), Some(expected.as_str()));
        }
    }

    #[test]
    fn background_timer_services_listener_when_webview_is_unavailable() {
        let listener = Listener::bind(
            Mode::Private,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            Ipv4Addr::LOCALHOST,
            32,
            "",
        )
        .unwrap();
        let addr = listener.addr().unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            scope.spawn(move || {
                let mut host =
                    DynamicWebView2Host::with_loader_name("nx-missing-webview2-test.dll");
                let error = host.create(&WebViewConfig::default()).unwrap_err();
                assert_eq!(error.code, "webview2_unavailable");
                // A store-backed service also restores the host's Wi-Fi listener.
                let mut service = Service::new();
                let result = remote(&mut service, "enter", Json::Null);
                assert_eq!(result.bool_at("enabled"), Some(true));
                service.attach_mobile_listener(listener).unwrap();
                service.run_background_until(|| {
                    stopped.try_recv() != Err(std::sync::mpsc::TryRecvError::Empty)
                });
            });
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                client,
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                addr.port()
            )
            .unwrap();
            let mut reader = std::io::BufReader::new(client);
            let mut status = String::new();
            std::io::BufRead::read_line(&mut reader, &mut status).unwrap();
            assert!(
                status.starts_with("HTTP/1.1 200 ") || status.starts_with("HTTP/1.1 403 "),
                "unexpected listener response: {status}"
            );
            stop.send(()).unwrap();
        });
    }

    struct MemoryCounters;
    impl Counters for MemoryCounters {
        fn advance(&mut self, _slot: &str, _seq: u64) -> Result<(), Rejected> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct CaptureWire {
        incoming: VecDeque<Json>,
        sent: Vec<Json>,
    }
    impl Wire for CaptureWire {
        fn send(&mut self, record: &Json) -> std::io::Result<()> {
            self.sent.push(record.clone());
            Ok(())
        }
        fn recv(&mut self) -> std::io::Result<Option<Json>> {
            Ok(self.incoming.pop_front())
        }
    }

    #[test]
    fn identity_changed_revokes_active_relay_control() {
        const ORIGIN: &str = "https://relay.example.invalid";
        let host = encode(&[11; 16]);
        let name = encode(&[31; 16]);
        let mut state = appliance();
        let mut wire = CaptureWire::default();
        wire.incoming.push_back(Json::Array(vec![
            Json::from("ready"),
            Json::from(encode(&[9; 16])),
        ]));
        let mut client = Client::new(ORIGIN.into(), host.clone(), MemoryCounters);
        client.authenticate(&mut wire, &encode(&[22; 32])).unwrap();
        client.unlocked(true, &mut state);
        let slots = || Slot::new(ORIGIN, &host, &name, [42; 32], [53; 32]).unwrap();
        client.bind(slots(), 120).unwrap();
        let phone = slots();
        let payload = |data: Json| Json::Array(vec![data, Json::Null, Json::Null]);
        let ticket = state
            .issue(Mode::Relay, ORIGIN, Some(name.clone()), 100)
            .unwrap();
        let boxed = phone
            .seal_request(
                "/v2/pair",
                1,
                [1; 16],
                &payload(Json::object([("ticket", Json::from(ticket))])),
            )
            .unwrap();
        wire.incoming.push_back(Json::Array(vec![
            Json::from("http"),
            Json::Int(1),
            Json::from(name.as_str()),
            Json::from("v2/pair"),
            Json::from(""),
            Json::from(boxed),
            Json::from("test-agent"),
        ]));
        let mut desktop = FixtureDesktop::default();
        assert!(client
            .service_one(&mut wire, &mut state, &mut desktop, 101)
            .unwrap());
        let first = wire.sent.last().unwrap().as_array().unwrap().to_vec();
        assert_eq!(first.get(2).and_then(Json::as_i64), Some(202));
        let proof = phone
            .open_response(
                "/v2/pair",
                1,
                [1; 16],
                202,
                first.get(3).and_then(Json::as_str).unwrap(),
            )
            .unwrap();
        assert!(state.decide(proof.str_at("id").unwrap(), true, true, 102));
        let boxed = phone
            .seal_request("/v2/pair", 2, [2; 16], &payload(proof))
            .unwrap();
        wire.incoming.push_back(Json::Array(vec![
            Json::from("http"),
            Json::Int(2),
            Json::from(name.as_str()),
            Json::from("v2/pair"),
            Json::from(""),
            Json::from(boxed),
            Json::from("test-agent"),
        ]));
        assert!(client
            .service_one(&mut wire, &mut state, &mut desktop, 103)
            .unwrap());
        let paired = wire.sent.last().unwrap().as_array().unwrap().to_vec();
        assert_eq!(paired.get(2).and_then(Json::as_i64), Some(200));
        let cookie = paired.get(4).and_then(Json::as_str).unwrap().to_owned();
        wire.incoming.push_back(Json::Array(vec![
            Json::from("open"),
            Json::Int(3),
            Json::from(name.as_str()),
            Json::from("v2/control"),
            Json::from(cookie.as_str()),
            Json::Null,
        ]));
        assert!(client
            .service_one(&mut wire, &mut state, &mut desktop, 104)
            .unwrap());
        let opened = wire.sent.last().unwrap().as_array().unwrap().to_vec();
        assert_eq!(opened.first().and_then(Json::as_str), Some("data"));

        let epoch = state.epoch();
        client.identity_changed(&mut state);
        assert_ne!(state.epoch(), epoch);
        wire.incoming
            .push_back(Json::Array(vec![Json::from("bound"), Json::Null]));
        assert!(client
            .service_one(&mut wire, &mut state, &mut desktop, 105)
            .unwrap());
        let stale = wire.sent.last().unwrap().as_array().unwrap();
        assert_eq!(stale.first().and_then(Json::as_str), Some("close"));
        assert_eq!(stale.get(1).and_then(Json::as_i64), Some(3));
    }
}
fn data(response: &Response) -> Json {
    Json::parse_bytes(&response.body).unwrap()
}
fn appliance() -> Mobile {
    let mut state = Mobile::new([77; 32]);
    state.enabled = true;
    state
}

#[test]
fn service_routes_management_actions_through_bridge_dispatch() {
    let mut service = nx_desktop::service::Service::new();
    let mut action = |name, data| {
        service
            .dispatch("remote_connection", &[Json::from(name), data])
            .unwrap()
    };
    assert_eq!(action("status", Json::Null).bool_at("enabled"), Some(false));
    assert_eq!(action("enter", Json::Null).bool_at("enabled"), Some(true));
    assert_eq!(action("recheck", Json::Null).bool_at("enabled"), Some(true));
    assert_eq!(
        action("pair", Json::parse(r#"{"mode":"relay"}"#).unwrap()).str_at("error"),
        Some("route_unavailable")
    );
    for name in ["close", "clear", "stop"] {
        assert_eq!(action(name, Json::Null).str_at("error"), Some(""));
    }
    for name in ["rename", "revoke", "allow", "deny"] {
        assert!(action(name, Json::Null)
            .str_at("error")
            .is_some_and(|error| !error.is_empty()));
    }
    let url = Json::parse(r#"{"relay_url":"https://relay.example.invalid"}"#).unwrap();
    assert_eq!(
        action("configure-relay", url).str_at("relay_url"),
        Some("https://relay.example.invalid")
    );
    assert!(action("configure-private", Json::Null)
        .get("private")
        .unwrap()
        .is_null());
    assert_eq!(action("toggle", Json::Null).bool_at("enabled"), Some(false));
}
fn request(state: &mut Mobile, desktop: &mut FixtureDesktop, raw: &str, now: u64) -> Response {
    match Request::read(&mut raw.as_bytes()) {
        Ok(packet) => handle(
            state,
            desktop,
            &packet,
            Direct {
                mode: Mode::Wifi,
                origin: ORIGIN,
                peer: "127.0.0.1",
            },
            now,
        ),
        Err(code) => Response::error(code),
    }
}
fn get(path: &str, headers: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {HOST}\r\n{headers}\r\n")
}
fn post(path: &str, headers: &str, json: &str) -> String {
    format!("POST {path} HTTP/1.1\r\nHost: {HOST}\r\nOrigin: {ORIGIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{json}", json.len())
}
fn cookie(response: &Response, mode: Mode) -> String {
    let mut output = Vec::new();
    response.write(&mut output, mode).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("Cache-Control: no-store"));
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("Set-Cookie: "))
        .unwrap();
    assert!(value.contains("Path=/v2; HttpOnly; SameSite=Strict; Max-Age=34560000"));
    format!("Cookie: {}\r\n", value.split(';').next().unwrap())
}
#[test]
fn pairing_prefers_platform_markers_over_android_compatibility() {
    for (ua, expected) in [
        ("Android 12 Huawei OpenHarmony", "鸿蒙手机"),
        ("Android HuaweiBrowser ArkWeb/4", "鸿蒙手机"),
        ("Android HUAWEI", "华为手机"),
        ("Android 14", "安卓手机"),
        ("unknown", "手机"),
    ] {
        let mut state = appliance();
        let ticket = state.issue(Mode::Wifi, ORIGIN, None, 100).unwrap();
        let first = request(
            &mut state,
            &mut FixtureDesktop::default(),
            &post(
                "/v2/pair",
                &format!("User-Agent: {ua}\r\n"),
                &format!(r#"{{"ticket":"{ticket}"}}"#),
            ),
            101,
        );
        assert_eq!(first.code, 202);
        let pending = state.pending(102);
        assert_eq!(pending.as_array().unwrap()[0].str_at("ua"), Some(expected));
        assert_eq!(pending.as_array().unwrap()[0].str_at("mode"), Some("wifi"));
    }
}

fn pair(state: &mut Mobile, desktop: &mut FixtureDesktop) -> (String, String) {
    let ticket = state.issue(Mode::Wifi, ORIGIN, None, 100).unwrap();
    let first = request(
        state,
        desktop,
        &post("/v2/pair", "", &format!(r#"{{"ticket":"{ticket}"}}"#)),
        101,
    );
    assert_eq!(first.code, 202);
    let proof = data(&first);
    assert_eq!(proof.as_object().unwrap().len(), 2);
    let poll = post("/v2/pair", "", &proof.to_compact().unwrap());
    let pending = request(state, desktop, &poll, 102);
    assert_eq!(pending.code, 202);
    assert_eq!(data(&pending).as_object().unwrap().len(), 1);
    assert!(state.decide(proof.str_at("id").unwrap(), true, true, 103));
    let paired = request(state, desktop, &poll, 104);
    assert_eq!(paired.code, 200);
    assert_eq!(paired.body, br#"{"ok":true}"#);
    let cookie = cookie(&paired, Mode::Wifi);
    let session = request(state, desktop, &get("/v2/session", &cookie), 105);
    assert_eq!(session.code, 200);
    let session = data(&session);
    assert_eq!(session.as_object().unwrap().len(), 6);
    assert_eq!(session.str_at("route"), Some("wifi"));
    assert_eq!(session.bool_at("write"), Some(true));
    (cookie, session.str_at("csrf").unwrap().to_owned())
}

#[test]
fn http_pair_status_revision_and_write_routes() {
    let mut state = appliance();
    let mut desktop = FixtureDesktop::default();
    let (cookie, csrf) = pair(&mut state, &mut desktop);
    let route = get("/v2/status", &cookie);
    let first = request(&mut state, &mut desktop, &route, 106);
    assert_eq!(first.code, 200);
    let printable = std::str::from_utf8(&first.body).unwrap();
    assert!(!printable.contains("example.invalid"));
    let status = data(&first);
    assert_eq!(status.as_object().unwrap().len(), 16);
    assert_eq!(status.get("provider_accounts"), Some(&Json::Array(vec![])));
    assert_eq!(status.get("provider_savings"), Some(&Json::Null));
    let revision = status.int_at("revision").unwrap();
    assert_eq!(
        data(&request(&mut state, &mut desktop, &route, 110)).int_at("revision"),
        Some(revision)
    );
    let accounts = status.get("accounts").unwrap().as_array().unwrap();
    let id = accounts[1].str_at("id").unwrap();
    assert_eq!(id.len(), 16);
    let auth = format!("{cookie}X-NX-CSRF: {csrf}\r\n");
    let refresh_path = "/v2/providers/refresh";
    let refresh_body = r#"{"providerId":"0123456789abcdef0123456789abcdef"}"#;
    let unauthorized = post(refresh_path, &cookie, refresh_body);
    assert_eq!(
        request(&mut state, &mut desktop, &unauthorized, 110).code,
        403
    );
    let invalid = post(refresh_path, &auth, r#"{"providerId":"wrong"}"#);
    assert_eq!(request(&mut state, &mut desktop, &invalid, 110).code, 400);
    assert_eq!(desktop.provider_refreshes, 0);
    let refresh = post(refresh_path, &auth, refresh_body);
    assert_eq!(
        data(&request(&mut state, &mut desktop, &refresh, 110)).bool_at("ok"),
        Some(true)
    );
    assert_eq!(desktop.provider_refreshes, 1);
    let switch = |revision, request_id| {
        post(
            "/v2/accounts/switch",
            &auth,
            &format!(r#"{{"id":"{id}","revision":{revision},"requestId":"{request_id}"}}"#),
        )
    };
    assert_eq!(
        request(
            &mut state,
            &mut desktop,
            &switch(revision ^ 1, "stale-rev"),
            111
        )
        .code,
        409
    );
    let switched = request(
        &mut state,
        &mut desktop,
        &switch(revision, "first-switch"),
        112,
    );
    assert_eq!(switched.code, 200);
    assert_eq!(data(&switched).bool_at("accepted"), Some(true));
    let toggle = post("/v2/resume/toggle", &auth, r#"{"enabled":true}"#);
    assert_eq!(
        request(&mut state, &mut desktop, &toggle, 113).body,
        br#"{"ok":true,"enabled":true}"#
    );
    assert_eq!(
        request(
            &mut state,
            &mut desktop,
            &switch(revision, "first-switch"),
            114
        )
        .body,
        switched.body
    );
    assert_eq!(desktop.writes, 1);
    desktop.mismatch = true;
    let toggle = post("/v2/resume/toggle", &auth, r#"{"enabled":false}"#);
    assert_eq!(request(&mut state, &mut desktop, &toggle, 115).code, 409);
}

#[test]
fn http_rejection_matrix_and_assets() {
    let mut state = appliance();
    let mut desktop = FixtureDesktop::default();
    let (cookie, _) = pair(&mut state, &mut desktop);
    let invalid = [
        (get("/v2/status", "").replace(HOST, "bad.invalid"), 403),
        (get("/v2/status", "Origin: https://bad.invalid\r\n"), 403),
        (get("/v2/status", "Cookie: a=b\r\nCookie: c=d\r\n"), 400),
        (get("/v2/status", ""), 403),
        (get("/v2/status", "Transfer-Encoding: chunked\r\n"), 400),
        (get("/v2/status", "X-Forwarded-For: 127.0.0.1\r\n"), 403),
        (get("/v2/status?", &cookie), 400),
        (get("/v2/control", &cookie), 403),
        (get("/missing", ""), 404),
        (
            post("/v2/resume/toggle", &cookie, r#"{"enabled":true}"#),
            403,
        ),
        (
            post(
                "/v2/resume/toggle",
                &format!("{cookie}X-NX-CSRF: wrong\r\n"),
                r#"{"enabled":true}"#,
            ),
            403,
        ),
        (post("/v2/pair", "", &"x".repeat(8193)), 413),
        (post("/v2/pair", "", "[]"), 400),
        (
            post("/v2/pair", "", "{}").replace("application/json", "text/plain"),
            415,
        ),
        (get("/v2/pair", ""), 405),
    ];
    for (raw, code) in invalid {
        assert_eq!(
            request(&mut state, &mut desktop, &raw, 106).code,
            code,
            "{raw:.200}"
        );
    }
    let ticket = state.issue(Mode::Wifi, ORIGIN, None, 106).unwrap();
    let raw = post("/v2/pair", "", &format!(r#"{{"ticket":"{ticket}"}}"#));
    assert_eq!(request(&mut state, &mut desktop, &raw, 226).code, 403);
    let html = request(&mut state, &mut desktop, &get("/", ""), 226);
    assert_eq!(html.code, 200);
    let html = std::str::from_utf8(&html.body).unwrap();
    for forbidden in ["pywebview", "__NXV__", "__SRI_"] {
        assert!(!html.contains(forbidden));
    }
    assert_eq!(
        request(&mut state, &mut desktop, &get("/app.js", ""), 226).code,
        409
    );
    let version = nx_desktop::mobile_http::asset_version();
    assert_eq!(
        request(
            &mut state,
            &mut desktop,
            &get(&format!("/app.js?v={version}"), ""),
            226
        )
        .code,
        200
    );
}

#[test]
fn loopback_channel_upgrade_requires_csrf_and_revokes_live_connections() {
    let mut state = appliance();
    let mut desktop = FixtureDesktop::default();
    let (cookie, csrf) = pair(&mut state, &mut desktop);
    let listener = Listener::bind(
        Mode::Private,
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        Ipv4Addr::LOCALHOST,
        32,
        "",
    )
    .unwrap();
    for (path, valid) in [
        ("/v2/control", true),
        ("/v2/frames", false),
        ("/v2/frames", true),
    ] {
        let mut client = TcpStream::connect(listener.addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (server, _) = listener.accept().unwrap();
        let headers = format!("{cookie}Origin: {ORIGIN}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Extensions: permessage-deflate\r\n");
        let raw = get(path, &headers);
        let response = request(&mut state, &mut desktop, &raw, 110);
        assert_eq!(response.code, 101);
        assert_eq!(request(&mut state, &mut desktop, &raw, 110).code, 403);
        let worker = std::thread::spawn(move || response.serve(server, Mode::Wifi));
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            client.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = std::str::from_utf8(&head).unwrap();
        assert!(head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert!(!head.contains("Extensions"));
        let csrf = if valid { csrf.as_str() } else { "wrong" };
        send(
            &mut client,
            1,
            format!(r#"{{"csrf":"{csrf}"}}"#).as_bytes(),
            true,
        )
        .unwrap();
        let mut frames = Frames::new(false, 8192);
        if valid {
            if path == "/v2/control" {
                let frame = frames
                    .recv(&mut client, Instant::now() + Duration::from_secs(2))
                    .unwrap();
                assert_eq!(
                    Json::parse_bytes(&frame.body).unwrap().str_at("type"),
                    Some("list")
                );
            }
            send(&mut client, 1, br#"{"type":"ping"}"#, true).unwrap();
            assert_eq!(
                frames
                    .recv(&mut client, Instant::now() + Duration::from_secs(2))
                    .unwrap()
                    .body,
                br#"{"type":"pong"}"#
            );
            state.revoke_control();
        }
        assert_eq!(
            frames
                .recv(&mut client, Instant::now() + Duration::from_secs(2))
                .unwrap()
                .opcode,
            8
        );
        worker.join().unwrap().unwrap();
    }
}
#[cfg(windows)]
mod relay {
    use super::*;
    use nx_desktop::relay_client::{encode, Client, FileCounters, LoopbackWire, Slot, Wire};
    use nx_relay::{Config, Relay};
    use std::{fs, net::SocketAddr, path::PathBuf};

    const ORIGIN: &str = "https://relay.example.invalid";
    const HOST: &str = "relay.example.invalid";

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Phone<'a> {
        addr: SocketAddr,
        host: &'a str,
        slot: &'a Slot,
        cookie: String,
    }
    impl Phone<'_> {
        fn exchange(&mut self, path: &str, boxed: &str) -> (u16, Vec<u8>) {
            let addr = self.addr;
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(6)))
                .unwrap();
            let target = format!("/h/{}/{}{}", self.host, self.slot.name(), path);
            let post = matches!(
                path,
                "/v2/pair" | "/v2/accounts/switch" | "/v2/resume/toggle" | "/v2/files/upload"
            );
            let mut extra = String::new();
            if !self.cookie.is_empty() {
                extra = format!("Cookie: {}\r\n", self.cookie);
            }
            if post {
                let body = nx_relay::crypto::base64url_decode(boxed).unwrap();
                write!(stream, "POST {target} HTTP/1.1\r\nHost: {HOST}\r\nOrigin: {ORIGIN}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            } else {
                write!(stream, "GET {target} HTTP/1.1\r\nHost: {HOST}\r\nOrigin: {ORIGIN}\r\nSec-Fetch-Site: same-origin\r\nX-NX-Box: {boxed}\r\n{extra}Connection: close\r\n\r\n").unwrap();
            }
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            let split = bytes
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .unwrap();
            let header = std::str::from_utf8(&bytes[..split]).unwrap();
            let code = header.split_whitespace().nth(1).unwrap().parse().unwrap();
            if let Some(cookie) = header.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("set-cookie")
                    .then(|| value.trim().split(';').next().unwrap())
            }) {
                self.cookie = cookie.into();
            }
            let mut body = &bytes[split + 4..];
            if header
                .lines()
                .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"))
            {
                let mut decoded = Vec::new();
                loop {
                    let end = body
                        .windows(2)
                        .position(|window| window == b"\r\n")
                        .unwrap();
                    let size =
                        usize::from_str_radix(std::str::from_utf8(&body[..end]).unwrap(), 16)
                            .unwrap();
                    if size == 0 {
                        break;
                    }
                    body = &body[end + 2..];
                    decoded.extend_from_slice(&body[..size]);
                    body = &body[size + 2..];
                }
                return (code, decoded);
            }
            (code, body.to_vec())
        }
    }

    fn payload(data: Json, csrf: Option<&str>, challenge: Option<&str>) -> Json {
        Json::Array(vec![
            data,
            csrf.map_or(Json::Null, Json::from),
            challenge.map_or(Json::Null, Json::from),
        ])
    }

    struct Host {
        client: Client<FileCounters>,
        wire: LoopbackWire,
        state: Mobile,
        desktop: FixtureDesktop,
    }
    impl Host {
        fn exchange(&mut self, phone: &mut Phone<'_>, path: &str, boxed: &str) -> (u16, Vec<u8>) {
            std::thread::scope(|scope| {
                let request = scope.spawn(|| phone.exchange(path, boxed));
                assert!(self
                    .client
                    .service_one(&mut self.wire, &mut self.state, &mut self.desktop, 101)
                    .unwrap());
                request.join().unwrap()
            })
        }

        fn call(
            &mut self,
            phone: &mut Phone<'_>,
            path: &str,
            seq: u64,
            request: Json,
        ) -> (u16, Json) {
            let nonce = [seq as u8; 16];
            let boxed = phone.slot.seal_request(path, seq, nonce, &request).unwrap();
            let (code, body) = self.exchange(phone, path, &boxed);
            let decoded = phone
                .slot
                .open_response(path, seq, nonce, code, &encode(&body))
                .unwrap_or_else(|_| {
                    panic!(
                        "relay response {path} seq={seq} status={code} bytes={}",
                        body.len()
                    )
                });
            (code, decoded)
        }

        fn upload(&mut self, phone: &mut Phone<'_>, mut seq: u64, content: &[u8]) {
            let id = "ba7816bf8f01cfea414140de5dae2223";
            for body in [
                Json::object([
                    ("action", "start".into()),
                    ("id", id.into()),
                    ("name", "relay.bin".into()),
                    ("size", (content.len() as i64).into()),
                ]),
                Json::object([
                    ("action", "chunk".into()),
                    ("id", id.into()),
                    ("bytes", encode(content).into()),
                    ("offset", 0.into()),
                ]),
                Json::object([("action", "finish".into()), ("id", id.into())]),
            ] {
                let (code, session) = self.call(
                    phone,
                    "/v2/session",
                    seq,
                    payload(Json::parse("{}").unwrap(), None, None),
                );
                assert_eq!(code, 200);
                let (code, result) = self.call(
                    phone,
                    "/v2/files/upload",
                    seq + 1,
                    payload(body, session.str_at("csrf"), session.str_at("challenge")),
                );
                assert_eq!(code, 200);
                assert_eq!(result.bool_at("ok"), Some(true), "{result:?}");
                seq += 2;
            }
        }
    }

    #[test]
    fn direct_device_grant_survives_restart_but_not_revoke() {
        let dir = Temp(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-direct-{}",
            nx_relay::crypto::random_base64url(10)
        )));
        fs::create_dir_all(&dir.0).unwrap();
        let mut first = appliance();
        first.load_devices(&dir.0, 100).unwrap();
        let mut desktop = FixtureDesktop::default();
        let (cookie, old_csrf) = pair(&mut first, &mut desktop);
        let rows = first.devices(106);
        let id = rows.as_array().unwrap()[0].str_at("id").unwrap();
        assert!(first.rename(id, "test phone"));
        let path = dir.0.join("mobile-paired.dat");
        let bytes = fs::read_to_string(&path).unwrap();
        assert!(bytes.contains("dpapi-current-user"));
        assert!(!bytes.contains("test phone") && !bytes.contains(id) && !bytes.contains(&old_csrf));
        first.issue(Mode::Wifi, super::ORIGIN, None, 106).unwrap();
        drop(first);
        let mut after = appliance();
        after.load_devices(&dir.0, 107).unwrap();
        assert!(!after.pairing());
        assert_eq!(
            after.devices(107).as_array().unwrap()[0].str_at("name"),
            Some("test phone")
        );
        let resp = request(&mut after, &mut desktop, &get("/v2/session", &cookie), 108);
        assert_eq!(resp.code, 200);
        assert_ne!(data(&resp).str_at("csrf"), Some(old_csrf.as_str()));
        // Block replacement while allowing reads, exactly as a Windows
        // reader without FILE_SHARE_DELETE would during an update.
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(!after.revoke(id));
        assert_eq!(
            request(&mut after, &mut desktop, &get("/v2/session", &cookie), 108).code,
            403
        );
        assert_eq!(
            after.devices(108).as_array().unwrap()[0].bool_at("retry"),
            Some(true)
        );
        drop(held);
        assert!(after.revoke(id));
        let mut clean = appliance();
        clean.load_devices(&dir.0, 109).unwrap();
        assert_eq!(
            request(&mut clean, &mut desktop, &get("/v2/session", &cookie), 109).code,
            403
        );
    }

    // Driven only by the isolated browser fixture. No real desktop, store,
    // account, public relay or input controller is connected to this host.
    #[test]
    #[ignore = "requires the loopback Chrome restart fixture"]
    fn browser_restart_host() {
        let env = |name| std::env::var(name).unwrap();
        let root = PathBuf::from(env("NX_FIXTURE_ROOT"));
        assert!(root.join("fixture-only").is_file());
        let addr: SocketAddr = env("NX_FIXTURE_ADDR").parse().unwrap();
        assert!(addr.ip().is_loopback());
        let origin = format!(
            "https://127.0.0.1:{}",
            env("NX_FIXTURE_TLS").parse::<u16>().unwrap()
        );
        let host = encode(&[11; 16]);
        let rescan = std::env::var("NX_FIXTURE_RESCAN").ok();
        let mut state = appliance();
        state.load_devices(&root, 101).unwrap();
        let mut desktop = FixtureDesktop {
            inbox: Some(root.join("手机收件箱")),
            ..FixtureDesktop::default()
        };
        let mut fresh = env("NX_FIXTURE_FRESH") == "1";
        let mut connected = false;
        let mut rescanned = false;
        for _ in 0..180 {
            let Ok(mut wire) = LoopbackWire::connect(addr, &origin) else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            let mut client = Client::new(
                origin.clone(),
                host.clone(),
                FileCounters(root.join("relay-sequence.json")),
            );
            if client.authenticate(&mut wire, &encode(&[22; 32])).is_err() {
                continue;
            }
            client.unlocked(true, &mut state);
            if fresh {
                let name = encode(&[31; 16]);
                let slot = Slot::new(&origin, &host, &name, [42; 32], [53; 32]).unwrap();
                wire.send(&client.bind(slot, 120).unwrap()).unwrap();
                let ticket = state.issue(Mode::Relay, &origin, Some(name), 100).unwrap();
                // Private pipe to the parent process, never a log file.
                println!("fixture-ticket {ticket}");
                fresh = false;
            } else {
                let binds = client.restored_bindings(&state, 101).unwrap();
                assert_eq!(binds.len(), 1);
                for (_, _, record) in binds {
                    wire.send(&record).unwrap();
                }
            }
            println!("fixture-ready");
            connected = true;
            while matches!(
                client.service_one(&mut wire, &mut state, &mut desktop, 101),
                Ok(true)
            ) {
                if let Some(row) = state.pending(101).as_array().unwrap().first() {
                    assert!(state.decide(row.str_at("id").unwrap(), true, true, 101));
                }
                if let Some(reason) = rescan
                    .as_deref()
                    .filter(|_| !rescanned && root.join("rescan").is_file())
                {
                    rescanned = true;
                    if reason != "active" {
                        revoke_fixture_device(&mut state);
                        let old = encode(&[31; 16]);
                        let record = if reason == "expired" {
                            Json::Array(vec!["bind".into(), old.into(), Json::Int(1)])
                        } else {
                            Json::Array(vec!["unbind".into(), old.into()])
                        };
                        wire.send(&record).unwrap();
                    }
                    let name = encode(&[32; 16]);
                    let next = Slot::new(&origin, &host, &name, [43; 32], [54; 32]).unwrap();
                    wire.send(&client.bind(next, 120).unwrap()).unwrap();
                    let ticket = state.issue(Mode::Relay, &origin, Some(name), 101).unwrap();
                    println!("fixture-rescan {ticket}");
                }
            }
        }
        assert!(connected);
    }

    fn revoke_fixture_device(state: &mut Mobile) {
        let rows = state.devices(101);
        let [row] = rows.as_array().unwrap() else {
            panic!("expected one paired fixture device");
        };
        assert!(state.revoke(row.str_at("id").unwrap()));
    }

    #[test]
    #[ignore = "requires the loopback Chrome rescan fixture"]
    fn browser_direct_host() {
        let root = PathBuf::from(std::env::var("NX_FIXTURE_ROOT").unwrap());
        assert!(root.join("fixture-only").is_file());
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut state = appliance();
        let mut desktop = FixtureDesktop {
            inbox: Some(root.join("手机收件箱")),
            ..FixtureDesktop::default()
        };
        let ticket = state.issue(Mode::Wifi, &origin, None, 101).unwrap();
        println!("fixture-origin {origin}");
        println!("fixture-ticket {ticket}");
        let end = Instant::now() + Duration::from_secs(60);
        let mut rescanned = false;
        while Instant::now() < end {
            let now = 161 - end.saturating_duration_since(Instant::now()).as_secs();
            state.observe("fixture", now);
            if !rescanned && root.join("rescan").is_file() {
                rescanned = true;
                revoke_fixture_device(&mut state);
                let next = state.issue(Mode::Wifi, &origin, None, now).unwrap();
                println!("fixture-rescan {next}");
            }
            match listener.accept() {
                Ok((mut stream, peer)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_millis(500)))
                        .unwrap();
                    let Ok(req) = Request::read(&mut stream) else {
                        continue;
                    };
                    let response = handle(
                        &mut state,
                        &mut desktop,
                        &req,
                        Direct {
                            mode: Mode::Wifi,
                            origin: &origin,
                            peer: &peer.ip().to_string(),
                        },
                        now,
                    );
                    if let Some(row) = state.pending(now).as_array().unwrap().first() {
                        assert!(state.decide(row.str_at("id").unwrap(), true, true, now));
                    }
                    std::thread::spawn(move || {
                        let _ = response.serve(stream, Mode::Wifi);
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
    }

    #[test]
    fn encrypted_roundtrip_against_nx_relay() {
        let dir = Temp(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-mobile-relay-{}",
            nx_relay::crypto::random_base64url(10)
        )));
        let public = dir.0.join("public");
        fs::create_dir_all(&public).unwrap();
        for asset in nx_desktop::assets::mobile_assets() {
            fs::write(public.join(asset.name), asset.bytes).unwrap();
        }
        let host = encode(&[11; 16]);
        let secret = [22; 32];
        let allow = dir.0.join("hosts.json");
        fs::write(
            &allow,
            format!(
                r#"{{"{host}":"{}"}}"#,
                encode(&nx_relay::crypto::sha256(&secret))
            ),
        )
        .unwrap();
        let mut relay =
            Relay::bind(Config::new(ORIGIN, &allow, &public, "127.0.0.1", 0).unwrap()).unwrap();
        let addr = relay.local_addr();
        let counters = dir.0.join("counter.json");
        let mut client = Client::new(ORIGIN.into(), host.clone(), FileCounters(counters.clone()));
        let mut wire = LoopbackWire::connect(addr, ORIGIN).unwrap();
        client.authenticate(&mut wire, &encode(&secret)).unwrap();
        let names = [encode(&[31; 16]), encode(&[32; 16])];
        let slot = |name| Slot::new(ORIGIN, &host, name, [42; 32], [53; 32]).unwrap();
        let slots = [slot(&names[0]), slot(&names[1])];
        let golden = slots[0]
            .seal_request(
                "/v2/status",
                7,
                [7; 16],
                &payload(Json::parse("{}").unwrap(), None, None),
            )
            .unwrap();
        // Independent Node.js HKDF/AES-GCM result for these fixture inputs.
        assert_eq!(
            golden,
            "AAAAAAAAAAcHBwcHBwcHBwcHBwcHBwcH5rs3YgVA5PV2Yl4NHPQRwFrMI7PYKx_u1juvAIFO"
        );
        for name in &names {
            wire.send(&client.bind(slot(name), 120).unwrap()).unwrap();
            assert_eq!(
                wire.recv().unwrap().unwrap().as_array().unwrap()[0].as_str(),
                Some("bound")
            );
        }
        let mut state = appliance();
        state.load_devices(&dir.0, 100).unwrap();
        let ticket = state
            .issue(Mode::Relay, ORIGIN, Some(names[0].clone()), 100)
            .unwrap();
        client.unlocked(true, &mut state);
        let inbox = dir.0.join("inbox");
        let mut carrier = Host {
            client,
            wire,
            state,
            desktop: FixtureDesktop {
                inbox: Some(inbox.clone()),
                ..FixtureDesktop::default()
            },
        };
        let mut phone = Phone {
            addr,
            host: &host,
            slot: &slots[0],
            cookie: String::new(),
        };
        let (code, proof) = carrier.call(
            &mut phone,
            "/v2/pair",
            1,
            payload(Json::object([("ticket", Json::from(ticket))]), None, None),
        );
        assert_eq!(code, 202);
        assert!(carrier
            .state
            .decide(proof.str_at("id").unwrap(), true, true, 101));
        assert_eq!(
            carrier
                .call(&mut phone, "/v2/pair", 2, payload(proof, None, None))
                .0,
            200
        );
        let (code, session) = carrier.call(
            &mut phone,
            "/v2/session",
            3,
            payload(Json::parse("{}").unwrap(), None, None),
        );
        assert_eq!(code, 200);
        assert_eq!(session.str_at("route"), Some("relay"));
        let (code, status) = carrier.call(
            &mut phone,
            "/v2/status",
            4,
            payload(Json::parse("{}").unwrap(), None, None),
        );
        assert_eq!(code, 200);
        assert_eq!(status.bool_at("ok"), Some(true));
        let args = || {
            payload(
                Json::parse(r#"{"enabled":true}"#).unwrap(),
                session.str_at("csrf"),
                session.str_at("challenge"),
            )
        };
        assert_eq!(
            carrier.call(&mut phone, "/v2/resume/toggle", 5, args()).0,
            200
        );
        assert_eq!(
            carrier.call(&mut phone, "/v2/resume/toggle", 6, args()).0,
            403
        );
        let replay = slots[0]
            .seal_request(
                "/v2/status",
                4,
                [4; 16],
                &payload(Json::parse("{}").unwrap(), None, None),
            )
            .unwrap();
        assert_ne!(carrier.exchange(&mut phone, "/v2/status", &replay).0, 200);
        let stale = slots[0]
            .seal_request(
                "/v2/status",
                5,
                [19; 16],
                &payload(Json::parse("{}").unwrap(), None, None),
            )
            .unwrap();
        assert_ne!(carrier.exchange(&mut phone, "/v2/status", &stale).0, 200);
        assert_eq!(
            Json::parse_bytes(&fs::read(&counters).unwrap())
                .unwrap()
                .int_at(&names[0]),
            Some(6)
        );
        let mut other = Phone {
            addr,
            host: &host,
            slot: &slots[1],
            cookie: phone.cookie.clone(),
        };
        let changed = slots[0]
            .seal_request(
                "/v2/status",
                7,
                [7; 16],
                &payload(Json::parse("{}").unwrap(), None, None),
            )
            .unwrap();
        assert_ne!(carrier.exchange(&mut other, "/v2/status", &changed).0, 200);
        assert_eq!(
            carrier
                .call(
                    &mut other,
                    "/v2/status",
                    7,
                    payload(Json::parse("{}").unwrap(), None, None)
                )
                .0,
            403
        );
        let epoch = carrier.state.epoch();
        relay.shutdown();
        assert!(!matches!(
            carrier.client.service_one(
                &mut carrier.wire,
                &mut carrier.state,
                &mut carrier.desktop,
                102
            ),
            Ok(true)
        ));
        assert_ne!(carrier.state.epoch(), epoch);
        let prior_csrf = session.str_at("csrf").unwrap();
        let mut stale = appliance();
        stale.load_devices(&dir.0, 102).unwrap();
        for restart in [false, true] {
            // First replace only the relay. Then discard the entire desktop
            // instance and recreate it with the same private data directory.
            if restart {
                carrier.state = Mobile::new([55; 32]);
                carrier.state.enabled = true;
                carrier.state.load_devices(&dir.0, 103).unwrap();
            }
            relay =
                Relay::bind(Config::new(ORIGIN, &allow, &public, "127.0.0.1", 0).unwrap()).unwrap();
            phone.addr = relay.local_addr();
            carrier.wire = LoopbackWire::connect(phone.addr, ORIGIN).unwrap();
            carrier.client =
                Client::new(ORIGIN.into(), host.clone(), FileCounters(counters.clone()));
            carrier
                .client
                .authenticate(&mut carrier.wire, &encode(&secret))
                .unwrap();
            carrier.client.unlocked(true, &mut carrier.state);
            let bindings = carrier
                .client
                .restored_bindings(&carrier.state, 103)
                .unwrap();
            assert_eq!(bindings.len(), 1);
            for (name, _, record) in bindings {
                assert_eq!(name, names[0]);
                carrier.wire.send(&record).unwrap();
                assert_eq!(
                    carrier.wire.recv().unwrap().unwrap().as_array().unwrap()[0].as_str(),
                    Some("bound")
                );
            }
            let seq = if restart { 20 } else { 10 };
            assert_ne!(carrier.exchange(&mut phone, "/v2/status", &replay).0, 200);
            assert_eq!(
                carrier.call(&mut phone, "/v2/resume/toggle", seq, args()).0,
                403
            );
            let (code, renewed) = carrier.call(
                &mut phone,
                "/v2/session",
                seq + 1,
                payload(Json::parse("{}").unwrap(), None, None),
            );
            assert_eq!(code, 200);
            if restart {
                assert_ne!(renewed.str_at("csrf"), Some(prior_csrf));
            }
            assert_eq!(
                carrier
                    .call(
                        &mut phone,
                        "/v2/status",
                        seq + 2,
                        payload(Json::parse("{}").unwrap(), None, None)
                    )
                    .0,
                200
            );
            if restart {
                let content = [0xa5; 24 * 1024];
                carrier.upload(&mut phone, seq + 3, &content);
                let stored = fs::read(inbox.join("relay.bin")).unwrap();
                assert_eq!(
                    nx_vault::sha256::sha256(&stored),
                    nx_vault::sha256::sha256(&content)
                );
                assert_eq!(fs::read_dir(&inbox).unwrap().count(), 1);
            }
            relay.shutdown();
            carrier.client.disconnect(&mut carrier.state);
        }
        let devices = carrier.state.devices(104);
        let id = devices.as_array().unwrap()[0].str_at("id").unwrap();
        assert!(carrier
            .state
            .saved_slots("https://other.invalid", &host, 104)
            .is_empty());
        assert!(carrier
            .state
            .saved_slots(ORIGIN, &encode(&[1; 16]), 104)
            .is_empty());
        assert!(carrier
            .state
            .saved_slots(ORIGIN, &host, 104 + 30 * 86400)
            .is_empty());
        assert!(carrier.state.revoke(id));
        assert!(!stale.rename(id, "stale"));
        let mut after = appliance();
        after.load_devices(&dir.0, 105).unwrap();
        assert!(after.devices(105).as_array().unwrap().is_empty());
        assert!(after.saved_slots(ORIGIN, &host, 105).is_empty());
        fs::write(
            dir.0.join("mobile-paired.dat"),
            br#"{"schema":"nx-mobile-grants-v1","devices":[]}"#,
        )
        .unwrap();
        assert!(appliance().load_devices(&dir.0, 106).is_err());
    }
}
