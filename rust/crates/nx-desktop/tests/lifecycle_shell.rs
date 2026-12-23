//! Focused offline tests for milestone C-2b-2a: lifecycle/CLI/location,
//! single-instance mutex, tray/geometry/DPI/focus/hotkey/autostart policy and
//! the WebView host origin/bridge security contract.

use nx_desktop::assets;
use nx_desktop::bridge::MAX_REQUEST_BYTES;
use nx_desktop::lifecycle::{
    self, AcquireOutcome, CliOptions, DuplicateAction, Environment, FileId, FileIdentitySource,
    LocationDecision, LocationIssue, LockAttempt, OnceStatus, RetryClock, SingleInstancePort,
};
use nx_desktop::panel_focus::{BlurLeases, BlurReason};
use nx_desktop::service::Service;
use nx_desktop::shell::{
    self, Appearance, AppearanceError, CloseAction, FocusGuardController, GuardObservation,
    HideReason, HotkeyError, HotkeyPort, HotkeyRegistration, HotkeySpec, HotkeysController,
    PanelView, Point, QuitAction, Rect, RegistryError, RegistryPort, RelayCandidate, ShellActivity,
    Size, TrayCallback, TrayCommand, TrayController, TrayIconData, TrayMenuAction, TrayPort,
    WindowMaterial, AUTOSTART_KEY, AUTOSTART_VALUE, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SET_VERSION,
    NIN_BALLOONUSERCLICK, TRAY_ICON_ID, TRAY_VERSION, WM_LBUTTONUP, WM_RBUTTONUP,
    WS_EX_APPWINDOW_EXT, WS_EX_TOOLWINDOW_EXT,
};
use nx_desktop::webview_host::{
    self, DocumentKind, DynamicWebView2Host, HostedDocument, IncomingWebMessage, NavigationAttempt,
    ResourceDecision, ResourceKind, ResourceRequest, SecurityDecision, WebViewConfig, WebViewError,
    WebViewHost, WebViewRuntime, SYNTHETIC_ORIGIN, SYNTHETIC_URL,
};
use nx_vault::json::Json;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "nx-desktop-c2b2a-{name}-{}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct FakeIdentity {
    ids: RefCell<HashMap<PathBuf, FileId>>,
}

impl FakeIdentity {
    fn map(&self, path: &Path, volume: u64, index: u64) {
        self.ids
            .borrow_mut()
            .insert(path.to_path_buf(), FileId { volume, index });
    }
}

impl FileIdentitySource for FakeIdentity {
    fn file_id(&self, path: &Path) -> Option<FileId> {
        self.ids.borrow().get(path).copied()
    }
}

struct FakeLock {
    outcomes: VecDeque<Result<LockAttempt<u32>, u32>>,
    default_acquired: bool,
    attempts: u32,
    closed_duplicates: u32,
    released: Vec<u32>,
}

impl FakeLock {
    fn new(outcomes: impl IntoIterator<Item = LockAttempt<u32>>) -> Self {
        Self {
            outcomes: outcomes.into_iter().map(Ok).collect(),
            default_acquired: false,
            attempts: 0,
            closed_duplicates: 0,
            released: Vec::new(),
        }
    }

    fn errors(outcomes: impl IntoIterator<Item = Result<LockAttempt<u32>, u32>>) -> Self {
        Self {
            outcomes: outcomes.into_iter().collect(),
            default_acquired: false,
            attempts: 0,
            closed_duplicates: 0,
            released: Vec::new(),
        }
    }
}

impl SingleInstancePort for FakeLock {
    type Handle = u32;

    fn try_create(&mut self) -> Result<LockAttempt<u32>, u32> {
        self.attempts += 1;
        match self.outcomes.pop_front() {
            Some(result) => match result {
                Ok(LockAttempt::AlreadyExists) => {
                    self.closed_duplicates += 1;
                    Ok(LockAttempt::AlreadyExists)
                }
                other => other,
            },
            None if self.default_acquired => Ok(LockAttempt::Acquired(77)),
            None => {
                self.closed_duplicates += 1;
                Ok(LockAttempt::AlreadyExists)
            }
        }
    }

    fn release(&mut self, handle: u32) {
        self.released.push(handle);
    }
}

#[derive(Default)]
struct FakeClock {
    now: u64,
    sleeps: Vec<u64>,
}

impl RetryClock for FakeClock {
    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.sleeps.push(ms);
        self.now += ms;
    }
}

#[derive(Default)]
struct FakeTraySignal {
    calls: u32,
    result: bool,
}

impl lifecycle::TraySignalPort for FakeTraySignal {
    fn signal_tray_open(&mut self) -> bool {
        self.calls += 1;
        self.result
    }
}

struct FakeRegistry {
    fail_set: bool,
    fail_delete: bool,
    writes: Vec<(String, String, String)>,
    deletes: Vec<(String, String)>,
}

impl FakeRegistry {
    fn ok() -> Self {
        Self {
            fail_set: false,
            fail_delete: false,
            writes: Vec::new(),
            deletes: Vec::new(),
        }
    }
}

impl RegistryPort for FakeRegistry {
    fn set_string(
        &mut self,
        key: &str,
        value_name: &str,
        value: &str,
    ) -> Result<(), RegistryError> {
        if self.fail_set {
            return Err(RegistryError::new("access denied"));
        }
        self.writes
            .push((key.to_owned(), value_name.to_owned(), value.to_owned()));
        Ok(())
    }

    fn delete_value(&mut self, key: &str, value_name: &str) -> Result<(), RegistryError> {
        if self.fail_delete {
            return Err(RegistryError::new("access denied"));
        }
        self.deletes.push((key.to_owned(), value_name.to_owned()));
        Ok(())
    }
}

struct RecordingTray {
    events: Vec<(TrayCommand, TrayIconData)>,
    add_results: VecDeque<bool>,
    modify_results: VecDeque<bool>,
    version_result: bool,
    delete_result: bool,
    icon: Option<usize>,
}

impl RecordingTray {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            add_results: VecDeque::new(),
            modify_results: VecDeque::new(),
            version_result: true,
            delete_result: true,
            icon: Some(0x1001),
        }
    }

    fn with_icon(icon: Option<usize>) -> Self {
        Self {
            icon,
            ..Self::new()
        }
    }
}

impl TrayPort for RecordingTray {
    fn notify_icon(&mut self, command: TrayCommand, data: &TrayIconData) -> bool {
        self.events.push((command, data.clone()));
        match command {
            TrayCommand::Add => self.add_results.pop_front().unwrap_or(true),
            TrayCommand::Modify => self.modify_results.pop_front().unwrap_or(true),
            TrayCommand::SetVersion => self.version_result,
            TrayCommand::Delete => self.delete_result,
        }
    }

    fn icon_handle(&mut self) -> Option<usize> {
        self.icon
    }
}

struct RecordingHotkeys {
    registered: Vec<(i32, HotkeySpec)>,
    fail_ids: Vec<i32>,
    unregistered: Vec<i32>,
}

impl RecordingHotkeys {
    fn new() -> Self {
        Self {
            registered: Vec::new(),
            fail_ids: Vec::new(),
            unregistered: Vec::new(),
        }
    }
}

impl HotkeyPort for RecordingHotkeys {
    fn register(&mut self, id: i32, spec: HotkeySpec) -> bool {
        self.registered.push((id, spec));
        !self.fail_ids.contains(&id)
    }

    fn unregister(&mut self, id: i32) {
        self.unregistered.push(id);
    }
}

struct RecordingHost {
    configs: Vec<WebViewConfig>,
    documents: Vec<(u64, HostedDocument)>,
    scripts: Vec<String>,
    destroyed: u32,
}

impl RecordingHost {
    fn new() -> Self {
        Self {
            configs: Vec::new(),
            documents: Vec::new(),
            scripts: Vec::new(),
            destroyed: 0,
        }
    }
}

impl WebViewHost for RecordingHost {
    fn create(&mut self, config: &WebViewConfig) -> Result<(), WebViewError> {
        self.configs.push(config.clone());
        Ok(())
    }

    fn load(&mut self, generation: u64, document: &HostedDocument) -> Result<(), WebViewError> {
        self.documents.push((generation, document.clone()));
        Ok(())
    }

    fn run_script(&mut self, script: &str) -> Result<(), WebViewError> {
        self.scripts.push(script.to_owned());
        Ok(())
    }

    fn destroy(&mut self) -> Result<(), WebViewError> {
        self.destroyed += 1;
        Ok(())
    }
}

fn environment(exe_dir: &Path, env_home: Option<&Path>, show: bool) -> Environment {
    Environment {
        chatgptnx_home: env_home.map(Path::to_path_buf),
        chatgptnx_show: show,
        exe_dir: exe_dir.to_path_buf(),
    }
}

