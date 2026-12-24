//! Isolated and default-browser-reuse Codex login flows.
//!
//! One flow owns a private `_data/isolated-login/<uuid>` tree, spawns only
//! native `codex.exe app-server --listen stdio:// --strict-config`, validates
//! the login URL and callback strictly, verifies the candidate credential with
//! the quota verifier, and commits under the credential store lock with a
//! dual-file rollback for current-account reauthentication.

use crate::assets::PRODUCT_VERSION;
use crate::codex_fetch;
use crate::ports::{
    AppServerConnection, AppServerLaunch, BrowserLaunch, ChildProcess, Clock, PortError,
    ProcessPort,
};
use crate::vault_store::{secure_private_path, strict_login_identity, Store};
use nx_vault::atomic;
use nx_vault::credential;
use nx_vault::json::Json;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const LOGIN_BYTES_CAP: usize = 2 * 1024 * 1024;
pub const INITIALIZE_TIMEOUT_MS: u64 = 20_000;
pub const LOGIN_TIMEOUT_MS: u64 = 600_000;
pub const AUTH_FILE_WINDOW_MS: u64 = 3_000;
pub const STRIPPED_ENV: [&str; 8] = [
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "OPENAI_ACCESS_TOKEN",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_FEDERATION_RULE_ID",
    "CHATGPT_ACCESS_TOKEN",
    "OPENAI_FEDERATION_TOKEN",
];

/// Build a clean child environment for an isolated login flow. Sensitive
/// variables are removed, any inherited `CODEX_HOME` (Windows environment
/// keys are case-insensitive) is stripped, and exactly one isolated
/// `CODEX_HOME` is appended.
pub fn build_isolated_environment<I>(inherited: I, home: &Path) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut environment: Vec<(OsString, OsString)> = inherited
        .into_iter()
        .filter(|(key, _)| {
            let text = key.to_string_lossy();
            let upper = text.to_ascii_uppercase();
            !STRIPPED_ENV.contains(&upper.as_str()) && !text.eq_ignore_ascii_case("CODEX_HOME")
        })
        .collect();
    environment.push((
        OsString::from("CODEX_HOME"),
        home.as_os_str().to_os_string(),
    ));
    environment
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginKind {
    Add,
    Reauth,
}

impl LoginKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Reauth => "reauth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFailure {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl fmt::Display for LoginFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LoginFailure {}

impl LoginFailure {
    fn new(code: &str, message: &str, retryable: bool) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
            retryable,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from(self.message.clone())),
            ("error_code", Json::from(self.code.clone())),
            ("retryable", Json::Bool(self.retryable)),
        ])
    }
}

/// Shared cancellation flag used by login flows and quota verification.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag {
    flag: Arc<AtomicBool>,
}

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub(crate) fn shared_atomic(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }
}

/// Cancellation handle that serializes against the commit critical section.
#[derive(Clone)]
pub struct LoginCancel {
    flag: CancelFlag,
    commit_lock: Arc<Mutex<()>>,
    finished: Arc<AtomicBool>,
}

impl LoginCancel {
    pub fn is_cancelled(&self) -> bool {
        self.flag.is_cancelled()
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Returns false when the flow already finished committing.
    pub fn cancel(&self) -> bool {
        let _guard = self
            .commit_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.finished.load(Ordering::SeqCst) {
            return false;
        }
        self.flag.cancel();
        true
    }
}

/// Candidate verification boundary used by the login commit path.
pub trait CandidateVerifier {
    fn verify_candidate(
        &self,
        email: &str,
        expected_id: &str,
        raw: &[u8],
        cancel: &CancelFlag,
    ) -> Json;

    /// Post-commit quota cache update. A failure must be reported as
    /// `quota_ok=false` while the saved login stays committed.
    fn record_login(
        &self,
        _email: &str,
        _raw: &[u8],
        _checked: &Json,
    ) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// Replaceable credential write/read boundary so tests can inject a write
/// failure after the snapshot was committed and prove dual-file rollback.
pub trait CommitIo {
    fn write_snapshot(
        &self,
        store: &Store,
        email: &str,
        raw: &[u8],
    ) -> std::result::Result<(), String>;
    fn read_snapshot(&self, store: &Store, email: &str) -> std::result::Result<Vec<u8>, String>;
    fn write_live(&self, store: &Store, raw: &[u8]) -> std::result::Result<(), String>;
    fn read_live(&self, store: &Store) -> std::result::Result<Vec<u8>, String>;
    /// Read the current on-disk snapshot bytes before a commit. `Ok(None)` is
    /// a proven absence only; any I/O failure must be `Err` (never absence).
    fn read_original_snapshot(
        &self,
        store: &Store,
        email: &str,
    ) -> std::result::Result<Option<Vec<u8>>, String> {
        let path = store
            .snapshot_path(email)
            .map_err(|error| error.to_string())?;
        read_original_file(&path).map_err(|error| error.to_string())
    }
    /// Read the current on-disk live credential bytes. `Ok(None)` is a
    /// proven absence only; any I/O failure must be `Err` (never absence).
    fn read_original_live(&self, store: &Store) -> std::result::Result<Option<Vec<u8>>, String> {
        read_original_file(store.auth_path()).map_err(|error| error.to_string())
    }
    fn restore_snapshot(
        &self,
        store: &Store,
        email: &str,
        original: Option<&[u8]>,
    ) -> std::result::Result<(), String>;
    fn restore_live(
        &self,
        store: &Store,
        original: Option<&[u8]>,
    ) -> std::result::Result<(), String>;
}

pub struct StoreIo;

static DEFAULT_IO: StoreIo = StoreIo;

impl CommitIo for StoreIo {
    fn write_snapshot(
        &self,
        store: &Store,
        email: &str,
        raw: &[u8],
    ) -> std::result::Result<(), String> {
        store
            .write_snapshot(email, raw)
            .map_err(|error| error.to_string())
    }

