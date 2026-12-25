//! Single-threaded serialized service core.
//!
//! State lives in one place, every mutation advances a monotonic revision,
//! and asynchronous work is accepted only through an `operation_id` paired
//! with a cancellation token and the revision at which it started. Late,
//! duplicate, cancelled, or stale results are rejected instead of being
//! applied. Public snapshots are built from explicit allow-lists so secret
//! vault fields can never leak into UI state or diagnostics.

use crate::account_switch::{self, SwitchFailure, SwitchOutcome, SwitchRequest};
use crate::assets::PRODUCT_VERSION;
use crate::bridge;
use crate::codex_fetch;
use crate::login::{self, LoginEngine, LoginFlow, LoginKind};
use crate::panel_focus::{BlurLease, BlurLeases, BlurReason};
use crate::ports::{empty_agent_usage_report, Ports};
use crate::quota_net::{QuotaNet, QuotaState};
use crate::resume_dispatch::{
    DispatchOutcome, ResumeDispatchOptions, ResumeDispatcher, ResumeError,
};
use crate::vault_store::{BackupSession, Store};
use nx_vault::json::Json;
use nx_vault::settings::default_settings;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(windows)]
mod auto_limit;
pub(crate) mod bot_resume;
pub(crate) mod diagnostics;
#[cfg(windows)]
mod early_anchor;
mod notices;
mod switch_notice;
pub use switch_notice::{SwitchNotice, SwitchNoticeSink};
mod operations;
pub(crate) use operations::usage::day as utc_day;
#[cfg(windows)]
mod quota_network;
#[cfg(windows)]
pub(crate) use quota_network::{quota_network_online, take_network_change, NetworkChanges};
mod preferences;
mod provider_billing;
#[cfg(all(test, windows))]
mod media_schedule_tests;

pub const IMPLEMENTED_METHODS: &[&str] = &[
    "retry_query",
    "dismiss_error",
    "refresh",
    "remove",
    "adopt_current",
    "choose_program_folder",
    "keep_current_location",
    "install_location",
    "vault_open_exchange",
    "authenticator_preview",
    "authenticator_commit",
    "authenticator_cancel",
    "authenticator_choose",
    "mfa_preview",
    "mfa_choose",
    "mfa_clipboard",
    "mfa_commit",
    "mfa_cancel",
    "credential_import_choose",
    "credential_import_save",
    "credential_import_clear",
    "account_export_credential",
    "account_copy_login",
    "account_save_login",
    "account_import_login",
    "account_import_credential",
    "set_account_hotkey",
    "set_relay_pick",
    "cancel_relay_pick",
    "read_usage",
    "get_archives",
    "restore",
    "get_usage_all",
    "read_usage_all",
    "read_agent_usage",
    "refresh_usage_scope",
    "get_subscription",
    "provider_bind",
    "provider_unbind",
    "provider_refresh",
    "provider_savings",
    "set_account_meta",
    "update_account_meta",
    "read_account_clipboard",
    "copy_text",
    "launch_chatgpt",
    "open_github",
    "set_preferences",
    "set_auto_relay_account",
    "set_early_anchor_account",
    "get_data",
    "get_diagnostics",
    "export_diagnostics",
    "get_resume_details",
    "remote_connection",
    "chatgpt_status",
    "resize_panel",
    "native_appearance",
    "set_panel_focus_guard",
    "hide",
    "quit",
    "vault_secret",
    "vault_import",
    "vault_forget",
    "vault_save",
    "vault_fill_preview",
    "vault_fill_apply",
    "backup_info",
    "backup_choose",
    "codex_capability",
    "observe_update",
    "get_request_status",
    "backup_unlock",
    "backup_clear",
    "backup_import",
    "backup_export",
    "add_start",
    "add_cancel",
    "add_finish",
    "reauth_start",
    "reauth_cancel",
    "reauth_finish",
    "consume_reset",
    "get_usage",
    "refresh_one",
    "switch",
    "recover_switch",
    "relay",
    "retry_resume_task",
    "open_resume_task",
    "mark_resume_seen",
    "clear_resume_history",
    "check_update",
    "download_update",
    "cancel_update_download",
    "install_update",
    "uninstall_app",
];

/// Bridge API actions that drive remote control or mutate the live session /
/// account state. They are rejected while the remote-input pause gate is set.
const REMOTE_CONTROL_METHODS: &[&str] = &[
    "refresh",
    "refresh_one",
    "switch",
    "relay",
    "remove",
    "retry_resume_task",
    "open_resume_task",
    "mark_resume_seen",
    "clear_resume_history",
    "consume_reset",
    "adopt_current",
    "choose_program_folder",
    "keep_current_location",
    "install_location",
    "add_start",
    "add_cancel",
    "add_finish",
    "reauth_start",
    "reauth_cancel",
    "reauth_finish",
    "vault_import",
    "vault_save",
    "vault_forget",
    "vault_fill_apply",
    "vault_open_exchange",
    "authenticator_preview",
    "authenticator_commit",
    "authenticator_cancel",
    "authenticator_choose",
    "mfa_preview",
    "mfa_choose",
    "mfa_clipboard",
    "mfa_commit",
    "mfa_cancel",
    "copy_text",
    "check_update",
    "download_update",
    "cancel_update_download",
    "install_update",
    "backup_unlock",
    "backup_clear",
    "backup_import",
    "backup_export",
    "credential_import_choose",
    "credential_import_save",
    "credential_import_clear",
    "account_export_credential",
    "account_copy_login",
    "account_save_login",
    "account_import_login",
    "account_import_credential",
    "uninstall_app",
    "set_account_hotkey",
    "set_relay_pick",
    "cancel_relay_pick",
    "set_auto_relay_account",
    "set_early_anchor_account",
    "set_preferences",
    "remote_connection",
    "launch_chatgpt",
    "update_account_meta",
    "set_account_meta",
    "restore",
    "refresh_usage_scope",
];

pub const MAX_TRACKED_OPERATIONS: usize = 256;
pub const OPERATION_TTL_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

impl CommandError {
    fn new(code: &'static str, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

/// Cancellation handle for one accepted asynchronous operation.
#[derive(Debug, Clone)]
pub struct CancelToken {
    operation_id: String,
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    fn new(operation_id: String) -> Self {
        Self {
            operation_id,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperationState {
    Active,
    Completed,
    Cancelled,
}

#[derive(Debug)]
struct OperationRecord {
    kind: String,
    token: CancelToken,
    source: Option<String>,
    start_revision: u64,
    started_at_ms: u64,
    state: OperationState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    AlreadyCancelled,
    AlreadyFinished,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleResult {
    UnknownOperation,
    Cancelled,
    AlreadyCompleted,
    StaleRevision { expected: u64, got: u64 },
}

impl fmt::Display for StaleResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOperation => formatter.write_str("unknown operation id"),
            Self::Cancelled => formatter.write_str("operation was cancelled"),
            Self::AlreadyCompleted => formatter.write_str("operation already completed"),
            Self::StaleRevision { expected, got } => {
                write!(
                    formatter,
                    "stale operation revision {got}, current {expected}"
                )
            }
        }
    }
}

impl std::error::Error for StaleResult {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FocusGuard {
    pub add_account_open: bool,
    pub credentials_expanded: bool,
    pub remote_open: bool,
    pub revision: i64,
}

/// Shared pause flags for the switch window. Background resume dispatch and
/// remote input paths read these gates instead of copying service booleans.
#[derive(Clone, Default)]
pub struct PauseHandle {
    continuation: Rc<Cell<bool>>,
    remote_input: Arc<AtomicBool>,
}

impl PauseHandle {
    pub fn continuation_paused(&self) -> bool {
        self.continuation.get()
    }

    pub fn remote_input_paused(&self) -> bool {
        self.remote_input.load(Ordering::Acquire)
    }

    fn set_continuation_paused(&self, paused: bool) {
        self.continuation.set(paused);
    }

    fn set_remote_input_paused(&self, paused: bool) {
        self.remote_input.store(paused, Ordering::Release);
    }

    fn begin_switch(&self) {
        self.continuation.set(true);
        self.set_remote_input_paused(true);
    }

    pub fn resume_dispatch_options(
        &self,
        recovery_needed: bool,
        switching: bool,
    ) -> ResumeDispatchOptions {
        let paused = self.continuation.get() || self.remote_input.load(Ordering::Acquire);
        ResumeDispatchOptions {
            enabled: !paused && !recovery_needed && !switching,
            blocked: recovery_needed,
            replay_unknown: false,
        }
    }

    pub fn remote_input_gate(
        &self,
        recovery_needed: bool,
        switching: bool,
    ) -> Result<(), &'static str> {
        if self.continuation.get()
            || self.remote_input.load(Ordering::Acquire)
            || recovery_needed
            || switching
        {
            Err("remote_input_paused")
        } else {
            Ok(())
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if self.mobile.is_some() {
            self.shutdown();
        }
    }
}

const INPUT_SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_millis(750);

fn report_shutdown_failure(reason: &str) {
    eprintln!("Remote input shutdown incomplete ({reason})");
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OutputDebugStringW(message: *const u16);
        }
        let message: Vec<_> = format!("ChatGPTnx: remote input shutdown incomplete ({reason})\0")
            .encode_utf16()
            .collect();
        // SAFETY: the NUL-terminated diagnostic buffer lives through the call.
        unsafe { OutputDebugStringW(message.as_ptr()) };
    }
}

pub struct Service {
    extra: operations::Pending,
    bot_resume: Option<bot_resume::BotPoll>,
    #[cfg(windows)]
    auto_limit: Option<auto_limit::Watcher>,
    #[cfg(windows)]
    early_anchor: early_anchor::Scheduler,
    mobile: Option<crate::mobile_http::Mobile>,
    mobile_listeners: Vec<crate::mobile_listener::ListenerTask>,
    wifi_adapter: Option<String>,
    private_video_ip: Option<std::net::Ipv4Addr>,
    mobile_pair: Option<Json>,
    mobile_private: Option<Json>,
    mobile_relay: String,
    default_relay: String,
    preferred_route: String,
    auto_path: bool,
    mobile_enabled: bool,
    mobile_started: bool,
    mobile_retry_at: Option<std::time::Instant>,
    mobile_load_retry: Option<std::time::Instant>,
    mobile_save_retry: Option<std::time::Instant>,
    mobile_identity: Option<String>,
    relay_identity: Option<crate::relay_client::RelayIdentity>,
    #[cfg(windows)]
    direct_session: Option<crate::relay_client::direct::Session>,
    #[cfg(windows)]
    relay_task: Option<crate::relay_winhttp::RelayTask>,
    #[cfg(windows)]
    relay_retry_at: Option<std::time::Instant>,
    ports: Ports,
    revision: u64,
    settings: Json,
    view: String,
    appearance: String,
    material: String,
    focus_guard: FocusGuard,
    blur_leases: BlurLeases,
    panel_blur: [Option<BlurLease>; 5],
    panel_focus_visible: bool,
    hidden_reason: Option<String>,
    quitting: bool,
    shutdown_result: Option<bool>,
    operations: HashMap<String, OperationRecord>,
    operation_order: Vec<String>,
    last_operation_id: Option<String>,
    store: Option<Store>,
    unreadable_store: Option<Store>,
    snapshot_notice: Option<&'static str>,
    backup: BackupSession,
    login_flow: RefCell<Option<LoginFlow>>,
    login_blur: RefCell<Option<BlurLease>>,
    login_result: Option<Json>,
    login_progress: RefCell<Option<Json>>,
    codex_source: Arc<dyn crate::updater::ReleaseSource>,
    codex_download: RefCell<Option<CodexDownloadJob>>,
    download_error: RefCell<Option<Json>>,
    desktop_login: Option<DesktopLogin>,
    desktop_login_observation: Option<(String, u64)>,
    quota_state: Option<std::sync::Arc<QuotaState>>,
    notices: notices::Notices,
    switch_notice_sink: Option<SwitchNoticeSink>,
    switch_notice_resume: Option<(String, SwitchNotice)>,
    switch_result: Option<Json>,
    quota_results: HashMap<String, Json>,
    diagnostics_job: Option<diagnostics::ExportJob>,
    usage_results: HashMap<String, Json>,
    provider_billing: Option<provider_billing::Billing>,
    recovery_needed: bool,
    pauses: PauseHandle,
    switching: bool,
    updates: Option<std::cell::RefCell<crate::update_state::Updates>>,
}

struct CodexDownloadJob {
    id: String,
    email: Option<String>,
    receiver:
        std::sync::mpsc::Receiver<std::result::Result<std::path::PathBuf, codex_fetch::FetchError>>,
    cancel: Arc<AtomicBool>,
    committed: Arc<AtomicBool>,
    commit_lock: Arc<std::sync::Mutex<()>>,
    kind: LoginKind,
}

impl CodexDownloadJob {
    fn result(&self, value: Json) -> Json {
        download_result(&self.id, self.kind, self.email.as_deref(), value)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopLoginPhase {
    Parking,
    Login,
}

struct DesktopLogin {
    id: String,
    kind: LoginKind,
    target_email: Option<String>,
    previous: Option<String>,
    phase: DesktopLoginPhase,
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}
struct PrivateBinding {
    address: std::net::SocketAddrV4,
    network: std::net::Ipv4Addr,
    prefix: u32,
    origin: String,
}

impl PrivateBinding {
    fn listen(&self) -> std::io::Result<crate::mobile_ws::Listener> {
        crate::mobile_ws::Listener::bind(
            crate::mobile_http::Mode::Private,
            self.address,
            self.network,
            self.prefix,
            &self.origin,
        )
    }

    fn install(
        self,
        listeners: &mut Vec<crate::mobile_listener::ListenerTask>,
    ) -> std::io::Result<bool> {
        use crate::{mobile_http::Mode, mobile_listener::ListenerTask};
        let previous = listeners
            .iter()
            .position(|listener| listener.mode == Mode::Private);
        if previous.is_some_and(|index| {
            let listener = &listeners[index];
            listener.address == self.address.into()
                && listener.origin == self.origin
                && listener.network.is_some_and(|(_, network, mask)| {
                    network == u32::from(self.network) && mask.count_ones() == self.prefix
                })
        }) {
            return Ok(false);
        }
        let previous = previous
            .filter(|index| listeners[*index].address == self.address.into())
            .map(|index| {
                let listener = listeners.remove(index);
                let (_, network, mask) = listener
                    .network
                    .expect("private listener has an IPv4 network");
                let binding = Self {
                    address: self.address,
                    network: network.into(),
                    prefix: mask.count_ones(),
                    origin: listener.origin.clone(),
                };
                listener.release_socket();
                binding
            });
        match self.listen().and_then(ListenerTask::start) {
            Ok(listener) => {
                listeners.retain(|current| current.mode != Mode::Private);
                listeners.push(listener);
                Ok(true)
            }
            Err(error) => {
                if let Some(restored) =
                    previous.and_then(|binding| binding.listen().and_then(ListenerTask::start).ok())
                {
                    listeners.push(restored);
                }
                Err(error)
            }
        }
    }
}

fn private_binding(data: Option<&Json>) -> std::io::Result<PrivateBinding> {
    use crate::mobile_adapters::{adapters, mask, private_network};
    use std::net::{Ipv4Addr, ToSocketAddrs};
    let parse = || {
        let data = data?;
        let id = data.str_at("id")?;
        let adapter = adapters().into_iter().find(|row| row.id == id)?;
        let port = data
            .int_at("port")
            .and_then(|port| u16::try_from(port).ok())
            .or_else(|| data.str_at("port").and_then(|port| port.parse().ok()))?;
        if port == 0 {
            return None;
        }
        let host = data
            .str_at("host")
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map_or_else(|| adapter.ip.to_string(), str::to_owned);
        if host.parse::<Ipv4Addr>().ok() != Some(adapter.ip) {
            let origin = format!("https://{host}");
            if crate::relay_client::authority(&origin) != Some((host.as_str(), 443)) {
                return None;
            }
            let mut addresses = (host.as_str(), port).to_socket_addrs().ok()?.peekable();
            addresses.peek()?;
            if !addresses.all(|addr| addr.ip() == adapter.ip) {
                return None;
            }
        }
        let cidr = data
            .str_at("cidr")
            .map(str::trim)
            .filter(|cidr| !cidr.is_empty());
        let (network, prefix) = if let Some(cidr) = cidr {
            let (network, prefix) = cidr.split_once('/')?;
            (network.parse().ok()?, prefix.parse().ok()?)
        } else {
            (adapter.network(), adapter.prefix)
        };
        if !(16..=32).contains(&prefix)
            || !private_network(network, prefix)
            || u32::from(network) & !mask(prefix) != 0
        {
            return None;
        }
        Some(PrivateBinding {
            address: std::net::SocketAddrV4::new(adapter.ip, port),
            network,
            prefix,
            origin: format!("http://{host}:{port}"),
        })
    };
    parse().ok_or(std::io::ErrorKind::InvalidInput.into())
}

fn relay_identity_in(
    store: Option<&Store>,
    cached: &mut Option<crate::relay_client::RelayIdentity>,
    origin: &str,
    create: bool,
) -> Option<crate::relay_client::RelayIdentity> {
    if let Some(identity) = cached.as_ref().filter(|identity| identity.origin == origin) {
        return Some(identity.clone());
    }
    if let Some(identity) =
        store.and_then(|store| crate::relay_client::load_identity(store.data_dir(), origin))
    {
        *cached = Some(identity.clone());
        return Some(identity);
    }
    if !create {
        return None;
    }
    let identity = crate::relay_client::RelayIdentity::generate(origin).ok()?;
    if let Some(store) = store {
        crate::relay_client::save_identity(store.data_dir(), &identity).ok()?;
    }
    *cached = Some(identity.clone());
    Some(identity)
}

impl crate::mobile_http::Desktop for Service {
    fn file_inbox(&self) -> Option<std::path::PathBuf> {
        if self.quitting || self.remote_input_gate().is_err() {
            return None;
        }
        self.store
            .as_ref()
            .map(|store| store.data_dir().join("手机收件箱"))
    }

    fn snapshot(&mut self) -> Json {
        self.drain_provider_billing();
        let current = self
            .store
            .as_ref()
            .and_then(Store::current_account)
            .map_or(Json::Null, Json::from);
        let provider_accounts = self.billing_accounts();
        let provider_savings = current
            .as_str()
            .map(|account| self.billing_savings(account))
            .unwrap_or(Json::Null);
        Json::object([
            ("accounts", self.public_accounts()),
            ("provider_accounts", provider_accounts),
            ("provider_savings", provider_savings),
            ("current", current),
            ("settings", self.settings.clone()),
            ("switching", Json::Bool(self.switching)),
            (
                "wifiListening",
                Json::Bool(
                    self.mobile_listeners
                        .iter()
                        .any(|listener| listener.mode == crate::mobile_http::Mode::Wifi),
                ),
            ),
        ])
    }

    fn refresh_provider(&mut self, id: &str) -> Json {
        if self.quitting {
            return error_result("maintenance_in_progress");
        }
        self.provider_operation("provider_refresh", &[id.into()])
    }

    fn switch(&mut self, email: &str) -> Json {
        if self.remote_input_gate().is_err() || self.quitting {
            return Self::remote_input_paused_result();
        }
        self.switch_method(&[Json::from(email)])
    }

    fn set_resume(&mut self, enabled: bool) -> Option<bool> {
        if self.remote_input_gate().is_err() || self.quitting {
            return None;
        }
        self.save_preferences(
            "set_preferences",
            &[Json::object([("task_continuation", Json::Bool(enabled))])],
        )
        .ok()?;
        self.settings.bool_at("task_continuation")
    }
}

impl Service {
    /// Headless service with unavailable external ports and no live I/O.
    pub fn new() -> Self {
        Self::with_ports(Ports::headless())
    }

    pub fn with_ports(ports: Ports) -> Self {
        let mut settings = default_settings();
        settings.set("relay_pick", Json::Null);
        Self {
            ports,
            extra: Default::default(),
            bot_resume: None,
            #[cfg(windows)]
            auto_limit: None,
            #[cfg(windows)]
            early_anchor: early_anchor::Scheduler::default(),
            mobile: None,
            mobile_listeners: Vec::new(),
            wifi_adapter: None,
            private_video_ip: None,
            mobile_pair: None,
            mobile_private: None,
            mobile_relay: String::new(),
            default_relay: String::new(),
            preferred_route: String::new(),
            auto_path: true,
            mobile_enabled: false,
            mobile_started: false,
            mobile_retry_at: None,
            mobile_load_retry: None,
            mobile_save_retry: None,
            mobile_identity: None,
            relay_identity: None,
            #[cfg(windows)]
            direct_session: None,
            #[cfg(windows)]
            relay_task: None,
            #[cfg(windows)]
            relay_retry_at: None,
            revision: 0,
            settings,
            view: "home".to_owned(),
            appearance: "light".to_owned(),
            material: "glass".to_owned(),
            focus_guard: FocusGuard::default(),
            blur_leases: BlurLeases::default(),
            panel_blur: Default::default(),
            panel_focus_visible: true,
            hidden_reason: None,
            quitting: false,
            shutdown_result: None,
            operations: HashMap::new(),
            operation_order: Vec::new(),
            last_operation_id: None,
            store: None,
            unreadable_store: None,
            snapshot_notice: None,
            backup: BackupSession::default(),
            login_flow: RefCell::new(None),
            login_blur: RefCell::new(None),
            login_result: None,
            login_progress: RefCell::new(None),
            codex_source: Arc::new(crate::updater::SystemReleaseSource),
            codex_download: RefCell::new(None),
            download_error: RefCell::new(None),
            desktop_login: None,
            desktop_login_observation: None,
            quota_state: None,
            notices: Default::default(),
            switch_notice_sink: None,
            switch_notice_resume: None,
            switch_result: None,
            quota_results: HashMap::new(),
            diagnostics_job: None,
            usage_results: HashMap::new(),
            provider_billing: None,
            recovery_needed: false,
            pauses: PauseHandle::default(),
            switching: false,
            updates: None,
        }
    }

    /// Attach an opened credential store and its shared quota state.
    pub fn with_store(mut self, store: Store) -> Self {
        self.snapshot_notice = store.snapshot_notice();
        if let Ok(state) = nx_vault::settings::read_state(&store.state_path()) {
            self.settings = nx_vault::settings::settings_from_state(&state);
            self.settings.set(
                "relay_pick",
                state.get("relay_pick").cloned().unwrap_or(Json::Null),
            );
        }
        self.quota_state = Some(std::sync::Arc::new(QuotaState::new(store.clone())));
        self.provider_billing = provider_billing::Billing::open(&store).ok();
        self.recovery_needed = account_switch::journal_requires_recovery(&store).unwrap_or(true);
        self.pauses.set_continuation_paused(self.recovery_needed);
        self.pauses.set_remote_input_paused(self.recovery_needed);
        self.store = Some(store);
        self.load_mobile_state();
        self
    }

    /// Open and protect the credential store. An unreadable roster is surfaced
    /// in the panel without attaching a writable store.
    pub fn open(
        root: impl AsRef<std::path::Path>,
        codex_home: impl AsRef<std::path::Path>,
        ports: Ports,
    ) -> Result<Self, String> {
        let store = Store::new(root, codex_home).map_err(|error| error.0)?;
        store.ensure_layout().map_err(|error| error.0)?;
        if let Err(error) = store.protect() {
            if error.0 == crate::vault_store::SNAPSHOT_VERIFICATION_FAILED
                && store.snapshot_notice() == Some("unreadable")
            {
                let mut service = Self::with_ports(ports);
                service.snapshot_notice = Some("unreadable");
                service.unreadable_store = Some(store);
                return Ok(service);
            }
            return Err(error.0);
        }
        {
            let _guard = nx_vault::exclusive_store_lock(store.snapshots_dir())
                .map_err(|_| "busy".to_owned())?;
            crate::vault_store::recover_transaction(&store).map_err(|e| e.0)?;
            if let Ok(emails) = store.read_accounts() {
                let _ = store.remember_account_dates(&emails);
            }
        }
        Ok(Self::with_ports(ports).with_store(store))
    }

    pub fn with_maintenance(
        mut self,
        executable: std::path::PathBuf,
        source: std::sync::Arc<dyn crate::updater::ReleaseSource>,
    ) -> Self {
        self.updates = Some(std::cell::RefCell::new(crate::update_state::Updates::new(
            executable, source,
        )));
        self
    }

    pub fn with_codex_source(mut self, source: Arc<dyn crate::updater::ReleaseSource>) -> Self {
        self.codex_source = source;
        self
    }

    pub(crate) fn poll_updates(&self) {
        if let Some(updates) = &self.updates {
            updates
                .borrow_mut()
                .tick(self.ports.clock.now_unix(), !self.quitting);
        }
    }

    fn update_snapshot(&self) -> Json {
        self.poll_updates();
        self.updates.as_ref().map_or_else(
            || {
                Json::object([
                    ("status", Json::from("idle")),
                    ("current", Json::from(PRODUCT_VERSION)),
                    ("installable", Json::Bool(false)),
                    ("message", Json::from("")),
                    ("progress", Json::Int(0)),
                ])
            },
            |updates| updates.borrow().snapshot(),
        )
    }

    fn maintenance_action(&mut self, method: &str, args: &[Json]) -> Json {
        let operations_active = self.active_operations() != 0;
        let Some(updates) = &mut self.updates else {
            return error_result("maintenance_unavailable");
        };
        if self.quitting {
            return error_result("maintenance_in_progress");
        }
        let updates = updates.get_mut();
        updates.tick(self.ports.clock.now_unix(), false);
        let quit = || {
            self.ports
                .ui
                .quit()
                .map_err(|error| std::io::Error::other(format!("{error:?}")))
        };
        let applying = matches!(method, "install_update" | "uninstall_app");
        if applying
            && (self.switching
                || self.login_flow.borrow().is_some()
                || self.desktop_login.is_some()
                || self.recovery_needed
                || updates.busy()
                || operations_active)
        {
            return error_result("operation_in_progress");
        }
        let keep = match args.first() {
            Some(Json::Bool(keep)) => *keep,
            None => true,
            _ => return error_result("invalid_arguments"),
        };
        let previous_pause = (
            self.pauses.continuation_paused(),
            self.pauses.remote_input_paused(),
        );
        if applying {
            self.pauses.set_continuation_paused(true);
            self.pauses.set_remote_input_paused(true);
        }
        let result = match method {
            "check_update" if updates.protect_check(&self.blur_leases) => Ok(()),
            "check_update" => updates.start(true, Some(&self.blur_leases)),
            "download_update" => updates.start(false, Some(&self.blur_leases)),
            "cancel_update_download" => {
                updates.cancel();
                Ok(())
            }
            "install_update" => updates.install(&self.blur_leases, quit),
            "uninstall_app" => crate::uninstaller::prepare(&updates.executable, keep, quit),
            _ => return error_result("unknown_method"),
        };
        match result {
            Ok(()) => {
                let clean = !applying || self.shutdown();
                self.bump_revision();
                if clean {
                    Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(true))])
                } else {
                    let mut result = error_result("remote_input_cleanup_incomplete");
                    result.set("accepted", Json::Bool(true));
                    result
                }
            }
            Err(error) => {
                if applying {
                    self.pauses.set_continuation_paused(previous_pause.0);
                    self.pauses.set_remote_input_paused(previous_pause.1);
                }
                error_result(&error.to_string())
            }
        }
    }

    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    pub fn login_flow(&mut self) -> Option<std::cell::RefMut<'_, LoginFlow>> {
        std::cell::RefMut::filter_map(self.login_flow.borrow_mut(), Option::as_mut).ok()
    }

