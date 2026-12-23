//! Windows lifecycle for the native desktop shell.
//!
//! This module owns the pieces that must run before accounts or remote
//! control are touched: CLI and environment resolution, `.chatgptnx-location`
//! marker resolution, the single-instance mutex, duplicate-launch actions and
//! the `--once` diagnostic path. Every operating-system effect sits behind a
//! small injectable port so offline tests never touch the real HKCU hive,
//! desktop session or single-instance mutex.

use crate::assets::PRODUCT_VERSION;
use nx_vault::json::Json;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SINGLE_INSTANCE_NAME: &str = "ChatGPTnx_SingleInstance";
pub const ERROR_ALREADY_EXISTS: u32 = 183;
pub const RETRY_INTERVAL_MS: u64 = 50;
pub const MAX_LOCK_WAIT_MS: u64 = 5_000;
pub const LOCATION_MARKER: &str = ".chatgptnx-location";
pub const UNINSTALL_REQUEST: &str = "uninstall-request.json";
pub const APP_USER_MODEL_ID: &str = "nx.chatgptnx.app";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOptions {
    pub once: bool,
    pub uninstall: bool,
    pub maintenance_helper: Option<(bool, PathBuf)>,
    pub plan_digest: Option<String>,
    pub home: Option<PathBuf>,
    pub selfcheck_report: Option<PathBuf>,
    pub locate_task: Option<String>,
    pub acceptance_relay: Option<String>,
    pub update_ack: Option<PathBuf>,
    pub update_token: Option<String>,
    pub launcher_executable: Option<PathBuf>,
    pub launcher_pid: Option<u32>,
    pub runtime_check_report: Option<PathBuf>,
    pub location_setup: bool,
    pub location_root: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
    pub bridge_check: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupMode {
    Once,
    Uninstall,
    LocationSetup,
    UpdateAck { ack: PathBuf, token: String },
    RuntimeCheck { report: PathBuf },
    AcceptanceRelay { thread: String },
    LocateTask { target: String },
    Desktop { show: bool },
}

impl StartupMode {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Uninstall => "uninstall",
            Self::LocationSetup => "location_setup",
            Self::UpdateAck { .. } => "update_ack",
            Self::RuntimeCheck { .. } => "runtime_check",
            Self::AcceptanceRelay { .. } => "acceptance_relay",
            Self::LocateTask { .. } => "locate_task",
            Self::Desktop { .. } => "desktop",
        }
    }

    /// Setup and uninstall windows never start remote control.
    pub fn starts_remote_control(&self) -> bool {
        matches!(self, Self::Desktop { .. } | Self::UpdateAck { .. })
    }
}

fn take_value(
    args: &[String],
    index: &mut usize,
    flag: &str,
    inline: Option<&str>,
) -> Result<String, CliError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(CliError(format!("{flag} requires a non-empty value")));
        }
        return Ok(value.to_owned());
    }
    let Some(value) = args.get(*index + 1) else {
        return Err(CliError(format!("{flag} requires a value")));
    };
    if value.starts_with("--") {
        return Err(CliError(format!("{flag} requires a value")));
    }
    *index += 1;
    Ok(value.clone())
}

fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(CliError(format!("{flag} does not take a value")));
    }
    Ok(())
}

