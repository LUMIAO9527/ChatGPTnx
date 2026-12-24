#![cfg(windows)]

use nx_continuation::policy::ContinuationError;
use nx_continuation::store::{AppendMode, ContinuationStore};
use nx_desktop::account_switch::{
    credential_identity, journal_requires_recovery, migrate_workspace_document, restore_projects,
    AccountSwitch, FileRead, StoreSwitchIo, SwitchIo, SwitchRequest, SWITCH_JOURNAL_FILE,
    WORKSPACE_RECOVERY_FILE, WORKSPACE_STATE_FILE,
};
use nx_desktop::orca_read::OrcaRead;
use nx_desktop::ports::{
    resolve_session_processes, Clock, DesktopProcess, FakeClock, FakeFiles, FakeHttp, FakeOrcaRead,
    FakeProcess, FakeUi, HttpResponse, PortError, Ports, ProcessPort,
};
use nx_desktop::resume_dispatch::{
    plan_cli_command, CliFailure, CliFailureKind, DispatchStatus, NativeOrcaCli, OrcaCliRunner,
    ResumeDispatchOptions, ResumeDispatcher, CLI_TIMEOUT_MS,
};
use nx_desktop::service::{PauseHandle, Service};
use nx_desktop::vault_store::Store;
use nx_vault::base64;
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr, CString, OsString};
use std::fs::{self, FileTimes, OpenOptions};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-desktop-c2b1d-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test dir");
        Self(fs::canonicalize(&path).expect("canonical test dir"))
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

fn b64url_json(value: &Json) -> String {
    base64::encode_url_nopad(value.to_compact().expect("json").as_bytes())
}

fn jwt(payload: &Json) -> String {
    let header = b64url_json(&Json::object([] as [(&str, Json); 0]));
    format!("{header}.{}.sig", b64url_json(payload))
}

fn make_auth(email: &str, workspace: &str, sub: &str, user: &str, marker: &str) -> Vec<u8> {
    let auth = Json::object([
        ("chatgpt_account_id", Json::from(workspace)),
        ("chatgpt_user_id", Json::from(user)),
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

fn set_known_times(path: &Path, seconds: u64, nanos: u32) -> SystemTime {
    let stamp = UNIX_EPOCH + Duration::new(seconds, nanos);
    let stream = OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open for times");
    stream
        .set_times(FileTimes::new().set_accessed(stamp).set_modified(stamp))
        .expect("set times");
    stamp
}

fn assert_original_file(path: &Path, expected: &[u8], expected_time: SystemTime) {
    assert_eq!(
        fs::read(path).expect("read file"),
        expected,
        "bytes changed"
    );
    let modified = fs::metadata(path)
        .expect("metadata")
        .modified()
        .expect("mtime");
    assert_eq!(modified, expected_time, "timestamp changed");
}

fn continuation_switches(store: &Store) -> Vec<Json> {
    let path = store.data_dir().join("continuation.json");
    let Ok(raw) = fs::read(path) else {
        return Vec::new();
    };
    let document = Json::parse_bytes(&raw).expect("continuation json");
    document
        .get("switches")
        .and_then(Json::as_array)
        .map(<[Json]>::to_vec)
        .unwrap_or_default()
}

fn journal_path(store: &Store) -> PathBuf {
    store.data_dir().join(SWITCH_JOURNAL_FILE)
}

fn read_journal(store: &Store) -> Option<Json> {
    fs::read(journal_path(store))
        .ok()
        .and_then(|raw| Json::parse_bytes(&raw).ok())
}

fn recovery_files(store: &Store) -> Vec<PathBuf> {
    fs::read_dir(store.recovery_dir())
        .expect("recovery dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("auth-recovery-"))
        })
        .collect()
}

fn workspace_document(target_owner: &str, source_owner: &str) -> Vec<u8> {
    let mut inactive = Json::Object(Vec::new());
    inactive.set(
        target_owner,
        Json::object([
            (
                "globals",
                Json::object([
                    ("existing-target-field", Json::from("keep-me")),
                    ("unknown-global", Json::object([("nested", Json::Int(9))])),
                ]),
            ),
            ("atoms", Json::object([("target-atom", Json::Bool(true))])),
            (
                "unknown-inactive",
                Json::object([
                    ("marker", Json::from("keep-inactive")),
                    ("nested", Json::object([("count", Json::Int(3))])),
                ]),
            ),
            (
                "extra-inactive",
                Json::Array(vec![Json::from("keep-extra")]),
            ),
        ]),
    );
    let scope = Json::object([("owner", Json::from(source_owner)), ("inactive", inactive)]);
    Json::object([
        (
            "custom-unknown",
            Json::object([
                ("keep", Json::Bool(true)),
                ("label", Json::from("keep-label")),
            ]),
        ),
        (
            "local-projects",
            Json::object([(
                "p1",
                Json::object([
                    ("id", Json::from("p1")),
                    ("rootPaths", Json::Array(vec![Json::from(r"C:\work\one")])),
                    ("name", Json::from("One")),
                ]),
            )]),
        ),
        (
            "thread-project-assignments",
            Json::object([(
                "t1",
                Json::object([
                    ("projectKind", Json::from("local")),
                    ("projectId", Json::from("p1")),
                ]),
            )]),
        ),
        (
            "thread-project-membership-host-ids",
            Json::object([("t1", Json::from("local"))]),
        ),
        (
            "project-order",
            Json::Array(vec![Json::from("p1"), Json::from("dropped")]),
        ),
        ("pinned-project-ids", Json::Array(vec![Json::from("p1")])),
        (
            "selected-project",
            Json::object([
                ("projectKind", Json::from("local")),
                ("projectId", Json::from("p1")),
            ]),
        ),
        (
            "app-server-project-id-by-legacy-project-id-by-host",
            Json::object([(
                "local:host",
                Json::object([("p1", Json::from("server-p1"))]),
            )]),
        ),
        (
            "electron-persisted-atom-state",
            Json::object([
                ("sidebar-project-expanded-v1-codex:p1", Json::Bool(true)),
                ("flat-project-sidebar-preferences-v1", Json::from("flat")),
            ]),
        ),
        ("electron-account-renderer-state-v1", scope),
    ])
    .to_compact()
    .expect("workspace json")
    .into_bytes()
}

struct Fixture {
    _dir: TestDir,
    store: Store,
    codex_home: PathBuf,
    source_raw: Vec<u8>,
    target_raw: Vec<u8>,
    source_sha: String,
    target_file_sha: String,
    live_time: SystemTime,
    workspace_raw: Option<Vec<u8>>,
    workspace_time: Option<SystemTime>,
}

fn build_fixture(name: &str, with_workspace: bool, same_email_other_workspace: bool) -> Fixture {
    let dir = TestDir::new(name);
    let codex_home = dir.path().join("codex");
    fs::create_dir_all(&codex_home).expect("codex home");
    let store = Store::new(dir.path().join("root"), &codex_home).expect("store");
    store.ensure_layout().expect("layout");
    let source_raw = make_auth(
        "a@example.com",
        "ws-source",
        "sub-source",
        "user-source",
        "token-source",
    );
    let target_raw = if same_email_other_workspace {
        make_auth(
            "a@example.com",
            "ws-other",
            "sub-other",
            "user-other",
            "token-other",
        )
    } else {
        make_auth(
            "b@example.com",
            "ws-target",
            "sub-target",
            "user-target",
            "token-target",
        )
    };
    let target_email = if same_email_other_workspace {
        "a@example.com"
    } else {
        "b@example.com"
    };
    store
        .write_snapshot(target_email, &target_raw)
        .expect("snapshot");
    write_accounts(&store, &["a@example.com", "b@example.com"]);
    store.write_live_raw(&source_raw).expect("live");
    let live_time = set_known_times(store.auth_path(), 1_735_689_845, 123_456_700);
    let source_sha = digest_hex(&fs::read(store.auth_path()).expect("live raw"));
    let target_file_sha = digest_hex(
        &fs::read(store.snapshot_path(target_email).expect("target path")).expect("target raw"),
    );
    let (workspace_raw, workspace_time) = if with_workspace {
        let target_identity = credential_identity(&target_raw).expect("target identity");
        let target_owner = target_identity.renderer_owner.expect("renderer owner");
        let raw = workspace_document(&target_owner, &"a".repeat(64));
        let path = codex_home.join(WORKSPACE_STATE_FILE);
        fs::write(&path, &raw).expect("workspace");
        let time = set_known_times(&path, 1_735_689_900, 222_333_400);
        (Some(raw), Some(time))
    } else {
        (None, None)
    };
    Fixture {
        _dir: dir,
        store,
        codex_home,
        source_raw,
        target_raw,
        source_sha,
        target_file_sha,
        live_time,
        workspace_raw,
        workspace_time,
    }
}

impl Fixture {
    fn workspace_path(&self) -> PathBuf {
        self.codex_home.join(WORKSPACE_STATE_FILE)
    }

    fn assert_original_intact(&self) {
        assert_original_file(self.store.auth_path(), &self.source_raw, self.live_time);
        if let (Some(raw), Some(time)) = (&self.workspace_raw, self.workspace_time) {
            assert_original_file(&self.workspace_path(), raw, time);
        }
    }
}

type Mutation = (String, PathBuf, Vec<u8>);
type MutationAt = (String, usize, PathBuf, Vec<u8>);
type StopScriptItem = Option<Result<(), PortError>>;
type PauseRecord = (bool, bool, bool, bool, bool, usize, bool);
type AccountListHook = Rc<RefCell<Option<(usize, Box<dyn Fn()>)>>>;

struct HookIo {
    inner: StoreSwitchIo,
    fail: Rc<RefCell<Vec<(String, bool)>>>,
    reparse_path: Rc<RefCell<Option<PathBuf>>>,
    mutation: Rc<RefCell<Option<Mutation>>>,
    action_counts: Rc<RefCell<HashMap<String, usize>>>,
    mutation_at: Rc<RefCell<Option<MutationAt>>>,
    fail_journal_stage: Rc<RefCell<Option<String>>>,
}

impl HookIo {
    fn new() -> Self {
        Self {
            inner: StoreSwitchIo,
            fail: Rc::new(RefCell::new(Vec::new())),
            reparse_path: Rc::new(RefCell::new(None)),
            mutation: Rc::new(RefCell::new(None)),
            action_counts: Rc::new(RefCell::new(HashMap::new())),
            mutation_at: Rc::new(RefCell::new(None)),
            fail_journal_stage: Rc::new(RefCell::new(None)),
        }
    }

    fn fail_before(&self, action: &str) {
        self.fail.borrow_mut().push((action.to_owned(), false));
    }

    fn fail_after(&self, action: &str) {
        self.fail.borrow_mut().push((action.to_owned(), true));
    }

    fn reparse(&self, path: PathBuf) {
        *self.reparse_path.borrow_mut() = Some(path);
    }

    fn mutate_on(&self, action: &str, path: PathBuf, bytes: Vec<u8>) {
        *self.mutation.borrow_mut() = Some((action.to_owned(), path, bytes));
    }

    fn mutate_once_on(&self, action: &str, occurrence: usize, path: PathBuf, bytes: Vec<u8>) {
        *self.mutation_at.borrow_mut() = Some((action.to_owned(), occurrence, path, bytes));
    }

    fn fail_journal_stage(&self, stage: &str) {
        *self.fail_journal_stage.borrow_mut() = Some(stage.to_owned());
    }

    fn run<T>(
        &self,
        action: &str,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let action_count = {
            let mut counts = self.action_counts.borrow_mut();
            let entry = counts.entry(action.to_owned()).or_insert(0);
            *entry += 1;
            *entry
        };
        let mutation_at = self.mutation_at.borrow().clone();
        if let Some((target, occurrence, path, bytes)) = mutation_at {
            if target == action && occurrence == action_count {
                fs::write(path, bytes).map_err(|error| error.to_string())?;
            }
        }
        let mutation = self.mutation.borrow().clone();
        if let Some((target, path, bytes)) = mutation {
            if target == action {
                fs::write(path, bytes).map_err(|error| error.to_string())?;
            }
        }
        let fail_before = self
            .fail
            .borrow()
            .iter()
            .any(|(target, after)| target == action && !after);
        if fail_before {
            return Err(format!("injected failure: {action}"));
        }
        let result = operation();
        let fail_after = self
            .fail
            .borrow()
            .iter()
            .any(|(target, after)| target == action && *after);
        if fail_after {
            return Err(format!("injected failure: {action}"));
        }
        result
    }
}

impl SwitchIo for HookIo {
    fn assert_safe(&self, path: &Path) -> Result<(), String> {
        if self.reparse_path.borrow().as_deref() == Some(path) {
            return Err("Credential path contains a link or reparse point".to_owned());
        }
        self.run("assert_safe", || self.inner.assert_safe(path))
    }

    fn read_raw(&self, path: &Path) -> Result<FileRead, String> {
        self.run("read_raw", || self.inner.read_raw(path))
    }

    fn read_credential(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        self.run("read_credential", || {
            self.inner.read_credential(store, path)
        })
    }

    fn write_snapshot(&self, store: &Store, email: &str, raw: &[u8]) -> Result<(), String> {
        self.run("snapshot", || self.inner.write_snapshot(store, email, raw))
    }

    fn read_snapshot(&self, store: &Store, email: &str) -> Result<Vec<u8>, String> {
        self.run("read_snapshot", || self.inner.read_snapshot(store, email))
    }

    fn write_recovery(&self, store: &Store, path: &Path, raw: &[u8]) -> Result<(), String> {
        self.run("backup", || self.inner.write_recovery(store, path, raw))
    }

    fn read_recovery(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        self.run("read_recovery", || self.inner.read_recovery(store, path))
    }

    fn stage_temp(
        &self,
        directory: &Path,
        bytes: &[u8],
        times: Option<(u64, u64)>,
    ) -> Result<PathBuf, String> {
        self.run("temp_stage", || {
            self.inner.stage_temp(directory, bytes, times)
        })
    }

    fn publish_temp(
        &self,
        temp: &Path,
        destination: &Path,
        expected: Option<&[u8]>,
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.run("temp_publish", || {
            self.inner
                .publish_temp(temp, destination, expected, before_publish)
        })
    }

    fn remove_temp(&self, path: &Path) {
        self.inner.remove_temp(path);
    }

    fn read_live_readback(&self, store: &Store) -> Result<Vec<u8>, String> {
        self.run("readback", || self.inner.read_live_readback(store))
    }

    fn remove_file(&self, path: &Path) -> Result<(), String> {
        self.run("remove_file", || self.inner.remove_file(path))
    }

    fn file_times(&self, path: &Path) -> Result<(u64, u64), String> {
        self.run("file_times", || self.inner.file_times(path))
    }

    fn write_journal(&self, store: &Store, document: &Json) -> Result<(), String> {
        self.run("journal", || {
            if self.fail_journal_stage.borrow().as_deref() == document.str_at("stage") {
                return Err(format!(
                    "injected journal stage failure: {}",
                    document.str_at("stage").unwrap_or("")
                ));
            }
            self.inner.write_journal(store, document)
        })
    }

    fn read_journal(&self, store: &Store) -> Result<Option<Json>, String> {
        self.run("read_journal", || self.inner.read_journal(store))
    }

    fn write_workspace_backup(&self, store: &Store, path: &Path, raw: &[u8]) -> Result<(), String> {
        self.run("workspace_backup", || {
            self.inner.write_workspace_backup(store, path, raw)
        })
    }

    fn read_workspace_backup(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        self.run("read_workspace_backup", || {
            self.inner.read_workspace_backup(store, path)
        })
    }

    fn replace_workspace(
        &self,
        store: &Store,
        path: &Path,
        new_bytes: &[u8],
        expected: &[u8],
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.run("workspace_replace", || {
            self.inner
                .replace_workspace(store, path, new_bytes, expected, before_publish)
        })
    }

    fn restore_workspace(
        &self,
        path: &Path,
        original: &[u8],
        expected_current: &[u8],
        times: (u64, u64),
    ) -> Result<(), String> {
        self.run("workspace_restore", || {
            self.inner
                .restore_workspace(path, original, expected_current, times)
        })
    }

    fn restore_live(
        &self,
        store: &Store,
        original: Option<&[u8]>,
        expected_current: Option<&[u8]>,
        times: Option<(u64, u64)>,
    ) -> Result<(), String> {
        self.run("live_restore", || {
            self.inner
                .restore_live(store, original, expected_current, times)
        })
    }

    fn park_remove_live(&self, store: &Store, expected_current: &[u8]) -> Result<(), String> {
        self.run("park", || {
            self.inner.park_remove_live(store, expected_current)
        })
    }
}

#[derive(Clone)]
struct ScriptedProcess {
    busy: bool,
    inner: FakeProcess,
    desktop_script: Rc<RefCell<VecDeque<Option<Vec<DesktopProcess>>>>>,
    stop_script: Rc<RefCell<VecDeque<StopScriptItem>>>,
}

impl ScriptedProcess {
    fn new(chatgpt_running: bool) -> Self {
        Self {
            busy: false,
            inner: FakeProcess::new(chatgpt_running),
            desktop_script: Rc::new(RefCell::new(VecDeque::new())),
            stop_script: Rc::new(RefCell::new(VecDeque::new())),
        }
    }

    fn push_desktop(&self, processes: Option<Vec<(u32, u32)>>) {
        self.desktop_script
            .borrow_mut()
            .push_back(processes.map(|list| {
                list.into_iter()
                    .map(|(pid, session_id)| DesktopProcess { pid, session_id })
                    .collect()
            }));
    }

    fn push_stop(&self, result: StopScriptItem) {
        self.stop_script.borrow_mut().push_back(result);
    }

    fn inner(&self) -> &FakeProcess {
        &self.inner
    }
}

impl ProcessPort for ScriptedProcess {
    fn can_stop_desktop(&self, _: &std::path::Path, _: i64) -> bool {
        !self.busy
    }
    fn desktop_turn_active(&self, _: &str, _: &str) -> bool {
        self.busy
    }
    fn desktop_turn_owner(&self, pid: u32, started: i64, _thread: &str, _turn: &str) -> bool {
        pid == 26044 && started == 1_735_689_900
    }
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        self.inner.chatgpt_running()
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        self.inner.running_names()
    }

    fn current_session_id(&self) -> Result<u32, PortError> {
        self.inner.current_session_id()
    }

    fn desktop_processes(&self) -> Result<Vec<DesktopProcess>, PortError> {
        let scripted = self.desktop_script.borrow_mut().pop_front();
        if let Some(Some(processes)) = scripted {
            return Ok(processes);
        }
        self.inner.desktop_processes()
    }

    fn stop_desktop(&self) -> Result<(), PortError> {
        let scripted = self.stop_script.borrow_mut().pop_front();
        if let Some(Some(result)) = scripted {
            return result;
        }
        self.inner.stop_desktop()
    }

    fn start_desktop(&self) -> Result<(), PortError> {
        self.inner.start_desktop()
    }

    fn wait_desktop_window(&self, timeout_ms: u64) -> Result<bool, PortError> {
        self.inner.wait_desktop_window(timeout_ms)
    }

    fn open_desktop_task(&self, thread_id: &str) -> Result<bool, PortError> {
        self.inner.open_desktop_task(thread_id)
    }
}

type GateCallback = Box<dyn Fn(PauseHandle)>;

#[derive(Clone)]
struct GateProbeProcess {
    inner: FakeProcess,
    pause_holder: Rc<RefCell<Option<PauseHandle>>>,
    on_stop: Rc<RefCell<Option<GateCallback>>>,
    on_ready: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

impl GateProbeProcess {
    fn new(chatgpt_running: bool) -> Self {
        Self {
            inner: FakeProcess::new(chatgpt_running),
            pause_holder: Rc::new(RefCell::new(None)),
            on_stop: Rc::new(RefCell::new(None)),
            on_ready: Rc::new(RefCell::new(None)),
        }
    }

    fn pause_holder(&self) -> Rc<RefCell<Option<PauseHandle>>> {
        self.pause_holder.clone()
    }

    fn on_stop(&self) -> Rc<RefCell<Option<GateCallback>>> {
        self.on_stop.clone()
    }
}

impl ProcessPort for GateProbeProcess {
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        self.inner.chatgpt_running()
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        self.inner.running_names()
    }

    fn current_session_id(&self) -> Result<u32, PortError> {
        self.inner.current_session_id()
    }

    fn desktop_processes(&self) -> Result<Vec<DesktopProcess>, PortError> {
        self.inner.desktop_processes()
    }

    fn stop_desktop(&self) -> Result<(), PortError> {
        let pause = self.pause_holder.borrow().clone();
        let callback = self.on_stop.borrow_mut().take();
        if let (Some(pause), Some(callback)) = (pause, callback) {
            callback(pause);
        }
        self.inner.stop_desktop()
    }

    fn start_desktop(&self) -> Result<(), PortError> {
        self.inner.start_desktop()
    }

    fn wait_desktop_window(&self, timeout_ms: u64) -> Result<bool, PortError> {
        if let Some(callback) = self.on_ready.borrow_mut().take() {
            callback();
        }
        self.inner.wait_desktop_window(timeout_ms)
    }

    fn open_desktop_task(&self, thread_id: &str) -> Result<bool, PortError> {
        self.inner.open_desktop_task(thread_id)
    }
}

#[test]
fn switch_accepts_same_account_rotation_at_desktop_ready_and_unpauses_control() {
    let fixture = build_fixture("restart-credential-rotation", false, false);
    let process = GateProbeProcess::new(true);
    let store = fixture.store.clone();
    let mut rotated = Json::parse_bytes(&fixture.target_raw).unwrap();
    rotated
        .get_mut("tokens")
        .unwrap()
        .set("access_token", "rotated-fixture".into());
    let rotated = rotated.to_bytes().unwrap();
    let rotated_on_start = rotated.clone();
    *process.on_ready.borrow_mut() = Some(Box::new(move || {
        store.write_live_raw(&rotated_on_start).unwrap();
    }));
    let http = FakeHttp::new();
    http.push_response(HttpResponse {
        status: 200,
        headers: vec![],
        body: br#"{"email":"b@example.com","account_id":"ws-target","plan_type":"plus","rate_limit":{"allowed":true,"primary_window":{"used_percent":0,"limit_window_seconds":18000,"reset_at":1736010000}}}"#.to_vec(),
    });
    let mut service = Service::with_ports(Ports {
        process: Box::new(process),
        clock: Box::new(FakeClock::new(1_736_000_000)),
        http: Box::new(http),
        ..Ports::headless()
    })
    .with_store(fixture.store.clone());
    let result = service
        .dispatch("switch", &["b@example.com".into()])
        .unwrap();
    assert_eq!(result.bool_at("committed"), Some(true));
    assert_eq!(fixture.store.read_live_raw().unwrap(), rotated);
    assert_eq!(journal_requires_recovery(&fixture.store), Ok(false));
    assert!(!service.remote_input_paused());
    assert!(!service.continuation_paused());
}

#[test]
fn switch_rejects_different_identity_and_restores_origin_after_desktop_stops() {
    for changed_identity in [true, false] {
        let fixture = build_fixture("restart-unverified-credential", true, false);
        let process = GateProbeProcess::new(true);
        let wrong = if changed_identity {
            make_auth(
                "other@example.invalid",
                "ws-other",
                "sub-other",
                "user-other",
                "other",
            )
        } else {
            let mut raw = Json::parse_bytes(&fixture.target_raw).unwrap();
            raw.get_mut("tokens")
                .unwrap()
                .set("access_token", "different-fixture".into());
            raw.to_bytes().unwrap()
        };
        let store = fixture.store.clone();
        let unexpected = wrong.clone();
        *process.on_ready.borrow_mut() = Some(Box::new(move || {
            store.write_live_raw(&unexpected).unwrap();
        }));
        let http = FakeHttp::new();
        http.push_response(HttpResponse {
            status: 200,
            headers: vec![],
            body: br#"{"email":"b@example.com","account_id":"ws-other"}"#.to_vec(),
        });
        let mut service = Service::with_ports(Ports {
            process: Box::new(process),
            http: Box::new(http),
            clock: Box::new(FakeClock::new(1_736_000_000)),
            ..Ports::headless()
        })
        .with_store(fixture.store.clone());
        let result = service
            .dispatch("switch", &["b@example.com".into()])
            .unwrap();
        assert_eq!(result.str_at("code"), Some("commit_failed"));
        assert_eq!(result.bool_at("rollback_complete"), Some(true));
        assert!(!service.remote_input_paused());
        assert!(!service.continuation_paused());
        assert_eq!(journal_requires_recovery(&fixture.store), Ok(false));
        fixture.assert_original_intact();
        let rejected = fs::read_dir(fixture.store.recovery_dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("auth-rejected-")
            })
            .unwrap();
        assert_eq!(
            fixture.store.read_credential_file(&rejected).unwrap(),
            wrong
        );
    }
}

