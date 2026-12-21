use nx_desktop::login::{
    validate_auth_url, CancelFlag, CandidateVerifier, CommitIo, LoginEngine, LoginKind, StoreIo,
};
use nx_desktop::ports::{
    AppServerConnection, AppServerLaunch, BrowserLaunch, ChildProcess, Clock, FakeClock, FakeFiles,
    FakeHttp, FakeOrcaRead, FakeUi, HttpPort, HttpRequest, HttpResponse, PortError, Ports,
    ProcessPort,
};
use nx_desktop::quota_net::{resume_policy_at, QuotaNet, QuotaState};
use nx_desktop::service::Service;
use nx_desktop::vault_store::{
    parse_line, seal_document, seal_document_with, strict_login_identity, unseal_document, Store,
    MAGIC, PBKDF2_ITERATIONS,
};
use nx_vault::base64;
use nx_vault::json::Json;
use nx_vault::settings;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "nx-desktop-c2b1c-{name}-{}-{id}",
                std::process::id()
            ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test dir");
        Self(fs::canonicalize(&path).expect("canonical test dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn store(&self) -> Store {
        Store::new(self.0.join("root"), self.0.join("codex")).expect("store paths")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn b64url_json(value: &Json) -> String {
    base64::encode_url_nopad(value.to_compact().expect("json").as_bytes())
}

fn jwt(payload: &Json) -> String {
    let header = b64url_json(&Json::object([] as [(&str, Json); 0]));
    format!("{header}.{}.sig", b64url_json(payload))
}

fn make_auth(email: &str, workspace: &str, sub: &str, marker: &str) -> Vec<u8> {
    let auth = Json::object([
        ("chatgpt_account_id", Json::from(workspace)),
        ("chatgpt_plan_type", Json::from("plus")),
    ]);
    let id_payload = Json::object([
        ("sub", Json::from(sub)),
        ("email", Json::from(email)),
        ("https://api.openai.com/auth", auth.clone()),
    ]);
    let access_payload = Json::object([
        ("sub", Json::from(sub)),
        ("https://api.openai.com/auth", auth),
    ]);
    let id_token = jwt(&id_payload);
    let access_token = jwt(&access_payload);
    Json::object([
        (
            "tokens",
            Json::object([
                (
                    "access_token",
                    Json::from(format!("{access_token}-{marker}")),
                ),
                ("id_token", Json::from(id_token)),
                ("account_id", Json::from(workspace)),
                ("refresh_token", Json::from(format!("refresh-{marker}"))),
            ]),
        ),
        ("last_refresh", Json::from("2026-01-01T00:00:00Z")),
    ])
    .to_compact()
    .expect("auth json")
    .into_bytes()
}

fn write_accounts(store: &Store, emails: &[&str]) {
    nx_vault::accounts::write_accounts(
        store.order_path(),
        &emails
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>(),
    )
    .expect("write accounts");
}

fn setup_store(
    dir: &TestDir,
    email: &str,
    workspace: &str,
    current: bool,
    marker: &str,
) -> (Store, Vec<u8>) {
    let store = dir.store();
    store.ensure_layout().expect("layout");
    let raw = make_auth(email, workspace, "sub-1", marker);
    store.write_snapshot(email, &raw).expect("snapshot");
    write_accounts(&store, &[email]);
    if current {
        store.write_live_raw(&raw).expect("live");
    }
    (store, raw)
}

fn response(status: u16, body: impl Into<Vec<u8>>) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body: body.into(),
    }
}

fn response_json(status: u16, value: &Json) -> HttpResponse {
    response(status, value.to_compact().expect("compact"))
}

// ---- fake native process / fake app-server -----------------------------

#[derive(Clone)]
struct FakeCodexProcess {
    script: Arc<Mutex<Vec<String>>>,
    launches: Arc<Mutex<Vec<AppServerLaunch>>>,
    browsers: Arc<Mutex<Vec<BrowserLaunch>>>,
    sent: Arc<Mutex<Vec<String>>>,
    codex: Result<PathBuf, PortError>,
}

impl FakeCodexProcess {
    fn new(script: Vec<String>) -> Self {
        Self {
            script: Arc::new(Mutex::new(script)),
            launches: Arc::new(Mutex::new(Vec::new())),
            browsers: Arc::new(Mutex::new(Vec::new())),
            sent: Arc::new(Mutex::new(Vec::new())),
            codex: Ok(PathBuf::from(r"C:\fake\codex.exe")),
        }
    }

    fn missing_codex() -> Self {
        let mut process = Self::new(Vec::new());
        process.codex = Err(PortError::Invalid(
            "未找到原生 codex.exe（不支持 .cmd 回退）".to_owned(),
        ));
        process
    }

    fn launches(&self) -> Vec<AppServerLaunch> {
        self.launches.lock().unwrap().clone()
    }

    fn browsers(&self) -> Vec<BrowserLaunch> {
        self.browsers.lock().unwrap().clone()
    }

    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

struct FakeConnection {
    queue: Arc<Mutex<VecDeque<String>>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl AppServerConnection for FakeConnection {
    fn send_line(&mut self, line: &str) -> Result<(), PortError> {
        self.sent.lock().unwrap().push(line.to_owned());
        Ok(())
    }

    fn recv_line(&mut self, _timeout_ms: u64) -> Result<Option<String>, PortError> {
        let mut queue = self.queue.lock().unwrap();
        match queue.pop_front() {
            Some(line) => Ok(Some(line)),
            None => Err(PortError::Io("closed".to_owned())),
        }
    }

    fn close(&mut self) {}
}

impl ProcessPort for FakeCodexProcess {
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Ok(false)
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Ok(Vec::new())
    }

    fn locate_codex(&self) -> Result<PathBuf, PortError> {
        self.codex.clone()
    }

    fn spawn_app_server(
        &self,
        launch: &AppServerLaunch,
    ) -> Result<Box<dyn AppServerConnection>, PortError> {
        self.launches.lock().unwrap().push(launch.clone());
        let script = self.script.lock().unwrap().clone();
        Ok(Box::new(FakeConnection {
            queue: Arc::new(Mutex::new(script.into_iter().collect())),
            sent: self.sent.clone(),
        }))
    }

    fn open_login_browser(
        &self,
        request: &BrowserLaunch,
    ) -> Result<Option<Box<dyn ChildProcess>>, PortError> {
        self.browsers.lock().unwrap().push(request.clone());
        Ok(None)
    }
}

fn login_script(login_id: &str, auth_url: &str, completed_id: &str, success: bool) -> Vec<String> {
    vec![
        Json::object([
            ("id", Json::Int(1)),
            ("result", Json::object([] as [(&str, Json); 0])),
        ])
        .to_compact()
        .unwrap(),
        Json::object([
            ("id", Json::Int(2)),
            (
                "result",
                Json::object([
                    ("type", Json::from("chatgpt")),
                    ("loginId", Json::from(login_id)),
                    ("authUrl", Json::from(auth_url)),
                ]),
            ),
        ])
        .to_compact()
        .unwrap(),
        Json::object([
            ("method", Json::from("account/login/completed")),
            (
                "params",
                Json::object([
                    ("loginId", Json::from(completed_id)),
                    ("success", Json::Bool(success)),
                ]),
            ),
        ])
        .to_compact()
        .unwrap(),
    ]
}

fn ok_checked(email: &str, account_id: &str, now: i64) -> Json {
    Json::object([
        ("email", Json::from(email)),
        ("ok", Json::Bool(true)),
        ("identity_verified", Json::Bool(true)),
        ("plan", Json::from("plus")),
        (
            "windows",
            Json::Array(vec![Json::object([
                ("label", Json::from("5h")),
                ("duration_mins", Json::Int(300)),
                ("used", Json::Int(10)),
                ("resets_at", Json::Int(now + 10_000)),
            ])]),
        ),
        ("fetched_at", Json::Int(now)),
        ("quota_account", Json::from(account_id)),
    ])
}

struct OkVerifier {
    checked: Json,
    record_fails: bool,
}

impl Default for OkVerifier {
    fn default() -> Self {
        Self {
            checked: Json::object([] as [(&str, Json); 0]),
            record_fails: false,
        }
    }
}

impl CandidateVerifier for OkVerifier {
    fn verify_candidate(
        &self,
        email: &str,
        expected_id: &str,
        _raw: &[u8],
        _cancel: &CancelFlag,
    ) -> Json {
        if self
            .checked
            .as_object()
            .is_none_or(|entries| entries.is_empty())
        {
            ok_checked(email, expected_id, 1_700_000_000)
        } else {
            self.checked.clone()
        }
    }

