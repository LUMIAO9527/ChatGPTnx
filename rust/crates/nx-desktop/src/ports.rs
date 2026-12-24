//! Replaceable boundary traits and headless/fake implementations.
//!
//! The service core is single-threaded and only talks to the outside world
//! through these ports. Later batches provide native Windows implementations
//! (DPAPI, WinHTTP, WinSQLite, WebView2, Win32 shell) without changing the
//! service or bridge contract.

use nx_vault::json::Json;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortError {
    Unavailable,
    Io(String),
    Invalid(String),
    Timeout,
    Transport(TransportError),
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Dns,
    Tls,
    Certificate,
    Refused,
    Reset,
    Closed,
    Incomplete,
    Protocol,
}

impl TransportError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Tls => "tls",
            Self::Certificate => "tls_certificate",
            Self::Refused => "connection_refused",
            Self::Reset => "connection_reset",
            Self::Closed => "connection_closed",
            Self::Incomplete => "incomplete_response",
            Self::Protocol => "http_protocol",
        }
    }
}

impl fmt::Display for PortError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("port unavailable in this stage"),
            Self::Io(message) | Self::Invalid(message) => formatter.write_str(message),
            Self::Timeout => formatter.write_str("port operation timed out"),
            Self::Transport(error) => formatter.write_str(error.code()),
            Self::Cancelled => formatter.write_str("port operation cancelled"),
        }
    }
}

impl std::error::Error for PortError {}

/// Wall-clock and monotonic time source.
pub trait Clock {
    fn now_unix(&self) -> i64;
    fn monotonic_ms(&self) -> u64;
    fn wait_ms(&self, milliseconds: u64) {
        std::thread::sleep(std::time::Duration::from_millis(milliseconds));
    }
}

/// Default system clock; reads no user data.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0)
    }

    fn monotonic_ms(&self) -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
}

/// Deterministic clock for unit tests.
#[derive(Clone)]
pub struct FakeClock {
    unix: Arc<AtomicI64>,
    monotonic: Arc<AtomicU64>,
}

impl FakeClock {
    pub fn new(unix: i64) -> Self {
        Self {
            unix: Arc::new(unix.into()),
            monotonic: Arc::new(0.into()),
        }
    }

    pub fn set(&self, unix: i64) {
        self.unix.store(unix, Relaxed);
    }

    pub fn advance(&self, seconds: i64) {
        self.unix.fetch_add(seconds, Relaxed);
    }

    pub fn set_monotonic(&self, milliseconds: u64) {
        self.monotonic.store(milliseconds, Relaxed);
    }
}

impl Clock for FakeClock {
    fn now_unix(&self) -> i64 {
        self.unix.load(Relaxed)
    }

    fn monotonic_ms(&self) -> u64 {
        self.monotonic.load(Relaxed)
    }

    fn wait_ms(&self, milliseconds: u64) {
        self.monotonic.fetch_add(milliseconds, Relaxed);
    }
}

/// Read-only filesystem boundary.
pub trait Files {
    fn exists(&self, path: &str) -> Result<bool, PortError>;
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError>;
    fn list(&self, directory: &str) -> Result<Vec<String>, PortError>;

    fn read_text(&self, path: &str) -> Result<String, PortError> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes)
            .map_err(|_| PortError::Invalid("file is not valid UTF-8".to_owned()))
    }
}

/// Default unavailable filesystem implementation.
pub struct UnavailableFiles;

impl Files for UnavailableFiles {
    fn exists(&self, _path: &str) -> Result<bool, PortError> {
        Err(PortError::Unavailable)
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, PortError> {
        Err(PortError::Unavailable)
    }

    fn list(&self, _directory: &str) -> Result<Vec<String>, PortError> {
        Err(PortError::Unavailable)
    }
}

/// In-memory filesystem for deterministic tests.
#[derive(Clone, Default)]
pub struct FakeFiles {
    files: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
}

impl FakeFiles {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.files.borrow_mut().insert(path.into(), bytes.into());
    }

    pub fn remove(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow_mut().remove(path)
    }
}

impl Files for FakeFiles {
    fn exists(&self, path: &str) -> Result<bool, PortError> {
        Ok(self.files.borrow().contains_key(path))
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| PortError::Io(format!("missing file: {path}")))
    }

    fn list(&self, directory: &str) -> Result<Vec<String>, PortError> {
        let prefix = if directory.ends_with('/') {
            directory.to_owned()
        } else {
            format!("{directory}/")
        };
        let mut names: Vec<String> = self
            .files
            .borrow()
            .keys()
            .filter_map(|path| path.strip_prefix(&prefix))
            .map(|rest| rest.split('/').next().unwrap_or(rest).to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }
}