    pub fn login_result(&self) -> Option<&Json> {
        self.login_result.as_ref()
    }

    pub fn backup_session(&self) -> &BackupSession {
        &self.backup
    }

    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn recovery_needed(&self) -> bool {
        self.recovery_needed
    }

    pub fn continuation_paused(&self) -> bool {
        self.pauses.continuation_paused()
    }

    pub fn remote_input_paused(&self) -> bool {
        self.pauses.remote_input_paused()
    }

    pub fn pause_handle(&self) -> PauseHandle {
        self.pauses.clone()
    }

    pub fn resume_dispatch_options(&self) -> ResumeDispatchOptions {
        let mut options = self
            .pauses
            .resume_dispatch_options(self.recovery_needed, self.switching);
        options.enabled &=
            self.settings.bool_at("task_continuation") == Some(true) && !self.quitting;
        options
    }

    pub fn remote_input_gate(&self) -> Result<(), &'static str> {
        self.pauses
            .remote_input_gate(self.recovery_needed, self.switching)
    }

    pub fn dispatch_resume(
        &self,
        dispatcher: &ResumeDispatcher<'_>,
        input: &Json,
        message: &str,
    ) -> Result<DispatchOutcome, ResumeError> {
        let options = self.resume_dispatch_options();
        dispatcher.dispatch(input, message, &options)
    }

    pub fn switching(&self) -> bool {
        self.switching
    }

    pub fn view(&self) -> &str {
        &self.view
    }

    pub fn appearance(&self) -> (&str, &str) {
        (&self.appearance, &self.material)
    }

    pub(crate) fn set_switch_notice_sink(&mut self, sink: Option<SwitchNoticeSink>) {
        self.switch_notice_sink = sink;
    }

    fn show_switch_notice(&self, id: Option<&str>, notice: SwitchNotice) {
        if let Some(sink) = &self.switch_notice_sink {
            sink(id, notice);
        }
    }

    pub fn focus_guard(&self) -> FocusGuard {
        self.focus_guard
    }

    pub fn blur_leases(&self) -> &BlurLeases {
        &self.blur_leases
    }

    pub(crate) fn reset_panel_focus(&mut self) {
        self.focus_guard = FocusGuard::default();
        self.panel_blur = Default::default();
    }

    pub(crate) fn set_panel_focus_visible(&mut self, visible: bool) {
        if self.panel_focus_visible && !visible {
            self.clear_panel_focus();
        }
        self.panel_focus_visible = visible;
    }

    fn clear_panel_focus(&mut self) {
        self.panel_blur = Default::default();
        self.focus_guard = FocusGuard {
            revision: self.focus_guard.revision,
            ..Default::default()
        };
    }

    pub fn hidden_reason(&self) -> Option<&str> {
        self.hidden_reason.as_deref()
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    pub fn last_operation_id(&self) -> Option<&str> {
        self.last_operation_id.as_deref()
    }

    pub fn active_operations(&self) -> usize {
        self.operations
            .values()
            .filter(|record| record.state == OperationState::Active)
            .count()
            + usize::from(self.extra.operation.is_some())
    }

    fn chatgpt_running(&self) -> bool {
        self.ports.process.chatgpt_running().unwrap_or(false)
    }

    fn cached_agent_usage(&self) -> Json {
        if self.ports.process.usage_home().is_some() {
            return empty_agent_usage_report();
        }
        project_usage_report(
            &self
                .ports
                .orca
                .cached_agent_usage()
                .unwrap_or_else(|_| empty_agent_usage_report()),
        )
    }

    /// Public state snapshot shared with the UI. Only allow-listed fields are
    /// copied; no vault secret, login token, or raw credential can appear.
    pub fn get_data(&self, initial: bool) -> Json {
        self.poll_codex_download();
        let (vault, vault_error) = match &self.store {
            Some(store) => match store.vault_public(self.ports.clock.now_unix()) {
                Ok(value) => (value, Json::Null),
                Err(error) => (Json::Array(Vec::new()), Json::from(error.0)),
            },
            None => (Json::Array(Vec::new()), Json::Null),
        };
        let accounts = self.public_accounts();
        let current = self
            .store
            .as_ref()
            .and_then(Store::current_account)
            .map_or(Json::Null, Json::from);
        let (recommended, automatic, order, updated) = self.relay_view(&accounts, current.as_str());
        #[cfg(windows)]
        let background = self.quota_refreshing();
        #[cfg(not(windows))]
        let background = false;
        let refreshing =
            self.extra.operation.as_ref().and_then(|o| o.str_at("kind")) == Some("refresh");
        let (flow_json, flow_kind, retrying) = {
            let flow = self.login_flow.borrow();
            (
                flow.as_ref().map_or(Json::Null, login_flow_json),
                flow.as_ref().map(LoginFlow::kind),
                flow.as_ref().is_some_and(LoginFlow::is_retrying),
            )
        };
        let desktop_add = self
            .desktop_login
            .as_ref()
            .filter(|item| item.kind == LoginKind::Add);
        let desktop_reauth = self
            .desktop_login
            .as_ref()
            .filter(|item| item.kind == LoginKind::Reauth);
        let add_login_status = match (flow_kind, retrying) {
            (Some(LoginKind::Add), false) => "waiting",
            (Some(LoginKind::Add), true) => "retry",
            _ if desktop_add.is_some() => desktop_add
                .map(|item| self.desktop_login_status(item))
                .unwrap_or("inactive"),
            _ => "inactive",
        };
        let adding_active = flow_kind == Some(LoginKind::Add) || desktop_add.is_some();
        let add_state = desktop_add.map_or(Json::Null, desktop_login_json);
        let login_json = if flow_kind.is_some() {
            flow_json.clone()
        } else {
            Json::Null
        };
        let reauth_json = if flow_kind == Some(LoginKind::Reauth) {
            flow_json
        } else if let Some(login) = desktop_reauth {
            desktop_login_json(login)
        } else {
            Json::Null
        };
        let mut data = Json::object([
            ("version", Json::from(PRODUCT_VERSION)),
            (
                "snapshot_notice",
                self.snapshot_notice.map_or(Json::Null, Json::from),
            ),
            ("updated", updated),
            ("accounts", accounts),
            ("current", current),
            (
                "operation",
                self.extra.operation.clone().unwrap_or(Json::Null),
            ),
            ("switching", self.switching.into()),
            ("switch_recovery_needed", self.recovery_needed.into()),
            ("refreshing", Json::Bool(refreshing)),
            ("background_refreshing", Json::Bool(background)),
            ("login", login_json),
            ("adding", Json::Bool(adding_active)),
            ("add_state", add_state),
            ("add_login_status", Json::from(add_login_status)),
            ("reauth", reauth_json),
            (
                "login_progress",
                self.login_progress.borrow().clone().unwrap_or(Json::Null),
            ),
            (
                "login_result",
                self.login_result.clone().unwrap_or(Json::Null),
            ),
            ("update", self.update_snapshot()),
            (
                "codex_download_result",
                self.download_error.borrow().clone().unwrap_or(Json::Null),
            ),
            (
                "last_error",
                self.extra
                    .error
                    .clone()
                    .or_else(|| {
                        self.download_error
                            .borrow()
                            .clone()
                            .filter(|item| item.bool_at("cancelled") != Some(true))
                    })
                    .unwrap_or(Json::Null),
            ),
            (
                "last_result",
                self.extra.result.clone().unwrap_or(Json::Null),
            ),
            (
                "recent_results",
                Json::Array(self.switch_result.iter().cloned().collect()),
            ),
            ("hotkeys", self.hotkey_rows()),
            ("settings", self.settings.clone()),
            ("relay_wait", self.relay_wait()),
            ("terminal_relay", self.terminal_relay()),
            ("relay_email", recommended),
            ("auto_relay_email", automatic),
            ("relay_order", order),
            ("chatgpt_running", Json::Bool(self.chatgpt_running())),
            ("pending", Json::Null),
            ("location", self.setup_data().unwrap_or(Json::Null)),
            ("usage_revision", Json::Int(self.extra.usage_revision)),
            ("vault", vault),
            ("vault_error", vault_error),
            ("mfa_pending", self.pending_codes()),
            (
                "resume",
                self.ports
                    .orca
                    .resume_summary()
                    .ok()
                    .flatten()
                    .unwrap_or(Json::Null),
            ),
            ("monitor_health", self.monitor_health()),
        ]);
        data.set("provider_accounts", self.billing_accounts());
        if initial {
            let mut report = self.cached_agent_usage();
            if report
                .get("rows")
                .and_then(Json::as_array)
                .is_none_or(|r| r.is_empty())
            {
                if let Some(store) = self.store.as_ref() {
                    report = operations::logs::cached(store.data_dir(), 30);
                    operations::logs::enrich(&mut report, store.data_dir());
                }
            }
            data.set("agent_usage", report);
        }
        data
    }

    /// Diagnostics mirror the production payload: pretty JSON text with only
    /// safe summaries, never credential, snapshot, or log bodies.
    pub fn get_diagnostics(&self) -> Json {
        let auto_relay = self
            .settings
            .get("auto_relay")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let task_continuation = self
            .settings
            .get("task_continuation")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let report = Json::object([
            ("version", Json::from(PRODUCT_VERSION)),
            ("generated_at", Json::Int(self.ports.clock.now_unix())),
            ("auto_relay", Json::Bool(auto_relay)),
            ("task_continuation", Json::Bool(task_continuation)),
            ("monitor", self.monitor_health()),
            ("events", Json::Array(Vec::new())),
            ("accounts", Json::Array(Vec::new())),
        ]);
        let text = report
            .to_pretty()
            .unwrap_or_else(|_| "{\"error\":\"serialization_failed\"}".to_owned());
        Json::object([("ok", Json::Bool(true)), ("text", Json::from(text))])
    }

    /// Resume groups are returned as an array directly, as the UI expects.
    pub fn get_resume_details(&self) -> Json {
        self.ports
            .orca
            .resume_details()
            .map(|value| {
                let mut details = project_resume_details(&value);
                if let Some(store) = &self.store {
                    crate::desktop_resume::fill_names(store.codex_home(), &mut details);
                }
                details
            })
            .unwrap_or_else(|_| Json::Array(Vec::new()))
    }

    fn monitor_health(&self) -> Json {
        let enabled = self.settings.bool_at("auto_relay") == Some(true) && !self.quitting;
        #[cfg(windows)]
        if enabled {
            if let Some(watcher) = &self.auto_limit {
                return watcher.health(self.ports.clock.now_unix());
            }
        }
        monitor_status(if enabled { "starting" } else { "disabled" }, 0, None)
    }

    fn terminal_relay(&self) -> Json {
        let now = self.ports.clock.now_unix() as f64;
        let recent = self
            .store
            .as_ref()
            .and_then(|store| {
                nx_continuation::store::ContinuationStore::open(store.data_dir(), now).ok()
            })
            .filter(|ledger| !ledger.blocked)
            .and_then(|ledger| {
                ledger
                    .work_rows()
                    .into_iter()
                    .filter(|row| {
                        matches!(
                            row.str_at("reason"),
                            Some(
                                "owned_by_orca_native"
                                    | "external_managed"
                                    | "orca_dispatch_unknown"
                            )
                        ) && row
                            .number_at("updated_at")
                            .is_some_and(|at| 0.0 <= now - at && now - at < 300.0)
                            && !row.get("seen").is_some_and(Json::truthy)
                    })
                    .max_by(|left, right| {
                        left.number_at("updated_at")
                            .partial_cmp(&right.number_at("updated_at"))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            });
        terminal_relay_notice(recent.as_ref().and_then(|row| row.str_at("reason")))
    }

    /// Explicit shadow entry point for diagnostics. Scheduling and host
    /// admission remain on the existing background paths.
    pub fn scan_continuation_shadow(
        &self,
        orca: &crate::OrcaRead,
        orca_cli: Option<&dyn crate::resume_dispatch::OrcaCliRunner>,
        codex_cli: Option<&std::path::Path>,
        since: i64,
        context: &crate::continuation_shadow::Context<'_>,
    ) -> Vec<crate::continuation_shadow::Detection> {
        let Some(store) = self.store.as_ref() else {
            return Vec::new();
        };
        crate::continuation_shadow::Watcher {
            codex_home: store.codex_home(),
            sqlite: &crate::Winsqlite3::system(),
            orca,
            orca_cli,
            codex_cli,
            process_owner: &crate::desktop_resume::shadow_process,
        }
        .scan(since, context)
    }

    pub fn chatgpt_status(&self) -> Json {
        Json::object([("running", Json::Bool(self.chatgpt_running()))])
    }

    fn resize_panel(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let view = match args.first() {
            None => "home",
            Some(Json::Str(value)) => value.as_str(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "view must be a string",
                ))
            }
        };
        if !matches!(view, "home" | "workspace") {
            return Err(CommandError::new(
                "invalid_view",
                "panel view must be home or workspace",
            ));
        }
        if self.ports.ui.resize_panel(view).is_err() {
            return Ok(error_result("ui_unavailable"));
        }
        self.view = view.to_owned();
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn native_appearance(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let appearance = match args.first() {
            Some(Json::Str(value)) => value.clone(),
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "appearance must be a string",
                ))
            }
        };
        let material = match args.get(1) {
            None => "glass".to_owned(),
            Some(Json::Str(value)) => value.clone(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "material must be a string",
                ))
            }
        };
        if !matches!(appearance.as_str(), "light" | "dark") {
            return Err(CommandError::new(
                "invalid_appearance",
                "appearance must be light or dark",
            ));
        }
        if !matches!(material.as_str(), "glass" | "solid") {
            return Err(CommandError::new(
                "invalid_material",
                "material must be glass or solid",
            ));
        }
        if self
            .ports
            .ui
            .native_appearance(&appearance, &material)
            .is_err()
        {
            return Ok(error_result("ui_unavailable"));
        }
        self.appearance = appearance;
        self.material = material;
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn set_panel_focus_guard(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        if !(3..=6).contains(&args.len()) {
            return Err(CommandError::new(
                "invalid_arguments",
                "expected three to six arguments",
            ));
        }
        let add_account_open = match &args[0] {
            Json::Bool(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "add_account_open must be a boolean",
                ))
            }
        };
        let credentials_expanded = match &args[1] {
            Json::Bool(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "credentials_expanded must be a boolean",
                ))
            }
        };
        let revision = match &args[2] {
            Json::Int(value) => *value,
            _ => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "revision must be an integer",
                ))
            }
        };
        let remote_open = match args.get(3) {
            None => false,
            Some(Json::Bool(value)) => *value,
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "remote_open must be a boolean",
                ))
            }
        };
        let optional_flag = |index| match args.get(index) {
            Some(Json::Bool(value)) => Ok(*value),
            None => Ok(false),
            _ => Err(CommandError::new(
                "invalid_arguments",
                "expected a focus flag",
            )),
        };
        let modal_open = optional_flag(4)?;
        let browser_dialog = optional_flag(5)?;
        if revision <= self.focus_guard.revision {
            return Ok(Json::object([
                ("ok", Json::Bool(true)),
                ("applied", Json::Bool(false)),
                ("revision", Json::Int(self.focus_guard.revision)),
            ]));
        }
        let [add_account_open, credentials_expanded, remote_open, modal_open, browser_dialog] = [
            add_account_open,
            credentials_expanded,
            remote_open,
            modal_open,
            browser_dialog,
        ]
        .map(|active| self.panel_focus_visible && active);
        if self
            .ports
            .ui
            .set_panel_focus_guard(
                add_account_open,
                credentials_expanded,
                revision,
                remote_open,
            )
            .is_err()
        {
            return Ok(error_result("ui_unavailable"));
        }
        self.focus_guard = FocusGuard {
            add_account_open,
            credentials_expanded,
            remote_open,
            revision,
        };
        for (slot, (reason, active)) in self.panel_blur.iter_mut().zip([
            (BlurReason::AddAccount, add_account_open),
            (BlurReason::Credentials, credentials_expanded),
            (BlurReason::Remote, remote_open),
            (BlurReason::Modal, modal_open),
            (BlurReason::BrowserDialog, browser_dialog),
        ]) {
            self.blur_leases.sync(slot, reason, active);
        }
        self.bump_revision();
        Ok(Json::object([
            ("ok", Json::Bool(true)),
            ("applied", Json::Bool(true)),
            ("revision", Json::Int(revision)),
        ]))
    }

    fn hide(&mut self, args: &[Json]) -> Result<Json, CommandError> {
        let reason = match args.first() {
            None => "user",
            Some(Json::Str(value)) if !value.is_empty() && value.len() <= 64 => value.as_str(),
            Some(_) => {
                return Err(CommandError::new(
                    "invalid_arguments",
                    "hide reason must be a short non-empty string",
                ))
            }
        };
        if matches!(reason, "blur" | "focus" | "outside") && self.blur_leases.suppressed() {
            return Ok(Json::object([
                ("ok", true.into()),
                ("applied", false.into()),
            ]));
        }
        if self.ports.ui.hide(reason).is_err() {
            return Ok(error_result("ui_unavailable"));
        }
        self.clear_panel_focus();
        self.hidden_reason = Some(reason.to_owned());
        self.bump_revision();
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    fn quit(&mut self) -> Result<Json, CommandError> {
        if self.shutdown_result.is_none() {
            let paused = self.pauses.remote_input_paused();
            self.pauses.set_remote_input_paused(true);
            if self.ports.ui.quit().is_err() {
                self.pauses.set_remote_input_paused(paused);
                return Ok(error_result("ui_unavailable"));
            }
        }
        let clean = self.shutdown();
        self.bump_revision();
        Ok(if clean {
            Json::object([("ok", Json::Bool(true))])
        } else {
            error_result("remote_input_cleanup_incomplete")
        })
    }

    pub(crate) fn shutdown(&mut self) -> bool {
        self.shutdown_with_budget(INPUT_SHUTDOWN_BUDGET)
    }

    fn shutdown_with_budget(&mut self, budget: std::time::Duration) -> bool {
        if let Some(clean) = self.shutdown_result {
            return clean;
        }
        let deadline = std::time::Instant::now() + budget;
        self.quitting = true;
        #[cfg(windows)]
        self.early_anchor.cancel();
        self.reset_panel_focus();
        *self.login_blur.borrow_mut() = None;
        #[cfg(windows)]
        self.close_hotkeys();
        #[cfg(windows)]
        self.stop_queries();
        #[cfg(windows)]
        let listeners_clean = self
            .auto_limit
            .take()
            .is_none_or(|mut watcher| watcher.shutdown());
        #[cfg(not(windows))]
        let listeners_clean = true;
        self.bot_resume.take();
        self.pauses.set_remote_input_paused(true);
        if let Some(media) = self.mobile.as_ref().and_then(|mobile| mobile.media()) {
            media.stop_admission();
        }
        let mut mobile = self.mobile.take();
        self.mobile_listeners.clear();
        #[cfg(windows)]
        let relay = {
            let task = self.relay_task.take();
            let direct = self.direct_session.take();
            (task.is_some() || direct.is_some()).then_some((task, direct))
        };
        #[cfg(not(windows))]
        let relay: Option<()> = None;
        if mobile.is_none() && relay.is_none() {
            self.shutdown_result = Some(listeners_clean);
            return listeners_clean;
        }
        // Keep resources off the exiting thread even if a carrier, an input
        // call or a previous cleanup attempt is still holding its lock.
        let resources = std::sync::Arc::new(std::sync::Mutex::new(Some((mobile.take(), relay))));
        let worker_resources = resources.clone();
        let (done, result) = std::sync::mpsc::sync_channel(1);
        let started = std::thread::Builder::new()
            .name("nx-remote-shutdown".into())
            .spawn(move || {
                let (mobile, relay) = worker_resources.lock().unwrap().take().unwrap();
                let cleanup = mobile
                    .as_ref()
                    .map_or(Ok(()), |mobile| mobile.shutdown_input(deadline));
                let _ = done.send(cleanup);
                // Media teardown may wait for a transport write. Admission was
                // closed before releasing input, so queued writes cannot start.
                drop(mobile);
                drop(relay);
            });
        let clean = if started.is_err() {
            // A failed thread start must not synchronously drop connection
            // owners on exit. Their admission gate has already been closed.
            std::mem::forget(resources);
            report_shutdown_failure("worker_unavailable");
            false
        } else {
            match result.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Ok(Ok(())) => true,
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::TimedOut => {
                    report_shutdown_failure("release_deadline");
                    false
                }
                Ok(Err(_)) => {
                    report_shutdown_failure("release_failed");
                    false
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    report_shutdown_failure("shutdown_deadline");
                    false
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    report_shutdown_failure("worker_stopped");
                    false
                }
            }
        };
        let clean = listeners_clean && clean;
        self.shutdown_result = Some(clean);
        clean
    }

    /// Dispatch one allow-listed method with already-resolved positional args.
    pub fn dispatch(&mut self, method: &str, args: &[Json]) -> Result<Json, CommandError> {
        if self.setup_data().is_some()
            && !matches!(
                method,
                "get_data"
                    | "choose_program_folder"
                    | "keep_current_location"
                    | "install_location"
                    | "quit"
                    | "hide"
                    | "set_panel_focus_guard"
            )
        {
            return Ok(error_result("setup_required"));
        }
        if method != "quit" {
            self.poll_mobile();
        }
        if REMOTE_CONTROL_METHODS.contains(&method) && self.remote_input_gate().is_err() {
            return Ok(Self::remote_input_paused_result());
        }
        if self.quitting
            && self.pauses.continuation_paused()
            && !matches!(method, "get_data" | "get_diagnostics")
        {
            return Ok(error_result("maintenance_in_progress"));
        }
        match method {
            "check_update"
            | "download_update"
            | "cancel_update_download"
            | "install_update"
            | "uninstall_app" => Ok(self.maintenance_action(method, args)),
            "remote_connection" => Ok(self.remote_connection(args)),
            "get_data" => {
                self.drain_provider_billing();
                let initial = match args.first() {
                    None => false,
                    Some(Json::Bool(value)) => *value,
                    Some(_) => {
                        return Err(CommandError::new(
                            "invalid_arguments",
                            "initial must be a boolean",
                        ))
                    }
                };
                Ok(self.get_data(initial))
            }
            "set_account_meta" | "update_account_meta" => Ok(self.change_meta(method, args)),
            "set_preferences" | "set_auto_relay_account" | "set_early_anchor_account" => {
                Ok(self.change_preferences(method, args))
            }
            "get_diagnostics" => Ok(self.get_diagnostics()),
            "export_diagnostics" => Ok(self.export_diagnostics(
                args.first().and_then(Json::as_bool).unwrap_or(false),
            )),
            "get_resume_details" => Ok(self.get_resume_details()),
            "chatgpt_status" => Ok(self.chatgpt_status()),
            "read_account_clipboard" => Ok(Json::from(
                self.ports
                    .process
                    .read_clipboard()
                    .ok()
                    .filter(|text| text.chars().count() <= 8192 && !text.contains('\0'))
                    .unwrap_or_default(),
            )),
            "copy_text" => Ok(match args.first().and_then(Json::as_str) {
                Some(text) if !text.is_empty() && !text.contains('\0') => {
                    match self.ports.process.copy_text(text) {
                        Ok(()) => Json::object([("ok", Json::Bool(true))]),
                        Err(_) => error_result("剪贴板暂时无法使用，请重试"),
                    }
                }
                _ => error_result("没有可复制的内容"),
            }),
            "launch_chatgpt" => Ok(match self.ports.process.start_desktop() {
                Ok(()) => Json::object([("ok", Json::Bool(true))]),
                Err(_) => error_result("无法打开 ChatGPT 桌面端"),
            }),
            "open_github" => Ok(match self.ports.process.open_repository() {
                Ok(()) => Json::object([("ok", Json::Bool(true))]),
                Err(_) => error_result("未能打开浏览器，请稍后重试"),
            }),
            "vault_secret" => Ok(self.vault_secret(args.first())),
            "vault_import" => Ok(self.vault_import(args.first())),
            "vault_save" => Ok(self.vault_save(args.first())),
            "vault_forget" => Ok(self.vault_forget(args.first())),
            "vault_fill_preview" => Ok(self.vault_fill(args.first(), false)),
            "vault_fill_apply" => Ok(self.vault_fill(args.first(), true)),
            "backup_info" => Ok(self.backup_info()),
            "backup_choose" => Ok(self.backup_choose()),
            "codex_capability" => Ok(self.codex_capability()),
            "get_request_status" => Ok(Json::Null),
            "observe_update" => {
                self.poll_updates();
                if self.panel_focus_visible {
                    if let Some(updates) = &mut self.updates {
                        updates.get_mut().protect_check(&self.blur_leases);
                    }
                }
                Ok(Json::object([("ok", true.into())]))
            }
            "backup_unlock" => Ok(self.backup_unlock(args.first())),
            "backup_clear" => Ok(self.backup_clear()),
            "backup_import" => Ok(self.backup_import(args.first())),
            "backup_export" => Ok(self.backup_export(args)),
            "add_start" => Ok(self.add_start(args)),
            "add_cancel" => Ok(self.add_cancel_args(args)),
            "add_finish" => Ok(self.add_finish()),
            "reauth_start" => Ok(self.reauth_start(args)),
            "reauth_cancel" => Ok(self.reauth_cancel_args(args)),
            "reauth_finish" => Ok(self.reauth_finish()),
            "consume_reset" => Ok(self.consume_reset(args)),
            "get_usage" => Ok(self.get_usage(args)),
            "provider_bind" | "provider_unbind" | "provider_refresh" | "provider_savings" => {
                Ok(self.provider_operation(method, args))
            }
            "refresh_one" => Ok(self.refresh_one(args)),
            "switch" => Ok(self.switch_method(args)),
            "recover_switch" => Ok(self.recover_switch_method()),
            "relay" => Ok(self.relay_method(args)),
            "retry_resume_task" => Ok(self.retry_resume_task_method(args)),
            "open_resume_task" => Ok(self.open_resume_task_method(args)),
            "mark_resume_seen" => Ok(self.mark_resume_seen_method(args)),
            "clear_resume_history" => Ok(self.clear_resume_history_method()),
            "resize_panel" => self.resize_panel(args),
            "native_appearance" => self.native_appearance(args),
            "set_panel_focus_guard" => self.set_panel_focus_guard(args),
            "hide" => self.hide(args),
            "quit" => self.quit(),
            other if bridge::method_spec(other).is_some() => Ok(self.operation(other, args)),
            other => Ok(error_result_with_method("unknown_method", other)),
        }
    }

    /// Install the route selected by the host's network adapter policy.
    pub fn attach_mobile_listener(
        &mut self,
        listener: crate::mobile_ws::Listener,
    ) -> std::io::Result<()> {
        let listener = crate::mobile_listener::ListenerTask::start(listener)?;
        if let Some(mobile) = self.mobile.as_mut() {
            if self
                .mobile_listeners
                .iter()
                .any(|route| route.mode == listener.mode)
            {
                mobile.revoke_control();
            }
            mobile.cancel_mode(listener.mode);
            if self
                .mobile_pair
                .as_ref()
                .and_then(|card| card.str_at("mode"))
                == Some(listener.mode.name())
            {
                self.mobile_pair = None;
            }
        }
        self.mobile_listeners
            .retain(|existing| existing.mode != listener.mode);
        self.mobile_listeners.push(listener);
        Ok(())
    }

    fn ensure_mobile(&mut self) -> Option<()> {
        if self.quitting {
            return None;
        }
        if self.mobile.is_none() {
            if self
                .mobile_load_retry
                .is_some_and(|at| std::time::Instant::now() < at)
            {
                return None;
            }
            let key = crate::relay_client::entropy::<32>().ok()?;
            let mut mobile = crate::mobile_http::Mobile::new(key);
            mobile.enforce_screen_gate();
            #[cfg(windows)]
            mobile.set_media(crate::remote_media_channel::MediaChannels::native(
                self.pauses.remote_input.clone(),
            ));
            #[cfg(windows)]
            if let Some(store) = self.store.as_ref() {
                if mobile
                    .load_devices(store.data_dir(), self.mobile_now())
                    .is_err()
                {
                    self.mobile_load_retry =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
                    return None;
                }
                self.mobile_load_retry = None;
            }
            mobile.enabled = self.mobile_enabled;
            self.mobile = Some(mobile);
        }
        Some(())
    }

    fn load_mobile_state(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let path = store.data_dir().join("mobile.json");
        (self.default_relay, self.preferred_route) =
            crate::relay_client::legacy_relay(store.data_dir()).unwrap_or_default();
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.mobile_relay = self.default_relay.clone();
                return;
            }
            Err(_) => return,
        };
        if raw.len() > 8192 {
            return;
        }
        let Ok(document) = Json::parse_bytes(&raw) else {
            return;
        };
        if let Some(enabled) = document.bool_at("enabled") {
            self.mobile_enabled = enabled;
        }
        self.auto_path = document.bool_at("auto_path").unwrap_or(true);
        if let Some(mode) = document.str_at("preferred_mode") {
            self.preferred_route = mode.into();
        }
        if document.str_at("relay_profile") == Some("disabled") {
            self.mobile_relay.clear();
        } else if document.str_at("relay_profile") == Some("default")
            || document.get("relay_url").is_none() && document.get("relay_profile").is_none()
        {
            self.mobile_relay = self.default_relay.clone();
        } else if let Some(url) = document.str_at("relay_url") {
            self.mobile_relay = crate::relay_client::canonical_origin(url).unwrap_or_default();
        }
        if let Some(private) = document.get("private") {
            if private.is_null() {
                self.mobile_private = None;
            } else if private.as_object().is_some() {
                self.mobile_private = Some(private.clone());
            }
        }
    }

    fn save_mobile_state(&self) -> Result<(), ()> {
        let Some(store) = self.store.as_ref() else {
            return Ok(());
        };
        let path = store.data_dir().join("mobile.json");
        let bytes = Json::object([
            ("enabled", Json::Bool(self.mobile_enabled)),
            ("preferred_mode", Json::from(self.preferred_route.as_str())),
            ("auto_path", Json::Bool(self.auto_path)),
            (
                "relay_profile",
                Json::from(if self.mobile_relay.is_empty() {
                    "disabled"
                } else if self.mobile_relay == self.default_relay {
                    "default"
                } else {
                    "custom"
                }),
            ),
            ("relay_url", Json::from(self.mobile_relay.as_str())),
            ("private", self.mobile_private.clone().unwrap_or(Json::Null)),
        ])
        .to_bytes()
        .map_err(|_| ())?;
        std::fs::create_dir_all(store.data_dir()).map_err(|_| ())?;
        store.write_raw_private(&path, &bytes).map_err(|_| ())
    }

    fn restore_mobile_routes(&mut self) {
        use crate::mobile_http::Mode;
        if !self.mobile.as_ref().is_some_and(|mobile| mobile.enabled) {
            return;
        }
        if self.store.is_some() {
            self.recheck_wifi();
            // Tailscale installs /32 addresses. Use the CGNAT range for
            // authenticated WebRTC only, never to broaden the HTTP listener.
            let adapters = crate::mobile_adapters::adapters();
            self.private_video_ip = adapters
                .iter()
                .find(|a| {
                    a.name.eq_ignore_ascii_case("Tailscale")
                        && a.prefix == 32
                        && u32::from(a.ip) & crate::mobile_adapters::mask(10) == 0x64400000
                })
                .map(|a| a.ip);
            if let Some(id) = self
                .mobile_private
                .as_ref()
                .and_then(|config| config.str_at("id"))
            {
                if !adapters.iter().any(|a| a.id == id) {
                    self.mobile_listeners.retain(|l| l.mode != Mode::Private);
                    if let Some(mobile) = self.mobile.as_mut() {
                        mobile.cancel_mode(Mode::Private);
                        mobile.revoke_route(Mode::Private);
                    }
                }
            }
            if !self
                .mobile_listeners
                .iter()
                .any(|route| route.mode == Mode::Private)
                && self.mobile_private.is_some()
            {
                if let Ok(listener) = private_binding(self.mobile_private.as_ref())
                    .and_then(|binding| binding.listen())
                {
                    let _ = self.attach_mobile_listener(listener);
                }
            }
        }
        #[cfg(windows)]
        self.ensure_relay_attached();
        let missing = self.store.is_some()
            && (self.wifi_adapter.is_none()
                || (self.mobile_private.is_some()
                    && !self
                        .mobile_listeners
                        .iter()
                        .any(|l| l.mode == Mode::Private)));
        self.mobile_retry_at = self.store.is_some().then(|| {
            std::time::Instant::now()
                + std::time::Duration::from_secs(if missing { 10 } else { 30 })
        });
        self.mobile_started = true;
    }

    fn relay_identity_for(
        &mut self,
        origin: &str,
        create: bool,
    ) -> Option<crate::relay_client::RelayIdentity> {
        relay_identity_in(
            self.store.as_ref(),
            &mut self.relay_identity,
            origin,
            create,
        )
    }

    fn relay_registration(&mut self) -> String {
        if self.mobile_relay.is_empty() {
            return String::new();
        }
        let origin = self.mobile_relay.clone();
        self.relay_identity_for(&origin, false)
            .map(|identity| identity.registration())
            .unwrap_or_default()
    }

    #[cfg(windows)]
    fn ensure_relay_attached(&mut self) {
        if self.mobile_relay.is_empty()
            || !self.mobile.as_ref().is_some_and(|mobile| mobile.enabled)
            || self.store.is_none()
        {
            return;
        }
        if let Some(link) = self.relay_task.as_ref() {
            if link.origin == self.mobile_relay {
                return;
            }
            self.relay_task = None;
        }
        if self
            .relay_retry_at
            .is_some_and(|at| std::time::Instant::now() < at)
        {
            return;
        }
        let origin = self.mobile_relay.clone();
        let Some(identity) = self.relay_identity_for(&origin, false) else {
            return;
        };
        if self
            .attach_relay(origin, identity.host, identity.secret)
            .is_err()
        {
            self.relay_retry_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
        }
    }

    /// Keep configured mobile routes and pending bot handoffs alive without
    /// a window. Exit as soon as neither has work.
    pub fn run_background_until(&mut self, mut stop: impl FnMut() -> bool) {
        use std::time::{Duration, Instant};

        let idle = Duration::from_millis(50);
        let mut next_bot_poll = Instant::now();
        while !self.quitting && !stop() {
            let now = Instant::now();
            if now >= next_bot_poll {
                if !self.poll_bot_resume() && !self.mobile_enabled {
                    break;
                }
                next_bot_poll = now + idle;
            }
            self.poll_mobile();
            #[cfg(windows)]
            if self.has_pending_mobile_fragments() {
                // Each turn drains remote control before issuing a fragment. A
                // slow writer remains on its own thread while we poll its receipt.
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            std::thread::sleep(idle);
        }
        self.shutdown();
    }

    #[cfg(windows)]
    fn has_pending_mobile_fragments(&self) -> bool {
        self.relay_task
            .as_ref()
            .is_some_and(|link| link.client.has_pending_fragments())
            || self.direct_session.as_ref().is_some_and(|session| session.has_pending_fragments())
    }

    /// Drain the bounded listener queue and relay link on the service's
    /// owning thread. Safe to call from a background poll before any bridge
    /// dispatch has initialized the mobile state.
    pub fn poll_mobile(&mut self) {
        if self.quitting {
            return;
        }
        if self
            .mobile_save_retry
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.mobile_save_retry = self
                .save_mobile_state()
                .err()
                .map(|_| std::time::Instant::now() + std::time::Duration::from_secs(10));
        }
        let should_run =
            self.mobile.is_some() || !self.mobile_listeners.is_empty() || self.mobile_enabled;
        if !should_run {
            return;
        }
        if self.ensure_mobile().is_none() {
            return;
        }
        if self.mobile.as_ref().is_some_and(|mobile| mobile.enabled) {
            if !self.mobile_started
                || self
                    .mobile_retry_at
                    .is_some_and(|at| std::time::Instant::now() >= at)
            {
                self.restore_mobile_routes();
            }
            #[cfg(windows)]
            self.ensure_relay_attached();
        }
        let Some(mut mobile) = self.mobile.take() else {
            return;
        };
        let now = self.mobile_now();
        let unlocked = self.remote_input_gate().is_ok()
            && !self.quitting
            && crate::mobile_ws::interactive_desktop();
        let identity = self
            .store
            .as_ref()
            .and_then(|store| nx_vault::credential::identity(store.auth_path()))
            .and_then(|(email, account)| Some(format!("{}|{}", email?, account?)));
        let identity_changed = self
            .mobile_identity
            .as_deref()
            .is_some_and(|previous| previous != identity.as_deref().unwrap_or(""));
        self.mobile_identity = Some(identity.clone().unwrap_or_default());
        mobile.observe(identity.as_deref().unwrap_or_default(), now);
        if !unlocked {
            mobile.revoke_control();
        }
        #[cfg(windows)]
        self.poll_relay(&mut mobile, now, unlocked, identity_changed);
        #[cfg(not(windows))]
        if identity_changed {
            mobile.revoke_control();
        }
        for _ in 0..4 {
            let Some((incoming, mode, origin)) =
                self.mobile_listeners.iter().find_map(|listener| {
                    Some((listener.receive()?, listener.mode, listener.origin.clone()))
                })
            else {
                break;
            };
            if std::time::Instant::now() < incoming.deadline {
                let response = crate::mobile_http::handle(
                    &mut mobile,
                    self,
                    &incoming.request,
                    crate::mobile_http::Direct {
                        mode,
                        origin: &origin,
                        peer: &incoming.peer,
                    },
                    now,
                );
                let _ = incoming.reply.try_send(response);
            }
        }
        self.mobile = Some(mobile);
    }

    #[cfg(windows)]
    fn prepare_relay(&mut self, origin: &str, host: &str) {
        if !self
            .direct_session
            .as_ref()
            .is_some_and(|d| d.matches_reconnect(origin, host))
        {
            self.revoke_mobile_control();
        }
    }

    #[cfg(windows)]
    pub fn attach_relay(
        &mut self,
        origin: String,
        host: String,
        credential: [u8; 32],
    ) -> std::io::Result<()> {
        let origin = crate::relay_client::canonical_origin(&origin)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let counters = {
            let store = self
                .store
                .as_ref()
                .ok_or(std::io::ErrorKind::NotConnected)?;
            store.data_dir().join("relay-sequence.json")
        };
        if self.ensure_mobile().is_none() {
            return Err(std::io::Error::other("mobile state unavailable"));
        }
        self.prepare_relay(&origin, &host);
        let task =
            crate::relay_winhttp::RelayTask::start(origin.clone(), host, credential, counters)?;
        self.relay_task = Some(task);
        self.mobile_relay = origin;
        self.relay_retry_at = None;
        Ok(())
    }

    #[cfg(windows)]
    fn poll_relay(
        &mut self,
        mobile: &mut crate::mobile_http::Mobile,
        now: u64,
        unlocked: bool,
        identity_changed: bool,
    ) {
        let retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
        let mut routes = [None, None];
        if self.auto_path {
            for listener in &self.mobile_listeners {
                if let Some(network) = listener.network {
                    routes[usize::from(listener.mode == crate::mobile_http::Mode::Private)] =
                        Some(network);
                }
            }
        }
        if self.auto_path && self.mobile_private.is_none() {
            routes[1] = self
                .private_video_ip
                .map(|ip| (ip, 0x64400000, crate::mobile_adapters::mask(10)));
        }
        if let Some(mut session) = self.direct_session.take() {
            if !unlocked || identity_changed {
                session.revoke();
            } else if session.poll(mobile, self, now, routes).is_ok() {
                self.direct_session = Some(session)
            }
        }
        let Some(mut link) = self.relay_task.take() else {
            return;
        };
        if !link.alive() {
            if self.direct_session.is_none() {
                link.client.disconnect(mobile);
            }
            mobile.cancel_mode(crate::mobile_http::Mode::Relay);
            if self.mobile_pair.as_ref().and_then(|row| row.str_at("mode")) == Some("relay") {
                self.mobile_pair = None;
            }
            self.relay_retry_at = retry_at;
            return;
        }
        link.client.unlocked(unlocked, mobile);
        if identity_changed {
            link.client.identity_changed(mobile);
        }
        if link
            .client
            .stale_channels()
            .into_iter()
            .any(|record| !link.send(record))
        {
            if self.direct_session.is_none() {
                link.client.disconnect(mobile);
            }
            self.relay_retry_at = retry_at;
            return;
        }
        link.client.set_routes(routes);
        for _ in 0..8 {
            let Some(record) = link.receive() else { break };
            let values = record.as_array().unwrap_or_default();
            let op = values.first().and_then(Json::as_str);
            if op == Some("ready") {
                if link.client.ready(&record).is_err() || !link.restore_devices(mobile, now) {
                    if self.direct_session.is_none() {
                        link.client.disconnect(mobile);
                    }
                    self.relay_retry_at = retry_at;
                    return;
                }
                continue;
            }
            if op == Some("bound") {
                let name = values.get(1).and_then(Json::as_str);
                if link.pair_ack.as_ref().is_some_and(|(slot, _)| {
                    Some(slot.as_str()) == name && mobile.awaiting_relay(slot, now)
                }) {
                    self.mobile_pair = link.pair_ack.take().map(|(_, card)| card);
                }
            }
            match link.client.record(&record, mobile, self, now) {
                Ok(replies) => {
                    if replies.into_iter().any(|reply| !link.send(reply)) {
                        if self.direct_session.is_none() {
                            link.client.disconnect(mobile);
                        }
                        self.relay_retry_at = retry_at;
                        return;
                    }
                }
                Err(_) => {
                    if self.direct_session.is_none() {
                        link.client.disconnect(mobile);
                    }
                    self.relay_retry_at = retry_at;
                    return;
                }
            }
        }
        if self.direct_session.is_none() {
            self.direct_session = link.client.promote();
        }
        if link.poll_media() && link.sync_slots(mobile, now) {
            self.relay_task = Some(link);
        } else {
            if self.direct_session.is_none() {
                link.client.disconnect(mobile);
            }
            self.relay_retry_at = retry_at;
        }
    }
    pub fn revoke_mobile_control(&mut self) {
        if let Some(mobile) = self.mobile.as_mut() {
            mobile.revoke_control();
        }
    }

    fn revoke_for_identity_change(&mut self) {
        #[cfg(windows)]
        self.early_anchor.cancel();
        #[cfg(windows)]
        if let (Some(mobile), Some(link)) = (self.mobile.as_mut(), self.relay_task.as_mut()) {
            link.client.identity_changed(mobile);
            return;
        }
        if let Some(mobile) = self.mobile.as_mut() {
            mobile.revoke_control();
        }
    }

    fn mobile_now(&self) -> u64 {
        u64::try_from(self.ports.clock.now_unix()).unwrap_or_default()
    }

    fn recheck_wifi(&mut self) {
        use crate::mobile_http::Mode;
        let adapter = crate::mobile_adapters::wifi();
        if adapter.as_ref().map(|adapter| &adapter.id) == self.wifi_adapter.as_ref() {
            return;
        }
        let replacing = self.wifi_adapter.take().is_some();
        self.mobile_listeners
            .retain(|route| route.mode != Mode::Wifi);
        if replacing {
            if let Some(mobile) = self.mobile.as_mut() {
                mobile.cancel_mode(Mode::Wifi);
                mobile.revoke_route(Mode::Wifi);
            }
        }
        let Some(adapter) = adapter else { return };
        let address = std::net::SocketAddrV4::new(adapter.ip, 8767);
        if let Ok(listener) = crate::mobile_ws::Listener::bind(
            Mode::Wifi,
            address,
            adapter.network(),
            adapter.prefix,
            "",
        ) {
            if self.attach_mobile_listener(listener).is_ok() {
                self.wifi_adapter = Some(adapter.id);
            }
        }
    }

    fn remote_connection(&mut self, args: &[Json]) -> Json {
        use crate::mobile_http::Mode;
        let action = args.first().and_then(Json::as_str).unwrap_or("status");
        let data = args.get(1);
        let text = |name| data.and_then(|row| row.str_at(name)).unwrap_or_default();
        if action == "interfaces" {
            return Json::object([(
                "interfaces",
                Json::Array(
                    crate::mobile_adapters::adapters()
                        .iter()
                        .map(crate::mobile_adapters::Adapter::json)
                        .collect(),
                ),
            )]);
        }
        if action == "test-private" {
            let result = private_binding(data).and_then(|binding| {
                if self.mobile_listeners.iter().any(|listener| {
                    listener.mode == Mode::Private && listener.address == binding.address.into()
                }) {
                    Ok(())
                } else {
                    binding.listen().map(drop)
                }
            });
            return match result {
                Ok(_) => Json::object([(
                    "steps",
                    Json::Array(vec![Json::from("网卡、端口与网段已验证")]),
                )]),
                Err(_) => error_result("invalid_or_unavailable_private_route"),
            };
        }
        if action == "test-relay" {
            let raw = text("relay_url");
            let trimmed = if raw.trim().is_empty() && text("profile") == "default" {
                self.default_relay.as_str()
            } else {
                raw.trim()
            };
            if trimmed.is_empty() {
                return Json::object([("error", Json::from("请先配置自建中继地址"))]);
            }
            let Some(origin) = crate::relay_client::canonical_origin(trimmed) else {
                return Json::object([("error", Json::from("请检查 HTTPS 来源及电脑凭据"))]);
            };
            let identity = self.relay_identity_for(&origin, false);
            #[cfg(windows)]
            let active = self
                .relay_task
                .as_ref()
                .filter(|link| link.origin == origin && link.alive())
                .map(|link| link.client.is_ready());
            #[cfg(not(windows))]
            let active = None;
            return crate::relay_client::probe_relay(
                &origin,
                identity.as_ref(),
                active,
                &*self.ports.http,
            );
        }
        if self.ensure_mobile().is_none() {
            return error_result(if self.mobile_load_retry.is_some() {
                "无法读取已配对设备，请检查当前 Windows 用户及数据目录权限"
            } else {
                "mobile_random_unavailable"
            });
        }
        let now = self.mobile_now();
        if action == "pair"
            && text("mode") == "relay"
            && self.mobile.as_ref().is_some_and(|mobile| mobile.enabled)
        {
            #[cfg(windows)]
            self.ensure_relay_attached();
        }
        let mut error = "";
        let mut persist_state = false;
        let mut attach_relay = false;
        let mut restore_routes = false;
        if matches!(action, "pair" | "clear")
            && matches!(text("mode"), "relay" | "wifi" | "tailscale")
            && data.and_then(|d| d.bool_at("automatic")) != Some(true)
        {
            self.preferred_route = text("mode").into();
            persist_state = true;
        }
        {
            let mobile = self.mobile.as_mut().unwrap();
            #[cfg(windows)]
            if matches!(action, "pair" | "close" | "clear" | "toggle") {
                if let Some(task) = self.relay_task.as_mut() {
                    task.pair_ack = None;
                }
            }
            match action {
                "status" => (),
                "auto-path" => {
                    if let Some(value) = data.and_then(|v| v.bool_at("enabled")) {
                        self.auto_path = value;
                        persist_state = true;
                    } else {
                        error = "invalid_auto_path";
                    }
                }
                "recheck" => {
                    if mobile.enabled {
                        restore_routes = true;
                    }
                }
                "enter" => {
                    mobile.enabled = true;
                    restore_routes = true;
                    persist_state = true;
                }
                "close" | "clear" => {
                    mobile.cancel();
                    self.mobile_pair = None;
                }
                "toggle" => {
                    mobile.enabled = !mobile.enabled;
                    mobile.cancel();
                    mobile.revoke_control();
                    self.mobile_pair = None;
                    if !mobile.enabled {
                        self.mobile_listeners.clear();
                        self.wifi_adapter = None;
                        self.mobile_started = false;
                        #[cfg(windows)]
                        {
                            self.relay_task = None;
                            self.relay_retry_at = None;
                        }
                    } else {
                        restore_routes = true;
                    }
                    persist_state = true;
                }
                "stop" => mobile.revoke_control(),
                "pair" => {
                    mobile.cancel();
                    self.mobile_pair = None;
                    #[cfg(windows)]
                    if text("mode") == "relay" {
                        let waiting = mobile.enabled
                            && !self.mobile_relay.is_empty()
                            && !self
                                .relay_task
                                .as_ref()
                                .is_some_and(|task| task.alive() && task.client.is_ready());
                        let issuing = waiting
                            || mobile.available()
                                && self
                                    .relay_task
                                    .as_mut()
                                    .is_some_and(|link| link.pair(mobile, now).is_ok());
                        if !issuing {
                            error = "route_unavailable";
                        }
                    }
                    if let Some(listener) = self
                        .mobile_listeners
                        .iter()
                        .find(|listener| listener.mode.name() == text("mode"))
                    {
                        if let Some(secret) =
                            mobile.issue(listener.mode, &listener.origin, None, now)
                        {
                            let url = format!("{}/#pair={secret}", listener.origin);
                            let Some(qr) = crate::relay_client::pairing_qr(&url) else {
                                mobile.cancel();
                                return error_result("qr_unavailable");
                            };
                            self.mobile_pair = Some(Json::object([
                                ("mode", Json::from(listener.mode.name())),
                                ("url", Json::from(url)),
                                ("qr", Json::from(qr)),
                                ("expiresAt", Json::Int(now.saturating_add(120) as i64)),
                            ]));
                        }
                    }
                    if self.mobile_pair.is_none() && (text("mode") != "relay" || !cfg!(windows)) {
                        error = "route_unavailable";
                    }
                }
                "allow" | "deny" => {
                    if !mobile.decide(text("id"), action == "allow", true, now) {
                        error = "pairing_unavailable";
                    }
                }
                "rename" => {
                    if !mobile.rename(text("deviceId"), text("name")) {
                        error = "invalid_device";
                    }
                }
                "revoke" => {
                    if !mobile.revoke(text("deviceId")) {
                        error = if mobile.removal_pending() {
                            "设备已断开，移除尚未保存，请重试后再重启"
                        } else {
                            "invalid_device"
                        };
                    }
                }
                "configure-relay" => {
                    let url = if text("profile") == "default" {
                        self.default_relay.as_str()
                    } else {
                        text("relay_url").trim().trim_end_matches('/')
                    };
                    if url.is_empty() {
                        self.mobile_relay.clear();
                        self.relay_identity = None;
                        #[cfg(windows)]
                        {
                            self.relay_task = None;
                            self.relay_retry_at = None;
                        }
                        mobile.revoke_control();
                        mobile.cancel();
                        self.mobile_pair = None;
                        persist_state = true;
                    } else if let Some(origin) = crate::relay_client::canonical_origin(url) {
                        if relay_identity_in(
                            self.store.as_ref(),
                            &mut self.relay_identity,
                            &origin,
                            true,
                        )
                        .is_some()
                        {
                            self.mobile_relay = origin;
                            #[cfg(windows)]
                            {
                                self.relay_task = None;
                                self.relay_retry_at = None;
                            }
                            mobile.revoke_control();
                            mobile.cancel();
                            self.mobile_pair = None;
                            persist_state = true;
                            attach_relay = true;
                        } else {
                            error = "invalid_relay_url";
                        }
                    } else {
                        error = "invalid_relay_url";
                    }
                }
                "configure-private" if self.mobile_private.is_none() && text("id").is_empty() => (),
                "configure-private" => {
                    let result = if text("id").is_empty() {
                        self.mobile_listeners
                            .retain(|route| route.mode != Mode::Private);
                        Ok((None, true))
                    } else {
                        private_binding(data).and_then(|binding| {
                            let changed = if mobile.enabled {
                                binding.install(&mut self.mobile_listeners)?
                            } else {
                                binding.listen()?;
                                false
                            };
                            Ok((data.cloned(), changed))
                        })
                    };
                    match result {
                        Ok((config, changed)) => {
                            if changed {
                                mobile.cancel_mode(Mode::Private);
                                mobile.revoke_route(Mode::Private);
                                if self.mobile_pair.as_ref().and_then(|row| row.str_at("mode"))
                                    == Some("tailscale")
                                {
                                    self.mobile_pair = None;
                                }
                            }
                            self.mobile_private = config;
                            persist_state = true;
                        }
                        Err(_) => error = "invalid_or_unavailable_private_route",
                    }
                }
                _ => error = "unknown_remote_action",
            }
        }
        self.mobile_enabled = self.mobile.as_ref().is_some_and(|mobile| mobile.enabled);
        if restore_routes && self.mobile_enabled {
            self.mobile_started = false;
            self.restore_mobile_routes();
        } else if attach_relay && self.mobile_enabled && !self.mobile_relay.is_empty() {
            #[cfg(windows)]
            self.ensure_relay_attached();
        }
        if persist_state {
            self.mobile_save_retry = self
                .save_mobile_state()
                .err()
                .map(|_| std::time::Instant::now() + std::time::Duration::from_secs(10));
        }
        if self.mobile_save_retry.is_some() {
            error = "远程连接设置尚未保存，正在重试，请勿重启";
        }
        let registration = self.relay_registration();
        let (enabled, pending, devices, relay_ready, relay_issuing) = {
            let mobile = self.mobile.as_mut().unwrap();
            if self
                .mobile_pair
                .as_ref()
                .and_then(|row| row.int_at("expiresAt"))
                .is_some_and(|end| end <= now as i64)
                || !mobile.pairing()
            {
                self.mobile_pair = None;
            }
            #[cfg(windows)]
            let (relay_ready, relay_issuing) =
                self.relay_task.as_ref().map_or((false, false), |link| {
                    (
                        link.client.is_ready(),
                        link.pair_ack
                            .as_ref()
                            .is_some_and(|(slot, _)| mobile.awaiting_relay(slot, now)),
                    )
                });
            #[cfg(not(windows))]
            let (relay_ready, relay_issuing) = (false, false);
            (
                mobile.enabled,
                mobile.pending(now),
                mobile.devices(now),
                relay_ready,
                relay_issuing,
            )
        };
        #[cfg(windows)]
        let connecting = self.relay_task.as_ref().is_some_and(|task| task.alive());
        #[cfg(not(windows))]
        let connecting = false;
        let preferred_mode = if matches!(
            self.preferred_route.as_str(),
            "relay" | "wifi" | "tailscale"
        ) {
            self.preferred_route.as_str()
        } else if !self.mobile_relay.is_empty() {
            "relay"
        } else {
            self.mobile_listeners
                .first()
                .map_or("wifi", |listener| listener.mode.name())
        };
        let ready = |mode: Mode| {
            self.mobile_listeners
                .iter()
                .any(|listener| listener.mode == mode)
        };
        let pair = self.mobile_pair.clone().unwrap_or(Json::Null);
        Json::object([
            ("enabled", Json::Bool(enabled)),
            (
                "desktop",
                Json::from(if enabled { "connected" } else { "paused" }),
            ),
            ("preferred_mode", Json::from(preferred_mode)),
            ("auto_path", Json::Bool(self.auto_path)),
            (
                "private_direct",
                Json::Bool(
                    self.auto_path
                        && self.mobile_private.is_none()
                        && self.private_video_ip.is_some(),
                ),
            ),
            (
                "routes",
                Json::object([
                    (
                        "wifi",
                        Json::from(if ready(Mode::Wifi) {
                            "ready"
                        } else {
                            "unavailable"
                        }),
                    ),
                    (
                        "tailscale",
                        Json::from(if self.mobile_private.is_some() && ready(Mode::Private) {
                            "ready"
                        } else {
                            "unavailable"
                        }),
                    ),
                    (
                        "relay",
                        Json::from(if relay_ready {
                            "ready"
                        } else if connecting {
                            "relay_connecting"
                        } else if self.mobile_relay.is_empty() {
                            "relay_empty"
                        } else {
                            "relay_offline"
                        }),
                    ),
                ]),
            ),
            ("private", self.mobile_private.clone().unwrap_or(Json::Null)),
            ("relay_url", Json::from(self.mobile_relay.as_str())),
            ("default_relay", Json::Bool(!self.default_relay.is_empty())),
            (
                "using_default",
                Json::Bool(
                    !self.mobile_relay.is_empty() && self.mobile_relay == self.default_relay,
                ),
            ),
            ("registration", Json::from(registration)),
            ("issuing", Json::Bool(relay_issuing)),
            ("pair", pair),
            ("pending", pending),
            ("devices", devices),
            ("sharing", Json::Null),
            ("alert", Json::Bool(false)),
            ("error", Json::from(error)),
            ("stopSave", Json::from("")),
            (
                "pairingReady",
                Json::Bool(enabled && (!self.mobile_listeners.is_empty() || relay_ready)),
            ),
            ("deviceManagementReady", Json::Bool(true)),
        ])
    }

    fn vault_unavailable() -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from("账号库不可用")),
        ])
    }

    fn remote_input_paused_result() -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from("账号切换或恢复期间已暂停远程控制")),
            ("code", Json::from("remote_input_paused")),
        ])
    }

    fn payload_object(payload: Option<&Json>) -> Option<&Json> {
        payload.filter(|value| matches!(value, Json::Object(_)))
    }

    pub fn vault_secret(&self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let Some(payload) = Self::payload_object(payload) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("没有这个账号的记录")),
            ]);
        };
        let email = payload.str_at("email").unwrap_or("");
        let field = payload.str_at("field").unwrap_or("password");
        match store.vault_secret(email, field) {
            Ok(value) => Json::object([("ok", Json::Bool(true)), ("value", Json::from(value))]),
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error.0))]),
        }
    }

    pub fn vault_import(&self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let text = Self::payload_object(payload)
            .and_then(|value| value.str_at("text"))
            .unwrap_or("");
        store.vault_import(text)
    }

    pub fn vault_save(&self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let Some(payload) = Self::payload_object(payload) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号资料格式不正确")),
            ]);
        };
        store.vault_save(payload)
    }

    pub fn vault_forget(&self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let email = Self::payload_object(payload)
            .and_then(|value| value.str_at("email"))
            .unwrap_or("");
        match store.vault_forget(email) {
            Ok(removed) => {
                Json::object([("ok", Json::Bool(true)), ("removed", Json::Bool(removed))])
            }
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error.0))]),
        }
    }

    pub fn vault_fill(&self, payload: Option<&Json>, commit: bool) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let Some(payload) = Self::payload_object(payload) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("请粘贴账号资料")),
            ]);
        };
        let text = payload.str_at("text").unwrap_or("");
        let replace = payload.bool_at("replace") == Some(true);
        store.vault_fill(text, replace, commit)
    }

    fn codex_capability(&self) -> Json {
        let (state, source) = match &self.store {
            None => ("unknown", Json::Null),
            Some(store) => match login::resolve_codex(&*self.ports.process, store.data_dir()) {
                Ok((_, source)) => ("available", source.into()),
                Err(_) => ("missing", Json::Null),
            },
        };
        Json::object([("state", state.into()), ("source", source)])
    }

    fn backup_choose(&mut self) -> Json {
        match self.choose_native_paths("backup", "") {
            Ok(paths) => match paths.first() {
                Some(path) => self.backup_select_path(path),
                None => backup_picker_cancelled(),
            },
            Err(error) => error_result(error),
        }
    }

    pub fn backup_select_bytes(&mut self, raw: Vec<u8>, name: &str) -> Json {
        match self.backup.select_bytes(raw, name) {
            Ok(()) => Json::object([
                ("ok", Json::Bool(true)),
                ("filename", Json::from(self.backup.name().to_owned())),
            ]),
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error.0))]),
        }
    }

    pub fn backup_select_path(&mut self, path: &std::path::Path) -> Json {
        match self.backup.select_path(path) {
            Ok(()) => Json::object([
                ("ok", Json::Bool(true)),
                ("filename", Json::from(self.backup.name().to_owned())),
            ]),
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error.0))]),
        }
    }

    fn backup_info(&self) -> Json {
        match self.store.as_ref() {
            Some(store) => self.backup.info(store),
            None => Json::object([
                ("ok", Json::Bool(true)),
                ("archived_count", Json::Int(0)),
                ("archived_accounts", Json::Array(Vec::new())),
            ]),
        }
    }

    fn backup_unlock(&mut self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let password = payload.and_then(Json::as_str).unwrap_or("");
        self.backup.unlock(store, password)
    }

    fn backup_clear(&mut self) -> Json {
        self.backup.clear();
        Json::object([("ok", Json::Bool(true))])
    }

    fn backup_import(&mut self, payload: Option<&Json>) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let Some(options) = Self::payload_object(payload) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("导入选项不合法")),
            ]);
        };
        self.backup.import_selected(store, options)
    }

    fn backup_export(&self, args: &[Json]) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::vault_unavailable();
        };
        let Some(options) = args
            .first()
            .filter(|value| matches!(value, Json::Object(_)))
        else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("导出选项不合法")),
            ]);
        };
        let password = args.get(1).and_then(Json::as_str).unwrap_or("");
        let paths = match self.choose_native_paths("backup", "ChatGPTnx.nxbackup") {
            Ok(paths) => paths,
            Err(error) => return error_result(error),
        };
        let Some(path) = paths.first() else {
            return backup_picker_cancelled();
        };
        match self.backup.export(store, options, password, path) {
            Ok(result) => result,
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error.0))]),
        }
    }

    fn login_unavailable() -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from("账号库不可用")),
        ])
    }

    pub fn add_start(&mut self, args: &[Json]) -> Json {
        if self.store.is_none() {
            return Self::login_unavailable();
        }
        if self.login_flow.borrow().is_some()
            || self.desktop_login.is_some()
            || self.codex_download.borrow().is_some()
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("已在登录流程中")),
            ]);
        }
        let email = args
            .first()
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let use_existing = matches!(args.get(1), Some(Json::Bool(true)));
        let download = matches!(args.get(2), Some(Json::Bool(true)));
        let desktop_fallback = matches!(args.get(3), Some(Json::Bool(true)));
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        self.extra.error = None;
        *self.download_error.borrow_mut() = None;
        let available = login::locate_codex(&*self.ports.process, store.data_dir()).is_ok();
        if !available && !download {
            if desktop_fallback {
                if let Some(target) = email.as_deref() {
                    if let Some(existing) = store
                        .read_accounts()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|item| item.eq_ignore_ascii_case(target))
                    {
                        return self.reauth_start(&[
                            Json::from(existing),
                            Json::Bool(use_existing),
                            Json::Bool(false),
                            Json::Bool(true),
                        ]);
                    }
                }
                return self.start_desktop_login(&store, LoginKind::Add, email);
            }
            return Json::object([
                ("ok", Json::Bool(true)),
                ("accepted", Json::Bool(false)),
                ("codex_missing", Json::Bool(true)),
            ]);
        }
        let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
        let mut flow = match engine.prepare_add(email.as_deref(), use_existing) {
            Ok(flow) => flow,
            Err(failure) => return failure.to_json(),
        };
        let blur = self.blur_leases.acquire(BlurReason::Login);
        if !available {
            return self.begin_download(LoginKind::Add, flow, blur);
        }
        if let Err(failure) = engine.start_prepared(&mut flow) {
            return failure.to_json();
        }
        self.finish_prepared_start(LoginKind::Add, flow, blur)
    }

    pub fn reauth_start(&mut self, args: &[Json]) -> Json {
        if self.store.is_none() {
            return Self::login_unavailable();
        }
        let Some(email) = args.first().and_then(Json::as_str) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不在清单中")),
            ]);
        };
        if self.login_flow.borrow().is_some()
            || self.desktop_login.is_some()
            || self.codex_download.borrow().is_some()
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("已在重新登录流程中")),
            ]);
        }
        let use_existing = matches!(args.get(1), Some(Json::Bool(true)));
        let download = matches!(args.get(2), Some(Json::Bool(true)));
        let desktop_fallback = matches!(args.get(3), Some(Json::Bool(true)));
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        self.extra.error = None;
        *self.download_error.borrow_mut() = None;
        let existing = store
            .read_accounts()
            .unwrap_or_default()
            .into_iter()
            .find(|item| item.eq_ignore_ascii_case(email.trim()));
        let Some(existing) = existing else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不在清单中")),
            ]);
        };
        let available = login::locate_codex(&*self.ports.process, store.data_dir()).is_ok();
        if !available && !download {
            if desktop_fallback {
                let complete = store
                    .snapshot_path(&existing)
                    .ok()
                    .and_then(|path| nx_vault::credential::identity(&path))
                    .is_some_and(|(who, workspace)| {
                        workspace.is_some()
                            && who.is_some_and(|who| who.eq_ignore_ascii_case(&existing))
                    });
                if !complete {
                    return Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::from("账号快照不完整，无法安全重新登录")),
                    ]);
                }
                return self.start_desktop_login(&store, LoginKind::Reauth, Some(existing));
            }
            return Json::object([
                ("ok", Json::Bool(true)),
                ("accepted", Json::Bool(false)),
                ("codex_missing", Json::Bool(true)),
            ]);
        }
        let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
        let mut flow = match engine.prepare_reauth(&existing, use_existing) {
            Ok(flow) => flow,
            Err(failure) => return failure.to_json(),
        };
        let blur = self.blur_leases.acquire(BlurReason::Login);
        if !available {
            return self.begin_download(LoginKind::Reauth, flow, blur);
        }
        if let Err(failure) = engine.start_prepared(&mut flow) {
            return failure.to_json();
        }
        self.finish_prepared_start(LoginKind::Reauth, flow, blur)
    }

    pub fn add_finish(&mut self) -> Json {
        self.finish_login(LoginKind::Add)
    }

    pub fn reauth_finish(&mut self) -> Json {
        self.finish_login(LoginKind::Reauth)
    }

    fn finish_prepared_start(&mut self, kind: LoginKind, flow: LoginFlow, blur: BlurLease) -> Json {
        let id = flow.id().to_owned();
        self.login_result = None;
        self.extra.error = None;
        *self.login_progress.borrow_mut() = Some(Json::object([
            ("kind", Json::from(kind.as_str())),
            ("status", Json::from("waiting")),
            ("message", Json::from("等待登录")),
        ]));
        *self.login_flow.borrow_mut() = Some(flow);
        *self.login_blur.borrow_mut() = Some(blur);
        *self.download_error.borrow_mut() = None;
        self.bump_revision();
        Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(true)),
            ("id", Json::from(id)),
        ])
    }

    fn begin_download(&mut self, kind: LoginKind, mut flow: LoginFlow, blur: BlurLease) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        self.extra.error = None;
        flow.set_downloading(true);
        let id = flow.id().to_owned();
        let email = flow.target_email().map(str::to_owned);
        let cancel = flow.cancel_flag().shared_atomic();
        let committed = Arc::new(AtomicBool::new(false));
        let commit_lock = flow.commit_lock_handle();
        let (sender, receiver) = std::sync::mpsc::channel();
        let source = self.codex_source.clone();
        let data_dir = store.data_dir().to_path_buf();
        let cancel_flag = cancel.clone();
        let committed_flag = committed.clone();
        let worker_lock = commit_lock.clone();
        let spawned = std::thread::Builder::new()
            .name("nx-codex-download".into())
            .spawn(move || {
                let gate = codex_fetch::DownloadCommit {
                    lock: &worker_lock,
                    cancel: &cancel_flag,
                    committed: &committed_flag,
                };
                let result = codex_fetch::download_codex_with_commit(
                    &data_dir,
                    source.as_ref(),
                    &cancel_flag,
                    codex_fetch::CodexArch::current(),
                    Some(&gate),
                );
                let _ = sender.send(result);
            });
        if spawned.is_err() {
            flow.cleanup();
            let result = download_result(
                &id,
                kind,
                email.as_deref(),
                Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("无法开始下载官方登录组件")),
                    ("error_code", Json::from("codex_download")),
                ]),
            );
            *self.download_error.borrow_mut() = Some(result.clone());
            return result;
        }
        *self.login_flow.borrow_mut() = Some(flow);
        *self.login_progress.borrow_mut() = Some(Json::object([
            ("kind", Json::from(kind.as_str())),
            ("status", Json::from("downloading")),
            ("id", id.as_str().into()),
            ("message", Json::from("正在下载官方登录组件…")),
        ]));
        self.login_result = None;
        *self.login_blur.borrow_mut() = Some(blur);
        *self.codex_download.borrow_mut() = Some(CodexDownloadJob {
            id: id.clone(),
            email,
            receiver,
            cancel,
            committed,
            commit_lock,
            kind,
        });
        *self.download_error.borrow_mut() = None;
        self.bump_revision();
        Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(true)),
            ("id", Json::from(id)),
        ])
    }

    fn poll_codex_download(&self) {
        let received = {
            let jobs = self.codex_download.borrow();
            let Some(job) = jobs.as_ref() else {
                return;
            };
            match job.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(codex_fetch::FetchError {
                        code: "codex_download",
                        category: "worker",
                        message: "无法准备组件，请重试".to_owned(),
                    }))
                }
            }
        };
        let Some(result) = received else {
            return;
        };
        let Some(job) = self.codex_download.borrow_mut().take() else {
            return;
        };
        let committed = job.committed.load(Ordering::SeqCst);
        match result {
            Ok(_) if committed => {
                let Some(mut flow) = self.login_flow.borrow_mut().take() else {
                    return;
                };
                flow.set_downloading(false);
                let Some(store) = self.store.clone() else {
                    *self.login_progress.borrow_mut() = None;
                    return;
                };
                let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
                match engine.start_prepared(&mut flow) {
                    Ok(()) => {
                        *self.login_progress.borrow_mut() = Some(Json::object([
                            ("kind", Json::from(flow.kind().as_str())),
                            ("status", Json::from("waiting")),
                            ("message", Json::from("等待登录")),
                        ]));
                        *self.download_error.borrow_mut() = None;
                        *self.login_flow.borrow_mut() = Some(flow);
                    }
                    Err(failure) => {
                        flow.cleanup();
                        *self.login_progress.borrow_mut() = None;
                        *self.login_blur.borrow_mut() = None;
                        *self.download_error.borrow_mut() = Some(job.result(failure.to_json()));
                    }
                }
            }
            Ok(_) => {
                if let Some(mut flow) = self.login_flow.borrow_mut().take() {
                    flow.cleanup();
                }
                *self.login_progress.borrow_mut() = None;
                *self.login_blur.borrow_mut() = None;
                *self.download_error.borrow_mut() =
                    Some(job.result(codex_fetch::FetchError::cancelled().to_json()));
            }
            Err(error) => {
                if let Some(mut flow) = self.login_flow.borrow_mut().take() {
                    flow.cleanup();
                }
                *self.login_progress.borrow_mut() = None;
                *self.login_blur.borrow_mut() = None;
                *self.download_error.borrow_mut() = Some(job.result(error.to_json()));
            }
        }
    }

    fn poll_desktop_login(&mut self) -> bool {
        let Some(login) = self.desktop_login.as_ref() else {
            return false;
        };
        let retrying = self
            .login_progress
            .borrow()
            .as_ref()
            .and_then(|value| value.str_at("status"))
            == Some("retry");
        if self.desktop_login_status(login) != "ready" {
            self.desktop_login_observation = None;
            return true;
        }
        let Some(store) = self.store.as_ref() else {
            return true;
        };
        let Some(signature) = nx_vault::credential::content_fingerprint(&store.auth_path()) else {
            return true;
        };
        let now = self.ports.clock.monotonic_ms();
        match &self.desktop_login_observation {
            Some((previous, at)) if *previous == signature => {
                if !retrying && now.saturating_sub(*at) >= 600 {
                    let kind = login.kind;
                    let result = self.finish_desktop_login(kind);
                    if self.desktop_login.is_some() && result.bool_at("ok") == Some(false) {
                        *self.login_progress.borrow_mut() = Some(Json::object([
                            ("kind", kind.as_str().into()),
                            ("status", "retry".into()),
                            ("message", "验证未完成，请重试".into()),
                        ]));
                    }
                }
            }
            _ => {
                if retrying && self.desktop_login_observation.is_some() {
                    *self.login_progress.borrow_mut() = Some(Json::object([
                        ("kind", login.kind.as_str().into()),
                        ("status", "waiting".into()),
                        ("message", "正在验证账号".into()),
                    ]));
                }
                self.desktop_login_observation = Some((signature, now));
            }
        }
        true
    }

    fn desktop_login_status(&self, login: &DesktopLogin) -> &'static str {
        if login.phase != DesktopLoginPhase::Login {
            return "waiting";
        }
        let Some(store) = self.store.as_ref() else {
            return "waiting";
        };
        let Some((Some(email), Some(_workspace))) =
            nx_vault::credential::identity(store.auth_path())
        else {
            return "waiting";
        };
        match login.kind {
            LoginKind::Add => {
                if login
                    .previous
                    .as_deref()
                    .is_some_and(|previous| previous.eq_ignore_ascii_case(&email))
                {
                    return "unchanged";
                }
                if login
                    .target_email
                    .as_deref()
                    .is_some_and(|target| !target.eq_ignore_ascii_case(&email))
                {
                    return "waiting";
                }
                if store
                    .read_accounts()
                    .unwrap_or_default()
                    .iter()
                    .any(|saved| saved.eq_ignore_ascii_case(&email))
                {
                    return "existing";
                }
                "ready"
            }
            LoginKind::Reauth => {
                if login
                    .target_email
                    .as_deref()
                    .is_some_and(|target| target.eq_ignore_ascii_case(&email))
                {
                    "ready"
                } else {
                    "waiting"
                }
            }
        }
    }

    fn start_desktop_login(
        &mut self,
        store: &Store,
        kind: LoginKind,
        target_email: Option<String>,
    ) -> Json {
        if store.auth_path().is_file()
            && !nx_vault::credential::identity(store.auth_path())
                .is_some_and(|(email, workspace)| email.is_some() && workspace.is_some())
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                (
                    "error",
                    Json::from("无法验证当前登录凭据，暂不能退出并打开桌面端登录"),
                ),
                ("error_code", Json::from("desktop_login")),
            ]);
        }
        let previous =
            nx_vault::credential::identity(store.auth_path()).and_then(|(email, _)| email);
        let id = nx_vault::random_hex(16);
        self.desktop_login_observation = None;
        *self.login_blur.borrow_mut() = Some(self.blur_leases.acquire(BlurReason::Login));
        self.desktop_login = Some(DesktopLogin {
            id: id.clone(),
            kind,
            target_email: target_email.clone(),
            previous,
            phase: DesktopLoginPhase::Parking,
        });
        *self.login_progress.borrow_mut() = Some(Json::object([
            ("kind", Json::from(kind.as_str())),
            ("status", Json::from("parking")),
            ("message", Json::from("备份当前登录 · 打开桌面端")),
        ]));
        self.bump_revision();
        let request = SwitchRequest::park();
        let outcome = account_switch::switch_account(
            store,
            &*self.ports.process,
            &*self.ports.clock,
            &request,
        );
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(failure) => {
                *self.login_progress.borrow_mut() = None;
                if failure.recovery_needed {
                    self.set_switch_recovery(true);
                } else {
                    self.desktop_login = None;
                    *self.login_blur.borrow_mut() = None;
                }
                let message = if failure.recovery_needed {
                    "无法打开桌面端登录，请先恢复原账号"
                } else {
                    "无法打开桌面端登录，请检查 ChatGPT 桌面端后重试"
                };
                self.extra.error = Some(Json::object([
                    ("id", Json::from(id)),
                    ("kind", Json::from("login")),
                    ("message", Json::from(message)),
                    ("error_code", Json::from("desktop_login")),
                ]));
                self.bump_revision();
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from(message)),
                    ("error_code", Json::from("desktop_login")),
                ]);
            }
        };
        if !outcome.desktop_was_running {
            let launched = self.ports.process.start_desktop().is_ok()
                && matches!(self.ports.process.wait_desktop_window(25_000), Ok(true));
            if !launched {
                let mut restored = true;
                if outcome.origin_auth_sha.is_some() {
                    let raw = outcome
                        .recovery_file
                        .as_ref()
                        .and_then(|path| std::fs::read(path).ok())
                        .and_then(|bytes| Store::decrypt_credential(&bytes).ok());
                    restored = match raw {
                        Some(raw) => store.write_live_raw(&raw).is_ok(),
                        None => false,
                    };
                }
                let _ = self.ports.process.stop_desktop();
                let message = if restored {
                    self.desktop_login = None;
                    *self.login_blur.borrow_mut() = None;
                    "无法打开桌面端登录，请检查 ChatGPT 桌面端后重试"
                } else {
                    self.set_switch_recovery(true);
                    "无法打开桌面端登录，请先恢复原账号"
                };
                *self.login_progress.borrow_mut() = None;
                self.extra.error = Some(Json::object([
                    ("id", Json::from(id)),
                    ("kind", Json::from("login")),
                    ("message", Json::from(message)),
                    ("error_code", Json::from("desktop_login")),
                ]));
                self.bump_revision();
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from(message)),
                    ("error_code", Json::from("desktop_login")),
                ]);
            }
        }
        if let Some(login) = self.desktop_login.as_mut() {
            login.phase = DesktopLoginPhase::Login;
            login.previous = outcome.origin;
        }
        *self.login_progress.borrow_mut() = Some(Json::object([
            ("kind", Json::from(kind.as_str())),
            ("status", Json::from("waiting")),
            ("message", Json::from("等待登录")),
        ]));
        self.extra.error = None;
        *self.download_error.borrow_mut() = None;
        self.bump_revision();
        Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(true)),
            ("id", Json::from(id)),
        ])
    }

    fn finish_desktop_login(&mut self, kind: LoginKind) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        let Some(login) = self.desktop_login.as_ref() else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("请先开始登录")),
            ]);
        };
        if login.phase != DesktopLoginPhase::Login {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("登录窗口尚未准备完成，请先恢复原账号")),
            ]);
        }
        let login = DesktopLogin {
            id: login.id.clone(),
            kind: login.kind,
            target_email: login.target_email.clone(),
            previous: login.previous.clone(),
            phase: login.phase,
        };
        if login.kind != kind {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("请先开始登录")),
            ]);
        }
        let raw = match store.read_credential_file(&store.auth_path()) {
            Ok(raw) => raw,
            Err(_) => {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    (
                        "error",
                        Json::from("未读取到完整登录凭据，请先在桌面端完成登录"),
                    ),
                ])
            }
        };
        let (email, _workspace) = match crate::vault_store::strict_login_identity(&raw) {
            Ok(identity) => identity,
            Err(_) => {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    (
                        "error",
                        Json::from("未读取到完整登录凭据，请先在桌面端完成登录"),
                    ),
                ])
            }
        };
        match kind {
            LoginKind::Add => {
                if login
                    .target_email
                    .as_deref()
                    .is_some_and(|target| !target.eq_ignore_ascii_case(&email))
                {
                    return Json::object([
                        ("ok", Json::Bool(false)),
                        (
                            "error",
                            Json::from("登录的账号与所选账号不一致，请确认后重试"),
                        ),
                    ]);
                }
                if login
                    .previous
                    .as_deref()
                    .is_some_and(|previous| previous.eq_ignore_ascii_case(&email))
                {
                    return Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::from("当前仍是添加前的账号，请先登录新账号")),
                    ]);
                }
                if store
                    .read_accounts()
                    .unwrap_or_default()
                    .iter()
                    .any(|saved| saved.eq_ignore_ascii_case(&email))
                {
                    return Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::from("这个账号已经在清单里，无需重复添加")),
                    ]);
                }
            }
            LoginKind::Reauth => {
                if !login
                    .target_email
                    .as_deref()
                    .is_some_and(|target| target.eq_ignore_ascii_case(&email))
                {
                    return Json::object([
                        ("ok", Json::Bool(false)),
                        (
                            "error",
                            Json::from("登录的不是待修复账号；不会覆盖原账号快照"),
                        ),
                    ]);
                }
            }
        }
        let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
        let prepared = match kind {
            LoginKind::Add => engine.prepare_add(login.target_email.as_deref(), false),
            LoginKind::Reauth => engine.prepare_reauth(&email, false),
        };
        let mut flow = match prepared {
            Ok(flow) => flow,
            Err(failure) => return failure.to_json(),
        };
        flow.set_raw(raw);
        let _attempt_blur = self.blur_leases.acquire(BlurReason::Login);
        let result = match self.quota_state.as_ref() {
            Some(state) => {
                let net = QuotaNet::new(&*self.ports.http, &*self.ports.clock, state);
                engine.finish(&mut flow, &net)
            }
            None => {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("账号库不可用")),
                ])
            }
        };
        if result.contains_key("id") && result.contains_key("quota_ok") {
            if let Some(email) = result.str_at("email") {
                self.quota_results.remove(email);
            }
            self.login_result = Some(result.clone());
            self.desktop_login = None;
            *self.login_progress.borrow_mut() = None;
            *self.login_blur.borrow_mut() = None;
            self.bump_revision();
            return result;
        }
        if result.bool_at("retryable") == Some(true) {
            *self.login_progress.borrow_mut() = Some(Json::object([
                ("kind", Json::from(kind.as_str())),
                ("status", Json::from("retry")),
                ("message", Json::from("验证未完成，请重试")),
            ]));
        }
        self.bump_revision();
        result
    }

    fn cancel_desktop_login(&mut self, kind: LoginKind) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        let previous = self
            .desktop_login
            .as_ref()
            .filter(|login| login.kind == kind)
            .and_then(|login| login.previous.clone());
        let restore_failed = || {
            Json::object([
                ("ok", false.into()),
                ("error", "尚未恢复原账号，请重试取消".into()),
            ])
        };
        if self.recovery_needed && account_switch::recover_switch(&store).is_err() {
            return restore_failed();
        }
        let request = previous
            .as_deref()
            .map(SwitchRequest::manual)
            .or_else(|| store.auth_path().is_file().then(SwitchRequest::park));
        if let Some(mut request) = request {
            request.task_continuation = false;
            if let Err(error) = account_switch::switch_account(
                &store,
                &*self.ports.process,
                &*self.ports.clock,
                &request,
            ) {
                self.set_switch_recovery(error.recovery_needed);
                return restore_failed();
            }
        }
        self.desktop_login = None;
        self.desktop_login_observation = None;
        *self.login_progress.borrow_mut() = None;
        *self.login_blur.borrow_mut() = None;
        self.set_switch_recovery(false);
        self.bump_revision();
        Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(true))])
    }

    fn finish_login(&mut self, kind: LoginKind) -> Json {
        if self
            .desktop_login
            .as_ref()
            .is_some_and(|login| login.kind == kind)
        {
            return self.finish_desktop_login(kind);
        }
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        let missing = match kind {
            LoginKind::Add => "请先开始添加账号",
            LoginKind::Reauth => "请先开始重新登录",
        };
        let Some(flow) = self.login_flow.borrow_mut().take() else {
            return Json::object([("ok", Json::Bool(false)), ("error", Json::from(missing))]);
        };
        if flow.kind() != kind {
            *self.login_flow.borrow_mut() = Some(flow);
            return Json::object([("ok", Json::Bool(false)), ("error", Json::from(missing))]);
        }
        let mut flow = flow;
        if flow.is_downloading() {
            *self.login_flow.borrow_mut() = Some(flow);
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("正在下载官方登录组件，请稍候")),
            ]);
        }
        let _attempt_blur = self.blur_leases.acquire(BlurReason::Login);
        let result = match self.quota_state.as_ref() {
            Some(state) => {
                let net = QuotaNet::new(&*self.ports.http, &*self.ports.clock, state);
                let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
                engine.finish(&mut flow, &net)
            }
            None => {
                *self.login_flow.borrow_mut() = Some(flow);
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("账号库不可用")),
                ]);
            }
        };
        if result.contains_key("id") && result.contains_key("quota_ok") {
            if let Some(email) = result.str_at("email") {
                self.quota_results.remove(email);
            }
            self.login_result = Some(result.clone());
            *self.login_progress.borrow_mut() = None;
            *self.login_blur.borrow_mut() = None;
            self.bump_revision();
            return result;
        }
        if result.bool_at("retryable") == Some(true) {
            *self.login_flow.borrow_mut() = Some(flow);
            *self.login_progress.borrow_mut() = Some(Json::object([
                ("kind", Json::from(kind.as_str())),
                ("status", Json::from("retry")),
                ("message", Json::from("验证未完成，请重试")),
            ]));
            self.bump_revision();
            return result;
        }
        *self.login_progress.borrow_mut() = None;
        *self.login_blur.borrow_mut() = None;
        self.bump_revision();
        result
    }

    pub fn add_cancel(&mut self) -> Json {
        self.cancel_login_args(LoginKind::Add, false)
    }

    pub fn add_cancel_args(&mut self, args: &[Json]) -> Json {
        let download_only = matches!(args.first(), Some(Json::Bool(true)));
        self.cancel_login_args(LoginKind::Add, download_only)
    }

    pub fn reauth_cancel(&mut self) -> Json {
        self.cancel_login_args(LoginKind::Reauth, false)
    }

    pub fn reauth_cancel_args(&mut self, args: &[Json]) -> Json {
        let download_only = matches!(args.first(), Some(Json::Bool(true)));
        self.cancel_login_args(LoginKind::Reauth, download_only)
    }

    fn cancel_login_args(&mut self, kind: LoginKind, download_only: bool) -> Json {
        if self
            .desktop_login
            .as_ref()
            .is_some_and(|login| login.kind == kind)
        {
            if download_only {
                return Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(false))]);
            }
            return self.cancel_desktop_login(kind);
        }
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        let mut flow = match self.login_flow.borrow_mut().take() {
            Some(flow) if flow.kind() == kind => flow,
            Some(flow) => {
                *self.login_flow.borrow_mut() = Some(flow);
                return Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(false))]);
            }
            None => {
                return Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(false))])
            }
        };
        if flow.is_downloading() {
            let job_parts = self
                .codex_download
                .borrow()
                .as_ref()
                .filter(|job| job.kind == kind)
                .map(|job| {
                    (
                        job.cancel.clone(),
                        job.committed.clone(),
                        job.commit_lock.clone(),
                    )
                });
            let accepted = if let Some((job_cancel, committed_flag, commit_lock)) = job_parts {
                codex_fetch::cancel_download(&commit_lock, &job_cancel, &committed_flag)
            } else {
                flow.cancel_flag().cancel();
                true
            };
            if !accepted {
                let id = flow.id().to_owned();
                *self.login_flow.borrow_mut() = Some(flow);
                return Json::object([
                    ("ok", Json::Bool(true)),
                    ("accepted", Json::Bool(false)),
                    ("download_committed", Json::Bool(true)),
                    ("id", id.into()),
                    ("message", Json::from("官方登录组件已安装")),
                ]);
            }
            *self.login_progress.borrow_mut() = Some(Json::object([
                ("kind", Json::from(kind.as_str())),
                ("status", Json::from("downloading")),
                ("message", Json::from("正在取消下载…")),
                ("id", flow.id().into()),
            ]));
            *self.login_flow.borrow_mut() = Some(flow);
            self.bump_revision();
            return Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(true))]);
        }
        if download_only {
            *self.login_flow.borrow_mut() = Some(flow);
            return Json::object([("ok", Json::Bool(true)), ("accepted", Json::Bool(false))]);
        }
        let engine = LoginEngine::new(&store, &*self.ports.process, &*self.ports.clock);
        let result = engine.cancel(&mut flow);
        if result.bool_at("accepted") == Some(true) {
            flow.cleanup();
            *self.login_blur.borrow_mut() = None;
            *self.login_progress.borrow_mut() = None;
            self.bump_revision();
        } else {
            *self.login_flow.borrow_mut() = Some(flow);
        }
        result
    }

    fn quota_net_result<F>(&self, work: F) -> Option<Json>
    where
        F: FnOnce(&QuotaNet<'_, dyn crate::ports::HttpPort, dyn crate::ports::Clock>) -> Json,
    {
        let state = self.quota_state.as_ref()?;
        let net = QuotaNet::new(&*self.ports.http, &*self.ports.clock, state);
        Some(work(&net))
    }

    pub fn get_usage(&mut self, args: &[Json]) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::vault_unavailable();
        };
        let Some(email) = args.first().and_then(Json::as_str) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不存在")),
            ]);
        };
        let force = matches!(args.get(1), Some(Json::Bool(true)));
        let accounts = store.read_accounts().unwrap_or_default();
        if !accounts
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(email))
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不存在")),
            ]);
        }
        if !force {
            if let Some(previous) = self.usage_results.get(email) {
                if previous.bool_at("ok") == Some(true) {
                    let fresh = previous.int_at("fetched_at").is_some_and(|stamp| {
                        let age = self.ports.clock.now_unix() - stamp;
                        (0..600).contains(&age)
                    });
                    if fresh
                        && previous.str_at("identity_key").is_some_and(|id| {
                            operations::usage::key(&store, email).as_deref() == Some(id)
                        })
                    {
                        return previous.clone();
                    }
                }
            }
        }
        let current = store
            .current_account()
            .is_some_and(|value| value.eq_ignore_ascii_case(email));
        let Some(result) = self.quota_net_result(|net| net.query_usage(email, current, None))
        else {
            return Self::vault_unavailable();
        };
        self.record_usage(&store, email, result.clone());
        self.bump_revision();
        result
    }

    pub fn refresh_one(&mut self, args: &[Json]) -> Json {
        let Some(store) = self.store.clone() else {
            if self.unreadable_store.is_some() {
                return Json::object([
                    ("ok", false.into()),
                    ("error_code", "credential_unreadable".into()),
                ]);
            }
            return Self::vault_unavailable();
        };
        let Some(email) = args.first().and_then(Json::as_str) else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不存在")),
            ]);
        };
        #[cfg(windows)]
        if self.extra.quota_jobs.is_some() {
            if !store
                .read_accounts()
                .is_ok_and(|rows| rows.iter().any(|name| name == email))
            {
                return Json::object([("ok", false.into()), ("error", "账号不存在".into())]);
            }
            return self
                .enqueue_quota(
                    vec![email.to_owned()],
                    false,
                    args.get(1).and_then(Json::as_bool) != Some(true),
                )
                .unwrap_or_else(|error| {
                    Json::object([("ok", false.into()), ("error", error.into())])
                });
        }
        let current = store
            .current_account()
            .is_some_and(|value| value.eq_ignore_ascii_case(email));
        let Some(result) = self.quota_net_result(|net| net.refresh(email, current, None)) else {
            return Self::vault_unavailable();
        };
        self.record_quota(&store, email, result.clone());
        self.bump_revision();
        result
    }

    pub fn consume_reset(&mut self, args: &[Json]) -> Json {
        if self.store.is_none() {
            return Self::vault_unavailable();
        }
        let email = args.first().and_then(Json::as_str).unwrap_or("");
        if !self.store.as_ref().is_some_and(|s| {
            s.read_accounts()
                .is_ok_and(|rows| rows.iter().any(|e| e == email))
        }) {
            return Json::object([("ok", false.into()), ("error", "账号不在清单中".into())]);
        }
        let credit_id = args.get(1).and_then(Json::as_str).unwrap_or("");
        let request_id = args.get(2).and_then(Json::as_str).unwrap_or("");
        let Some(result) =
            self.quota_net_result(|net| net.consume_reset(email, credit_id, request_id))
        else {
            return Self::vault_unavailable();
        };
        self.bump_revision();
        result
    }

    fn switch_outcome_json(outcome: &SwitchOutcome, operation_id: &str) -> Json {
        let mut result = Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(!outcome.already_current)),
            ("already_current", Json::Bool(outcome.already_current)),
            ("committed", Json::Bool(outcome.committed)),
            ("source", Json::from(outcome.source.clone())),
            ("operation_id", Json::from(operation_id)),
            (
                "origin",
                outcome.origin.clone().map_or(Json::Null, Json::from),
            ),
            (
                "target",
                outcome.target.clone().map_or(Json::Null, Json::from),
            ),
            (
                "origin_auth_sha",
                outcome
                    .origin_auth_sha
                    .clone()
                    .map_or(Json::Null, Json::from),
            ),
            (
                "target_auth_sha",
                outcome
                    .target_auth_sha
                    .clone()
                    .map_or(Json::Null, Json::from),
            ),
            (
                "commit_fence",
                outcome.commit_fence.map_or(Json::Null, Json::Int),
            ),
            ("workspace_migrated", Json::Bool(outcome.workspace_migrated)),
            (
                "desktop_was_running",
                Json::Bool(outcome.desktop_was_running),
            ),
            ("desktop_restarted", Json::Bool(outcome.desktop_restarted)),
            ("recovery_needed", Json::Bool(false)),
        ]);
        result.set(
            "recovery_evidence_kept",
            Json::Bool(outcome.recovery_file.is_some()),
        );
        result
    }

    fn set_switch_recovery(&mut self, needed: bool) {
        self.recovery_needed = needed;
        self.pauses.set_continuation_paused(needed);
        self.pauses.set_remote_input_paused(needed);
    }

    fn recover_switch_method(&mut self) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        if self.switching || self.login_flow.borrow().is_some() || self.desktop_login.is_some() {
            return error_result("account_operation_busy");
        }
        match account_switch::recover_switch(&store) {
            Ok(()) => {
                self.set_switch_recovery(false);
                if self
                    .extra
                    .error
                    .as_ref()
                    .and_then(|error| error.str_at("kind"))
                    == Some("switch")
                {
                    self.extra.error = None;
                }
                Json::object([("ok", true.into())])
            }
            Err(message) => Json::object([("ok", false.into()), ("error", message.into())]),
        }
    }

    fn execute_switch_operation(
        &mut self,
        mut request: SwitchRequest,
        operation_source: &str,
    ) -> Json {
        let Some(store) = self.store.clone() else {
            return Self::login_unavailable();
        };
        if self.switching || self.login_flow.borrow().is_some() || self.desktop_login.is_some() {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号操作尚未完成，请稍后重试")),
                ("code", Json::from("account_operation_busy")),
            ]);
        }
        if self.recovery_needed || account_switch::journal_requires_recovery(&store).unwrap_or(true)
        {
            self.set_switch_recovery(true);
            return Json::object([
                ("ok", Json::Bool(false)),
                (
                    "error",
                    Json::from("上次账号切换未完成；已保留恢复记录，请先人工恢复"),
                ),
                ("code", Json::from("recovery_needed")),
                ("recovery_needed", Json::Bool(true)),
            ]);
        }
        let accepted = self.begin_operation("switch", Some(operation_source));
        let blur = self.blur_leases.acquire(BlurReason::Switch);
        let operation_id = accepted.str_at("operation_id").unwrap_or("").to_owned();
        let start_revision = self.revision();
        request.operation_id = Some(operation_id.clone());
        request.task_continuation = self
            .settings
            .get("task_continuation")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        request.continuation_dir = Some(store.data_dir().to_path_buf());
        #[cfg(windows)]
        if let Some(watcher) = &self.auto_limit {
            request.cli_processes = Some(watcher.cli_processes.clone());
        }
        let target = request.target.clone();

        self.switch_notice_resume = None;
        self.show_switch_notice(
            Some(&operation_id),
            if request.kind.is_automatic() {
                SwitchNotice::Relaying
            } else {
                SwitchNotice::Switching
            },
        );
        // Pause continuation and remote input for the whole switch window.
        self.revoke_for_identity_change();
        self.cancel_bot_poll();
        self.pauses.begin_switch();
        self.switching = true;
        let result = account_switch::switch_account_with_progress(
            &store,
            &*self.ports.process,
            &*self.ports.clock,
            &request,
            &|stage| self.show_switch_notice(Some(&operation_id), SwitchNotice::Stage(stage)),
            &|identity, raw| {
                self.quota_state.as_ref().is_some_and(|state| {
                    crate::quota_net::QuotaNet::new(&*self.ports.http, &*self.ports.clock, state)
                        .verify_candidate(
                            &identity.email,
                            &identity.account_id,
                            raw,
                            &crate::login::CancelFlag::new(),
                        )
                        .bool_at("identity_verified")
                        == Some(true)
                })
            },
        );
        self.switching = false;
        drop(blur);
        self.set_switch_recovery(
            result
                .as_ref()
                .is_err_and(|failure| failure.recovery_needed),
        );
        let result_json = match result {
            Ok(outcome) => {
                if outcome.committed {
                    #[cfg(windows)]
                    self.note_relay_switch();
                    self.show_switch_notice(Some(&operation_id), SwitchNotice::Switched);
                    if request.task_continuation && self.switch_notice_sink.is_some() {
                        self.switch_notice_resume =
                            Some((operation_id.clone(), SwitchNotice::Switched));
                        self.update_switch_resume_notice();
                    }
                    if let Some(target) = outcome
                        .target
                        .as_deref()
                        .filter(|v| Some(*v) == self.settings.str_at("relay_pick"))
                    {
                        let _ = operations::update_state(&store, |state| {
                            if state.str_at("relay_pick") == Some(target) {
                                state.set("relay_pick", Json::Null)
                            }
                            Ok(())
                        });
                        self.settings.set("relay_pick", Json::Null);
                    }
                } else if outcome.already_current {
                    self.show_switch_notice(Some(&operation_id), SwitchNotice::AlreadyCurrent);
                } else {
                    self.show_switch_notice(
                        Some(&operation_id),
                        SwitchNotice::Failed("状态已变化，切换已取消"),
                    );
                }
                Self::switch_outcome_json(&outcome, &operation_id)
            }
            Err(failure) => {
                self.show_switch_notice(
                    Some(&operation_id),
                    SwitchNotice::Failed(switch_notice::failure_message(&failure)),
                );
                let mut value = Self::switch_failure_json(&failure);
                value.set("operation_id", Json::from(operation_id.clone()));
                value
            }
        };
        let committed = result_json.bool_at("committed") == Some(true)
            || result_json.bool_at("already_current") == Some(true);
        let result = Json::object([
            ("id", operation_id.as_str().into()),
            ("kind", "switch".into()),
            ("source", operation_source.into()),
            ("target", target.map_or(Json::Null, Json::from)),
            ("ok", committed.into()),
        ]);
        if let Some(message) = result_json.str_at("error") {
            self.extra.error = Some(Json::object([
                ("id", operation_id.as_str().into()),
                ("kind", "switch".into()),
                ("message", message.into()),
            ]));
        } else if self
            .extra
            .error
            .as_ref()
            .and_then(|error| error.str_at("kind"))
            == Some("switch")
        {
            self.extra.error = None;
        }
        self.extra.result = Some(result.clone());
        self.switch_result = Some(result);
        match self.complete_operation(&operation_id, start_revision, result_json.clone()) {
            Ok(value) => value,
            Err(_) => result_json,
        }
    }

    fn switch_failure_json(failure: &SwitchFailure) -> Json {
        let mut value = failure.to_json();
        value.set("error", switch_notice::failure_message(failure).into());
        value.set(
            "recovery_evidence_kept",
            Json::Bool(
                failure.recovery_file.is_some() || failure.workspace_recovery_file.is_some(),
            ),
        );
        value
    }

    fn update_switch_resume_notice(&mut self) {
        let (Some((id, previous)), Some(store)) = (&self.switch_notice_resume, &self.store) else {
            return;
        };
        let Ok(ledger) = nx_continuation::store::ContinuationStore::open(
            store.data_dir(),
            self.ports.clock.now_unix() as f64,
        ) else {
            return;
        };
        let Some(next) = switch_notice::continuation_notice(&ledger, id) else {
            return;
        };
        if next != *previous {
            self.show_switch_notice(Some(id), next);
            self.switch_notice_resume = Some((id.clone(), next));
        }
    }

    pub fn switch_method(&mut self, args: &[Json]) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::login_unavailable();
        };
        let Some(email) = args
            .first()
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
        else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不在清单中")),
            ]);
        };
        let accounts = store.read_accounts().unwrap_or_default();
        if !accounts
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(&email))
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号不在清单中")),
            ]);
        }
        let request = SwitchRequest::manual(&email);
        self.execute_switch_operation(request, "manual")
    }

    pub fn relay_method(&mut self, args: &[Json]) -> Json {
        let Some(store) = self.store.as_ref() else {
            return Self::login_unavailable();
        };
        if self.switching || self.login_flow.borrow().is_some() || self.desktop_login.is_some() {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号操作尚未完成，请稍后重试")),
                ("code", Json::from("account_operation_busy")),
            ]);
        }
        let explicit = match args.first() {
            None | Some(Json::Null) => None,
            Some(Json::Str(value)) if !value.is_empty() => Some(value.clone()),
            Some(_) => {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("下一棒已变化，请重新打开面板")),
                ])
            }
        };
        let recommended = self
            .relay_view(&self.public_accounts(), store.current_account().as_deref())
            .0;
        let target = recommended
            .as_str()
            .filter(|v| explicit.as_deref().is_none_or(|e| e == *v))
            .map(str::to_owned);
        let Some(target) = target else {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("下一棒已变化，请重新打开面板")),
            ]);
        };
        let accounts = store.read_accounts().unwrap_or_default();
        if !accounts
            .iter()
            .any(|saved| saved.eq_ignore_ascii_case(&target))
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("下一棒已变化，请重新打开面板")),
            ]);
        }
        let request = SwitchRequest::relay(&target);
        self.execute_switch_operation(request, "relay")
    }

    pub fn switch_automatic(
        &mut self,
        from: &str,
        target: &str,
        expected_auth_sha: &str,
        expected_target_sha: &str,
        quota_valid_until: i64,
        limit_source: bool,
    ) -> Json {
        let request = if limit_source {
            SwitchRequest::auto_limit(
                from,
                target,
                expected_auth_sha,
                expected_target_sha,
                quota_valid_until,
            )
        } else {
            SwitchRequest::auto(
                from,
                target,
                expected_auth_sha,
                expected_target_sha,
                quota_valid_until,
            )
        };
        self.execute_switch_operation(request, if limit_source { "auto-limit" } else { "auto" })
    }

    fn resume_unavailable() -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from("orca_unavailable")),
        ])
    }

    pub fn retry_resume_task_method(&mut self, args: &[Json]) -> Json {
        let revision = args.first().and_then(Json::as_str).unwrap_or("");
        let thread_id = args.get(1).and_then(Json::as_str).unwrap_or("");
        let confirm = matches!(args.get(2), Some(Json::Bool(true)));
        if self.switching
            || self.login_flow.borrow().is_some()
            || self.desktop_login.is_some()
            || self.recovery_needed
            || !self.resume_dispatch_options().enabled
        {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("账号操作尚未完成，请稍后重试")),
                ("code", Json::from("account_operation_busy")),
            ]);
        }
        match self
            .ports
            .orca
            .retry_resume_task(revision, thread_id, confirm)
        {
            Ok(value) => {
                if value.bool_at("ok") == Some(true) {
                    self.cancel_bot_poll();
                    self.bump_revision();
                }
                value
            }
            Err(_) => Self::resume_unavailable(),
        }
    }

    fn valid_resume_thread_id(value: &str) -> bool {
        let bytes = value.as_bytes();
        if bytes.len() != 36 {
            return false;
        }
        for (index, byte) in bytes.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if *byte != b'-' {
                    return false;
                }
            } else if !matches!(byte, b'0'..=b'9' | b'a'..=b'f') {
                return false;
            }
        }
        true
    }

    pub fn open_resume_task_method(&mut self, args: &[Json]) -> Json {
        let thread_id = args.first().and_then(Json::as_str).unwrap_or("");
        if !Self::valid_resume_thread_id(thread_id) {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("任务编号不合法")),
            ]);
        }
        if self.switching || self.login_flow.borrow().is_some() || self.desktop_login.is_some() {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("正在切换或接续，请稍后打开")),
            ]);
        }
        let details = match self.ports.orca.resume_details() {
            Ok(value) => value,
            Err(_) => return Self::resume_unavailable(),
        };
        let mut matched: Option<&Json> = None;
        let mut subagent_match: Option<&Json> = None;
        if let Some(groups) = details.as_array() {
            for group in groups {
                if let Some(items) = group.get("items").and_then(Json::as_array) {
                    for item in items {
                        if item.str_at("thread_id") == Some(thread_id) {
                            matched = Some(item);
                            break;
                        }
                        if item.bool_at("is_subagent") == Some(true)
                            && item.str_at("parent_thread_id") == Some(thread_id)
                            && item.str_at("route") != Some("orca")
                        {
                            subagent_match = Some(item);
                        }
                    }
                }
                if matched.is_some() {
                    break;
                }
            }
        }
        let matched = match matched.or(subagent_match) {
            Some(item) => item,
            None => {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("任务记录已过期")),
                ])
            }
        };
        if matched.str_at("route") == Some("orca") {
            return Json::object([
                ("ok", Json::Bool(false)),
                (
                    "error",
                    Json::from("这是 Orca 会话，请在 Orca 中打开原会话"),
                ),
            ]);
        }
        let mut open_id = thread_id.to_owned();
        if matched.bool_at("is_subagent") == Some(true) {
            let parent = matched.str_at("parent_thread_id").unwrap_or("");
            if !Self::valid_resume_thread_id(parent) {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("无法确认所属主任务，请在桌面端查看")),
                ]);
            }
            open_id = parent.to_owned();
        }
        match self.ports.process.open_desktop_task(&open_id) {
            Ok(true) => Json::object([("ok", Json::Bool(true))]),
            Ok(false) => Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("未定位到原任务，请在当前桌面端打开")),
            ]),
            Err(_) => Json::object([
                ("ok", Json::Bool(false)),
                (
                    "error",
                    Json::from("当前桌面窗口暂不可操作，请在桌面端打开原任务"),
                ),
            ]),
        }
    }

    pub fn mark_resume_seen_method(&mut self, args: &[Json]) -> Json {
        let session_id = args.first().and_then(Json::as_str).unwrap_or("");
        match self.ports.orca.mark_resume_seen(session_id) {
            Ok(value) => {
                self.bump_revision();
                value
            }
            Err(_) => Self::resume_unavailable(),
        }
    }

    pub fn clear_resume_history_method(&mut self) -> Json {
        match self.ports.orca.clear_resume_history() {
            Ok(value) => {
                self.bump_revision();
                value
            }
            Err(_) => Self::resume_unavailable(),
        }
    }

    fn relay_view(&self, accounts: &Json, current: Option<&str>) -> (Json, Json, Json, Json) {
        use nx_vault::quota::{automatic_targets, relay_candidates, AccountQuota};
        let rows = accounts.as_array().unwrap_or_default();
        let quotas: Vec<_> = rows.iter().filter_map(AccountQuota::from_json).collect();
        let excluded: Vec<_> = self
            .settings
            .get("auto_relay_excluded")
            .and_then(Json::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect();
        let now = self.ports.clock.now_unix() as f64;
        let picked = self.settings.str_at("relay_pick").filter(|e| {
            Some(*e) != current
                && quotas
                    .iter()
                    .any(|q| q.email == *e && q.relay_plan() != "free")
        });
        let order = relay_candidates(&quotas, current, &[], now, None);
        let recommended = picked.or_else(|| {
            order
                .iter()
                .map(|&i| &quotas[i].email)
                .find(|e| !excluded.contains(e))
                .map(String::as_str)
        });
        let automatic = current
            .filter(|e| !excluded.iter().any(|x| x == e))
            .and_then(|e| {
                automatic_targets(&quotas, Some(e), &excluded, picked, false, now, None)
                    .into_iter()
                    .next()
            });
        let updated = rows
            .iter()
            .filter_map(|v| v.number_at("fetched_at"))
            .filter(|&ts| ts > 0.0 && ts <= now + 60.0)
            .max_by(f64::total_cmp);
        (
            recommended.map_or(Json::Null, Json::from),
            automatic.map_or(Json::Null, Json::from),
            Json::Array(
                order
                    .iter()
                    .map(|&i| Json::from(&quotas[i].email))
                    .collect(),
            ),
            updated.map_or(Json::Null, Json::Float),
        )
    }

    fn public_accounts(&self) -> Json {
        let Some(store) = self.store.as_ref() else {
            let emails = self
                .unreadable_store
                .as_ref()
                .and_then(|store| store.read_accounts().ok())
                .unwrap_or_default();
            return Json::Array(
                emails
                    .into_iter()
                    .map(|email| {
                        Json::object([
                            ("email", email.into()),
                            ("ok", false.into()),
                            ("error_code", "credential_unreadable".into()),
                            ("windows", Json::Array(Vec::new())),
                        ])
                    })
                    .collect(),
            );
        };
        let emails = store.read_accounts().unwrap_or_default();
        let state = nx_vault::settings::read_state(&store.state_path()).ok();
        let meta = state
            .as_ref()
            .and_then(|value| value.get("account_meta"))
            .cloned()
            .unwrap_or(Json::Object(Vec::new()));
        let cached_rows: Vec<Json> = state
            .as_ref()
            .and_then(|value| value.get("cache"))
            .and_then(|cache| cache.get("accounts"))
            .and_then(Json::as_array)
            .map(<[Json]>::to_vec)
            .unwrap_or_default();
        let current = store.current_account();
        Json::Array(
            emails
                .iter()
                .map(|email| {
                    let source = operations::usage::cached_quota(
                        store,
                        &cached_rows,
                        self.quota_results.get(email),
                        email,
                        current.as_deref() == Some(email),
                    );
                    let mut row = Json::object([
                        ("email", Json::from(email)),
                        ("ok", Json::Bool(false)),
                        ("err", Json::from("等待首次查询")),
                        ("windows", Json::Array(Vec::new())),
                        ("plan", Json::from("unknown")),
                    ]);
                    if self.quota_pending(email) {
                        row.set("quota_pending", true.into());
                    }
                    if let Some(source) = source {
                        for key in [
                            "ok",
                            "err",
                            "error_code",
                            "plan",
                            "windows",
                            "credits",
                            "credit_info",
                            "credits_declared",
                            "allowed",
                            "limit_reached",
                            "reject_reason",
                            "banked_resets",
                            "bucket",
                            "other_buckets",
                            "fetched_at",
                            "attempted_at",
                            "quota_sent_at",
                            "paused",
                            "retry_at",
                            "identity_verified",
                            "identity_key",
                            "quota_credential",
                            "quota_retained",
                            "quota_failures",
                            "quota_legacy",
                        ] {
                            if let Some(value) = source.get(key) {
                                if matches!(
                                    value,
                                    Json::Null
                                        | Json::Bool(_)
                                        | Json::Int(_)
                                        | Json::Float(_)
                                        | Json::Str(_)
                                ) || matches!(key, "windows" | "banked_resets" | "credit_info")
                                {
                                    row.set(key, value.clone());
                                } else if key == "other_buckets" {
                                    if let Some(items) = value.as_array() {
                                        row.set(
                                            key,
                                            Json::Array(
                                                items
                                                    .iter()
                                                    .filter_map(|item| {
                                                        item.as_str().map(Json::from)
                                                    })
                                                    .collect(),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    let account_meta = meta.get(email).unwrap_or(&Json::Null);
                    if let Some(created_at) = store.account_created_at(email, account_meta) {
                        row.set("created_at", Json::Float(created_at));
                    }
                    row.set(
                        "membership_expiry",
                        store.membership_expiry(email, account_meta),
                    );
                    if let Some(date) = account_meta.str_at("subscription_date") {
                        row.set("manual_subscription_date", date.into());
                    }
                    for key in ["alias", "subscription_date"] {
                        if let Some(value) = account_meta.get(key) {
                            if value.as_str().is_some_and(|text| !text.is_empty()) {
                                row.set(key, value.clone());
                            }
                        }
                    }
                    if current
                        .as_deref()
                        .is_some_and(|value| value.eq_ignore_ascii_case(email))
                    {
                        row.set("current", Json::Bool(true));
                    }
                    row
                })
                .collect(),
        )
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
        for record in self.operations.values_mut() {
            if record.state == OperationState::Active && record.start_revision != self.revision {
                record.token.cancel();
                record.state = OperationState::Cancelled;
            }
        }
    }

    /// Accept an asynchronous action. The returned envelope is only an
    /// acknowledgement; it is never the final operation result.
    pub fn begin_operation(&mut self, kind: &str, source: Option<&str>) -> Json {
        self.prune_operations();
        self.bump_revision();
        let operation_id = nx_vault::random_hex(16);
        let record = OperationRecord {
            kind: kind.to_owned(),
            token: CancelToken::new(operation_id.clone()),
            source: source.map(str::to_owned),
            start_revision: self.revision,
            started_at_ms: self.ports.clock.monotonic_ms(),
            state: OperationState::Active,
        };
        self.operations.insert(operation_id.clone(), record);
        self.operation_order.push(operation_id.clone());
        self.last_operation_id = Some(operation_id.clone());
        self.prune_operations();
        let source_value = source.map(Json::from).unwrap_or(Json::Null);
        Json::object([
            ("ok", Json::Bool(true)),
            ("accepted", Json::Bool(true)),
            ("operation_id", Json::from(operation_id)),
            ("source", source_value),
        ])
    }

    fn prune_operations(&mut self) {
        self.expire_operations();
        while self.operation_order.len() > MAX_TRACKED_OPERATIONS {
            let Some(oldest) = self.operation_order.first().cloned() else {
                break;
            };
            if let Some(record) = self.operations.get(&oldest) {
                if record.state == OperationState::Active {
                    record.token.cancel();
                }
            }
            self.operation_order.remove(0);
            self.operations.remove(&oldest);
        }
    }

    /// Number of operation records retained for duplicate detection and
    /// cancellation outcomes. Always bounded by `MAX_TRACKED_OPERATIONS`.
    pub fn tracked_operations(&self) -> usize {
        self.operations.len()
    }

    /// Expire active and finished operation records older than the TTL.
    /// Active tokens are cancelled before their records are evicted.
    pub fn expire_operations(&mut self) -> usize {
        let now = self.ports.clock.monotonic_ms();
        let mut expired = Vec::new();
        for (operation_id, record) in &mut self.operations {
            if now.saturating_sub(record.started_at_ms) >= OPERATION_TTL_MS {
                if record.state == OperationState::Active {
                    record.token.cancel();
                    record.state = OperationState::Cancelled;
                }
                expired.push(operation_id.clone());
            }
        }
        for operation_id in &expired {
            self.operations.remove(operation_id);
        }
        if !expired.is_empty() {
            self.operation_order
                .retain(|operation_id| self.operations.contains_key(operation_id));
        }
        expired.len()
    }

    pub fn operation_token(&self, operation_id: &str) -> Option<CancelToken> {
        self.operations
            .get(operation_id)
            .map(|record| record.token.clone())
    }

    pub fn operation_kind(&self, operation_id: &str) -> Option<&str> {
        self.operations
            .get(operation_id)
            .map(|record| record.kind.as_str())
    }

    pub fn operation_source(&self, operation_id: &str) -> Option<&str> {
        self.operations
            .get(operation_id)
            .and_then(|record| record.source.as_deref())
    }

    pub fn is_operation_cancelled(&self, operation_id: &str) -> Option<bool> {
        self.operations
            .get(operation_id)
            .map(|record| record.token.is_cancelled())
    }

    /// Cancel one operation. Repeated cancellation is an explicit idempotent
    /// outcome rather than a second state change.
    pub fn cancel_operation(&mut self, operation_id: &str) -> CancelOutcome {
        self.expire_operations();
        let outcome = match self.operations.get_mut(operation_id) {
            None => return CancelOutcome::NotFound,
            Some(record) => match record.state {
                OperationState::Cancelled => CancelOutcome::AlreadyCancelled,
                OperationState::Completed => CancelOutcome::AlreadyFinished,
                OperationState::Active => {
                    record.token.cancel();
                    record.state = OperationState::Cancelled;
                    CancelOutcome::Cancelled
                }
            },
        };
        if outcome == CancelOutcome::Cancelled {
            self.bump_revision();
            self.prune_operations();
        }
        outcome
    }

    /// Apply the final result of an asynchronous operation. Results are
    /// accepted only for the matching id, at its exact start revision, while
    /// the token is uncancelled and the operation has not finished.
    pub fn complete_operation(
        &mut self,
        operation_id: &str,
        revision: u64,
        result: Json,
    ) -> Result<Json, StaleResult> {
        self.expire_operations();
        let current_revision = self.revision;
        let outcome = {
            let Some(record) = self.operations.get_mut(operation_id) else {
                return Err(StaleResult::UnknownOperation);
            };
            match record.state {
                OperationState::Cancelled => Err(StaleResult::Cancelled),
                OperationState::Completed => Err(StaleResult::AlreadyCompleted),
                OperationState::Active => {
                    if record.token.is_cancelled() {
                        record.state = OperationState::Cancelled;
                        Err(StaleResult::Cancelled)
                    } else if revision != current_revision || revision != record.start_revision {
                        record.token.cancel();
                        record.state = OperationState::Cancelled;
                        Err(StaleResult::StaleRevision {
                            expected: current_revision,
                            got: revision,
                        })
                    } else {
                        record.state = OperationState::Completed;
                        Ok(())
                    }
                }
            }
        };
        match outcome {
            Ok(()) => {
                self.bump_revision();
                self.prune_operations();
                Ok(result)
            }
            Err(error) => {
                self.prune_operations();
                Err(error)
            }
        }
    }
}

fn error_result(error: &str) -> Json {
    Json::object([("ok", Json::Bool(false)), ("error", Json::from(error))])
}

fn login_flow_json(flow: &LoginFlow) -> Json {
    Json::object([
        ("id", Json::from(flow.id())),
        ("mode", Json::from("isolated")),
        ("kind", Json::from(flow.kind().as_str())),
        ("email", flow.target_email().map_or(Json::Null, Json::from)),
        (
            "phase",
            Json::from(if flow.is_downloading() {
                "downloading"
            } else if flow.is_retrying() {
                "retry"
            } else {
                "waiting"
            }),
        ),
    ])
}

fn monitor_status(state: &str, failures: i64, retry: Option<i64>) -> Json {
    Json::object([
        ("state", state.into()),
        ("failures", failures.into()),
        ("retry_at", retry.map_or(Json::Null, Json::Int)),
    ])
}

fn terminal_relay_notice(reason: Option<&str>) -> Json {
    let notice = match reason {
        Some("owned_by_orca_native") => "Orca 正在管理此派工，ChatGPTnx 已避让",
        Some("external_managed") => "外部工具正在管理此任务，ChatGPTnx 已避让",
        Some("orca_dispatch_unknown") => "Orca 派工归属待确认，已暂停接续",
        _ => return Json::Object(Vec::new()),
    };
    Json::object([("notice", notice.into())])
}

fn download_result(id: &str, kind: LoginKind, email: Option<&str>, mut result: Json) -> Json {
    if result.str_at("error_code") == Some("codex_download_cancelled") {
        result.set("cancelled", true.into());
    }
    result.set("id", id.into());
    result.set("kind", kind.as_str().into());
    result.set("email", email.map_or(Json::Null, Json::from));
    if !result.contains_key("failure_category") {
        let category = if result.str_at("error_code") == Some("codex_download") {
            "worker"
        } else {
            "login"
        };
        result.set("failure_category", category.into());
    }
    result
}

fn backup_picker_cancelled() -> Json {
    Json::object([("ok", true.into()), ("cancelled", true.into())])
}

fn desktop_login_json(login: &DesktopLogin) -> Json {
    Json::object([
        ("id", Json::from(login.id.clone())),
        ("mode", Json::from("desktop")),
        ("kind", Json::from(login.kind.as_str())),
        (
            "email",
            login
                .target_email
                .as_ref()
                .map_or(Json::Null, |value| Json::from(value.clone())),
        ),
        (
            "target",
            login
                .target_email
                .as_ref()
                .map_or(Json::Null, |value| Json::from(value.clone())),
        ),
        (
            "previous",
            login
                .previous
                .as_ref()
                .map_or(Json::Null, |value| Json::from(value.clone())),
        ),
        (
            "phase",
            Json::from(match login.phase {
                DesktopLoginPhase::Parking => "parking",
                DesktopLoginPhase::Login => "login",
            }),
        ),
    ])
}

fn field<'a>(entries: &'a [(String, Json)], name: &str) -> Option<&'a Json> {
    entries
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn scalar_copy(value: &Json) -> Option<Json> {
    match value {
        Json::Null | Json::Bool(_) | Json::Int(_) | Json::Float(_) | Json::Str(_) => {
            Some(value.clone())
        }
        _ => None,
    }
}

fn push_scalar(out: &mut Vec<(String, Json)>, entries: &[(String, Json)], name: &str) {
    if let Some(value) = field(entries, name).and_then(scalar_copy) {
        out.push((name.to_owned(), value));
    }
}

fn push_scalar_fields(out: &mut Vec<(String, Json)>, entries: &[(String, Json)], names: &[&str]) {
    for name in names {
        push_scalar(out, entries, name);
    }
}

fn project_array(value: &Json, project: fn(&Json) -> Option<Json>) -> Json {
    Json::Array(
        value
            .as_array()
            .map(|items| items.iter().filter_map(project).collect())
            .unwrap_or_default(),
    )
}

const USAGE_PLATFORMS: &[&str] = &[
    "codex",
    "antigravity",
    "dsh",
    "claude",
    "zcode",
    "opencode",
    "copilot",
    "gemini",
];
const USAGE_SUMMARY_SCALARS: &[&str] = &[
    "tokens",
    "reasoning",
    "input",
    "cached",
    "output",
    "undated",
    "cache_rate",
];
const USAGE_ROW_SCALARS: &[&str] = &[
    "id",
    "name",
    "label",
    "platform",
    "active",
    "archived",
    "included",
    "device_total",
    "grant_only",
    "cumulative_only",
    "route",
    "wallet_status",
    "wallet_at",
    "updated_at",
    "stale",
    "lifetime_tokens",
    "period_tokens",
];
const RESUME_GROUP_SCALARS: &[&str] = &[
    "id",
    "origin",
    "target",
    "intended_target",
    "verified_account",
    "scheduled_at",
    "updated_at",
    "phase",
    "total",
    "done",
    "failed",
    "blocked",
    "delegated",
    "waiting",
    "seen",
];
const RESUME_ITEM_SCALARS: &[&str] = &[
    "continuation_state",
    "thread_id",
    "route",
    "revision",
    "state",
    "reason",
    "note",
    "title",
    "is_subagent",
    "parent_thread_id",
    "open_target",
    "retry_action",
    "can_ack",
    "intended_target",
    "verified_account",
    "account_unverified",
    "start_unverified",
];

fn is_identity_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn project_usage_report(value: &Json) -> Json {
    let Some(entries) = value.as_object() else {
        return empty_agent_usage_report();
    };
    let mut out = Vec::new();
    if let Some(available) = field(entries, "available").and_then(Json::as_object) {
        let mut projected = Vec::new();
        for platform in USAGE_PLATFORMS {
            if let Some(value) = field(available, platform).and_then(Json::as_bool) {
                projected.push(((*platform).to_owned(), Json::Bool(value)));
            }
        }
        out.push(("available".to_owned(), Json::Object(projected)));
    }
    if let Some(rows) = field(entries, "rows") {
        out.push(("rows".to_owned(), project_array(rows, project_usage_row)));
    }
    if let Some(stats) = field(entries, "stats") {
        if let Some(projected) = project_usage_stats(stats) {
            out.push(("stats".to_owned(), projected));
        }
    }
    if let Some(costs) = field(entries, "costs") {
        out.push(("costs".to_owned(), project_costs(costs)));
    }
    if let Some(pending) = field(entries, "pending").and_then(Json::as_bool) {
        out.push(("pending".to_owned(), Json::Bool(pending)));
    }
    push_scalar(&mut out, entries, "total_tokens");
    if let Some(daily) = field(entries, "daily") {
        out.push(("daily".to_owned(), project_daily(daily)));
    }
    if let Some(period) = field(entries, "period").and_then(project_period) {
        out.push(("period".to_owned(), period));
    }
    if let Some(device) = field(entries, "device_usage").and_then(project_usage_row) {
        out.push(("device_usage".to_owned(), device));
    }
    Json::Object(out)
}

fn append_usage_summary_fields(out: &mut Vec<(String, Json)>, entries: &[(String, Json)]) {
    push_scalar_fields(out, entries, USAGE_SUMMARY_SCALARS);
    for (name, projector) in [
        ("models", project_models as fn(&Json) -> Json),
        ("daily", project_daily),
        ("costs", project_costs),
    ] {
        if let Some(value) = field(entries, name) {
            out.push((name.to_owned(), projector(value)));
        }
    }
    if let Some(period) = field(entries, "period").and_then(project_period) {
        out.push(("period".to_owned(), period));
    }
}

fn project_usage_summary(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    append_usage_summary_fields(&mut out, entries);
    Some(Json::Object(out))
}

fn project_usage_row(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(&mut out, entries, USAGE_ROW_SCALARS);
    append_usage_summary_fields(&mut out, entries);
    if let Some(quota) = field(entries, "quota").and_then(project_quota) {
        out.push(("quota".to_owned(), quota));
    }
    if let Some(cumulative) = field(entries, "cumulative").and_then(project_usage_summary) {
        out.push(("cumulative".to_owned(), cumulative));
    }
    if let Some(balances) = field(entries, "balances") {
        out.push(("balances".to_owned(), project_balances(balances)));
    }
    if let Some(wallets) = field(entries, "wallets") {
        out.push(("wallets".to_owned(), project_wallets(wallets)));
    }
    Some(Json::Object(out))
}

fn project_usage_stats(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    for platform in USAGE_PLATFORMS {
        if let Some(summary) = field(entries, platform).and_then(project_usage_summary) {
            out.push(((*platform).to_owned(), summary));
        }
    }
    if let Some(accounts) = field(entries, "codex_accounts").and_then(Json::as_object) {
        let mut projected = Vec::new();
        for (key, value) in accounts {
            if is_identity_key(key) {
                if let Some(summary) = project_usage_summary(value) {
                    projected.push((key.clone(), summary));
                }
            }
        }
        out.push(("codex_accounts".to_owned(), Json::Object(projected)));
    }
    if let Some(models) = field(entries, "models") {
        out.push(("models".to_owned(), project_models(models)));
    }
    Some(Json::Object(out))
}

fn project_quota(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    if let Some(groups) = field(entries, "groups").and_then(Json::as_array) {
        let projected = groups
            .iter()
            .filter_map(|group| {
                let group = group.as_object()?;
                let mut out = Vec::new();
                push_scalar(&mut out, group, "name");
                if let Some(buckets) = field(group, "buckets").and_then(Json::as_array) {
                    let buckets = buckets
                        .iter()
                        .filter_map(|bucket| {
                            let bucket = bucket.as_object()?;
                            let mut out = Vec::new();
                            push_scalar_fields(
                                &mut out,
                                bucket,
                                &["window", "remaining_fraction", "reset_time"],
                            );
                            Some(Json::Object(out))
                        })
                        .collect();
                    out.push(("buckets".to_owned(), Json::Array(buckets)));
                }
                Some(Json::Object(out))
            })
            .collect();
        out.push(("groups".to_owned(), Json::Array(projected)));
    }
    push_scalar_fields(&mut out, entries, &["updated_at", "stale"]);
    if matches!(value.str_at("source"), Some("agy" | "orca")) {
        push_scalar(&mut out, entries, "source");
    }
    Some(Json::Object(out))
}

fn project_costs(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(
                    &mut out,
                    entries,
                    &[
                        "currency",
                        "price_version",
                        "millionth_amount",
                        "millionth_min",
                        "amount",
                        "amount_min",
                        "amount_max",
                        "pricing_status",
                    ],
                );
                if let Some(models) = field(entries, "unpriced_models").and_then(Json::as_array) {
                    out.push((
                        "unpriced_models".to_owned(),
                        Json::Array(
                            models
                                .iter()
                                .filter_map(|model| model.as_str().map(Json::from))
                                .collect(),
                        ),
                    ));
                }
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_models(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["name", "tokens"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_daily(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["date", "tokens", "complete"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_period(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(
        &mut out,
        entries,
        &["start", "end", "span_days", "recorded_tokens", "days"],
    );
    Some(Json::Object(out))
}

fn project_balances(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, &["currency", "amount"]);
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_wallets(value: &Json) -> Json {
    let Some(items) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        items
            .iter()
            .filter_map(|item| {
                let entries = item.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(
                    &mut out,
                    entries,
                    &["kind", "currency", "amount", "status", "updated_at"],
                );
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn project_resume_item(value: &Json) -> Option<Json> {
    let entries = value.as_object()?;
    let mut out = Vec::new();
    push_scalar_fields(&mut out, entries, RESUME_ITEM_SCALARS);
    Some(Json::Object(out))
}

fn project_resume_details(value: &Json) -> Json {
    let Some(groups) = value.as_array() else {
        return Json::Array(Vec::new());
    };
    Json::Array(
        groups
            .iter()
            .filter_map(|group| {
                let entries = group.as_object()?;
                let mut out = Vec::new();
                push_scalar_fields(&mut out, entries, RESUME_GROUP_SCALARS);
                let items = field(entries, "items")
                    .and_then(Json::as_array)
                    .map(|items| items.iter().filter_map(project_resume_item).collect())
                    .unwrap_or_default();
                out.push(("items".to_owned(), Json::Array(items)));
                Some(Json::Object(out))
            })
            .collect(),
    )
}

fn error_result_with_method(error: &str, method: &str) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("error", Json::from(error)),
        ("method", Json::from(method)),
    ])
}

#[cfg(test)]
mod login_flow_tests {
    use super::*;
    use crate::ports::{FakeClock, FakeHttp, FakeProcess, HttpResponse, PortError};

    #[test]
    fn startup_surfaces_missing_and_unreadable_snapshots_for_a_nonempty_roster() {
        let root =
            std::env::temp_dir().join(format!("nx-startup-snapshots-{}", nx_vault::random_hex(8)));
        let codex = root.join("codex");
        let program = root.join("program");
        let store = Store::new(&program, &codex).unwrap();
        std::fs::create_dir_all(&program).unwrap();
        let email = "account@example.invalid";
        let accounts = [email.to_owned()];
        nx_vault::accounts::write_accounts(store.order_path(), &accounts).unwrap();
        assert!(!store.snapshots_dir().exists());
        assert!(!store.data_dir().exists());

        let service = Service::open(&program, &codex, Ports::headless()).unwrap();
        assert_eq!(
            service.get_data(false).str_at("snapshot_notice"),
            Some("missing")
        );
        drop(service);

        let snapshot = store.snapshot_path(email).unwrap();
        let unreadable = br#"{"unexpected":"fixture"} not a credential"#;
        std::fs::write(&snapshot, unreadable).unwrap();
        let mut service = Service::open(&program, &codex, Ports::headless()).unwrap();
        let data = service.get_data(false);
        assert_eq!(data.str_at("snapshot_notice"), Some("unreadable"));
        assert_eq!(
            data.get("accounts").and_then(Json::as_array).unwrap().len(),
            1
        );
        assert_eq!(
            service.operation("refresh", &[]).str_at("error_code"),
            Some("credential_unreadable")
        );
        assert_eq!(std::fs::read(&snapshot).unwrap(), unreadable);

        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelling_desktop_login_restores_an_original_account_outside_the_roster() {
        let root =
            std::env::temp_dir().join(format!("nx-desktop-cancel-{}", nx_vault::random_hex(8)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let auth = |email: &str| {
            let claims = nx_vault::base64::encode_url_nopad(
                format!(r#"{{"sub":"{email}","email":"{email}"}}"#).as_bytes(),
            );
            format!(
                r#"{{"tokens":{{"account_id":"{email}","access_token":"fixture","id_token":"e30.{claims}.fixture"}}}}"#
            )
        };
        let original = auth("original@example.invalid");
        store.write_live_raw(original.as_bytes()).unwrap();
        assert!(store.current_account().is_none());
        let ports = Ports {
            clock: Box::new(FakeClock::new(1000)),
            process: Box::new(FakeProcess::new(false)),
            ..Ports::headless()
        };
        let mut service = Service::with_ports(ports).with_store(store.clone());
        let started = service.start_desktop_login(&store, LoginKind::Add, None);
        assert_eq!(started.bool_at("accepted"), Some(true), "{started:?}");
        store
            .write_live_raw(auth("pending@example.invalid").as_bytes())
            .unwrap();
        let cancelled = service.cancel_desktop_login(LoginKind::Add);
        assert_eq!(cancelled.bool_at("ok"), Some(true), "{cancelled:?}");
        assert_eq!(store.read_live_raw().unwrap(), original.as_bytes());
        assert!(!service.blur_leases.holds(BlurReason::Login));
        drop(service);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_login_lease_survives_hidden_validation_retry_until_commit() {
        let root =
            std::env::temp_dir().join(format!("nx-desktop-login-{}", nx_vault::random_hex(8)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let email = "pending@example.invalid";
        let auth = format!(r#"{{"tokens":{{"account_id":"ws","access_token":"fixture","id_token":"e30.{}.fixture"}}}}"#,
            nx_vault::base64::encode_url_nopad(format!(r#"{{"sub":"user","email":"{email}","https://api.openai.com/auth":{{"chatgpt_account_id":"ws"}}}}"#).as_bytes()));
        let clock = FakeClock::new(1000);
        let http = FakeHttp::new();
        http.push_error(PortError::Timeout);
        let ports = Ports {
            clock: Box::new(clock.clone()),
            process: Box::new(FakeProcess::new(false)),
            http: Box::new(http.clone()),
            ..Ports::headless()
        };
        let mut service = Service::with_ports(ports).with_store(store.clone());
        let started = service.start_desktop_login(&store, LoginKind::Add, Some(email.into()));
        assert_eq!(started.bool_at("accepted"), Some(true), "{started:?}");
        assert!(service.blur_leases.holds(BlurReason::Login));
        service.set_panel_focus_visible(false);
        store.write_live_raw(auth.as_bytes()).unwrap();
        assert!(service.poll_bot_resume());
        clock.set_monotonic(300);
        assert!(service.poll_bot_resume());
        assert!(http.requests().is_empty());
        clock.set_monotonic(1000);
        assert!(service.poll_bot_resume());
        assert_eq!(
            service
                .get_data(false)
                .get_path(&["login_progress", "status"])
                .and_then(Json::as_str),
            Some("retry")
        );
        assert!(service.blur_leases.holds(BlurReason::Login));
        http.push_response(HttpResponse {
            status: 200, headers: vec![],
            body: format!(r#"{{"email":"{email}","account_id":"ws","plan_type":"plus","rate_limit":{{"allowed":true,"primary_window":{{"used_percent":1,"limit_window_seconds":18000,"reset_at":18000}}}}}}"#).into_bytes(),
        });
        let completed = service.add_finish();
        assert!(completed.contains_key("quota_ok"), "{completed:?}");
        assert!(!service.blur_leases.holds(BlurReason::Login));
        assert!(store.read_accounts().unwrap().contains(&email.to_owned()));
        drop(service);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod private_connection_tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};

    #[test]
    fn rechecking_and_clearing_private_settings_keeps_remote_paused() {
        let mut service = Service::new();
        service.mobile_private = Some(Json::object([("id", Json::from("test-private"))]));
        let status = service.remote_connection(&[Json::from("recheck")]);
        assert_eq!(status.bool_at("enabled"), Some(false));
        assert_eq!(
            status.get("routes").unwrap().str_at("tailscale"),
            Some("unavailable")
        );

        let saved = service.remote_connection(&[Json::from("configure-private"), Json::Null]);
        assert_eq!(saved.str_at("error"), Some(""));
        assert_eq!(saved.bool_at("enabled"), Some(false));
        assert_eq!(saved.get("private"), Some(&Json::Null));
        assert!(service.mobile_listeners.is_empty());
    }

    #[test]
    fn editing_private_cidr_reuses_the_port_and_unavailable_port_keeps_the_listener() {
        let available = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(address) = available.local_addr().unwrap() else {
            unreachable!()
        };
        let SocketAddr::V4(other) = occupied.local_addr().unwrap() else {
            unreachable!()
        };
        drop(available);
        let bind = |address: SocketAddrV4, network, prefix| PrivateBinding {
            address,
            network,
            prefix,
            origin: format!("http://{address}"),
        };
        let mut listeners = Vec::new();
        assert!(
            bind(address, Ipv4Addr::LOCALHOST, 32)
                .install(&mut listeners)
                .unwrap()
        );
        assert!(
            !bind(address, Ipv4Addr::LOCALHOST, 32)
                .install(&mut listeners)
                .unwrap()
        );
        assert!(
            bind(address, Ipv4Addr::new(127, 0, 0, 0), 24)
                .install(&mut listeners)
                .unwrap()
        );
        assert!(
            bind(other, Ipv4Addr::LOCALHOST, 32)
                .install(&mut listeners)
                .is_err()
        );
        assert_eq!(listeners.len(), 1);
        assert_eq!(listeners[0].address, address.into());
        assert_eq!(listeners[0].network.unwrap().2.count_ones(), 24);
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use crate::{
        remote_input::{Event, Held, InputController},
        remote_media_channel::{CapturePipeline, MediaBackend, MediaChannels},
    };
    use std::{
        io,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        time::{Duration, Instant},
    };

    struct NoCapture;
    impl MediaBackend for NoCapture {
        fn windows(&self) -> io::Result<Vec<nx_win::WindowEntry>> {
            Ok(vec![nx_win::WindowEntry {
                id: nx_win::WindowId {
                    hwnd: 1,
                    pid: 2,
                    created_filetime: 3,
                },
                title: "exit fixture".into(),
            }])
        }
        fn open(&self, _: nx_win::WindowId) -> io::Result<Box<dyn CapturePipeline>> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    struct Release {
        attempts: Arc<AtomicUsize>,
        fail: usize,
        entered: Option<mpsc::Sender<()>>,
        resume: Option<mpsc::Receiver<()>>,
        released: Option<mpsc::Sender<Held>>,
    }
    impl InputController for Release {
        fn execute(&mut self, _: nx_win::WindowId, _: &Event) -> io::Result<()> {
            Ok(())
        }
        fn release(&mut self, held: Held) -> io::Result<()> {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            if let Some(entered) = self.entered.take() {
                entered.send(()).unwrap();
                self.resume
                    .take()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
            }
            if attempt < self.fail {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                if let Some(released) = &self.released {
                    released.send(held).unwrap();
                }
                Ok(())
            }
        }
    }

    type TestChannels = (
        crate::remote_media_channel::Connection,
        crate::remote_media_channel::Connection,
        crate::remote_media_channel::DeliveryPermit,
    );

    fn service(
        controller: Release,
        held: &[Held],
    ) -> (Service, MediaChannels, Option<TestChannels>) {
        let mut service = Service::new();
        let media = MediaChannels::with_gates(
            NoCapture,
            controller,
            service.pauses.remote_input.clone(),
            || true,
        );
        let channels = (!held.is_empty()).then(|| media.test_hold(held));
        let mut mobile = crate::mobile_http::Mobile::new([1; 32]);
        mobile.set_media(media.clone());
        service.mobile = Some(mobile);
        (service, media, channels)
    }

    #[test]
    fn normal_exit_retries_transient_release_and_is_idempotent() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let (mut service, media, _channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: 2,
                entered: None,
                resume: None,
                released: None,
            },
            &[Held::Key(17)],
        );
        assert!(service.quit().unwrap().bool_at("ok").unwrap());
        assert!(media.admission_stopped());
        assert!(service.quit().unwrap().bool_at("ok").unwrap());
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn normal_exit_reports_incomplete_cleanup_at_deadline() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let (mut service, media, _channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: usize::MAX,
                entered: None,
                resume: None,
                released: None,
            },
            &[Held::Mouse(0)],
        );
        let started = Instant::now();
        assert!(!service.shutdown_with_budget(Duration::from_millis(100)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(media.admission_stopped());
        assert!(!service.quit().unwrap().bool_at("ok").unwrap());
        assert!(attempts.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn normal_exit_waits_for_inflight_release_without_repeating_it() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let (entered, releasing) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (mut service, media, _channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: 0,
                entered: Some(entered),
                resume: Some(wait),
                released: None,
            },
            &[Held::Mouse(1)],
        );
        std::thread::scope(|scope| {
            scope.spawn(|| media.revoke());
            releasing.recv_timeout(Duration::from_secs(1)).unwrap();
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(1);
                while !media.admission_stopped() && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                assert!(media.admission_stopped());
                resume.send(()).unwrap();
            });
            assert!(service.shutdown());
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn normal_exit_without_held_inputs_uses_no_release_calls() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let (mut service, _, _channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: usize::MAX,
                entered: None,
                resume: None,
                released: None,
            },
            &[],
        );
        assert!(service.shutdown());
        assert!(service.shutdown());
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn normal_exit_releases_key_and_button_while_final_writer_is_blocked() {
        let (released, release_events) = mpsc::channel();
        let attempts = Arc::new(AtomicUsize::new(0));
        let (mut service, media, channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: 0,
                entered: None,
                resume: None,
                released: Some(released),
            },
            &[Held::Key(17), Held::Mouse(0)],
        );
        let (_control, _frames, permit) = channels.unwrap();
        let queued = permit.clone();
        let (entered, writing) = mpsc::sync_channel(0);
        let (finish, wait) = mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                permit.write_fenced(|commit| {
                    entered.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(3)).unwrap();
                    commit.submit(|| Ok(()))
                })
            });
            writing.recv_timeout(Duration::from_secs(1)).unwrap();
            let cleaned = service.shutdown();
            let releases: Vec<_> = release_events.try_iter().collect();
            let paused = media.admission_stopped();
            finish.send(()).unwrap();
            assert_eq!(
                writer.join().unwrap().unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            assert!(cleaned && paused);
            assert_eq!(releases, [Held::Key(17), Held::Mouse(0)]);
            assert!(queued
                .write(|| panic!("queued media wrote after quit"))
                .is_err());
            assert!(service.shutdown());
            assert_eq!(attempts.load(Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn normal_exit_reports_timeout_when_native_release_itself_is_stalled() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let (entered, releasing) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (mut service, _, _channels) = service(
            Release {
                attempts: attempts.clone(),
                fail: 0,
                entered: Some(entered),
                resume: Some(wait),
                released: None,
            },
            &[Held::Key(17)],
        );
        assert!(!service.shutdown_with_budget(Duration::from_millis(100)));
        releasing.recv_timeout(Duration::from_secs(1)).unwrap();
        let again = service.quit().unwrap();
        assert_eq!(
            again.str_at("error"),
            Some("remote_input_cleanup_incomplete")
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        resume.send(()).unwrap();
    }

    struct ReenterOnQuit {
        pauses: PauseHandle,
        saw_paused: Arc<AtomicUsize>,
        fail: bool,
    }

    impl crate::ports::UiPort for ReenterOnQuit {
        fn resize_panel(&self, _: &str) -> Result<(), crate::ports::PortError> {
            Ok(())
        }
        fn native_appearance(&self, _: &str, _: &str) -> Result<(), crate::ports::PortError> {
            Ok(())
        }
        fn set_panel_focus_guard(
            &self,
            _: bool,
            _: bool,
            _: i64,
            _: bool,
        ) -> Result<(), crate::ports::PortError> {
            Ok(())
        }
        fn hide(&self, _: &str) -> Result<(), crate::ports::PortError> {
            Ok(())
        }
        fn quit(&self) -> Result<(), crate::ports::PortError> {
            self.saw_paused.store(
                usize::from(self.pauses.remote_input_paused()),
                Ordering::SeqCst,
            );
            if self.fail {
                return Err(crate::ports::PortError::Unavailable);
            }
            Ok(())
        }
    }

    #[test]
    fn normal_exit_closes_admission_before_ui_callback_and_restores_after_veto() {
        for fail in [true, false] {
            let mut service = Service::new();
            let observed = Arc::new(AtomicUsize::new(0));
            service.ports.ui = Box::new(ReenterOnQuit {
                pauses: service.pause_handle(),
                saw_paused: observed.clone(),
                fail,
            });
            assert_eq!(
                service.dispatch("quit", &[]).unwrap().bool_at("ok"),
                Some(!fail)
            );
            assert_eq!(observed.load(Ordering::SeqCst), 1);
            assert_eq!(service.remote_input_paused(), !fail);
        }
    }
}