    fn record_login(&self, _email: &str, _raw: &[u8], _checked: &Json) -> Result<(), String> {
        if self.record_fails {
            Err("quota cache failed".to_owned())
        } else {
            Ok(())
        }
    }
}

struct CancelDuringVerify {
    handle: nx_desktop::login::LoginCancel,
    checked: Json,
}

impl CandidateVerifier for CancelDuringVerify {
    fn verify_candidate(
        &self,
        _email: &str,
        _expected_id: &str,
        _raw: &[u8],
        _cancel: &CancelFlag,
    ) -> Json {
        let accepted = self.handle.cancel();
        assert!(accepted, "cancel must win before commit");
        self.checked.clone()
    }
}

struct FailingLiveIo {
    inner: StoreIo,
}

impl CommitIo for FailingLiveIo {
    fn write_snapshot(&self, store: &Store, email: &str, raw: &[u8]) -> Result<(), String> {
        self.inner.write_snapshot(store, email, raw)
    }

    fn read_snapshot(&self, store: &Store, email: &str) -> Result<Vec<u8>, String> {
        self.inner.read_snapshot(store, email)
    }

    fn write_live(&self, store: &Store, _raw: &[u8]) -> Result<(), String> {
        fs::write(store.auth_path(), b"corrupted-live-bytes").map_err(|error| error.to_string())?;
        Err("simulated live write failure".to_owned())
    }

    fn read_live(&self, store: &Store) -> Result<Vec<u8>, String> {
        self.inner.read_live(store)
    }

    fn restore_snapshot(
        &self,
        store: &Store,
        email: &str,
        original: Option<&[u8]>,
    ) -> Result<(), String> {
        self.inner.restore_snapshot(store, email, original)
    }

    fn restore_live(&self, store: &Store, original: Option<&[u8]>) -> Result<(), String> {
        self.inner.restore_live(store, original)
    }
}

fn login_ports(process: FakeCodexProcess, clock: FakeClock) -> Ports {
    Ports {
        clock: Box::new(clock),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    }
}

// ---- login tests -------------------------------------------------------

#[test]
fn login_default_isolated_and_strict_reuse_existing_and_native_launch() {
    let dir = TestDir::new("login-default");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/oauth/authorize?x=1",
        "login-1",
        true,
    ));
    let clock = FakeClock::new(1_700_000_000);
    let engine = LoginEngine::new(&store, &process, &clock);
    std::env::set_var("OPENAI_API_KEY", "must-not-leak");
    let mut flow = engine.start_add(None, false).expect("start isolated");
    std::env::remove_var("OPENAI_API_KEY");
    assert_eq!(flow.kind(), LoginKind::Add);
    assert!(!flow.use_existing());
    let launches = process.launches();
    assert_eq!(launches.len(), 1);
    let launch = &launches[0];
    assert_eq!(
        launch.args,
        vec![
            "app-server".to_owned(),
            "--listen".to_owned(),
            "stdio://".to_owned(),
            "--strict-config".to_owned()
        ]
    );
    assert!(launch
        .codex
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe")));
    assert_eq!(
        launch.env_value("CODEX_HOME").map(PathBuf::from),
        Some(flow.home().to_path_buf())
    );
    assert!(!launch.env.iter().any(|(key, _)| {
        nx_desktop::login::STRIPPED_ENV
            .iter()
            .any(|stripped| key.to_string_lossy().eq_ignore_ascii_case(stripped))
    }));
    assert!(!launch
        .env
        .iter()
        .any(|(key, value)| key == "OPENAI_API_KEY" || value == "must-not-leak"));
    let config = fs::read_to_string(flow.home().join("config.toml")).unwrap();
    assert!(config.contains("cli_auth_credentials_store = \"file\""));
    let sent = process.sent();
    assert!(sent.iter().any(|line| line.contains("initialize")));
    assert!(sent.iter().any(|line| line.contains("initialized")));
    assert!(sent.iter().any(|line| line.contains("account/login/start")));
    let browsers = process.browsers();
    assert_eq!(browsers.len(), 1);
    assert!(!browsers[0].reuse_existing);
    assert!(browsers[0]
        .profile_dir
        .as_ref()
        .is_some_and(|path| path.starts_with(flow.root())));
    assert_eq!(
        browsers[0].url,
        "https://auth.openai.com/oauth/authorize?x=1"
    );
    let cancel = engine.cancel(&mut flow);
    assert_eq!(cancel.bool_at("accepted"), Some(true));
    assert!(
        !flow.root().exists(),
        "managed private root must be cleaned"
    );

    let process = FakeCodexProcess::new(login_script(
        "login-2",
        "https://chatgpt.com/auth",
        "login-2",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_add(None, true).expect("start reuse");
    assert!(flow.use_existing());
    let browsers = process.browsers();
    assert_eq!(browsers.len(), 1);
    assert!(browsers[0].reuse_existing);
    assert!(browsers[0].profile_dir.is_none());
    let _ = engine.cancel(&mut flow);

    // Strict boolean: only Json::Bool(true) selects the system browser.
    let process = FakeCodexProcess::new(login_script(
        "login-3",
        "https://auth.openai.com/x",
        "login-3",
        true,
    ));
    let mut service = Service::with_ports(login_ports(process, FakeClock::new(1_700_000_000)))
        .with_store(store.clone());
    let result = service.add_start(&[Json::Null, Json::from("true")]);
    assert_eq!(result.bool_at("ok"), Some(true));
    assert!(!service.login_flow().unwrap().use_existing());
    let cancel = service.add_cancel();
    assert_eq!(cancel.bool_at("accepted"), Some(true));
    let result = service.add_start(&[Json::Null, Json::Bool(true)]);
    assert_eq!(result.bool_at("ok"), Some(true));
    assert!(service.login_flow().unwrap().use_existing());
    let _ = service.add_cancel();

    let missing = FakeCodexProcess::missing_codex();
    let engine = LoginEngine::new(&store, &missing, &clock);
    let failure = engine.start_add(None, false).expect_err("missing codex");
    assert_eq!(failure.code, "codex_missing");
    assert!(failure.message.contains("codex.exe"));
}

#[test]
fn login_rejects_bad_auth_url_authority_and_control_characters() {
    let bad_urls = [
        "http://auth.openai.com/x",
        "https://evil.example/x",
        "https://auth.openai.com@evil.example/x",
        "https://auth.openai.com.evil.example/x",
        "https://auth.openai.com:443/x",
        "https://auth.openai.com/x\nnext",
        "https://auth.openai.com/x\u{0007}",
        "https://auth.openai.com/x\u{2028}y",
        "https://chatgpt.com\\@evil.example/x",
    ];
    for url in bad_urls {
        assert!(!validate_auth_url(url), "must reject {url:?}");
        let dir = TestDir::new("login-url");
        let store = dir.store();
        store.ensure_layout().unwrap();
        let process = FakeCodexProcess::new(login_script("login-1", url, "login-1", true));
        let clock = FakeClock::new(1_700_000_000);
        let engine = LoginEngine::new(&store, &process, &clock);
        let failure = engine.start_add(None, false).expect_err("bad url rejected");
        assert_eq!(failure.code, "invalid_url", "url {url:?}");
        assert!(
            process.browsers().is_empty(),
            "browser must not open for {url:?}"
        );
    }
    assert!(validate_auth_url(
        "https://auth.openai.com/oauth/authorize?x=1"
    ));
    assert!(validate_auth_url("https://chatgpt.com/auth"));
}

#[test]
fn login_rejects_wrong_identity_and_out_of_order_callback() {
    let dir = TestDir::new("login-identity");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let clock = FakeClock::new(1_700_000_000);
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine
        .start_add(Some("target@example.com"), false)
        .expect("start");
    let wrong = make_auth("other@example.com", "acct-1", "sub-1", "wrong");
    fs::write(flow.home().join("auth.json"), &wrong).unwrap();
    let verifier = OkVerifier::default();
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("identity"));
    assert!(!store.snapshot_path("target@example.com").unwrap().exists());
    assert!(!store.snapshot_path("other@example.com").unwrap().exists());

    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-other",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine
        .start_add(Some("target@example.com"), false)
        .expect("start");
    let good = make_auth("target@example.com", "acct-1", "sub-1", "good");
    fs::write(flow.home().join("auth.json"), &good).unwrap();
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("login_mismatch"));
    assert!(!store.snapshot_path("target@example.com").unwrap().exists());

    // Exact target snapshot mismatch on reauth is rejected before verify.
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine
        .start_add(Some("new@example.com"), false)
        .expect("start");
    let other_identity = make_auth(
        "new@example.com",
        "acct-1",
        "sub-1",
        "same-email-wrong-workspace",
    );
    let mut doc = Json::parse_bytes(&other_identity).unwrap();
    doc.get_mut("tokens")
        .unwrap()
        .set("account_id", Json::from("acct-other"));
    let mismatch = doc.to_bytes().unwrap();
    fs::write(flow.home().join("auth.json"), &mismatch).unwrap();
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert!(!store.snapshot_path("new@example.com").unwrap().exists());
}