/// Process observation boundary (no shell or script launcher in this stage).
///
/// `locate_codex`, `spawn_app_server` and `open_login_browser` have unavailable
/// defaults so simple test fakes keep working. The C-2b-1c login flow uses
/// these injected hooks to exercise a fake `app-server` without any live
/// process; `NativeProcess` provides the real Windows implementation.
pub trait ProcessPort {
    fn desktop_started_at(&self) -> Option<i64> {
        None
    }
    fn desktop_turn_active(&self, _thread: &str, _turn: &str) -> bool {
        false
    }
    fn can_stop_desktop(&self, _home: &std::path::Path, _now: i64) -> bool {
        true
    }
    fn usage_home(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn choose_paths(&self, _kind: &str, _name: &str) -> Result<Vec<std::path::PathBuf>, PortError> {
        Err(PortError::Unavailable)
    }
    fn open_exchange(&self, _url: &str) -> Result<(), PortError> {
        Err(PortError::Unavailable)
    }
    fn desktop_turn_owner(&self, _pid: u32, _started: i64, _thread: &str, _turn: &str) -> bool {
        false
    }
    fn read_clipboard(&self) -> Result<String, PortError> {
        Err(PortError::Unavailable)
    }
    fn copy_text(&self, _text: &str) -> Result<(), PortError> {
        Err(PortError::Unavailable)
    }
    fn chatgpt_running(&self) -> Result<bool, PortError>;
    fn running_names(&self) -> Result<Vec<String>, PortError>;

    /// Windows session that owns this process; native processes outside this
    /// session are never stopped or restarted.
    fn current_session_id(&self) -> Result<u32, PortError> {
        Ok(0)
    }

    /// Packaged desktop (ChatGPT.exe) processes in the current Windows session.
    fn desktop_processes(&self) -> Result<Vec<DesktopProcess>, PortError> {
        if self.chatgpt_running()? {
            Ok(vec![DesktopProcess {
                pid: 1,
                session_id: self.current_session_id()?,
            }])
        } else {
            Ok(Vec::new())
        }
    }

    /// Stop only the packaged desktop processes in the current session.
    fn stop_desktop(&self) -> Result<(), PortError> {
        Err(PortError::Unavailable)
    }

    /// Open only the configured project repository.
    fn open_repository(&self) -> Result<(), PortError> {
        Err(PortError::Unavailable)
    }

    /// Activate the installed desktop app through the Windows shell.
    fn start_desktop(&self) -> Result<(), PortError> {
        Err(PortError::Unavailable)
    }

    /// Wait until a desktop window is present; `Ok(false)` means timed out.
    fn wait_desktop_window(&self, _timeout_ms: u64) -> Result<bool, PortError> {
        Err(PortError::Unavailable)
    }

    /// Focus an existing desktop task without launching another client.
    fn open_desktop_task(&self, _thread_id: &str) -> Result<bool, PortError> {
        Err(PortError::Unavailable)
    }

    fn locate_codex(&self) -> Result<PathBuf, PortError> {
        Err(PortError::Unavailable)
    }

    fn spawn_app_server(
        &self,
        _launch: &AppServerLaunch,
    ) -> Result<Box<dyn AppServerConnection>, PortError> {
        Err(PortError::Unavailable)
    }

    fn open_login_browser(
        &self,
        _request: &BrowserLaunch,
    ) -> Result<Option<Box<dyn ChildProcess>>, PortError> {
        Err(PortError::Unavailable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopProcess {
    pub pid: u32,
    pub session_id: u32,
}

/// One native `codex.exe app-server` launch request. The environment is
/// already stripped by the login flow; no shell or `.cmd` launcher is used.
#[derive(Clone)]
pub struct AppServerLaunch {
    pub codex: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

impl AppServerLaunch {
    pub fn env_value(&self, key: &str) -> Option<&OsStr> {
        self.env
            .iter()
            .rev()
            .find(|(name, _)| name.to_string_lossy().eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_os_str())
    }
}

/// One line-oriented JSON-RPC connection to a spawned `app-server`.
pub trait AppServerConnection {
    fn send_line(&mut self, line: &str) -> Result<(), PortError>;
    /// Wait up to `timeout_ms` for one stdout line. `Ok(None)` is a normal
    /// timeout; a closed pipe is an error.
    fn recv_line(&mut self, timeout_ms: u64) -> Result<Option<String>, PortError>;
    fn close(&mut self);
}

/// A browser child owned by the login flow (only private-profile browsers).
pub trait ChildProcess {
    fn is_exited(&mut self) -> bool;
    fn terminate(&mut self);
}

#[derive(Clone)]
pub struct BrowserLaunch {
    pub url: String,
    pub reuse_existing: bool,
    pub profile_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

impl fmt::Debug for BrowserLaunch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowserLaunch")
            .field("reuse_existing", &self.reuse_existing)
            .field("profile_dir", &self.profile_dir)
            .field("url", &"<redacted>")
            .finish()
    }
}

/// Default unavailable process implementation.
pub struct UnavailableProcess;

impl ProcessPort for UnavailableProcess {
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Err(PortError::Unavailable)
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Err(PortError::Unavailable)
    }
}

/// Synthetic process state for tests.
#[derive(Clone)]
pub struct FakeProcess {
    clipboard: Rc<RefCell<String>>,
    chatgpt_running: Rc<RefCell<bool>>,
    names: Rc<RefCell<Vec<String>>>,
    current_session: Rc<RefCell<u32>>,
    desktop: Rc<RefCell<Vec<DesktopProcess>>>,
    stop_script: Rc<RefCell<VecDeque<Result<(), PortError>>>>,
    start_script: Rc<RefCell<VecDeque<bool>>>,
    wait_script: Rc<RefCell<VecDeque<bool>>>,
    stopped_pids: Rc<RefCell<Vec<u32>>>,
    launched_pids: Rc<RefCell<Vec<u32>>>,
    stop_calls: Rc<RefCell<usize>>,
    start_calls: Rc<RefCell<usize>>,
    wait_timeouts: Rc<RefCell<Vec<u64>>>,
    opened_tasks: Rc<RefCell<Vec<String>>>,
    next_pid: Rc<RefCell<u32>>,
}

impl FakeProcess {
    pub fn new(chatgpt_running: bool) -> Self {
        let process = Self {
            clipboard: Rc::default(),
            chatgpt_running: Rc::new(RefCell::new(chatgpt_running)),
            names: Rc::new(RefCell::new(Vec::new())),
            current_session: Rc::new(RefCell::new(0)),
            desktop: Rc::new(RefCell::new(Vec::new())),
            stop_script: Rc::new(RefCell::new(VecDeque::new())),
            start_script: Rc::new(RefCell::new(VecDeque::new())),
            wait_script: Rc::new(RefCell::new(VecDeque::new())),
            stopped_pids: Rc::new(RefCell::new(Vec::new())),
            launched_pids: Rc::new(RefCell::new(Vec::new())),
            stop_calls: Rc::new(RefCell::new(0)),
            start_calls: Rc::new(RefCell::new(0)),
            wait_timeouts: Rc::new(RefCell::new(Vec::new())),
            opened_tasks: Rc::new(RefCell::new(Vec::new())),
            next_pid: Rc::new(RefCell::new(100)),
        };
        if chatgpt_running {
            process.desktop.borrow_mut().push(DesktopProcess {
                pid: 1,
                session_id: 0,
            });
        }
        process
    }

    pub fn set_chatgpt_running(&self, running: bool) {
        *self.chatgpt_running.borrow_mut() = running;
        let session = *self.current_session.borrow();
        let mut desktop = self.desktop.borrow_mut();
        if running && !desktop.iter().any(|item| item.session_id == session) {
            desktop.push(DesktopProcess {
                pid: *self.next_pid.borrow(),
                session_id: session,
            });
            *self.next_pid.borrow_mut() += 1;
        } else if !running {
            desktop.clear();
        }
    }

    pub fn set_running_names(&self, names: Vec<String>) {
        *self.names.borrow_mut() = names;
    }

    pub fn set_current_session(&self, session_id: u32) {
        *self.current_session.borrow_mut() = session_id;
        *self.chatgpt_running.borrow_mut() = self
            .desktop
            .borrow()
            .iter()
            .any(|item| item.session_id == session_id);
    }

    pub fn set_desktop_processes(&self, processes: &[(u32, u32)]) {
        *self.desktop.borrow_mut() = processes
            .iter()
            .map(|(pid, session_id)| DesktopProcess {
                pid: *pid,
                session_id: *session_id,
            })
            .collect();
        let session = *self.current_session.borrow();
        *self.chatgpt_running.borrow_mut() = self
            .desktop
            .borrow()
            .iter()
            .any(|item| item.session_id == session);
    }

    pub fn push_stop_result(&self, result: Result<(), PortError>) {
        self.stop_script.borrow_mut().push_back(result);
    }

    pub fn push_start_result(&self, result: bool) {
        self.start_script.borrow_mut().push_back(result);
    }

    pub fn push_wait_result(&self, result: bool) {
        self.wait_script.borrow_mut().push_back(result);
    }

    pub fn stopped_pids(&self) -> Vec<u32> {
        self.stopped_pids.borrow().clone()
    }

    pub fn launched_pids(&self) -> Vec<u32> {
        self.launched_pids.borrow().clone()
    }

    pub fn stop_calls(&self) -> usize {
        *self.stop_calls.borrow()
    }

    pub fn start_calls(&self) -> usize {
        *self.start_calls.borrow()
    }

    pub fn wait_timeouts(&self) -> Vec<u64> {
        self.wait_timeouts.borrow().clone()
    }

    pub fn opened_tasks(&self) -> Vec<String> {
        self.opened_tasks.borrow().clone()
    }
}

impl ProcessPort for FakeProcess {
    fn read_clipboard(&self) -> Result<String, PortError> {
        Ok(self.clipboard.borrow().clone())
    }
    fn copy_text(&self, text: &str) -> Result<(), PortError> {
        *self.clipboard.borrow_mut() = text.to_owned();
        Ok(())
    }
    fn open_repository(&self) -> Result<(), PortError> {
        Ok(())
    }

    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Ok(*self.chatgpt_running.borrow())
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Ok(self.names.borrow().clone())
    }

    fn current_session_id(&self) -> Result<u32, PortError> {
        Ok(*self.current_session.borrow())
    }

    fn desktop_processes(&self) -> Result<Vec<DesktopProcess>, PortError> {
        let session = *self.current_session.borrow();
        Ok(self
            .desktop
            .borrow()
            .iter()
            .filter(|item| item.session_id == session)
            .cloned()
            .collect())
    }

    fn stop_desktop(&self) -> Result<(), PortError> {
        *self.stop_calls.borrow_mut() += 1;
        if let Some(Err(error)) = self.stop_script.borrow_mut().pop_front() {
            return Err(error);
        }
        let session = *self.current_session.borrow();
        let mut desktop = self.desktop.borrow_mut();
        let mut stopped = self.stopped_pids.borrow_mut();
        let mut remaining = Vec::new();
        for item in desktop.drain(..) {
            if item.session_id == session {
                stopped.push(item.pid);
            } else {
                remaining.push(item);
            }
        }
        *desktop = remaining;
        *self.chatgpt_running.borrow_mut() = desktop.iter().any(|item| item.session_id == session);
        Ok(())
    }

    fn start_desktop(&self) -> Result<(), PortError> {
        *self.start_calls.borrow_mut() += 1;
        if let Some(false) = self.start_script.borrow_mut().pop_front() {
            return Err(PortError::Io("desktop start failed".to_owned()));
        }
        let session = *self.current_session.borrow();
        let pid = *self.next_pid.borrow();
        *self.next_pid.borrow_mut() += 1;
        self.desktop.borrow_mut().push(DesktopProcess {
            pid,
            session_id: session,
        });
        self.launched_pids.borrow_mut().push(pid);
        *self.chatgpt_running.borrow_mut() = true;
        Ok(())
    }

    fn wait_desktop_window(&self, timeout_ms: u64) -> Result<bool, PortError> {
        self.wait_timeouts.borrow_mut().push(timeout_ms);
        if let Some(result) = self.wait_script.borrow_mut().pop_front() {
            return Ok(result);
        }
        Ok(!self.desktop_processes()?.is_empty())
    }

    fn open_desktop_task(&self, thread_id: &str) -> Result<bool, PortError> {
        self.opened_tasks.borrow_mut().push(thread_id.to_owned());
        Ok(true)
    }
}

/// Real Windows process implementation used by native login wiring.
///
/// It only launches a native `codex.exe` directly (never a shell or `.cmd`
/// shim); npm-installed shims are resolved to the native binary beside them.
/// Browser URLs open through the OS association or a private browser profile.
/// Lifecycle/tray observation for other methods arrives later.
pub struct NativeProcess;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexArch {
    X64,
    Arm64,
}

impl CodexArch {
    fn current() -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            Self::Arm64
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            Self::X64
        }
    }