#[test]
fn pending_switch_recovery_requires_its_durable_fact() {
    let fixture = build_fixture("pending-fact-recovery", false, false);
    let io = HookIo::new();
    io.fail_journal_stage("committed");
    let error = AccountSwitch::new(
        &fixture.store,
        &FakeProcess::new(false),
        &FakeClock::new(1_736_000_000),
        &io,
    )
    .execute(&SwitchRequest::manual("b@example.com"))
    .unwrap_err();
    assert!(error.recovery_needed);
    let journal = read_journal(&fixture.store).unwrap();
    assert_eq!(journal.str_at("stage"), Some("commit_pending"));
    let ledger = fixture.store.data_dir().join("continuation.json");
    let parked = ledger.with_extension("fixture");
    fs::rename(&ledger, &parked).unwrap();
    let mut service = Service::with_ports(Ports::headless()).with_store(fixture.store.clone());
    assert_eq!(
        service
            .dispatch("recover_switch", &[])
            .unwrap()
            .bool_at("ok"),
        Some(false)
    );
    assert!(service.remote_input_paused());
    assert_eq!(read_journal(&fixture.store), Some(journal));
    fs::rename(parked, ledger).unwrap();
    assert_eq!(
        service
            .dispatch("recover_switch", &[])
            .unwrap()
            .bool_at("ok"),
        Some(true)
    );
    assert!(!service.remote_input_paused());
    assert_eq!(journal_requires_recovery(&fixture.store), Ok(false));
}

#[test]
fn switch_recovers_a_legacy_committed_journal_with_rotated_live_credentials() {
    let fixture = build_fixture("legacy-switch-recovery", false, false);
    let target = fixture.store.snapshot_path("b@example.com").unwrap();
    let target_file = digest_hex(digest_hex(&fs::read(target).unwrap()).as_bytes());
    let journal = Json::object([
        ("version", 1.into()),
        ("stage", "recovery_needed".into()),
        ("recovery_needed", true.into()),
        (
            "hashes",
            Json::object([
                ("target_file", target_file.clone().into()),
                ("live_after", digest_hex(&fixture.target_raw).into()),
            ]),
        ),
        (
            "history",
            Json::Array(vec![Json::object([
                ("stage", "committed".into()),
                ("hash", target_file.into()),
            ])]),
        ),
    ]);
    let mut rotated = Json::parse_bytes(&fixture.target_raw).unwrap();
    rotated
        .get_mut("tokens")
        .unwrap()
        .set("access_token", "rotated-fixture".into());
    let rotated = rotated.to_bytes().unwrap();
    fixture.store.write_live_raw(&rotated).unwrap();
    fixture
        .store
        .write_raw_private(
            &fixture.store.data_dir().join(SWITCH_JOURNAL_FILE),
            &journal.to_bytes().unwrap(),
        )
        .unwrap();
    let mut service = Service::with_ports(Ports::headless()).with_store(fixture.store.clone());
    assert!(service.remote_input_paused());
    assert_eq!(
        service
            .dispatch("recover_switch", &[])
            .unwrap()
            .bool_at("ok"),
        Some(true)
    );
    assert!(!service.remote_input_paused());
    assert!(!service.continuation_paused());
    assert_eq!(journal_requires_recovery(&fixture.store), Ok(false));
    assert_eq!(fixture.store.read_live_raw().unwrap(), rotated);
}

#[test]
fn failure_injection_at_every_write_point_rolls_back_in_reverse_order() {
    let cases = vec![
        ("backup", Some(("backup", false)), vec![]),
        ("snapshot", Some(("snapshot", false)), vec!["desktop"]),
        ("temp-stage", Some(("temp_stage", false)), vec!["desktop"]),
        (
            "temp-publish",
            Some(("temp_publish", false)),
            vec!["desktop"],
        ),
        (
            "temp-publish-after",
            Some(("temp_publish", true)),
            vec!["live", "desktop"],
        ),
        (
            "readback",
            Some(("readback", false)),
            vec!["live", "desktop"],
        ),
        (
            "workspace-backup",
            Some(("workspace_backup", false)),
            vec!["live", "desktop"],
        ),
        (
            "workspace-replace",
            Some(("workspace_replace", false)),
            vec!["live", "desktop"],
        ),
        (
            "workspace-replace-after",
            Some(("workspace_replace", true)),
            vec!["workspace", "live", "desktop"],
        ),
    ];
    for (name, failure, expected_order) in cases {
        let fixture = build_fixture(&format!("rollback-{name}"), true, false);
        let process = FakeProcess::new(true);
        let clock = FakeClock::new(1_700_000_000);
        let io = HookIo::new();
        if let Some((action, after)) = failure {
            if after {
                io.fail_after(action);
            } else {
                io.fail_before(action);
            }
        }
        let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
            .execute(&SwitchRequest::manual("b@example.com"))
            .expect_err(name);
        assert_eq!(error.rollback_order, expected_order, "{name}");
        fixture.assert_original_intact();
        if let (Some(raw), Some(time)) = (&fixture.workspace_raw, fixture.workspace_time) {
            assert_original_file(&fixture.workspace_path(), raw, time);
        }
        assert!(
            continuation_switches(&fixture.store).is_empty(),
            "{name}: switch fact emitted on failure"
        );
        assert_eq!(
            process.desktop_processes().unwrap().len(),
            1,
            "{name}: prior desktop state not restored"
        );
        if name != "backup" {
            assert!(
                error.recovery_file.is_some(),
                "{name}: recovery evidence missing"
            );
            assert!(!recovery_files(&fixture.store).is_empty(), "{name}");
        }
        let leftovers: Vec<PathBuf> = fs::read_dir(&fixture.codex_home)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".nx-") && name.ends_with(".tmp"))
            })
            .collect();
        assert!(leftovers.is_empty(), "{name}: staged temp leaked");
        let journal = read_journal(&fixture.store).expect("journal");
        assert_eq!(journal.bool_at("recovery_needed"), Some(false), "{name}");
        assert_eq!(journal.str_at("stage"), Some("rolled_back"), "{name}");
    }
}

#[test]
fn desktop_restart_failure_rolls_back_workspace_live_and_restarts_desktop() {
    let fixture = build_fixture("rollback-desktop-restart", true, false);
    let process = FakeProcess::new(true);
    process.push_start_result(false);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("desktop restart should fail");
    assert_eq!(error.code, "desktop_restart_failed");
    assert!(error.rollback_complete);
    assert!(!error.recovery_needed);
    assert_eq!(error.rollback_order, vec!["workspace", "live", "desktop"]);
    fixture.assert_original_intact();
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
    assert_eq!(process.start_calls(), 2);
    assert_eq!(process.launched_pids().len(), 1);
    assert!(continuation_switches(&fixture.store).is_empty());

    let failing = FakeProcess::new(true);
    failing.push_start_result(false);
    failing.push_start_result(false);
    let fixture = build_fixture("rollback-desktop-restart-fails", true, false);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &failing, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("desktop restart rollback should fail");
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    fixture.assert_original_intact();
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
}

#[test]
fn stop_failure_marks_recovery_needed_keeps_evidence_and_blocks_retry() {
    let fixture = build_fixture("stop-failure", true, false);
    let process = FakeProcess::new(true);
    process.push_stop_result(Err(PortError::Io("stop failed".to_owned())));
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("stop failure");
    assert_eq!(error.code, "stop_failed");
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    assert_eq!(error.rollback_order, Vec::<&str>::new());
    assert!(error.recovery_file.is_some());
    assert!(!recovery_files(&fixture.store).is_empty());
    fixture.assert_original_intact();
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));

    // Restart never blindly replays side effects while recovery is pending.
    let second_io = HookIo::new();
    let second = AccountSwitch::new(&fixture.store, &process, &clock, &second_io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("journal should block");
    assert_eq!(second.code, "recovery_needed");
    assert!(second.recovery_needed);
    fixture.assert_original_intact();
    assert_eq!(process.stop_calls(), 1);
    assert_eq!(process.start_calls(), 0);

    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process.clone()),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
    assert_eq!(journal_requires_recovery(&fixture.store), Ok(true));
}

#[test]
fn rollback_failure_marks_recovery_needed_and_emits_no_switch_fact() {
    let fixture = build_fixture("rollback-failure", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    io.fail_before("workspace_backup");
    io.fail_before("live_restore");
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("rollback failure");
    assert_eq!(error.code, "rollback_failed");
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    assert!(error.recovery_file.is_some());
    assert!(!recovery_files(&fixture.store).is_empty());
    // The failed live rollback leaves the target credential in place.
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw
    );
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
}

#[test]
fn lock_contention_and_reparse_points_are_refused_without_writes() {
    let fixture = build_fixture("lock-contention", false, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let held = nx_vault::exclusive_store_lock(fixture.store.snapshots_dir()).expect("hold lock");
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("lock contention");
    assert_eq!(error.code, "lock_busy");
    drop(held);
    fixture.assert_original_intact();
    assert!(continuation_switches(&fixture.store).is_empty());
    assert!(recovery_files(&fixture.store).is_empty());

    let fixture = build_fixture("reparse-refusal", true, false);
    let process = FakeProcess::new(false);
    let io = HookIo::new();
    io.reparse(fixture.store.auth_path().to_path_buf());
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("reparse refusal");
    assert_eq!(error.code, "reparse_point");
    assert!(recovery_files(&fixture.store).is_empty());
    assert!(continuation_switches(&fixture.store).is_empty());
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    fixture.assert_original_intact();
}

#[test]
fn same_email_different_workspace_identity_is_rejected() {
    let fixture = build_fixture("same-email-other-workspace", true, true);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("a@example.com"))
        .expect_err("workspace identity mismatch");
    assert_eq!(error.code, "identity_mismatch");
    assert!(!error.recovery_needed);
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    fixture.assert_original_intact();
    assert!(recovery_files(&fixture.store).is_empty());
    assert!(continuation_switches(&fixture.store).is_empty());
}

#[test]
fn concurrent_live_mutation_marks_recovery_needed_and_never_replays() {
    let fixture = build_fixture("concurrent-live", true, false);
    let mutated = make_auth(
        "a@example.com",
        "ws-source",
        "sub-source",
        "user-source",
        "token-mutated",
    );
    let io = HookIo::new();
    io.mutate_on(
        "temp_publish",
        fixture.store.auth_path().to_path_buf(),
        mutated.clone(),
    );
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("concurrent live mutation");
    assert_eq!(error.code, "concurrent_mutation");
    assert!(error.recovery_needed);
    assert!(error.recovery_file.is_some());
    assert!(!recovery_files(&fixture.store).is_empty());
    // The external writer's bytes are not overwritten; only the journal and
    // recovery evidence remain.
    assert_eq!(fs::read(fixture.store.auth_path()).unwrap(), mutated);
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
    let reader = HookIo::new();
    let blocked = AccountSwitch::new(&fixture.store, &process, &clock, &reader)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("journal blocks replay");
    assert_eq!(blocked.code, "recovery_needed");
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    assert_eq!(fs::read(fixture.store.auth_path()).unwrap(), mutated);
    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
}

#[test]
fn processes_outside_the_current_windows_session_are_ignored() {
    let fixture = build_fixture("session-filter", false, false);
    let process = FakeProcess::new(false);
    process.set_current_session(1);
    process.set_desktop_processes(&[(10, 1), (20, 2), (30, 2)]);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect("switch with session filter");
    assert!(outcome.desktop_was_running);
    assert!(outcome.desktop_restarted);
    assert_eq!(process.stopped_pids(), vec![10]);
    assert_eq!(process.start_calls(), 1);
    assert_eq!(process.desktop_processes().unwrap().len(), 1);
}

#[test]
fn automatic_preconditions_reject_changed_source_target_and_expired_quota() {
    let fixture = build_fixture("auto-preconditions", false, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let invalid = |request: SwitchRequest, code: &str| {
        let io = HookIo::new();
        let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
            .execute(&request)
            .expect_err(code);
        assert_eq!(error.code, code);
        fixture.assert_original_intact();
        assert!(continuation_switches(&fixture.store).is_empty());
        assert!(recovery_files(&fixture.store).is_empty());
    };
    invalid(
        SwitchRequest::auto(
            "a@example.com",
            "b@example.com",
            &"0".repeat(64),
            &fixture.target_file_sha,
            clock.now_unix() + 300,
        ),
        "expected_auth_mismatch",
    );
    invalid(
        SwitchRequest::auto(
            "a@example.com",
            "b@example.com",
            &fixture.source_sha,
            &"0".repeat(64),
            clock.now_unix() + 300,
        ),
        "expected_target_mismatch",
    );
    invalid(
        SwitchRequest::auto(
            "c@example.com",
            "b@example.com",
            &fixture.source_sha,
            &fixture.target_file_sha,
            clock.now_unix() + 300,
        ),
        "source_mismatch",
    );
    invalid(
        SwitchRequest::auto(
            "a@example.com",
            "b@example.com",
            &fixture.source_sha,
            &fixture.target_file_sha,
            clock.now_unix(),
        ),
        "quota_expired",
    );
}

#[test]
fn park_removes_live_only_after_verified_backup() {
    let fixture = build_fixture("park-backup-failure", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    io.fail_before("backup");
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::park())
        .expect_err("backup failure");
    assert_eq!(error.code, "backup_failed");
    fixture.assert_original_intact();
    assert_eq!(process.stop_calls(), 0);

    let fixture = build_fixture("park-success", true, false);
    let process = FakeProcess::new(true);
    let io = HookIo::new();
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::park())
        .expect("park");
    assert!(outcome.committed);
    assert!(!fixture.store.auth_path().exists());
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
    assert!(outcome.recovery_file.is_some());
    let recovery = outcome.recovery_file.expect("recovery path");
    assert_eq!(
        Store::decrypt_credential(&fs::read(&recovery).unwrap()).unwrap(),
        fixture.source_raw
    );
    assert_eq!(process.stop_calls(), 1);
    assert_eq!(process.start_calls(), 1);
    assert!(continuation_switches(&fixture.store).is_empty());
}

#[test]
fn restore_projects_migrates_live_workspace_without_replacing_live() {
    let fixture = build_fixture("restore-projects", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let outcome =
        restore_projects(&fixture.store, &process, &clock, &io).expect("restore projects");
    assert!(outcome.committed);
    assert!(outcome.workspace_migrated);
    assert!(outcome.desktop_was_running);
    assert!(outcome.desktop_restarted);
    assert_eq!(outcome.origin.as_deref(), Some("a@example.com"));
    assert!(outcome.target.is_none());
    assert!(outcome.fact.is_none());
    assert!(outcome.recovery_file.is_none());
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.source_raw
    );
    let workspace = Json::parse_bytes(&fs::read(fixture.workspace_path()).unwrap()).unwrap();
    assert_eq!(
        workspace
            .get_path(&["custom-unknown", "keep"])
            .and_then(Json::as_bool),
        Some(true)
    );
    let source_identity = credential_identity(&fixture.source_raw).unwrap();
    let source_owner = source_identity.renderer_owner.unwrap();
    assert!(workspace
        .get_path(&[
            "electron-account-renderer-state-v1",
            "inactive",
            source_owner.as_str(),
            "globals",
            "local-projects",
            "p1"
        ])
        .is_some());
    assert_eq!(process.stop_calls(), 1);
    assert_eq!(process.start_calls(), 1);
    assert!(continuation_switches(&fixture.store).is_empty());
    let backup = fixture.store.recovery_dir().join(WORKSPACE_RECOVERY_FILE);
    assert_eq!(
        Store::decrypt_credential(&fs::read(backup).unwrap()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
}

#[test]
fn cli_only_switch_never_launches_desktop_and_auto_does_not_touch_workspace() {
    let fixture = build_fixture("cli-only-auto", true, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let request = SwitchRequest::auto(
        "a@example.com",
        "b@example.com",
        &fixture.source_sha,
        &fixture.target_file_sha,
        clock.now_unix() + 300,
    );
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&request)
        .expect("auto switch");
    assert!(outcome.committed);
    assert!(!outcome.desktop_was_running);
    assert!(!outcome.desktop_restarted);
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    assert!(process.launched_pids().is_empty());
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw
    );
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap(),
        "automatic CLI-only switch must not rewrite workspace"
    );
    let switches = continuation_switches(&fixture.store);
    assert_eq!(switches.len(), 1);
    assert_eq!(switches[0].str_at("source"), Some("auto"));
    assert_eq!(switches[0].str_at("origin"), Some("a@example.com"));
    assert_eq!(switches[0].str_at("target"), Some("b@example.com"));
    assert!(outcome.fact.is_some());

    // Manual switch in the same CLI-only environment also never opens a window.
    let fixture = build_fixture("cli-only-manual", true, false);
    let process = FakeProcess::new(false);
    let io = HookIo::new();
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect("manual switch");
    assert!(outcome.committed);
    assert_eq!(process.start_calls(), 0);
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw
    );
}

#[test]
fn desktop_running_stops_migrates_workspace_with_unknown_fields_and_restarts() {
    let fixture = build_fixture("desktop-success", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect("manual switch");
    assert!(outcome.committed);
    assert!(outcome.workspace_migrated);
    assert!(outcome.desktop_was_running);
    assert!(outcome.desktop_restarted);
    assert_eq!(process.stop_calls(), 1);
    assert_eq!(process.start_calls(), 1);
    assert_eq!(process.stopped_pids(), vec![1]);
    assert_eq!(process.launched_pids().len(), 1);
    assert_eq!(process.desktop_processes().unwrap().len(), 1);
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw
    );
    assert_eq!(
        credential_identity(&fs::read(fixture.store.auth_path()).unwrap())
            .unwrap()
            .email,
        "b@example.com"
    );
    let target_identity = credential_identity(&fixture.target_raw).unwrap();
    let target_owner = target_identity.renderer_owner.clone().unwrap();
    let updated_raw = fs::read(fixture.workspace_path()).unwrap();
    let updated = Json::parse_bytes(&updated_raw).expect("updated workspace json");
    assert_eq!(
        updated
            .get_path(&["custom-unknown", "keep"])
            .and_then(Json::as_bool),
        Some(true),
        "unknown top-level field preserved"
    );
    assert_eq!(
        updated
            .get_path(&["custom-unknown", "label"])
            .and_then(Json::as_str),
        Some("keep-label")
    );
    let scope = updated
        .get("electron-account-renderer-state-v1")
        .expect("scope");
    let target = scope
        .get_path(&["inactive", target_owner.as_str()])
        .expect("target inactive");
    assert_eq!(
        target
            .get_path(&["globals", "existing-target-field"])
            .and_then(Json::as_str),
        Some("keep-me")
    );
    assert_eq!(
        target
            .get_path(&["globals", "unknown-global", "nested"])
            .and_then(Json::as_i64),
        Some(9)
    );
    assert_eq!(
        target
            .get_path(&["globals", "local-projects", "p1", "rootPaths"])
            .and_then(Json::as_array)
            .map(<[Json]>::len),
        Some(1)
    );
    assert_eq!(
        target
            .get_path(&["globals", "thread-project-assignments", "t1", "projectId"])
            .and_then(Json::as_str),
        Some("p1")
    );
    assert_eq!(
        target
            .get_path(&[
                "globals",
                "app-server-project-id-by-legacy-project-id-by-host",
                "local:host",
                "p1"
            ])
            .and_then(Json::as_str),
        Some("server-p1")
    );
    assert_eq!(
        target
            .get_path(&["atoms", "target-atom"])
            .and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(
        target
            .get_path(&["atoms", "sidebar-project-expanded-v1-codex:p1"])
            .and_then(Json::as_bool),
        Some(true)
    );
    let workspace_backup = fixture.store.recovery_dir().join(WORKSPACE_RECOVERY_FILE);
    assert!(workspace_backup.is_file());
    let decrypted = Store::decrypt_credential(&fs::read(&workspace_backup).unwrap())
        .expect("workspace backup decrypt");
    assert_eq!(decrypted, fixture.workspace_raw.clone().unwrap());
    let switches = continuation_switches(&fixture.store);
    assert_eq!(switches.len(), 1);
    assert_eq!(switches[0].str_at("source"), Some("manual"));
    assert_eq!(switches[0].str_at("origin"), Some("a@example.com"));
    assert_eq!(switches[0].str_at("target"), Some("b@example.com"));
    assert_eq!(
        switches[0].str_at("origin_auth_sha"),
        Some(fixture.source_sha.as_str())
    );
    assert_eq!(
        switches[0].str_at("target_auth_sha"),
        Some(digest_hex(&fixture.target_raw).as_str())
    );
    assert!(outcome.recovery_file.is_some());
    assert_eq!(recovery_files(&fixture.store).len(), 1);

    // A shared-format workspace also preserves local projects and unknown keys.
    let mut shared = Json::object([
        ("shared-unknown", Json::from("keep")),
        (
            "electron-renderer-content-owner",
            Json::from("c".repeat(64)),
        ),
        (
            "local-projects",
            Json::object([(
                "p2",
                Json::object([
                    ("id", Json::from("p2")),
                    ("rootPaths", Json::Array(vec![Json::from(r"D:\work\two")])),
                ]),
            )]),
        ),
        (
            "app-server-project-id-by-legacy-project-id-by-host",
            Json::object([(
                "local:host",
                Json::object([("p2", Json::from("server-p2"))]),
            )]),
        ),
        (
            "thread-project-assignments",
            Json::object([(
                "t2",
                Json::object([
                    ("projectKind", Json::from("local")),
                    ("projectId", Json::from("p2")),
                ]),
            )]),
        ),
    ]);
    shared.set(
        &format!("electron-owner-value:selected-project:{}", "c".repeat(64)),
        Json::object([
            ("projectKind", Json::from("local")),
            ("projectId", Json::from("p2")),
        ]),
    );
    shared.set(
        &format!("electron-owner-atoms:{}", "c".repeat(64)),
        Json::object([("sidebar-project-expanded-v1-codex:p2", Json::Bool(true))]),
    );
    let migrated =
        migrate_workspace_document(shared.to_compact().unwrap().as_bytes(), &target_owner)
            .expect("shared migrate")
            .expect("shared changed");
    let migrated = Json::parse_bytes(&migrated).expect("migrated json");
    assert_eq!(
        migrated.get("shared-unknown").and_then(Json::as_str),
        Some("keep")
    );
    assert!(migrated
        .get(&format!("electron-owner-atoms:{target_owner}"))
        .and_then(|value| value.get("sidebar-project-expanded-v1-codex:p2"))
        .and_then(Json::as_bool)
        .unwrap_or(false));
    assert!(migrated
        .get(&format!(
            "electron-owner-value:selected-project:{target_owner}"
        ))
        .is_some());
    assert!(migrated
        .get(&format!(
            "electron-owner-value:app-server-projects-migration-by-host:{target_owner}"
        ))
        .and_then(|value| value.get_path(&["local:host", "pendingThreadAssignmentIds"]))
        .is_some());
}

fn collect_journal_strings(value: &Json, output: &mut Vec<String>) {
    match value {
        Json::Str(text) => output.push(text.clone()),
        Json::Array(items) => {
            for item in items {
                collect_journal_strings(item, output);
            }
        }
        Json::Object(entries) => {
            for (_, item) in entries {
                collect_journal_strings(item, output);
            }
        }
        _ => {}
    }
}

#[test]
fn crash_journal_has_only_stage_and_hashes_and_blocks_blind_replay() {
    let fixture = build_fixture("journal-safe", false, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect("switch");
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.int_at("version"), Some(1));
    assert_eq!(journal.str_at("stage"), Some("committed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(false));
    let hashes = journal
        .get("hashes")
        .and_then(Json::as_object)
        .expect("hashes");
    assert!(!hashes.is_empty());
    for (key, value) in hashes {
        let text = value.as_str().expect("hash string");
        assert!(
            text == "missing"
                || (text.len() == 64
                    && text
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))),
            "journal hash {key} is not a digest: {text}"
        );
    }
    for item in journal
        .get("history")
        .and_then(Json::as_array)
        .expect("history")
    {
        let keys: Vec<&str> = item
            .as_object()
            .expect("history object")
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert!(keys.iter().all(|key| matches!(*key, "stage" | "hash")));
        let hash = item.str_at("hash").expect("history hash");
        assert_eq!(hash.len(), 64);
        assert!(hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    }
    let mut strings = Vec::new();
    collect_journal_strings(&journal, &mut strings);
    let serialized = journal.to_compact().expect("journal compact");
    for secret in [
        "a@example.com",
        "b@example.com",
        "token-source",
        "token-target",
        "refresh-source",
        "refresh-target",
        "sub-source",
        "sub-target",
        "user-source",
        "user-target",
        "ws-source",
        "ws-target",
        "id_token",
        "access_token",
    ] {
        assert!(
            !serialized.contains(secret),
            "journal leaked secret marker {secret}"
        );
        assert!(
            !strings.iter().any(|item| item.contains(secret)),
            "journal leaked string {secret}"
        );
    }
    let allowed_stages = [
        "preparing",
        "prepared",
        "backup_written",
        "writers_stopped",
        "snapshot_saved",
        "recovery_refreshed",
        "parked",
        "live_replaced",
        "live_verified",
        "workspace_backed_up",
        "workspace_replaced",
        "desktop_restart",
        "commit_pending",
        "committed",
        "rolled_back",
        "recovery_needed",
        "recovery_cleared",
    ];
    for text in &strings {
        if !allowed_stages.contains(&text.as_str()) {
            assert!(
                text == "missing"
                    || (text.len() == 64
                        && text
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))),
                "unexpected journal string: {text}"
            );
        }
    }
    // A crash between side effects and commit leaves a non-terminal journal;
    // restart must refuse instead of blindly replaying.
    let fixture = build_fixture("journal-crash", true, false);
    let crash = Json::object([
        ("version", Json::Int(1)),
        ("stage", Json::from("live_replaced")),
        ("recovery_needed", Json::Bool(false)),
        (
            "hashes",
            Json::object([
                ("origin_auth", Json::from(fixture.source_sha.clone())),
                ("target_auth", Json::from(digest_hex(&fixture.target_raw))),
            ]),
        ),
        ("history", Json::Array(Vec::new())),
    ]);
    fs::write(
        journal_path(&fixture.store),
        crash.to_bytes().expect("journal bytes"),
    )
    .expect("write crash journal");
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("crash journal blocks replay");
    assert_eq!(error.code, "recovery_needed");
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    fixture.assert_original_intact();
    assert!(continuation_switches(&fixture.store).is_empty());
    assert_eq!(recovery_files(&fixture.store).len(), 0);
    assert_eq!(
        read_journal(&fixture.store).unwrap().str_at("stage"),
        Some("live_replaced")
    );
    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
}