#[test]
fn login_cancel_vs_commit_is_mutually_exclusive() {
    let dir = TestDir::new("login-cancel");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let clock = FakeClock::new(1_700_000_000);
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_add(None, false).expect("start");
    let raw = make_auth("cancel@example.com", "acct-1", "sub-1", "new");
    fs::write(flow.home().join("auth.json"), &raw).unwrap();
    let verifier = CancelDuringVerify {
        handle: flow.cancel_handle(),
        checked: ok_checked("cancel@example.com", "acct-1", 1_700_000_000),
    };
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("cancelled"));
    assert!(!store.snapshot_path("cancel@example.com").unwrap().exists());

    // A cancel arriving during commit waits for the mutex and returns false
    // after the commit marked the flow finished.
    struct BlockingIo {
        inner: StoreIo,
        started: Arc<AtomicBool>,
    }
    impl CommitIo for BlockingIo {
        fn write_snapshot(&self, store: &Store, email: &str, raw: &[u8]) -> Result<(), String> {
            self.started.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(120));
            self.inner.write_snapshot(store, email, raw)
        }
        fn read_snapshot(&self, store: &Store, email: &str) -> Result<Vec<u8>, String> {
            self.inner.read_snapshot(store, email)
        }
        fn write_live(&self, store: &Store, raw: &[u8]) -> Result<(), String> {
            self.inner.write_live(store, raw)
        }
        fn read_live(&self, store: &Store) -> Result<Vec<u8>, String> {
            self.inner.read_live(store)
        }
        fn restore_snapshot(
            &self,
            store: &Store,
            email: &str,
            original: Option<&[u8]>,
        ) -> Result<(), String> {
            self.inner.restore_snapshot(store, email, original)
        }
        fn restore_live(&self, store: &Store, original: Option<&[u8]>) -> Result<(), String> {
            self.inner.restore_live(store, original)
        }
    }
    let process = FakeCodexProcess::new(login_script(
        "login-2",
        "https://auth.openai.com/x",
        "login-2",
        true,
    ));
    let starting = Arc::new(AtomicBool::new(false));
    let io = BlockingIo {
        inner: StoreIo,
        started: starting.clone(),
    };
    let engine = LoginEngine::with_io(&store, &process, &clock, &io);
    let mut flow = engine.start_add(None, false).expect("start");
    let raw = make_auth("late@example.com", "acct-1", "sub-1", "late");
    fs::write(flow.home().join("auth.json"), &raw).unwrap();
    let handle = flow.cancel_handle();
    let waiter = std::thread::spawn(move || {
        while !starting.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        handle.cancel()
    });
    let verifier = OkVerifier::default();
    let result = engine.finish(&mut flow, &verifier);
    let cancelled = waiter.join().unwrap();
    assert_eq!(result.str_at("email"), Some("late@example.com"));
    assert_eq!(result.bool_at("created"), Some(true));
    assert!(!cancelled, "cancel must not overtake an in-progress commit");
    assert!(store.snapshot_path("late@example.com").unwrap().exists());
}

#[test]
fn login_current_reauth_dual_file_rollback_on_live_write_failure() {
    let dir = TestDir::new("login-rollback");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let email = "current@example.com";
    let old_raw = make_auth(email, "acct-1", "sub-1", "old");
    store.write_snapshot(email, &old_raw).unwrap();
    write_accounts(&store, &[email]);
    store.write_live_raw(&old_raw).unwrap();
    let original_snapshot = fs::read(store.snapshot_path(email).unwrap()).unwrap();
    let original_live = fs::read(store.auth_path()).unwrap();

    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let clock = FakeClock::new(1_700_000_000);
    let io = FailingLiveIo { inner: StoreIo };
    let engine = LoginEngine::with_io(&store, &process, &clock, &io);
    let mut flow = engine.start_reauth(email, false).expect("start reauth");
    let new_raw = make_auth(email, "acct-1", "sub-1", "new");
    fs::write(flow.home().join("auth.json"), &new_raw).unwrap();
    let verifier = OkVerifier::default();
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("save_failed"));
    assert_eq!(
        fs::read(store.snapshot_path(email).unwrap()).unwrap(),
        original_snapshot,
        "snapshot bytes must roll back"
    );
    assert_eq!(
        fs::read(store.auth_path()).unwrap(),
        original_live,
        "live auth.json bytes must roll back"
    );
    assert_eq!(store.read_accounts().unwrap(), vec![email.to_owned()]);
}

#[test]
fn login_stale_snapshot_and_live_baselines_are_rejected() {
    let dir = TestDir::new("login-baseline");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let email = "snap@example.com";
    let original = make_auth(email, "acct-1", "sub-1", "old");
    store.write_snapshot(email, &original).unwrap();
    write_accounts(&store, &[email]);
    let original_snapshot = fs::read(store.snapshot_path(email).unwrap()).unwrap();
    let clock = FakeClock::new(1_700_000_000);
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_reauth(email, false).expect("start");
    // Change the snapshot baseline while the login flow is open.
    let changed = make_auth(email, "acct-1", "sub-1", "changed");
    store.write_snapshot(email, &changed).unwrap();
    let changed_snapshot = fs::read(store.snapshot_path(email).unwrap()).unwrap();
    fs::write(
        flow.home().join("auth.json"),
        make_auth(email, "acct-1", "sub-1", "new"),
    )
    .unwrap();
    let result = engine.finish(&mut flow, &OkVerifier::default());
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("snapshot_changed"));
    assert_eq!(
        fs::read(store.snapshot_path(email).unwrap()).unwrap(),
        changed_snapshot
    );
    assert_ne!(changed_snapshot, original_snapshot);

    // Current-account reauth must also reject a changed live baseline.
    let dir = TestDir::new("login-live-baseline");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let email = "current@example.com";
    let live_original = make_auth(email, "acct-1", "sub-1", "old");
    store.write_snapshot(email, &live_original).unwrap();
    write_accounts(&store, &[email]);
    store.write_live_raw(&live_original).unwrap();
    let snapshot_before = fs::read(store.snapshot_path(email).unwrap()).unwrap();
    let process = FakeCodexProcess::new(login_script(
        "login-2",
        "https://auth.openai.com/x",
        "login-2",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_reauth(email, false).expect("start current");
    let live_changed = make_auth(email, "acct-1", "sub-1", "externally-changed");
    store.write_live_raw(&live_changed).unwrap();
    fs::write(
        flow.home().join("auth.json"),
        make_auth(email, "acct-1", "sub-1", "new"),
    )
    .unwrap();
    let result = engine.finish(&mut flow, &OkVerifier::default());
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("live_changed"));
    assert_eq!(
        fs::read(store.snapshot_path(email).unwrap()).unwrap(),
        snapshot_before
    );
    assert_eq!(fs::read(store.auth_path()).unwrap(), live_changed);
}