    fn other(self) -> Self {
        match self {
            Self::X64 => Self::Arm64,
            Self::Arm64 => Self::X64,
        }
    }

    fn package(self) -> &'static str {
        match self {
            Self::X64 => "codex-win32-x64",
            Self::Arm64 => "codex-win32-arm64",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::X64 => "x86_64-pc-windows-msvc",
            Self::Arm64 => "aarch64-pc-windows-msvc",
        }
    }

    fn machine(self) -> u16 {
        match self {
            Self::X64 => 0x8664,
            Self::Arm64 => 0xaa64,
        }
    }
}

fn locate_codex_on_path() -> Result<PathBuf, PortError> {
    locate_codex_in_path(std::env::var_os("PATH").as_deref(), CodexArch::current())
}

fn locate_codex_in_path(path: Option<&OsStr>, arch: CodexArch) -> Result<PathBuf, PortError> {
    let Some(path) = path else {
        return Err(PortError::Invalid("未找到原生 codex.exe".to_owned()));
    };
    let directories: Vec<PathBuf> = std::env::split_paths(path).collect();
    // A native executable directly on PATH always beats any npm shim.
    for directory in &directories {
        let candidate = directory.join("codex.exe");
        if crate::codex_fetch::valid_executable(&candidate, arch.machine()) {
            return Ok(candidate);
        }
    }
    let mut saw_shim = false;
    for directory in &directories {
        for name in ["codex.cmd", "codex.ps1"] {
            let shim = directory.join(name);
            if shim.is_file() {
                saw_shim = true;
                if let Some(found) = locate_codex_from_shim(&shim, arch) {
                    return Ok(found);
                }
            }
        }
        // npm's global bin directory can still hold the package when its
        // shim is missing, renamed or linked from elsewhere.
        let package = directory.join("node_modules").join("@openai").join("codex");
        if let Some(found) = locate_npm_codex_in(&package, arch) {
            return Ok(found);
        }
    }
    let message = if saw_shim {
        "未找到原生 codex.exe（不支持 .cmd 回退）"
    } else {
        "未找到原生 codex.exe"
    };
    Err(PortError::Invalid(message.to_owned()))
}

/// Resolve the native binary referenced by an npm `codex.cmd` / `codex.ps1`
/// shim. The shim is only read as text; nothing from it is passed to a shell.
fn locate_codex_from_shim(shim: &Path, arch: CodexArch) -> Option<PathBuf> {
    use std::io::Read;
    let file = std::fs::File::open(shim).ok()?;
    let mut bytes = Vec::new();
    file.take(64 * 1024).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let directory = shim.parent()?;
    for token in shim_tokens(&text) {
        let Some(candidate) = resolve_shim_token(&token, directory) else {
            continue;
        };
        let Some(name) = candidate.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case("codex.exe")
            && crate::codex_fetch::valid_executable(&candidate, arch.machine())
        {
            return Some(candidate);
        } else if name.eq_ignore_ascii_case("codex.js") && candidate.is_file() {
            let package = candidate.parent()?.parent()?;
            if let Some(found) = locate_npm_codex_in(package, arch) {
                return Some(found);
            }
        }
    }
    None
}

fn shim_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in text.chars() {
        match quote {
            Some(delimiter) => {
                if ch == delimiter || ch == '\n' || ch == '\r' {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                    quote = Some(ch);
                } else if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '(' | ')' | ',') {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn replace_ascii_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let needle = needle.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if index + needle.len() <= bytes.len()
            && bytes[index..index + needle.len()]
                .iter()
                .zip(needle)
                .all(|(left, right)| left.eq_ignore_ascii_case(right))
        {
            output.push_str(replacement);
            index += needle.len();
        } else {
            let ch = text[index..].chars().next().expect("valid UTF-8 boundary");
            output.push(ch);
            index += ch.len_utf8();
        }
    }
    output
}

fn resolve_shim_token(token: &str, directory: &Path) -> Option<PathBuf> {
    let mut text = token.trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let base = directory.to_string_lossy().into_owned();
    let base_with_separator = format!("{base}{}", std::path::MAIN_SEPARATOR);
    for (marker, replacement) in [
        ("%~dp0", base_with_separator.as_str()),
        ("%dp0%", base.as_str()),
        ("${basedir}", base.as_str()),
        ("$basedir", base.as_str()),
        ("${PSScriptRoot}", base.as_str()),
        ("$PSScriptRoot", base.as_str()),
    ] {
        text = replace_ascii_case_insensitive(&text, marker, replacement);
    }
    if text.is_empty() || text.contains('%') || text.starts_with('$') {
        return None;
    }
    let normalized = if std::path::MAIN_SEPARATOR == '\\' {
        text.replace('/', "\\")
    } else {
        text.replace('\\', "/")
    };
    let mut path = PathBuf::from(normalized);
    if !path.is_absolute() {
        path = directory.join(path);
    }
    if !shim_target_allowed(&path, directory) {
        return None;
    }
    Some(path)
}

fn normalized_absolute(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    let mut result = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(prefix) => result.push(prefix.as_os_str()),
            std::path::Component::RootDir => result.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !result.pop() {
                    return None;
                }
            }
            std::path::Component::Normal(part) => result.push(part),
        }
    }
    Some(result)
}