/// Parse the desktop CLI exactly as the existing launcher/core contract does.
pub fn parse_cli(args: &[String]) -> Result<CliOptions, CliError> {
    let mut options = CliOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        let raw = args[index].as_str();
        let (flag, inline) = match raw.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (raw, None),
        };
        match flag {
            "--once" => {
                reject_inline(flag, inline)?;
                options.once = true;
            }
            "--uninstall" => {
                reject_inline(flag, inline)?;
                options.uninstall = true;
            }
            "--apply-update" | "--uninstall-helper" => {
                if options.maintenance_helper.is_some() {
                    return Err(CliError("multiple maintenance modes".into()));
                }
                let batch = take_value(args, &mut index, flag, inline)?;
                options.maintenance_helper = Some((flag == "--apply-update", PathBuf::from(batch)));
            }
            "--plan-digest" => {
                options.plan_digest = Some(take_value(args, &mut index, flag, inline)?);
            }
            "--home" => {
                options.home = Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--selfcheck-report" => {
                options.selfcheck_report =
                    Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--locate-task" => {
                options.locate_task = Some(take_value(args, &mut index, flag, inline)?);
            }
            "--acceptance-relay" => {
                options.acceptance_relay = Some(take_value(args, &mut index, flag, inline)?);
            }
            "--update-ack" => {
                options.update_ack =
                    Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--update-token" => {
                options.update_token = Some(take_value(args, &mut index, flag, inline)?);
            }
            "--launcher-executable" => {
                options.launcher_executable =
                    Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--launcher-pid" => {
                let text = take_value(args, &mut index, flag, inline)?;
                let pid = text
                    .parse::<u32>()
                    .map_err(|_| CliError(format!("invalid --launcher-pid: {text}")))?;
                options.launcher_pid = Some(pid);
            }
            "--runtime-check-report" => {
                options.runtime_check_report =
                    Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--location-setup" => {
                reject_inline(flag, inline)?;
                options.location_setup = true;
            }
            "--location-root" => {
                options.location_root =
                    Some(PathBuf::from(take_value(args, &mut index, flag, inline)?));
            }
            "--help" | "-h" => {
                reject_inline(flag, inline)?;
                options.help = true;
            }
            "--version" => {
                reject_inline(flag, inline)?;
                options.version = true;
            }
            "--bridge-check" => {
                reject_inline(flag, inline)?;
                options.bridge_check = true;
            }
            other => return Err(CliError(format!("unexpected argument: {other}"))),
        }
        index += 1;
    }
    if let Some(helper) = options.maintenance_helper.clone() {
        let digest = options.plan_digest.clone();
        if options
            != (CliOptions {
                maintenance_helper: Some(helper),
                plan_digest: digest.clone(),
                ..CliOptions::default()
            })
            || !digest
                .as_deref()
                .is_some_and(|digest| crate::updater::valid_hex(digest, 64))
        {
            return Err(CliError("invalid maintenance helper arguments".into()));
        }
        return Ok(options);
    }
    if options.plan_digest.is_some() {
        return Err(CliError(
            "plan digest requires maintenance helper mode".into(),
        ));
    }
    if options.update_ack.is_some() != options.update_token.is_some() {
        return Err(CliError(
            "update startup parameters must be paired".to_owned(),
        ));
    }
    if options.location_setup
        && (options.location_root.is_none()
            || options.home.is_none()
            || options.once
            || options.acceptance_relay.is_some()
            || options.locate_task.is_some()
            || options.runtime_check_report.is_some())
    {
        return Err(CliError(
            "location setup requires only --home and --location-root".to_owned(),
        ));
    }
    if options.acceptance_relay.is_some()
        && (options.home.is_none()
            || options.selfcheck_report.is_none()
            || options.once
            || options.locate_task.is_some())
    {
        return Err(CliError(
            "relay acceptance requires --home and --selfcheck-report, without other actions"
                .to_owned(),
        ));
    }
    if options.locate_task.is_some()
        && (options.home.is_none() || options.selfcheck_report.is_none())
    {
        return Err(CliError(
            "location check requires --home and --selfcheck-report; no message selfcheck"
                .to_owned(),
        ));
    }
    Ok(options)
}

impl CliOptions {
    /// Modes that own their data root and bypass the outer location check.
    pub fn is_internal_mode(&self) -> bool {
        self.update_ack.is_some()
            || self.runtime_check_report.is_some()
            || self.acceptance_relay.is_some()
            || self.locate_task.is_some()
    }