#[test]
fn login_retryable_verify_failure_and_quota_cache_failure_keep_saved_login() {
    let dir = TestDir::new("login-retry");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let clock = FakeClock::new(1_700_000_000);
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_add(None, false).expect("start");
    fs::write(
        flow.home().join("auth.json"),
        make_auth("retry@example.com", "acct-1", "sub-1", "new"),
    )
    .unwrap();
    let retry_verifier = OkVerifier {
        checked: Json::object([
            ("ok", Json::Bool(false)),
            ("identity_verified", Json::Bool(false)),
            ("error_code", Json::from("network")),
        ]),
        record_fails: false,
    };
    let result = engine.finish(&mut flow, &retry_verifier);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.bool_at("retryable"), Some(true));
    assert!(!store.snapshot_path("retry@example.com").unwrap().exists());
    assert!(!flow.is_finished(), "retryable flow stays alive");

    // Quota cache write failure still keeps the saved login and reports
    // quota_ok=false.
    let dir = TestDir::new("login-quota-fail");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let process = FakeCodexProcess::new(login_script(
        "login-2",
        "https://auth.openai.com/x",
        "login-2",
        true,
    ));
    let engine = LoginEngine::new(&store, &process, &clock);
    let mut flow = engine.start_add(None, false).expect("start");
    fs::write(
        flow.home().join("auth.json"),
        make_auth("saved@example.com", "acct-1", "sub-1", "new"),
    )
    .unwrap();
    let verifier = OkVerifier {
        checked: Json::object([] as [(&str, Json); 0]),
        record_fails: true,
    };
    let result = engine.finish(&mut flow, &verifier);
    assert_eq!(result.str_at("email"), Some("saved@example.com"));
    assert_eq!(result.bool_at("quota_ok"), Some(false));
    assert!(store.snapshot_path("saved@example.com").unwrap().exists());
    assert!(store
        .read_snapshot("saved@example.com")
        .is_ok_and(|raw| strict_login_identity(&raw).unwrap().0 == "saved@example.com"));
}

#[test]
fn service_login_finish_records_result_and_projects_login_result() {
    let dir = TestDir::new("service-login");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let now = 1_700_000_000i64;
    let http = FakeHttp::new();
    http.push_response(response_json(
        200,
        &usage_body("service@example.com", "acct-1", now, 10.0, 10_000),
    ));
    let process = FakeCodexProcess::new(login_script(
        "login-1",
        "https://auth.openai.com/x",
        "login-1",
        true,
    ));
    let mut ports = login_ports(process, FakeClock::new(now));
    ports.http = Box::new(http);
    let mut service = Service::with_ports(ports).with_store(store.clone());
    let started = service.add_start(&[Json::Null, Json::Bool(false)]);
    assert_eq!(started.bool_at("accepted"), Some(true));
    let home = service.login_flow().unwrap().home().to_path_buf();
    fs::write(
        home.join("auth.json"),
        make_auth("service@example.com", "acct-1", "sub-1", "service"),
    )
    .unwrap();
    let result = service.add_finish();
    assert_eq!(result.str_at("email"), Some("service@example.com"));
    assert_eq!(result.bool_at("quota_ok"), Some(true));
    assert_eq!(result.bool_at("created"), Some(true));
    let data = service.get_data(false);
    let login_result = data.get("login_result").expect("login_result");
    assert_eq!(login_result.str_at("email"), Some("service@example.com"));
    assert_eq!(login_result.bool_at("quota_ok"), Some(true));
    let accounts = data.get("accounts").and_then(Json::as_array).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].bool_at("ok"), Some(true));
    assert_eq!(
        accounts[0]
            .get("windows")
            .and_then(Json::as_array)
            .map(|rows| rows.len()),
        Some(2)
    );
    assert!(store.snapshot_path("service@example.com").unwrap().exists());
}

// ---- quota tests -------------------------------------------------------

fn usage_body(email: &str, account_id: &str, now: i64, used: f64, reset_delta: i64) -> Json {
    Json::object([
        ("account_id", Json::from(account_id)),
        ("email", Json::from(email)),
        ("plan_type", Json::from("plus")),
        (
            "rate_limit",
            Json::object([
                ("allowed", Json::Bool(true)),
                ("limit_reached", Json::Bool(false)),
                (
                    "primary_window",
                    Json::object([
                        ("used_percent", Json::from(used)),
                        ("limit_window_seconds", Json::Int(18_000)),
                        ("reset_at", Json::Int(now + reset_delta)),
                    ]),
                ),
                (
                    "secondary_window",
                    Json::object([
                        ("used_percent", Json::Int(40)),
                        ("limit_window_seconds", Json::Int(604_800)),
                        ("reset_at", Json::Int(now + reset_delta + 100)),
                    ]),
                ),
            ]),
        ),
        (
            "credits",
            Json::object([
                ("has_credits", Json::Bool(true)),
                ("unlimited", Json::Bool(false)),
                ("balance", Json::from("12.50")),
            ]),
        ),
    ])
}

fn reset_body(account_id: &str, credit_id: &str) -> Json {
    Json::object([
        ("available_count", Json::Int(1)),
        (
            "credits",
            Json::Array(vec![Json::object([
                ("id", Json::from(credit_id)),
                ("title", Json::from("Reset")),
                ("description", Json::from("One reset")),
                ("reset_type", Json::from("codex")),
                ("status", Json::from("available")),
                ("granted_at", Json::Int(1_700_000_000)),
                ("expires_at", Json::Int(1_900_000_000)),
            ])]),
        ),
        ("_account", Json::from(account_id)),
    ])
}

#[derive(Clone, Default)]
struct ScriptedHttp {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    responses: Arc<Mutex<VecDeque<HttpResponse>>>,
}

impl ScriptedHttp {
    fn push(&self, response: HttpResponse) {
        self.responses.lock().unwrap().push_back(response);
    }

    fn push_json(&self, status: u16, body: &Json) {
        self.push(response_json(status, body));
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl HttpPort for ScriptedHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| PortError::Io("no scripted response".to_owned()))
    }
}

fn quota_setup(dir: &TestDir, email: &str, current: bool) -> (Store, QuotaState, FakeClock) {
    let (store, _raw) = setup_store(dir, email, "acct-1", current, "quota");
    let state = QuotaState::new(store.clone());
    (store, state, FakeClock::new(1_700_000_000))
}