fn shim_target_allowed(path: &Path, directory: &Path) -> bool {
    let Some(directory_abs) = normalized_absolute(directory) else {
        return false;
    };
    let Some(path_abs) = normalized_absolute(path) else {
        return false;
    };
    if !path_abs.starts_with(&directory_abs) {
        return false;
    }
    if let (Ok(real_directory), Ok(real_target)) = (
        std::fs::canonicalize(directory),
        std::fs::canonicalize(&path_abs),
    ) {
        return real_target.starts_with(real_directory);
    }
    true
}

fn locate_npm_codex_in(package: &Path, arch: CodexArch) -> Option<PathBuf> {
    let nested = package.join("node_modules").join("@openai");
    let sibling = package.parent()?;
    for candidate_arch in [arch, arch.other()] {
        let platform = candidate_arch.package();
        let target = candidate_arch.target();
        let candidates = [
            nested
                .join(platform)
                .join("vendor")
                .join(target)
                .join("bin")
                .join("codex.exe"),
            package
                .join("vendor")
                .join(target)
                .join("bin")
                .join("codex.exe"),
            sibling
                .join(platform)
                .join("vendor")
                .join(target)
                .join("bin")
                .join("codex.exe"),
        ];
        if let Some(found) = candidates
            .into_iter()
            .find(|path| crate::codex_fetch::valid_executable(path, candidate_arch.machine()))
        {
            return Some(found);
        }
    }
    None
}

#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod dialogs;

impl ProcessPort for NativeProcess {
    #[cfg(windows)]
    fn desktop_started_at(&self) -> Option<i64> {
        crate::desktop_resume::desktop_since()
    }
    #[cfg(windows)]
    fn desktop_turn_active(&self, thread: &str, turn: &str) -> bool {
        crate::desktop_resume::active(thread, turn)
    }
    #[cfg(windows)]
    fn can_stop_desktop(&self, home: &std::path::Path, now: i64) -> bool {
        crate::desktop_resume::idle(home, now)
    }
    fn usage_home(&self) -> Option<std::path::PathBuf> {
        std::env::var_os("USERPROFILE").map(Into::into)
    }
    #[cfg(windows)]
    fn choose_paths(&self, kind: &str, name: &str) -> Result<Vec<std::path::PathBuf>, PortError> {
        dialogs::choose(kind, name)
    }
    #[cfg(windows)]
    fn open_exchange(&self, url: &str) -> Result<(), PortError> {
        if !url.starts_with("https://") || url.contains(['"', '\r', '\n', '\0']) {
            return Err(PortError::Unavailable);
        }
        open_default_browser_url(url)
    }
    fn desktop_turn_owner(&self, pid: u32, started: i64, thread: &str, turn: &str) -> bool {
        crate::desktop_resume::desktop_runtime(pid, started)
            && crate::desktop_resume::no_orca(&crate::OrcaRead::system(), thread, turn)
    }
    #[cfg(windows)]
    fn read_clipboard(&self) -> Result<String, PortError> {
        clipboard::read()
    }
    #[cfg(windows)]
    fn copy_text(&self, text: &str) -> Result<(), PortError> {
        clipboard::write(text)
    }
    #[cfg(windows)]
    fn open_repository(&self) -> Result<(), PortError> {
        open_default_browser_url(&format!("https://github.com/{}", crate::updater::REPO))
    }

    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Ok(!self.desktop_processes()?.is_empty())
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Err(PortError::Unavailable)
    }

    fn current_session_id(&self) -> Result<u32, PortError> {
        #[cfg(windows)]
        {
            win_desktop::current_session_id()
        }
        #[cfg(not(windows))]
        {
            Ok(0)
        }
    }

    fn desktop_processes(&self) -> Result<Vec<DesktopProcess>, PortError> {
        #[cfg(windows)]
        {
            win_desktop::desktop_processes()
        }
        #[cfg(not(windows))]
        {
            Err(PortError::Unavailable)
        }
    }

    fn stop_desktop(&self) -> Result<(), PortError> {
        #[cfg(windows)]
        {
            win_desktop::stop_desktop()
        }
        #[cfg(not(windows))]
        {
            Err(PortError::Unavailable)
        }
    }

    fn start_desktop(&self) -> Result<(), PortError> {
        #[cfg(windows)]
        {
            win_desktop::start_desktop()
        }
        #[cfg(not(windows))]
        {
            Err(PortError::Unavailable)
        }
    }

    fn wait_desktop_window(&self, timeout_ms: u64) -> Result<bool, PortError> {
        #[cfg(windows)]
        {
            win_desktop::wait_desktop_window(timeout_ms)
        }
        #[cfg(not(windows))]
        {
            let _ = timeout_ms;
            Err(PortError::Unavailable)
        }
    }

    fn locate_codex(&self) -> Result<PathBuf, PortError> {
        locate_codex_on_path()
    }

    fn spawn_app_server(
        &self,
        launch: &AppServerLaunch,
    ) -> Result<Box<dyn AppServerConnection>, PortError> {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let mut command = Command::new(&launch.codex);
        command
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .env_clear();
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|_| PortError::Io("无法启动 Codex 登录进程".to_owned()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| PortError::Io("无法连接 Codex 登录进程".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PortError::Io("无法连接 Codex 登录进程".to_owned()))?;
        let (sender, receiver) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Box::new(NativeAppServer {
            child: Some(child),
            stdin: Some(stdin),
            receiver,
        }))
    }

    fn open_login_browser(
        &self,
        request: &BrowserLaunch,
    ) -> Result<Option<Box<dyn ChildProcess>>, PortError> {
        if request.reuse_existing {
            #[cfg(windows)]
            {
                open_default_browser_url(&request.url)?;
                return Ok(None);
            }
            #[cfg(not(windows))]
            {
                let _ = request;
                return Err(PortError::Unavailable);
            }
        }
        let profile = request
            .profile_dir
            .as_ref()
            .ok_or_else(|| PortError::Invalid("登录浏览器目录不可用".to_owned()))?;
        let browser = locate_isolated_browser().ok_or_else(|| {
            PortError::Invalid("请安装 Microsoft Edge 或 Google Chrome".to_owned())
        })?;
        use std::process::{Command, Stdio};
        let mut command = Command::new(browser);
        command
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--new-window")
            .arg(&request.url)
            .current_dir(&request.cwd)
            .env_clear();
        for (key, value) in &request.env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command
            .spawn()
            .map_err(|_| PortError::Io("无法打开登录窗口，请重试".to_owned()))?;
        Ok(Some(Box::new(NativeChild { child: Some(child) })))
    }
}

#[cfg(windows)]
pub(crate) mod win_desktop {
    use super::{DesktopProcess, PortError};
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const GW_OWNER: u32 = 4;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const DESKTOP_AUMID_FALLBACK: &str = "OpenAI.Codex_2p2nqsd0c76g0!App";