#[test]
fn service_switch_wiring_pauses_flags_and_blocks_after_failure() {
    let fixture = build_fixture("service-switch", false, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process.clone()),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    let result = service.switch_method(&[Json::from("b@example.com")]);
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_eq!(result.bool_at("accepted"), Some(true));
    assert!(result.str_at("operation_id").is_some());
    assert_eq!(result.str_at("target"), Some("b@example.com"));
    assert!(!service.switching());
    assert!(!service.continuation_paused());
    assert!(!service.remote_input_paused());
    assert_eq!(continuation_switches(&fixture.store).len(), 1);
    let operation_id = result.str_at("operation_id").unwrap().to_owned();
    assert_eq!(service.operation_kind(&operation_id), Some("switch"));
    assert_eq!(service.operation_source(&operation_id), Some("manual"));
    // Switch back with relay (the snapshot for a@example.com now matches the
    // original source credential).
    let target = [Json::from("a@example.com")];
    assert_eq!(service.relay_method(&target).bool_at("ok"), Some(false));
    assert_eq!(
        service
            .dispatch("set_relay_pick", &target)
            .unwrap()
            .str_at("mode"),
        Some("picked")
    );
    let relay = service.relay_method(&target);
    assert_eq!(relay.bool_at("ok"), Some(true));
    assert_eq!(relay.bool_at("accepted"), Some(true));
    assert_eq!(relay.str_at("source"), Some("relay"));
    assert_eq!(continuation_switches(&fixture.store).len(), 2);
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.source_raw
    );

    // A stop failure through the service blocks continuation and retry.
    let fixture = build_fixture("service-stop-failure", true, false);
    let process = FakeProcess::new(true);
    process.push_stop_result(Err(PortError::Io("stop failed".to_owned())));
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    let result = service.switch_method(&[Json::from("b@example.com")]);
    assert_eq!(result.bool_at("ok"), Some(false));
    assert_eq!(result.bool_at("recovery_needed"), Some(true));
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
    assert!(continuation_switches(&fixture.store).is_empty());
    let blocked_switch = service.switch_method(&[Json::from("b@example.com")]);
    assert_eq!(blocked_switch.bool_at("ok"), Some(false));
    assert_eq!(blocked_switch.bool_at("recovery_needed"), Some(true));
    assert_eq!(blocked_switch.str_at("code"), Some("recovery_needed"));
    let retry = service.retry_resume_task_method(&[
        Json::from("rev"),
        Json::from("0123456789abcdef0123456789abcdef"),
        Json::Bool(true),
    ]);
    assert_eq!(retry.bool_at("ok"), Some(false));
    assert_eq!(retry.str_at("code"), Some("account_operation_busy"));
}

#[test]
fn switch_notice_and_panel_result_use_the_same_transaction() {
    use nx_desktop::account_switch::SwitchStage;
    use nx_desktop::panel_focus::BlurReason;
    use nx_desktop::service::{SwitchNotice, SwitchNoticeSink};
    use nx_desktop::webview_host::{
        DocumentKind, HostedDocument, IncomingWebMessage, WebViewConfig, WebViewError, WebViewHost,
        WebViewRuntime, SYNTHETIC_ORIGIN,
    };
    use std::sync::{Arc, Mutex};

    struct RecordingHost(Arc<Mutex<Vec<SwitchNotice>>>);
    impl WebViewHost for RecordingHost {
        fn switch_notice_sink(&self) -> Option<SwitchNoticeSink> {
            let notices = self.0.clone();
            Some(Arc::new(move |_, notice| {
                notices.lock().unwrap().push(notice)
            }))
        }
        fn create(&mut self, _: &WebViewConfig) -> Result<(), WebViewError> {
            Ok(())
        }
        fn load(&mut self, _: u64, _: &HostedDocument) -> Result<(), WebViewError> {
            Ok(())
        }
        fn run_script(&mut self, _: &str) -> Result<(), WebViewError> {
            Ok(())
        }
        fn destroy(&mut self) -> Result<(), WebViewError> {
            Ok(())
        }
    }

    let fixture = build_fixture("switch-notice", false, false);
    let process = FakeProcess::new(true);
    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(1_736_000_000)),
        process: Box::new(process.clone()),
        ..Ports::headless()
    })
    .with_store(fixture.store.clone());
    let blur_leases = service.blur_leases().clone();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = WebViewRuntime::new(RecordingHost(notices.clone()), service);
    runtime.create(&WebViewConfig::default()).unwrap();
    runtime.navigate_desktop(None).unwrap();
    let mut request = |method, args: Vec<Json>| {
        let payload = Json::object([
            ("id", "status-test".into()),
            ("method", Json::from(method)),
            ("args", Json::Array(args)),
        ])
        .to_compact()
        .unwrap()
        .into_bytes();
        runtime
            .dispatch_web_message(&IncomingWebMessage {
                origin: SYNTHETIC_ORIGIN.into(),
                is_main_frame: true,
                document_kind: DocumentKind::Desktop,
                navigation_generation: runtime.generation(),
                payload,
            })
            .json()
            .unwrap()
            .get("result")
            .cloned()
            .expect("bridge result")
    };
    request(
        "set_panel_focus_guard",
        vec![false.into(), false.into(), 1.into(), true.into()],
    );
    assert!(blur_leases.holds(BlurReason::Remote));
    let result = request("switch", vec!["b@example.com".into()]);
    assert_eq!(result.bool_at("committed"), Some(true), "{result:?}");
    assert!(!blur_leases.holds(BlurReason::Switch));
    assert!(blur_leases.suppressed());
    assert_eq!(
        request("get_data", vec![false.into()])
            .get("last_result")
            .unwrap()
            .str_at("id"),
        result.str_at("operation_id")
    );
    assert_eq!(
        *notices.lock().unwrap(),
        [
            SwitchNotice::Switching,
            SwitchNotice::Stage(SwitchStage::CheckingTarget),
            SwitchNotice::Stage(SwitchStage::StoppingDesktop),
            SwitchNotice::Stage(SwitchStage::SavingCredential),
            SwitchNotice::Stage(SwitchStage::ReplacingCredential),
            SwitchNotice::Stage(SwitchStage::VerifyingCredential),
            SwitchNotice::Stage(SwitchStage::RestartingDesktop),
            SwitchNotice::Switched,
        ]
    );

    let repeated = request("switch", vec!["b@example.com".into()]);
    assert_eq!(repeated.bool_at("already_current"), Some(true));
    assert_eq!(process.stop_calls(), 1);
    assert_eq!(process.start_calls(), 1);

    process.push_start_result(false);
    let failed = request("switch", vec!["a@example.com".into()]);
    assert_eq!(failed.bool_at("ok"), Some(false));
    assert!(!blur_leases.holds(BlurReason::Switch));
    assert!(blur_leases.holds(BlurReason::Remote));
    request(
        "set_panel_focus_guard",
        vec![false.into(), false.into(), 2.into(), false.into()],
    );
    assert!(!blur_leases.suppressed());
    let failure = *notices.lock().unwrap().last().unwrap();
    assert!(notices
        .lock()
        .unwrap()
        .contains(&SwitchNotice::Stage(SwitchStage::RollingBack)));
    assert!(matches!(failure, SwitchNotice::Failed(_)));
    assert_eq!(failed.str_at("error"), Some(failure.text()));
    assert!(failure.text().chars().all(|c| !c.is_ascii_alphabetic()));
}

// ---- synthetic Orca databases for resume dispatch ----------------------

type FarProc = Option<unsafe extern "system" fn() -> isize>;
type TestOpen =
    unsafe extern "system" fn(*const c_char, *mut *mut c_void, i32, *const c_char) -> i32;
type TestClose = unsafe extern "system" fn(*mut c_void) -> i32;
type TestExec = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    Option<unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_char, *mut *mut c_char) -> i32>,
    *mut c_void,
    *mut *mut c_char,
) -> i32;
type TestErrMsg = unsafe extern "system" fn(*mut c_void) -> *const c_char;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> FarProc;
}

fn load_symbol<T: Copy>(module: *mut c_void, name: &str) -> T {
    let name_bytes = format!("{name}\0");
    // SAFETY: module is live and name_bytes is NUL-terminated.
    let procedure = unsafe { GetProcAddress(module, name_bytes.as_ptr().cast()) };
    let procedure = procedure.unwrap_or_else(|| panic!("missing sqlite symbol {name}"));
    // SAFETY: requested symbols have the matching FFI signature below.
    unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&procedure) }
}