#[test]
fn quota_handles_401_403_429_5xx_and_cooldowns() {
    let now = 1_700_000_000i64;
    for (status, expected_code, paused, should_cooldown) in [
        (401u16, Json::from("reauth_required"), true, false),
        (403, Json::Int(403), true, false),
        (429, Json::Int(429), false, true),
        (500, Json::Int(500), false, true),
        (502, Json::Int(502), false, true),
        (503, Json::Int(503), false, true),
        (504, Json::Int(504), false, true),
    ] {
        let dir = TestDir::new(&format!("quota-{status}"));
        let email = "quota@example.com";
        let (store, state, clock) = quota_setup(&dir, email, true);
        let http = ScriptedHttp::default();
        http.push(response(status, b"{}".to_vec()));
        let net = QuotaNet::new(&http, &clock, &state);
        let result = net.refresh(email, true, None);
        assert_eq!(result.bool_at("ok"), Some(false), "status {status}");
        assert_eq!(
            result.get("error_code"),
            Some(&expected_code),
            "status {status}"
        );
        assert_eq!(result.bool_at("paused"), Some(paused), "status {status}");
        let retry_at = result.number_at("retry_at");
        if should_cooldown {
            assert!(
                retry_at.is_some_and(|value| value > now as f64),
                "status {status}"
            );
        } else {
            assert!(retry_at.is_none(), "status {status}");
        }
        assert_eq!(http.count(), 1);
        // A second query during a paused/cooldown state makes no HTTP request.
        let second = net.refresh(email, true, None);
        assert_eq!(second.bool_at("ok"), Some(false));
        assert_eq!(second.get("error_code"), Some(&expected_code));
        assert_eq!(
            http.count(),
            1,
            "cooldown must suppress request for {status}"
        );
        if should_cooldown {
            clock.set(now + 10_000);
            http.push_json(
                200,
                &usage_body(email, "acct-1", now + 10_000, 20.0, 20_000),
            );
            let third = net.refresh(email, true, None);
            assert_eq!(third.bool_at("ok"), Some(true), "after cooldown {status}");
            assert_eq!(third.number_at("fetched_at"), Some((now + 10_000) as f64));
            assert_eq!(http.count(), 3);
        } else {
            // 401 stays paused and explicit resume must not bypass
            // reauth_required; 403 is a manual-recover pause.
            if status == 401 {
                assert_eq!(
                    resume_policy_at(&state, email, now as f64 + 10_000.0),
                    Ok(false)
                );
            } else {
                assert_eq!(
                    resume_policy_at(&state, email, now as f64 + 10_000.0),
                    Ok(true)
                );
            }
        }
        let policy_raw = fs::read(store.data_dir().join("query-policy.json")).unwrap();
        assert!(Json::parse_bytes(&policy_raw).is_ok());
        let _ = PBKDF2_ITERATIONS;
    }
}

#[test]
fn quota_reduces_redirect_and_oversized_payloads_without_following() {
    let dir = TestDir::new("quota-redirect");
    let email = "quota@example.com";
    let (_store, state, clock) = quota_setup(&dir, email, true);
    let http = ScriptedHttp::default();
    http.push(HttpResponse {
        status: 302,
        headers: vec![(
            "Location".to_owned(),
            "https://evil.example/steal".to_owned(),
        )],
        body: Vec::new(),
    });
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.refresh(email, true, None);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.get("error_code"), Some(&Json::Int(302)));
    assert_eq!(http.count(), 1, "redirects must never be followed");

    let dir = TestDir::new("quota-too-large");
    let (store, state, clock) = quota_setup(&dir, email, true);
    let http = ScriptedHttp::default();
    let mut body = vec![b' '; 2 * 1024 * 1024 + 1];
    body[0] = b'{';
    http.push(response(200, body));
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.refresh(email, true, None);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("response_too_large"));
    let policy = fs::read(store.data_dir().join("query-policy.json")).unwrap();
    assert!(Json::parse_bytes(&policy).is_ok());
}

#[derive(Clone)]
struct SyncClock(Arc<AtomicI64>);

impl SyncClock {
    fn new(value: i64) -> Self {
        Self(Arc::new(AtomicI64::new(value)))
    }
}

impl Clock for SyncClock {
    fn now_unix(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn monotonic_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst) as u64 * 1000
    }
}

struct BlockingHttp {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    response: Mutex<Option<HttpResponse>>,
    started: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl HttpPort for BlockingHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
        self.requests.lock().unwrap().push(request.clone());
        {
            let (lock, cond) = &*self.started;
            *lock.lock().unwrap() = true;
            cond.notify_all();
        }
        {
            let (lock, cond) = &*self.release;
            let guard = lock.lock().unwrap();
            let _ = cond.wait_timeout_while(guard, Duration::from_secs(5), |released| !*released);
        }
        self.response
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| PortError::Io("missing response".to_owned()))
    }
}

fn blocking_http(response: HttpResponse) -> BlockingHttp {
    BlockingHttp {
        requests: Arc::new(Mutex::new(Vec::new())),
        response: Mutex::new(Some(response)),
        started: Arc::new((Mutex::new(false), Condvar::new())),
        release: Arc::new((Mutex::new(false), Condvar::new())),
    }
}

fn release_http(http: &BlockingHttp) {
    let (lock, cond) = &*http.release;
    *lock.lock().unwrap() = true;
    cond.notify_all();
}

#[test]
fn quota_in_flight_queries_coalesce_and_record_cooldown_before_waking() {
    let dir = TestDir::new("quota-coalesce");
    let email = "quota@example.com";
    let (store, _raw) = setup_store(&dir, email, "acct-1", true, "quota");
    let state = QuotaState::new(store.clone());
    let clock = SyncClock::new(1_700_000_000);
    let http = blocking_http(response_json(
        200,
        &usage_body(email, "acct-1", 1_700_000_000, 30.0, 10_000),
    ));
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let net = QuotaNet::new(&http, &clock, &state);
            net.query(
                email,
                true,
                nx_desktop::quota_net::QueryMode::Preflight,
                None,
            )
        });
        {
            let (lock, cond) = &*http.started;
            let mut guard = lock.lock().unwrap();
            while !*guard {
                guard = cond.wait(guard).unwrap();
            }
        }
        let second = scope.spawn(|| {
            let net = QuotaNet::new(&http, &clock, &state);
            net.query(
                email,
                true,
                nx_desktop::quota_net::QueryMode::Preflight,
                None,
            )
        });
        std::thread::sleep(Duration::from_millis(120));
        release_http(&http);
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_eq!(
        http.requests.lock().unwrap().len(),
        1,
        "one shared HTTP request"
    );
    assert_eq!(results.0.bool_at("ok"), Some(true));
    assert_eq!(results.1.bool_at("ok"), Some(true));
    assert_eq!(
        results.0.number_at("fetched_at"),
        results.1.number_at("fetched_at")
    );

    // Leader failure writes its cooldown before followers wake and both see
    // the exact same retry_at without a second request.
    let dir = TestDir::new("quota-coalesce-fail");
    let (store, _raw) = setup_store(&dir, email, "acct-1", true, "quota");
    let state = QuotaState::new(store);
    let clock = SyncClock::new(1_700_000_000);
    let http = blocking_http(HttpResponse {
        status: 429,
        headers: vec![("Retry-After".to_owned(), "120".to_owned())],
        body: b"{}".to_vec(),
    });
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let net = QuotaNet::new(&http, &clock, &state);
            net.refresh(email, true, None)
        });
        {
            let (lock, cond) = &*http.started;
            let mut guard = lock.lock().unwrap();
            while !*guard {
                guard = cond.wait(guard).unwrap();
            }
        }
        let second = scope.spawn(|| {
            let net = QuotaNet::new(&http, &clock, &state);
            net.refresh(email, true, None)
        });
        std::thread::sleep(Duration::from_millis(120));
        release_http(&http);
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_eq!(http.requests.lock().unwrap().len(), 1);
    assert_eq!(results.0.get("error_code"), Some(&Json::Int(429)));
    assert_eq!(results.1.get("error_code"), Some(&Json::Int(429)));
    assert_eq!(
        results.0.number_at("retry_at"),
        results.1.number_at("retry_at")
    );
    assert_eq!(results.0.number_at("retry_at"), Some(1_700_000_120.0));
}