    pub fn mode(&self, show: bool) -> StartupMode {
        if let Some(target) = &self.locate_task {
            return StartupMode::LocateTask {
                target: target.clone(),
            };
        }
        if let Some(report) = &self.runtime_check_report {
            return StartupMode::RuntimeCheck {
                report: report.clone(),
            };
        }
        if let Some(thread) = &self.acceptance_relay {
            return StartupMode::AcceptanceRelay {
                thread: thread.clone(),
            };
        }
        if self.once {
            return StartupMode::Once;
        }
        if self.uninstall {
            return StartupMode::Uninstall;
        }
        if self.location_setup {
            return StartupMode::LocationSetup;
        }
        if let Some(ack) = &self.update_ack {
            return StartupMode::UpdateAck {
                ack: ack.clone(),
                token: self.update_token.clone().unwrap_or_default(),
            };
        }
        StartupMode::Desktop { show }
    }
}

/// First lifecycle decision for a startup after CLI/env resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRoute {
    /// The location marker points at another installed executable; follow it
    /// before taking the single-instance lock for the original folder.
    Redirect { executable: PathBuf },
    /// First-run setup is required and this launch is not the setup command.
    SetupRequired { broken: bool, mode: StartupMode },
    /// Normal startup with the resolved mode.
    Launch { mode: StartupMode },
}

/// Route a parsed launch through the resolved location decision. This is the
/// single entry point used by `main` so an empty argument list follows the
/// same lifecycle as any other desktop launch.
pub fn startup_route(
    options: &CliOptions,
    location: &LocationResolution,
    show: bool,
) -> StartupRoute {
    if let LocationDecision::Redirect { executable } = &location.decision {
        return StartupRoute::Redirect {
            executable: executable.clone(),
        };
    }
    if location.setup_required() && !options.location_setup {
        return StartupRoute::SetupRequired {
            broken: location.broken,
            mode: StartupMode::LocationSetup,
        };
    }
    StartupRoute::Launch {
        mode: options.mode(show),
    }
}

/// Arguments for launching a resolved redirect target. The original `--home`
/// is replaced with the redirect executable's folder so the target never
/// resolves back through the marker that pointed at it. This also prevents a
/// false self-reference when `--once` is forwarded.
pub fn redirect_launch_args(args: &[String], executable: &Path) -> Result<Vec<String>, CliError> {
    let root = executable
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut rewritten = Vec::with_capacity(args.len() + 2);
    let mut index = 0usize;
    while index < args.len() {
        let raw = args[index].as_str();
        let is_home = raw == "--home" || raw.starts_with("--home=");
        if is_home {
            if raw == "--home" && index + 1 < args.len() {
                index += 1;
            }
            index += 1;
            continue;
        }
        rewritten.push(raw.to_owned());
        index += 1;
    }
    rewritten.push("--home".to_owned());
    rewritten.push(root.to_string_lossy().into_owned());
    parse_cli(&rewritten)?;
    Ok(rewritten)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub chatgptnx_home: Option<PathBuf>,
    pub chatgptnx_show: bool,
    pub exe_dir: PathBuf,
}

impl Environment {
    pub fn from_process() -> Self {
        let chatgptnx_home = std::env::var_os("CHATGPTNX_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let chatgptnx_show =
            std::env::var_os("CHATGPTNX_SHOW").is_some_and(|value: OsString| !value.is_empty());
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            chatgptnx_home,
            chatgptnx_show,
            exe_dir,
        }
    }
}