#[test]
fn desktop_turn_after_orca_creation_is_bound_at_switch_only_with_current_process_proof() {
    const ID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
    const TURN: &str = "bbbbbbbb-1111-2222-3333-444444444444";
    for case in [
        "desktop",
        "running",
        "relay_running",
        "side_running",
        "side_quota",
        "from_side",
        "unrelated",
        "side_worker",
        "side_archived",
        "side_orphan",
        "stale_running",
        "manual_disabled",
        "other_process",
        "newer_turn",
        "subagent",
        "ambiguous",
        "disabled",
    ] {
        let fixture = build_fixture("cross-client", true, false);
        let home = fixture.store.codex_home();
        let state = TestDb::open(&home.join("state_5.sqlite"));
        state.exec(&format!("CREATE TABLE threads(id,originator,archived,attached_thread_parent_id,agent_role,agent_nickname,thread_source,source);
         INSERT INTO threads VALUES('{ID}','orca_desktop',0,NULL,NULL,NULL,'user','vscode');"));
        let history = TestDb::open(&home.join("thread_history_1.sqlite"));
        history.exec(&format!(r#"CREATE TABLE thread_turns(thread_id,turn_id,started_at,completed_at,error_json,status,rollout_ordinal,root_turn_id);
         INSERT INTO thread_turns VALUES('{ID}','{TURN}',1735689900,1735689970,'{{"codexErrorInfo":"usageLimitExceeded"}}','failed',1,'{TURN}');"#));
        let logs = TestDb::open(&home.join("logs_2.sqlite"));
        logs.exec(&format!(r#"CREATE TABLE logs(thread_id,ts,target,feedback_log_body,process_uuid);
         INSERT INTO logs VALUES('{ID}',1735689920,'codex_core::session::turn','submission.id="{TURN}"','pid:26044:{ID}');"#));
        if matches!(case, "from_side" | "unrelated") {
            let parent = if case == "from_side" { ID } else { "" };
            let root = "cccccccc-1111-2222-3333-444444444444";
            state.exec(&format!("ALTER TABLE threads ADD COLUMN agent_path;
            INSERT INTO threads VALUES('{TURN}','desktop',0,'{parent}',NULL,NULL,'user','vscode',NULL);"));
            history.exec(&format!("UPDATE thread_turns SET root_turn_id='{root}';
            INSERT INTO thread_turns VALUES('{TURN}','{root}',1735689880,1735689890,NULL,'completed',1,'{root}');"));
        }
        if case.starts_with("side_") {
            state.exec(&format!(
                "ALTER TABLE threads ADD COLUMN agent_path;
            UPDATE threads SET attached_thread_parent_id='{TURN}';
            INSERT INTO threads VALUES('{TURN}','desktop',0,NULL,NULL,NULL,'user','vscode',NULL);"
            ));
            match case {
                "side_worker" => state.exec(&format!(
                    "UPDATE threads SET agent_path='/root/worker' WHERE id='{ID}'"
                )),
                "side_archived" => {
                    state.exec(&format!("UPDATE threads SET archived=1 WHERE id='{TURN}'"))
                }
                "side_orphan" => state.exec(&format!("DELETE FROM threads WHERE id='{TURN}'")),
                _ => (),
            }
        }
        match case{
         "side_running"|"running"|"relay_running"|"stale_running"|"manual_disabled"=>history.exec("UPDATE thread_turns SET status='inProgress',completed_at=NULL,error_json=NULL"),
         "subagent"=>state.exec("UPDATE threads SET agent_role='worker'"),
         "other_process"=>logs.exec("UPDATE logs SET process_uuid=replace(process_uuid,'26044','26045')"),
         "ambiguous"=>logs.exec("INSERT INTO logs SELECT thread_id,ts,target,feedback_log_body,replace(process_uuid,'26044','26045') FROM logs"),
         "newer_turn"=>history.exec(&format!("INSERT INTO thread_turns VALUES('{ID}','{ID}',1735689980,NULL,NULL,'inProgress',2,'{ID}')")),
         _=>()
      }
        let mut request = if matches!(case, "relay_running" | "side_running") {
            SwitchRequest::relay("b@example.com")
        } else {
            SwitchRequest::manual("b@example.com")
        };
        request.task_continuation = !matches!(case, "disabled" | "manual_disabled");
        let mut process = ScriptedProcess::new(true);
        process.busy = matches!(
            case,
            "side_running" | "running" | "relay_running" | "manual_disabled"
        );
        let clock = FakeClock::new(1_735_690_000);
        let result = AccountSwitch::new(&fixture.store, &process, &clock, &HookIo::new())
            .execute(&request)
            .unwrap();
        let store =
            ContinuationStore::open(fixture.store.data_dir(), clock.now_unix() as f64).unwrap();
        let row = store.data.get_path(&["work", ID]);
        if matches!(
            case,
            "desktop" | "running" | "relay_running" | "side_running" | "side_quota" | "from_side"
        ) {
            let row = row.expect("desktop turn was skipped");
            assert_eq!(
                row.str_at("failure_kind"),
                Some(if matches!(case, "desktop" | "side_quota" | "from_side") {
                    "usage_limit"
                } else {
                    "manual_restart"
                })
            );
            assert_eq!(row.str_at("turn_id"), Some(TURN));
            assert_eq!(row.str_at("route"), Some("desktop"));
            assert_eq!(row.str_at("state"), Some("queued"));
            assert_eq!(
                row.str_at("desktop_parent"),
                case.starts_with("side_").then_some(TURN)
            );
            assert!(store.data.get_path(&["work", TURN]).is_none());
            assert_eq!(row.str_at("desktop_switch"), result.operation_id.as_deref());
            assert!(!store.consumed(row));
        } else {
            assert!(row.is_none(), "{case}");
        }
    }
}

#[test]
fn resume_display_names_are_live_and_do_not_expose_prompts() {
    const ID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
    let fixture = build_fixture("display-name", true, false);
    let db = TestDb::open(&fixture.store.codex_home().join("state_5.sqlite"));
    db.exec(&format!("CREATE TABLE threads(id,name,title); INSERT INTO threads VALUES('{ID}', '任务甲','private prompt');"));
    let orca = FakeOrcaRead::new();
    orca.set_resume_details(Json::Array(vec![Json::object([(
        "items",
        Json::Array(vec![
            Json::object([
                ("thread_id", Json::from(ID)),
                ("route", Json::from("desktop")),
            ]),
            Json::object([
                ("thread_id", Json::from(ID)),
                ("route", Json::from("orca")),
                ("title", Json::from("Orca 任务")),
            ]),
        ]),
    )])]));
    let service = Service::with_ports(Ports {
        clock: Box::new(FakeClock::new(1_735_690_000)),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(orca),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    for name in ["任务甲", "改名后", ""] {
        db.exec(&format!("UPDATE threads SET name='{name}'"));
        let details = service.get_resume_details();
        let items = details.as_array().unwrap()[0]
            .get("items")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(items[0].str_at("title"), (!name.is_empty()).then_some(name));
        assert_eq!(items[1].str_at("title"), Some("Orca 任务"));
        assert!(!details.to_compact().unwrap().contains("private prompt"));
    }
}

#[test]
fn automatic_switch_still_respects_busy_desktop() {
    let fixture = build_fixture("busy-auto", true, false);
    let mut process = ScriptedProcess::new(true);
    process.busy = true;
    let clock = FakeClock::new(1_735_690_000);
    let request = SwitchRequest::auto(
        "a@example.com",
        "b@example.com",
        &fixture.source_sha,
        &fixture.target_file_sha,
        clock.now_unix() + 60,
    );
    let err = AccountSwitch::new(&fixture.store, &process, &clock, &HookIo::new())
        .execute(&request)
        .unwrap_err();
    assert_eq!(err.code, "desktop_busy");
    assert_eq!(process.inner().stop_calls(), 0);
    fixture.assert_original_intact();
}

#[test]
fn automatic_desktop_trigger_must_still_exist_before_stopping_writers() {
    let fixture = build_fixture("auto-stale-trigger", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_735_690_000);
    let mut request = SwitchRequest::auto_limit(
        "a@example.com",
        "b@example.com",
        &fixture.source_sha,
        &fixture.target_file_sha,
        clock.now_unix() + 60,
    );
    request.events = Some(vec![Json::object([
        ("desktop_proof", Json::from("submission_process_v1")),
        ("thread_id", Json::from("gone")),
        ("turn_id", Json::from("gone")),
    ])]);
    let err = AccountSwitch::new(&fixture.store, &process, &clock, &HookIo::new())
        .execute(&request)
        .unwrap_err();
    assert_eq!(err.code, "trigger_changed");
    assert_eq!(process.stop_calls(), 0);
    fixture.assert_original_intact();
}

#[test]
fn automatic_switch_refuses_a_cli_trigger_without_generation_proof() {
    let fixture = build_fixture("old-cli-generation", false, false);
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_735_690_000);
    let mut request = SwitchRequest::auto_limit(
        "a@example.com",
        "b@example.com",
        &fixture.source_sha,
        &fixture.target_file_sha,
        clock.now_unix() + 60,
    );
    request.events = Some(vec![Json::object([
        ("route", "cli".into()),
        ("cli_proof", "standalone_submission_v1".into()),
    ])]);
    request.task_continuation = false;
    let failure = AccountSwitch::new(&fixture.store, &process, &clock, &HookIo::new())
        .execute(&request)
        .unwrap_err();
    assert_eq!(failure.code, "trigger_changed");
    assert_eq!(process.stop_calls(), 0);
    assert_eq!(process.start_calls(), 0);
    fixture.assert_original_intact();
}
struct TestDb {
    module: *mut c_void,
    db: *mut c_void,
    exec_fn: TestExec,
    errmsg_fn: TestErrMsg,
    close_fn: TestClose,
}

impl TestDb {
    fn open(path: &Path) -> Self {
        let wide: Vec<u16> = "winsqlite3.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide is NUL-terminated and module is checked.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        assert!(!module.is_null(), "winsqlite3.dll is required for tests");
        let open_fn: TestOpen = load_symbol(module, "sqlite3_open_v2");
        let close_fn: TestClose = load_symbol(module, "sqlite3_close_v2");
        let exec_fn: TestExec = load_symbol(module, "sqlite3_exec");
        let errmsg_fn: TestErrMsg = load_symbol(module, "sqlite3_errmsg");
        let path_text = CString::new(path.to_string_lossy().as_bytes()).expect("path CString");
        let mut db = null_mut();
        // SAFETY: flags READWRITE|CREATE are for the test fixture only.
        let code = unsafe { open_fn(path_text.as_ptr(), &mut db, 2 | 4, std::ptr::null()) };
        assert_eq!(code, 0, "open test sqlite database");
        Self {
            module,
            db,
            exec_fn,
            errmsg_fn,
            close_fn,
        }
    }

    fn exec(&self, sql: &str) {
        let text = CString::new(sql).expect("SQL CString");
        // SAFETY: db is live and text is NUL-terminated.
        let code = unsafe { (self.exec_fn)(self.db, text.as_ptr(), None, null_mut(), null_mut()) };
        if code != 0 {
            // SAFETY: db is live and errmsg returns a NUL-terminated string.
            let pointer = unsafe { (self.errmsg_fn)(self.db) };
            let message = if pointer.is_null() {
                format!("SQLite error {code}")
            } else {
                // SAFETY: pointer is a valid NUL-terminated string.
                unsafe { CStr::from_ptr(pointer) }
                    .to_string_lossy()
                    .into_owned()
            };
            panic!("test SQL failed ({code}): {message}\nSQL: {sql}");
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: db belongs to this handle and is closed once.
            unsafe {
                (self.close_fn)(self.db);
            }
            self.db = null_mut();
        }
        // SAFETY: module was loaded by this handle and is freed once.
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn json_text(value: &Json) -> String {
    value.to_compact().expect("compact JSON")
}

fn write_profile_index(root: &Path, profile_id: &str) {
    let document = Json::object([("activeProfileId", Json::from(profile_id))]);
    fs::write(
        root.join("orca-profile-index.json"),
        json_text(&document).as_bytes(),
    )
    .expect("profile index");
}

fn write_profile(root: &Path, profile_id: &str) {
    let folder = root.join("profiles").join(profile_id);
    fs::create_dir_all(&folder).expect("profile dir");
    let path = folder.join("profile-state.db");
    let _ = fs::remove_file(&path);
    let db = TestDb::open(&path);
    db.exec("CREATE TABLE profile_state_documents(domain TEXT, payload TEXT);");
    for (domain, payload) in [
        ("settings", "{}"),
        ("bots", "[]"),
        ("folderWorkspaces", "[]"),
        ("worktreeMeta", "{}"),
    ] {
        db.exec(&format!(
            "INSERT INTO profile_state_documents VALUES ({}, {});",
            sql_text(domain),
            sql_text(payload)
        ));
    }
}

fn write_orchestration(root: &Path, session_id: &str, status: &str, completed_at: Option<i64>) {
    let path = root.join("orchestration.db");
    let _ = fs::remove_file(&path);
    let db = TestDb::open(&path);
    let completed = completed_at
        .map(|value| value.to_string())
        .unwrap_or_else(|| "NULL".to_owned());
    db.exec(&format!(
        "CREATE TABLE dispatch_contexts(assignee_orca_session_id TEXT, status TEXT, completed_at);\
         CREATE TABLE bot_conversation_acts_for(session_id TEXT);\
         INSERT INTO dispatch_contexts VALUES ({}, {}, {});",
        sql_text(session_id),
        sql_text(status),
        completed
    ));
}

const FULL_DOMAIN_SCHEMA: &str = "\
CREATE TABLE agent_session_records(session_id TEXT, record_json TEXT);\
CREATE TABLE agent_session_tabs(session_id TEXT);\
CREATE TABLE agent_session_background(session_id TEXT);\
CREATE TABLE journal_chat_state(\
  session_id TEXT, epoch TEXT, queue_manual_stop_json TEXT, queue_latest_stop_json TEXT);\
CREATE TABLE journal_items(\
  session_id TEXT, epoch TEXT, item_id TEXT, kind TEXT, ordinal INTEGER,\
  provider_turn_id TEXT, owner_fence INTEGER, root INTEGER, hidden INTEGER,\
  lifecycle_state TEXT, message_role TEXT, live_work INTEGER, unverified_end INTEGER,\
  payload_json TEXT);\
CREATE TABLE journal_submission_attempts(\
  session_id TEXT, epoch TEXT, item_id TEXT, message_id TEXT, ordinal INTEGER,\
  current INTEGER, dispatch_state TEXT, dispatch_fence INTEGER, codex_thread_id TEXT,\
  codex_turn_id TEXT, accepted_sequence INTEGER);\
CREATE TABLE journal_queue_cards(session_id TEXT, epoch TEXT, state TEXT, message_id TEXT);\
CREATE TABLE agent_session_command_receipts(\
  session_id TEXT, operation_id TEXT, caller_key TEXT, status TEXT);\
CREATE TABLE journal_connector_replies(session_id TEXT, sent_at INTEGER);\
ALTER TABLE journal_items ADD COLUMN sequence INTEGER;\
ALTER TABLE journal_items ADD COLUMN signed_out INTEGER DEFAULT 0;\
ALTER TABLE journal_submission_attempts ADD COLUMN attempt_sequence INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN attempt_index INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN submitted_at INTEGER;\
ALTER TABLE journal_submission_attempts ADD COLUMN steer_turn_item_id TEXT;\
ALTER TABLE journal_submission_attempts ADD COLUMN signed_out INTEGER DEFAULT 0;\
ALTER TABLE journal_submission_attempts ADD COLUMN payload_json TEXT;\
ALTER TABLE journal_queue_cards ADD COLUMN revision INTEGER;\
ALTER TABLE journal_queue_cards ADD COLUMN payload_json TEXT;\
ALTER TABLE agent_session_command_receipts ADD COLUMN method TEXT;\
ALTER TABLE agent_session_command_receipts ADD COLUMN accepted_at INTEGER;\
CREATE TABLE journal_ended_turn_counts(session_id TEXT, epoch TEXT, count INTEGER);\
";

fn create_domain(path: &Path) -> TestDb {
    let _ = fs::remove_file(path);
    let db = TestDb::open(path);
    db.exec(FULL_DOMAIN_SCHEMA);
    db
}

fn session_record(session_id: &str, thread_id: &str, fence: i64, codex_home: &Path) -> String {
    let home = codex_home.to_string_lossy().to_string();
    let record = Json::object([
        ("sessionId", Json::from(session_id)),
        ("provider", Json::from("codex")),
        (
            "location",
            Json::object([("executionHostId", Json::from("local"))]),
        ),
        (
            "providerHandleChain",
            Json::Array(vec![Json::object([(
                "handle",
                Json::object([("threadId", Json::from(thread_id))]),
            )])]),
        ),
        (
            "accountHome",
            Json::object([
                ("variable", Json::from("CODEX_HOME")),
                ("path", Json::from(home.clone())),
            ]),
        ),
        (
            "launchedAccount",
            Json::object([
                ("route", Json::from("system")),
                ("fence", Json::Int(fence)),
                (
                    "accountHome",
                    Json::object([
                        ("variable", Json::from("CODEX_HOME")),
                        ("path", Json::from(home)),
                    ]),
                ),
            ]),
        ),
        (
            "lease",
            Json::object([
                ("runtimeKind", Json::from("native")),
                ("unreconciled", Json::Bool(false)),
                ("claimStatus", Json::from("live")),
                ("runtimeFence", Json::Int(fence)),
                (
                    "ownerProcess",
                    Json::object([
                        ("hostId", Json::from("local")),
                        ("processStartTimeMs", Json::Int(1_700_000_000_000)),
                    ]),
                ),
            ]),
        ),
    ]);
    json_text(&record)
}

fn insert_initial_domain(
    db: &TestDb,
    session_id: &str,
    epoch: &str,
    thread_id: &str,
    turn_id: &str,
    fence: i64,
    codex_home: &Path,
) {
    let record = session_record(session_id, thread_id, fence, codex_home);
    db.exec(&format!(
        "INSERT INTO agent_session_records VALUES ({}, {});\
         INSERT INTO agent_session_tabs VALUES ({});\
         INSERT INTO journal_chat_state VALUES ({}, {}, NULL, NULL);\
         INSERT INTO journal_submission_attempts(\
           session_id, epoch, item_id, message_id, ordinal, current, dispatch_state, dispatch_fence,\
           codex_thread_id, codex_turn_id, accepted_sequence, attempt_sequence, attempt_index,\
           submitted_at, steer_turn_item_id, signed_out, payload_json\
         ) VALUES ({}, {}, 'user1', 'orig', 1, 1, 'accepted', {fence}, {}, {}, 7, 1, 1,\
           1700000000000, NULL, 0, '{{}}');",
        sql_text(session_id),
        sql_text(&record),
        sql_text(session_id),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(session_id),
        sql_text(epoch),
        sql_text(thread_id),
        sql_text(turn_id),
    ));
}

fn insert_attempt(
    db: &TestDb,
    session_id: &str,
    epoch: &str,
    thread_id: &str,
    turn_id: &str,
    message_id: &str,
    fence: i64,
) {
    db.exec(&format!(
        "INSERT INTO journal_submission_attempts(\
           session_id, epoch, item_id, message_id, ordinal, current, dispatch_state, dispatch_fence,\
           codex_thread_id, codex_turn_id, accepted_sequence, attempt_sequence, attempt_index,\
           submitted_at, steer_turn_item_id, signed_out, payload_json\
         ) VALUES ({}, {}, 'user2', {}, 2, 1, 'accepted', {fence}, {}, {}, 8, 2, 1,\
           1700000001000, NULL, 0, '{{}}');",
        sql_text(session_id),
        sql_text(epoch),
        sql_text(message_id),
        sql_text(thread_id),
        sql_text(turn_id),
    ));
}

fn insert_card(
    db: &TestDb,
    session_id: &str,
    epoch: &str,
    message_id: &str,
    state: &str,
    payload: &str,
) {
    db.exec(&format!(
        "INSERT INTO journal_queue_cards(session_id, epoch, state, message_id, revision, payload_json)\
         VALUES ({}, {}, {}, {}, 1, {});",
        sql_text(session_id),
        sql_text(epoch),
        sql_text(state),
        sql_text(message_id),
        sql_text(payload),
    ));
}

fn resume_row(
    thread_id: &str,
    turn_id: &str,
    revision: &str,
    state: &str,
    target_auth_sha: &str,
) -> Json {
    Json::object([
        ("thread_id", Json::from(thread_id)),
        ("turn_id", Json::from(turn_id)),
        ("revision", Json::from(revision)),
        ("state", Json::from(state)),
        ("failure_kind", Json::from("interrupted")),
        ("route", Json::from("orca")),
        ("origin", Json::from("a@example.com")),
        ("target", Json::from("b@example.com")),
        ("target_auth_sha", Json::from(target_auth_sha)),
        ("orca_role", Json::from("ordinary_chat")),
        ("source", Json::from("manual")),
        ("updated_at", Json::Float(1_700_000_000.0)),
        ("note", Json::from("waiting")),
    ])
}

fn write_work_row(dir: &Path, row: Json) {
    let now = 1_700_000_000.0;
    let mut store = ContinuationStore::open(dir, now).expect("continuation store");
    store
        .transaction(now, |store| -> Result<(), ContinuationError> {
            let mut work = Json::Object(Vec::new());
            work.set(row.str_at("thread_id").unwrap_or("missing"), row.clone());
            store.data.set("work", work);
            Ok(())
        })
        .expect("write work row");
}

fn replace_work_row(store: &mut ContinuationStore, thread_id: &str, row: Json) {
    if let Some(entries) = store.data.get_mut("work").and_then(Json::as_object_mut) {
        if let Some((_, slot)) = entries.iter_mut().find(|(key, _)| key == thread_id) {
            *slot = row;
        } else {
            entries.push((thread_id.to_owned(), row));
        }
    }
}

fn read_work_row(dir: &Path, thread_id: &str) -> Json {
    let now = 1_700_000_000.0;
    let store = ContinuationStore::open(dir, now).expect("continuation store");
    store
        .work_rows()
        .into_iter()
        .find(|row| row.str_at("thread_id") == Some(thread_id))
        .expect("row")
}

#[test]
fn shell_actions_use_only_injected_process() {
    let process = FakeProcess::new(false);
    let mut service = Service::with_ports(Ports {
        process: Box::new(process.clone()),
        ..Ports::headless()
    });
    for method in ["open_github", "launch_chatgpt"] {
        assert_eq!(
            service.dispatch(method, &[]).unwrap().bool_at("ok"),
            Some(true)
        );
    }
    assert_eq!(process.start_calls(), 1);
    process.push_start_result(false);
    assert_eq!(
        service
            .dispatch("launch_chatgpt", &[])
            .unwrap()
            .bool_at("ok"),
        Some(false)
    );
    let valid = "中文🟢".repeat(2000);
    assert_eq!(
        service
            .dispatch("copy_text", &[Json::from(&valid)])
            .unwrap()
            .bool_at("ok"),
        Some(true)
    );
    for bad in ["", "abc\0def"] {
        assert_eq!(
            service
                .dispatch("copy_text", &[Json::from(bad)])
                .unwrap()
                .bool_at("ok"),
            Some(false)
        );
    }
    assert_eq!(
        service.dispatch("read_account_clipboard", &[]).unwrap(),
        Json::from(valid)
    );
    process.copy_text(&"x".repeat(8193)).unwrap();
    assert_eq!(
        service.dispatch("read_account_clipboard", &[]).unwrap(),
        Json::from("")
    );
}

struct ResumeFixture {
    orca_root: PathBuf,
    codex_home: PathBuf,
    continuation_dir: PathBuf,
    session_id: String,
    epoch: String,
    thread_id: String,
    target_auth_sha: String,
    db: TestDb,
    // Fields drop in declaration order. Close SQLite before removing its
    // directory, otherwise Windows leaves the entire synthetic profile behind.
    _dir: TestDir,
}

impl ResumeFixture {
    fn new(name: &str, managed: bool) -> Self {
        let dir = TestDir::new(name);
        let orca_root = dir.path().join("orca");
        let codex_home = dir.path().join("codex");
        let continuation_dir = dir.path().join("data");
        fs::create_dir_all(&orca_root).expect("orca root");
        fs::create_dir_all(&codex_home).expect("codex home");
        fs::create_dir_all(&continuation_dir).expect("continuation dir");
        write_profile_index(&orca_root, "alpha");
        write_profile(&orca_root, "alpha");
        let session_id = "orca-session-1".to_owned();
        let epoch = "epoch-1".to_owned();
        let thread_id = "01234567-89ab-cdef-0123-456789abcdef".to_owned();
        let turn_id = "fedcba98-7654-3210-fedc-ba9876543210".to_owned();
        if managed {
            write_orchestration(&orca_root, &session_id, "pending", None);
        } else {
            write_orchestration(
                &orca_root,
                "another-session",
                "completed",
                Some(1_700_000_000),
            );
        }
        let db = create_domain(&orca_root.join("agent-session-domain.db"));
        insert_initial_domain(
            &db,
            &session_id,
            &epoch,
            &thread_id,
            &turn_id,
            10,
            &codex_home,
        );
        let target_raw = make_auth(
            "b@example.com",
            "ws-target",
            "sub-target",
            "user-target",
            "token-target",
        );
        fs::write(codex_home.join("auth.json"), &target_raw).expect("live auth");
        let target_auth_sha = digest_hex(&target_raw);
        let row = resume_row(&thread_id, &turn_id, "rev-1", "queued", &target_auth_sha);
        write_work_row(&continuation_dir, row);
        Self {
            _dir: dir,
            orca_root,
            codex_home,
            continuation_dir,
            session_id,
            epoch,
            thread_id,
            target_auth_sha,
            db,
        }
    }

    fn reader(&self) -> OrcaRead {
        OrcaRead::with_paths(&self.orca_root, &self.continuation_dir)
    }
}

#[derive(Clone)]
struct FakeCli {
    calls: Rc<RefCell<Vec<Vec<String>>>>,
    send_script: Rc<RefCell<VecDeque<Result<Json, CliFailure>>>>,
    account_list_count: Rc<RefCell<usize>>,
    system_workspace: Rc<RefCell<String>>,
    account_list_hook: AccountListHook,
    session_id: String,
    epoch: String,
    wait_turn: Rc<RefCell<Option<(&'static str, &'static str)>>>,
}

impl FakeCli {
    fn new(session_id: &str, epoch: &str) -> Self {
        Self {
            calls: Rc::new(RefCell::new(Vec::new())),
            send_script: Rc::new(RefCell::new(VecDeque::new())),
            account_list_count: Rc::new(RefCell::new(0)),
            system_workspace: Rc::new(RefCell::new("ws-target".to_owned())),
            account_list_hook: Rc::new(RefCell::new(None)),
            session_id: session_id.to_owned(),
            epoch: epoch.to_owned(),
            wait_turn: Rc::new(RefCell::new(None)),
        }
    }

    fn on_account_list_call(&self, index: usize, hook: impl Fn() + 'static) {
        *self.account_list_hook.borrow_mut() = Some((index, Box::new(hook)));
    }

    fn push_send(&self, result: Result<Json, CliFailure>) {
        self.send_script.borrow_mut().push_back(result);
    }

    fn send_calls(&self) -> Vec<Vec<String>> {
        self.calls
            .borrow()
            .iter()
            .filter(|args| {
                args.first().map(String::as_str) == Some("agent")
                    && args.get(1).map(String::as_str) == Some("send")
            })
            .cloned()
            .collect()
    }

    fn place(&self) -> Json {
        Json::object([
            ("orcaSessionId", Json::from(&self.session_id)),
            ("hostId", Json::from("local")),
            ("kind", Json::from("chat")),
            ("agent", Json::from("codex")),
            ("state", Json::from("done")),
            ("paneKey", Json::from("pane-1")),
        ])
    }

    fn success_envelope(result: Json) -> Json {
        Json::object([("ok", Json::Bool(true)), ("result", result)])
    }

    fn receipt_reply(&self, operation: &str, request: &str, delivery: &str) -> Json {
        Self::success_envelope(Json::object([
            ("status", Json::from("accepted")),
            (
                "receipt",
                Json::object([
                    ("kind", Json::from("chat")),
                    ("orcaSessionId", Json::from(&self.session_id)),
                    (
                        "chat",
                        Json::object([
                            ("sessionId", Json::from(&self.session_id)),
                            ("epoch", Json::from(&self.epoch)),
                            ("operationId", Json::from(operation)),
                        ]),
                    ),
                    ("requestId", Json::from(request)),
                    ("delivery", Json::from(delivery)),
                ]),
            ),
        ]))
    }
}

impl OrcaCliRunner for FakeCli {
    fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
        let owned: Vec<String> = args.iter().map(|value| (*value).to_owned()).collect();
        self.calls.borrow_mut().push(owned.clone());
        if args == ["agent-context"] {
            let command = |name: &str, flags: &[&str], positional: &[&str]| {
                Json::object([
                    ("command", Json::from(name)),
                    (
                        "flags",
                        Json::Array(flags.iter().map(|value| Json::from(*value)).collect()),
                    ),
                    (
                        "positionalArgs",
                        Json::Array(positional.iter().map(|value| Json::from(*value)).collect()),
                    ),
                ])
            };
            return Ok(Self::success_envelope(Json::object([(
                "commands",
                Json::Array(vec![
                    command("account list", &["agent", "json"], &[]),
                    command("agent list", &["json"], &[]),
                    command("agent show", &["json"], &["id"]),
                    command("agent send", &["retry-request", "json"], &["id", "text"]),
                    command("agent wait", &["timeout", "json"], &["request-id"]),
                ]),
            )])));
        }
        if args.starts_with(&["agent", "wait"]) {
            let mut reply = Json::object([
                ("requestId", args[2].into()),
                ("orcaSessionId", Json::from(&self.session_id)),
                ("status", "timed_out".into()),
            ]);
            if let Some((turn, outcome)) = *self.wait_turn.borrow() {
                reply.set("status", "done".into());
                reply.set("turn", turn.into());
                reply.set("outcome", outcome.into());
            }
            return Ok(Self::success_envelope(reply));
        }
        if args == ["account", "list", "--agent", "codex"] {
            let call_index = {
                let mut count = self.account_list_count.borrow_mut();
                *count += 1;
                *count
            };
            let should_run = matches!(
                self.account_list_hook.borrow().as_ref(),
                Some((index, _)) if *index == call_index
            );
            if should_run {
                let hook = self.account_list_hook.borrow_mut().take();
                if let Some((_, hook)) = hook {
                    hook();
                }
            }
            return Ok(Self::success_envelope(Json::object([
                (
                    "accounts",
                    Json::Array(vec![Json::object([
                        ("id", Json::from("acct-1")),
                        ("email", Json::from("b@example.com")),
                        ("workspaceAccountId", Json::from("ws-target")),
                        ("managedHomeRuntime", Json::from("host")),
                    ])]),
                ),
                (
                    "systemDefault",
                    Json::object([
                        ("hasAuth", Json::Bool(true)),
                        ("email", Json::from("b@example.com")),
                        (
                            "providerAccountId",
                            Json::from(self.system_workspace.borrow().clone()),
                        ),
                    ]),
                ),
                (
                    "activeAccountIdsByRuntime",
                    Json::object([("host", Json::Null)]),
                ),
            ])));
        }
        if args == ["agent", "list"] {
            return Ok(Self::success_envelope(Json::object([
                ("truncated", Json::Bool(false)),
                ("agents", Json::Array(vec![self.place()])),
            ])));
        }
        if args.len() == 3
            && args[0] == "agent"
            && args[1] == "show"
            && args[2] == format!("orca_session_id:{}", self.session_id)
        {
            return Ok(Self::success_envelope(Json::object([
                ("orcaSessionId", Json::from(&self.session_id)),
                ("kind", Json::from("chat")),
                ("places", Json::Array(vec![self.place()])),
            ])));
        }
        if args.first() == Some(&"agent") && args.get(1) == Some(&"send") {
            if let Some(scripted) = self.send_script.borrow_mut().pop_front() {
                return scripted;
            }
            return Ok(self.receipt_reply("op-default", "req-default", "admitted_submitted"));
        }
        Err(CliFailure {
            kind: CliFailureKind::Failed,
            message: "unexpected command".to_owned(),
            reply: Json::Object(Vec::new()),
            timed_out: false,
            request_id: None,
        })
    }
}

#[test]
fn terminated_structworker_is_skipped_before_orca_cli_can_send() {
    let fixture = ResumeFixture::new("terminated-structworker", false);
    write_orchestration(
        &fixture.orca_root,
        &fixture.session_id,
        "stopped",
        Some(1_700_000_000),
    );
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .unwrap();
    assert_eq!(outcome.reason.as_deref(), Some("orca_dispatch_ended"));
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("skipped"));
    assert!(cli.calls.borrow().is_empty());
}

#[test]
fn orca_placement_distinguishes_zero_from_duplicate_live_candidates() {
    struct Places<'a>(&'a FakeCli, usize, usize);
    impl OrcaCliRunner for Places<'_> {
        fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
            let mut reply = self.0.run(args)?;
            let result = reply.get_mut("result").unwrap();
            if args.starts_with(&["agent", "list"]) {
                result.set("agents", Json::Array(vec![self.0.place(); self.1]));
            }
            if args.starts_with(&["agent", "show"]) {
                result.set("places", Json::Array(vec![self.0.place(); self.2]));
            }
            Ok(reply)
        }
    }
    let fixture = ResumeFixture::new("orca-placement-count", false);
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let binding = fixture
        .reader()
        .submission_binding(
            &fixture.thread_id,
            row.str_at("turn_id").unwrap(),
            None,
            Some(&fixture.codex_home),
        )
        .unwrap();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    for (list, show, expected) in [
        (0, 1, "orca_no_active_place"),
        (1, 0, "orca_no_active_place"),
        (2, 1, "orca_ambiguous_place"),
        (1, 2, "orca_ambiguous_place"),
    ] {
        let runner = Places(&cli, list, show);
        let error = nx_desktop::resume_dispatch::verify_placement(&runner, &binding).unwrap_err();
        assert_eq!(error.code, expected);
    }
}

#[test]
fn cli_plan_strips_orca_environment_and_never_uses_shell() {
    let plan = plan_cli_command(
        Path::new(r"C:\fake\orca.exe"),
        &["agent", "list"],
        CLI_TIMEOUT_MS,
        vec![
            (
                OsString::from("ORCA_ENVIRONMENT"),
                OsString::from("production"),
            ),
            (
                OsString::from("ORCA_PAIRING_CODE"),
                OsString::from("secret-code"),
            ),
            (
                OsString::from("PATH"),
                OsString::from(r"C:\Windows\System32"),
            ),
        ],
    );
    assert!(!plan.use_shell);
    assert_eq!(plan.timeout_ms, 8_000);
    assert_eq!(plan.args, vec!["agent", "list", "--json"]);
    assert_eq!(plan.env.len(), 1);
    assert_eq!(plan.env[0].0, OsString::from("PATH"));
    let send = plan_cli_command(
        Path::new(r"C:\fake\orca.exe"),
        &[
            "agent",
            "send",
            "orca_session_id:orca-session-1",
            "continue",
            "--retry-request",
            "req-1",
        ],
        CLI_TIMEOUT_MS,
        vec![(OsString::from("ORCA_PAIRING_CODE"), OsString::from("x"))],
    );
    assert!(!send.use_shell);
    assert_eq!(send.args.last().map(String::as_str), Some("--json"));
    assert!(send.env.iter().all(|(key, _)| {
        let name = key.to_string_lossy();
        !name.eq_ignore_ascii_case("ORCA_ENVIRONMENT")
            && !name.eq_ignore_ascii_case("ORCA_PAIRING_CODE")
    }));
}

#[test]
fn resume_dispatch_unknown_admission_tracks_request_id_without_duplicate_resend() {
    let fixture = ResumeFixture::new("resume-unknown", false);
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    let error_reply = Json::object([
        ("ok", Json::Bool(false)),
        (
            "error",
            Json::object([
                ("code", Json::from("operation_unknown")),
                (
                    "data",
                    Json::object([("orchestrationRequestId", Json::from("req-orig-123"))]),
                ),
            ]),
        ),
    ]);
    cli.push_send(Ok(error_reply));
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let options = ResumeDispatchOptions::default();
    let outcome = dispatcher
        .dispatch(&row, "continue", &options)
        .expect("dispatch unknown");
    assert_eq!(
        outcome.status,
        DispatchStatus::UnknownAdmission {
            request_id: "req-orig-123".to_owned()
        }
    );
    assert_eq!(outcome.request_id.as_deref(), Some("req-orig-123"));
    assert_eq!(cli.send_calls().len(), 1);
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("failed"));
    assert_eq!(stored.str_at("request_id"), Some("req-orig-123"));
    assert_eq!(stored.bool_at("unresolved"), Some(true));
    assert!(stored.get("claim").is_some_and(Json::truthy));
    assert_ne!(stored.str_at("state"), Some("done"));

    // A restarted dispatcher only tracks the original request id and issues no
    // second send.
    let reader = fixture.reader();
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let second = dispatcher
        .dispatch(&stored, "continue", &options)
        .expect("dispatch tracked unknown");
    assert_eq!(
        second.status,
        DispatchStatus::UnknownAdmission {
            request_id: "req-orig-123".to_owned()
        }
    );
    assert_eq!(cli.send_calls().len(), 1, "duplicate resend was created");
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("request_id"), Some("req-orig-123"));
    assert_ne!(stored.str_at("state"), Some("done"));
    assert!(continuation_switches_dir(&fixture.continuation_dir).is_empty());
}

fn continuation_switches_dir(dir: &Path) -> Vec<Json> {
    let path = dir.join("continuation.json");
    let Ok(raw) = fs::read(path) else {
        return Vec::new();
    };
    let document = Json::parse_bytes(&raw).expect("continuation json");
    document
        .get("switches")
        .and_then(Json::as_array)
        .map(<[Json]>::to_vec)
        .unwrap_or_default()
}

#[test]
fn resume_dispatch_delegated_and_queue_receipt_never_mark_done() {
    // Delegated managed worker: no send, state delegated, never done.
    let fixture = ResumeFixture::new("resume-delegated", true);
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("delegated dispatch");
    assert_eq!(outcome.status, DispatchStatus::Delegated);
    assert!(cli.send_calls().is_empty());
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("delegated"));
    assert_eq!(stored.str_at("reason"), Some("owned_by_orca_native"));
    assert_ne!(stored.str_at("state"), Some("done"));

    // Queue receipt: row becomes sent, never done even if a delivered receipt
    // was admitted to the queue.
    let fixture = ResumeFixture::new("resume-queued", false);
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    cli.push_send(Ok(cli.receipt_reply(
        "op-queued",
        "req-queued",
        "admitted_queued",
    )));
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("queued dispatch");
    assert_eq!(outcome.status, DispatchStatus::Sent { queued: true });
    assert_eq!(cli.send_calls().len(), 1);
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("sent"));
    assert_eq!(stored.str_at("request_id"), Some("req-queued"));
    assert!(stored.get("linked").is_none());
    assert_ne!(stored.str_at("state"), Some("done"));
    assert!(continuation_switches_dir(&fixture.continuation_dir).is_empty());
}

#[test]
fn resume_dispatch_verifies_new_turn_owner_fence_and_rejects_revocation_or_regression() {
    // Confirmed consumption evidence + new turn + owner fence marks done.
    let fixture = ResumeFixture::new("resume-done", false);
    let new_turn = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    insert_attempt(
        &fixture.db,
        &fixture.session_id,
        &fixture.epoch,
        &fixture.thread_id,
        new_turn,
        "op-1",
        20,
    );
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    cli.push_send(Ok(cli.receipt_reply(
        "op-1",
        "req-op-1",
        "admitted_submitted",
    )));
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("submitted dispatch");
    assert_eq!(
        outcome.status,
        DispatchStatus::Done {
            linked_turn: new_turn.to_owned()
        }
    );
    assert_eq!(outcome.linked_turn.as_deref(), Some(new_turn));
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("done"));
    assert_eq!(stored.str_at("linked"), Some(new_turn));
    assert_eq!(cli.send_calls().len(), 1);
    let send_args = &cli.send_calls()[0];
    assert_eq!(send_args[0], "agent");
    assert_eq!(send_args[1], "send");
    assert_eq!(
        send_args[2],
        format!("orca_session_id:{}", fixture.session_id)
    );

    // Withdrawn receipt revokes the continuation and never marks done.
    let fixture = ResumeFixture::new("resume-withdrawn", false);
    insert_card(
        &fixture.db,
        &fixture.session_id,
        &fixture.epoch,
        "op-withdrawn",
        "withdrawn",
        "{}",
    );
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    cli.push_send(Ok(cli.receipt_reply(
        "op-withdrawn",
        "req-withdrawn",
        "admitted_submitted",
    )));
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("withdrawn dispatch");
    assert_eq!(
        outcome.status,
        DispatchStatus::Failed {
            reason: "orca_cancelled".to_owned()
        }
    );
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("failed"));
    assert_ne!(stored.str_at("state"), Some("done"));

    // Regressed owner fence (< previous runtime fence) fails closed.
    let fixture = ResumeFixture::new("resume-regressed", false);
    let regressed_turn = "99999999-8888-7777-6666-555555555555";
    insert_attempt(
        &fixture.db,
        &fixture.session_id,
        &fixture.epoch,
        &fixture.thread_id,
        regressed_turn,
        "op-regressed",
        5,
    );
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    cli.push_send(Ok(cli.receipt_reply(
        "op-regressed",
        "req-regressed",
        "admitted_submitted",
    )));
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let outcome = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("regressed dispatch");
    assert!(matches!(outcome.status, DispatchStatus::Failed { .. }));
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("state"), Some("failed"));
    assert_ne!(stored.str_at("state"), Some("done"));
}

#[test]
fn service_resume_controls_respect_seen_history_confirmation_and_open_only() {
    let fixture = ResumeFixture::new("service-resume-controls", false);
    let reader = fixture.reader();
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process.clone()),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(reader),
        ui: Box::new(FakeUi::new()),
    });
    // Add an unresolved row and an ended history row to the store.
    let unresolved_rev = "unresolved-rev";
    let unresolved_thread = "11111111-2222-3333-4444-555555555555";
    let ended_thread = "66666666-7777-8888-9999-aaaaaaaaaaaa";
    let cli_row = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    let now = 1_700_000_000.0;
    let mut store =
        ContinuationStore::open(&fixture.continuation_dir, now).expect("continuation store");
    store
        .transaction(now, |store| -> Result<(), ContinuationError> {
            let mut work = store
                .data
                .get("work")
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            let mut unresolved = resume_row(
                unresolved_thread,
                "aaaaaaaa-0000-0000-0000-000000000001",
                unresolved_rev,
                "queued",
                &fixture.target_auth_sha,
            );
            unresolved.set("operation_id", Json::from("op-unresolved"));
            work.set(unresolved_thread, unresolved);
            let mut ended = resume_row(
                ended_thread,
                "aaaaaaaa-0000-0000-0000-000000000002",
                "ended-rev",
                "done",
                &fixture.target_auth_sha,
            );
            ended.set("operation_id", Json::from("op-ended"));
            work.set(ended_thread, ended);
            let mut cli_open = resume_row(
                cli_row,
                "aaaaaaaa-0000-0000-0000-000000000003",
                "cli-rev",
                "failed",
                &fixture.target_auth_sha,
            );
            cli_open.set("route", Json::from("cli"));
            cli_open.set("operation_id", Json::from("op-cli"));
            work.set(cli_row, cli_open);
            store.data.set("work", work);
            store.data.set(
                "history",
                Json::Array(vec![Json::object([
                    ("id", Json::from("op-ended")),
                    ("items", Json::Array(Vec::new())),
                ])]),
            );
            Ok(())
        })
        .expect("seed rows");
    let mut store =
        ContinuationStore::open(&fixture.continuation_dir, now).expect("continuation store");
    store
        .transaction(now, |store| -> Result<(), ContinuationError> {
            let mut live = store
                .work_rows()
                .into_iter()
                .find(|row| row.str_at("thread_id") == Some(unresolved_thread))
                .expect("unresolved row");
            if store.append(&mut live, AppendMode::Claim, now)? {
                live.set("state", Json::from("blocked"));
                live.set("unresolved", Json::Bool(true));
                live.set("note", Json::from("send pending"));
                replace_work_row(store, unresolved_thread, live);
            }
            Ok(())
        })
        .expect("claim unresolved row");

    // Without confirmation an unresolved row is not acknowledged.
    let without_confirm = service.retry_resume_task_method(&[
        Json::from(unresolved_rev),
        Json::from(unresolved_thread),
        Json::Bool(false),
    ]);
    assert_eq!(without_confirm.bool_at("ok"), Some(false));
    let row = read_work_row(&fixture.continuation_dir, unresolved_thread);
    assert_eq!(row.bool_at("unresolved"), Some(true));

    // Explicit confirmation acknowledges the unresolved row through the ledger.
    let confirmed = service.retry_resume_task_method(&[
        Json::from(unresolved_rev),
        Json::from(unresolved_thread),
        Json::Bool(true),
    ]);
    assert_eq!(confirmed.bool_at("ok"), Some(true));
    let row = read_work_row(&fixture.continuation_dir, unresolved_thread);
    assert_eq!(row.bool_at("unresolved"), Some(false));
    assert_eq!(row.bool_at("manual"), Some(true));
    assert_eq!(row.str_at("state"), Some("blocked"));

    // mark_resume_seen marks operation matches.
    let seen = service.mark_resume_seen_method(&[Json::from("op-unresolved")]);
    assert_eq!(seen.bool_at("ok"), Some(true));
    let row = read_work_row(&fixture.continuation_dir, unresolved_thread);
    assert_eq!(row.bool_at("seen"), Some(true));

    // open_resume_task locates a non-Orca task and never launches a client.
    let opened = service.open_resume_task_method(&[Json::from(cli_row)]);
    assert_eq!(opened.bool_at("ok"), Some(true));
    assert_eq!(process.opened_tasks(), vec![cli_row.to_owned()]);
    let orca_opened = service.open_resume_task_method(&[Json::from(fixture.thread_id.clone())]);
    assert_eq!(orca_opened.bool_at("ok"), Some(false));
    assert!(orca_opened
        .str_at("error")
        .is_some_and(|message| message.contains("Orca")));
    assert_eq!(process.opened_tasks().len(), 1);
    let invalid = service.open_resume_task_method(&[Json::from("not-a-thread")]);
    assert_eq!(invalid.bool_at("ok"), Some(false));

    // clear_resume_history drops history and hides ended rows, preserving active.
    let queued_thread = "cccccccc-dddd-eeee-ffff-000000000000";
    let mut store =
        ContinuationStore::open(&fixture.continuation_dir, now).expect("continuation store");
    store
        .transaction(now, |store| -> Result<(), ContinuationError> {
            let mut work = store
                .data
                .get("work")
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            let queued = resume_row(
                queued_thread,
                "aaaaaaaa-0000-0000-0000-000000000004",
                "queued-rev",
                "queued",
                &fixture.target_auth_sha,
            );
            work.set(queued_thread, queued);
            store.data.set("work", work);
            Ok(())
        })
        .expect("queued row");
    let cleared = service.clear_resume_history_method();
    assert_eq!(cleared.bool_at("ok"), Some(true));
    let document =
        Json::parse_bytes(&fs::read(fixture.continuation_dir.join("continuation.json")).unwrap())
            .expect("continuation json");
    assert_eq!(
        document
            .get("history")
            .and_then(Json::as_array)
            .map(<[Json]>::len),
        Some(0)
    );
    assert_eq!(
        read_work_row(&fixture.continuation_dir, ended_thread).bool_at("hidden"),
        Some(true)
    );
    assert_ne!(
        read_work_row(&fixture.continuation_dir, queued_thread).bool_at("hidden"),
        Some(true)
    );
}

