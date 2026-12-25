use super::*;
use crate::bridge::Bridge;
use crate::ports::{
    Clock, FakeClock, FakeHttp, HttpRequest, HttpResponse, PortError, Ports, TransportError,
};
use crate::quota_net::{resume_policy_at, send_quota_loopback, PRIMARY_ENDPOINT};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ACTIVE: &str = "active@example.invalid";
const NEXT: &str = "next@example.invalid";
const POOL: &str = "pool@example.invalid";
const OTHER: &str = "other@example.invalid";

fn auth(email: &str, key: &str) -> Vec<u8> {
    let claims = format!(r#"{{"sub":"{key}","email":"{email}"}}"#);
    let claims = nx_vault::base64::encode_url_nopad(claims.as_bytes());
    format!(r#"{{"tokens":{{"account_id":"{key}","access_token":"fixture-{key}","id_token":"e30.{claims}.fixture"}}}}"#).into_bytes()
}

fn response(email: &str, key: &str, reset: i64) -> String {
    format!(
        r#"{{"email":"{email}","account_id":"{key}","plan_type":"plus","rate_limit":{{"allowed":true,"primary_window":{{"used_percent":20,"limit_window_seconds":18000,"reset_at":{reset}}},"secondary_window":{{"used_percent":40,"limit_window_seconds":604800,"reset_at":{reset}}}}}}}"#
    )
}

enum Reply {
    Drop,
    Quota,
    QuotaUsage(u8),
    Status(u16, &'static str),
    TruncatedStatus(u16, &'static str),
    Block,
    Wait(Arc<std::sync::atomic::AtomicBool>),
}

type Script = HashMap<String, VecDeque<Reply>>;

struct Loopback {
    port: u16,
    script: Arc<Mutex<Script>>,
    arrivals: mpsc::Receiver<(String, Instant)>,
    requests: Arc<Mutex<Vec<(String, Instant)>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Loopback {
    fn start(reset: i64) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = Arc::new(Mutex::new(Script::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_requests = requests.clone();
        let worker_script = script.clone();
        let (tx, arrivals) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok((socket, _)) = listener.accept() {
                    let (tx, script, requests) =
                        (tx.clone(), worker_script.clone(), worker_requests.clone());
                    std::thread::spawn(move || serve(socket, script, requests, tx, reset));
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        Self {
            port,
            script,
            arrivals,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn set(&self, key: &str, steps: impl IntoIterator<Item = Reply>) {
        self.script
            .lock()
            .unwrap()
            .insert(key.into(), steps.into_iter().collect());
    }

    fn sent(&self, key: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == key)
            .count()
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn serve(
    mut socket: TcpStream,
    script: Arc<Mutex<Script>>,
    requests: Arc<Mutex<Vec<(String, Instant)>>>,
    tx: mpsc::Sender<(String, Instant)>,
    reset: i64,
) {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut lines = BufReader::new(&mut socket);
    let mut line = String::new();
    if lines.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    if !line.contains(PRIMARY_ENDPOINT) {
        let _ = socket
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let mut key = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("ChatGPT-Account-Id") {
                key = value.trim().into();
            }
        }
    }
    let at = Instant::now();
    requests.lock().unwrap().push((key.clone(), at));
    let _ = tx.send((key.clone(), at));
    let action = script
        .lock()
        .unwrap()
        .get_mut(&key)
        .and_then(VecDeque::pop_front)
        .unwrap_or(Reply::Quota);
    if let Reply::Wait(ready) = &action {
        let deadline = at + Duration::from_secs(5);
        while !ready.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let (status, extra, body) = match action {
        Reply::Drop => return,
        Reply::Block => {
            std::thread::sleep(Duration::from_secs(15));
            return;
        }
        Reply::Status(code, header) => (code, header, "{}".into()),
        Reply::TruncatedStatus(code, headers) => {
            let _ = write!(socket, "HTTP/1.1 {code} Fixture\r\n{headers}Connection: close\r\nContent-Length: 50\r\n\r\n{{");
            return;
        }
        Reply::Quota | Reply::Wait(_) => (
            200,
            "",
            response(&format!("{key}@example.invalid"), &key, reset),
        ),
        Reply::QuotaUsage(used) => (
            200,
            "",
            response(&format!("{key}@example.invalid"), &key, reset)
                .replace("\"used_percent\":20", &format!("\"used_percent\":{used}")),
        ),
    };
    let _ = write!(
        socket,
        "HTTP/1.1 {status} Fixture\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

struct LocalHttp(u16);
impl HttpPort for LocalHttp {
    fn send(&self, _: &HttpRequest) -> std::result::Result<HttpResponse, PortError> {
        Err(PortError::Unavailable)
    }

    fn send_quota(
        &self,
        request: &HttpRequest,
        timeout: u64,
        cancel: Option<&CancelFlag>,
        on_send: &mut dyn FnMut(),
    ) -> std::result::Result<HttpResponse, PortError> {
        send_quota_loopback(request, self.0, timeout, cancel, on_send)
    }
}

struct ScheduledResponses(Mutex<VecDeque<HttpResponse>>);

impl HttpPort for ScheduledResponses {
    fn send(&self, _: &HttpRequest) -> std::result::Result<HttpResponse, PortError> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(PortError::Unavailable)
    }
}

struct Fixture {
    root: PathBuf,
    bridge: Bridge,
    clock: FakeClock,
    store: Store,
    server: Loopback,
}

impl Fixture {
    fn new(names: &[&str]) -> Self {
        let root =
            std::env::temp_dir().join(format!("nx-quota-schedule-{}", nx_vault::random_hex(12)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let paths: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        nx_vault::accounts::write_accounts(store.order_path(), &paths).unwrap();
        for name in names {
            store
                .write_snapshot(name, &auth(name, name.split_once('@').unwrap().0))
                .unwrap();
        }
        store
            .write_live_raw(&auth(names[0], names[0].split_once('@').unwrap().0))
            .unwrap();
        let clock = FakeClock::new(SystemClock.now_unix());
        let server = Loopback::start(clock.now_unix() + 600);
        let mut ports = Ports::headless();
        ports.clock = Box::new(clock.clone());
        let mut service = Service::with_ports(ports).with_store(store.clone());
        service.enable_quota_schedule();
        let jobs = service.extra.quota_jobs.as_mut().unwrap();
        jobs.http = Arc::new(LocalHttp(server.port));
        jobs.clock = Arc::new(clock.clone());
        Self {
            root,
            bridge: Bridge::new(service),
            clock,
            store,
            server,
        }
    }

    fn call(&mut self, method: &str, args: Vec<Json>) -> Json {
        self.bridge.dispatch_value(
            1,
            &Json::object([
                ("id", 1.into()),
                ("method", method.into()),
                ("args", Json::Array(args)),
            ]),
        )
    }

    fn row(&mut self, email: &str) -> Json {
        let data = self.call("get_data", vec![]);
        data.get_path(&["result", "accounts"])
            .and_then(Json::as_array)
            .unwrap_or_else(|| panic!("{data:?}"))
            .iter()
            .find(|row| row.str_at("email") == Some(email))
            .unwrap()
            .clone()
    }

    fn pump(&mut self) {
        self.bridge.service_mut().poll_quota_schedule(|| true);
    }

    fn advance(&mut self, seconds: i64) {
        assert!((0..30).contains(&seconds));
        self.clock.advance(seconds);
        self.clock
            .set_monotonic(self.clock.monotonic_ms() + seconds as u64 * 1_000);
        self.pump();
    }

    fn switch_fixture(&mut self, active: &str, next: &str) {
        self.store
            .write_live_raw(&self.store.read_snapshot(active).unwrap())
            .unwrap();
        self.bridge
            .service_mut()
            .settings
            .set("relay_pick", next.into());
        self.advance(1);
    }

    fn until(&mut self, ready: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(self) {
            if Instant::now() >= deadline {
                let log =
                    std::fs::read_to_string(self.store.data_dir().join("quota-refresh.jsonl"));
                panic!(
                    "fixture did not reach expected state; log {log:?}; state {:?}",
                    self.call("get_data", vec![])
                        .get_path(&["result", "accounts"])
                );
            }
            self.pump();
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn wait_for_delivery(&mut self) {
        // Advancing past the request budget while a loopback response is still
        // in flight would turn a scheduling assertion into a timeout test.
        self.until(|f| {
            f.bridge
                .service()
                .extra
                .quota_jobs
                .as_ref()
                .unwrap()
                .running
                .iter()
                .all(Option::is_none)
        });
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.bridge.service_mut().stop_quota_schedule();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn eighty_percent_uses_the_active_lane_and_a_shorter_cadence() {
    for (used, second_at) in [(79, 120), (80, 16)] {
        let mut fixture = Fixture::new(&[ACTIVE]);
        fixture
            .server
            .set("active", [Reply::QuotaUsage(used), Reply::QuotaUsage(used)]);
        fixture.pump();
        fixture.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));
        let first = fixture.row(ACTIVE).int_at("fetched_at").unwrap();
        // Reconcile the newly delivered snapshot before testing its deadline.
        fixture.advance(1);
        for _ in 2..second_at {
            fixture.advance(1);
        }
        assert_eq!(fixture.server.sent("active"), 1, "usage {used}");
        fixture.advance(1);
        fixture.until(|f| {
            f.server.sent("active") == 2
                && f.row(ACTIVE)
                    .int_at("fetched_at")
                    .is_some_and(|stamp| stamp > first)
        });
        if used == 80 {
            fixture.advance(19);
            assert_eq!(fixture.server.sent("active"), 2);
            fixture.advance(1);
            fixture.until(|f| f.server.sent("active") == 3);
        }
    }
}

#[test]
fn quota_schedule_loopback_retry_retains_snapshot_counts_rounds_and_reopens() {
    let mut fixture = Fixture::new(&[ACTIVE]);
    fixture.server.set("active", [Reply::Drop, Reply::Quota]);
    assert_eq!(
        fixture
            .call("refresh", vec![])
            .get_path(&["result", "accepted"]),
        Some(&true.into())
    );
    fixture.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));
    assert_eq!(fixture.server.sent("active"), 2);
    let fetched = fixture.row(ACTIVE).int_at("fetched_at").unwrap();
    for failures in 1..=3 {
        fixture
            .server
            .set("active", [Reply::Status(503, ""), Reply::Status(503, "")]);
        assert!(resume_policy_at(
            fixture.bridge.service().quota_state.as_ref().unwrap(),
            ACTIVE,
            SystemClock.now_unix() as f64
        )
        .unwrap());
        assert_eq!(
            fixture
                .call("refresh_one", vec![ACTIVE.into()])
                .get_path(&["result", "accepted"]),
            Some(&true.into())
        );
        fixture.until(|f| f.row(ACTIVE).int_at("quota_failures") == Some(failures));
        let row = fixture.row(ACTIVE);
        assert_eq!(row.int_at("fetched_at"), Some(fetched));
        assert_eq!(
            row.get("windows").and_then(Json::as_array).unwrap().len(),
            2
        );
        assert_eq!(fixture.server.sent("active"), 2 + failures as usize * 2);
        if failures == 1 {
            fixture.call("refresh_one", vec![ACTIVE.into()]);
            fixture.until(|f| f.bridge.service().extra.operation.is_none());
            assert_eq!(fixture.row(ACTIVE).int_at("quota_failures"), Some(1));
            assert_eq!(fixture.server.sent("active"), 4);
        }
    }
    let restart = Service::new()
        .with_store(fixture.store.clone())
        .public_accounts();
    let restored = &restart.as_array().unwrap()[0];
    assert_eq!(restored.int_at("quota_failures"), Some(3));
    assert_eq!(restored.int_at("fetched_at"), Some(fetched));
    let retained = AccountQuota::from_json(restored).unwrap();
    assert!(!retained.usable_windows((fetched + 601) as f64, true));
    assert!(!retained.paid_target(fetched as f64));
    let log =
        std::fs::read_to_string(fixture.store.data_dir().join("quota-refresh.jsonl")).unwrap();
    assert!(log.contains("\"retained_snapshot\":true"));
    assert!(
        !log.contains(ACTIVE) && !log.contains("fixture-active") && !log.contains("Authorization")
    );
}

#[test]
fn quota_schedule_loopback_preserves_429_and_401_with_truncated_bodies() {
    let mut f = Fixture::new(&[ACTIVE, POOL]);
    f.server.set(
        "active",
        [Reply::TruncatedStatus(429, "Retry-After: 180\r\n")],
    );
    f.call("refresh_one", vec![ACTIVE.into()]);
    f.until(|f| f.row(ACTIVE).int_at("error_code") == Some(429));
    assert_eq!(f.server.sent("active"), 1);
    assert!(f.row(ACTIVE).int_at("retry_at").unwrap() >= SystemClock.now_unix() + 178);
    f.call("refresh_one", vec![POOL.into()]);
    f.until(|f| f.bridge.service().extra.operation.is_none());
    assert_eq!(f.server.sent("pool"), 0);

    let mut f = Fixture::new(&[ACTIVE]);
    f.server.set("active", [Reply::TruncatedStatus(401, "")]);
    f.call("refresh_one", vec![ACTIVE.into()]);
    f.until(|f| f.row(ACTIVE).str_at("error_code") == Some("reauth_required"));
    assert_eq!(f.server.sent("active"), 1);
}

#[test]
fn quota_schedule_delivers_rotated_quota_and_relogin_after_grant_denial() {
    for renews in [true, false] {
        let mut fixture = Fixture::new(&[ACTIVE]);
        let mut original = Json::parse_bytes(&fixture.store.read_live_raw().unwrap()).unwrap();
        original
            .get_mut("tokens")
            .unwrap()
            .set("refresh_token", "fixture-refresh".into());
        let original = original.to_bytes().unwrap();
        fixture.store.write_live_raw(&original).unwrap();
        fixture.store.write_snapshot(ACTIVE, &original).unwrap();
        let mut responses = VecDeque::from([HttpResponse {
            status: 401,
            headers: vec![],
            body: b"{}".to_vec(),
        }]);
        if renews {
            responses.push_back(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"access_token":"fixture-renewed","refresh_token":"fixture-next-grant"}"#
                    .to_vec(),
            });
            responses.push_back(HttpResponse {
                status: 200,
                headers: vec![],
                body: response(ACTIVE, "active", fixture.clock.now_unix() + 600).into_bytes(),
            });
        } else {
            responses.push_back(HttpResponse {
                status: 400,
                headers: vec![],
                body: br#"{"error":"invalid_grant"}"#.to_vec(),
            });
        }
        fixture
            .bridge
            .service_mut()
            .extra
            .quota_jobs
            .as_mut()
            .unwrap()
            .http = Arc::new(ScheduledResponses(Mutex::new(responses)));
        fixture.call("refresh_one", vec![ACTIVE.into()]);
        if renews {
            fixture.until(|fixture| fixture.row(ACTIVE).bool_at("ok") == Some(true));
            assert_ne!(fixture.store.read_live_raw().unwrap(), original);
            assert_eq!(
                fixture.store.read_live_raw().unwrap(),
                fixture.store.read_snapshot(ACTIVE).unwrap()
            );
        } else {
            fixture.until(|fixture| {
                fixture.row(ACTIVE).str_at("error_code") == Some("reauth_required")
            });
            assert_eq!(fixture.row(ACTIVE).bool_at("paused"), Some(true));
            assert_eq!(fixture.store.read_live_raw().unwrap(), original);
        }
    }
}

#[test]
fn quota_schedule_delivers_relogin_when_a_mirrored_grant_is_rejected() {
    struct ActiveQuota {
        original_requested: mpsc::Sender<()>,
        mirror_completed: Mutex<mpsc::Receiver<()>>,
        renewed_requests: std::sync::atomic::AtomicUsize,
    }

    impl HttpPort for ActiveQuota {
        fn send(&self, request: &HttpRequest) -> std::result::Result<HttpResponse, PortError> {
            let auth = request
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("Authorization"))
                .map(|(_, value)| value.as_str());
            match auth {
                Some("Bearer fixture-active") => {
                    self.original_requested.send(()).unwrap();
                    self.mirror_completed
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
                Some("Bearer fixture-renewed") => {
                    self.renewed_requests
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                _ => panic!("unexpected quota request"),
            }
            Ok(HttpResponse {
                status: 401,
                headers: vec![],
                body: b"{}".to_vec(),
            })
        }
    }

    let mut fixture = Fixture::new(&[ACTIVE]);
    let mut original = Json::parse_bytes(&fixture.store.read_live_raw().unwrap()).unwrap();
    original
        .get_mut("tokens")
        .unwrap()
        .set("refresh_token", "fixture-refresh".into());
    let original = original.to_bytes().unwrap();
    fixture.store.write_live_raw(&original).unwrap();
    fixture.store.write_snapshot(ACTIVE, &original).unwrap();
    let state = fixture
        .bridge
        .service()
        .quota_state
        .as_ref()
        .unwrap()
        .clone();
    let (started, request) = mpsc::channel();
    let (release, mirror_completed) = mpsc::channel();
    let active = Arc::new(ActiveQuota {
        original_requested: started,
        mirror_completed: Mutex::new(mirror_completed),
        renewed_requests: Default::default(),
    });
    fixture
        .bridge
        .service_mut()
        .extra
        .quota_jobs
        .as_mut()
        .unwrap()
        .http = active.clone();
    fixture.call("refresh_one", vec![ACTIVE.into()]);
    request.recv_timeout(Duration::from_secs(5)).unwrap();

    // The snapshot renews the shared grant while the scheduled active request
    // still has its original access token in flight.
    let snapshot = FakeHttp::new();
    for (status, body) in [
        (401, b"{}".to_vec()),
        (
            200,
            br#"{"access_token":"fixture-renewed","refresh_token":"fixture-next-grant"}"#.to_vec(),
        ),
        (
            200,
            response(ACTIVE, "active", fixture.clock.now_unix() + 600).into_bytes(),
        ),
    ] {
        snapshot.push_response(HttpResponse {
            status,
            headers: vec![],
            body,
        });
    }
    let result = QuotaNet::new(&snapshot, &fixture.clock, &state)
        .foreground(Tier::Pool.index())
        .query(ACTIVE, false, QueryMode::Preflight, None);
    release.send(()).unwrap();
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_ne!(fixture.store.read_live_raw().unwrap(), original);
    fixture.until(|fixture| fixture.row(ACTIVE).str_at("error_code") == Some("reauth_required"));
    assert_eq!(fixture.row(ACTIVE).bool_at("paused"), Some(true));
    assert_eq!(
        active
            .renewed_requests
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    let next = FakeHttp::new();
    let result = QuotaNet::new(&next, &fixture.clock, &state).query(
        ACTIVE,
        true,
        QueryMode::Preflight,
        None,
    );
    assert_eq!(result.str_at("error_code"), Some("reauth_required"));
    assert_eq!(result.bool_at("policy_shortcut"), Some(true));
    assert!(next.requests().is_empty());
}

#[test]
fn quota_schedule_fake_timeout_retries_and_certificate_does_not() {
    let f = Fixture::new(&[ACTIVE]);
    let http = FakeHttp::new();
    let state = f.bridge.service().quota_state.as_ref().unwrap();
    let net = QuotaNet::new(&http, &f.clock, state).scheduled(RefreshContext {
        tier: Tier::Active,
        trigger: "test",
        recovering: false,
    });
    http.push_error(PortError::Timeout);
    http.push_response(HttpResponse {
        status: 200,
        headers: vec![],
        body: response(ACTIVE, "active", f.clock.now_unix() + 600).into_bytes(),
    });
    assert_eq!(
        net.query(ACTIVE, true, QueryMode::Preflight, None)
            .bool_at("ok"),
        Some(true)
    );
    assert_eq!(http.requests().len(), 2);
    assert!((700..=1_300).contains(&f.clock.monotonic_ms()));
    http.push_error(PortError::Transport(TransportError::Certificate));
    let result = net.query(ACTIVE, true, QueryMode::Preflight, None);
    assert_eq!(result.str_at("error_code"), Some("tls_certificate"));
    assert_eq!(http.requests().len(), 3);
}

#[test]
fn quota_schedule_low_budget_and_errors_leave_promoted_accounts_eligible() {
    let f = Fixture::new(&[ACTIVE]);
    let state = f.bridge.service().quota_state.as_ref().unwrap();
    let http = FakeHttp::new();
    let net = |tier| {
        QuotaNet::new(&http, &f.clock, state).scheduled(RefreshContext {
            tier,
            trigger: "test",
            recovering: false,
        })
    };
    let query = |tier| net(tier).query(ACTIVE, true, QueryMode::Preflight, None);
    http.push_response(HttpResponse {
        status: 403,
        headers: vec![],
        body: b"{}".to_vec(),
    });
    assert_eq!(query(Tier::Pool).int_at("error_code"), Some(403));
    let success = HttpResponse {
        status: 200,
        headers: vec![],
        body: response(ACTIVE, "active", f.clock.now_unix() + 1_200).into_bytes(),
    };
    http.push_response(success.clone());
    assert_eq!(query(Tier::Active).bool_at("ok"), Some(true));
    assert!(resume_policy_at(state, ACTIVE, f.clock.now_unix() as f64).unwrap());
    for _ in 0..2 {
        http.push_error(PortError::Transport(TransportError::Reset));
        http.push_response(success.clone());
        assert_eq!(query(Tier::Pool).bool_at("ok"), Some(true));
    }
    assert_eq!(query(Tier::Pool).str_at("error_code"), Some("deferred"));
    assert_eq!(http.requests().len(), 6);
    http.push_response(success.clone());
    assert_eq!(query(Tier::NextUp).bool_at("ok"), Some(true));
    f.clock.set_monotonic(600_000);
    http.push_response(success);
    assert_eq!(query(Tier::Pool).bool_at("ok"), Some(true));
}

#[test]
fn manual_refresh_rechecks_a_persisted_403_and_restores_background_queries() {
    let f = Fixture::new(&[ACTIVE]);
    let state = f.bridge.service().quota_state.as_ref().unwrap();
    let http = FakeHttp::new();
    let background = QuotaNet::new(&http, &f.clock, state).scheduled(RefreshContext {
        tier: Tier::Active,
        trigger: "periodic",
        recovering: false,
    });
    let manual = QuotaNet::new(&http, &f.clock, state)
        .scheduled(RefreshContext {
            tier: Tier::Active,
            trigger: "manual_all",
            recovering: false,
        })
        .foreground(0);
    let query = |net: &QuotaNet<'_, FakeHttp, FakeClock>| {
        net.query(ACTIVE, true, QueryMode::Preflight, None)
    };
    let reply = |status, body| {
        http.push_response(HttpResponse {
            status,
            headers: vec![],
            body,
        })
    };
    reply(403, b"{}".to_vec());
    let denied = query(&QuotaNet::new(&http, &f.clock, state));
    assert_eq!(denied.int_at("error_code"), Some(403));
    assert_eq!(denied.bool_at("request_sent"), Some(true));
    let paused = query(&background);
    assert_eq!(paused.int_at("error_code"), Some(403));
    assert_eq!(paused.bool_at("request_sent"), Some(false));
    assert_eq!(paused.bool_at("policy_shortcut"), Some(true));
    assert_eq!(http.requests().len(), 1);

    reply(403, b"{}".to_vec());
    assert_eq!(query(&manual).bool_at("request_sent"), Some(true));
    let success = response(ACTIVE, "active", f.clock.now_unix() + 600).into_bytes();
    reply(200, success.clone());
    assert_eq!(query(&manual).bool_at("ok"), Some(true));
    reply(200, success);
    assert_eq!(query(&background).bool_at("ok"), Some(true));
    assert_eq!(http.requests().len(), 4);

    reply(429, b"{}".to_vec());
    assert_eq!(query(&manual).int_at("error_code"), Some(429));
    let limited = query(&manual);
    assert_eq!(limited.int_at("error_code"), Some(429));
    assert_eq!(limited.bool_at("policy_shortcut"), Some(true));
    assert_eq!(http.requests().len(), 5);
}

#[test]
fn manual_batch_reports_total_and_partial_failures_with_the_primary_reason() {
    let mut f = Fixture::new(&[ACTIVE, NEXT]);
    f.server
        .set("active", [Reply::Status(403, ""), Reply::Quota]);
    f.server
        .set("next", [Reply::Status(403, ""), Reply::Status(403, "")]);
    for updated in [0, 1] {
        let call = f.call("refresh", vec![]);
        let id = call
            .get_path(&["result", "operation_id"])
            .and_then(Json::as_str)
            .unwrap();
        f.until(|f| f.bridge.service().extra.operation.is_none());
        let result = f.bridge.service().extra.result.as_ref().unwrap();
        assert_eq!(result.str_at("id"), Some(id));
        assert_eq!(result.bool_at("ok"), Some(updated > 0));
        assert_eq!(result.int_at("completed"), Some(2));
        assert_eq!(result.int_at("updated"), Some(updated));
        assert_eq!(result.int_at("failed"), Some(2 - updated));
        assert_eq!(result.str_at("failure_reason"), Some("forbidden"));
    }
    assert_eq!(f.server.sent("active"), 2);
    assert_eq!(f.server.sent("next"), 2);
}

#[test]
fn quota_schedule_manual_refresh_tracks_every_account_with_exhausted_pool_budget() {
    let accounts = [
        ACTIVE,
        NEXT,
        POOL,
        OTHER,
        "five@example.invalid",
        "six@example.invalid",
        "seven@example.invalid",
        "eight@example.invalid",
    ];
    let mut f = Fixture::new(&accounts);
    let now = f.clock.now_unix();
    for email in accounts {
        cache_pool(&mut f, email, now + 600);
    }
    let state = f.bridge.service().quota_state.as_ref().unwrap();
    let http = FakeHttp::new();
    let low = QuotaNet::new(&http, &f.clock, state).scheduled(RefreshContext {
        tier: Tier::Pool,
        trigger: "test",
        recovering: false,
    });
    for _ in 0..5 {
        http.push_response(HttpResponse {
            status: 200,
            headers: vec![],
            body: response(ACTIVE, "active", now + 600).into_bytes(),
        });
        assert_eq!(
            low.query(ACTIVE, true, QueryMode::Preflight, None)
                .bool_at("ok"),
            Some(true)
        );
    }
    assert!(state.low_ready_at(0) > 0);
    let finish_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    f.server.set("active", [Reply::Wait(finish_active.clone())]);
    let response = f.call("refresh", vec![]);
    let id = response
        .get_path(&["result", "operation_id"])
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("{response:?}"));
    assert_eq!(
        f.bridge
            .service()
            .extra
            .operation
            .as_ref()
            .unwrap()
            .int_at("total"),
        Some(8)
    );
    assert_eq!(f.row(OTHER).bool_at("quota_pending"), Some(true));
    f.until(|f| {
        f.bridge
            .service()
            .extra
            .operation
            .as_ref()
            .and_then(|op| op.int_at("completed"))
            == Some(7)
    });
    assert_eq!(f.server.sent("active"), 1);
    assert_eq!(f.row(ACTIVE).bool_at("quota_pending"), Some(true));
    assert_eq!(f.row(OTHER).bool_at("quota_pending"), None);
    let repeated = f.call("refresh", vec![]);
    assert_eq!(
        repeated
            .get_path(&["result", "operation_id"])
            .and_then(Json::as_str),
        Some(id)
    );
    finish_active.store(true, std::sync::atomic::Ordering::Release);
    f.until(|f| f.bridge.service().extra.operation.is_none());
    for email in accounts {
        assert_eq!(f.row(email).bool_at("ok"), Some(true), "{email}");
        assert_eq!(f.server.sent(email.split_once('@').unwrap().0), 1);
    }
    let result = f.bridge.service().extra.result.as_ref().unwrap();
    assert_eq!(result.str_at("id"), Some(id));
    assert_eq!(result.int_at("completed"), Some(8));
    assert_eq!(result.int_at("failed"), Some(0));
    assert!(
        f.bridge
            .service()
            .quota_state
            .as_ref()
            .unwrap()
            .low_ready_at(8_000)
            > 8_000
    );
}

#[test]
fn full_refresh_does_not_delay_fresh_zero_switch_past_its_deadline() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut f = Fixture::new(&[ACTIVE, NEXT, POOL]);
    let now = f.clock.now_unix();
    let batch_stalled = Arc::new(AtomicBool::new(false));
    f.server.set("active", [Reply::QuotaUsage(100)]);
    f.server.set("pool", [Reply::Wait(batch_stalled.clone())]);
    super::super::update_state(&f.store, |state| {
        state.set(
            "settings",
            Json::object([
                ("auto_relay", true.into()),
                ("task_continuation", false.into()),
            ]),
        );
        state.set("relay_pick", NEXT.into());
        Ok(())
    })
    .unwrap();
    let service = f.bridge.service_mut();
    service.settings.set("auto_relay", true.into());
    service.settings.set("task_continuation", false.into());
    service.settings.set("relay_pick", NEXT.into());
    service.ports.process = Box::new(crate::ports::FakeProcess::new(false));
    service.isolate_test_relay_watcher();

    let batch = f.call("refresh", vec![]);
    let id = batch
        .get_path(&["result", "operation_id"])
        .unwrap()
        .as_str()
        .unwrap();
    f.until(|f| {
        f.server.sent("pool") == 1
            && f.bridge
                .service()
                .extra
                .operation
                .as_ref()
                .and_then(|op| op.int_at("completed"))
                == Some(2)
    });
    let service = f.bridge.service_mut();
    service.prepare_test_relay_from_hot_candidate(NEXT);
    assert!(service.poll_limit());
    assert_eq!(f.store.current_account().as_deref(), Some(NEXT));
    assert_eq!(f.clock.now_unix(), now);
    assert!(service.quota_pending(POOL));
    assert_eq!(
        service.extra.operation.as_ref().unwrap().str_at("id"),
        Some(id)
    );
    assert!(service
        .extra
        .quota_jobs
        .as_ref()
        .unwrap()
        .running
        .iter()
        .flatten()
        .any(|job| job.email == POOL && job.cancel.is_cancelled()));

    // The original request remains held until the fixture clock has advanced past the proof.
    f.clock.advance(31);
    f.clock.set_monotonic(31_000);
    batch_stalled.store(true, Ordering::Release);
    f.until(|f| f.bridge.service().extra.operation.is_none());
    let result = f.bridge.service().extra.result.as_ref().unwrap();
    assert_eq!(result.str_at("id"), Some(id));
    assert_eq!(result.int_at("completed"), Some(3));
    assert_eq!(result.int_at("failed"), Some(0));
    assert_eq!(f.store.current_account().as_deref(), Some(NEXT));
}

#[test]
fn quota_schedule_reads_legacy_cache_after_restart_and_replaces_it_only_with_real_quota() {
    let mut f = Fixture::new(&[ACTIVE, POOL, OTHER]);
    let now = f.clock.now_unix();
    let mut legacy = state_row(POOL, now - 30, now + 600);
    legacy.set("email", POOL.to_uppercase().into());
    legacy.set("fetched_at", Json::Float(now as f64 - 30.5));
    legacy.set("ok", true.into());
    legacy.set("plan", "plus".into());
    legacy.set(
        "quota_credential",
        f.store.snapshot_raw_fingerprint(POOL).unwrap().into(),
    );
    let mut mismatch = legacy.clone();
    mismatch.set("email", OTHER.into());
    mismatch.set("identity_key", "different-account".into());
    super::super::update_state(&f.store, |state| {
        state.set(
            "cache",
            Json::object([("accounts", Json::Array(vec![legacy.clone(), mismatch]))]),
        );
        Ok(())
    })
    .unwrap();
    let check_display = |row: Json| {
        assert_eq!(row.bool_at("quota_legacy"), Some(true));
        assert_eq!(row.bool_at("ok"), Some(false));
        assert_eq!(row.get("windows"), legacy.get("windows"));
        assert_eq!(row.get("quota_credential"), None);
        assert!(!AccountQuota::from_json(&row)
            .unwrap()
            .paid_target(now as f64));
    };
    check_display(f.row(POOL));
    assert_eq!(
        f.row(OTHER)
            .get("windows")
            .and_then(Json::as_array)
            .unwrap()
            .len(),
        0
    );
    let failure = Json::object([
        ("email", POOL.into()),
        ("attempted_at", now.into()),
        ("ok", false.into()),
        ("error_code", "network".into()),
        ("request_sent", true.into()),
    ]);
    f.bridge.service_mut().record_quota(&f.store, POOL, failure);
    check_display(f.row(POOL));
    f.bridge.service_mut().quota_results.clear();
    check_display(f.row(POOL));
    cache_pool(&mut f, POOL, now + 700);
    let updated = f.row(POOL);
    assert_eq!(updated.bool_at("quota_legacy"), None);
    assert_eq!(updated.bool_at("ok"), Some(true));
    assert_ne!(updated.get("windows"), legacy.get("windows"));
}

#[test]
fn quota_schedule_legacy_cache_requires_matching_workspace_or_credential() {
    let mut f = Fixture::new(&[ACTIVE, POOL]);
    let now = f.clock.now_unix();
    let original = state_row(POOL, now - 30, now + 600);
    let fingerprint = f.store.snapshot_raw_fingerprint(POOL).unwrap();
    let store = f.store.clone();
    let install = |legacy| {
        super::super::update_state(&store, |state| {
            state.set(
                "cache",
                Json::object([("accounts", Json::Array(vec![legacy]))]),
            );
            Ok(())
        })
        .unwrap();
    };
    install(original.clone());
    assert_eq!(
        f.row(POOL)
            .get("windows")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    f.store
        .write_snapshot(POOL, &auth(POOL, "new-workspace"))
        .unwrap();
    for (field, old, current) in [
        ("workspace_id", "pool", "new-workspace"),
        ("account_id", "pool", "new-workspace"),
        (
            "quota_credential",
            fingerprint.as_str(),
            &f.store.snapshot_raw_fingerprint(POOL).unwrap(),
        ),
    ] {
        let mut legacy = original.clone();
        legacy.set(field, old.into());
        install(legacy.clone());
        let row = f.row(POOL);
        assert_eq!(
            row.get("windows").unwrap().as_array().unwrap().len(),
            0,
            "{field}"
        );
        assert_eq!(row.get("quota_legacy"), None, "{field}");

        legacy.set(field, current.into());
        install(legacy);
        let row = f.row(POOL);
        assert_eq!(row.get("windows"), original.get("windows"), "{field}");
        assert_eq!(row.bool_at("quota_legacy"), Some(true), "{field}");
        assert_eq!(row.bool_at("identity_verified"), Some(false), "{field}");
    }
    let mut conflicting = original.clone();
    conflicting.set("workspace_id", "new-workspace".into());
    conflicting.set("quota_credential", fingerprint.into());
    install(conflicting);
    assert_eq!(f.row(POOL).get("quota_legacy"), None);
}

#[test]
fn quota_schedule_access_denial_blocks_legacy_cache_fallback() {
    let mut f = Fixture::new(&[ACTIVE, POOL]);
    let now = f.clock.now_unix();
    let mut legacy = state_row(POOL, now - 30, now + 600);
    legacy.set("account_id", "pool".into());
    super::super::update_state(&f.store, |state| {
        state.set(
            "cache",
            Json::object([("accounts", Json::Array(vec![legacy]))]),
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(f.row(POOL).bool_at("quota_legacy"), Some(true));
    f.bridge.service_mut().record_quota(
        &f.store,
        POOL,
        Json::object([
            ("email", POOL.into()),
            ("attempted_at", now.into()),
            ("ok", false.into()),
            ("error_code", 403.into()),
            ("paused", true.into()),
        ]),
    );
    f.bridge.service_mut().quota_results.clear();
    let row = f.row(POOL);
    assert_eq!(row.int_at("error_code"), Some(403));
    assert_eq!(row.get("quota_legacy"), None);
    assert_eq!(row.get("windows").unwrap().as_array().unwrap().len(), 0);
}

#[test]
fn quota_schedule_loopback_blocked_pool_does_not_delay_high_slots() {
    let mut f = Fixture::new(&[ACTIVE, NEXT, POOL]);
    f.server.set("pool", [Reply::Block]);
    let service = f.bridge.service_mut();
    let mut jobs = service.extra.quota_jobs.take().unwrap();
    let now = f.clock.monotonic_ms();
    let unix = f.clock.now_unix();
    jobs.reconcile(
        &service.public_accounts(),
        Some(ACTIVE),
        Some(NEXT),
        now,
        unix,
    );
    jobs.launch(service, &f.store, Tier::Pool, POOL.into(), now);
    assert_eq!(
        f.server
            .arrivals
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .0,
        "pool"
    );
    jobs.launch(service, &f.store, Tier::Active, ACTIVE.into(), now);
    let dispatched = Instant::now();
    jobs.launch(service, &f.store, Tier::NextUp, NEXT.into(), now);
    for _ in 0..2 {
        let (account, at) = f
            .server
            .arrivals
            .recv_timeout(Duration::from_millis(250))
            .unwrap();
        assert_ne!(account, "pool");
        assert!(at.saturating_duration_since(dispatched) <= Duration::from_millis(250));
    }
    jobs.cancel();
    service.extra.quota_jobs = Some(jobs);
}

fn state_row(email: &str, fetched: i64, reset: i64) -> Json {
    Json::object([
        ("email", email.into()),
        ("fetched_at", fetched.into()),
        (
            "windows",
            Json::Array(vec![Json::object([
                ("used", 20.into()),
                ("resets_at", reset.into()),
            ])]),
        ),
    ])
}

fn cache_pool(f: &mut Fixture, email: &str, reset: i64) {
    let mut row = state_row(email, f.clock.now_unix(), reset);
    row.set("ok", true.into());
    row.set("plan", "plus".into());
    f.bridge.service_mut().record_quota(&f.store, email, row);
}

#[test]
fn quota_schedule_wake_retries_fresh_pool_manual_waiter_and_finishes_operation() {
    let mut f = Fixture::new(&[ACTIVE, POOL, OTHER]);
    f.bridge.service_mut().settings.set(
        "auto_relay_excluded",
        Json::Array(vec![POOL.into(), OTHER.into()]),
    );
    let reset = f.clock.now_unix() + 600;
    cache_pool(&mut f, POOL, reset);
    cache_pool(&mut f, OTHER, reset);
    f.pump();
    f.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));
    f.server.set("pool", [Reply::Block, Reply::Quota]);
    let operation = f.call("refresh_one", vec![POOL.into()]);
    let id = operation
        .get_path(&["result", "operation_id"])
        .and_then(Json::as_str)
        .unwrap();
    f.until(|f| f.server.sent("pool") == 1);
    let service = f.bridge.service_mut();
    service.quota_environment(Some(false), false, false);
    service.quota_environment(Some(true), false, false);
    f.pump();
    f.advance(3);
    let active_wake_at = f.clock.now_unix();
    f.until(|f| f.row(ACTIVE).int_at("fetched_at") == Some(active_wake_at));
    assert_eq!(f.server.sent("active"), 2);
    f.advance(25);
    f.advance(25);
    assert_eq!(f.server.sent("pool"), 1);
    for _ in 0..3 {
        f.advance(20);
    }
    f.until(|f| f.bridge.service().extra.operation.is_none());
    assert_eq!(f.server.sent("pool"), 2);
    assert_eq!(f.server.sent("other"), 0);
    let result = f.bridge.service().extra.result.as_ref().unwrap();
    assert_eq!(result.str_at("id"), Some(id));
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_eq!(result.bool_at("quota_waiting"), Some(false));
}

#[test]
fn quota_schedule_reset_survives_worker_start_failure_and_policy_shortcut() {
    let mut f = Fixture::new(&[ACTIVE, POOL]);
    f.bridge
        .service_mut()
        .settings
        .set("auto_relay_excluded", Json::Array(vec![POOL.into()]));
    let reset = f.clock.now_unix() + 5;
    cache_pool(&mut f, POOL, reset);
    f.pump();
    f.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));
    let mut jobs = f.bridge.service_mut().extra.quota_jobs.take().unwrap();
    let due = jobs.queue[Tier::Pool.index()][POOL].resets.due().unwrap();
    let unix = f.clock.now_unix() + (due as i64 + 999) / 1_000;
    let service = f.bridge.service_mut();
    let state = service.quota_state.take().unwrap();
    jobs.launch(service, &f.store, Tier::Pool, POOL.into(), due);
    assert!(jobs.running[Tier::Pool.index()].is_none());
    assert_eq!(
        jobs.queue[Tier::Pool.index()][POOL].resets.due(),
        Some(due + 1_000)
    );
    assert_eq!(f.server.sent("pool"), 0);

    f.clock.set(unix + 1);
    f.clock.set_monotonic(due + 1_000);
    let http = FakeHttp::new();
    http.push_response(HttpResponse {
        status: 429,
        headers: vec![("Retry-After".into(), "61".into())],
        body: Vec::new(),
    });
    let limited =
        QuotaNet::new(&http, &f.clock, &state).query(ACTIVE, true, QueryMode::Preflight, None);
    assert_eq!(limited.int_at("error_code"), Some(429));
    service.quota_state = Some(state);
    jobs.last_tick = Some((f.clock.monotonic_ms(), f.clock.now_unix()));
    service.extra.quota_jobs = Some(jobs);
    f.pump();
    f.until(|f| {
        let jobs = f.bridge.service().extra.quota_jobs.as_ref().unwrap();
        jobs.queue[Tier::Pool.index()][POOL].resets.due() == Some(due + 62_000)
    });
    assert_eq!(f.server.sent("pool"), 0);
    for seconds in [24, 24, 14] {
        f.advance(seconds);
    }
    f.until(|f| f.server.sent("pool") == 1 && f.row(POOL).int_at("quota_sent_at").is_some());
    let jobs = f.bridge.service().extra.quota_jobs.as_ref().unwrap();
    assert!(jobs.queue[Tier::Pool.index()][POOL]
        .resets
        .due()
        .is_none_or(|next| next > f.clock.monotonic_ms()));
}

#[test]
fn quota_schedule_reset_stays_pending_when_transport_fails_before_send() {
    let mut f = Fixture::new(&[ACTIVE, POOL]);
    f.bridge
        .service_mut()
        .settings
        .set("auto_relay_excluded", Json::Array(vec![POOL.into()]));
    let malformed_auth = String::from_utf8(auth(POOL, "pool"))
        .unwrap()
        .replace("fixture-pool", r"fixture\r\npool");
    f.store
        .write_snapshot(POOL, malformed_auth.as_bytes())
        .unwrap();
    let reset = f.clock.now_unix() + 5;
    cache_pool(&mut f, POOL, reset);
    f.pump();
    f.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));

    let jobs = f.bridge.service_mut().extra.quota_jobs.as_mut().unwrap();
    let due = jobs.queue[Tier::Pool.index()][POOL].resets.due().unwrap();
    f.clock.set(f.clock.now_unix() + (due as i64 + 999) / 1_000);
    f.clock.set_monotonic(due);
    jobs.last_tick = Some((due, f.clock.now_unix()));
    f.pump();
    f.until(|f| f.row(POOL).str_at("error_code") == Some("schema"));

    assert_eq!(f.server.sent("pool"), 0);
    assert_eq!(f.row(POOL).int_at("quota_sent_at"), None);
    let jobs = f.bridge.service().extra.quota_jobs.as_ref().unwrap();
    assert_eq!(
        jobs.queue[Tier::Pool.index()][POOL].resets.due(),
        Some(due + 60_000)
    );
    assert_eq!(
        jobs.selected(Tier::Pool, due + 60_000).as_deref(),
        Some(POOL)
    );
}

#[test]
fn quota_schedule_loopback_switch_refreshes_stale_pool_and_reset_targets_one_account() {
    let mut f = Fixture::new(&[ACTIVE, NEXT, POOL, OTHER]);
    f.bridge
        .service_mut()
        .settings
        .set("relay_pick", NEXT.into());
    f.pump();
    f.until(|f| f.row(ACTIVE).bool_at("ok") == Some(true));
    f.advance(5);
    f.until(|f| f.row(NEXT).bool_at("ok") == Some(true));
    assert_eq!(f.server.sent("pool") + f.server.sent("other"), 0);

    f.switch_fixture(NEXT, ACTIVE);
    f.until(|f| f.server.sent("next") == 2 && f.server.sent("active") == 2);
    f.wait_for_delivery();
    f.advance(16);
    f.wait_for_delivery();
    f.advance(16);
    f.until(|f| {
        f.row(POOL).bool_at("ok") == Some(true) && f.row(OTHER).bool_at("ok") == Some(true)
    });
    assert_eq!(f.server.sent("pool"), 1);
    assert_eq!(f.server.sent("other"), 1);

    f.switch_fixture(ACTIVE, NEXT);
    f.until(|f| f.server.sent("next") == 3 && f.server.sent("active") == 3);
    f.wait_for_delivery();
    f.advance(17);
    f.advance(17);
    assert_eq!(f.server.sent("pool") + f.server.sent("other"), 2);

    let reset = f.clock.now_unix() + 5;
    let stamp = f.clock.now_unix();
    let mut row = state_row(POOL, stamp, reset);
    row.set("ok", true.into());
    row.set("plan", "plus".into());
    f.bridge.service_mut().record_quota(&f.store, POOL, row);
    f.advance(1);
    f.advance(3);
    assert_eq!(f.server.sent("pool"), 1);
    f.advance(18);
    f.wait_for_delivery();
    f.advance(18);
    f.until(|f| {
        f.row(POOL)
            .int_at("fetched_at")
            .is_some_and(|at| at > stamp)
    });
    assert_eq!(f.server.sent("pool"), 2);
    assert_eq!(f.server.sent("other"), 1);
    let log = std::fs::read_to_string(f.store.data_dir().join("quota-refresh.jsonl")).unwrap();
    assert!(log.contains("\"trigger\":\"switch_pool\""));
    assert!(log.contains("\"trigger\":\"window_reset\""));
}

#[test]
fn quota_schedule_switch_debounce_precise_window_and_wake_generation() {
    let now = 12_000;
    let unix = 2_000;
    let rows = Json::Array(vec![
        state_row(ACTIVE, unix - 30, unix + 600),
        state_row(NEXT, unix - 30, unix + 700),
        state_row(POOL, unix - 400, unix + 30),
    ]);
    let mut jobs = QuotaJobs::default();
    jobs.reconcile(&rows, Some(ACTIVE), Some(NEXT), now, unix);
    assert_eq!(jobs.queue[Tier::Pool.index()][POOL].due, NEVER);
    let reset = jobs.queue[Tier::Pool.index()][POOL].resets.due().unwrap();
    assert_eq!(jobs.selected(Tier::Pool, reset - 1), None);
    assert_eq!(jobs.selected(Tier::Pool, reset).as_deref(), Some(POOL));

    jobs.reconcile(&rows, Some(NEXT), Some(ACTIVE), now + 100, unix);
    let pool_due = jobs.queue[Tier::Pool.index()][POOL].due;
    assert!((now + 3_100..=now + 30_100).contains(&pool_due));
    jobs.reconcile(&rows, Some(ACTIVE), Some(NEXT), now + 1_000, unix + 1);
    assert_eq!(jobs.queue[Tier::Pool.index()][POOL].due, pool_due);
    jobs.restore(now + 80_000, unix + 80);
    assert_eq!(jobs.queue[Tier::Pool.index()][POOL].resets.due(), None);
    assert_eq!(jobs.selected(Tier::Pool, pool_due + 80_000), None);
    jobs.observe_network(now + 80_000, || false);
    jobs.observe_network(now + 85_000, || true);
    assert_eq!(jobs.selected(Tier::Active, now + 86_999), None);
    assert_eq!(
        jobs.selected(Tier::Active, now + 87_000).as_deref(),
        Some(ACTIVE)
    );
    assert_eq!(jobs.selected(Tier::NextUp, now + 87_000), None);
    assert_eq!(jobs.generation, 1);
}