/// Data root priority: explicit `--home`, then `CHATGPTNX_HOME`, then the
/// directory containing the running executable.
pub fn resolve_root(options: &CliOptions, env: &Environment) -> PathBuf {
    options
        .home
        .clone()
        .or_else(|| {
            env.chatgptnx_home
                .clone()
                .filter(|path| !path.as_os_str().is_empty())
        })
        .unwrap_or_else(|| env.exe_dir.clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub volume: u64,
    pub index: u64,
}

/// File-identity lookup used to detect redirect aliases (8.3 names, SUBST
/// drives, junctions) without trusting path spelling alone.
pub trait FileIdentitySource {
    fn file_id(&self, path: &Path) -> Option<FileId>;
}

pub struct SystemFileIdentity;

impl FileIdentitySource for SystemFileIdentity {
    fn file_id(&self, path: &Path) -> Option<FileId> {
        system_file_id(path)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

fn paths_equal(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    let first = normalize_lexical(first);
    let second = normalize_lexical(second);
    #[cfg(windows)]
    {
        first
            .to_string_lossy()
            .eq_ignore_ascii_case(&second.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        first == second
    }
}

pub(crate) fn same_folder(first: &Path, second: &Path, identity: &dyn FileIdentitySource) -> bool {
    if paths_equal(first, second) {
        return true;
    }
    if let (Some(left), Some(right)) = (identity.file_id(first), identity.file_id(second)) {
        if left == right {
            return true;
        }
    }
    match (fs::canonicalize(first), fs::canonicalize(second)) {
        (Ok(left), Ok(right)) => paths_equal(&left, &right),
        _ => false,
    }
}

fn same_file(first: &Path, second: &Path, identity: &dyn FileIdentitySource) -> bool {
    if paths_equal(first, second) {
        return true;
    }
    if let (Some(left), Some(right)) = (identity.file_id(first), identity.file_id(second)) {
        if left == right {
            return true;
        }
    }
    match (fs::canonicalize(first), fs::canonicalize(second)) {
        (Ok(left), Ok(right)) => paths_equal(&left, &right),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationIssue {
    Missing,
    Unreadable,
    Invalid,
    SelfRedirect,
    MissingTarget,
    Loop,
}

impl LocationIssue {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Unreadable => "unreadable",
            Self::Invalid => "invalid",
            Self::SelfRedirect => "self_redirect",
            Self::MissingTarget => "missing_target",
            Self::Loop => "redirect_loop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationDecision {
    Run { root: PathBuf },
    Redirect { executable: PathBuf },
    SetupRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationResolution {
    pub root: PathBuf,
    pub exists: bool,
    pub broken: bool,
    pub issue: Option<LocationIssue>,
    pub redirect: Option<PathBuf>,
    pub initialized: bool,
    pub bypassed: bool,
    pub decision: LocationDecision,
}

impl LocationResolution {
    pub fn setup_required(&self) -> bool {
        matches!(self.decision, LocationDecision::SetupRequired)
    }
}

fn is_initialized(root: &Path) -> bool {
    root.join("_data").is_dir() || root.join("accounts.txt").is_file()
}

fn marker_exists(root: &Path) -> bool {
    fs::symlink_metadata(root.join(LOCATION_MARKER)).is_ok()
}

fn read_marker(root: &Path) -> Result<Option<Json>, LocationIssue> {
    let marker = root.join(LOCATION_MARKER);
    let raw = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(LocationIssue::Unreadable),
    };
    let document = Json::parse(&raw).map_err(|_| LocationIssue::Invalid)?;
    if document.as_object().is_none() {
        return Err(LocationIssue::Invalid);
    }
    Ok(Some(document))
}

fn invalid_result(
    root: &Path,
    issue: LocationIssue,
    exists: bool,
    initialized: bool,
) -> LocationResolution {
    LocationResolution {
        root: root.to_path_buf(),
        exists,
        broken: true,
        issue: Some(issue),
        redirect: None,
        initialized,
        bypassed: false,
        decision: LocationDecision::SetupRequired,
    }
}

/// Resolve `.chatgptnx-location` at `root`.
///
/// A plain marker (no `moved_to`) confirms the folder. A `moved_to` value must
/// be a non-empty absolute path naming a folder that contains `ChatGPTnx.exe`;
/// self references are rejected by path spelling, folder identity and
/// executable file identity. Chained redirects are followed only to detect
/// cycles, which are never trusted.
pub fn evaluate_location(
    root: &Path,
    current_exe: Option<&Path>,
    identity: &dyn FileIdentitySource,
) -> LocationResolution {
    let original_root = root.to_path_buf();
    let initialized = marker_exists(&original_root) || is_initialized(&original_root);
    let mut current_root = original_root.clone();
    let mut visited_paths: Vec<PathBuf> = Vec::new();
    let mut visited_ids: Vec<FileId> = Vec::new();
    let mut redirect_executable: Option<PathBuf> = None;
    let mut hops = 0usize;

    loop {
        if hops >= 16 {
            return invalid_result(&original_root, LocationIssue::Loop, true, initialized);
        }
        // Cycle detection uses both path normalization and directory identity.
        if visited_paths
            .iter()
            .any(|visited| same_folder(visited, &current_root, identity))
        {
            return invalid_result(&original_root, LocationIssue::Loop, true, initialized);
        }
        if let Some(current_id) = identity.file_id(&current_root) {
            if visited_ids.contains(&current_id) {
                return invalid_result(&original_root, LocationIssue::Loop, true, initialized);
            }
            visited_ids.push(current_id);
        }
        visited_paths.push(current_root.clone());

        let document = match read_marker(&current_root) {
            Ok(Some(document)) => document,
            Ok(None) => {
                if let Some(executable) = redirect_executable {
                    return LocationResolution {
                        root: original_root,
                        exists: true,
                        broken: false,
                        issue: None,
                        redirect: Some(executable.clone()),
                        initialized,
                        bypassed: false,
                        decision: LocationDecision::Redirect { executable },
                    };
                }
                let decision = if initialized {
                    LocationDecision::Run {
                        root: original_root.clone(),
                    }
                } else {
                    LocationDecision::SetupRequired
                };
                return LocationResolution {
                    root: original_root.clone(),
                    exists: false,
                    broken: false,
                    issue: if initialized {
                        None
                    } else {
                        Some(LocationIssue::Missing)
                    },
                    redirect: None,
                    initialized,
                    bypassed: false,
                    decision,
                };
            }
            Err(issue) => return invalid_result(&original_root, issue, true, initialized),
        };

        let Some(moved_to) = document.get("moved_to") else {
            // Plain install marker.
            if let Some(executable) = redirect_executable {
                return LocationResolution {
                    root: original_root,
                    exists: true,
                    broken: false,
                    issue: None,
                    redirect: Some(executable.clone()),
                    initialized,
                    bypassed: false,
                    decision: LocationDecision::Redirect { executable },
                };
            }
            return LocationResolution {
                root: original_root.clone(),
                exists: true,
                broken: false,
                issue: None,
                redirect: None,
                initialized,
                bypassed: false,
                decision: LocationDecision::Run {
                    root: original_root,
                },
            };
        };

        let Some(target_text) = moved_to.as_str() else {
            return invalid_result(&original_root, LocationIssue::Invalid, true, initialized);
        };
        if target_text.is_empty() || target_text.contains('\0') {
            return invalid_result(&original_root, LocationIssue::Invalid, true, initialized);
        }
        let target_root = PathBuf::from(target_text);
        if !target_root.is_absolute() {
            return invalid_result(&original_root, LocationIssue::Invalid, true, initialized);
        }
        if same_folder(&target_root, &current_root, identity) {
            return invalid_result(
                &original_root,
                LocationIssue::SelfRedirect,
                true,
                initialized,
            );
        }
        let target_exe = target_root.join("ChatGPTnx.exe");
        if !target_exe.is_file() {
            return invalid_result(
                &original_root,
                LocationIssue::MissingTarget,
                true,
                initialized,
            );
        }
        let comparison_exe = current_exe.map(Path::to_path_buf).or_else(|| {
            let candidate = original_root.join("ChatGPTnx.exe");
            candidate.is_file().then_some(candidate)
        });
        if let Some(comparison) = comparison_exe.as_deref() {
            if same_file(&target_exe, comparison, identity) {
                return invalid_result(
                    &original_root,
                    LocationIssue::SelfRedirect,
                    true,
                    initialized,
                );
            }
        }
        redirect_executable = Some(target_exe);
        current_root = target_root;
        hops += 1;
    }
}

/// Startup location resolution. Internal modes own their data root and bypass
/// the outer location gate; `--once` and `--home` do not.
pub fn resolve_startup_location(
    options: &CliOptions,
    root: &Path,
    current_exe: Option<&Path>,
    identity: &dyn FileIdentitySource,
) -> LocationResolution {
    if options.is_internal_mode() {
        let exists = marker_exists(root);
        return LocationResolution {
            root: root.to_path_buf(),
            exists,
            broken: false,
            issue: None,
            redirect: None,
            initialized: exists || is_initialized(root),
            bypassed: true,
            decision: LocationDecision::Run {
                root: root.to_path_buf(),
            },
        };
    }
    evaluate_location(root, current_exe, identity)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnceStatus {
    pub account_count: usize,
    pub current_account_detected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnceOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub busy: bool,
    pub setup_required: bool,
    pub status: Option<OnceStatus>,
    pub redirect: Option<PathBuf>,
}

pub fn format_once_status(status: &OnceStatus) -> String {
    Json::object([
        ("version", Json::from(PRODUCT_VERSION)),
        (
            "account_count",
            Json::Int(i64::try_from(status.account_count).unwrap_or(i64::MAX)),
        ),
        (
            "current_account_detected",
            Json::Bool(status.current_account_detected),
        ),
    ])
    .to_compact()
    .unwrap_or_else(|_| {
        "{\"version\":\"\",\"account_count\":0,\"current_account_detected\":false}".to_owned()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockAttempt<H> {
    Acquired(H),
    AlreadyExists,
}

pub trait SingleInstancePort {
    type Handle;
    /// Create the named mutex after clearing last error. An already-existing
    /// mutex closes the duplicate handle before returning `AlreadyExists`.
    fn try_create(&mut self) -> Result<LockAttempt<Self::Handle>, u32>;
    fn release(&mut self, handle: Self::Handle);
}

pub trait RetryClock {
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
}

#[derive(Debug)]
pub struct SystemRetryClock {
    start: Instant,
}

impl Default for SystemRetryClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl RetryClock for SystemRetryClock {
    fn now_ms(&mut self) -> u64 {
        self.start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquireOutcome<H> {
    Acquired {
        handle: H,
        attempts: u32,
        waited_ms: u64,
    },
    Busy {
        attempts: u32,
        waited_ms: u64,
    },
}

pub fn acquire_single_instance_wait<P, C>(
    port: &mut P,
    clock: &mut C,
    wait_ms: u64,
) -> Result<AcquireOutcome<P::Handle>, u32>
where
    P: SingleInstancePort,
    C: RetryClock,
{
    let start = clock.now_ms();
    let deadline = start.saturating_add(wait_ms);
    let mut attempts = 0u32;
    loop {
        attempts = attempts.saturating_add(1);
        match port.try_create()? {
            LockAttempt::Acquired(handle) => {
                return Ok(AcquireOutcome::Acquired {
                    handle,
                    attempts,
                    waited_ms: clock.now_ms().saturating_sub(start),
                });
            }
            LockAttempt::AlreadyExists => {
                let now = clock.now_ms();
                if now >= deadline {
                    return Ok(AcquireOutcome::Busy {
                        attempts,
                        waited_ms: now.saturating_sub(start),
                    });
                }
                clock.sleep_ms(RETRY_INTERVAL_MS);
            }
        }
    }
}

/// Acquire the single-instance mutex. `--once` never waits; a normal launch
/// retries every 50 ms for up to 5 s while a previous instance exits.
pub fn acquire_single_instance<P, C>(
    port: &mut P,
    clock: &mut C,
    options: &CliOptions,
) -> Result<AcquireOutcome<P::Handle>, u32>
where
    P: SingleInstancePort,
    C: RetryClock,
{
    acquire_single_instance_wait(port, clock, if options.once { 0 } else { MAX_LOCK_WAIT_MS })
}

/// Run `--once`: setup-required folders fail on stderr with exit 1; otherwise
/// acquire the mutex without waiting and print only the three-field status.
pub fn run_once<P, C, F>(
    options: &CliOptions,
    env: &Environment,
    current_exe: Option<&Path>,
    identity: &dyn FileIdentitySource,
    port: &mut P,
    clock: &mut C,
    status: F,
) -> OnceOutcome
where
    P: SingleInstancePort,
    C: RetryClock,
    F: FnOnce() -> OnceStatus,
{
    let root = resolve_root(options, env);
    let location = resolve_startup_location(options, &root, current_exe, identity);
    if location.setup_required() {
        let message = if location.broken {
            "ChatGPTnx 的位置设置不完整，请重新打开程序完成设置。"
        } else {
            "请先完成首次设置：重新打开 ChatGPTnx 并选择程序文件夹。"
        };
        return OnceOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("{message}\n"),
            busy: false,
            setup_required: true,
            status: None,
            redirect: None,
        };
    }
    if let LocationDecision::Redirect { executable } = &location.decision {
        return OnceOutcome {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            busy: false,
            setup_required: false,
            status: None,
            redirect: Some(executable.clone()),
        };
    }
    match acquire_single_instance(port, clock, options) {
        Ok(AcquireOutcome::Busy { .. }) => OnceOutcome {
            exit_code: 0,
            stdout: String::new(),
            stderr: "ChatGPTnx 已在运行；请通过托盘打开。\n".to_owned(),
            busy: true,
            setup_required: false,
            status: None,
            redirect: None,
        },
        Ok(AcquireOutcome::Acquired { handle, .. }) => {
            let status = status();
            let output = format_once_status(&status);
            port.release(handle);
            OnceOutcome {
                exit_code: 0,
                stdout: format!("{output}\n"),
                stderr: String::new(),
                busy: false,
                setup_required: false,
                status: Some(status),
                redirect: None,
            }
        }
        Err(code) => OnceOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("ChatGPTnx 无法创建单实例锁（错误 {code}）。\n"),
            busy: false,
            setup_required: false,
            status: None,
            redirect: None,
        },
    }
}

pub trait TraySignalPort {
    /// Ask a running instance to open its tray panel.
    fn signal_tray_open(&mut self) -> bool;
}

/// Atomically write `_data/uninstall-request.json` as `{}`. Missing `_data`
/// means there is no live installation to ask; no directory is created.
pub fn write_uninstall_request(root: &Path) -> Result<bool, String> {
    let data_dir = root.join("_data");
    if !data_dir.is_dir() {
        return Ok(false);
    }
    let target = data_dir.join(UNINSTALL_REQUEST);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = data_dir.join(format!(
        ".{UNINSTALL_REQUEST}.{}.{stamp}.tmp",
        std::process::id()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(b"{}")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &target)?;
        Ok(())
    })();
    match result {
        Ok(()) => Ok(true),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error.to_string())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateAction {
    OpenTray,
    WriteUninstallRequest,
    OnceAlreadyRunning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuplicateOutcome {
    pub action: DuplicateAction,
    pub tray_signaled: bool,
    pub uninstall_written: bool,
}

/// Handle a launch that lost the single-instance race. Uninstall writes the
/// request file; normal duplicate launches ask the tray to open; `--once`
/// stays silent and exits.
pub fn handle_duplicate_launch(
    root: &Path,
    options: &CliOptions,
    tray: &mut dyn TraySignalPort,
) -> Result<DuplicateOutcome, String> {
    if options.uninstall {
        let written = write_uninstall_request(root)?;
        Ok(DuplicateOutcome {
            action: DuplicateAction::WriteUninstallRequest,
            tray_signaled: false,
            uninstall_written: written,
        })
    } else if options.once {
        Ok(DuplicateOutcome {
            action: DuplicateAction::OnceAlreadyRunning,
            tray_signaled: false,
            uninstall_written: false,
        })
    } else {
        let signaled = tray.signal_tray_open();
        Ok(DuplicateOutcome {
            action: DuplicateAction::OpenTray,
            tray_signaled: signaled,
            uninstall_written: false,
        })
    }
}

/// Set the explicit AppUserModelID used by the tray/taskbar identity.
pub fn set_app_user_model_id() -> bool {
    #[cfg(windows)]
    {
        let wide = win32::wide_null(APP_USER_MODEL_ID);
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
        unsafe { win32::SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) == 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
pub struct Win32MutexHandle(*mut std::ffi::c_void);

/// Real named-mutex port. `CreateMutexW` leaves a stale last error on success,
/// so last error is always cleared first; `ERROR_ALREADY_EXISTS` closes the
/// duplicate handle before returning `AlreadyExists`.
#[cfg(windows)]
pub struct Win32SingleInstance {
    name: String,
}

#[cfg(windows)]
impl Win32SingleInstance {
    pub fn new() -> Self {
        Self {
            name: SINGLE_INSTANCE_NAME.to_owned(),
        }
    }
}

#[cfg(windows)]
impl Default for Win32SingleInstance {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl SingleInstancePort for Win32SingleInstance {
    type Handle = Win32MutexHandle;

    fn try_create(&mut self) -> Result<LockAttempt<Self::Handle>, u32> {
        let wide = win32::wide_null(&self.name);
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string; null
        // attributes and non-owned initial state are allowed by CreateMutexW.
        unsafe {
            win32::SetLastError(0);
            let handle = win32::CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            let error = win32::GetLastError();
            if handle.is_null() {
                return Err(if error == 0 { 1 } else { error });
            }
            if error == ERROR_ALREADY_EXISTS {
                // Close the duplicate handle immediately so retry does not leak.
                let _ = win32::CloseHandle(handle);
                return Ok(LockAttempt::AlreadyExists);
            }
            Ok(LockAttempt::Acquired(Win32MutexHandle(handle)))
        }
    }

    fn release(&mut self, handle: Self::Handle) {
        // SAFETY: `handle.0` was returned by CreateMutexW and is owned by this
        // port; closing it once is the documented release path.
        unsafe {
            let _ = win32::CloseHandle(handle.0);
        }
    }
}

fn system_file_id(path: &Path) -> Option<FileId> {
    #[cfg(windows)]
    {
        win32::file_id(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

#[cfg(windows)]
mod win32 {
    use super::FileId;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateMutexW(
            attributes: *const c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
        pub fn SetLastError(error: u32);
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: u32,
            information: *mut c_void,
            size: u32,
        ) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        pub fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
    }

    pub fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn file_id(path: &Path) -> Option<FileId> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_SHARE_READ_WRITE_DELETE: u32 = 0x0000_0007;
        const OPEN_EXISTING: u32 = 3;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_ID_INFO_CLASS: u32 = 18;
        // SAFETY: `wide` is NUL-terminated; null security attributes and
        // template are valid for an attribute-only open of a file or folder.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ_WRITE_DELETE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == usize::MAX as *mut c_void {
            return None;
        }
        let mut info = FileIdInfo {
            volume_serial_number: 0,
            file_id: [0u8; 16],
        };
        let size = u32::try_from(std::mem::size_of::<FileIdInfo>()).ok()?;
        // SAFETY: `handle` is open and `info` is a valid writable FILE_ID_INFO
        // buffer of `size` bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FILE_ID_INFO_CLASS,
                (&mut info as *mut FileIdInfo).cast::<c_void>(),
                size,
            )
        };
        // SAFETY: `handle` came from CreateFileW and is closed exactly once.
        unsafe {
            let _ = CloseHandle(handle);
        }
        if ok == 0 {
            return None;
        }
        let mut first = [0u8; 8];
        first.copy_from_slice(&info.file_id[..8]);
        Some(FileId {
            volume: info.volume_serial_number,
            index: u64::from_le_bytes(first),
        })
    }
}