fn parse(args: &[&str]) -> Result<CliOptions, lifecycle::CliError> {
    let owned: Vec<String> = args.iter().map(|value| (*value).to_owned()).collect();
    lifecycle::parse_cli(&owned)
}

fn write_marker(root: &Path, document: &Json) {
    fs::write(
        root.join(lifecycle::LOCATION_MARKER),
        document.to_compact().expect("marker json"),
    )
    .expect("write marker");
}

fn write_moved_to(root: &Path, target: &Path) {
    fs::write(
        root.join(lifecycle::LOCATION_MARKER),
        Json::object([("moved_to", Json::from(target.to_string_lossy().to_string()))])
            .to_compact()
            .expect("marker json"),
    )
    .expect("write marker");
}

fn obs(now_ms: u64) -> GuardObservation {
    GuardObservation {
        now_ms,
        ..GuardObservation::default()
    }
}

#[test]
fn cli_flag_and_env_root_priority() {
    let home_flag = PathBuf::from(r"C:\flag-home");
    let home_env = PathBuf::from(r"C:\env-home");
    let exe_dir = PathBuf::from(r"C:\exe-dir");

    let parsed =
        parse(&["--home", r"C:\flag-home", "--once", "--launcher-pid", "42"]).expect("parse");
    assert!(parsed.once);
    assert_eq!(parsed.home.as_deref(), Some(home_flag.as_path()));
    assert_eq!(parsed.launcher_pid, Some(42));
    assert_eq!(
        lifecycle::resolve_root(&parsed, &environment(&exe_dir, Some(&home_env), false)),
        home_flag
    );

    let no_home = parse(&["--home=C:\\inline-home"]).expect("inline value");
    assert_eq!(no_home.home.as_deref(), Some(Path::new(r"C:\inline-home")));

    let env_only = parse(&[]).expect("empty flags");
    assert_eq!(
        lifecycle::resolve_root(&env_only, &environment(&exe_dir, Some(&home_env), true)),
        home_env
    );
    let exe_only = environment(&exe_dir, None, false);
    assert_eq!(lifecycle::resolve_root(&env_only, &exe_only), exe_dir);
    let show_env = Environment {
        chatgptnx_home: None,
        chatgptnx_show: true,
        exe_dir: exe_dir.clone(),
    };
    assert!(show_env.chatgptnx_show);

    let update = parse(&["--update-ack", "ack.json", "--update-token", "token"]).expect("update");
    assert!(update.is_internal_mode());
    assert!(matches!(
        update.mode(false),
        lifecycle::StartupMode::UpdateAck { .. }
    ));
    let runtime = parse(&["--runtime-check-report", "report.json"]).expect("runtime");
    assert!(runtime.is_internal_mode());
    assert!(matches!(
        runtime.mode(false),
        lifecycle::StartupMode::RuntimeCheck { .. }
    ));
    let relay = parse(&[
        "--home",
        "h",
        "--selfcheck-report",
        "r",
        "--acceptance-relay",
        "thread",
    ])
    .expect("relay");
    assert!(relay.is_internal_mode());
    let locate = parse(&[
        "--home",
        "h",
        "--selfcheck-report",
        "r",
        "--locate-task",
        "target",
    ])
    .expect("locate");
    assert!(locate.is_internal_mode());

    assert!(parse(&["--update-ack", "ack.json"]).is_err());
    assert!(parse(&["--update-token", "token"]).is_err());
    assert!(parse(&["--acceptance-relay", "thread"]).is_err());
    assert!(parse(&["--locate-task", "target", "--home", "h"]).is_err());
    assert!(parse(&["--location-setup", "--home", "h"]).is_err());
    assert!(parse(&["--once", "--bogus"]).is_err());

    let setup =
        parse(&["--location-setup", "--home", "h", "--location-root", "r"]).expect("setup flags");
    let setup_mode = setup.mode(false);
    assert_eq!(setup_mode, lifecycle::StartupMode::LocationSetup);
    assert!(!setup_mode.starts_remote_control());
    let uninstall = parse(&["--uninstall"]).expect("uninstall").mode(false);
    assert_eq!(uninstall, lifecycle::StartupMode::Uninstall);
    assert!(!uninstall.starts_remote_control());
    let desktop = parse(&[]).expect("desktop").mode(true);
    assert_eq!(desktop, lifecycle::StartupMode::Desktop { show: true });
    assert!(desktop.starts_remote_control());
}

#[test]
fn once_in_setup_fails_on_stderr_and_initialized_prints_only_status() {
    let temp = TempDir::new("once");
    let root = temp.path().join("home");
    fs::create_dir_all(&root).unwrap();
    let env = environment(temp.path(), None, false);
    let identity = FakeIdentity::default();
    let options = parse(&["--once", "--home", root.to_str().unwrap()]).expect("once");
    let mut lock = FakeLock::new([]);
    let mut clock = FakeClock::default();
    let outcome = lifecycle::run_once(
        &options,
        &env,
        None,
        &identity,
        &mut lock,
        &mut clock,
        || OnceStatus {
            account_count: 99,
            current_account_detected: true,
        },
    );
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.setup_required);
    assert!(outcome.stdout.is_empty());
    assert!(!outcome.stderr.is_empty());
    assert!(outcome.status.is_none());
    assert_eq!(lock.attempts, 0);

    // Corrupt marker is also setup-required even if _data exists.
    fs::create_dir_all(root.join("_data")).unwrap();
    fs::write(root.join(lifecycle::LOCATION_MARKER), "{broken").unwrap();
    let mut lock = FakeLock::new([]);
    let mut clock = FakeClock::default();
    let corrupt = lifecycle::run_once(
        &options,
        &env,
        None,
        &identity,
        &mut lock,
        &mut clock,
        || OnceStatus {
            account_count: 0,
            current_account_detected: false,
        },
    );
    assert_eq!(corrupt.exit_code, 1);
    assert!(corrupt.setup_required);
    assert!(corrupt.stderr.contains("位置设置不完整"));
    assert_eq!(lock.attempts, 0);

    // Initialized mode prints exactly the three-field status and releases lock.
    write_marker(&root, &Json::object(Vec::<(String, Json)>::new()));
    let mut lock = FakeLock::new([LockAttempt::Acquired(7)]);
    let mut clock = FakeClock::default();
    let initialized = lifecycle::run_once(
        &options,
        &env,
        None,
        &identity,
        &mut lock,
        &mut clock,
        || OnceStatus {
            account_count: 3,
            current_account_detected: true,
        },
    );
    assert_eq!(initialized.exit_code, 0);
    assert!(!initialized.setup_required);
    assert!(initialized.stderr.is_empty());
    assert_eq!(initialized.stdout.lines().count(), 1);
    let parsed = Json::parse(initialized.stdout.trim_end()).expect("once json");
    let entries = parsed.as_object().expect("object");
    assert_eq!(entries.len(), 3);
    assert_eq!(
        parsed.get("version").and_then(Json::as_str),
        Some(assets::PRODUCT_VERSION)
    );
    assert_eq!(parsed.get("account_count").and_then(Json::as_i64), Some(3));
    assert_eq!(
        parsed
            .get("current_account_detected")
            .and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(lock.attempts, 1);
    assert_eq!(lock.released, vec![7]);
}