#[test]
fn journal_commit_pending_failure_rolls_back_and_emits_no_switch_fact() {
    let fixture = build_fixture("journal-committed-failure", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    io.fail_journal_stage("commit_pending");
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("committed journal write must fail the switch");
    assert_eq!(error.code, "journal_failed");
    assert!(error.rollback_complete);
    assert!(!error.recovery_needed);
    assert_eq!(error.rollback_order, vec!["workspace", "live", "desktop"]);
    fixture.assert_original_intact();
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
    assert_eq!(
        process.desktop_processes().unwrap().len(),
        1,
        "desktop state not restored after journal failure"
    );
    assert!(
        continuation_switches(&fixture.store).is_empty(),
        "phantom SwitchFact was emitted"
    );
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("rolled_back"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(false));
}

#[test]
fn mutation_during_stop_is_rejected_for_manual_relay_and_park() {
    let mutated = make_auth(
        "a@example.com",
        "ws-source",
        "sub-source",
        "user-source",
        "token-mutated-during-stop",
    );
    let cases = [
        ("manual", SwitchRequest::manual("b@example.com")),
        ("relay", SwitchRequest::relay("b@example.com")),
        ("park", SwitchRequest::park()),
    ];
    for (name, request) in cases {
        let fixture = build_fixture(&format!("mutation-during-stop-{name}"), true, false);
        let process = FakeProcess::new(true);
        let clock = FakeClock::new(1_700_000_000);
        let io = HookIo::new();
        io.mutate_once_on(
            "journal",
            3,
            fixture.store.auth_path().to_path_buf(),
            mutated.clone(),
        );
        let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
            .execute(&request)
            .expect_err(name);
        assert_eq!(error.code, "concurrent_mutation", "{name}");
        assert!(error.recovery_needed, "{name}");
        assert_eq!(
            fs::read(fixture.store.auth_path()).unwrap(),
            mutated,
            "{name}: external live mutation was overwritten"
        );
        assert!(
            !fixture
                .store
                .snapshot_path("a@example.com")
                .unwrap()
                .exists(),
            "{name}: live snapshot overwritten after stop-time mutation"
        );
        assert_eq!(
            Store::decrypt_credential(
                &fs::read(fixture.store.snapshot_path("b@example.com").unwrap()).unwrap()
            )
            .unwrap(),
            fixture.target_raw,
            "{name}: target snapshot changed"
        );
        assert!(continuation_switches(&fixture.store).is_empty(), "{name}");
        let journal = read_journal(&fixture.store).expect("journal");
        assert_eq!(journal.str_at("stage"), Some("recovery_needed"), "{name}");
        assert_eq!(journal.bool_at("recovery_needed"), Some(true), "{name}");
    }
}

#[test]
fn respawned_writer_before_publish_aborts_and_rolls_back() {
    let fixture = build_fixture("respawn-before-publish", true, false);
    let process = ScriptedProcess::new(true);
    process.push_desktop(None);
    process.push_desktop(Some(vec![(77, 0)]));
    process.push_desktop(Some(vec![(77, 0)]));
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("respawned desktop writer must abort publish");
    assert_eq!(error.code, "concurrent_mutation");
    assert!(error.recovery_needed);
    assert!(error.rollback_complete);
    fixture.assert_original_intact();
    assert_eq!(
        fs::read(fixture.workspace_path()).unwrap(),
        fixture.workspace_raw.clone().unwrap()
    );
    assert_eq!(
        process.inner().desktop_processes().unwrap().len(),
        1,
        "desktop not restarted after abort"
    );
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
}

#[test]
fn rollback_stop_failure_refuses_file_writes_keeps_evidence_and_blocks() {
    let fixture = build_fixture("rollback-stop-failure", true, false);
    let process = ScriptedProcess::new(true);
    process.inner().push_start_result(false);
    process.push_desktop(None);
    process.push_desktop(None);
    process.push_desktop(None);
    process.push_desktop(Some(vec![(88, 0)]));
    process.push_stop(None);
    process.push_stop(Some(Err(PortError::Io("rollback stop failed".to_owned()))));
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("rollback cannot confirm writers stopped");
    assert_eq!(error.code, "rollback_failed");
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    assert_eq!(error.rollback_order, Vec::<&str>::new());
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw,
        "live file was overwritten during refused rollback"
    );
    let workspace_now = fs::read(fixture.workspace_path()).unwrap();
    assert_ne!(
        workspace_now,
        fixture.workspace_raw.clone().unwrap(),
        "workspace was overwritten during refused rollback"
    );
    assert!(error.recovery_file.is_some());
    assert!(!recovery_files(&fixture.store).is_empty());
    assert!(error.workspace_recovery_file.is_some());
    assert!(error
        .workspace_recovery_file
        .as_ref()
        .is_some_and(|path| path.is_file()));
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
}

#[test]
fn inactive_target_unknown_fields_are_preserved_during_migration() {
    let target_owner = "b".repeat(64);
    let source_owner = "a".repeat(64);
    let raw = workspace_document(&target_owner, &source_owner);
    let migrated = migrate_workspace_document(&raw, &target_owner)
        .expect("migration")
        .expect("workspace changed");
    let parsed = Json::parse_bytes(&migrated).expect("migrated json");
    let target = parsed
        .get_path(&[
            "electron-account-renderer-state-v1",
            "inactive",
            target_owner.as_str(),
        ])
        .expect("inactive target");
    assert_eq!(
        target
            .get_path(&["unknown-inactive", "marker"])
            .and_then(Json::as_str),
        Some("keep-inactive")
    );
    assert_eq!(
        target
            .get_path(&["unknown-inactive", "nested", "count"])
            .and_then(Json::as_i64),
        Some(3)
    );
    assert_eq!(
        target
            .get_path(&["extra-inactive"])
            .and_then(Json::as_array)
            .and_then(|items| items.first())
            .and_then(Json::as_str),
        Some("keep-extra")
    );
    assert_eq!(
        target
            .get_path(&["globals", "existing-target-field"])
            .and_then(Json::as_str),
        Some("keep-me")
    );
    assert_eq!(
        target
            .get_path(&["atoms", "target-atom"])
            .and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(
        target
            .get_path(&["globals", "local-projects", "p1", "rootPaths"])
            .and_then(Json::as_array)
            .map(<[Json]>::len),
        Some(1)
    );
}

#[test]
fn initially_missing_live_auth_commits_and_failure_restores_missing() {
    let fixture = build_fixture("missing-live-success", true, false);
    fs::remove_file(fixture.store.auth_path()).expect("remove live baseline");
    let process = FakeProcess::new(false);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let outcome = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect("switch from missing live baseline");
    assert!(outcome.committed);
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.target_raw
    );
    assert_eq!(continuation_switches(&fixture.store).len(), 1);
    assert!(outcome.fact.is_some());
    assert_eq!(outcome.origin.as_deref(), Some("missing"));

    let fixture = build_fixture("missing-live-rollback", false, false);
    fs::remove_file(fixture.store.auth_path()).expect("remove live baseline");
    let process = FakeProcess::new(false);
    let io = HookIo::new();
    io.fail_before("readback");
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("readback failure after publishing target");
    assert_eq!(error.code, "readback_failed");
    assert!(error.rollback_complete);
    assert_eq!(error.rollback_order, vec!["live"]);
    assert!(
        !fixture.store.auth_path().exists(),
        "missing baseline was not restored as missing"
    );
    assert_eq!(
        Store::decrypt_credential(
            &fs::read(fixture.store.snapshot_path("b@example.com").unwrap()).unwrap()
        )
        .unwrap(),
        fixture.target_raw
    );
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("rolled_back"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(false));
}

#[test]
fn resume_retry_requires_enabled_unblocked_and_claim_before_send() {
    let fixture = ResumeFixture::new("resume-retry-gates", false);
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let error_reply = Json::object([
        ("ok", Json::Bool(false)),
        (
            "error",
            Json::object([
                ("code", Json::from("operation_unknown")),
                (
                    "data",
                    Json::object([("orchestrationRequestId", Json::from("req-orig-123"))]),
                ),
            ]),
        ),
    ]);
    cli.push_send(Ok(error_reply));
    let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    let first = dispatcher
        .dispatch(&row, "continue", &ResumeDispatchOptions::default())
        .expect("unknown admission");
    assert!(matches!(
        first.status,
        DispatchStatus::UnknownAdmission { .. }
    ));
    assert_eq!(cli.send_calls().len(), 1);
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("request_id"), Some("req-orig-123"));
    assert!(stored.get("claim").is_some_and(Json::truthy));

    let blocked = ResumeDispatchOptions {
        enabled: true,
        blocked: true,
        replay_unknown: true,
    };
    let outcome = dispatcher
        .dispatch(&stored, "continue", &blocked)
        .expect("blocked retry");
    assert!(matches!(
        outcome.status,
        DispatchStatus::Blocked { ref reason } if reason == "recovery_needed"
    ));
    assert_eq!(cli.send_calls().len(), 1);

    let disabled = ResumeDispatchOptions {
        enabled: false,
        blocked: false,
        replay_unknown: true,
    };
    let outcome = dispatcher
        .dispatch(&stored, "continue", &disabled)
        .expect("disabled retry");
    assert!(matches!(
        outcome.status,
        DispatchStatus::Blocked { ref reason } if reason == "continuation_disabled"
    ));
    assert_eq!(cli.send_calls().len(), 1);

    // A retry row without a claim must be refused before any send.
    let mut unclaimed = stored.clone();
    unclaimed.remove("claim");
    write_work_row(&fixture.continuation_dir, unclaimed.clone());
    let enabled = ResumeDispatchOptions {
        enabled: true,
        blocked: false,
        replay_unknown: true,
    };
    let outcome = dispatcher
        .dispatch(&unclaimed, "continue", &enabled)
        .expect("unclaimed retry");
    assert!(matches!(outcome.status, DispatchStatus::Blocked { .. }));
    assert_eq!(
        cli.send_calls().len(),
        1,
        "retry sent without a verified claim"
    );

    // The original claimed row may retry once the same request id is returned.
    write_work_row(&fixture.continuation_dir, stored.clone());
    cli.push_send(Ok(cli.receipt_reply(
        "op-retry",
        "req-orig-123",
        "admitted_submitted",
    )));
    let outcome = dispatcher
        .dispatch(&stored, "continue", &enabled)
        .expect("claimed retry");
    assert_eq!(outcome.status, DispatchStatus::Sent { queued: false });
    let sends = cli.send_calls();
    assert_eq!(sends.len(), 2);
    assert!(sends[1].iter().any(|arg| arg == "--retry-request"));
    assert!(sends[1].iter().any(|arg| arg == "req-orig-123"));
    let stored = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(stored.str_at("request_id"), Some("req-orig-123"));
    assert_eq!(stored.str_at("state"), Some("sent"));
}