    #[repr(C)]
    #[allow(dead_code)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        priority_class: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn GetApplicationUserModelId(process: *mut c_void, length: *mut u32, id: *mut u16) -> i32;
        fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
        fn TerminateProcess(handle: *mut c_void, code: u32) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CreateMutexW(attributes: *const c_void, owner: i32, name: *const u16) -> *mut c_void;
        fn ReleaseMutex(handle: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(
            callback: Option<unsafe extern "system" fn(*mut c_void, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(window: *mut c_void, process_id: *mut u32) -> u32;
        fn IsWindowVisible(window: *mut c_void) -> i32;
        fn IsHungAppWindow(window: *mut c_void) -> i32;
        fn GetWindow(window: *mut c_void, relationship: u32) -> *mut c_void;
    }

    struct OwnedHandle(*mut c_void);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: this wrapper owns the live handle returned by Win32.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub(crate) struct CodexSessionLock(OwnedHandle);

    impl Drop for CodexSessionLock {
        fn drop(&mut self) {
            // SAFETY: the acquiring thread owns this mutex until it drops the guard.
            unsafe { ReleaseMutex(self.0 .0) };
        }
    }

    pub(crate) fn try_codex_session_lock(thread: &str) -> Option<CodexSessionLock> {
        let name: Vec<_> = format!(
            "Local\\ChatGPTnx.CodexResume.{}\0",
            thread.to_ascii_lowercase()
        )
        .encode_utf16()
        .collect();
        // SAFETY: the name is NUL-terminated and null selects default security.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let handle = OwnedHandle(handle);
        // SAFETY: the mutex handle is live. Both normal and abandoned waits acquire it.
        matches!(unsafe { WaitForSingleObject(handle.0, 0) }, 0 | 0x80)
            .then(|| CodexSessionLock(handle))
    }

    fn wide_name(entry: &ProcessEntry32W) -> String {
        let end = entry
            .exe_file
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(entry.exe_file.len());
        String::from_utf16_lossy(&entry.exe_file[..end])
    }

    pub fn current_session_id() -> Result<u32, PortError> {
        let mut session = 0u32;
        // SAFETY: GetCurrentProcessId has no preconditions and session is a
        // valid writable out pointer for the call.
        let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
        if ok == 0 {
            return Err(PortError::Io("无法识别当前 Windows 会话".to_owned()));
        }
        Ok(session)
    }

    fn process_session(pid: u32) -> Result<u32, PortError> {
        let mut session = 0u32;
        // SAFETY: session is a valid writable out pointer.
        let ok = unsafe { ProcessIdToSessionId(pid, &mut session) };
        if ok == 0 {
            return Err(PortError::Io("无法识别桌面进程的 Windows 会话".to_owned()));
        }
        Ok(session)
    }

    /// Resolve the Windows session of each desktop process, failing closed when
    /// any queried session cannot be determined.
    pub fn resolve_session_processes(
        entries: &[(String, u32)],
        session: u32,
        mut lookup: impl FnMut(u32) -> Result<u32, PortError>,
    ) -> Result<Vec<DesktopProcess>, PortError> {
        let mut result = Vec::new();
        for (name, pid) in entries {
            if !name.eq_ignore_ascii_case("ChatGPT.exe") {
                continue;
            }
            let process_session = lookup(*pid)?;
            if process_session == session {
                result.push(DesktopProcess {
                    pid: *pid,
                    session_id: process_session,
                });
            }
        }
        Ok(result)
    }

    pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
        // SAFETY: The snapshot is owned and entry size is initialized before enumeration.
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if raw == INVALID_HANDLE_VALUE || raw.is_null() {
                return None;
            }
            let snapshot = OwnedHandle(raw);
            let mut item: ProcessEntry32W = std::mem::zeroed();
            item.size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut more = Process32FirstW(snapshot.0, &mut item);
            while more != 0 {
                if item.process_id == pid {
                    return Some(item.parent_process_id);
                }
                more = Process32NextW(snapshot.0, &mut item);
            }
            None
        }
    }
    pub fn desktop_processes() -> Result<Vec<DesktopProcess>, PortError> {
        let session = current_session_id()?;
        resolve_session_processes(
            &named_processes(&["ChatGPT.exe"])?,
            session,
            process_session,
        )
    }

    pub(crate) fn codex_processes() -> Result<Vec<u32>, PortError> {
        let session = current_session_id()?;
        let mut pids = Vec::new();
        for (_, pid) in named_processes(&[
            "codex.exe",
            "codex-x86_64-pc-windows-msvc.exe",
            "codex-aarch64-pc-windows-msvc.exe",
        ])? {
            if process_session(pid)? == session {
                pids.push(pid);
            }
        }
        Ok(pids)
    }

    fn named_processes(executables: &[&str]) -> Result<Vec<(String, u32)>, PortError> {
        // SAFETY: snapshot is created with no preconditions and checked below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return Err(PortError::Io("无法枚举当前会话的桌面进程".to_owned()));
        }
        let snapshot = OwnedHandle(snapshot);
        // SAFETY: this POD layout matches PROCESSENTRY32W; zeroed is valid.
        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut entries = Vec::new();
        // SAFETY: snapshot is live and entry is valid writable storage.
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
        if !more {
            return Err(PortError::Io("无法读取当前进程列表".to_owned()));
        }
        while more {
            let name = wide_name(&entry);
            if executables.iter().any(|exe| name.eq_ignore_ascii_case(exe)) {
                entries.push((name, entry.process_id));
            }
            // SAFETY: snapshot is live and entry is valid writable storage.
            more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
        }
        Ok(entries)
    }

    pub fn stop_desktop() -> Result<(), PortError> {
        let deadline =
            Instant::now() + Duration::from_millis(crate::account_switch::DEFAULT_DESKTOP_STOP_MS);
        let processes = desktop_processes()?;
        if !processes.is_empty() {
            let ids: std::collections::BTreeSet<_> = processes
                .iter()
                .filter_map(|process| process_app_id(process.pid))
                .collect();
            RESTART_APP_ID.with(|saved| {
                *saved.borrow_mut() = if ids.len() == 1 {
                    ids.into_iter().next()
                } else {
                    None
                };
            });
        }
        for process in processes {
            // SAFETY: process_id came from a live process enumeration; access
            // requests only terminate/synchronize and a null handle is checked.
            let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, process.pid) };
            if handle.is_null() {
                continue;
            }
            let handle = OwnedHandle(handle);
            // SAFETY: handle is a live process handle opened for terminate.
            unsafe { TerminateProcess(handle.0, 1) };
        }
        loop {
            if desktop_processes()?.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(PortError::Timeout);
            }
            crate::webview_host::wait_for_desktop(Duration::from_millis(150));
        }
    }

    thread_local! {
        static RESTART_APP_ID: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    fn process_app_id(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let handle = OwnedHandle(handle);
        let mut app = [0u16; 512];
        let mut len = app.len() as u32;
        if unsafe { GetApplicationUserModelId(handle.0, &mut len, app.as_mut_ptr()) } != 0 {
            return None;
        }
        let id = String::from_utf16(&app[..app.iter().position(|&c| c == 0)?]).ok()?;
        id.contains('!').then_some(id)
    }

    pub fn start_desktop() -> Result<(), PortError> {
        use std::process::{Command, Stdio};
        let aumid = std::env::var("CHATGPTNX_DESKTOP_AUMID")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| RESTART_APP_ID.with(|saved| saved.borrow().clone()))
            .unwrap_or_else(|| DESKTOP_AUMID_FALLBACK.to_owned());
        let neutral_dir = std::env::var_os("WINDIR")
            .or_else(|| std::env::var_os("SystemRoot"))
            .unwrap_or_else(|| std::ffi::OsString::from("C:\\Windows"));
        Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{aumid}"))
            .current_dir(neutral_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|_| PortError::Io("无法启动桌面客户端".to_owned()))
    }

    struct WindowSearch {
        pids: Vec<u32>,
        found: bool,
    }

    unsafe extern "system" fn find_visible_window(window: *mut c_void, lparam: isize) -> i32 {
        let search = lparam as *mut WindowSearch;
        if search.is_null() {
            return 1;
        }
        let mut pid = 0u32;
        // SAFETY: window is supplied by EnumWindows and pid is valid storage.
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
        }
        // SAFETY: caller passes a pointer to a live WindowSearch for the
        // duration of EnumWindows.
        let search = unsafe { &mut *search };
        // SAFETY: window is supplied by EnumWindows.
        if search.pids.contains(&pid)
            && unsafe {
                IsWindowVisible(window) != 0
                    && GetWindow(window, GW_OWNER).is_null()
                    && IsHungAppWindow(window) == 0
            }
        {
            search.found = true;
            return 0;
        }
        1
    }

    fn has_visible_window(pids: &[u32]) -> bool {
        let mut search = WindowSearch {
            pids: pids.to_vec(),
            found: false,
        };
        let ptr = (&mut search as *mut WindowSearch) as isize;
        // SAFETY: ptr points to a live WindowSearch for the duration of
        // EnumWindows and the callback only accesses that value.
        unsafe {
            EnumWindows(Some(find_visible_window), ptr);
        }
        search.found
    }

    pub fn wait_desktop_window(timeout_ms: u64) -> Result<bool, PortError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let processes = desktop_processes()?;
            let pids: Vec<u32> = processes.iter().map(|item| item.pid).collect();
            if !pids.is_empty() && has_visible_window(&pids) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            crate::webview_host::wait_for_desktop(Duration::from_millis(200));
        }
    }
}