#[test]
fn location_marker_corruption_self_reference_and_loop_detection() {
    let temp = TempDir::new("location");
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let identity = FakeIdentity::default();

    let missing = lifecycle::evaluate_location(&root, None, &identity);
    assert!(missing.setup_required());
    assert!(!missing.broken);
    assert_eq!(missing.issue, Some(LocationIssue::Missing));

    fs::create_dir_all(root.join("_data")).unwrap();
    let initialized = lifecycle::evaluate_location(&root, None, &identity);
    assert!(!initialized.setup_required());
    assert!(matches!(initialized.decision, LocationDecision::Run { .. }));

    let plain_root = temp.path().join("plain");
    fs::create_dir_all(&plain_root).unwrap();
    write_marker(&plain_root, &Json::object(Vec::<(String, Json)>::new()));
    let plain = lifecycle::evaluate_location(&plain_root, None, &identity);
    assert!(!plain.setup_required());
    assert!(plain.exists);

    for (name, raw) in [
        ("invalid-json", "{not json"),
        ("not-object", "[]"),
        ("empty-moved", r#"{"moved_to":""}"#),
        ("relative-moved", r#"{"moved_to":"relative/path"}"#),
        ("number-moved", r#"{"moved_to":5}"#),
    ] {
        let folder = temp.path().join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(lifecycle::LOCATION_MARKER), raw).unwrap();
        let result = lifecycle::evaluate_location(&folder, None, &identity);
        assert!(result.setup_required(), "{name}");
        assert!(result.broken, "{name}");
        assert_eq!(result.issue, Some(LocationIssue::Invalid), "{name}");
    }

    let missing_target = temp.path().join("missing-target");
    let target_without_exe = temp.path().join("no-exe");
    fs::create_dir_all(&missing_target).unwrap();
    fs::create_dir_all(&target_without_exe).unwrap();
    write_moved_to(&missing_target, &target_without_exe);
    let result = lifecycle::evaluate_location(&missing_target, None, &identity);
    assert!(result.setup_required());
    assert_eq!(result.issue, Some(LocationIssue::MissingTarget));

    // A redirect back to the same folder spelling is a self-reference.
    let self_root = temp.path().join("self");
    fs::create_dir_all(&self_root).unwrap();
    write_moved_to(&self_root, &self_root);
    let result = lifecycle::evaluate_location(&self_root, None, &identity);
    assert!(result.setup_required());
    assert_eq!(result.issue, Some(LocationIssue::SelfRedirect));

    // Different spelling but the same executable file identity is a loop.
    let alias_root = temp.path().join("alias-root");
    let alias_target = temp.path().join("alias-target");
    fs::create_dir_all(&alias_root).unwrap();
    fs::create_dir_all(&alias_target).unwrap();
    let current_exe = alias_root.join("chatgptnx.exe");
    let target_exe = alias_target.join("ChatGPTnx.exe");
    fs::write(&current_exe, b"same binary").unwrap();
    fs::write(&target_exe, b"same binary").unwrap();
    write_moved_to(&alias_root, &alias_target);
    identity.map(&current_exe, 1, 100);
    identity.map(&target_exe, 1, 100);
    let result = lifecycle::evaluate_location(&alias_root, Some(&current_exe), &identity);
    assert!(result.setup_required());
    assert_eq!(result.issue, Some(LocationIssue::SelfRedirect));

    // Folder identity alias (junction/8.3/SUBST spelling) is also rejected.
    let folder_alias = temp.path().join("folder-alias");
    let folder_target = temp.path().join("folder-target");
    fs::create_dir_all(&folder_alias).unwrap();
    fs::create_dir_all(&folder_target).unwrap();
    fs::write(folder_target.join("ChatGPTnx.exe"), b"other").unwrap();
    write_moved_to(&folder_alias, &folder_target);
    identity.map(&folder_alias, 2, 200);
    identity.map(&folder_target, 2, 200);
    let result = lifecycle::evaluate_location(&folder_alias, None, &identity);
    assert!(result.setup_required());
    assert_eq!(result.issue, Some(LocationIssue::SelfRedirect));

    // A redirect chain that returns to its origin is never accepted.
    let chain_a = temp.path().join("chain-a");
    let chain_b = temp.path().join("chain-b");
    fs::create_dir_all(&chain_a).unwrap();
    fs::create_dir_all(&chain_b).unwrap();
    fs::write(chain_a.join("ChatGPTnx.exe"), b"a").unwrap();
    fs::write(chain_b.join("ChatGPTnx.exe"), b"b").unwrap();
    write_moved_to(&chain_a, &chain_b);
    write_moved_to(&chain_b, &chain_a);
    let result = lifecycle::evaluate_location(&chain_a, None, &identity);
    assert!(result.setup_required());
    assert!(matches!(
        result.issue,
        Some(LocationIssue::Loop | LocationIssue::SelfRedirect)
    ));

    // A valid redirect to another installed executable resolves to that path.
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(destination.join("ChatGPTnx.exe"), b"installed").unwrap();
    write_moved_to(&source, &destination);
    let result = lifecycle::evaluate_location(&source, None, &identity);
    assert!(!result.setup_required());
    assert_eq!(
        result.decision,
        LocationDecision::Redirect {
            executable: destination.join("ChatGPTnx.exe")
        }
    );

    // Internal modes bypass the outer location gate even with a corrupt marker.
    let internal_root = temp.path().join("internal");
    fs::create_dir_all(&internal_root).unwrap();
    fs::write(internal_root.join(lifecycle::LOCATION_MARKER), "{bad").unwrap();
    let internal = parse(&["--runtime-check-report", "report.json"]).expect("internal");
    let result = lifecycle::resolve_startup_location(&internal, &internal_root, None, &identity);
    assert!(result.bypassed);
    assert!(matches!(result.decision, LocationDecision::Run { .. }));
}

#[test]
fn single_instance_retry_budget_once_no_wait_and_duplicate_actions() {
    let mut lock = FakeLock::new([
        LockAttempt::AlreadyExists,
        LockAttempt::AlreadyExists,
        LockAttempt::AlreadyExists,
        LockAttempt::Acquired(11),
    ]);
    let mut clock = FakeClock::default();
    let outcome =
        lifecycle::acquire_single_instance_wait(&mut lock, &mut clock, 5_000).expect("acquire");
    match outcome {
        AcquireOutcome::Acquired {
            handle,
            attempts,
            waited_ms,
        } => {
            assert_eq!(handle, 11);
            assert_eq!(attempts, 4);
            assert_eq!(waited_ms, 150);
        }
        AcquireOutcome::Busy { .. } => panic!("must acquire"),
    }
    assert_eq!(lock.closed_duplicates, 3);
    assert_eq!(clock.sleeps, vec![50, 50, 50]);

    // Five seconds of 50 ms retries: 101 attempts, 100 sleeps, then busy.
    let mut exhausted = FakeLock::new([]);
    let mut clock = FakeClock::default();
    let outcome = lifecycle::acquire_single_instance_wait(&mut exhausted, &mut clock, 5_000)
        .expect("acquire");
    match outcome {
        AcquireOutcome::Busy {
            attempts,
            waited_ms,
        } => {
            assert_eq!(attempts, 101);
            assert_eq!(waited_ms, 5_000);
        }
        AcquireOutcome::Acquired { .. } => panic!("must be busy"),
    }
    assert_eq!(clock.sleeps.len(), 100);
    assert!(clock.sleeps.iter().all(|delay| *delay == 50));
    assert_eq!(exhausted.closed_duplicates, 101);

    // --once never waits: one attempt, zero sleeps.
    let once = parse(&["--once"]).expect("once");
    let mut busy = FakeLock::new([]);
    let mut clock = FakeClock::default();
    let outcome =
        lifecycle::acquire_single_instance(&mut busy, &mut clock, &once).expect("once acquire");
    assert!(matches!(
        outcome,
        AcquireOutcome::Busy {
            attempts: 1,
            waited_ms: 0
        }
    ));
    assert!(clock.sleeps.is_empty());

    let error = lifecycle::acquire_single_instance(
        &mut FakeLock::errors([Err(5)]),
        &mut FakeClock::default(),
        &once,
    );
    assert_eq!(error, Err(5));

    let temp = TempDir::new("duplicate");
    let root = temp.path().join("root");
    fs::create_dir_all(root.join("_data")).unwrap();
    let mut signal = FakeTraySignal {
        result: true,
        ..FakeTraySignal::default()
    };
    let normal = parse(&["--home", root.to_str().unwrap()]).expect("normal");
    let outcome =
        lifecycle::handle_duplicate_launch(&root, &normal, &mut signal).expect("duplicate");
    assert_eq!(outcome.action, DuplicateAction::OpenTray);
    assert!(outcome.tray_signaled);
    assert_eq!(signal.calls, 1);

    let once_duplicate = parse(&["--once"]).expect("once");
    let outcome = lifecycle::handle_duplicate_launch(&root, &once_duplicate, &mut signal)
        .expect("once duplicate");
    assert_eq!(outcome.action, DuplicateAction::OnceAlreadyRunning);
    assert!(!outcome.tray_signaled);
    assert_eq!(signal.calls, 1);

    let uninstall = parse(&["--uninstall"]).expect("uninstall");
    let outcome = lifecycle::handle_duplicate_launch(&root, &uninstall, &mut signal)
        .expect("uninstall duplicate");
    assert_eq!(outcome.action, DuplicateAction::WriteUninstallRequest);
    assert!(outcome.uninstall_written);
    let request = root.join("_data").join(lifecycle::UNINSTALL_REQUEST);
    assert_eq!(fs::read_to_string(&request).unwrap(), "{}");
    let leftovers: Vec<_> = fs::read_dir(root.join("_data"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 1);

    // Without _data there is no directory to create or request to write.
    let empty_root = temp.path().join("empty-root");
    fs::create_dir_all(&empty_root).unwrap();
    assert_eq!(lifecycle::write_uninstall_request(&empty_root), Ok(false));
    assert!(!empty_root.join("_data").exists());
}

#[test]
fn dpi_scaling_and_multi_monitor_tray_placement() {
    for dpi in [96u32, 120, 144, 192] {
        assert_eq!(
            shell::physical_size(PanelView::Home, dpi),
            shell::physical_size(PanelView::Workspace, dpi)
        );
    }
    assert_eq!(
        shell::physical_size(PanelView::Home, 96),
        Size {
            width: 312,
            height: 458
        }
    );
    assert_eq!(
        shell::physical_size(PanelView::Workspace, 120),
        Size {
            width: 390,
            height: 572
        }
    );
    assert_eq!(
        shell::physical_size(PanelView::Home, 144),
        Size {
            width: 468,
            height: 687
        }
    );
    assert_eq!(
        shell::physical_size(PanelView::Home, 192),
        Size {
            width: 624,
            height: 916
        }
    );
    assert_eq!(
        shell::physical_min_size(120),
        Size {
            width: 375,
            height: 120
        }
    );
    assert_eq!(
        shell::physical_min_size(192),
        Size {
            width: 600,
            height: 192
        }
    );

    // Bottom taskbar.
    let icon = Rect::new(1800, 1040, 1824, 1064);
    let work = Rect::new(0, 0, 1920, 1040);
    let monitor = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
        shell::popup_position(
            icon,
            work,
            monitor,
            Size {
                width: 312,
                height: 458
            },
            8,
            8
        ),
        Point { x: 1600, y: 574 }
    );

    // Top taskbar: 8 px gap plus 8 px work-area margin.
    let icon = Rect::new(100, 10, 124, 34);
    let work = Rect::new(0, 40, 1920, 1080);
    let monitor = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
        shell::popup_position(
            icon,
            work,
            monitor,
            Size {
                width: 312,
                height: 458
            },
            8,
            8
        ),
        Point { x: 8, y: 48 }
    );

    // Left taskbar.
    let icon = Rect::new(10, 500, 34, 524);
    let work = Rect::new(60, 0, 1920, 1080);
    let monitor = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
        shell::popup_position(
            icon,
            work,
            monitor,
            Size {
                width: 312,
                height: 458
            },
            8,
            8
        ),
        Point { x: 68, y: 283 }
    );

    // Right taskbar.
    let icon = Rect::new(1880, 500, 1904, 524);
    let work = Rect::new(0, 0, 1860, 1080);
    let monitor = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
        shell::popup_position(
            icon,
            work,
            monitor,
            Size {
                width: 312,
                height: 458
            },
            8,
            8
        ),
        Point { x: 1540, y: 283 }
    );

    // Secondary monitor to the left of the primary (negative coordinates).
    let icon = Rect::new(-120, 1040, -96, 1064);
    let work = Rect::new(-1920, 0, 0, 1040);
    let monitor = Rect::new(-1920, 0, 0, 1080);
    assert_eq!(
        shell::popup_position(
            icon,
            work,
            monitor,
            Size {
                width: 312,
                height: 458
            },
            8,
            8
        ),
        Point { x: -320, y: 574 }
    );

    // DPI-scaled placement at 125% with a bottom taskbar.
    let placed = shell::place_at_tray(
        Some(Rect::new(1800, 1040, 1824, 1064)),
        Point { x: 0, y: 0 },
        Rect::new(0, 0, 1920, 1040),
        Rect::new(0, 0, 1920, 1080),
        PanelView::Home,
        120,
    );
    assert_eq!(placed, Rect::new(1522, 460, 1912, 1032));

    // Tool window style clears WS_EX_APPWINDOW and sets WS_EX_TOOLWINDOW.
    let styled = shell::tool_window_ex_style(WS_EX_APPWINDOW_EXT | 0x10);
    assert_eq!(styled & WS_EX_TOOLWINDOW_EXT, WS_EX_TOOLWINDOW_EXT);
    assert_eq!(styled & WS_EX_APPWINDOW_EXT, 0);
    assert_eq!(styled & 0x10, 0x10);
}