#[test]
fn service_pause_gates_block_resume_dispatch_and_remote_input_during_switch() {
    let fixture = build_fixture("service-pause-gates", false, false);
    let resume = ResumeFixture::new("service-pause-resume", false);
    let cli = FakeCli::new(&resume.session_id, &resume.epoch);
    let cli_for_callback = cli.clone();
    let orca_root = resume.orca_root.clone();
    let codex_home = resume.codex_home.clone();
    let continuation_dir = resume.continuation_dir.clone();
    let thread_id = resume.thread_id.clone();
    let clock = FakeClock::new(1_700_000_000);
    let callback_clock = clock.clone();
    let recorded: Rc<RefCell<Option<PauseRecord>>> = Rc::new(RefCell::new(None));
    let recorded_for_callback = recorded.clone();
    let process = GateProbeProcess::new(true);
    let pause_holder = process.pause_holder();
    *process.on_stop().borrow_mut() = Some(Box::new(move |handle: PauseHandle| {
        let reader = OrcaRead::with_paths(&orca_root, &continuation_dir);
        let dispatcher = ResumeDispatcher::new(
            &reader,
            &cli_for_callback,
            &callback_clock,
            &continuation_dir,
            &codex_home,
        );
        let row = read_work_row(&continuation_dir, &thread_id);
        let options = handle.resume_dispatch_options(false, false);
        let outcome = dispatcher
            .dispatch(&row, "continue", &options)
            .expect("gated dispatch");
        let remote_blocked = handle.remote_input_gate(false, false).is_err();
        let outcome_blocked = matches!(outcome.status, DispatchStatus::Blocked { .. });
        *recorded_for_callback.borrow_mut() = Some((
            handle.continuation_paused(),
            handle.remote_input_paused(),
            options.enabled,
            options.blocked,
            outcome_blocked,
            cli_for_callback.send_calls().len(),
            remote_blocked,
        ));
    }));
    let mut service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(process),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    *pause_holder.borrow_mut() = Some(service.pause_handle());
    assert!(service.remote_input_gate().is_ok());
    assert!(service.resume_dispatch_options().enabled);
    let result = service.switch_method(&[Json::from("b@example.com")]);
    assert_eq!(result.bool_at("ok"), Some(true));
    let (
        continuation_paused,
        remote_input_paused,
        options_enabled,
        options_blocked,
        outcome_blocked,
        sends,
        remote_blocked,
    ) = (*recorded.borrow()).expect("stop callback did not run during switch");
    assert!(continuation_paused);
    assert!(remote_input_paused);
    assert!(!options_enabled);
    assert!(!options_blocked);
    assert!(outcome_blocked);
    assert_eq!(sends, 0, "resume dispatch sent while switch paused it");
    assert!(
        remote_blocked,
        "remote input gate allowed input during switch"
    );
    assert!(!service.continuation_paused());
    assert!(!service.remote_input_paused());
    assert!(service.remote_input_gate().is_ok());
    assert!(service.resume_dispatch_options().enabled);
    assert_eq!(continuation_switches(&fixture.store).len(), 1);
    assert!(cli.send_calls().is_empty());

    // Recovery-needed state blocks both service gates as well.
    let recovery_fixture = build_fixture("service-pause-recovery", false, false);
    let crash = Json::object([
        ("version", Json::Int(1)),
        ("stage", Json::from("live_replaced")),
        ("recovery_needed", Json::Bool(false)),
        ("hashes", Json::Object(Vec::new())),
        ("history", Json::Array(Vec::new())),
    ]);
    fs::write(
        journal_path(&recovery_fixture.store),
        crash.to_bytes().expect("crash journal bytes"),
    )
    .expect("write crash journal");
    let service = Service::with_ports(Ports {
        clock: Box::new(clock.clone()),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(recovery_fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.continuation_paused());
    let reader = resume.reader();
    let recovery_cli = FakeCli::new(&resume.session_id, &resume.epoch);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &recovery_cli,
        &clock,
        &resume.continuation_dir,
        &resume.codex_home,
    );
    let row = read_work_row(&resume.continuation_dir, &resume.thread_id);
    let outcome = service
        .dispatch_resume(&dispatcher, &row, "continue")
        .expect("recovery gated dispatch");
    assert!(matches!(
        outcome.status,
        DispatchStatus::Blocked { ref reason } if reason == "recovery_needed"
    ));
    assert!(recovery_cli.send_calls().is_empty());
    assert!(service.remote_input_gate().is_err());
    assert!(!service.resume_dispatch_options().enabled);
}

#[test]
fn rollback_workspace_backup_sha_mismatch_aborts_restore_and_marks_recovery() {
    let fixture = build_fixture("rollback-backup-sha", true, false);
    let backup_path = fixture.store.recovery_dir().join(WORKSPACE_RECOVERY_FILE);
    let tampered =
        Store::encrypt_credential(b"{\"tampered-workspace-backup\":true}").expect("encrypt");
    let io = HookIo::new();
    io.mutate_once_on(
        "workspace_replace",
        1,
        backup_path.clone(),
        tampered.clone(),
    );
    let process = FakeProcess::new(true);
    process.push_start_result(false);
    let clock = FakeClock::new(1_700_000_000);
    let error = AccountSwitch::new(&fixture.store, &process, &clock, &io)
        .execute(&SwitchRequest::manual("b@example.com"))
        .expect_err("desktop restart failure after corrupted workspace backup");
    assert_eq!(error.rollback_order, vec!["workspace", "live"]);
    assert!(error.recovery_needed);
    assert!(!error.rollback_complete);
    assert_eq!(error.code, "rollback_failed");
    let workspace_now = fs::read(fixture.workspace_path()).unwrap();
    assert_ne!(
        workspace_now,
        fixture.workspace_raw.clone().unwrap(),
        "workspace restored from a hash-mismatched backup"
    );
    assert_eq!(
        fs::read(fixture.store.auth_path()).unwrap(),
        fixture.source_raw,
        "live credential should still roll back from its verified backup"
    );
    assert_eq!(
        fs::read(&backup_path).unwrap(),
        tampered,
        "recovery evidence was not preserved"
    );
    assert!(backup_path.is_file());
    assert!(continuation_switches(&fixture.store).is_empty());
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.str_at("stage"), Some("recovery_needed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(true));
}

#[test]
fn restore_projects_records_stage_and_hash_only_journal() {
    let fixture = build_fixture("restore-journal", true, false);
    let process = FakeProcess::new(true);
    let clock = FakeClock::new(1_700_000_000);
    let io = HookIo::new();
    let outcome =
        restore_projects(&fixture.store, &process, &clock, &io).expect("restore projects");
    assert!(outcome.committed);
    let journal = read_journal(&fixture.store).expect("journal");
    assert_eq!(journal.int_at("version"), Some(1));
    assert_eq!(journal.str_at("stage"), Some("committed"));
    assert_eq!(journal.bool_at("recovery_needed"), Some(false));
    let hashes = journal
        .get("hashes")
        .and_then(Json::as_object)
        .expect("hashes");
    assert!(!hashes.is_empty());
    for (key, value) in hashes {
        let text = value.as_str().expect("hash string");
        assert!(
            text == "missing"
                || (text.len() == 64
                    && text
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))),
            "journal hash {key} is not a digest: {text}"
        );
    }
    let history = journal
        .get("history")
        .and_then(Json::as_array)
        .expect("history");
    let stages: Vec<&str> = history
        .iter()
        .map(|item| item.str_at("stage").expect("stage"))
        .collect();
    for expected in [
        "prepared",
        "writers_stopped",
        "workspace_backed_up",
        "workspace_replaced",
        "desktop_restart",
        "committed",
    ] {
        assert!(
            stages.contains(&expected),
            "restore journal missing stage {expected}: {stages:?}"
        );
    }
    assert_eq!(stages.last().copied(), Some("committed"));
    for item in history {
        let keys: Vec<&str> = item
            .as_object()
            .expect("history object")
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert!(keys.iter().all(|key| matches!(*key, "stage" | "hash")));
        let hash = item.str_at("hash").expect("history hash");
        assert_eq!(hash.len(), 64);
        assert!(hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    }
    let allowed_stages = [
        "preparing",
        "prepared",
        "backup_written",
        "writers_stopped",
        "snapshot_saved",
        "recovery_refreshed",
        "parked",
        "live_replaced",
        "live_verified",
        "workspace_backed_up",
        "workspace_replaced",
        "desktop_restart",
        "committed",
        "rolled_back",
        "recovery_needed",
        "recovery_cleared",
    ];
    let mut strings = Vec::new();
    collect_journal_strings(&journal, &mut strings);
    let serialized = journal.to_compact().expect("journal compact");
    for secret in [
        "a@example.com",
        "b@example.com",
        "token-source",
        "token-target",
        "refresh-source",
        "refresh-target",
        "sub-source",
        "sub-target",
        "user-source",
        "user-target",
        "ws-source",
        "ws-target",
    ] {
        assert!(
            !serialized.contains(secret),
            "restore journal leaked secret marker {secret}"
        );
        assert!(
            !strings.iter().any(|item| item.contains(secret)),
            "restore journal leaked string {secret}"
        );
    }
    for text in &strings {
        if !allowed_stages.contains(&text.as_str()) {
            assert!(
                text == "missing"
                    || (text.len() == 64
                        && text
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))),
                "unexpected restore journal string: {text}"
            );
        }
    }
}

#[test]
fn windows_session_query_failure_fails_closed() {
    let mut queried = Vec::new();
    let error = resolve_session_processes(&[("ChatGPT.exe".to_owned(), 4242)], 0, |pid| {
        queried.push(pid);
        Err(PortError::Io("session query failed".to_owned()))
    })
    .expect_err("session query failure must fail closed");
    assert!(matches!(error, PortError::Io(_)));
    assert_eq!(queried, vec![4242]);

    let mut called = false;
    let ignored = resolve_session_processes(&[("notepad.exe".to_owned(), 7)], 1, |_| {
        called = true;
        Ok(0)
    })
    .expect("non-desktop process ignored");
    assert!(ignored.is_empty());
    assert!(!called);

    let selected = resolve_session_processes(&[("ChatGPT.exe".to_owned(), 9)], 2, |_| Ok(2))
        .expect("matching session selected");
    assert_eq!(
        selected,
        vec![DesktopProcess {
            pid: 9,
            session_id: 2
        }]
    );
}

#[test]
fn resume_retry_rejects_claim_token_mismatch_before_send() {
    let fixture = ResumeFixture::new("resume-claim-token-mismatch", false);
    let reader = fixture.reader();
    let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher = ResumeDispatcher::new(
        &reader,
        &cli,
        &clock,
        &fixture.continuation_dir,
        &fixture.codex_home,
    );
    let now = 1_700_000_000.0;
    let mut store = ContinuationStore::open(&fixture.continuation_dir, now).expect("store");
    store
        .transaction(now, |store| -> Result<(), ContinuationError> {
            let mut row = store
                .work_rows()
                .into_iter()
                .find(|row| row.str_at("thread_id") == Some(fixture.thread_id.as_str()))
                .expect("row");
            if !store.append(&mut row, AppendMode::Claim, now)? {
                return Err(ContinuationError::store("claim refused"));
            }
            replace_work_row(store, &fixture.thread_id, row);
            Ok(())
        })
        .expect("seed active ledger claim");
    let claimed = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert!(claimed.get("claim").is_some_and(Json::truthy));
    let mut stale = claimed.clone();
    stale.set("request_id", Json::from("req-orig-123"));
    stale.set("state", Json::from("failed"));
    stale.set("claim", Json::from("stale-token-different"));
    write_work_row(&fixture.continuation_dir, stale.clone());
    let live = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
    assert_eq!(live.str_at("claim"), Some("stale-token-different"));
    let identity_only =
        ContinuationStore::open(&fixture.continuation_dir, now).expect("identity store");
    assert!(
        identity_only.has_claim(&live),
        "fixture must still satisfy identity-only has_claim"
    );
    let options = ResumeDispatchOptions {
        enabled: true,
        blocked: false,
        replay_unknown: true,
    };
    let outcome = dispatcher
        .dispatch(&stale, "continue", &options)
        .expect("rejected replay");
    assert!(matches!(
        outcome.status,
        DispatchStatus::Blocked { ref reason } if reason == "stale"
    ));
    assert!(
        cli.send_calls().is_empty(),
        "claim token mismatch reached Orca send"
    );
}

#[test]
fn service_dispatch_remote_control_actions_block_while_paused() {
    let fixture = build_fixture("service-remote-pause", false, false);
    let crash = Json::object([
        ("version", Json::Int(1)),
        ("stage", Json::from("live_replaced")),
        ("recovery_needed", Json::Bool(false)),
        ("hashes", Json::Object(Vec::new())),
        ("history", Json::Array(Vec::new())),
    ]);
    fs::write(
        journal_path(&fixture.store),
        crash.to_bytes().expect("crash journal bytes"),
    )
    .expect("write crash journal");
    let service_clock = FakeClock::new(1_700_000_000);
    let mut service = Service::with_ports(Ports {
        clock: Box::new(service_clock),
        files: Box::new(FakeFiles::new()),
        process: Box::new(FakeProcess::new(false)),
        http: Box::new(FakeHttp::new()),
        orca: Box::new(FakeOrcaRead::new()),
        ui: Box::new(FakeUi::new()),
    })
    .with_store(fixture.store.clone());
    assert!(service.recovery_needed());
    assert!(service.remote_input_paused());
    assert!(service.continuation_paused());
    for (method, args) in [
        ("switch", vec![Json::from("b@example.com")]),
        ("relay", vec![Json::from("b@example.com")]),
        (
            "retry_resume_task",
            vec![
                Json::from("rev-1"),
                Json::from("01234567-89ab-cdef-0123-456789abcdef"),
                Json::Bool(true),
            ],
        ),
        ("remote_connection", Vec::new()),
    ] {
        let result = service.dispatch(method, &args).expect("paused dispatch");
        assert_eq!(result.bool_at("ok"), Some(false), "{method}");
        assert_eq!(
            result.str_at("code"),
            Some("remote_input_paused"),
            "{method}"
        );
        assert!(result
            .str_at("error")
            .is_some_and(|message| message.contains("暂停")));
    }
    assert!(continuation_switches(&fixture.store).is_empty());
    let read = service
        .dispatch("get_data", &[Json::Bool(false)])
        .expect("read dispatch");
    assert!(matches!(read, Json::Object(_)));
}

#[test]
fn native_cli_timeout_cleans_up_pipe_holding_descendant() {
    let dir = TestDir::new("cli-timeout-tree");
    let script = dir.path().join("spawn-tree.cmd");
    let start_marker = dir.path().join("start_marker.txt");
    let after_marker = dir.path().join("after_marker.txt");
    let body = concat!(
        "@echo off\r\n",
        "cd /d \"%~dp0\"\r\n",
        "start \"\" /b cmd.exe /c \"echo started>start_marker.txt & ping -n 3 127.0.0.1 >nul & echo alive>after_marker.txt\"\r\n",
        "ping -n 30 127.0.0.1 >nul\r\n"
    );
    fs::write(&script, body).expect("write helper script");
    let comspec = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    let cli = NativeOrcaCli {
        program: comspec,
        timeout_ms: 1000,
    };
    let script_text = script.to_string_lossy().into_owned();
    let script_arg = script_text
        .strip_prefix(r"\\?\")
        .unwrap_or(&script_text)
        .to_owned();
    let started = Instant::now();
    let failure = cli
        .run(&["/c", &script_arg])
        .expect_err("spawned helper must time out");
    let elapsed = started.elapsed();
    assert_eq!(failure.kind, CliFailureKind::Timeout, "{failure:?}");
    assert!(failure.timed_out);
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout did not return promptly: {elapsed:?}"
    );
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        start_marker.is_file(),
        "descendant never started, test did not exercise cleanup"
    );
    assert!(
        !after_marker.is_file(),
        "pipe-holding descendant survived CLI timeout cleanup"
    );
}