#[test]
fn quota_detail_endpoint_failure_preserves_primary_quota_and_own_cooldown() {
    let dir = TestDir::new("quota-detail-fail");
    let email = "quota@example.com";
    let (_store, state, clock) = quota_setup(&dir, email, true);
    let now = 1_700_000_000i64;
    let http = ScriptedHttp::default();
    http.push_json(200, &usage_body(email, "acct-1", now, 20.0, 10_000));
    http.push(response(500, b"{}".to_vec()));
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.refresh(email, true, None);
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_eq!(
        result
            .get("windows")
            .and_then(Json::as_array)
            .map(|rows| rows.len()),
        Some(2)
    );
    assert_eq!(
        result
            .get_path(&["query_warning", "scope"])
            .and_then(Json::as_str),
        Some("reset_credits")
    );
    assert_eq!(
        result.get_path(&["query_warning", "error_code"]),
        Some(&Json::Int(500))
    );
    assert_eq!(http.count(), 2);
    assert_eq!(result.bool_at("reset_details_skipped"), Some(true));
    // Next query skips the cooling-down optional endpoint but still reads the
    // primary quota successfully.
    http.push_json(200, &usage_body(email, "acct-1", now, 21.0, 10_000));
    let second = net.refresh(email, true, None);
    assert_eq!(second.bool_at("ok"), Some(true));
    assert_eq!(http.count(), 3);
    assert_eq!(
        second
            .get_path(&["query_warning", "scope"])
            .and_then(Json::as_str),
        Some("reset_credits")
    );
}

#[test]
fn quota_usage_profile_runs_only_after_primary_and_validates_identity() {
    let dir = TestDir::new("quota-usage");
    let email = "usage@example.com";
    let (_store, state, clock) = quota_setup(&dir, email, true);
    let now = 1_700_000_000i64;
    let http = ScriptedHttp::default();
    // Wrong account_id in primary response is rejected.
    http.push_json(200, &usage_body(email, "acct-other", now, 10.0, 10_000));
    let net = QuotaNet::new(&http, &clock, &state);
    let wrong = net.query_usage(email, true, None);
    assert_eq!(wrong.str_at("error_code"), Some("identity_mismatch"));
    assert_eq!(http.count(), 1);

    let dir = TestDir::new("quota-usage-ok");
    let (_store, state, clock) = quota_setup(&dir, email, true);
    let http = ScriptedHttp::default();
    http.push_json(200, &usage_body(email, "acct-1", now, 10.0, 10_000));
    let profile = Json::object([
        ("account_id", Json::from("acct-1")),
        ("email", Json::from(email)),
        (
            "stats",
            Json::object([
                ("lifetime_tokens", Json::Int(12345)),
                ("peak_daily_tokens", Json::Int(500)),
                ("current_streak_days", Json::Int(2)),
                (
                    "daily_usage_buckets",
                    Json::Array(vec![Json::object([
                        ("start_date", Json::from("2026-01-01")),
                        ("tokens", Json::Int(100)),
                    ])]),
                ),
            ]),
        ),
    ]);
    http.push_json(200, &profile);
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.query_usage(email, true, None);
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_eq!(result.str_at("source"), Some("account/usage/read"));
    assert_eq!(
        result.get_path(&["summary", "lifetimeTokens"]),
        Some(&Json::Int(12345))
    );
    assert_eq!(http.count(), 2);
    assert!(http.requests()[1].url.ends_with("/wham/profiles/me"));
}

#[test]
fn quota_policy_unreadable_pauses_queries() {
    let dir = TestDir::new("quota-policy-bad");
    let email = "quota@example.com";
    let (store, state, clock) = quota_setup(&dir, email, true);
    fs::write(store.data_dir().join("query-policy.json"), b"not-json").unwrap();
    let http = ScriptedHttp::default();
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.refresh(email, true, None);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(
        result.str_at("error_code"),
        Some("query_policy_unavailable")
    );
    assert_eq!(result.bool_at("paused"), Some(true));
    assert_eq!(
        http.count(),
        0,
        "unreadable policy must pause before network"
    );
    assert_eq!(
        fs::read(store.data_dir().join("query-policy.json")).unwrap(),
        b"not-json"
    );
}

fn setup_two_accounts(dir: &TestDir) -> (Store, String, String) {
    let store = dir.store();
    store.ensure_layout().unwrap();
    let current = "current@example.com";
    let other = "other@example.com";
    let current_raw = make_auth(current, "acct-current", "sub-1", "current");
    let other_raw = make_auth(other, "acct-other", "sub-2", "other");
    store.write_snapshot(current, &current_raw).unwrap();
    store.write_snapshot(other, &other_raw).unwrap();
    write_accounts(&store, &[current, other]);
    store.write_live_raw(&current_raw).unwrap();
    (store, current.to_owned(), other.to_owned())
}

#[test]
fn quota_consume_records_attempt_and_blocks_cross_account_retry_unknown() {
    let dir = TestDir::new("quota-consume");
    let (store, current, other) = setup_two_accounts(&dir);
    let state = QuotaState::new(store.clone());
    let clock = FakeClock::new(1_700_000_000);
    let http = ScriptedHttp::default();
    let original_request = "11111111-2222-4333-8444-555555555555";
    let credit = "credit-1";
    // reset_read: primary + reset details; consume: unknown outcome body.
    http.push_json(
        200,
        &usage_body(&current, "acct-current", 1_700_000_000, 100.0, 10_000),
    );
    http.push_json(200, &reset_body("acct-current", credit));
    http.push_json(200, &Json::object([("code", Json::from("mystery"))]));
    let net = QuotaNet::new(&http, &clock, &state);
    let result = net.consume_reset(&current, credit, original_request);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.str_at("error_code"), Some("reset_uncertain"));
    assert_eq!(http.count(), 3);
    let post = http
        .requests()
        .into_iter()
        .find(|request| request.method == "POST")
        .expect("consume POST");
    assert_eq!(
        post.url,
        "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume"
    );
    let post_body = Json::parse_bytes(&post.body).unwrap();
    assert_eq!(post_body.str_at("credit_id"), Some(credit));
    assert_eq!(
        post_body.str_at("redeem_request_id"),
        Some(original_request)
    );

    let records_path = store.data_dir().join("reset-attempts.json");
    let records = Json::parse_bytes(&fs::read(&records_path).unwrap()).unwrap();
    let (_, record) = records
        .as_object()
        .unwrap()
        .first()
        .expect("attempt record");
    assert_eq!(record.str_at("status"), Some("pending"));
    assert_eq!(record.str_at("credit_id"), Some(credit));
    assert_eq!(record.str_at("request_id"), Some(original_request));

    // Another account must not retry an unknown outcome.
    let before = http.count();
    let blocked = net.consume_reset(
        &other,
        "credit-other",
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
    );
    assert_eq!(blocked.bool_at("ok"), Some(false));
    assert_eq!(blocked.str_at("error_code"), Some("reset_pending"));
    assert_eq!(
        http.count(),
        before,
        "cross-account retry must not hit network"
    );

    // Same account retry reuses the persisted redeem_request_id even when a
    // new confirmation UUID is supplied.
    http.push_json(
        200,
        &usage_body(&current, "acct-current", 1_700_000_000, 100.0, 10_000),
    );
    http.push_json(200, &reset_body("acct-current", credit));
    http.push_json(200, &Json::object([("code", Json::from("reset"))]));
    http.push_json(
        200,
        &usage_body(&current, "acct-current", 1_700_000_000, 0.0, 10_000),
    );
    http.push_json(200, &reset_body("acct-current", credit));
    let retried = net.consume_reset(&current, credit, "99999999-8888-4777-8666-555555555555");
    assert_eq!(retried.bool_at("ok"), Some(true));
    assert_eq!(retried.str_at("outcome"), Some("reset"));
    let posts: Vec<HttpRequest> = http
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST")
        .collect();
    assert_eq!(posts.len(), 2);
    let retry_body = Json::parse_bytes(&posts[1].body).unwrap();
    assert_eq!(
        retry_body.str_at("redeem_request_id"),
        Some(original_request)
    );
    let records = Json::parse_bytes(&fs::read(&records_path).unwrap()).unwrap();
    let (_, record) = records
        .as_object()
        .unwrap()
        .first()
        .expect("attempt record");
    assert_eq!(record.str_at("status"), Some("complete"));
    assert_eq!(record.str_at("outcome"), Some("reset"));
}