#[test]
fn tray_registration_taskbar_readd_menu_and_callbacks() {
    let mut tray = TrayController::new(RecordingTray::new(), 1234, TRAY_ICON_ID, "ChatGPTnx");
    assert!(tray.register());
    assert!(tray.registered());
    assert!(tray.version_set());
    assert!(!tray.retry_pending());
    assert_eq!(tray.port().events.len(), 2);
    assert_eq!(tray.port().events[0].0, TrayCommand::Add);
    assert_eq!(
        tray.port().events[0].1.flags,
        NIF_MESSAGE | NIF_ICON | NIF_TIP
    );
    assert_eq!(tray.port().events[0].1.h_icon, Some(0x1001));
    assert!(tray.port().events.iter().all(|(_, data)| {
        data.flags & NIF_ICON == 0 || data.h_icon.is_some_and(|handle| handle != 0)
    }));
    assert_eq!(
        tray.port().events[0].1.callback_message,
        shell::WM_TRAYCALLBACK
    );
    assert_eq!(tray.port().events[1].0, TrayCommand::SetVersion);
    assert_eq!(tray.port().events[1].1.version, TRAY_VERSION);
    assert_eq!(TrayCommand::Add.as_u32(), NIM_ADD);
    assert_eq!(TrayCommand::Modify.as_u32(), NIM_MODIFY);
    assert_eq!(TrayCommand::Delete.as_u32(), NIM_DELETE);
    assert_eq!(TrayCommand::SetVersion.as_u32(), NIM_SET_VERSION);

    let long_title = "x".repeat(200);
    assert!(tray.update_tip(&long_title));
    let last = &tray.port().events.last().unwrap().1;
    assert_eq!(last.flags, NIF_TIP | NIF_SHOWTIP);
    assert_eq!(last.tip.chars().count(), 127);
    assert_eq!(tray.tip().chars().count(), 127);

    assert!(tray.notify("hello", "ChatGPTnx"));
    let last = &tray.port().events.last().unwrap().1;
    assert_eq!(last.flags, shell::NIF_INFO | NIF_SHOWTIP);
    assert_eq!(last.info.as_deref(), Some("hello"));
    assert_eq!(last.info_title.as_deref(), Some("ChatGPTnx"));

    // TaskbarCreated re-adds the icon; if Add fails it falls back to Modify.
    tray.port_mut().add_results.push_back(false);
    let before = tray.port().events.len();
    assert!(tray.taskbar_created());
    assert_eq!(tray.taskbar_readds(), 1);
    assert_eq!(tray.port().events[before].0, TrayCommand::Add);
    assert_eq!(tray.port().events[before + 1].0, TrayCommand::Modify);
    assert_eq!(tray.port().events[before + 2].0, TrayCommand::SetVersion);

    assert_eq!(tray.handle_callback(WM_LBUTTONUP), TrayCallback::LeftClick);
    assert_eq!(tray.handle_callback(WM_RBUTTONUP), TrayCallback::RightClick);
    assert_eq!(
        tray.handle_callback(NIN_BALLOONUSERCLICK),
        TrayCallback::BalloonClick
    );
    assert_eq!(
        tray.handle_callback(shell::NIN_BALLOONTIMEOUT),
        TrayCallback::None
    );

    assert!(tray.destroy());
    assert!(!tray.registered());
    assert!(!tray.version_set());
    assert_eq!(tray.port().events.last().unwrap().0, TrayCommand::Delete);

    // A failed registration marks retry-pending and succeeds on retry.
    let mut failing = TrayController::new(RecordingTray::new(), 1234, TRAY_ICON_ID, "ChatGPTnx");
    failing.port_mut().add_results.extend([false, false]);
    failing.port_mut().modify_results.extend([false]);
    assert!(!failing.register());
    assert!(!failing.registered());
    assert!(failing.retry_pending());
    assert!(failing.retry_registration());
    assert!(failing.registered());
    assert!(!failing.retry_pending());

    // Tray menu: next account disabled when busy or missing, autostart checked.
    let candidate = RelayCandidate {
        email: "alice@example.invalid".to_owned(),
        alias: None,
    };
    let menu = shell::tray_menu(Some(&candidate), false, true);
    assert_eq!(menu.len(), 3);
    assert_eq!(menu[0].label, "下一棒 · alice");
    assert!(menu[0].enabled);
    assert_eq!(
        menu[0].action,
        TrayMenuAction::Relay(Some("alice@example.invalid".to_owned()))
    );
    assert!(menu[1].checked);
    assert_eq!(menu[1].action, TrayMenuAction::ToggleAutostart);
    assert_eq!(menu[2].action, TrayMenuAction::Quit);

    let busy = shell::tray_menu(Some(&candidate), true, false);
    assert!(!busy[0].enabled);
    assert!(!busy[1].checked);
    let aliased = RelayCandidate {
        email: "bob@example.invalid".to_owned(),
        alias: Some("Bob".to_owned()),
    };
    assert_eq!(
        shell::tray_menu(Some(&aliased), false, false)[0].label,
        "下一棒 · Bob"
    );
    let none = shell::tray_menu(None, false, false);
    assert_eq!(none[0].label, "下一棒");
    assert!(!none[0].enabled);
    assert_eq!(none[0].action, TrayMenuAction::Relay(None));
}