#[test]
fn native_cli_normal_exit_returns_reply_without_timeout() {
    let dir = TestDir::new("cli-normal");
    let script = dir.path().join("normal.cmd");
    fs::write(&script, "@echo off\r\necho {\"ok\":true}\r\n").expect("write script");
    let comspec = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    let cli = NativeOrcaCli {
        program: comspec,
        timeout_ms: 3000,
    };
    let script_text = script.to_string_lossy().into_owned();
    let script_arg = script_text
        .strip_prefix(r"\\?\")
        .unwrap_or(&script_text)
        .to_owned();
    let started = Instant::now();
    let reply = cli.run(&["/c", &script_arg]).expect("normal CLI output");
    assert_eq!(reply.bool_at("ok"), Some(true));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn initial_send_refuses_when_claim_token_changes_during_recheck() {
    for (mode, replace) in [("replaced", true), ("removed", false)] {
        let fixture = ResumeFixture::new(&format!("resume-initial-claim-{mode}"), false);
        let reader = fixture.reader();
        let cli = FakeCli::new(&fixture.session_id, &fixture.epoch);
        let clock = FakeClock::new(1_700_000_000);
        let dispatcher = ResumeDispatcher::new(
            &reader,
            &cli,
            &clock,
            &fixture.continuation_dir,
            &fixture.codex_home,
        );
        let continuation_dir = fixture.continuation_dir.clone();
        let thread_id = fixture.thread_id.clone();
        let hook_called = Rc::new(RefCell::new(false));
        let hook_called_callback = hook_called.clone();
        cli.on_account_list_call(2, move || {
            *hook_called_callback.borrow_mut() = true;
            let now = 1_700_000_000.0;
            let mut store =
                ContinuationStore::open(&continuation_dir, now).expect("hook continuation store");
            store
                .transaction(now, |store| -> Result<(), ContinuationError> {
                    let mut row = store
                        .work_rows()
                        .into_iter()
                        .find(|row| row.str_at("thread_id") == Some(thread_id.as_str()))
                        .expect("hook row");
                    if replace {
                        row.set("claim", Json::from("replaced-during-recheck"));
                    } else {
                        row.remove("claim");
                    }
                    replace_work_row(store, &thread_id, row);
                    Ok(())
                })
                .expect("hook claim mutation");
        });
        let row = read_work_row(&fixture.continuation_dir, &fixture.thread_id);
        let outcome = dispatcher
            .dispatch(&row, "continue", &ResumeDispatchOptions::default())
            .expect("initial dispatch");
        assert!(
            matches!(
                outcome.status,
                DispatchStatus::Blocked { ref reason } if reason == "stale"
            ),
            "{mode}: {:?}",
            outcome.status
        );
        assert!(
            cli.send_calls().is_empty(),
            "{mode}: initial send occurred after claim mutation"
        );
        assert!(*hook_called.borrow(), "{mode}: recheck hook did not run");
    }
}

impl ResumeFixture {
    fn switched_bot(&self, require_owner: bool) -> i64 {
        self.db.exec(r#"INSERT INTO journal_items(session_id,epoch,item_id,kind,ordinal,provider_turn_id,owner_fence,root,hidden,lifecycle_state,message_role,live_work,unverified_end,payload_json,sequence,signed_out)
        VALUES ('orca-session-1','epoch-1','user1','message',1,NULL,10,0,0,NULL,'user',0,0,'{}',1,0),
        ('orca-session-1','epoch-1','turn1','turn',2,'fedcba98-7654-3210-fedc-ba9876543210',10,1,0,'completed',NULL,0,0,'{}',2,0),
        ('orca-session-1','epoch-1','status1','status',3,NULL,10,1,0,NULL,NULL,0,0,'{"turnScope":{"turnItemId":"turn1"},"body":{"failure":{"kind":"usageLimitReached","usageLimit":{"resetsAt":1800000000000}}}}',3,0);"#);
        let profile = TestDb::open(&self.orca_root.join("profiles/alpha/profile-state.db"));
        profile.exec(r#"UPDATE profile_state_documents SET payload='[{"id":"bot1","chatSessionId":"orca-session-1","hostId":"local"}]' WHERE domain='bots';"#);
        let facts =
            nx_vault::credential::credential_facts(&self.codex_home.join("auth.json")).unwrap();
        let commit = facts.mtime_ms();
        let mut row = read_work_row(&self.continuation_dir, &self.thread_id);
        row.set("orca_role", Json::from("local_bot_home"));
        row.set("operation_id", Json::from("switch-1"));
        row.set("failure_kind", Json::from("usage_limit"));
        row.set("commit_fence", Json::Int(commit));
        row.set("require_target_owner", Json::Bool(require_owner));
        let fact = nx_continuation::SwitchFact {
            operation_id: "switch-1".into(),
            origin: "a@example.com".into(),
            target: "b@example.com".into(),
            source: "manual".into(),
            origin_auth_sha: "a".repeat(64),
            target_auth_sha: self.target_auth_sha.clone(),
            switch_at: commit as f64 / 1000.0,
            commit_fence: commit,
            expected_account_key: facts.account_key.unwrap(),
            balance: false,
            models: vec![],
            enabled: true,
            switch_started_at: None,
        };
        let mut store = ContinuationStore::open(&self.continuation_dir, 1_700_000_000.0).unwrap();
        store
            .transaction(1_700_000_000.0, |s| -> Result<(), ContinuationError> {
                s.data.set("switches", Json::Array(vec![fact.to_json()]));
                replace_work_row(s, &self.thread_id, row);
                Ok(())
            })
            .unwrap();
        commit
    }

    fn retire_bot(&self, owner: i64) {
        self.db.exec(&format!(
            "UPDATE agent_session_records SET record_json=json_set(record_json,
        '$.lease.ownerProcess',NULL,'$.lease.claimStatus','released','$.lease.runtimeFence',11,
        '$.lease.deathEvidence',json_object('kind','exit-observed','ownerFence',{owner}));"
        ));
    }
}

#[test]
fn bot_switch_waits_for_exact_owner_retirement_then_resumes_once() {
    for require in [false, true] {
        let f = ResumeFixture::new("bot-handoff", false);
        f.switched_bot(require);
        let reader = f.reader();
        let cli = FakeCli::new(&f.session_id, &f.epoch);
        let clock = FakeClock::new(1_700_000_000);
        let dispatcher =
            ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
        let run = || {
            dispatcher
                .dispatch(
                    &read_work_row(&f.continuation_dir, &f.thread_id),
                    "continue",
                    &ResumeDispatchOptions::default(),
                )
                .unwrap()
                .status
        };
        let waiting = DispatchStatus::Blocked {
            reason: "orca_runtime_pending".into(),
        };
        assert_eq!(run(), waiting);
        assert!(cli.calls.borrow().is_empty());
        assert_eq!(run(), waiting);
        f.retire_bot(9);
        clock.advance(16);
        assert_eq!(run(), waiting);
        f.retire_bot(10);
        assert!(cli.send_calls().is_empty());
        clock.advance(16);
        assert!(matches!(run(), DispatchStatus::Sent { .. }));
        let _ = run();
        assert_eq!(cli.send_calls().len(), 1);
    }
}

#[test]
fn bot_switch_verifies_workspace_again_after_claim_and_honors_native_schedule() {
    let f = ResumeFixture::new("bot-workspace", false);
    f.switched_bot(false);
    f.retire_bot(10);
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher =
        ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
    let run = || {
        dispatcher
            .dispatch(
                &read_work_row(&f.continuation_dir, &f.thread_id),
                "continue",
                &ResumeDispatchOptions::default(),
            )
            .unwrap()
            .status
    };
    f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.usageLimitContinue',json_object('state','scheduled'));");
    assert_eq!(
        run(),
        DispatchStatus::Blocked {
            reason: "orca_native_pending".into()
        }
    );
    f.db.exec("UPDATE agent_session_records SET record_json=json_remove(record_json,'$.usageLimitContinue');");
    clock.advance(16);
    *cli.system_workspace.borrow_mut() = "other".into();
    assert_eq!(
        run(),
        DispatchStatus::Blocked {
            reason: "orca_account_pending".into()
        }
    );
    clock.advance(16);
    *cli.system_workspace.borrow_mut() = "ws-target".into();
    let workspace = cli.system_workspace.clone();
    cli.on_account_list_call(3, move || *workspace.borrow_mut() = "changed".into());
    assert_eq!(
        run(),
        DispatchStatus::Failed {
            reason: "orca_account_pending".into()
        }
    );
    assert!(cli.send_calls().is_empty());
    *cli.system_workspace.borrow_mut() = "ws-target".into();
    clock.advance(16);
    assert!(matches!(run(), DispatchStatus::Sent { .. }));
    assert_eq!(cli.send_calls().len(), 1);
}

#[test]
fn membership_expiry_survives_snapshot_refresh_and_manual_override() {
    let f = build_fixture("membership-expiry", false, false);
    let email = "b@example.com";
    let snapshot = f.store.snapshot_path(email).unwrap();
    // Midday UTC in the host's normal time zone. Derive the expected recorded
    // day through the same platform calendar used for other desktop dates.
    let recorded_at = 1_735_732_800;
    set_known_times(&snapshot, recorded_at, 0);
    f.store.activate_account(email).unwrap();
    let mut service = Service::new().with_store(f.store.clone());
    let expiry = |service: &mut Service| {
        let data = service.get_data(false);
        data.get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row.str_at("email") == Some(email))
            .unwrap()
            .str_at("membership_expiry")
            .unwrap()
            .to_owned()
    };
    let recorded_on = nx_vault::account_date::local_day(recorded_at as i64);
    let default = nx_vault::account_date::membership_expiry(None, Some(&recorded_on)).unwrap();
    assert_eq!(expiry(&mut service), default);
    f.store.write_snapshot(email, &f.target_raw).unwrap();
    f.store.activate_account(email).unwrap();
    let mut restarted = Service::new().with_store(f.store.clone());
    assert_eq!(expiry(&mut restarted), default);
    for (manual, expected) in [
        (Json::from("2028-02-29"), "2028-02-29"),
        (Json::Null, default.as_str()),
    ] {
        let result = restarted
            .dispatch(
                "update_account_meta",
                &[email.into(), Json::object([("subscription_date", manual)])],
            )
            .unwrap();
        assert_eq!(
            result.get("meta").unwrap().str_at("membership_expiry"),
            Some(expected)
        );
        assert_eq!(expiry(&mut restarted), expected);
    }
    let state = Json::parse_bytes(&fs::read(f.store.state_path()).unwrap()).unwrap();
    let meta = state.get_path(&["account_meta", email]).unwrap();
    assert_eq!(meta.number_at("created_at"), Some(recorded_at as f64));
    assert!(meta.get("membership_expiry").is_none());
}

#[test]
fn desktop_preferences_preserve_unknown_fields_and_gate_continuation() {
    let f = build_fixture("desktop-prefs", false, false);
    let path = f.store.state_path();
    fs::write(
        &path,
        br#"{"other":17,"settings":{"future":9},"relay_pick":"b@example.com"}"#,
    )
    .unwrap();
    let mut service = Service::new().with_store(f.store.clone());
    let settings = Json::object([
        ("task_continuation", Json::Bool(false)),
        ("resume_message", Json::from("接着做")),
    ]);
    assert_eq!(
        service
            .dispatch("set_preferences", &[settings])
            .unwrap()
            .bool_at("ok"),
        Some(true)
    );
    assert!(!service.resume_dispatch_options().enabled);
    for enabled in [false, false, true] {
        let result = service
            .dispatch(
                "set_auto_relay_account",
                &[Json::from("a@example.com"), Json::Bool(enabled)],
            )
            .unwrap();
        assert_eq!(result.bool_at("ok"), Some(true));
        let doc = Json::parse_bytes(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc.int_at("other"), Some(17));
        let email = Json::from("a@example.com");
        let saved = service
            .dispatch(
                "set_account_meta",
                &[
                    email.clone(),
                    Json::from("  工作  "),
                    Json::from("2028-02-29"),
                ],
            )
            .unwrap();
        assert_eq!(saved.bool_at("ok"), Some(true));
        for date in ["2027-02-29", "2028-13-01", "2028-04-31", "0000-01-01", ""] {
            let result = service
                .dispatch(
                    "update_account_meta",
                    &[
                        email.clone(),
                        Json::object([("subscription_date", Json::from(date))]),
                    ],
                )
                .unwrap();
            assert_eq!(result.bool_at("ok"), Some(date.is_empty()));
            let current = Json::parse_bytes(&fs::read(&path).unwrap()).unwrap();
            let meta = current
                .get_path(&["account_meta", "a@example.com"])
                .unwrap();
            assert_eq!(meta.str_at("alias"), Some("工作"));
            assert_eq!(
                meta.str_at("subscription_date"),
                (!date.is_empty()).then_some("2028-02-29")
            );
        }
        assert_eq!(doc.str_at("relay_pick"), Some("b@example.com"));
        let prefs = doc.get("settings").unwrap();
        assert_eq!(prefs.int_at("future"), Some(9));
        assert_eq!(prefs.str_at("resume_message"), Some("接着做"));
        assert_eq!(
            prefs
                .get("auto_relay_excluded")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            usize::from(!enabled)
        );
    }
    let before = fs::read(&path).unwrap();
    let invalid = Json::object([
        ("task_continuation", Json::Bool(true)),
        ("resume_message", Json::from("")),
    ]);
    assert_eq!(
        service
            .dispatch("set_preferences", &[invalid])
            .unwrap()
            .bool_at("ok"),
        Some(false)
    );
    assert!(!service.resume_dispatch_options().enabled);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        service
            .dispatch(
                "set_early_anchor_account",
                &[Json::from("b@example.com"), Json::Bool(true)]
            )
            .unwrap()
            .bool_at("ok"),
        Some(true)
    );
    assert_eq!(
        service
            .dispatch(
                "set_early_anchor_account",
                &[Json::from("absent@example.com"), Json::Bool(true)]
            )
            .unwrap()
            .bool_at("ok"),
        Some(false)
    );
    fs::write(&path, b"{invalid").unwrap();
    assert_eq!(
        service
            .dispatch(
                "set_preferences",
                &[Json::object([("appearance", Json::from("light"))])]
            )
            .unwrap()
            .bool_at("ok"),
        Some(false)
    );
    assert_eq!(fs::read(&path).unwrap(), b"{invalid");
}

#[test]
fn switched_bot_poll_honors_pause_and_rechecks_new_input() {
    for new_input in [true, false] {
        let f = ResumeFixture::new("bot-poll", false);
        let commit = f.switched_bot(false);
        let reader = f.reader();
        let cli = FakeCli::new(&f.session_id, &f.epoch);
        let clock = FakeClock::new(1_700_000_000);
        let dispatcher =
            ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
        let poll = || {
            dispatcher
                .poll_switched_bots("继续", &ResumeDispatchOptions::default())
                .unwrap()
        };
        assert!(dispatcher
            .poll_switched_bots(
                "继续",
                &ResumeDispatchOptions {
                    enabled: false,
                    ..Default::default()
                }
            )
            .unwrap()
            .is_empty());
        assert_eq!(poll().len(), 1);
        assert_eq!(poll()[0].reason.as_deref(), Some("orca_waiting"));
        f.db.exec(&format!("UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.ownerProcess.processStartTimeMs',{},'$.lease.runtimeFence',12,'$.launchedAccount.fence',12);",commit+1));
        if new_input {
            f.db.exec("INSERT INTO journal_items(session_id,epoch,item_id,kind,ordinal,message_role,payload_json) VALUES ('orca-session-1','epoch-1','user2','message',4,'user','{}');");
        }
        clock.advance(16);
        assert_eq!(poll().len(), 1);
        assert_eq!(cli.send_calls().len(), usize::from(!new_input));
        if new_input {
            assert!(poll().is_empty());
        } else {
            assert!(matches!(poll()[0].status, DispatchStatus::Sent { .. }));
            assert_eq!(cli.send_calls().len(), 1);
        }
    }
}

#[test]
fn switch_discovers_live_limited_home_before_release_without_existing_row() {
    check_delayed_receipt(false, false);
}
#[test]
fn switched_bot_tracks_queued_receipt_without_resending() {
    check_delayed_receipt(true, false);
}
#[test]
fn switched_bot_preserves_historical_turn_after_owner_changed() {
    check_delayed_receipt(true, true);
}

#[test]
fn unified_orca_waits_for_exclusive_start_and_replays_only_the_original_request() {
    use nx_continuation::machine::State;
    for (ordinary, disposition) in [
        (false, "own"),
        (true, "own"),
        (true, "shared"),
        (true, "withdrawn"),
        (true, "lost"),
        (true, "missing_receipt"),
        (true, "missing_history"),
    ] {
        let f = ResumeFixture::new("unified-orca", false);
        let commit = f.switched_bot(true);
        let now = commit / 1000 + 2;
        f.db.exec(&format!(
            "UPDATE journal_submission_attempts SET submitted_at={}",
            commit - 2000
        ));
        f.retire_bot(10);
        if ordinary {
            let db = TestDb::open(&f.orca_root.join("profiles/alpha/profile-state.db"));
            db.exec("UPDATE profile_state_documents SET payload='[]' WHERE domain='bots'");
        }
        f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.location.worktreeId','worktree-fixture')");
        let mut ledger = ContinuationStore::open(&f.continuation_dir, now as f64).unwrap();
        ledger
            .transaction(now as f64, |s| {
                s.data.set("work", Json::Object(vec![]));
                Ok(())
            })
            .unwrap();
        let reader = f.reader();
        let cli = FakeCli::new(&f.session_id, &f.epoch);
        let clock = FakeClock::new(now);
        let dispatcher = || {
            ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home)
                .with_unified_execution()
        };
        let opts = ResumeDispatchOptions::default();
        if disposition == "lost" {
            cli.push_send(Err(CliFailure {
                kind: CliFailureKind::AmbiguousAdmission,
                message: "isolated lost reply".into(),
                reply: Json::Null,
                timed_out: true,
                request_id: Some("req-unified".into()),
            }));
        }
        cli.push_send(Ok(cli.receipt_reply(
            "op-unified",
            "req-unified",
            "admitted_queued",
        )));
        assert_eq!(
            dispatcher().discover_switched_bots(&opts).unwrap(),
            1,
            "{ordinary}/{disposition}"
        );
        let outcomes = dispatcher().poll_switched_bots("continue", &opts).unwrap();
        assert_eq!(cli.send_calls().len(), 1, "{disposition}: {outcomes:?}");
        let state = || {
            ContinuationStore::open(&f.continuation_dir, now as f64)
                .unwrap()
                .attempts()
                .next()
                .unwrap()
                .state()
        };
        if disposition == "lost" {
            assert_eq!(state(), State::Reconciling);
            dispatcher().poll_switched_bots("continue", &opts).unwrap();
            assert_eq!(cli.send_calls()[1][4..], ["--retry-request", "req-unified"]);
        }
        assert_eq!(state(), State::AwaitingStart);
        dispatcher().poll_switched_bots("continue", &opts).unwrap();
        assert_eq!(state(), State::AwaitingStart);

        let expire_with_own = || {
            *cli.wait_turn.borrow_mut() = Some(("own", "success"));
            let end = now + 5 * 3600;
            clock.set(end - 1);
            assert!(dispatcher()
                .pending_bot_deadline()
                .unwrap()
                .is_some_and(|deadline| deadline >= end));
            assert!(dispatcher()
                .poll_switched_bots("continue", &opts)
                .unwrap()
                .is_empty());
            assert_eq!(state(), State::AwaitingStart);
            clock.set(end);
            assert!(dispatcher()
                .poll_switched_bots("continue", &opts)
                .unwrap()
                .is_empty());
            assert_eq!(state(), State::Reconciling);
            assert_eq!(cli.send_calls().len(), 1);
        };
        if disposition == "missing_receipt" {
            expire_with_own();
        }
        let next = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let expected = if disposition == "withdrawn" {
            insert_card(
                &f.db,
                &f.session_id,
                &f.epoch,
                "op-unified",
                "withdrawn",
                "{}",
            );
            State::Cancelled
        } else {
            insert_attempt(
                &f.db,
                &f.session_id,
                &f.epoch,
                &f.thread_id,
                next,
                "queued-result",
                12,
            );
            f.db.exec(&format!("UPDATE journal_submission_attempts SET submitted_at={}, payload_json=json_object('queuedMessageId','op-unified') WHERE message_id='queued-result'", now * 1000));
            insert_card(
                &f.db,
                &f.session_id,
                &f.epoch,
                "op-unified",
                "dispatched",
                r#"{"consumedAs":"queued-result"}"#,
            );
            f.db.exec(&format!(
                "UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.claimStatus','live','$.lease.runtimeFence',12,'$.launchedAccount.fence',12,'$.lease.ownerProcess',json_object('hostId','local','processStartTimeMs',{}))", commit + 1));
            if disposition == "missing_history" {
                expire_with_own();
            }
            let history = TestDb::open(&f.codex_home.join("thread_history_1.sqlite"));
            history.exec(&format!(
                "CREATE TABLE thread_turns(thread_id,turn_id,started_at,completed_at,error_json,status,rollout_ordinal,root_turn_id);
                INSERT INTO thread_turns VALUES ('{}','{next}',{now},{now},NULL,'completed',2,NULL);", f.thread_id));
            let shared = disposition == "shared";
            *cli.wait_turn.borrow_mut() = Some((if shared { "shared" } else { "own" }, "success"));
            if shared {
                State::Superseded
            } else {
                State::Finished
            }
        };
        dispatcher().poll_switched_bots("continue", &opts).unwrap();
        assert_eq!(state(), expected, "{ordinary}/{disposition}");
        let _ = dispatcher().poll_switched_bots("continue", &opts);
        assert_eq!(
            cli.send_calls().len(),
            1 + usize::from(disposition == "lost")
        );
    }
}

fn check_delayed_receipt(queued: bool, restarted: bool) {
    let f = ResumeFixture::new("bot-discover", false);
    f.switched_bot(true);
    let mut store = ContinuationStore::open(&f.continuation_dir, 1_700_000_000.0).unwrap();
    store
        .transaction(1_700_000_000.0, |s| -> Result<(), ContinuationError> {
            s.data.set("work", Json::Object(vec![]));
            Ok(())
        })
        .unwrap();
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1_700_000_000);
    let dispatcher =
        ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
    let opts = ResumeDispatchOptions::default();
    assert_eq!(dispatcher.discover_switched_bots(&opts).unwrap(), 1);
    assert_eq!(dispatcher.discover_switched_bots(&opts).unwrap(), 0);
    assert!(cli.send_calls().is_empty());
    f.retire_bot(10);
    if queued {
        cli.push_send(Ok(cli.receipt_reply(
            "op-default",
            "req-default",
            "admitted_queued",
        )));
    }
    let sent = dispatcher.poll_switched_bots("继续", &opts).unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(cli.send_calls().len(), 1);
    assert!(dispatcher.pending_bot_deadline().unwrap().is_some());
    assert!(matches!(
        dispatcher.poll_switched_bots("继续", &opts).unwrap()[0].status,
        DispatchStatus::Sent { .. }
    ));
    let next = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    insert_attempt(
        &f.db,
        &f.session_id,
        &f.epoch,
        &f.thread_id,
        next,
        if queued {
            "queued-result"
        } else {
            "op-default"
        },
        12,
    );
    if queued {
        f.db.exec("UPDATE journal_submission_attempts SET payload_json=json_object('queuedMessageId','op-default') WHERE message_id='queued-result'");
    }
    f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.claimStatus','live','$.lease.runtimeFence',12,'$.launchedAccount.fence',12);");
    if restarted {
        f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.runtimeFence',14,'$.launchedAccount.fence',14);");
    }
    let results = dispatcher.poll_switched_bots("继续", &opts).unwrap();
    if restarted {
        assert!(matches!(results[0].status, DispatchStatus::Blocked { .. }));
        let row = results[0].row.as_ref().unwrap();
        assert_eq!(row.str_at("state"), Some("retired"));
        assert_eq!(row.str_at("linked"), Some(next));
    } else {
        assert!(matches!(results[0].status, DispatchStatus::Done { .. }));
    }
    assert_eq!(cli.send_calls().len(), 1);
    assert!(dispatcher.pending_bot_deadline().unwrap().is_none());
    assert!(dispatcher
        .poll_switched_bots("继续", &opts)
        .unwrap()
        .is_empty());
}

#[test]
fn retired_bot_can_replace_completed_turn_but_never_resume_cancelled_turn() {
    for cancelled in [false, true] {
        let f = ResumeFixture::new("bot-retired", false);
        f.switched_bot(false);
        f.retire_bot(10);
        if cancelled {
            f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.usageLimitContinueCancel',json_object('turnItemId','turn1'));");
        } else {
            let mut store = ContinuationStore::open(&f.continuation_dir, 1_700_000_000.0).unwrap();
            store
                .transaction(1_700_000_000.0, |s| -> Result<(), ContinuationError> {
                    let mut old = s.work_rows().pop().unwrap();
                    old.set("turn_id", Json::from("old-turn"));
                    old.set("state", Json::from("done"));
                    replace_work_row(s, &f.thread_id, old);
                    Ok(())
                })
                .unwrap();
        }
        let reader = f.reader();
        let cli = FakeCli::new(&f.session_id, &f.epoch);
        let clock = FakeClock::new(1_700_000_000);
        let dispatcher =
            ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
        let opts = ResumeDispatchOptions::default();
        assert_eq!(
            dispatcher.discover_switched_bots(&opts).unwrap(),
            usize::from(!cancelled)
        );
        dispatcher.poll_switched_bots("继续", &opts).unwrap();
        assert_eq!(cli.send_calls().len(), usize::from(!cancelled));
    }
}

struct FileChoice(PathBuf);
impl ProcessPort for FileChoice {
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Ok(false)
    }
    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Ok(vec![])
    }
    fn choose_paths(&self, _: &str, _: &str) -> Result<Vec<PathBuf>, PortError> {
        Ok(vec![self.0.clone()])
    }
}
fn rpc(s: &mut Service, m: &str, args: &[Json]) -> Json {
    s.dispatch(m, args).unwrap()
}
#[test]
fn native_account_operations() {
    let f = build_fixture("native-roster", true, false);
    f.store
        .write_snapshot("a@example.com", &f.source_raw)
        .unwrap();
    let mut s = Service::new().with_store(f.store.clone());
    let a = Json::from("a@example.com");
    let b = Json::from("b@example.com");
    for (m, args, expected) in [
        ("remove", vec![a.clone()], false),
        ("restore", vec!["../auth.json".into()], false),
        (
            "set_account_hotkey",
            vec![a.clone(), "ctrl+alt+2".into()],
            false,
        ),
        (
            "set_account_hotkey",
            vec![a.clone(), "ctrl+shift+5".into()],
            true,
        ),
        ("set_relay_pick", vec![a], false),
        ("set_relay_pick", vec![b.clone()], true),
        ("cancel_relay_pick", vec![b.clone()], true),
        ("set_relay_pick", vec![b.clone()], true),
        ("remove", vec![b], true),
    ] {
        let v = rpc(&mut s, m, &args);
        assert_eq!(
            v.bool_at("ok"),
            Some(expected),
            "{m} {:?}",
            v.str_at("error")
        );
    }
    assert_eq!(
        s.get_data(false).get_path(&["settings", "relay_pick"]),
        Some(&Json::Null)
    );
    let list = rpc(&mut s, "get_archives", &[]);
    let k = list.as_array().unwrap()[0].get("key").unwrap().clone();
    assert_eq!(rpc(&mut s, "restore", &[k]).bool_at("ok"), Some(true));
    assert_eq!(f.store.read_accounts().unwrap().len(), 2);
}
#[test]
fn native_account_export_writes_portable_credentials_only() {
    let f = build_fixture("native-export", true, false);
    let mut snapshot = Json::parse_bytes(&f.source_raw).unwrap();
    snapshot.set("OPENAI_API_KEY", "fixture-only".into());
    snapshot.set("local_metadata", "not portable".into());
    f.store
        .write_snapshot("a@example.com", &snapshot.to_bytes().unwrap())
        .unwrap();
    let destination = TestDir::new("native-export-destination");
    let path = destination.path().join("export.json");
    let mut ports = Ports::headless();
    ports.process = Box::new(FileChoice(path.clone()));
    let mut service = Service::with_ports(ports).with_store(f.store.clone());
    let unconfirmed = rpc(
        &mut service,
        "account_export_credential",
        &[Json::object([("email", "a@example.com".into())])],
    );
    assert_eq!(unconfirmed.bool_at("ok"), Some(false));
    assert!(!path.exists());
    let result = rpc(
        &mut service,
        "account_export_credential",
        &[Json::object([
            ("email", "a@example.com".into()),
            ("confirm_plaintext", true.into()),
        ])],
    );
    assert_eq!(result.bool_at("ok"), Some(true));
    assert_eq!(result.str_at("filename"), Some("export.json"));
    let export = Json::parse_bytes(&fs::read(path).unwrap()).unwrap();
    assert_eq!(export.str_at("auth_mode"), Some("chatgpt"));
    assert_eq!(export.get("OPENAI_API_KEY"), Some(&Json::Null));
    assert!(export.get("local_metadata").is_none());
    for key in ["access_token", "refresh_token", "id_token", "account_id"] {
        assert_eq!(
            export.get_path(&["tokens", key]),
            snapshot.get_path(&["tokens", key])
        );
    }
    assert_eq!(export.get("last_refresh"), snapshot.get("last_refresh"));
    assert_eq!(
        Json::parse_bytes(&f.store.read_snapshot("a@example.com").unwrap()).unwrap(),
        snapshot
    );
}

#[test]
fn native_import_review_and_commit() {
    let f = build_fixture("native-import", true, false);
    f.store
        .write_snapshot("a@example.com", &f.source_raw)
        .unwrap();
    let path = f.store.root().join("test.json");
    let account = make_auth("c@example.com", "ws-c", "sub-c", "user-c", "sample");
    let legacy = Json::object([(
        "accounts",
        Json::Array(vec![Json::parse_bytes(&account).unwrap()]),
    )]);
    fs::write(&path, legacy.to_bytes().unwrap()).unwrap();
    let mut ports = Ports::headless();
    ports.process = Box::new(FileChoice(path));
    let mut s = Service::with_ports(ports).with_store(f.store.clone());
    let review = rpc(&mut s, "credential_import_choose", &[]);
    assert!(!review.to_compact().unwrap().contains("refresh-sample"));
    assert_eq!(review.get("accounts").unwrap().as_array().unwrap().len(), 1);
    assert_eq!(
        rpc(&mut s, "credential_import_save", &[]).int_at("added"),
        Some(1)
    );
    assert_eq!(
        rpc(&mut s, "credential_import_save", &[]).bool_at("ok"),
        Some(false)
    );
    assert_eq!(f.store.read_accounts().unwrap().len(), 3);
}
#[test]
fn native_import_accepts_same_user_protected_snapshot() {
    let f = build_fixture("native-import-protected", true, false);
    let path = f.store.root().join("protected.json");
    let payload = make_auth("c@example.com", "ws-c", "sub-c", "user-c", "sample");
    fs::write(&path, Store::encrypt_credential(&payload).unwrap()).unwrap();
    let mut ports = Ports::headless();
    ports.process = Box::new(FileChoice(path));
    let mut service = Service::with_ports(ports).with_store(f.store.clone());
    let review = rpc(&mut service, "credential_import_choose", &[]);
    assert_eq!(review.get("accounts").unwrap().as_array().unwrap().len(), 1);
    assert!(!review.to_compact().unwrap().contains("refresh-sample"));
    let save = rpc(&mut service, "credential_import_save", &[]);
    assert_eq!(save.int_at("added"), Some(1));
    assert!(f
        .store
        .read_accounts()
        .unwrap()
        .contains(&"c@example.com".into()));
    let snapshot = f.store.read_snapshot("c@example.com").unwrap();
    assert_eq!(
        Json::parse_bytes(&snapshot).unwrap().str_at("last_refresh"),
        Some("2026-01-01T00:00:00Z")
    );
}

#[test]
fn native_otp_preview_and_confirmation() {
    let f = build_fixture("native-otp", true, false);
    f.store
        .write_snapshot("a@example.com", &f.source_raw)
        .unwrap();
    let mut s = Service::new().with_store(f.store.clone());
    let email = Json::from("a@example.com");
    let preview = rpc(
        &mut s,
        "authenticator_preview",
        &[Json::object([(
            "text",
            "otpauth://totp/OpenAI:a%40example.com?secret=JBSWY3DPEHPK3PXP&issuer=OpenAI".into(),
        )])],
    );
    assert!(!preview.to_compact().unwrap().contains("JBSWY"));
    let selected = Json::object([("id", "0".into()), ("email", email.clone())]);
    let payload = Json::object([
        ("token", preview.get("token").unwrap().clone()),
        ("selections", Json::Array(vec![selected])),
    ]);
    assert_eq!(
        rpc(
            &mut s,
            "authenticator_commit",
            std::slice::from_ref(&payload)
        )
        .int_at("imported"),
        Some(1)
    );
    assert_eq!(
        rpc(&mut s, "authenticator_commit", &[payload]).bool_at("ok"),
        Some(false)
    );
    let preview = rpc(
        &mut s,
        "mfa_preview",
        &[Json::object([
            ("email", email.clone()),
            ("secret", "JBSWY3DPEHPK3PXP".into()),
        ])],
    );
    assert_eq!(preview.str_at("code").unwrap().len(), 6);
    let mut p = Json::object([
        ("email", email),
        ("token", preview.get("token").unwrap().clone()),
    ]);
    assert_eq!(
        rpc(&mut s, "mfa_commit", &[p.clone()]).bool_at("ok"),
        Some(false)
    );
    p.set("confirmed", true.into());
    assert_eq!(rpc(&mut s, "mfa_commit", &[p]).bool_at("ok"), Some(true));
}
#[test]
fn native_location_rejects_arbitrary_folder_and_existing_files() {
    let dir = TestDir::new("setup");
    let exe = dir.path().join("ChatGPTnx.exe");
    fs::write(&exe, b"fixture").unwrap();
    let mut s = Service::for_setup(dir.path().to_owned(), exe);
    let target = dir.path().join("ChatGPTnx");
    let arg = Json::from(target.to_string_lossy().to_string());
    assert_eq!(
        rpc(&mut s, "install_location", &["invalid".into()]).bool_at("ok"),
        Some(false)
    );
    fs::create_dir(&target).unwrap();
    fs::write(target.join("existing"), b"preserve").unwrap();
    assert_eq!(
        rpc(&mut s, "install_location", &[arg]).bool_at("ok"),
        Some(false)
    );
    assert_eq!(fs::read(target.join("existing")).unwrap(), b"preserve");
    assert_eq!(
        rpc(&mut s, "keep_current_location", &[]).bool_at("ok"),
        Some(true)
    );
}