#[cfg(windows)]
pub use win_desktop::resolve_session_processes;

fn locate_isolated_browser() -> Option<PathBuf> {
    for relative in [
        "Microsoft/Edge/Application/msedge.exe",
        "Google/Chrome/Application/chrome.exe",
    ] {
        for key in ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"] {
            if let Some(base) = std::env::var_os(key) {
                let path = PathBuf::from(&base).join(relative);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn open_default_browser_url(url: &str) -> Result<(), PortError> {
    use std::ffi::c_void;
    use std::ptr::null;
    const SW_SHOWNORMAL: i32 = 1;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> *mut c_void;
    }
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let operation = wide("open");
    let file = wide(url);
    // SAFETY: both UTF-16 buffers are NUL-terminated for the duration of the
    // call and optional pointer arguments are null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) <= 32 {
        return Err(PortError::Io("无法打开登录窗口，请重试".to_owned()));
    }
    Ok(())
}

struct NativeAppServer {
    child: Option<std::process::Child>,
    stdin: Option<std::process::ChildStdin>,
    receiver: std::sync::mpsc::Receiver<String>,
}

impl AppServerConnection for NativeAppServer {
    fn send_line(&mut self, line: &str) -> Result<(), PortError> {
        use std::io::Write;
        let stream = self
            .stdin
            .as_mut()
            .ok_or_else(|| PortError::Io("登录进程已关闭".to_owned()))?;
        stream
            .write_all(line.as_bytes())
            .and_then(|_| stream.write_all(b"\n"))
            .and_then(|_| stream.flush())
            .map_err(|_| PortError::Io("登录进程已关闭".to_owned()))
    }

    fn recv_line(&mut self, timeout_ms: u64) -> Result<Option<String>, PortError> {
        match self
            .receiver
            .recv_timeout(std::time::Duration::from_millis(timeout_ms))
        {
            Ok(line) => Ok(Some(line)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(child) = self.child.as_mut() {
                    if child.try_wait().ok().flatten().is_some() {
                        return Err(PortError::Io("登录进程已退出".to_owned()));
                    }
                }
                Ok(None)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(PortError::Io("登录进程已退出".to_owned()))
            }
        }
    }

    fn close(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct NativeChild {
    child: Option<std::process::Child>,
}

impl ChildProcess for NativeChild {
    fn is_exited(&mut self) -> bool {
        self.child
            .as_mut()
            .and_then(|child| child.try_wait().ok().flatten())
            .is_some()
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// HTTP transport boundary; live quota/login networking arrives in C-2b-1c.
pub trait HttpPort {
    fn probe_relay(
        &self,
        _origin: &str,
        _identity: Option<&crate::relay_client::RelayIdentity>,
    ) -> Result<(), &'static str> {
        Err("无法测试中继")
    }
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError>;

    fn send_bounded(
        &self,
        request: &HttpRequest,
        limit: usize,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<HttpResponse, PortError> {
        let response = self.send(request)?;
        if cancel.load(std::sync::atomic::Ordering::Acquire) || response.body.len() > limit {
            return Err(PortError::Io(
                "request cancelled or response exceeds limit".into(),
            ));
        }
        Ok(response)
    }

    /// Send using a timeout budget derived from the caller's shared deadline.
    /// Default fakes remain compatible by forwarding to `send`.
    fn send_with_timeout(
        &self,
        request: &HttpRequest,
        timeout_ms: u64,
    ) -> Result<HttpResponse, PortError> {
        let _ = timeout_ms;
        self.send(request)
    }

    /// Report when the request reaches the transport's send call. The default
    /// adapter can confirm a send only when it receives an HTTP response.
    fn send_quota(
        &self,
        request: &HttpRequest,
        timeout_ms: u64,
        cancel: Option<&crate::login::CancelFlag>,
        on_send: &mut dyn FnMut(),
    ) -> Result<HttpResponse, PortError> {
        if cancel.is_some_and(crate::login::CancelFlag::is_cancelled) {
            return Err(PortError::Cancelled);
        }
        let response = self.send_with_timeout(request, timeout_ms)?;
        on_send();
        Ok(response)
    }
}

/// Default unavailable HTTP implementation.
pub struct UnavailableHttp;

impl HttpPort for UnavailableHttp {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, PortError> {
        Err(PortError::Unavailable)
    }
}

/// Scripted HTTP fake that records requests and serves queued responses.
#[derive(Clone, Default)]
pub struct FakeHttp {
    requests: Rc<RefCell<Vec<HttpRequest>>>,
    responses: Rc<RefCell<VecDeque<Result<HttpResponse, PortError>>>>,
}

impl FakeHttp {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_response(&self, response: HttpResponse) {
        self.responses.borrow_mut().push_back(Ok(response));
    }

    pub fn push_error(&self, error: PortError) {
        self.responses.borrow_mut().push_back(Err(error));
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.borrow().clone()
    }
}

impl HttpPort for FakeHttp {
    fn send_quota(
        &self,
        request: &HttpRequest,
        _timeout_ms: u64,
        cancel: Option<&crate::login::CancelFlag>,
        on_send: &mut dyn FnMut(),
    ) -> Result<HttpResponse, PortError> {
        if cancel.is_some_and(crate::login::CancelFlag::is_cancelled) {
            return Err(PortError::Cancelled);
        }
        on_send();
        self.send(request)
    }

    fn probe_relay(
        &self,
        origin: &str,
        identity: Option<&crate::relay_client::RelayIdentity>,
    ) -> Result<(), &'static str> {
        let response = self
            .send(&HttpRequest {
                method: "GET".into(),
                url: format!(
                    "wss://{}/_relay/host",
                    origin.trim_start_matches("https://")
                ),
                headers: vec![],
                body: vec![],
            })
            .map_err(|_| "检查公网地址、DNS 与端口")?;
        if response.status != 101 {
            return Err("检查 WSS 转发与子协议");
        }
        if identity.is_some() && response.body != b"ready" {
            return Err("中继未确认电脑登记");
        }
        Ok(())
    }
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
        self.requests.borrow_mut().push(request.clone());
        self.responses
            .borrow_mut()
            .pop_front()
            .unwrap_or(Err(PortError::Unavailable))
    }
}

/// Empty cached report used before the desktop usage scanner exists.
pub fn empty_agent_usage_report() -> Json {
    Json::object([
        ("available", Json::Object(Vec::new())),
        ("rows", Json::Array(Vec::new())),
        ("stats", Json::Object(Vec::new())),
        ("costs", Json::Array(Vec::new())),
        ("pending", Json::Bool(false)),
    ])
}

/// Read-only Orca history/usage boundary (SQLite wiring arrives in C-2b-1b).
pub trait OrcaReadPort {
    fn resume_details(&self) -> Result<Json, PortError>;
    fn cached_agent_usage(&self) -> Result<Json, PortError>;

    fn mark_resume_seen(&self, _session_id: &str) -> Result<Json, PortError> {
        Err(PortError::Unavailable)
    }

    fn clear_resume_history(&self) -> Result<Json, PortError> {
        Err(PortError::Unavailable)
    }

    fn retry_resume_task(
        &self,
        _revision: &str,
        _thread_id: &str,
        _confirm: bool,
    ) -> Result<Json, PortError> {
        Err(PortError::Unavailable)
    }

    /// Optional compact resume summary derived from the same read-only state
    /// as `resume_details`. The default keeps simple fakes working while the
    /// real adapter can compute the summary in one snapshot.
    fn resume_summary(&self) -> Result<Option<Json>, PortError> {
        let value = self.resume_details()?;
        let groups = value.as_array().unwrap_or(&[]);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0);
        Ok(nx_continuation::presenter::build_summary(groups, None, now))
    }
}

/// Default unavailable Orca read implementation.
pub struct UnavailableOrcaRead;

impl OrcaReadPort for UnavailableOrcaRead {
    fn resume_details(&self) -> Result<Json, PortError> {
        Err(PortError::Unavailable)
    }

    fn cached_agent_usage(&self) -> Result<Json, PortError> {
        Err(PortError::Unavailable)
    }
}

/// Deterministic Orca read fake.
#[derive(Clone)]
pub struct FakeOrcaRead {
    resume_details: Rc<RefCell<Json>>,
    cached_agent_usage: Rc<RefCell<Json>>,
}

impl Default for FakeOrcaRead {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeOrcaRead {
    pub fn new() -> Self {
        Self {
            resume_details: Rc::new(RefCell::new(Json::Array(Vec::new()))),
            cached_agent_usage: Rc::new(RefCell::new(empty_agent_usage_report())),
        }
    }

    pub fn set_resume_details(&self, details: Json) {
        *self.resume_details.borrow_mut() = details;
    }

    pub fn set_cached_agent_usage(&self, report: Json) {
        *self.cached_agent_usage.borrow_mut() = report;
    }
}

impl OrcaReadPort for FakeOrcaRead {
    fn resume_details(&self) -> Result<Json, PortError> {
        Ok(self.resume_details.borrow().clone())
    }

    fn cached_agent_usage(&self) -> Result<Json, PortError> {
        Ok(self.cached_agent_usage.borrow().clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCall {
    ResizePanel(String),
    NativeAppearance {
        appearance: String,
        material: String,
    },
    SetPanelFocusGuard {
        add_account_open: bool,
        credentials_expanded: bool,
        revision: i64,
        remote_open: bool,
    },
    Hide(String),
    Quit,
}

/// Native window/UI-event boundary. The WebView2/tray host implements this in
/// C-2b-2a; tests record calls through `FakeUi`.
pub trait UiPort {
    fn resize_panel(&self, view: &str) -> Result<(), PortError>;
    fn native_appearance(&self, appearance: &str, material: &str) -> Result<(), PortError>;
    fn set_panel_focus_guard(
        &self,
        add_account_open: bool,
        credentials_expanded: bool,
        revision: i64,
        remote_open: bool,
    ) -> Result<(), PortError>;
    fn hide(&self, reason: &str) -> Result<(), PortError>;
    fn quit(&self) -> Result<(), PortError>;
}

/// Headless UI sink used by the skeleton binary and default service.
pub struct HeadlessUi;

impl UiPort for HeadlessUi {
    fn resize_panel(&self, _view: &str) -> Result<(), PortError> {
        Ok(())
    }

    fn native_appearance(&self, _appearance: &str, _material: &str) -> Result<(), PortError> {
        Ok(())
    }

    fn set_panel_focus_guard(
        &self,
        _add_account_open: bool,
        _credentials_expanded: bool,
        _revision: i64,
        _remote_open: bool,
    ) -> Result<(), PortError> {
        Ok(())
    }

    fn hide(&self, _reason: &str) -> Result<(), PortError> {
        Ok(())
    }

    fn quit(&self) -> Result<(), PortError> {
        Ok(())
    }
}

/// Recording UI fake.
#[derive(Clone, Default)]
pub struct FakeUi {
    calls: Rc<RefCell<Vec<UiCall>>>,
}

impl FakeUi {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn calls(&self) -> Vec<UiCall> {
        self.calls.borrow().clone()
    }

    pub fn take_calls(&self) -> Vec<UiCall> {
        std::mem::take(&mut *self.calls.borrow_mut())
    }
}

impl UiPort for FakeUi {
    fn resize_panel(&self, view: &str) -> Result<(), PortError> {
        self.calls
            .borrow_mut()
            .push(UiCall::ResizePanel(view.to_owned()));
        Ok(())
    }

    fn native_appearance(&self, appearance: &str, material: &str) -> Result<(), PortError> {
        self.calls.borrow_mut().push(UiCall::NativeAppearance {
            appearance: appearance.to_owned(),
            material: material.to_owned(),
        });
        Ok(())
    }

    fn set_panel_focus_guard(
        &self,
        add_account_open: bool,
        credentials_expanded: bool,
        revision: i64,
        remote_open: bool,
    ) -> Result<(), PortError> {
        self.calls.borrow_mut().push(UiCall::SetPanelFocusGuard {
            add_account_open,
            credentials_expanded,
            revision,
            remote_open,
        });
        Ok(())
    }

    fn hide(&self, reason: &str) -> Result<(), PortError> {
        self.calls
            .borrow_mut()
            .push(UiCall::Hide(reason.to_owned()));
        Ok(())
    }

    fn quit(&self) -> Result<(), PortError> {
        self.calls.borrow_mut().push(UiCall::Quit);
        Ok(())
    }
}

/// All replaceable service dependencies.
pub struct Ports {
    pub clock: Box<dyn Clock>,
    pub files: Box<dyn Files>,
    pub process: Box<dyn ProcessPort>,
    pub http: Box<dyn HttpPort>,
    pub orca: Box<dyn OrcaReadPort>,
    pub ui: Box<dyn UiPort>,
}

impl Ports {
    /// Default headless ports: no filesystem, process, network, or UI access.
    pub fn headless() -> Self {
        Self {
            clock: Box::new(SystemClock),
            files: Box::new(UnavailableFiles),
            process: Box::new(UnavailableProcess),
            http: Box::new(UnavailableHttp),
            orca: Box::new(UnavailableOrcaRead),
            ui: Box::new(HeadlessUi),
        }
    }
}

impl Default for Ports {
    fn default() -> Self {
        Self::headless()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    struct CodexPathFixture(PathBuf);

    impl CodexPathFixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("nx-codex-locate-{}", nx_vault::random_hex(8)));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn dir(&self, name: &str) -> PathBuf {
            let directory = self.0.join(name);
            fs::create_dir_all(&directory).unwrap();
            directory
        }
    }

    impl Drop for CodexPathFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"fixture").unwrap();
    }

    fn write_executable(path: &Path, arch: CodexArch) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut bytes = vec![0u8; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&arch.machine().to_le_bytes());
        bytes[70..72].copy_from_slice(&1u16.to_le_bytes());
        bytes[84..86].copy_from_slice(&112u16.to_le_bytes());
        bytes[86..88].copy_from_slice(&0x0002u16.to_le_bytes());
        bytes[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        fs::write(path, bytes).unwrap();
    }

    fn write_shim(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
    }

    fn add_native_package(prefix: &Path, arch: CodexArch) -> PathBuf {
        let executable = prefix
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("node_modules")
            .join("@openai")
            .join(arch.package())
            .join("vendor")
            .join(arch.target())
            .join("bin")
            .join("codex.exe");
        write_executable(&executable, arch);
        executable
    }

    fn joined_path(directories: &[&Path]) -> OsString {
        std::env::join_paths(directories.iter().copied()).unwrap()
    }

    #[test]
    fn locate_codex_on_path_prefers_direct_exe_over_npm_shim() {
        let fixture = CodexPathFixture::new();
        let npm = fixture.dir("npm");
        let direct = fixture.dir("direct");
        write_shim(
            &npm.join("codex.cmd"),
            "@ECHO off\r\n\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        );
        let shimmed = add_native_package(&npm, CodexArch::X64);
        assert!(shimmed.is_file());
        let expected = direct.join("codex.exe");
        write_executable(&expected, CodexArch::X64);

        let path = joined_path(&[&npm, &direct]);
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            expected
        );
    }

    #[test]
    fn locate_codex_on_path_resolves_cmd_shim_to_current_arch_native_exe() {
        let fixture = CodexPathFixture::new();
        let npm = fixture.dir("npm");
        write_shim(
            &npm.join("codex.cmd"),
            "@ECHO off\r\n\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        );
        write_file(&npm.join("node_modules/@openai/codex/bin/codex.js"));
        let arm64 = add_native_package(&npm, CodexArch::Arm64);
        let x64 = add_native_package(&npm, CodexArch::X64);
        assert_ne!(arm64, x64);
        let path = joined_path(&[&npm]);

        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            x64
        );
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::Arm64).unwrap(),
            arm64
        );
    }

    #[test]
    fn locate_codex_on_path_resolves_ps1_shim_and_npm_directory() {
        let fixture = CodexPathFixture::new();
        let ps1 = fixture.dir("ps1");
        write_shim(
            &ps1.join("codex.ps1"),
            "$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\
             & \"$basedir/node_modules/@openai/codex/bin/codex.js\" $args\n",
        );
        write_file(&ps1.join("node_modules/@openai/codex/bin/codex.js"));
        let expected = add_native_package(&ps1, CodexArch::X64);
        let path = joined_path(&[&ps1]);
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            expected
        );

        // The npm package beside a PATH directory resolves even without a shim.
        let package_dir = fixture.dir("global");
        let expected = add_native_package(&package_dir, CodexArch::X64);
        let path = joined_path(&[&package_dir]);
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            expected
        );
    }

    #[test]
    fn locate_codex_on_path_resolves_native_exe_referenced_by_shim() {
        let fixture = CodexPathFixture::new();
        let npm = fixture.dir("npm");
        let expected = npm.join("vendor").join("codex.exe");
        write_executable(&expected, CodexArch::X64);
        write_shim(&npm.join("codex.cmd"), "\"%~dp0vendor\\codex.exe\" %*\r\n");

        let path = joined_path(&[&npm]);
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            expected
        );
    }

    #[test]
    fn locate_codex_on_path_reports_missing_native_exe_for_shim_only() {
        let fixture = CodexPathFixture::new();
        let npm = fixture.dir("npm");
        write_shim(
            &npm.join("codex.cmd"),
            "@ECHO off\r\n\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        );
        write_file(&npm.join("node_modules/@openai/codex/bin/codex.js"));
        let path = joined_path(&[&npm]);

        let error = locate_codex_in_path(Some(&path), CodexArch::X64)
            .expect_err("shim without a native binary must fail");
        match error {
            PortError::Invalid(message) => assert!(message.contains("codex.exe")),
            other => panic!("expected invalid codex error, got {other:?}"),
        }
    }

    #[test]
    fn locate_codex_on_path_rejects_shim_targets_outside_the_shim_directory() {
        let fixture = CodexPathFixture::new();
        let npm = fixture.dir("npm");
        let outside = fixture.dir("outside");
        let escaped = outside.join("codex.exe");
        write_executable(&escaped, CodexArch::X64);
        write_shim(
            &npm.join("codex.cmd"),
            "\"%~dp0..\\outside\\codex.exe\" %*\r\n",
        );
        let path = joined_path(&[&npm]);
        assert!(
            locate_codex_in_path(Some(&path), CodexArch::X64).is_err(),
            "a shim may not escape to a sibling directory"
        );

        write_shim(
            &npm.join("codex.cmd"),
            &format!("\"{}\" %*\r\n", escaped.display()),
        );
        assert!(
            locate_codex_in_path(Some(&path), CodexArch::X64).is_err(),
            "a shim may not reference an absolute executable outside its directory"
        );

        let escaped_js = outside.join("codex.js");
        write_file(&escaped_js);
        write_shim(
            &npm.join("codex.cmd"),
            "\"%~dp0..\\outside\\codex.js\" %*\r\n",
        );
        assert!(
            locate_codex_in_path(Some(&path), CodexArch::X64).is_err(),
            "a shim may not reference a script outside its directory"
        );
    }

    #[test]
    fn locate_codex_on_path_ignores_non_pe_and_wrong_arch_candidates() {
        let fixture = CodexPathFixture::new();
        let bad_direct = fixture.dir("bad-direct");
        write_file(&bad_direct.join("codex.exe"));
        let wrong_arch_direct = fixture.dir("wrong-arch-direct");
        write_executable(&wrong_arch_direct.join("codex.exe"), CodexArch::Arm64);
        let npm = fixture.dir("npm");
        write_shim(
            &npm.join("codex.cmd"),
            "@ECHO off\r\n\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n",
        );
        write_file(&npm.join("node_modules/@openai/codex/bin/codex.js"));
        let expected = add_native_package(&npm, CodexArch::X64);
        let path = joined_path(&[&bad_direct, &wrong_arch_direct, &npm]);
        assert_eq!(
            locate_codex_in_path(Some(&path), CodexArch::X64).unwrap(),
            expected
        );

        let shim_only = fixture.dir("shim-only");
        write_shim(
            &shim_only.join("codex.cmd"),
            "\"%~dp0vendor\\codex.exe\" %*\r\n",
        );
        write_file(&shim_only.join("vendor").join("codex.exe"));
        let path = joined_path(&[&shim_only]);
        assert!(
            locate_codex_in_path(Some(&path), CodexArch::X64).is_err(),
            "non-PE files must never be launched"
        );
    }
}