#[test]
fn focus_guard_150ms_race_and_protection() {
    let leases = BlurLeases::default();
    let mut guard = FocusGuardController::with_blur_leases(leases.clone());
    assert!(!guard.visible());
    guard.show(0);
    assert!(guard.visible());
    let generation = guard.display_generation();

    // Normal 150 ms confirmation.
    assert!(guard.arm_blur(&obs(1_000)));
    let pending = guard.pending_hide().expect("pending");
    assert_eq!(pending.due_ms, 1_150);
    assert!(!guard.confirm_hide(&obs(1_149)));
    assert!(guard.pending_hide().is_some());
    assert!(guard.confirm_hide(&obs(1_150)));
    assert!(!guard.visible());
    assert_eq!(guard.last_hide_reason(), Some(HideReason::Outside));
    assert_eq!(guard.hide_count(), 1);
    assert!(guard.display_generation() > generation);

    // A show() during the delay invalidates the pending hide.
    guard.show(2_000);
    assert!(guard.arm_blur(&obs(2_000)));
    guard.show(2_010);
    assert!(guard.pending_hide().is_none());
    assert!(!guard.confirm_hide(&obs(2_200)));
    assert!(guard.visible());

    // A newer guard revision makes the armed confirmation stale.
    guard.show(3_000);
    assert!(guard.arm_blur(&obs(3_000)));
    assert!(guard.update_focus_guard(false, false, 1, false));
    assert!(!guard.confirm_hide(&obs(3_200)));
    assert!(guard.visible());
    // Stale/duplicate revisions do not overwrite state.
    assert!(!guard.update_focus_guard(true, true, 1, true));
    assert!(!guard.update_focus_guard(true, true, 0, true));
    assert_eq!(guard.focus_guard().revision, 1);
    assert!(!guard.focus_guard().add_account_open);

    // Cursor over the tray cancels the hide.
    guard.show(4_000);
    assert!(guard.arm_blur(&obs(4_000)));
    let mut observation = obs(4_160);
    observation.cursor_over_tray = true;
    assert!(!guard.confirm_hide(&observation));
    assert!(guard.visible());

    // Foreground returning to our window cancels the hide.
    assert!(guard.arm_blur(&obs(4_160)));
    let mut observation = obs(4_320);
    observation.foreground_is_ours = true;
    assert!(!guard.confirm_hide(&observation));
    assert!(guard.visible());

    // Switching, login, dialog and setup are protected at arm and confirm.
    for reason in [
        BlurReason::Switch,
        BlurReason::Login,
        BlurReason::NativeDialog,
        BlurReason::Setup,
    ] {
        guard.show(5_000);
        let lease = leases.acquire(reason);
        assert!(!guard.arm_blur(&obs(5_000)));
        assert!(guard.pending_hide().is_none());
        drop(lease);
        assert!(guard.arm_blur(&obs(5_000)));
        let lease = leases.acquire(reason);
        assert!(!guard.confirm_hide(&obs(5_200)));
        drop(lease);
        assert!(guard.arm_blur(&obs(5_300)));
        drop(leases.acquire(reason));
        assert!(!guard.confirm_hide(&obs(5_500)));
        assert!(guard.visible());
    }

    // remote_open guards both arming and confirmation through revision change.
    guard.show(6_000);
    assert!(guard.update_focus_guard(false, false, 2, true));
    assert!(!guard.arm_blur(&obs(6_000)));
    assert!(guard.focus_guard().remote_open);
    assert!(guard.hide(HideReason::User));
    guard.show(6_100);
    assert!(guard.arm_blur(&obs(6_100)));
    assert!(guard.update_focus_guard(false, false, 3, false));
    assert!(!guard.confirm_hide(&obs(6_300)));

    // add_account_open / credentials_expanded guard; credentials also topmost.
    guard.show(7_000);
    assert!(guard.update_focus_guard(true, false, 4, false));
    assert!(!guard.arm_blur(&obs(7_000)));
    guard.show(7_100);
    assert!(guard.update_focus_guard(false, true, 5, false));
    assert!(guard.topmost_requested());
    assert!(!guard.arm_blur(&obs(7_100)));

    // Hide clears visible guard flags (revision stays monotonic).
    assert!(guard.hide(HideReason::User));
    let state = guard.focus_guard();
    assert_eq!(state.revision, 5);
    assert!(!state.add_account_open);
    assert!(!state.credentials_expanded);
    assert!(!state.remote_open);
    // Updates while hidden do not retain pressed flags.
    assert!(guard.update_focus_guard(true, true, 6, true));
    let state = guard.focus_guard();
    assert!(!state.add_account_open);
    assert!(!state.credentials_expanded);
    assert!(!state.remote_open);

    // Setup ignores automatic hides; explicit user hide also defers to close guard.
    guard.show(8_000);
    let setup = leases.acquire(BlurReason::Setup);
    assert!(!guard.request_hide(HideReason::Blur));
    assert!(!guard.request_hide(HideReason::User));
    assert!(guard.visible());
    drop(setup);
    assert!(guard.request_hide(HideReason::User));
    assert!(!guard.visible());
    // Tray left-click toggles visibility.
    assert!(guard.toggle(&obs(9_000)));
    assert!(guard.visible());
    assert!(!guard.toggle(&obs(9_100)));
    assert!(!guard.visible());
}

#[test]
fn close_quit_veto_and_autostart_failure_does_not_mutate_setting() {
    let normal = ShellActivity::default();
    assert_eq!(shell::on_window_close(normal), CloseAction::Hide);
    assert_eq!(shell::on_quit_request(normal), QuitAction::Proceed);
    assert_eq!(
        shell::SHUTDOWN_STEPS,
        [
            "stop_polling",
            "unregister_hotkeys",
            "delete_tray",
            "destroy_window",
            "close_remote",
            "release_lock"
        ]
    );

    let setup = ShellActivity {
        setup_active: true,
        ..ShellActivity::default()
    };
    assert_eq!(shell::on_window_close(setup), CloseAction::Exit);
    let setup_busy = ShellActivity {
        setup_active: true,
        setup_transaction: true,
        ..ShellActivity::default()
    };
    assert_eq!(shell::on_window_close(setup_busy), CloseAction::Veto);
    assert_eq!(
        shell::on_quit_request(setup_busy),
        QuitAction::VetoTransaction
    );
    assert_eq!(
        shell::on_quit_request(ShellActivity {
            busy: true,
            ..ShellActivity::default()
        }),
        QuitAction::RefuseBusy
    );
    assert_eq!(
        shell::on_quit_request(ShellActivity {
            login_active: true,
            ..ShellActivity::default()
        }),
        QuitAction::RefuseLogin
    );

    // Autostart success writes the quoted full exe, then flips the setting.
    let mut registry = FakeRegistry::ok();
    let mut setting = false;
    let executable = Path::new(r"C:\Apps\ChatGPTnx\ChatGPTnx.exe");
    let result = shell::set_autostart(&mut registry, executable, true, &mut setting);
    assert!(result.ok);
    assert!(result.setting_changed);
    assert!(setting);
    assert_eq!(
        registry.writes,
        vec![(
            AUTOSTART_KEY.to_owned(),
            AUTOSTART_VALUE.to_owned(),
            r#""C:\Apps\ChatGPTnx\ChatGPTnx.exe""#.to_owned()
        )]
    );

    let result = shell::set_autostart(&mut registry, executable, false, &mut setting);
    assert!(result.ok);
    assert!(result.setting_changed);
    assert!(!setting);
    assert_eq!(
        registry.deletes,
        vec![(AUTOSTART_KEY.to_owned(), AUTOSTART_VALUE.to_owned())]
    );

    // Registry failure leaves the setting untouched and reports the error.
    let mut failing = FakeRegistry {
        fail_set: true,
        fail_delete: true,
        ..FakeRegistry::ok()
    };
    let mut setting = false;
    let result = shell::set_autostart(&mut failing, executable, true, &mut setting);
    assert!(!result.ok);
    assert!(!result.setting_changed);
    assert!(!setting);
    assert!(result
        .error
        .as_deref()
        .unwrap()
        .contains("开机自启设置失败"));
    assert!(failing.writes.is_empty());

    let mut setting = true;
    let result = shell::set_autostart(&mut failing, executable, false, &mut setting);
    assert!(!result.ok);
    assert!(!result.setting_changed);
    assert!(setting);
    assert!(failing.deletes.is_empty());
}