#[test]
fn relay_requires_fresh_matching_identity_and_respects_exclusion() {
    let f = build_fixture("relay-cache", true, false);
    let email = "b@example.com";
    let raw = f.store.read_snapshot(email).unwrap();
    let id = nx_desktop::vault_store::credential_identity_key(&raw, email).unwrap();
    for (key, age, excluded, expected) in [
        (Some(id.as_str()), 0, false, true),
        (None, 0, false, false),
        (Some("old"), 0, false, false),
        (Some(id.as_str()), 601, false, false),
        (Some(id.as_str()), 0, true, false),
    ] {
        let mut row=Json::parse(r#"{"email":"b@example.com","ok":true,"identity_verified":true,"allowed":true,"plan":"plus","windows":[{"duration_mins":300,"used":0,"resets_at":1700010000},{"duration_mins":10080,"used":0,"resets_at":1700600000}]}"#).unwrap();
        row.set("fetched_at", Json::Int(1700000000 - age));
        if let Some(k) = key {
            row.set("identity_key", k.into())
        }
        let settings = Json::object([(
            "auto_relay_excluded",
            Json::Array(if excluded { vec![email.into()] } else { vec![] }),
        )]);
        let state = Json::object([
            (
                "cache",
                Json::object([("accounts", Json::Array(vec![row]))]),
            ),
            ("settings", settings),
        ]);
        f.store
            .write_raw_private(&f.store.state_path(), &state.to_bytes().unwrap())
            .unwrap();
        let mut ports = Ports::headless();
        ports.clock = Box::new(FakeClock::new(1700000000));
        let service = Service::with_ports(ports).with_store(f.store.clone());
        assert_eq!(
            service.get_data(false).str_at("relay_email"),
            expected.then_some(email)
        );
    }
}
#[test]
fn native_usage_filters_stale_identity_and_deduplicates_rollouts() {
    let f = build_fixture("native-usage", true, false);
    f.store
        .write_snapshot("a@example.com", &f.source_raw)
        .unwrap();
    let id =
        nx_desktop::vault_store::credential_identity_key(&f.source_raw, "a@example.com").unwrap();
    let usage = Json::object([
        ("identity_key", id.into()),
        ("source", "account/usage/read".into()),
        ("ok", true.into()),
        (
            "summary",
            Json::object([("lifetimeTokens", "9007199254740993".into())]),
        ),
        (
            "dailyUsageBuckets",
            Json::Array(vec![Json::object([
                ("startDate", "2023-11-14".into()),
                ("tokens", 100.into()),
            ])]),
        ),
    ]);
    let state = Json::object([(
        "usage",
        Json::object([("a@example.com", usage.clone()), ("b@example.com", usage)]),
    )]);
    f.store
        .write_raw_private(&f.store.state_path(), &state.to_bytes().unwrap())
        .unwrap();
    let sessions = f.codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let line = r#"{"timestamp":"2023-11-14T22:13:20Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":145},"last_token_usage":{"input_tokens":40,"cached_input_tokens":30,"output_tokens":5,"total_tokens":45}}}}"#;
    fs::write(
        sessions.join("rollout-test.jsonl"),
        format!(
            "{}\n{}\n{line}\n{line}\n",
            r#"{"type":"session_meta","payload":{"user_id":"sub-source","account_id":"ws-source"}}"#,
            r#"{"timestamp":"2023-11-13T22:13:20Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":100},"last_token_usage":{"input_tokens":100,"total_tokens":100}}}}"#
        ),
    )
    .unwrap();
    let mut ports = Ports::headless();
    ports.clock = Box::new(FakeClock::new(1700000000));
    let mut s = Service::with_ports(ports).with_store(f.store.clone());
    let spec = nx_desktop::bridge::method_spec("read_usage_all").unwrap();
    let args = nx_desktop::bridge::resolve_arguments(spec, &["all".into()]).unwrap();
    assert_eq!(
        rpc(&mut s, "read_usage_all", &args)
            .get("period")
            .unwrap()
            .str_at("days"),
        Some("all")
    );
    assert_eq!(
        rpc(&mut s, "read_usage_all", &args)
            .get("period")
            .unwrap()
            .int_at("span_days"),
        Some(1)
    );
    let report = rpc(&mut s, "read_usage_all", &[1.into()]);
    assert_eq!(report.str_at("total_tokens"), Some("9007199254740993"));
    assert_eq!(
        report.get("period").unwrap().str_at("recorded_tokens"),
        Some("100")
    );
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let report = rpc(&mut s, "read_agent_usage", &[1.into()]);
        if report.bool_at("scanning") != Some(true) {
            assert_eq!(
                report
                    .get_path(&["stats", "codex", "tokens"])
                    .and_then(Json::as_str),
                Some("45")
            );
            break;
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    let scoped = rpc(
        &mut s,
        "read_agent_usage",
        &[1.into(), "codex".into(), "a@example.com".into()],
    );
    assert_eq!(
        scoped
            .get_path(&["stats", "codex", "tokens"])
            .and_then(Json::as_str),
        Some("45")
    );
    let other = rpc(
        &mut s,
        "read_agent_usage",
        &[1.into(), "codex".into(), "b@example.com".into()],
    );
    assert!(other.get_path(&["stats", "codex"]).is_none());
}
#[test]
fn native_import_rechecks_after_review() {
    let f = build_fixture("native-recheck", true, false);
    let raw = make_auth("c@example.com", "ws-c", "sub-c", "user-c", "sample");
    let path = f.store.root().join("test.json");
    fs::write(&path, &raw).unwrap();
    let mut ports = Ports::headless();
    ports.process = Box::new(FileChoice(path));
    let mut s = Service::with_ports(ports).with_store(f.store.clone());
    assert_eq!(
        rpc(&mut s, "credential_import_choose", &[]).bool_at("ok"),
        Some(true)
    );
    f.store.write_snapshot("c@example.com", &raw).unwrap();
    let fingerprint = f.store.snapshot_raw_fingerprint("c@example.com");
    assert_eq!(
        rpc(&mut s, "credential_import_save", &[]).bool_at("ok"),
        Some(false)
    );
    assert_eq!(
        f.store.snapshot_raw_fingerprint("c@example.com"),
        fingerprint
    );
    assert_eq!(
        rpc(&mut s, "credential_import_clear", &[]).bool_at("ok"),
        Some(true)
    );
}

#[test]
fn native_archive_replays_interrupted_move() {
    let f = build_fixture("journal-archive", true, false);
    let snapshot = f.store.snapshot_path("b@example.com").unwrap();
    let old = fs::read(&snapshot).unwrap();
    let removed = f.store.removed_dir().join("b@example.com.123.sample.json");
    fs::create_dir_all(f.store.removed_dir()).unwrap();
    let entry = |path: &Path, old: Json| {
        Json::object([
            (
                "path",
                path.strip_prefix(f.store.root())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
                    .into(),
            ),
            ("old", old),
        ])
    };
    let journal = Json::object([
        ("schema", 1.into()),
        (
            "entries",
            Json::Array(vec![
                entry(&removed, Json::Null),
                entry(&snapshot, base64::encode(&old).into()),
                entry(
                    f.store.order_path(),
                    base64::encode(&fs::read(f.store.order_path()).unwrap()).into(),
                ),
            ]),
        ),
    ]);
    let path = f.store.data_dir().join("transfer-transaction.json");
    f.store
        .write_raw_private(&path, &journal.to_bytes().unwrap())
        .unwrap();
    fs::rename(&snapshot, &removed).unwrap();
    write_accounts(&f.store, &["a@example.com"]);
    nx_desktop::vault_store::recover_transaction(&f.store).unwrap();
    assert!(fs::read(snapshot).unwrap() == old);
    assert!(!removed.exists() && !path.exists());
    assert_eq!(f.store.read_accounts().unwrap().len(), 2);
}

#[test]
fn pending_provider_switch_blocks_automatic_bot_send() {
    let f = ResumeFixture::new("provider-stage", false);
    f.switched_bot(false);
    f.retire_bot(10);
    f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.stagedTargetSelection',json_object('agent','antigravity'));");
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1700000000);
    let d = ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
    let opts = ResumeDispatchOptions::default();
    let result = d.poll_switched_bots("continue", &opts).unwrap();
    assert_eq!(result[0].reason.as_deref(), Some("orca_provider_changed"));
    assert!(cli.send_calls().is_empty());
}
#[test]
fn foreign_provider_receipt_retires_only_exact_operation() {
    let f = ResumeFixture::new("provider-receipt", false);
    f.switched_bot(false);
    f.retire_bot(10);
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1700000000);
    let d = ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
    let poll = || {
        d.poll_switched_bots("continue", &ResumeDispatchOptions::default())
            .unwrap()
    };
    assert!(matches!(poll()[0].status, DispatchStatus::Sent { .. }));
    insert_attempt(
        &f.db,
        &f.session_id,
        &f.epoch,
        &f.thread_id,
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "other-op",
        12,
    );
    f.db.exec("UPDATE journal_submission_attempts SET codex_thread_id=NULL,codex_turn_id=NULL,payload_json=json_object('targetSelection',json_object('agent','antigravity')) WHERE message_id='other-op'");
    assert!(matches!(poll()[0].status, DispatchStatus::Sent { .. }));
    f.db.exec("UPDATE journal_submission_attempts SET message_id='op-default' WHERE message_id='other-op'");
    assert_eq!(poll()[0].reason.as_deref(), Some("orca_provider_changed"));
    assert!(poll().is_empty());
    assert_eq!(cli.send_calls().len(), 1);
}
#[test]
fn retired_bot_recovers_across_contiguous_switches_only_with_exact_legacy_receipt() {
    for scenario in [
        "ok",
        "gap",
        "missing",
        "cancelled",
        "paused",
        "no_original",
        "wrong_order",
        "malformed",
        "equal",
    ] {
        let f = ResumeFixture::new("bot-legacy-chain", false);
        let commit = f.switched_bot(false);
        f.retire_bot(10);
        f.db.exec("UPDATE journal_submission_attempts SET ordinal=3 WHERE message_id='orig'");
        insert_attempt(
            &f.db,
            &f.session_id,
            &f.epoch,
            &f.thread_id,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "previous-op",
            10,
        );
        if scenario != "no_original" {
            insert_attempt(
                &f.db,
                &f.session_id,
                &f.epoch,
                &f.thread_id,
                "12345678-1234-1234-1234-123456789012",
                "old-origin",
                10,
            );
            f.db.exec(
                "UPDATE journal_submission_attempts SET ordinal=1 WHERE message_id='old-origin'",
            );
            if scenario == "wrong_order" {
                f.db.exec("UPDATE journal_submission_attempts SET ordinal=0 WHERE message_id='previous-op'");
            }
        }
        let mut store = ContinuationStore::open(&f.continuation_dir, 1700000000.).unwrap();
        store
            .transaction(1700000000., |s| -> Result<(), ContinuationError> {
                let mut old = s.work_rows().pop().unwrap();
                old.set("turn_id", "12345678-1234-1234-1234-123456789012".into());
                old.set("state", "failed".into());
                old.set("channel", "orca".into());
                old.set("unresolved", true.into());
                old.set("paused", (scenario == "paused").into());
                old.set(
                    "receipt",
                    Json::object([
                        ("request", "original-request".into()),
                        (
                            "operation",
                            if scenario == "missing" {
                                "absent"
                            } else {
                                "previous-op"
                            }
                            .into(),
                        ),
                        ("queued", false.into()),
                        (
                            "binding",
                            Json::object([
                                ("session", Json::from(&f.session_id)),
                                ("epoch", Json::from(&f.epoch)),
                                ("role", "local_bot_home".into()),
                                ("runtime", 10.into()),
                            ]),
                        ),
                    ]),
                );
                assert!(s.append(&mut old, AppendMode::Claim, 1700000000.)?);
                replace_work_row(s, &f.thread_id, old);
                let mut chain = nx_continuation::SwitchFact::from_switches(&s.data);
                let mut prior = chain[0].clone();
                prior.target = chain[0].origin.clone();
                prior.origin = "c@example.com".into();
                prior.operation_id = "prior".into();
                prior.commit_fence = if scenario == "equal" {
                    1700000000000
                } else {
                    commit - 2000
                };
                prior.switch_at = prior.commit_fence as f64 / 1000.;
                prior.enabled = scenario != "cancelled";
                prior.target_auth_sha = if scenario == "gap" {
                    "c".repeat(64)
                } else {
                    chain[0].origin_auth_sha.clone()
                };
                prior.origin_auth_sha = "d".repeat(64);
                chain.insert(0, prior);
                s.data.set(
                    "switches",
                    Json::Array({
                        let mut list: Vec<_> = chain.iter().map(|f| f.to_json()).collect();
                        if scenario == "malformed" {
                            list.insert(1, Json::Null)
                        }
                        list
                    }),
                );
                Ok(())
            })
            .unwrap();
        let reader = f.reader();
        let cli = FakeCli::new(&f.session_id, &f.epoch);
        let clock = FakeClock::new(1700000000);
        let d = ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
        let opts = ResumeDispatchOptions::default();
        let expected = usize::from(scenario == "ok");
        assert_eq!(
            d.discover_switched_bots(&opts).unwrap(),
            expected,
            "{scenario}"
        );
        d.poll_switched_bots("continue", &opts).unwrap();
        d.poll_switched_bots("continue", &opts).unwrap();
        assert_eq!(cli.send_calls().len(), expected, "{scenario}");
    }
}

#[test]
fn provider_change_during_last_placement_check_aborts_claim() {
    struct Flip<'a>(&'a FakeCli, &'a TestDb, std::cell::Cell<usize>);
    impl OrcaCliRunner for Flip<'_> {
        fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
            let result = self.0.run(args);
            if args.starts_with(&["agent", "show"]) {
                self.2.set(self.2.get() + 1);
                if self.2.get() == 2 {
                    self.1.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.stagedTargetSelection',json_object('agent','antigravity'));");
                }
            }
            result
        }
    }
    let f = ResumeFixture::new("provider-last", false);
    f.switched_bot(false);
    f.retire_bot(10);
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1700000000);
    let flip = Flip(&cli, &f.db, std::cell::Cell::new(0));
    let d = ResumeDispatcher::new(&reader, &flip, &clock, &f.continuation_dir, &f.codex_home);
    let outcomes = d
        .poll_switched_bots("continue", &ResumeDispatchOptions::default())
        .unwrap();
    assert_eq!(outcomes[0].reason.as_deref(), Some("orca_provider_changed"));
    assert!(cli.send_calls().is_empty());
}

#[test]
fn ordinary_bot_send_can_release_verified_old_process_without_duplicate() {
    check_lazy_handoff(false);
}
#[test]
fn lazy_handoff_cannot_credit_a_later_switch() {
    check_lazy_handoff(true);
}
fn check_lazy_handoff(superseded: bool) {
    let f = ResumeFixture::new("bot-lazy-handoff", false);
    let commit = f.switched_bot(true);
    let mut store = ContinuationStore::open(&f.continuation_dir, 1700000000.).unwrap();
    store
        .transaction(1700000000., |s| -> Result<(), ContinuationError> {
            s.data.set("work", Json::Object(vec![]));
            Ok(())
        })
        .unwrap();
    let reader = f.reader();
    let cli = FakeCli::new(&f.session_id, &f.epoch);
    let clock = FakeClock::new(1700000000);
    let d = ResumeDispatcher::new(&reader, &cli, &clock, &f.continuation_dir, &f.codex_home);
    let opts = ResumeDispatchOptions::default();
    assert_eq!(d.discover_switched_bots(&opts).unwrap(), 1);
    let poll = || d.poll_switched_bots("continue", &opts).unwrap();
    assert!(matches!(poll()[0].status, DispatchStatus::Sent { .. }));
    assert_eq!(cli.send_calls().len(), 1);
    insert_attempt(
        &f.db,
        &f.session_id,
        &f.epoch,
        &f.thread_id,
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "op-default",
        12,
    );
    f.db.exec(&format!("UPDATE journal_submission_attempts SET submitted_at={} WHERE message_id='op-default';UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.runtimeFence',12,'$.launchedAccount.fence',12)",commit+2));
    assert!(!poll()
        .iter()
        .any(|o| matches!(o.status, DispatchStatus::Done { .. })));
    f.db.exec(&format!("UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.ownerProcess.processStartTimeMs',{})",commit+1));
    if superseded {
        store
            .transaction(1700000000., |s| -> Result<(), ContinuationError> {
                let mut facts = nx_continuation::SwitchFact::from_switches(&s.data);
                let mut next = facts[0].clone();
                next.operation_id = "switch-2".into();
                next.commit_fence += 1;
                next.target = "c@example.com".into();
                facts.push(next);
                s.data.set(
                    "switches",
                    Json::Array(facts.iter().map(|f| f.to_json()).collect()),
                );
                Ok(())
            })
            .unwrap();
        assert!(matches!(poll()[0].status, DispatchStatus::Blocked { .. }));
        let row = read_work_row(&f.continuation_dir, &f.thread_id);
        assert_eq!(row.str_at("state"), Some("retired"));
        assert_eq!(
            row.str_at("linked"),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
    } else {
        assert!(matches!(poll()[0].status, DispatchStatus::Done { .. }));
    }
    assert!(poll().is_empty());
    assert_eq!(cli.send_calls().len(), 1);
}

#[test]
fn bot_only_limit_needs_recent_current_unclaimed_system_turn() {
    let f = ResumeFixture::new("bot-only-limit", false);
    let commit = f.switched_bot(true);
    let now = commit / 1000 + 5;
    let reader = f.reader();
    let mut ledger = ContinuationStore::open(&f.continuation_dir, now as f64).unwrap();
    let probe = |store: &ContinuationStore, time| {
        reader.orca_limit_trigger(&f.codex_home, store, time, &f.target_auth_sha, None)
    };
    f.db.exec(&format!("UPDATE journal_submission_attempts SET submitted_at={};UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.ownerProcess.processStartTimeMs',{});UPDATE journal_items SET payload_json=json_set(payload_json,'$.body.failure.usageLimit.resetsAt',{}) WHERE item_id='status1'",commit+2000,commit+1000,commit+600000));
    assert!(probe(&ledger, now).is_none());
    ledger.data.set("work", Json::Object(vec![]));
    let event = probe(&ledger, now).expect("Bot failure without desktop failure");
    assert_eq!(event.str_at("thread_id"), Some(f.thread_id.as_str()));
    assert_eq!(
        event.str_at("turn_id"),
        Some("fedcba98-7654-3210-fedc-ba9876543210")
    );
    assert!(probe(&ledger, now + 301).is_none());
    assert!(reader
        .orca_limit_trigger(&f.codex_home, &ledger, now, "wrong", None)
        .is_none());
    for change in [
        "'$.stagedTargetSelection.agent','antigravity'",
        "'$.usageLimitContinueCancel.turnItemId','turn1'",
        "'$.usageLimitContinue.state','waiting'",
        "'$.lease.runtimeFence',11",
        "'$.lease.ownerProcess.processStartTimeMs',1700000000000",
        "'$.lease.unreconciled',1",
    ] {
        f.db.exec(&format!("BEGIN;UPDATE agent_session_records SET record_json=json_set(record_json,{change});COMMIT;"));
        assert!(probe(&ledger, now).is_none(), "{change}");
        f.db.exec(&format!("UPDATE agent_session_records SET record_json=json_set(json_remove(record_json,'$.stagedTargetSelection','$.usageLimitContinueCancel','$.usageLimitContinue'),'$.lease.runtimeFence',10,'$.lease.ownerProcess.processStartTimeMs',{},'$.lease.unreconciled',json('false'))",commit+1000));
        assert_eq!(probe(&ledger, now), Some(event.clone()));
    }
    assert!(reader
        .orca_limit_trigger(
            &f.codex_home,
            &ledger,
            now,
            &f.target_auth_sha,
            Some("different")
        )
        .is_none());
    f.db.exec(&format!("ALTER TABLE journal_items ADD COLUMN turn_completed_at REAL;UPDATE journal_items SET turn_completed_at={} WHERE item_id='turn1'",commit+350000));
    assert!(probe(&ledger, now).is_none());
    assert!(probe(&ledger, now + 351).is_some());
    let profile = TestDb::open(&f.orca_root.join("profiles/alpha/profile-state.db"));
    profile.exec("UPDATE profile_state_documents SET payload=json_set(payload,'$[0].paused',json('true')) WHERE domain='bots'");
    assert!(probe(&ledger, now).is_none());
}

#[test]
fn orca_quota_signal_covers_chat_background_and_managed_worker() {
    let f = ResumeFixture::new("orca-quota-roles", false);
    let commit = f.switched_bot(true);
    let now = commit / 1000 + 5;
    let reader = f.reader();
    let mut ledger = ContinuationStore::open(&f.continuation_dir, now as f64).unwrap();
    ledger.data.set("work", Json::Object(vec![]));
    let probe = || reader.orca_limit_trigger(&f.codex_home, &ledger, now, &f.target_auth_sha, None);
    f.db.exec(&format!(
        "UPDATE journal_submission_attempts SET submitted_at={}; \
         UPDATE agent_session_records SET record_json=json_set(record_json,'$.lease.ownerProcess.processStartTimeMs',{}); \
         UPDATE journal_items SET payload_json=json_set(payload_json,'$.body.failure.usageLimit.resetsAt',{}) WHERE item_id='status1'",
        commit + 2000, commit + 1000, commit + 600_000,
    ));
    assert_eq!(probe().unwrap().str_at("orca_role"), Some("local_bot_home"));

    let profile = TestDb::open(&f.orca_root.join("profiles/alpha/profile-state.db"));
    profile.exec("UPDATE profile_state_documents SET payload='[]' WHERE domain='bots'");
    assert_eq!(probe().unwrap().str_at("orca_role"), Some("ordinary_chat"));

    f.db.exec(&format!(
        "DELETE FROM agent_session_tabs; INSERT INTO agent_session_background VALUES ({})",
        sql_text(&f.session_id),
    ));
    assert_eq!(probe().unwrap().str_at("orca_role"), Some("ordinary_chat"));

    write_orchestration(&f.orca_root, &f.session_id, "dispatched", None);
    f.db.exec(
        "UPDATE agent_session_records SET record_json=json_set(record_json,
        '$.usageLimitContinue.state','waiting','$.usageLimitContinue.turnItemId','turn1')",
    );
    let event = probe().unwrap();
    assert_eq!(event.str_at("orca_role"), Some("structworker"));
    assert_eq!(
        event.str_at("origin_auth_sha"),
        Some(f.target_auth_sha.as_str())
    );
    f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.launchedAccount.route','isolated')");
    assert!(probe().is_none());
    f.db.exec("UPDATE agent_session_records SET record_json=json_set(record_json,'$.launchedAccount.route','system',
        '$.launchedAccount.accountHome.path','C:/unrelated-codex-home')");
    assert!(probe().is_none());
}