    fn read_snapshot(&self, store: &Store, email: &str) -> std::result::Result<Vec<u8>, String> {
        store
            .read_snapshot(email)
            .map_err(|error| error.to_string())
    }

    fn write_live(&self, store: &Store, raw: &[u8]) -> std::result::Result<(), String> {
        store.write_live_raw(raw).map_err(|error| error.to_string())
    }

    fn read_live(&self, store: &Store) -> std::result::Result<Vec<u8>, String> {
        store.read_live_raw().map_err(|error| error.to_string())
    }

    fn restore_snapshot(
        &self,
        store: &Store,
        email: &str,
        original: Option<&[u8]>,
    ) -> std::result::Result<(), String> {
        let path = store
            .snapshot_path(email)
            .map_err(|error| error.to_string())?;
        match original {
            Some(bytes) => store
                .write_raw_private(&path, bytes)
                .map_err(|error| error.to_string()),
            None => store
                .remove_if_exists(&path)
                .map_err(|error| error.to_string()),
        }
    }

    fn restore_live(
        &self,
        store: &Store,
        original: Option<&[u8]>,
    ) -> std::result::Result<(), String> {
        match original {
            Some(bytes) => store
                .write_live_raw(bytes)
                .map_err(|error| error.to_string()),
            None => store
                .remove_if_exists(store.auth_path())
                .map_err(|error| error.to_string()),
        }
    }
}

fn read_original_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotBaseline {
    existing: Option<String>,
    raw_digest: Option<String>,
    identity: (Option<String>, Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveBaseline {
    raw_digest: String,
    identity: (Option<String>, Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Manifest {
    accounts_digest: Option<String>,
    snapshot_names: Vec<String>,
}

pub struct LoginFlow {
    id: String,
    kind: LoginKind,
    target_email: Option<String>,
    use_existing: bool,
    root: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
    login_id: Option<String>,
    session: Option<Box<dyn AppServerConnection>>,
    browser: Option<Box<dyn ChildProcess>>,
    cancel: CancelFlag,
    commit_lock: Arc<Mutex<()>>,
    finished: Arc<AtomicBool>,
    deadline_ms: u64,
    callback: Option<String>,
    completed_at_ms: Option<u64>,
    completed: bool,
    raw: Option<Vec<u8>>,
    retry: bool,
    downloading: bool,
    baseline: Option<SnapshotBaseline>,
    live_baseline: Option<LiveBaseline>,
    manifest: Manifest,
}

impl fmt::Debug for LoginFlow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginFlow")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("target_email", &self.target_email)
            .field("use_existing", &self.use_existing)
            .field("retry", &self.retry)
            .finish()
    }
}

impl LoginFlow {
    pub(crate) fn ready(&mut self, now: u64) -> bool {
        if self.downloading {
            return false;
        }
        if self.retry {
            return false;
        }
        if now >= self.deadline_ms || self.cancel.is_cancelled() {
            return true;
        }
        if self.callback.is_none() && !self.completed {
            let Some(session) = self.session.as_mut() else {
                return true;
            };
            match session.recv_line(0) {
                Ok(Some(line)) => {
                    let Ok(message) = Json::parse(&line) else {
                        return false;
                    };
                    if message.str_at("method") != Some("account/login/completed") {
                        return false;
                    }
                    let params = message.get("params").unwrap_or(&Json::Null);
                    let rejected = params.str_at("loginId") != self.login_id.as_deref()
                        || params.bool_at("success") != Some(true);
                    self.callback = Some(line);
                    if rejected {
                        return true;
                    }
                    self.deadline_ms = now.saturating_add(AUTH_FILE_WINDOW_MS);
                }
                Ok(None) | Err(PortError::Timeout) => return false,
                Err(_) => {
                    self.session = None;
                    return true;
                }
            }
        }
        self.home.join("auth.json").is_file()
    }
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> LoginKind {
        self.kind
    }

    pub fn target_email(&self) -> Option<&str> {
        self.target_email.as_deref()
    }

    pub fn use_existing(&self) -> bool {
        self.use_existing
    }

    pub fn is_downloading(&self) -> bool {
        self.downloading
    }

    pub fn set_downloading(&mut self, downloading: bool) {
        self.downloading = downloading;
    }

    pub fn set_raw(&mut self, raw: Vec<u8>) {
        self.raw = Some(raw);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn login_id(&self) -> Option<&str> {
        self.login_id.as_deref()
    }

    pub fn is_retrying(&self) -> bool {
        self.retry
    }

    pub fn cancel_flag(&self) -> CancelFlag {
        self.cancel.clone()
    }

    pub(crate) fn commit_lock_handle(&self) -> Arc<Mutex<()>> {
        self.commit_lock.clone()
    }

    pub fn cancel_handle(&self) -> LoginCancel {
        LoginCancel {
            flag: self.cancel.clone(),
            commit_lock: self.commit_lock.clone(),
            finished: self.finished.clone(),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub fn cleanup(&mut self) {
        if let Some(mut session) = self.session.take() {
            if self.login_id.is_some() && !self.completed {
                let request = Json::object([
                    ("method", Json::from("account/login/cancel")),
                    (
                        "params",
                        Json::object([(
                            "loginId",
                            Json::from(self.login_id.clone().unwrap_or_default()),
                        )]),
                    ),
                    ("id", Json::Int(3)),
                ]);
                if let Ok(line) = request.to_compact() {
                    let _ = session.send_line(&line);
                }
            }
            session.close();
        }
        if let Some(mut browser) = self.browser.take() {
            browser.terminate();
        }
        remove_private_root(&self.root, &self.id);
    }
}

impl Drop for LoginFlow {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn remove_private_root(root: &Path, id: &str) {
    if root.file_name().and_then(|value| value.to_str()) != Some(id) {
        return;
    }
    let Ok(safe) = atomic::assert_safe_path(root) else {
        return;
    };
    for delay in [0u64, 10, 30, 60] {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        match fs::remove_dir_all(&safe) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => continue,
        }
    }
}

fn read_bounded_auth_file(path: &Path) -> std::result::Result<Vec<u8>, LoginFailure> {
    let file = fs::File::open(path)
        .map_err(|_| LoginFailure::new("credential", "未读取到完整登录凭据", false))?;
    let metadata = file
        .metadata()
        .map_err(|_| LoginFailure::new("credential", "未读取到完整登录凭据", false))?;
    if !metadata.is_file() {
        return Err(LoginFailure::new(
            "credential",
            "未读取到完整登录凭据",
            false,
        ));
    }
    if metadata.len() > LOGIN_BYTES_CAP as u64 {
        return Err(LoginFailure::new("credential", "登录凭据大小异常", false));
    }
    let mut raw = Vec::new();
    let limit = (LOGIN_BYTES_CAP as u64).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut raw)
        .map_err(|_| LoginFailure::new("credential", "未读取到完整登录凭据", false))?;
    if raw.is_empty() || raw.len() > LOGIN_BYTES_CAP {
        return Err(LoginFailure::new("credential", "登录凭据大小异常", false));
    }
    Ok(raw)
}

pub struct LoginEngine<'a> {
    store: &'a Store,
    process: &'a dyn ProcessPort,
    clock: &'a dyn Clock,
    io: &'a dyn CommitIo,
}

/// Resolve the native Codex executable in user-visible priority order: the
/// injected process locator (PATH and npm shims) wins, then the verified
/// ChatGPTnx download cache, then the structured missing error.
pub fn locate_codex(
    process: &dyn ProcessPort,
    data_dir: &Path,
) -> std::result::Result<PathBuf, PortError> {
    resolve_codex(process, data_dir).map(|(path, _)| path)
}

pub(crate) fn resolve_codex(
    process: &dyn ProcessPort,
    data_dir: &Path,
) -> std::result::Result<(PathBuf, &'static str), PortError> {
    match process.locate_codex() {
        Ok(path) => Ok((path, "system")),
        Err(error) => codex_fetch::cached_codex(data_dir)
            .map(|path| (path, "managed_cache"))
            .ok_or(error),
    }
}

impl<'a> LoginEngine<'a> {
    pub fn new(store: &'a Store, process: &'a dyn ProcessPort, clock: &'a dyn Clock) -> Self {
        Self {
            store,
            process,
            clock,
            io: &DEFAULT_IO,
        }
    }

    pub fn with_io(
        store: &'a Store,
        process: &'a dyn ProcessPort,
        clock: &'a dyn Clock,
        io: &'a dyn CommitIo,
    ) -> Self {
        Self {
            store,
            process,
            clock,
            io,
        }
    }

    pub fn prepare_add(
        &self,
        email: Option<&str>,
        use_existing: bool,
    ) -> std::result::Result<LoginFlow, LoginFailure> {
        let target = email
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if let Some(target) = target.as_deref() {
            if self
                .store
                .current_account()
                .is_some_and(|current| current.eq_ignore_ascii_case(target))
            {
                return Err(LoginFailure::new(
                    "current_account",
                    "这是当前账号，请使用重新登录",
                    false,
                ));
            }
        }
        let baseline = match target.as_deref() {
            Some(target) => Some(self.login_target(target, false)?),
            None => None,
        };
        self.new_flow(LoginKind::Add, target, baseline, None, use_existing)
    }

    pub fn start_prepared(&self, flow: &mut LoginFlow) -> std::result::Result<(), LoginFailure> {
        let browser_dir = flow.root.join("browser");
        match self.start_flow_inner(flow, &browser_dir) {
            Ok(()) => Ok(()),
            Err(failure) => {
                flow.cleanup();
                Err(failure)
            }
        }
    }

    pub fn start_add(
        &self,
        email: Option<&str>,
        use_existing: bool,
    ) -> std::result::Result<LoginFlow, LoginFailure> {
        let mut flow = self.prepare_add(email, use_existing)?;
        self.start_prepared(&mut flow)?;
        Ok(flow)
    }

    pub fn prepare_reauth(
        &self,
        email: &str,
        use_existing: bool,
    ) -> std::result::Result<LoginFlow, LoginFailure> {
        let emails = self.store.read_accounts().unwrap_or_default();
        let existing = emails
            .iter()
            .find(|item| item.eq_ignore_ascii_case(email.trim()))
            .cloned()
            .ok_or_else(|| LoginFailure::new("account_missing", "账号不在清单中", false))?;
        let baseline = self.login_target(&existing, true)?;
        if baseline.existing.is_none()
            || baseline.raw_digest.is_none()
            || baseline.identity.1.is_none()
            || baseline
                .identity
                .0
                .as_deref()
                .is_none_or(|who| !who.eq_ignore_ascii_case(&existing))
        {
            return Err(LoginFailure::new(
                "snapshot_incomplete",
                "账号快照不完整，无法安全重新登录",
                false,
            ));
        }
        let current = self.store.current_account();
        let live_baseline = if current
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(&existing))
        {
            let auth = self.store.auth_path();
            let raw_digest = self.store.raw_fingerprint(auth).ok_or_else(|| {
                LoginFailure::new(
                    "live_incomplete",
                    "当前账号身份不一致，无法安全重新登录",
                    false,
                )
            })?;
            let identity = credential::identity(auth).ok_or_else(|| {
                LoginFailure::new(
                    "live_incomplete",
                    "当前账号身份不一致，无法安全重新登录",
                    false,
                )
            })?;
            if identity.0.is_none() || identity.1.is_none() || identity != baseline.identity {
                return Err(LoginFailure::new(
                    "live_incomplete",
                    "当前账号身份不一致，无法安全重新登录",
                    false,
                ));
            }
            Some(LiveBaseline {
                raw_digest,
                identity,
            })
        } else {
            None
        };
        self.new_flow(
            LoginKind::Reauth,
            Some(existing),
            Some(baseline),
            live_baseline,
            use_existing,
        )
    }

    pub fn start_reauth(
        &self,
        email: &str,
        use_existing: bool,
    ) -> std::result::Result<LoginFlow, LoginFailure> {
        let mut flow = self.prepare_reauth(email, use_existing)?;
        self.start_prepared(&mut flow)?;
        Ok(flow)
    }

    fn login_target(
        &self,
        email: &str,
        allow_current: bool,
    ) -> std::result::Result<SnapshotBaseline, LoginFailure> {
        let emails = self.store.read_accounts().unwrap_or_default();
        let existing = emails
            .iter()
            .find(|item| item.eq_ignore_ascii_case(email))
            .cloned();
        if existing.is_none() && allow_current {
            return Err(LoginFailure::new(
                "account_missing",
                "账号不在清单中",
                false,
            ));
        }
        let path = self
            .store
            .snapshot_path(email)
            .map_err(|error| LoginFailure::new("invalid_email", &error.0, false))?;
        let raw_digest = self.store.raw_fingerprint(&path);
        let identity = credential::identity(&path).unwrap_or((None, None));
        if path.exists() && (existing.is_none() || raw_digest.is_none()) {
            return Err(LoginFailure::new(
                "snapshot_changed",
                "账号快照已变化，请重试",
                false,
            ));
        }
        Ok(SnapshotBaseline {
            existing,
            raw_digest,
            identity,
        })
    }

    fn new_flow(
        &self,
        kind: LoginKind,
        target_email: Option<String>,
        baseline: Option<SnapshotBaseline>,
        live_baseline: Option<LiveBaseline>,
        use_existing: bool,
    ) -> std::result::Result<LoginFlow, LoginFailure> {
        let id = nx_vault::random_hex(16);
        let data_root = self.store.isolated_login_dir();
        if let Err(error) = self.store.ensure_layout() {
            return Err(LoginFailure::new("isolated_root", &error.0, false));
        }
        let root = data_root.join(&id);
        let home = root.join("home");
        let cwd = root.join("cwd");
        let manifest = self.manifest()?;
        Ok(LoginFlow {
            id,
            kind,
            target_email,
            use_existing,
            root,
            home,
            cwd,
            login_id: None,
            session: None,
            browser: None,
            cancel: CancelFlag::new(),
            commit_lock: Arc::new(Mutex::new(())),
            finished: Arc::new(AtomicBool::new(false)),
            deadline_ms: self
                .clock
                .monotonic_ms()
                .saturating_add(INITIALIZE_TIMEOUT_MS),
            callback: None,
            completed_at_ms: None,
            completed: false,
            raw: None,
            retry: false,
            downloading: false,
            baseline,
            live_baseline,
            manifest,
        })
    }

    fn start_flow_inner(
        &self,
        flow: &mut LoginFlow,
        browser_dir: &Path,
    ) -> std::result::Result<(), LoginFailure> {
        let directories = if flow.use_existing {
            vec![flow.root.as_path(), flow.home.as_path(), flow.cwd.as_path()]
        } else {
            vec![
                flow.root.as_path(),
                flow.home.as_path(),
                flow.cwd.as_path(),
                browser_dir,
            ]
        };
        for directory in directories {
            let safe = atomic::assert_safe_path(directory)
                .map_err(|error| LoginFailure::new("isolated_root", &error.to_string(), false))?;
            fs::create_dir_all(&safe)
                .map_err(|_| LoginFailure::new("isolated_root", "无法创建私有登录目录", false))?;
            secure_private_path(&safe)
                .map_err(|error| LoginFailure::new("isolated_root", &error.0, false))?;
        }
        let config_path = flow.home.join("config.toml");
        fs::write(&config_path, b"cli_auth_credentials_store = \"file\"\n")
            .map_err(|_| LoginFailure::new("isolated_root", "无法准备私有登录目录", false))?;
        let _ = secure_private_path(&config_path);
        let environment = build_isolated_environment(std::env::vars_os(), &flow.home);
        let codex =
            locate_codex(self.process, self.store.data_dir()).map_err(|error| match error {
                PortError::Invalid(message) | PortError::Io(message) => {
                    LoginFailure::new("codex_missing", &message, false)
                }
                _ => LoginFailure::new(
                    "codex_missing",
                    "未找到原生 codex.exe（不支持 .cmd 回退）",
                    false,
                ),
            })?;
        let native = codex
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"));
        if !native {
            return Err(LoginFailure::new(
                "codex_missing",
                "未找到原生 codex.exe（不支持 .cmd 回退）",
                false,
            ));
        }
        let launch = AppServerLaunch {
            codex,
            args: vec![
                "app-server".to_owned(),
                "--listen".to_owned(),
                "stdio://".to_owned(),
                "--strict-config".to_owned(),
            ],
            cwd: flow.cwd.clone(),
            home: flow.home.clone(),
            env: environment.clone(),
        };
        let mut session = self.process.spawn_app_server(&launch).map_err(|error| {
            LoginFailure::new(
                "login_process",
                &match error {
                    PortError::Unavailable => "登录进程不可用".to_owned(),
                    PortError::Io(message) | PortError::Invalid(message) => message,
                    PortError::Timeout => "登录进程超时".to_owned(),
                    PortError::Transport(_) => "登录进程连接失败".to_owned(),
                    PortError::Cancelled => "登录已取消".to_owned(),
                },
                false,
            )
        })?;
        let initialize = Json::object([
            ("id", Json::Int(1)),
            ("method", Json::from("initialize")),
            (
                "params",
                Json::object([(
                    "clientInfo",
                    Json::object([
                        ("name", Json::from("chatgptnx")),
                        ("version", Json::from(PRODUCT_VERSION)),
                    ]),
                )]),
            ),
        ]);
        if let Err(failure) =
            request_response(&mut *session, &initialize, 1, flow.deadline_ms, self.clock)
        {
            session.close();
            return Err(failure);
        }
        let initialized = Json::object([
            ("method", Json::from("initialized")),
            ("params", Json::object([] as [(&str, Json); 0])),
        ]);
        send_json(&mut *session, &initialized)
            .map_err(|_| LoginFailure::new("login_process", "无法连接 Codex 登录进程", false))?;
        let login_start = Json::object([
            ("id", Json::Int(2)),
            ("method", Json::from("account/login/start")),
            ("params", Json::object([("type", Json::from("chatgpt"))])),
        ]);
        let result =
            match request_response(&mut *session, &login_start, 2, flow.deadline_ms, self.clock) {
                Ok(result) => result,
                Err(failure) => {
                    session.close();
                    return Err(failure);
                }
            };
        let login_id = match result.get("loginId").and_then(Json::as_str) {
            Some(value)
                if !value.trim().is_empty()
                    && value.len() <= 256
                    && !value.chars().any(char::is_control) =>
            {
                value.to_owned()
            }
            _ => {
                session.close();
                return Err(LoginFailure::new("login_start", "登录未完成", false));
            }
        };
        if result.str_at("type") != Some("chatgpt") {
            session.close();
            return Err(LoginFailure::new("login_start", "登录未完成", false));
        }
        let auth_url = match result.get("authUrl").and_then(Json::as_str) {
            Some(value) if validate_auth_url(value) => value.to_owned(),
            _ => {
                session.close();
                return Err(LoginFailure::new("invalid_url", "登录地址无效", false));
            }
        };
        flow.login_id = Some(login_id);
        let browser_request = BrowserLaunch {
            url: auth_url,
            reuse_existing: flow.use_existing,
            profile_dir: if flow.use_existing {
                None
            } else {
                Some(browser_dir.to_path_buf())
            },
            cwd: flow.cwd.clone(),
            env: environment,
        };
        match self.process.open_login_browser(&browser_request) {
            Ok(child) => flow.browser = child,
            Err(error) => {
                session.close();
                let message = match error {
                    PortError::Invalid(message) | PortError::Io(message) => message,
                    _ => "无法打开登录窗口，请重试".to_owned(),
                };
                return Err(LoginFailure::new("browser", &message, false));
            }
        }
        flow.session = Some(session);
        flow.deadline_ms = self.clock.monotonic_ms().saturating_add(LOGIN_TIMEOUT_MS);
        Ok(())
    }

    fn manifest(&self) -> std::result::Result<Manifest, LoginFailure> {
        let accounts_digest = self.store.raw_fingerprint(self.store.order_path());
        let mut snapshot_names = Vec::new();
        let entries = fs::read_dir(self.store.snapshots_dir()).map_err(|_| {
            LoginFailure::new("snapshot_list", "无法读取账号快照目录，请重试", false)
        })?;
        for entry in entries {
            let entry = entry.map_err(|_| {
                LoginFailure::new("snapshot_list", "无法读取账号快照目录，请重试", false)
            })?;
            if entry.path().extension().and_then(|value| value.to_str()) == Some("json") {
                if let Some(name) = entry.file_name().to_str() {
                    snapshot_names.push(name.to_owned());
                }
            }
        }
        snapshot_names.sort();
        Ok(Manifest {
            accounts_digest,
            snapshot_names,
        })
    }

    pub fn cancel(&self, flow: &mut LoginFlow) -> Json {
        let accepted = {
            let _guard = flow
                .commit_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if flow.finished.load(Ordering::SeqCst) {
                false
            } else {
                flow.cancel.cancel();
                flow.finished.store(true, Ordering::SeqCst);
                true
            }
        };
        if accepted {
            flow.cleanup();
        }
        Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(accepted))])
    }