#[test]
fn appearance_validation_and_hotkey_registration_results() {
    for (appearance, material) in [
        ("light", "glass"),
        ("dark", "glass"),
        ("light", "solid"),
        ("dark", "solid"),
    ] {
        let parsed = shell::validate_appearance(appearance, material).expect("valid");
        assert_eq!(parsed.appearance.as_str(), appearance);
        assert_eq!(parsed.material.as_str(), material);
    }
    assert_eq!(
        shell::validate_appearance("system", "glass"),
        Err(AppearanceError::InvalidAppearance)
    );
    assert_eq!(
        shell::validate_appearance("light", "opaque"),
        Err(AppearanceError::InvalidMaterial)
    );
    assert_eq!(Appearance::parse("dark"), Some(Appearance::Dark));
    assert_eq!(WindowMaterial::parse("solid"), Some(WindowMaterial::Solid));

    let spec = shell::parse_hotkey("ctrl+alt+1").expect("hotkey");
    assert_eq!(
        spec,
        HotkeySpec {
            modifiers: MOD_NOREPEAT | MOD_CONTROL | MOD_ALT,
            virtual_key: u32::from(b'1')
        }
    );
    assert_eq!(
        shell::parse_hotkey("shift+ctrl+a").expect("hotkey"),
        HotkeySpec {
            modifiers: MOD_NOREPEAT | MOD_SHIFT | MOD_CONTROL,
            virtual_key: u32::from(b'A')
        }
    );
    assert_eq!(
        shell::parse_hotkey("F12").expect("function key"),
        HotkeySpec {
            modifiers: MOD_NOREPEAT,
            virtual_key: 0x7B
        }
    );
    assert_eq!(shell::parse_hotkey(""), Err(HotkeyError::Empty));
    assert_eq!(shell::parse_hotkey("ctrl+"), Err(HotkeyError::EmptyPart));
    assert_eq!(
        shell::parse_hotkey("meta+a"),
        Err(HotkeyError::UnknownModifier("meta".to_owned()))
    );
    assert_eq!(
        shell::parse_hotkey("ctrl+ctrl+a"),
        Err(HotkeyError::DuplicateModifier)
    );
    assert_eq!(
        shell::parse_hotkey("ctrl+ab"),
        Err(HotkeyError::UnsupportedKey("ab".to_owned()))
    );

    let mut port = RecordingHotkeys::new();
    port.fail_ids.push(2);
    let mut hotkeys = HotkeysController::new(port);
    let assignments = vec![
        ("alice@example.invalid".to_owned(), "ctrl+alt+1".to_owned()),
        ("bob@example.invalid".to_owned(), "ctrl+shift+a".to_owned()),
        ("ignored@example.invalid".to_owned(), String::new()),
    ];
    let report: Vec<HotkeyRegistration> = hotkeys.configure(&assignments);
    assert_eq!(report.len(), 2);
    assert_eq!(report[0].id, 1);
    assert!(report[0].registered);
    assert_eq!(report[1].id, 2);
    assert!(!report[1].registered);
    assert_eq!(hotkeys.email_for_id(1), Some("alice@example.invalid"));
    assert_eq!(hotkeys.email_for_id(2), None);
    assert_eq!(hotkeys.is_registered("bob@example.invalid"), Some(false));
    assert_eq!(hotkeys.port().registered.len(), 2);
    let registered_calls = hotkeys.port().registered.len();

    // Identical assignments do not re-register.
    let repeated = hotkeys.configure(&assignments);
    assert_eq!(repeated.len(), 2);
    assert_eq!(hotkeys.port().registered.len(), registered_calls);

    // Changed assignments unregister old ids and track the new result.
    hotkeys.port_mut().fail_ids.clear();
    let changed = hotkeys.configure(&[("bob@example.invalid".to_owned(), "ctrl+alt+2".to_owned())]);
    assert_eq!(hotkeys.port().unregistered, vec![1]);
    assert_eq!(changed.len(), 1);
    assert!(changed[0].registered);
    assert_eq!(hotkeys.email_for_id(1), Some("bob@example.invalid"));

    hotkeys.close();
    assert_eq!(hotkeys.port().unregistered, vec![1, 1]);
    assert!(hotkeys
        .registrations()
        .iter()
        .all(|binding| !binding.registered));
}

#[test]
fn webview_policy_origin_navigation_subframe_popup_and_remote_resources() {
    let config = WebViewConfig::default();
    assert_eq!(config.origin, SYNTHETIC_ORIGIN);
    assert_eq!((config.width, config.height), (312, 458));
    assert_eq!((config.min_width, config.min_height), (300, 96));
    assert!(config.hidden && config.private_mode && !config.debug);
    assert!(config.frameless && !config.shadow && !config.resizable);
    assert!(config.topmost && !config.transparent && !config.easy_drag);
    webview_host::validate_webview_config(&config).expect("secure defaults");
    let mut bad = config.clone();
    bad.origin = "https://example.com".to_owned();
    assert_eq!(
        webview_host::validate_webview_config(&bad)
            .err()
            .map(|error| error.code),
        Some("invalid_config")
    );
    let mut bad = config.clone();
    bad.debug = true;
    assert!(webview_host::validate_webview_config(&bad).is_err());
    let mut bad = config.clone();
    bad.private_mode = false;
    assert!(webview_host::validate_webview_config(&bad).is_err());
    let mut bad = config.clone();
    bad.resizable = true;
    assert!(webview_host::validate_webview_config(&bad).is_err());

    for url in [
        SYNTHETIC_URL.to_owned(),
        "https://panel.invalid/index.html".to_owned(),
        "https://PANEL.INVALID/".to_owned(),
    ] {
        assert_eq!(
            webview_host::evaluate_navigation(&NavigationAttempt::MainFrame { url }),
            SecurityDecision::AllowDesktopDocument
        );
    }
    for url in [
        "https://example.com/".to_owned(),
        "http://panel.invalid/".to_owned(),
        "https://panel.invalid.evil/".to_owned(),
        "https://panel.invalid:443/".to_owned(),
        "https://user@panel.invalid/".to_owned(),
        "https://panel.invalid/?q=1".to_owned(),
        "file:///C:/Windows/win.ini".to_owned(),
        "javascript:alert(1)".to_owned(),
        "data:text/html,hi".to_owned(),
        "https://panel.invalid/other".to_owned(),
    ] {
        assert_eq!(
            webview_host::evaluate_navigation(&NavigationAttempt::MainFrame { url }),
            SecurityDecision::Deny("external_navigation_rejected")
        );
    }
    assert_eq!(
        webview_host::evaluate_navigation(&NavigationAttempt::Subframe {
            url: SYNTHETIC_URL.to_owned()
        }),
        SecurityDecision::Deny("subframe_rejected")
    );
    assert_eq!(
        webview_host::evaluate_navigation(&NavigationAttempt::NewWindow {
            url: SYNTHETIC_URL.to_owned()
        }),
        SecurityDecision::Deny("popup_rejected")
    );
    assert_eq!(
        webview_host::evaluate_navigation(&NavigationAttempt::Download {
            url: SYNTHETIC_URL.to_owned()
        }),
        SecurityDecision::Deny("download_rejected")
    );
    assert_eq!(
        webview_host::evaluate_navigation(&NavigationAttempt::Permission {
            name: "clipboard-read".to_owned()
        }),
        SecurityDecision::Deny("permission_rejected")
    );

    let desktop = ResourceRequest {
        url: SYNTHETIC_URL.to_owned(),
        kind: ResourceKind::Document,
        is_main_frame: true,
    };
    assert_eq!(
        webview_host::evaluate_resource_request(&desktop),
        ResourceDecision::ServeDesktop
    );
    let subframe = ResourceRequest {
        url: SYNTHETIC_URL.to_owned(),
        kind: ResourceKind::Document,
        is_main_frame: false,
    };
    assert_eq!(
        webview_host::evaluate_resource_request(&subframe),
        ResourceDecision::Deny("subframe_rejected")
    );
    let script = ResourceRequest {
        url: "https://cdn.example.com/app.js".to_owned(),
        kind: ResourceKind::Script,
        is_main_frame: true,
    };
    assert_eq!(
        webview_host::evaluate_resource_request(&script),
        ResourceDecision::Deny("remote_resource_rejected")
    );
    let external = ResourceRequest {
        url: "https://example.com/".to_owned(),
        kind: ResourceKind::Document,
        is_main_frame: true,
    };
    assert_eq!(
        webview_host::evaluate_resource_request(&external),
        ResourceDecision::Deny("external_navigation_rejected")
    );
    let other_synthetic = ResourceRequest {
        url: "https://panel.invalid/app.js".to_owned(),
        kind: ResourceKind::Document,
        is_main_frame: true,
    };
    assert_eq!(
        webview_host::evaluate_resource_request(&other_synthetic),
        ResourceDecision::Deny("not_found")
    );
}