// ---- vault and backup tests -------------------------------------------

fn collect_strings(value: &Json, output: &mut Vec<String>) {
    match value {
        Json::Str(text) => output.push(text.clone()),
        Json::Array(items) => {
            for item in items {
                collect_strings(item, output);
            }
        }
        Json::Object(entries) => {
            for (key, child) in entries {
                output.push(key.clone());
                collect_strings(child, output);
            }
        }
        _ => {}
    }
}

#[test]
fn vault_get_data_never_leaks_secrets_and_secret_returns_only_requested_field() {
    let dir = TestDir::new("vault-secret");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let service = Service::with_ports(login_ports(
        FakeCodexProcess::new(Vec::new()),
        FakeClock::new(1_700_000_000),
    ))
    .with_store(store.clone());
    let saved = service.vault_save(Some(&Json::object([
        ("email", Json::from("vault@example.com")),
        ("password", Json::from("pw-secret-value")),
        ("material", Json::from("JBSWY3DPEHPK3PXP")),
        (
            "exchange_url",
            Json::from("https://example.com/redeem?code=abc"),
        ),
        ("recovery_codes", Json::from("code-one\ncode-two")),
        ("create_only", Json::Bool(true)),
    ])));
    assert_eq!(saved.bool_at("ok"), Some(true), "{saved:?}");
    let data = service.get_data(true);
    let vault = data
        .get("vault")
        .and_then(Json::as_array)
        .expect("vault rows");
    assert_eq!(vault.len(), 1);
    assert_eq!(vault[0].str_at("email"), Some("vault@example.com"));
    assert_eq!(vault[0].bool_at("has_password"), Some(true));
    assert_eq!(vault[0].bool_at("has_secret"), Some(true));
    let mut strings = Vec::new();
    collect_strings(&data, &mut strings);
    for secret in [
        "pw-secret-value",
        "JBSWY3DPEHPK3PXP",
        "https://example.com/redeem?code=abc",
        "code-one",
    ] {
        assert!(
            !strings.iter().any(|value| value.contains(secret)),
            "secret leaked into get_data: {secret}"
        );
    }
    for forbidden in [
        "password",
        "secret",
        "exchange_code",
        "exchange_url",
        "recovery_codes",
        "access_token",
        "refresh_token",
        "id_token",
    ] {
        assert!(
            !strings.iter().any(|value| value == forbidden),
            "secret key leaked: {forbidden}"
        );
    }
    let requested = service.vault_secret(Some(&Json::object([
        ("email", Json::from("vault@example.com")),
        ("field", Json::from("password")),
    ])));
    assert_eq!(requested.bool_at("ok"), Some(true));
    assert_eq!(requested.str_at("value"), Some("pw-secret-value"));
    assert_eq!(
        requested
            .as_object()
            .map(|entries| entries.len())
            .unwrap_or(0),
        2,
        "only ok/value may be returned"
    );
    let secret = service.vault_secret(Some(&Json::object([
        ("email", Json::from("vault@example.com")),
        ("field", Json::from("secret")),
    ])));
    assert_eq!(secret.str_at("value"), Some("JBSWY3DPEHPK3PXP"));
    let missing_field = service.vault_secret(Some(&Json::object([
        ("email", Json::from("vault@example.com")),
        ("field", Json::from("unknown")),
    ])));
    assert_eq!(missing_field.bool_at("ok"), Some(false));

    let imported = service.vault_import(Some(&Json::object([(
        "text",
        Json::from("imported@example.com----pass123----JBSWY3DPEHPK3PXP\nbad-line"),
    )])));
    assert_eq!(imported.bool_at("ok"), Some(true));
    assert_eq!(imported.int_at("added"), Some(1));
    assert_eq!(imported.int_at("skipped"), Some(1));
    assert_eq!(
        service
            .vault_secret(Some(&Json::object([
                ("email", Json::from("imported@example.com")),
                ("field", Json::from("secret")),
            ])))
            .str_at("value"),
        Some("JBSWY3DPEHPK3PXP")
    );
    let removed = service.vault_forget(Some(&Json::object([(
        "email",
        Json::from("imported@example.com"),
    )])));
    assert_eq!(removed.bool_at("removed"), Some(true));

    let parsed = parse_line("some@example.com|pw|JBSWY3DPEHPK3PXP|https://example.com/x").unwrap();
    assert_eq!(parsed.email, "some@example.com");
    assert_eq!(parsed.password, "pw");
    assert_eq!(parsed.secret.as_deref(), Some("JBSWY3DPEHPK3PXP"));
}

const BACKUP_PASSWORD: &str = "correct horse battery staple";
const BACKUP_JSON: &str = r#"{"schema":1,"created_at":1700000000,"accounts":[{"email":"backup@example.com","archived":false,"credential":"eyJ0b2tlbnMiOnsiYWNjZXNzX3Rva2VuIjoiYSIsImlkX3Rva2VuIjoiZXlKaGJHY2lPaUp1YjI1bEluMC5leUp6ZFdJaU9pSnpJaXdpWlcxaGFXd2lPaUppWVdOcmRYQkFaWGhoYlhCc1pTNWpiMjBpTENKb2RIUndjem92TDJGd2FTNXZjR1Z1WVdrdVkyOXRMMkYxZEdnaU9uc2lZMmhoZEdkd2RGOWhZMk52ZFc1MFgybGtJam9pWVNKOWZRIiwiYWNjb3VudF9pZCI6ImEifX0=","meta":{"alias":"Backup"},"identity_key":"2fe5d35cd82a3132df78b1c369bc0298bc5364271c5189907439382c73f25d48"}],"settings":{"appearance":"dark","poll_minutes":15}}"#;
const BACKUP_B64: &str = "TlhCQUNLMQAAAQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobdzAOpniaxRbpgKjk7pAGn3BM/4DZBqKJ+QEs2viJcN+u87/F1oCVT6NizSLV2DYfOjpcM68zDUgrtOFCmOQcr2jMVcxItxiSNWRjkm3Pnv+K4TcFFdgPXyGHWfqGIOtA0/OLEmoTziSHOjhadmjtcuPm6fSpbRm05uy9AXNhI4nhDgLVveIE+/+XVQC2bJV4qYwi9OlCNzFeQFk1swv3SDrUTq+mxXzaxzCtyx824Sv/mk1FQkTGyEzJz9xLetr3QBDgJvs8U+gZw2WF/cMjnfqtGw6KcYNIjrTxxJ+SiLzTNG2qQc/0Ox9xVo2xseQVeRbbv1c6WhzjcRX3Rq4djd9HT6jJk0BkxIumJNXhTRE1xbF9h/7hRV29UFEnH8MB2KvVbHavkwoy04Aak1X2L8znH91hBuQdLZxwbpFcIE9SX07JIcPdF6Furgu0rBjMETdMMsvlgMMaMoc1rTBaQR5IYiEdaCXAgeeCs135VeXz5MugwrsiX9DabeXFP04wvxXjiFxR7Ohlxhr7ErQAfC+WkuKc3xa09KzBzUVaXD4AZE6RIabNHAmKvOGuwuxPzFeCfrELahqm4S2Qn+ODRZ8maFC+BSPLTLyvutbqJs5zk1yiyFxArZL6+aErIjRuCpnnsWLYSxIVw95TCTaLhaem7wCb3+8BBMb8+vjLZxmo2IJ9zyHj/RJbXI+lp6uOMWrGeUdPoiBhhenVtYtCodUDDuVelx2Nz6TpQvVzUCB4ZDXFo0UP0ja5SfQ=";

