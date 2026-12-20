//! Replaceable boundary traits and headless/fake implementations.
//!
//! The service core is single-threaded and only talks to the outside world
//! through these ports. Later batches provide native Windows implementations
//! (DPAPI, WinHTTP, WinSQLite, WebView2, Win32 shell) without changing the
//! service or bridge contract.

use nx_vault::json::Json;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortError {
    Unavailable,
    Io(String),
    Invalid(String),
}

impl fmt::Display for PortError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("port unavailable in this stage"),
            Self::Io(message) | Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PortError {}

/// Wall-clock and monotonic time source.
pub trait Clock {
    fn now_unix(&self) -> i64;
    fn monotonic_ms(&self) -> u64;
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
    unix: Rc<RefCell<i64>>,
    monotonic: Rc<RefCell<u64>>,
}

impl FakeClock {
    pub fn new(unix: i64) -> Self {
        Self {
            unix: Rc::new(RefCell::new(unix)),
            monotonic: Rc::new(RefCell::new(0)),
        }
    }

    pub fn set(&self, unix: i64) {
        *self.unix.borrow_mut() = unix;
    }

    pub fn advance(&self, seconds: i64) {
        *self.unix.borrow_mut() += seconds;
    }

    pub fn set_monotonic(&self, milliseconds: u64) {
        *self.monotonic.borrow_mut() = milliseconds;
    }
}

impl Clock for FakeClock {
    fn now_unix(&self) -> i64 {
        *self.unix.borrow()
    }

    fn monotonic_ms(&self) -> u64 {
        *self.monotonic.borrow()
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
pub trait ProcessPort {
    fn chatgpt_running(&self) -> Result<bool, PortError>;
    fn running_names(&self) -> Result<Vec<String>, PortError>;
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
    chatgpt_running: Rc<RefCell<bool>>,
    names: Rc<RefCell<Vec<String>>>,
}

impl FakeProcess {
    pub fn new(chatgpt_running: bool) -> Self {
        Self {
            chatgpt_running: Rc::new(RefCell::new(chatgpt_running)),
            names: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn set_chatgpt_running(&self, running: bool) {
        *self.chatgpt_running.borrow_mut() = running;
    }

    pub fn set_running_names(&self, names: Vec<String>) {
        *self.names.borrow_mut() = names;
    }
}

impl ProcessPort for FakeProcess {
    fn chatgpt_running(&self) -> Result<bool, PortError> {
        Ok(*self.chatgpt_running.borrow())
    }

    fn running_names(&self) -> Result<Vec<String>, PortError> {
        Ok(self.names.borrow().clone())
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
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError>;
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
    responses: Rc<RefCell<VecDeque<HttpResponse>>>,
}

impl FakeHttp {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_response(&self, response: HttpResponse) {
        self.responses.borrow_mut().push_back(response);
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.borrow().clone()
    }
}

impl HttpPort for FakeHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
        self.requests.borrow_mut().push(request.clone());
        self.responses
            .borrow_mut()
            .pop_front()
            .ok_or(PortError::Unavailable)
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