#[test]
fn desktop_gets_bridge_adapter_and_mobile_assets_never_do() {
    let response = webview_host::desktop_response(None);
    assert_eq!(response.kind, DocumentKind::Desktop);
    assert_eq!(response.url, SYNTHETIC_URL);
    assert_eq!(response.status, 200);
    let html = String::from_utf8(response.body).expect("utf8");
    assert!(html.contains(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER));
    assert!(html.contains("window.pywebview"));
    assert!(html.contains("pywebviewready"));
    assert!(!html.contains("window.NX_SETUP="));
    assert!(html.contains("</script></head>"));

    let setup = Json::object([("first_run", Json::Bool(true))]);
    let with_setup = webview_host::desktop_response(Some(&setup));
    let html = String::from_utf8(with_setup.body).expect("utf8");
    assert!(html.contains("window.NX_SETUP="));
    assert!(html.find("window.NX_SETUP=") < html.find("window.NX_CONFIG="));
    assert_eq!(
        html.matches(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER)
            .count(),
        1
    );

    for asset in assets::mobile_assets() {
        let response = webview_host::mobile_response(asset.name).expect("mobile response");
        assert_eq!(response.kind, DocumentKind::Mobile);
        assert_eq!(response.body, asset.bytes);
        assert!(response.url.starts_with("/remote-mobile/"));
        let text = String::from_utf8_lossy(&response.body);
        assert!(
            !text.contains(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER),
            "{} must not receive adapter",
            asset.name
        );
        assert!(!text.contains("window.pywebview"), "{}", asset.name);
        let body = String::from_utf8_lossy(&response.body);
        assert!(!body.contains("nx-bridge-adapter-v1"), "{}", asset.name);
    }
    assert!(webview_host::mobile_response("missing.js").is_none());
}

#[test]
fn webview_web_message_checks_origin_generation_allowlist_types_size_and_destroy() {
    let mut runtime = WebViewRuntime::new(RecordingHost::new(), Service::new());
    let config = WebViewConfig::default();
    runtime.create(&config).expect("create");
    let first = runtime.navigate_desktop(None).expect("desktop");
    assert_eq!(runtime.document(), Some(DocumentKind::Desktop));
    let generation = runtime.generation();
    assert_eq!(runtime.host().configs.len(), 1);
    assert_eq!(runtime.host().documents.len(), 1);
    assert_eq!(runtime.host().documents[0].0, generation);
    assert_eq!(runtime.host().documents[0].1.kind, DocumentKind::Desktop);
    assert_eq!(
        String::from_utf8_lossy(&runtime.host().documents[0].1.body)
            .matches(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER)
            .count(),
        1
    );
    assert_eq!(
        runtime.serve_resource(&ResourceRequest {
            url: SYNTHETIC_URL.to_owned(),
            kind: ResourceKind::Document,
            is_main_frame: true,
        }),
        ResourceDecision::ServeDesktop
    );

    let valid = IncomingWebMessage {
        origin: SYNTHETIC_ORIGIN.to_owned(),
        is_main_frame: true,
        document_kind: DocumentKind::Desktop,
        navigation_generation: generation,
        payload: br#"{"id":"1","method":"get_data","args":[]}"#.to_vec(),
    };
    let reply = runtime.dispatch_web_message(&valid);
    assert_eq!(reply.error_code(), None);
    let json = reply.json().expect("json");
    assert_eq!(json.get("id").and_then(Json::as_str), Some("1"));
    assert!(json.get("result").is_some());
    assert!(
        String::from_utf8_lossy(&first.body).contains(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER)
    );

    let wrong_origin = IncomingWebMessage {
        origin: "https://panel.invalid.evil".to_owned(),
        ..valid.clone()
    };
    assert_eq!(
        runtime.dispatch_web_message(&wrong_origin).error_code(),
        Some("origin_rejected".to_owned())
    );
    let subframe = IncomingWebMessage {
        is_main_frame: false,
        ..valid.clone()
    };
    assert_eq!(
        runtime.dispatch_web_message(&subframe).error_code(),
        Some("subframe_rejected".to_owned())
    );
    let unknown = IncomingWebMessage {
        payload: br#"{"id":"2","method":"not_a_method","args":[]}"#.to_vec(),
        ..valid.clone()
    };
    assert_eq!(
        runtime.dispatch_web_message(&unknown).error_code(),
        Some("unknown_method".to_owned())
    );
    let bad_type = IncomingWebMessage {
        payload: br#"{"id":"3","method":"set_panel_focus_guard","args":["yes",false,1,false]}"#
            .to_vec(),
        ..valid.clone()
    };
    assert_eq!(
        runtime.dispatch_web_message(&bad_type).error_code(),
        Some("invalid_argument_type".to_owned())
    );
    let oversized = IncomingWebMessage {
        payload: vec![b'x'; MAX_REQUEST_BYTES + 1],
        ..valid.clone()
    };
    assert_eq!(
        runtime.dispatch_web_message(&oversized).error_code(),
        Some("request_too_large".to_owned())
    );

    // A newer navigation generation rejects messages from the old document.
    runtime.navigate_desktop(None).expect("reload");
    let stale = runtime.dispatch_web_message(&valid);
    assert_eq!(stale.error_code(), Some("stale_navigation".to_owned()));

    // Mobile documents never accept bridge messages.
    let mobile = runtime.load_mobile("index.html").expect("mobile load");
    assert_eq!(runtime.document(), Some(DocumentKind::Mobile));
    let mobile_text = String::from_utf8_lossy(&mobile.body);
    assert!(!mobile_text.contains(nx_desktop::bridge::BRIDGE_ADAPTER_MARKER));
    assert!(!mobile_text.contains("window.pywebview"));
    let current_generation = runtime.generation();
    let mobile_doc_record = runtime.host().documents.last().expect("mobile doc");
    assert_eq!(mobile_doc_record.0, current_generation);
    assert_eq!(mobile_doc_record.1.kind, DocumentKind::Mobile);
    let mobile_message = IncomingWebMessage {
        origin: SYNTHETIC_ORIGIN.to_owned(),
        is_main_frame: true,
        document_kind: DocumentKind::Mobile,
        navigation_generation: current_generation,
        payload: br#"{"id":"4","method":"get_data","args":[]}"#.to_vec(),
    };
    assert_eq!(
        runtime.dispatch_web_message(&mobile_message).error_code(),
        Some("wrong_document".to_owned())
    );

    // Pending Promises are rejected on destroy and the host is torn down.
    runtime.register_pending("nx-1");
    runtime.register_pending("nx-2");
    assert!(runtime.complete_pending("nx-1"));
    assert!(!runtime.complete_pending("nx-missing"));
    let report = runtime.destroy();
    assert!(!report.already_destroyed);
    assert_eq!(report.rejected_promises, vec!["nx-2".to_owned()]);
    assert!(report.destroy_script_ran);
    assert!(report.host_destroyed);
    assert_eq!(runtime.host().destroyed, 1);
    assert!(runtime.host().scripts[0].contains("__nxBridgeDestroy"));
    assert!(runtime.destroy().already_destroyed);
    let destroyed = IncomingWebMessage {
        origin: SYNTHETIC_ORIGIN.to_owned(),
        is_main_frame: true,
        document_kind: DocumentKind::Desktop,
        navigation_generation: current_generation,
        payload: br#"{"id":"5","method":"get_data","args":[]}"#.to_vec(),
    };
    assert_eq!(
        runtime.dispatch_web_message(&destroyed).error_code(),
        Some("bridge_destroyed".to_owned())
    );
}

#[test]
fn dynamic_webview_loader_reports_explicit_webview2_unavailable() {
    let host = DynamicWebView2Host::with_loader_name("nx-missing-webview2-loader-xyz.dll");
    assert!(!host.probe().loader_present);
    assert_eq!(host.loader_name(), "nx-missing-webview2-loader-xyz.dll");
    let mut host = host;
    let error = host
        .create(&WebViewConfig::default())
        .expect_err("must be unavailable");
    assert_eq!(error.code, "webview2_unavailable");
    assert!(error.detail.contains("nx-missing-webview2-loader-xyz.dll"));
    assert_eq!(
        host.load(
            1,
            &HostedDocument {
                kind: DocumentKind::Desktop,
                url: SYNTHETIC_URL.to_owned(),
                content_type: "text/html; charset=utf-8",
                body: Vec::new(),
            }
        )
        .expect_err("load unavailable")
        .code,
        "webview2_unavailable"
    );

    let loader = webview_host::DynamicWebView2Loader::new("nx-missing-webview2-loader-xyz.dll");
    assert_eq!(loader.library_name(), "nx-missing-webview2-loader-xyz.dll");
    assert!(!loader.probe().loader_present);
    let default_host = DynamicWebView2Host::new();
    assert_eq!(
        default_host.loader_name(),
        webview_host::WEBVIEW2_LOADER_DLL
    );
}