    pub fn finish(&self, flow: &mut LoginFlow, verifier: &dyn CandidateVerifier) -> Json {
        if flow.finished.load(Ordering::SeqCst) {
            return LoginFailure::new("flow_finished", "登录流程已结束", false).to_json();
        }
        if flow.cancel.is_cancelled() {
            self.cancel(flow);
            return LoginFailure::new("cancelled", "登录操作已取消", false).to_json();
        }
        if flow.raw.is_none() {
            match self.wait_for_auth(flow) {
                Ok(raw) => flow.raw = Some(raw),
                Err(failure) => {
                    if failure.retryable {
                        flow.retry = true;
                        if flow.raw.is_none() {
                            let renewal = if flow.completed {
                                AUTH_FILE_WINDOW_MS
                            } else {
                                LOGIN_TIMEOUT_MS
                            };
                            flow.deadline_ms = self.clock.monotonic_ms().saturating_add(renewal);
                        }
                    } else {
                        flow.cleanup();
                        flow.finished.store(true, Ordering::SeqCst);
                    }
                    return failure.to_json();
                }
            }
        }
        let raw = flow.raw.clone().unwrap_or_default();
        let (who, workspace) = match strict_login_identity(&raw) {
            Ok(identity) => identity,
            Err(_) => {
                flow.cleanup();
                flow.finished.store(true, Ordering::SeqCst);
                return LoginFailure::new("identity", "登录账号与目标账号不一致", false).to_json();
            }
        };
        if flow
            .target_email
            .as_deref()
            .is_some_and(|target| !target.eq_ignore_ascii_case(&who))
        {
            flow.cleanup();
            flow.finished.store(true, Ordering::SeqCst);
            return LoginFailure::new("identity", "登录账号与目标账号不一致", false).to_json();
        }
        if flow.baseline.is_none() {
            match self.login_target(&who, false) {
                Ok(baseline) => flow.baseline = Some(baseline),
                Err(failure) => {
                    flow.cleanup();
                    flow.finished.store(true, Ordering::SeqCst);
                    return failure.to_json();
                }
            }
        }
        let baseline = flow.baseline.clone().unwrap_or(SnapshotBaseline {
            existing: None,
            raw_digest: None,
            identity: (None, None),
        });
        let existing = baseline.existing.clone();
        if existing.is_some() {
            let email = existing.as_deref().unwrap_or("");
            if !email.eq_ignore_ascii_case(&who) {
                flow.cleanup();
                flow.finished.store(true, Ordering::SeqCst);
                return LoginFailure::new("identity", "账号信息与现有快照不一致", false).to_json();
            }
            if baseline
                .identity
                .0
                .as_deref()
                .is_some_and(|old_email| !old_email.eq_ignore_ascii_case(&who))
                || baseline
                    .identity
                    .1
                    .as_deref()
                    .is_some_and(|old_id| old_id != workspace)
            {
                flow.cleanup();
                flow.finished.store(true, Ordering::SeqCst);
                return LoginFailure::new("identity", "账号信息与现有快照不一致", false).to_json();
            }
        }
        let created = existing.is_none();
        let email = existing.unwrap_or_else(|| who.clone());
        if flow.cancel.is_cancelled() {
            self.cancel(flow);
            return LoginFailure::new("cancelled", "登录操作已取消", false).to_json();
        }
        let checked = verifier.verify_candidate(&email, &workspace, &raw, &flow.cancel);
        if flow.cancel.is_cancelled() {
            self.cancel(flow);
            return LoginFailure::new("cancelled", "登录操作已取消", false).to_json();
        }
        let windows_ok = checked
            .get("windows")
            .and_then(Json::as_array)
            .is_some_and(|windows| !windows.is_empty());
        if checked.bool_at("ok") != Some(true)
            || checked.bool_at("identity_verified") != Some(true)
            || !windows_ok
        {
            let code = checked.get("error_code").cloned().unwrap_or(Json::Null);
            if retryable_code(&code) {
                flow.retry = true;
                flow.completed_at_ms = None;
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("验证未完成，请重试")),
                    ("error_code", code),
                    ("retryable", Json::Bool(true)),
                ]);
            }
            let message = if code.as_str() == Some("identity_mismatch") {
                "登录账号与目标账号不一致"
            } else {
                "登录未完成"
            };
            flow.cleanup();
            flow.finished.store(true, Ordering::SeqCst);
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from(message)),
                ("error_code", code),
                ("retryable", Json::Bool(false)),
            ]);
        }
        let commit = self.commit(flow, &email, &raw, &baseline, created);
        match commit {
            Ok(()) => {
                flow.retry = false;
                flow.finished.store(true, Ordering::SeqCst);
                flow.cleanup();
                let quota_ok = verifier.record_login(&email, &raw, &checked).is_ok();
                let message = if !quota_ok {
                    "登录已保存，额度待刷新".to_owned()
                } else {
                    match flow.kind {
                        LoginKind::Add => {
                            if created {
                                "账号已添加"
                            } else {
                                "账号已在清单中，已更新。"
                            }
                        }
                        LoginKind::Reauth => "登录已验证并保存",
                    }
                    .to_owned()
                };
                Json::object([
                    ("id", Json::from(flow.id.clone())),
                    ("kind", Json::from(flow.kind.as_str())),
                    ("email", Json::from(email)),
                    ("created", Json::Bool(created)),
                    ("updated", Json::Bool(!created)),
                    ("quota_ok", Json::Bool(quota_ok)),
                    ("message", Json::from(message)),
                ])
            }
            Err(failure) => {
                flow.cleanup();
                flow.finished.store(true, Ordering::SeqCst);
                failure.to_json()
            }
        }
    }

    fn wait_for_auth(&self, flow: &mut LoginFlow) -> std::result::Result<Vec<u8>, LoginFailure> {
        let login_id = flow
            .login_id
            .clone()
            .ok_or_else(|| LoginFailure::new("login_start", "登录未完成", false))?;
        if !flow.completed {
            let Some(session) = flow.session.as_mut() else {
                return Err(LoginFailure::new("login_process", "登录进程已关闭", false));
            };
            loop {
                if flow.cancel.is_cancelled() {
                    return Err(LoginFailure::new("cancelled", "登录操作已取消", false));
                }
                let now = self.clock.monotonic_ms();
                if now >= flow.deadline_ms {
                    return Err(LoginFailure::new("timeout", "登录未完成", true));
                }
                let timeout = (flow.deadline_ms - now).min(100);
                match flow
                    .callback
                    .take()
                    .map_or_else(|| session.recv_line(timeout.max(1)), |line| Ok(Some(line)))
                {
                    Ok(Some(line)) => {
                        let Ok(message) = Json::parse_bytes(line.as_bytes()) else {
                            continue;
                        };
                        if message.str_at("method") != Some("account/login/completed") {
                            continue;
                        }
                        let params = message.get("params").unwrap_or(&Json::Null);
                        if params.str_at("loginId") != Some(login_id.as_str()) {
                            return Err(LoginFailure::new(
                                "login_mismatch",
                                "登录回调与当前登录不匹配",
                                false,
                            ));
                        }
                        if params.bool_at("success") != Some(true) {
                            return Err(LoginFailure::new("login_failed", "登录未完成", false));
                        }
                        flow.completed = true;
                        flow.completed_at_ms = Some(self.clock.monotonic_ms());
                        flow.deadline_ms = self
                            .clock
                            .monotonic_ms()
                            .saturating_add(AUTH_FILE_WINDOW_MS);
                        break;
                    }
                    Ok(None) => continue,
                    Err(PortError::Timeout) => continue,
                    Err(_) => return Err(LoginFailure::new("login_process", "登录未完成", true)),
                }
            }
        }
        let auth_path = flow.home.join("auth.json");
        let wall_deadline = Instant::now() + Duration::from_millis(AUTH_FILE_WINDOW_MS);
        loop {
            if flow.cancel.is_cancelled() {
                return Err(LoginFailure::new("cancelled", "登录操作已取消", false));
            }
            if auth_path.is_file() {
                let raw = read_bounded_auth_file(&auth_path)?;
                if Json::parse_bytes(&raw).is_ok() {
                    return Ok(raw);
                }
            }
            let now = self.clock.monotonic_ms();
            if now >= flow.deadline_ms || Instant::now() >= wall_deadline {
                return Err(LoginFailure::new("timeout", "登录未完成", true));
            }
            if let Some(session) = flow.session.as_mut() {
                let timeout = flow.deadline_ms.saturating_sub(now).clamp(1, 50);
                match session.recv_line(timeout) {
                    Ok(_) | Err(PortError::Timeout) => {}
                    Err(_) => {
                        if auth_path.is_file() {
                            continue;
                        }
                        return Err(LoginFailure::new("login_process", "登录未完成", true));
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn commit(
        &self,
        flow: &mut LoginFlow,
        email: &str,
        raw: &[u8],
        baseline: &SnapshotBaseline,
        created: bool,
    ) -> std::result::Result<(), LoginFailure> {
        let commit_lock = flow.commit_lock.clone();
        let finished = flow.finished.clone();
        let cancel = flow.cancel.clone();
        let live_baseline = flow.live_baseline.clone();
        let manifest = flow.manifest.clone();
        let _guard = commit_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if finished.load(Ordering::SeqCst) {
            return Err(LoginFailure::new("flow_finished", "登录流程已结束", false));
        }
        if cancel.is_cancelled() {
            return Err(LoginFailure::new("cancelled", "登录操作已取消", false));
        }
        let _store_lock = nx_vault::exclusive_store_lock(self.store.snapshots_dir())
            .map_err(|_| LoginFailure::new("snapshot_lock", "账号凭据存储忙，请重试", false))?;
        let current_manifest = self
            .manifest()
            .map_err(|_| LoginFailure::new("snapshot_changed", "账号快照已变化，请重试", false))?;
        if current_manifest != manifest {
            return Err(LoginFailure::new(
                "snapshot_changed",
                "账号快照已变化，请重试",
                false,
            ));
        }
        let fresh_baseline =
            self.login_target(email, live_baseline.is_some())
                .map_err(|failure| {
                    LoginFailure::new(
                        "snapshot_changed",
                        if failure.code == "account_missing" {
                            "账号快照已变化，请重试"
                        } else {
                            &failure.message
                        },
                        false,
                    )
                })?;
        if &fresh_baseline != baseline {
            return Err(LoginFailure::new(
                "snapshot_changed",
                "账号快照已变化，请重试",
                false,
            ));
        }
        if let Some(live) = live_baseline.as_ref() {
            let current_matches = self
                .store
                .current_account()
                .is_some_and(|current| current.eq_ignore_ascii_case(email));
            let live_now = (
                self.store.raw_fingerprint(self.store.auth_path()),
                credential::identity(self.store.auth_path()),
            );
            if !current_matches
                || live_now.0.as_deref() != Some(live.raw_digest.as_str())
                || live_now.1.as_ref() != Some(&live.identity)
            {
                return Err(LoginFailure::new(
                    "live_changed",
                    "当前账号已变化，请重试",
                    false,
                ));
            }
        }
        if cancel.is_cancelled() {
            return Err(LoginFailure::new("cancelled", "登录操作已取消", false));
        }
        self.store
            .snapshot_path(email)
            .map_err(|error| LoginFailure::new("snapshot", &error.0, false))?;
        let previous_snapshot = match self
            .io
            .read_original_snapshot(self.store, email)
            .map_err(|_| LoginFailure::new("snapshot_read", "无法读取账号快照，请重试", false))?
        {
            Some(bytes) => Some(bytes),
            None if created => None,
            None => {
                return Err(LoginFailure::new(
                    "snapshot_changed",
                    "账号快照已变化，请重试",
                    false,
                ))
            }
        };
        let previous_live = if live_baseline.is_some() {
            let bytes = self
                .io
                .read_original_live(self.store)
                .map_err(|_| {
                    LoginFailure::new("live_read", "保存当前账号新凭据失败，请重试", false)
                })?
                .ok_or_else(|| {
                    LoginFailure::new("live_changed", "当前账号已变化，请重试", false)
                })?;
            Some(bytes)
        } else {
            None
        };
        let previous_order = if created {
            match fs::read(self.store.order_path()) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => {
                    return Err(LoginFailure::new(
                        "order_read",
                        "无法读取账号清单，请重试",
                        false,
                    ))
                }
            }
        } else {
            None
        };
        let expected_workspace = strict_login_identity(raw)
            .map(|value| value.1)
            .map_err(|_| LoginFailure::new("identity", "登录账号与目标账号不一致", false))?;
        let write_result = (|| -> std::result::Result<(), String> {
            self.io.write_snapshot(self.store, email, raw)?;
            let stored = self.io.read_snapshot(self.store, email)?;
            if stored != raw {
                return Err("账号快照回读不一致".to_owned());
            }
            let (stored_email, stored_workspace) =
                strict_login_identity(&stored).map_err(|_| "账号快照身份不一致".to_owned())?;
            if !stored_email.eq_ignore_ascii_case(email) || stored_workspace != expected_workspace {
                return Err("账号快照身份不一致".to_owned());
            }
            if live_baseline.is_some() {
                self.io.write_live(self.store, raw)?;
                let live_now = self.io.read_live(self.store)?;
                if live_now != raw {
                    return Err("当前账号回读不一致".to_owned());
                }
                let (live_email, live_workspace) = strict_login_identity(&live_now)
                    .map_err(|_| "当前账号身份不一致".to_owned())?;
                if !live_email.eq_ignore_ascii_case(email) || live_workspace != expected_workspace {
                    return Err("当前账号身份不一致".to_owned());
                }
            }
            if created {
                self.store
                    .activate_account(email)
                    .map_err(|_| "无法更新账号清单".to_owned())?;
            }
            Ok(())
        })();
        if let Err(_message) = write_result {
            let mut rollback_failed = false;
            // Delete the snapshot on rollback only when its previous absence
            // was proven (`created` with an explicit NotFound read). A
            // previously existing or unreadable snapshot is never deleted.
            let snapshot_restore = if previous_snapshot.is_some() || created {
                self.io
                    .restore_snapshot(self.store, email, previous_snapshot.as_deref())
                    .is_err()
            } else {
                true
            };
            if snapshot_restore {
                rollback_failed = true;
            }
            if live_baseline.is_some() {
                match previous_live.as_deref() {
                    Some(original) => {
                        if self.io.restore_live(self.store, Some(original)).is_err() {
                            rollback_failed = true;
                        }
                    }
                    None => rollback_failed = true,
                }
            }
            if let Some(original) = previous_order.as_deref() {
                if self
                    .store
                    .write_raw_private(self.store.order_path(), original)
                    .is_err()
                {
                    rollback_failed = true;
                }
            } else if created {
                let _ = self.store.remove_if_exists(self.store.order_path());
            }
            return Err(LoginFailure::new(
                if rollback_failed {
                    "rollback_failed"
                } else {
                    "save_failed"
                },
                if rollback_failed {
                    "保存当前账号新凭据失败，且回滚未完成，请检查凭据文件"
                } else if live_baseline.is_some() {
                    "保存当前账号新凭据失败，请重试"
                } else {
                    "保存登录凭据失败，请重试"
                },
                false,
            ));
        }
        finished.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn send_json(
    session: &mut dyn AppServerConnection,
    message: &Json,
) -> std::result::Result<(), PortError> {
    let line = message
        .to_compact()
        .map_err(|_| PortError::Invalid("login request encode failed".to_owned()))?;
    session.send_line(&line)
}

fn request_response(
    session: &mut dyn AppServerConnection,
    message: &Json,
    id: i64,
    deadline_ms: u64,
    clock: &dyn Clock,
) -> std::result::Result<Json, LoginFailure> {
    send_json(session, message)
        .map_err(|_| LoginFailure::new("login_process", "无法连接 Codex 登录进程", false))?;
    loop {
        let now = clock.monotonic_ms();
        if now >= deadline_ms {
            return Err(LoginFailure::new(
                "timeout",
                "无法打开登录窗口，请重试",
                true,
            ));
        }
        let timeout = (deadline_ms - now).clamp(1, 100);
        match session.recv_line(timeout) {
            Ok(Some(line)) => {
                let Ok(value) = Json::parse_bytes(line.as_bytes()) else {
                    continue;
                };
                if value.get("id").and_then(Json::as_i64) == Some(id) {
                    if let Some(result) = value
                        .get("result")
                        .filter(|item| matches!(item, Json::Object(_)))
                    {
                        return Ok(result.clone());
                    }
                    return Err(LoginFailure::new(
                        "login_start",
                        "无法打开登录窗口，请重试",
                        false,
                    ));
                }
            }
            Ok(None) => continue,
            Err(PortError::Timeout) => continue,
            Err(_) => {
                return Err(LoginFailure::new(
                    "login_process",
                    "无法打开登录窗口，请重试",
                    true,
                ))
            }
        }
    }
}

pub fn validate_auth_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > 4096
        || url.chars().any(|ch| {
            let code = ch as u32;
            code < 0x20
                || (0x7f..=0x9f).contains(&code)
                || matches!(ch, '\u{2028}' | '\u{2029}')
                || ch.is_whitespace()
        })
    {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if rest.contains('\\') {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    matches!(
        authority.to_ascii_lowercase().as_str(),
        "auth.openai.com" | "chatgpt.com"
    )
}

pub fn retryable_code(code: &Json) -> bool {
    match code {
        Json::Str(value) => matches!(value.as_str(), "network" | "timeout"),
        Json::Int(value) => matches!(*value, 429 | 500 | 502 | 503 | 504),
        Json::Float(value) => {
            value.is_finite()
                && value.fract() == 0.0
                && matches!(*value as i64, 429 | 500 | 502 | 503 | 504)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{PortError, ProcessPort};
    use std::fs;

    struct LocateProcess {
        located: std::result::Result<PathBuf, PortError>,
    }

    impl ProcessPort for LocateProcess {
        fn chatgpt_running(&self) -> std::result::Result<bool, PortError> {
            Ok(false)
        }
        fn running_names(&self) -> std::result::Result<Vec<String>, PortError> {
            Ok(Vec::new())
        }
        fn locate_codex(&self) -> std::result::Result<PathBuf, PortError> {
            self.located.clone()
        }
    }

    fn pe_fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[70..72].copy_from_slice(&1u16.to_le_bytes());
        bytes[84..86].copy_from_slice(&112u16.to_le_bytes());
        bytes[86..88].copy_from_slice(&0x0002u16.to_le_bytes());
        bytes[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes
    }

    #[test]
    fn locate_codex_prefers_path_then_verified_cache_then_missing() {
        let root =
            std::env::temp_dir().join(format!("nx-login-locate-{}", nx_vault::random_hex(8)));
        let data = root.join("_data");
        fs::create_dir_all(data.join("codex")).unwrap();
        let cached = data.join("codex").join("codex.exe");

        let direct = PathBuf::from(r"C:\tools\codex.exe");
        let process = LocateProcess {
            located: Ok(direct.clone()),
        };
        assert_eq!(locate_codex(&process, &data).unwrap(), direct);

        let missing = LocateProcess {
            located: Err(PortError::Invalid("未找到原生 codex.exe".to_owned())),
        };
        assert!(locate_codex(&missing, &data).is_err());

        fs::write(&cached, b"not a pe").unwrap();
        assert!(locate_codex(&missing, &data).is_err());

        fs::write(&cached, pe_fixture()).unwrap();
        assert_eq!(locate_codex(&missing, &data).unwrap(), cached);
        let _ = fs::remove_dir_all(root);
    }
}