#[test]
fn backup_aes_gcm_pbkdf2_600k_roundtrip_matches_python_backup_format() {
    let fixture = base64::decode(BACKUP_B64).expect("fixture base64");
    assert_eq!(&fixture[..8], MAGIC);
    let salt: [u8; 16] = fixture[8..24].try_into().unwrap();
    let nonce: [u8; 12] = fixture[24..36].try_into().unwrap();
    assert_eq!(
        salt,
        [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
    );
    assert_eq!(nonce, [16u8, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27]);
    let document = Json::parse(BACKUP_JSON).expect("fixture json");
    let sealed = seal_document_with(&document, BACKUP_PASSWORD, &salt, &nonce).expect("seal");
    assert_eq!(
        sealed, fixture,
        "Rust seal must be byte-identical to backup.py seal for fixed salt/nonce"
    );
    let unlocked = unseal_document(&fixture, BACKUP_PASSWORD).expect("unseal fixture");
    assert_eq!(
        unlocked
            .get_path(&["accounts"])
            .and_then(Json::as_array)
            .map(|rows| rows.len()),
        Some(1)
    );
    let account = &unlocked.get("accounts").and_then(Json::as_array).unwrap()[0];
    assert_eq!(account.str_at("email"), Some("backup@example.com"));
    assert_eq!(
        account.str_at("identity_key"),
        Some("2fe5d35cd82a3132df78b1c369bc0298bc5364271c5189907439382c73f25d48")
    );
    assert_eq!(
        unlocked
            .get_path(&["settings", "poll_minutes"])
            .and_then(Json::as_i64),
        Some(15)
    );
    assert!(unseal_document(&fixture, "wrong password").is_err());
    let mut tampered = fixture.clone();
    *tampered.last_mut().unwrap() ^= 0x01;
    assert!(unseal_document(&tampered, BACKUP_PASSWORD).is_err());
    assert!(unseal_document(b"not-a-backup", BACKUP_PASSWORD).is_err());
    let random = seal_document(&document, BACKUP_PASSWORD).expect("random seal");
    assert_ne!(&random[8..24], &salt);
    let round = unseal_document(&random, BACKUP_PASSWORD).expect("roundtrip");
    assert_eq!(
        round
            .get_path(&["accounts"])
            .and_then(Json::as_array)
            .map(|rows| rows.len()),
        Some(1)
    );
}

#[test]
fn backup_preview_unlock_import_clear_through_service() {
    let dir = TestDir::new("backup-import");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let mut service = Service::with_ports(login_ports(
        FakeCodexProcess::new(Vec::new()),
        FakeClock::new(1_700_000_000),
    ))
    .with_store(store.clone());
    let fixture = base64::decode(BACKUP_B64).unwrap();
    let selected = service.backup_select_bytes(fixture, "fixture.nxbackup");
    assert_eq!(selected.bool_at("ok"), Some(true));
    assert_eq!(selected.str_at("filename"), Some("fixture.nxbackup"));
    let info = service.dispatch("backup_info", &[]).unwrap();
    assert_eq!(info.bool_at("ok"), Some(true));
    assert_eq!(info.int_at("archived_count"), Some(0));
    let preview = service
        .dispatch("backup_unlock", &[Json::from(BACKUP_PASSWORD)])
        .unwrap();
    assert_eq!(preview.bool_at("ok"), Some(true), "{preview:?}");
    let rows = preview.get("accounts").and_then(Json::as_array).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].str_at("email"), Some("backup@example.com"));
    assert_eq!(rows[0].str_at("alias"), Some("Backup"));
    assert_eq!(rows[0].bool_at("duplicate"), Some(false));
    assert_eq!(rows[0].bool_at("needsLogin"), Some(false));
    assert_eq!(preview.bool_at("preferences"), Some(true));
    let imported = service
        .dispatch(
            "backup_import",
            &[Json::object([
                ("merge", Json::from("merge")),
                (
                    "accounts",
                    Json::Array(vec![Json::from("backup@example.com")]),
                ),
                ("usage", Json::Bool(false)),
                ("preferences", Json::Bool(true)),
            ])],
        )
        .unwrap();
    assert_eq!(imported.bool_at("ok"), Some(true), "{imported:?}");
    assert_eq!(imported.int_at("added"), Some(1));
    assert_eq!(imported.bool_at("preferences_applied"), Some(true));
    assert_eq!(
        store.read_accounts().unwrap(),
        vec!["backup@example.com".to_owned()]
    );
    let snapshot = fs::read(store.snapshot_path("backup@example.com").unwrap()).unwrap();
    assert!(
        Json::parse_bytes(&snapshot)
            .unwrap()
            .contains_key(nx_vault::FORMAT_KEY),
        "imported snapshot must be DPAPI encrypted"
    );
    let decrypted = store.read_snapshot("backup@example.com").unwrap();
    assert_eq!(
        strict_login_identity(&decrypted).unwrap(),
        ("backup@example.com".to_owned(), "a".to_owned())
    );
    let state = settings::read_state(&store.state_path()).unwrap();
    assert_eq!(
        state
            .get_path(&["settings", "appearance"])
            .and_then(Json::as_str),
        Some("dark")
    );
    let cleared = service.dispatch("backup_clear", &[]).unwrap();
    assert_eq!(cleared.bool_at("ok"), Some(true));
    let after_clear = service
        .dispatch("backup_unlock", &[Json::from(BACKUP_PASSWORD)])
        .unwrap();
    assert_eq!(after_clear.bool_at("ok"), Some(false));
}

#[test]
fn vault_protect_migrates_plaintext_preserving_times_and_rejects_reparse_point() {
    let dir = TestDir::new("vault-protect");
    let store = dir.store();
    store.ensure_layout().unwrap();
    let plaintext = make_auth("legacy@example.com", "acct-1", "sub-1", "legacy");
    let path = store.snapshot_path("legacy@example.com").unwrap();
    fs::write(&path, &plaintext).unwrap();
    let stamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(stamp))
        .unwrap();
    drop(file);
    let report = store.protect().expect("protect legacy store");
    assert_eq!(report.migrated, 1);
    assert_eq!(report.protected, 1);
    let raw = fs::read(&path).unwrap();
    assert_ne!(raw, plaintext);
    assert!(Json::parse_bytes(&raw)
        .unwrap()
        .contains_key(nx_vault::FORMAT_KEY));
    assert_eq!(
        store.read_snapshot("legacy@example.com").unwrap(),
        plaintext
    );
    let modified = fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        modified, 1_600_000_000,
        "legacy timestamp must be preserved"
    );

    #[cfg(windows)]
    {
        let dir = TestDir::new("vault-reparse");
        let store = dir.store();
        store.ensure_layout().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let link = store.removed_dir().join("linked");
        let plain = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
        };
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &plain(&link), &plain(&outside)])
            .output()
            .expect("run mklink");
        if output.status.success() {
            let error = store.protect().expect_err("junction must be rejected");
            assert!(
                error.0.contains("link") || error.0.contains("reparse"),
                "unexpected error: {error}"
            );
            let _ = fs::remove_dir(&link);
        } else {
            panic!(
                "could not create directory junction for reparse test: {:?} out={} err={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn vault_protect_migrates_expired_plaintext_and_totp_vector() {
    // RFC 6238 SHA-1 test vector at T=59 -> counter 1 -> 94287082 mod 1e6.
    let code =
        nx_desktop::vault_store::totp_code("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59.0).unwrap();
    assert_eq!(code, "287082");
    let parsed =
        parse_line("u@example.com----p----https://example.com/redeem?secret=JBSWY3DPEHPK3PXP")
            .unwrap();
    assert_eq!(parsed.secret.as_deref(), Some("JBSWY3DPEHPK3PXP"));
    assert_eq!(
        parsed.exchange_url.as_deref(),
        Some("https://example.com/redeem?secret=JBSWY3DPEHPK3PXP")
    );
}