#[test]
fn no_args_launch_routes_through_lifecycle_setup_and_host_path() {
    let temp = TempDir::new("no-args-routing");
    let root = temp.path().join("home");
    fs::create_dir_all(&root).unwrap();
    let env = environment(&root, Some(&root), false);
    let options = parse(&[]).expect("empty args parse as a normal desktop launch");
    assert!(!options.help);
    assert!(!options.version);
    assert!(!options.bridge_check);
    assert!(!options.once);
    assert_eq!(lifecycle::resolve_root(&options, &env), root);
    let identity = FakeIdentity::default();

    let location = lifecycle::resolve_startup_location(&options, &root, None, &identity);
    assert!(location.setup_required());
    match lifecycle::startup_route(&options, &location, env.chatgptnx_show) {
        lifecycle::StartupRoute::SetupRequired { broken, mode } => {
            assert!(!broken);
            assert_eq!(mode, lifecycle::StartupMode::LocationSetup);
            assert!(!mode.starts_remote_control());
        }
        other => panic!("no-args must route to setup, got {other:?}"),
    }

    fs::create_dir_all(root.join("_data")).unwrap();
    let location = lifecycle::resolve_startup_location(&options, &root, None, &identity);
    assert!(!location.setup_required());
    match lifecycle::startup_route(&options, &location, true) {
        lifecycle::StartupRoute::Launch { mode } => {
            assert_eq!(mode, lifecycle::StartupMode::Desktop { show: true });
            assert!(mode.starts_remote_control());
        }
        other => panic!("initialized no-args must launch desktop, got {other:?}"),
    }
}

#[test]
fn redirect_is_honored_and_once_home_avoids_false_self_reference() {
    let temp = TempDir::new("redirect-honored");
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    let destination_exe = destination.join("ChatGPTnx.exe");
    fs::write(&destination_exe, b"installed").unwrap();
    write_moved_to(&source, &destination);
    let identity = FakeIdentity::default();

    // Normal startup resolves the redirect before any single-instance lock.
    let desktop_options = parse(&["--home", source.to_str().unwrap()]).expect("desktop parse");
    let location = lifecycle::resolve_startup_location(&desktop_options, &source, None, &identity);
    assert_eq!(
        location.decision,
        LocationDecision::Redirect {
            executable: destination_exe.clone()
        }
    );
    match lifecycle::startup_route(&desktop_options, &location, false) {
        lifecycle::StartupRoute::Redirect { executable } => {
            assert_eq!(executable, destination_exe);
        }
        other => panic!("valid redirect must be honored, got {other:?}"),
    }

    // --once returns the redirect target instead of locking the source folder.
    let raw_args = vec![
        "--once".to_owned(),
        "--home".to_owned(),
        source.to_string_lossy().into_owned(),
        "--launcher-pid".to_owned(),
        "42".to_owned(),
    ];
    let options = lifecycle::parse_cli(&raw_args).expect("once parse");
    let env = environment(&source, Some(&source), false);
    let mut lock = FakeLock::new([]);
    let mut clock = FakeClock::default();
    let outcome = lifecycle::run_once(
        &options,
        &env,
        None,
        &identity,
        &mut lock,
        &mut clock,
        || OnceStatus {
            account_count: 0,
            current_account_detected: false,
        },
    );
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.redirect.as_deref(), Some(destination_exe.as_path()));
    assert_eq!(lock.attempts, 0);

    // The redirected process receives the effective home, not the old one.
    let rewritten =
        lifecycle::redirect_launch_args(&raw_args, &destination_exe).expect("rewritten args");
    let parsed = lifecycle::parse_cli(&rewritten).expect("rewritten parse");
    assert!(parsed.once);
    assert_eq!(parsed.home.as_deref(), Some(destination.as_path()));
    assert_eq!(parsed.launcher_pid, Some(42));
    let source_text = source.to_string_lossy().into_owned();
    assert!(!rewritten.iter().any(|arg| arg == &source_text));

    fs::create_dir_all(destination.join("_data")).unwrap();
    let stale_env = environment(&source, Some(&source), false);
    let target_root = lifecycle::resolve_root(&parsed, &stale_env);
    assert_eq!(target_root, destination);
    let target_location = lifecycle::resolve_startup_location(
        &parsed,
        &target_root,
        Some(&destination_exe),
        &identity,
    );
    assert!(!target_location.setup_required());
    assert_ne!(target_location.issue, Some(LocationIssue::SelfRedirect));
    assert!(matches!(
        target_location.decision,
        LocationDecision::Run { .. }
    ));
    let mut target_lock = FakeLock::new([LockAttempt::Acquired(9)]);
    let mut target_clock = FakeClock::default();
    let target_outcome = lifecycle::run_once(
        &parsed,
        &stale_env,
        Some(&destination_exe),
        &identity,
        &mut target_lock,
        &mut target_clock,
        || OnceStatus {
            account_count: 1,
            current_account_detected: true,
        },
    );
    assert_eq!(target_outcome.exit_code, 0);
    assert!(!target_outcome.setup_required);
    assert!(target_outcome.redirect.is_none());
    assert_eq!(target_outcome.stdout.lines().count(), 1);

    // Inline --home spelling is rewritten the same way.
    let inline = vec![
        format!("--home={}", source.to_string_lossy()),
        "--once".to_owned(),
    ];
    let rewritten =
        lifecycle::redirect_launch_args(&inline, &destination_exe).expect("inline rewritten args");
    let parsed = lifecycle::parse_cli(&rewritten).expect("inline parse");
    assert_eq!(parsed.home.as_deref(), Some(destination.as_path()));
}

#[test]
fn tray_icon_flag_is_never_set_with_a_null_handle() {
    assert_eq!(
        shell::tray_icon_flags(NIF_MESSAGE | NIF_ICON | NIF_TIP, None),
        NIF_MESSAGE | NIF_TIP
    );
    assert_eq!(
        shell::tray_icon_flags(NIF_MESSAGE | NIF_ICON | NIF_TIP, Some(0)),
        NIF_MESSAGE | NIF_TIP
    );
    assert_eq!(
        shell::tray_icon_flags(NIF_MESSAGE | NIF_ICON | NIF_TIP, Some(0x2002)),
        NIF_MESSAGE | NIF_ICON | NIF_TIP
    );

    for missing_icon in [None, Some(0)] {
        let mut tray = TrayController::new(
            RecordingTray::with_icon(missing_icon),
            1234,
            TRAY_ICON_ID,
            "ChatGPTnx",
        );
        assert!(tray.register());
        assert!(tray.port().events.iter().all(|(_, data)| {
            (data.flags & NIF_ICON == 0 && data.h_icon.is_none())
                || data.h_icon.is_some_and(|handle| handle != 0)
        }));
        let add = &tray.port().events[0].1;
        assert_eq!(add.flags & NIF_ICON, 0);
        assert_eq!(add.h_icon, None);
    }

    #[cfg(windows)]
    {
        let mut port = shell::Win32TrayPort;
        let handle = TrayPort::icon_handle(&mut port);
        assert!(handle.is_some_and(|value| value != 0));
        #[link(name = "user32")]
        extern "system" {
            fn LoadIconW(instance: usize, name: usize) -> usize;
        }
        // SAFETY: IDI_APPLICATION is the shared Windows placeholder, never the NX mark.
        let placeholder = unsafe { LoadIconW(0, 32512) };
        assert_ne!(handle, Some(placeholder));
    }
}

#[test]
fn tray_observation_timestamp_is_nonzero_and_monotonic() {
    let first = shell::observation_now_ms();
    let second = shell::observation_now_ms();
    assert!(first > 0);
    assert!(second >= first);

    let rect = Rect::new(10, 20, 30, 40);
    let observation = shell::tray_observation(1234, rect, Point { x: 15, y: 25 }, 5678, first);
    assert_eq!(observation.now_ms, first);
    assert!(observation.now_ms > 0);
    assert!(observation.cursor_over_tray);
    assert!(!observation.foreground_is_ours);
    let foreground = shell::tray_observation(1234, rect, Point { x: 0, y: 0 }, 1234, second);
    assert!(foreground.foreground_is_ours);
    assert!(!foreground.cursor_over_tray);
}
