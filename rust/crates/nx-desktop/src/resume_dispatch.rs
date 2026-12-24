//! Continuation commit boundary and Orca CLI probe/dispatch.
//!
//! External CLI and Orca SQLite reads happen outside persistence locks. The
//! continuation store is touched only in short transactions that re-check the
//! row revision and claim. Unknown admission outcomes only record the original
//! request id: a second send is never created.

use crate::continuation_exec as exec;
use crate::orca_read::{OrcaRead, OrcaReadError, SubmissionBinding};
use crate::ports::Clock;
use nx_continuation::machine::{Admission, Attempt, Cut, Host, State, Target, TurnCondition};
use nx_continuation::model::{delegated_changes, note, stamp_json, Ownership};
use nx_continuation::ownership::classify_ownership;
use nx_continuation::policy::ContinuationError;
use nx_continuation::store::{block_duplicate_claim, AppendMode, ContinuationStore};
use nx_continuation::switch::dispatch_fence_guard_with_evidence;
use nx_vault::json::Json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const CLI_TIMEOUT_MS: u64 = 8_000;
pub const STRIPPED_CLI_ENV: [&str; 2] = ["ORCA_ENVIRONMENT", "ORCA_PAIRING_CODE"];
const ORCA_START_TIMEOUT: i64 = 5 * 3600;

fn orca_start_expired(attempt: &Attempt, now: i64) -> bool {
    attempt.action().cut.target.host == Host::Orca
        && attempt.state() == State::AwaitingStart
        && now >= attempt.dispatched_at().saturating_add(ORCA_START_TIMEOUT)
}

pub(crate) fn expire_orca_awaiting_starts(folder: &Path, now: i64) -> Result<(), ResumeError> {
    let store_error =
        |error: std::io::Error| ResumeError::new("continuation_store", error.to_string());
    if !folder
        .join("continuation.json")
        .try_exists()
        .map_err(store_error)?
    {
        return Ok(());
    }
    let mut store = ContinuationStore::open(folder, now as f64).map_err(machine_error)?;
    if store.blocked {
        return Ok(());
    }
    let expired = store
        .attempts()
        .filter(|a| orca_start_expired(a, now))
        .cloned()
        .collect::<Vec<_>>();
    for attempt in expired {
        exec::change(&mut store, &attempt, now, Attempt::reconcile).map_err(machine_error)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeError {
    pub code: String,
    pub message: String,
}

impl ResumeError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ResumeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ResumeError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrcaCliCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(OsString, OsString)>,
    pub timeout_ms: u64,
    pub use_shell: bool,
}

/// Build the literal argv/environment plan for one Orca CLI invocation.
pub fn plan_cli_command(
    program: &Path,
    args: &[&str],
    timeout_ms: u64,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> OrcaCliCommand {
    let mut env = Vec::new();
    for (key, value) in inherited {
        let name = key.to_string_lossy();
        if STRIPPED_CLI_ENV
            .iter()
            .any(|stripped| stripped.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        env.push((key, value));
    }
    let mut full_args: Vec<String> = args.iter().map(|value| (*value).to_owned()).collect();
    if !full_args.iter().any(|value| value == "--json") {
        full_args.push("--json".to_owned());
    }
    OrcaCliCommand {
        program: program.to_path_buf(),
        args: full_args,
        env,
        timeout_ms,
        use_shell: false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliFailureKind {
    NotSubmitted,
    Timeout,
    Unavailable,
    Failed,
    AmbiguousAdmission,
}

#[derive(Debug, Clone)]
pub struct CliFailure {
    pub kind: CliFailureKind,
    pub message: String,
    pub reply: Json,
    pub timed_out: bool,
    pub request_id: Option<String>,
}

impl CliFailure {
    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: CliFailureKind::Unavailable,
            message: message.into(),
            reply: Json::Object(Vec::new()),
            timed_out: false,
            request_id: None,
        }
    }

    fn from_reply(reply: Json, timed_out: bool, send: bool) -> Self {
        let error = reply.get("error");
        let code = error.and_then(|value| value.str_at("code"));
        let data = error.and_then(|value| value.get("data"));
        let reason = data.and_then(|value| value.str_at("reason"));
        let request_id = if send {
            extract_request_id(&reply)
        } else {
            None
        };
        let ambiguous = timed_out
            || matches!(
                code,
                Some("operation_unknown" | "timeout" | "connection_lost")
            )
            || reason == Some("operation_unknown");
        if send && ambiguous && request_id.is_some() {
            return Self {
                kind: CliFailureKind::AmbiguousAdmission,
                message: "Orca send outcome unknown".to_owned(),
                reply,
                timed_out,
                request_id,
            };
        }
        Self {
            kind: if timed_out {
                CliFailureKind::Timeout
            } else {
                CliFailureKind::Failed
            },
            message: if timed_out {
                "Orca CLI timed out".to_owned()
            } else {
                "Orca response".to_owned()
            },
            reply,
            timed_out,
            request_id,
        }
    }
}

fn extract_request_id(reply: &Json) -> Option<String> {
    let value = reply
        .get("error")?
        .get("data")?
        .get("orchestrationRequestId")?
        .as_str()?;
    let mut bytes = value.bytes();
    let first = bytes.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    {
        return None;
    }
    if value.len() > 128 {
        return None;
    }
    Some(value.to_owned())
}

fn exact_ledger_claim(ledger_path: &Path, row: &Json) -> Result<Option<String>, String> {
    ContinuationStore::exact_ledger_claim(ledger_path, row).map_err(|error| error.to_string())
}

pub trait OrcaCliRunner {
    fn run(&self, args: &[&str]) -> Result<Json, CliFailure>;
}

/// Installed Orca CLI runner: literal argv, no shell, 8 second timeout and
/// without the inherited Orca environment/pairing variables.
pub struct NativeOrcaCli {
    pub program: PathBuf,
    pub timeout_ms: u64,
}

impl NativeOrcaCli {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout_ms: CLI_TIMEOUT_MS,
        }
    }

    pub fn plan(&self, args: &[&str]) -> OrcaCliCommand {
        plan_cli_command(&self.program, args, self.timeout_ms, std::env::vars_os())
    }
}

impl OrcaCliRunner for NativeOrcaCli {
    fn run(&self, args: &[&str]) -> Result<Json, CliFailure> {
        let plan = self.plan(args);
        let (output, timed_out, cleanup_note) = run_planned_command(&plan)?;
        if timed_out {
            let reply = Json::parse_bytes(&output).unwrap_or_else(|_| Json::Object(Vec::new()));
            let send = args.first() == Some(&"agent") && args.get(1) == Some(&"send");
            let mut failure = CliFailure::from_reply(reply, true, send);
            if let Some(note) = cleanup_note {
                failure.message = format!("{}: {note}", failure.message);
            }
            return Err(failure);
        }
        let reply = Json::parse_bytes(&output)
            .map_err(|_| CliFailure::unavailable("Orca 账号接口暂不可用"))?;
        Ok(reply)
    }
}

/// Reuse bounded process containment for installed local tools with literal arguments.
/// No CLI discovery, account management, or implicit JSON flags.
pub(crate) fn run_local_tool(program: &Path, args: &[&str], timeout_ms: u64) -> Option<Vec<u8>> {
    if !program.is_absolute() || !program.is_file() {
        return None;
    }
    let plan = OrcaCliCommand {
        program: program.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: std::env::vars_os()
            .filter(|(k, _)| {
                !k.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("ORCA_")
            })
            .collect(),
        timeout_ms,
        use_shell: false,
    };
    let (output, timeout, _) = run_planned_command(&plan).ok()?;
    (!timeout && output.len() <= 262144).then_some(output)
}

fn base_cli_command(plan: &OrcaCliCommand) -> Command {
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in &plan.env {
        command.env(key, value);
    }
    command
}

#[cfg(windows)]
fn run_planned_command(
    plan: &OrcaCliCommand,
) -> Result<(Vec<u8>, bool, Option<&'static str>), CliFailure> {
    win_cli::run(plan)
}

#[cfg(not(windows))]
fn run_planned_command(
    plan: &OrcaCliCommand,
) -> Result<(Vec<u8>, bool, Option<&'static str>), CliFailure> {
    let mut command = base_cli_command(plan);
    command.stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| CliFailure::unavailable("Orca 账号接口暂不可用"))?;
    let stdout = child.stdout.take();
    let (out_tx, out_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let _stdout_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buffer = Vec::new();
        if let Some(mut stream) = stdout {
            let _ = stream.read_to_end(&mut buffer);
        }
        let _ = out_tx.send(buffer);
    });
    let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    reap_child_bounded(&mut child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                reap_child_bounded(&mut child);
                return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
            }
        }
    }
    let output = match out_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(bytes) => bytes,
        Err(_) => {
            timed_out = true;
            Vec::new()
        }
    };
    Ok((output, timed_out, None))
}

fn reap_child_bounded(child: &mut std::process::Child) {
    let reap_deadline = Instant::now() + Duration::from_millis(100);
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if Instant::now() >= reap_deadline {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

pub(crate) fn execute_cli(runner: &dyn OrcaCliRunner, args: &[&str]) -> Result<Json, CliFailure> {
    let send = args.first() == Some(&"agent") && args.get(1) == Some(&"send");
    let reply = runner.run(args)?;
    if reply.bool_at("ok") == Some(true) {
        return Ok(reply.get("result").cloned().unwrap_or(Json::Null));
    }
    if args == ["agent-context"] && reply.get("commands").is_some() {
        return Ok(reply);
    }
    Err(CliFailure::from_reply(reply, false, send))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostManagedIdentity {
    pub selector: String,
    pub email: String,
    pub workspace_account_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrcaCapabilities {
    pub host_identities: Vec<HostManagedIdentity>,
}

pub(crate) fn command_supports(
    commands: &[Json],
    name: &str,
    flags: &[&str],
    positional: &[&str],
) -> bool {
    let Some(command) = commands
        .iter()
        .find(|entry| entry.str_at("command") == Some(name))
    else {
        return false;
    };
    let declared: Vec<&str> = command
        .get("flags")
        .and_then(Json::as_array)
        .map(|items| items.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    if flags.iter().any(|flag| !declared.contains(flag)) {
        return false;
    }
    let args = command
        .get("positionalArgs")
        .and_then(Json::as_array)
        .map(|items| items.iter().filter_map(Json::as_str).collect::<Vec<_>>());
    let Some(args) = args else {
        return false;
    };
    args.len() >= positional.len()
        && positional
            .iter()
            .enumerate()
            .all(|(index, expected)| args.get(index) == Some(expected))
}

fn verify_capabilities_schema(runner: &dyn OrcaCliRunner) -> Result<(), ResumeError> {
    let value = execute_cli(runner, &["agent-context"]).map_err(map_cli_error)?;
    let commands = value
        .get("commands")
        .and_then(Json::as_array)
        .ok_or_else(|| ResumeError::new("orca_schema_drift", "Orca capability schema drift"))?;
    let valid = command_supports(commands, "account list", &["agent", "json"], &[])
        && command_supports(commands, "agent list", &["json"], &[])
        && command_supports(commands, "agent show", &["json"], &["id"])
        && command_supports(
            commands,
            "agent send",
            &["retry-request", "json"],
            &["id", "text"],
        );
    if !valid {
        return Err(ResumeError::new(
            "orca_schema_drift",
            "Orca CLI capabilities are missing required commands",
        ));
    }
    Ok(())
}

fn wait_result(runner: &dyn OrcaCliRunner, request: &str, session: &str) -> Option<Json> {
    // Nonzero wait outcomes still carry a structured result.
    let reply = runner
        .run(&["agent", "wait", request, "--timeout", "1"])
        .ok()?;
    let result = reply.get("result").unwrap_or(&reply);
    (result.str_at("requestId") == Some(request) && result.str_at("orcaSessionId") == Some(session))
        .then(|| result.clone())
}

fn verify_host_account_list(
    runner: &dyn OrcaCliRunner,
    expected: Option<&nx_vault::credential::CredentialFacts>,
) -> Result<Vec<HostManagedIdentity>, ResumeError> {
    let value =
        execute_cli(runner, &["account", "list", "--agent", "codex"]).map_err(map_cli_error)?;
    if !matches!(value, Json::Object(_)) {
        return Err(ResumeError::new(
            "orca_schema_drift",
            "Orca account list response is invalid",
        ));
    }
    let runtime = value
        .get("activeAccountIdsByRuntime")
        .filter(|value| matches!(value, Json::Object(_)))
        .ok_or_else(|| {
            ResumeError::new(
                "orca_schema_drift",
                "Orca account list requires separate Windows/WSL runtimes",
            )
        })?;
    let host = runtime
        .get("host")
        .cloned()
        .ok_or_else(|| ResumeError::new("orca_schema_drift", "缺少 Windows 账号选择"))?;
    if !host.is_null() {
        match host {
            Json::Str(selector) if selector.is_empty() => {
                return Err(ResumeError::new(
                    "orca_dispatch_unknown",
                    "Orca host account selection is unknown",
                ))
            }
            _ => {
                return Err(ResumeError::new(
                    "external_managed",
                    "外部工具正在管理账号，已暂停接力",
                ))
            }
        }
    }
    if let Some(facts) = expected {
        let system = value
            .get("systemDefault")
            .ok_or_else(|| ResumeError::new("orca_schema_drift", "缺少系统账号状态"))?;
        if system.bool_at("hasAuth") != Some(true)
            || !system
                .str_at("email")
                .zip(facts.email.as_deref())
                .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
            || !system
                .str_at("providerAccountId")
                .zip(facts.workspace.as_deref())
                .is_some_and(|(a, b)| !a.is_empty() && a == b)
        {
            return Err(ResumeError::new(
                "orca_account_pending",
                "等待 Orca 识别切换后的系统账号",
            ));
        }
    }
    let accounts = value
        .get("accounts")
        .and_then(Json::as_array)
        .ok_or_else(|| {
            ResumeError::new("orca_schema_drift", "Orca account list accounts missing")
        })?;
    let mut identities = Vec::new();
    for entry in accounts {
        if entry.str_at("managedHomeRuntime") != Some("host") {
            continue;
        }
        let Some(selector) = entry.str_at("id").filter(|value| !value.is_empty()) else {
            continue;
        };
        let Some(email) = entry.str_at("email").filter(|value| !value.is_empty()) else {
            continue;
        };
        let Some(workspace) = entry
            .str_at("workspaceAccountId")
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        identities.push(HostManagedIdentity {
            selector: selector.to_owned(),
            email: email.to_owned(),
            workspace_account_id: workspace.to_owned(),
        });
    }
    Ok(identities)
}

/// Probe CLI capabilities and the confirmed host-managed account identity.
pub fn probe_capabilities(runner: &dyn OrcaCliRunner) -> Result<OrcaCapabilities, ResumeError> {
    verify_capabilities_schema(runner)?;
    let host_identities = verify_host_account_list(runner, None)?;
    Ok(OrcaCapabilities { host_identities })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub pane_key: String,
    pub state: String,
    pub agent: String,
}

fn eligible_place(place: &Json, session_id: &str, allow_background: bool) -> bool {
    if place.str_at("orcaSessionId") != Some(session_id)
        || place.str_at("hostId") != Some("local")
        || place.str_at("kind") != Some("chat")
        || place.str_at("agent") != Some("codex")
        || !matches!(place.str_at("state"), Some("done" | "working" | "waiting"))
    {
        return false;
    }
    for key in [
        "botId",
        "isBot",
        "worker",
        "subagent",
        "subagents",
        "dispatchId",
        "runId",
    ] {
        if place.get(key).is_some_and(Json::truthy) {
            return false;
        }
    }
    allow_background || !place.get("background").is_some_and(Json::truthy)
}

pub fn verify_placement(
    runner: &dyn OrcaCliRunner,
    binding: &SubmissionBinding,
) -> Result<Placement, ResumeError> {
    verify_chat_placement(runner, binding, false)
}

fn verify_chat_placement(
    runner: &dyn OrcaCliRunner,
    binding: &SubmissionBinding,
    allow_background: bool,
) -> Result<Placement, ResumeError> {
    let listing = execute_cli(runner, &["agent", "list"]).map_err(map_cli_error)?;
    if !matches!(listing, Json::Object(_)) || listing.bool_at("truncated") != Some(false) {
        return Err(ResumeError::new(
            "orca_ambiguous_place",
            "Orca agent list is truncated or invalid",
        ));
    }
    let agents = listing
        .get("agents")
        .and_then(Json::as_array)
        .ok_or_else(|| ResumeError::new("orca_schema_drift", "Orca agent list missing"))?;
    let matches: Vec<&Json> = agents
        .iter()
        .filter(|place| place.str_at("orcaSessionId") == Some(binding.session_id.as_str()))
        .collect();
    if matches.is_empty() {
        return Err(ResumeError::new("orca_no_active_place", "Orca 会话已关闭"));
    }
    if matches.len() != 1 || !eligible_place(matches[0], &binding.session_id, allow_background) {
        return Err(ResumeError::new(
            "orca_ambiguous_place",
            "Orca session placement is ambiguous",
        ));
    }
    let pane_key = matches[0]
        .str_at("paneKey")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ResumeError::new("orca_ambiguous_place", "Orca pane key missing"))?
        .to_owned();
    let show = execute_cli(
        runner,
        &[
            "agent",
            "show",
            &format!("orca_session_id:{}", binding.session_id),
        ],
    )
    .map_err(map_cli_error)?;
    if show.str_at("orcaSessionId") != Some(binding.session_id.as_str())
        || show.str_at("kind") != Some("chat")
    {
        return Err(ResumeError::new(
            "orca_ambiguous_place",
            "Orca session identity mismatch",
        ));
    }
    let places = show
        .get("places")
        .and_then(Json::as_array)
        .ok_or_else(|| ResumeError::new("orca_schema_drift", "Orca agent show places missing"))?;
    if places.is_empty() {
        return Err(ResumeError::new("orca_no_active_place", "Orca 会话已关闭"));
    }
    if places.len() != 1
        || !eligible_place(&places[0], &binding.session_id, allow_background)
        || places[0].str_at("paneKey") != Some(pane_key.as_str())
    {
        return Err(ResumeError::new(
            "orca_ambiguous_place",
            "Orca session place changed",
        ));
    }
    if [&show, matches[0], &places[0]].iter().any(|item| {
        item.get("usageLimitContinue").is_some_and(|p| {
            p.truthy() && !matches!(p.str_at("state"), Some("cancelled" | "off" | "failed"))
        })
    }) {
        return Err(ResumeError::new("orca_native_pending", "Orca 已安排接续"));
    }
    if matches[0].str_at("state") != Some("done") || places[0].str_at("state") != Some("done") {
        return Err(ResumeError::new(
            "orca_state_pending",
            "等待 Orca 会话转为空闲",
        ));
    }
    Ok(Placement {
        pane_key,
        state: "done".to_owned(),
        agent: "codex".to_owned(),
    })
}

fn map_cli_error(failure: CliFailure) -> ResumeError {
    match failure.kind {
        CliFailureKind::NotSubmitted => ResumeError::new("orca_account_pending", failure.message),
        CliFailureKind::Unavailable => ResumeError::new("orca_cli_missing", failure.message),
        CliFailureKind::Timeout => ResumeError::new("orca_unavailable", failure.message),
        CliFailureKind::AmbiguousAdmission => ResumeError::new("orca_unconfirmed", failure.message),
        CliFailureKind::Failed => {
            if failure.message == "Orca response" {
                ResumeError::new("orca_schema_drift", failure.message)
            } else {
                ResumeError::new("orca_unavailable", failure.message)
            }
        }
    }
}

fn machine_error(error: ContinuationError) -> ResumeError {
    ResumeError::new("continuation_store", error.to_string())
}

fn map_read_error(error: OrcaReadError) -> ResumeError {
    match error {
        OrcaReadError::Unavailable(message) => ResumeError::new("orca_unavailable", message),
        OrcaReadError::Busy(message) | OrcaReadError::WalUnavailable(message) => {
            ResumeError::new("orca_unavailable", message)
        }
        OrcaReadError::NotFound(message) => {
            let code = if message.contains("account_home") {
                "orca_account_home"
            } else {
                "orca_no_binding"
            };
            ResumeError::new(code, message)
        }
        OrcaReadError::Ambiguous(message) => ResumeError::new("orca_ambiguous_place", message),
        OrcaReadError::Schema(message)
        | OrcaReadError::Json(message)
        | OrcaReadError::InvalidProfile(message) => ResumeError::new("orca_schema_drift", message),
        OrcaReadError::SelfManaged => ResumeError::new("external_managed", "外部工具正在管理账号"),
        OrcaReadError::Io(message) | OrcaReadError::Sqlite(message) => {
            ResumeError::new("orca_unavailable", message)
        }
    }
}

pub(crate) fn valid_thread_id(value: &str) -> bool {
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

fn valid_message(value: &str) -> bool {
    let length = value.chars().count();
    value == value.trim()
        && (1..=200).contains(&length)
        && !value.chars().any(|character| character.is_control())
}

#[derive(Debug, Clone)]
pub struct ResumeDispatchOptions {
    pub enabled: bool,
    pub blocked: bool,
    pub replay_unknown: bool,
}

impl Default for ResumeDispatchOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            blocked: false,
            replay_unknown: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchStatus {
    Done { linked_turn: String },
    Sent { queued: bool },
    Delegated,
    Failed { reason: String },
    UnknownAdmission { request_id: String },
    AlreadyClaimed,
    Blocked { reason: String },
}

#[derive(Debug, Clone)]
pub struct DispatchOutcome {
    pub status: DispatchStatus,
    pub request_id: Option<String>,
    pub receipt: Option<Json>,
    pub linked_turn: Option<String>,
    pub reason: Option<String>,
    pub row: Option<Json>,
}

impl DispatchOutcome {
    fn new(status: DispatchStatus) -> Self {
        let reason = match &status {
            DispatchStatus::Failed { reason } | DispatchStatus::Blocked { reason } => {
                Some(reason.clone())
            }
            _ => None,
        };
        let linked_turn = match &status {
            DispatchStatus::Done { linked_turn } => Some(linked_turn.clone()),
            _ => None,
        };
        Self {
            status,
            request_id: None,
            receipt: None,
            linked_turn,
            reason,
            row: None,
        }
    }
}

pub struct ResumeDispatcher<'a> {
    pub reader: &'a OrcaRead,
    pub runner: &'a dyn OrcaCliRunner,
    pub clock: &'a dyn Clock,
    pub store_dir: PathBuf,
    pub codex_home: PathBuf,
    unified: bool,
}

impl<'a> ResumeDispatcher<'a> {
    pub fn new(
        reader: &'a OrcaRead,
        runner: &'a dyn OrcaCliRunner,
        clock: &'a dyn Clock,
        store_dir: impl Into<PathBuf>,
        codex_home: impl Into<PathBuf>,
    ) -> Self {
        Self {
            reader,
            runner,
            clock,
            store_dir: store_dir.into(),
            codex_home: codex_home.into(),
            unified: false,
        }
    }

    pub fn with_unified_execution(mut self) -> Self {
        self.unified = true;
        self
    }

    fn attempt_profile(&self) -> Option<String> {
        let root = self.reader.root().ok()?.canonicalize().ok()?;
        let root = root.to_str()?;
        let root = root.strip_prefix(r"\\?\").unwrap_or(root);
        Some(format!(
            "{}/{}",
            root.to_lowercase(),
            self.reader.active_profile_id().ok()?
        ))
    }

    fn dispatch_unified(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        binding: &SubmissionBinding,
        message: &str,
    ) -> Result<DispatchOutcome, ResumeError> {
        let thread = row.str_at("thread_id").unwrap_or_default();
        let turn = row.str_at("turn_id").unwrap_or_default();
        let unsupported = |reason: &str| {
            Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: reason.into(),
            }))
        };
        let Some(profile) = self.attempt_profile() else {
            return unsupported("source_changed");
        };
        let commands = execute_cli(self.runner, &["agent-context"]).map_err(map_cli_error)?;
        if !commands
            .get("commands")
            .and_then(Json::as_array)
            .is_some_and(|commands| {
                command_supports(
                    commands,
                    "agent wait",
                    &["json", "timeout"],
                    &["request-id"],
                )
            })
            || !self.reader.shadow_receipt_columns_present()
        {
            return unsupported("orca_schema_drift");
        }
        let (_, record) = self
            .reader
            .shadow_binding(thread, turn)
            .map_err(map_read_error)?;
        let Some(location) = record.get("location") else {
            return unsupported("source_changed");
        };
        if location.str_at("executionHostId") != Some("local")
            || location.str_at("wslDistro").is_some_and(|s| !s.is_empty())
            || binding.native_continue_pending
            || !binding.system_route
        {
            return unsupported("source_changed");
        }
        let workspace = location
            .str_at("worktreeId")
            .filter(|v| !v.is_empty())
            .or_else(|| location.str_at("workspaceId").filter(|v| !v.is_empty()))
            .map(str::to_owned)
            .or_else(|| exec::thread_location(&self.codex_home, thread).map(|location| location.0));
        let Some(workspace) = workspace else {
            return unsupported("source_changed");
        };
        let limit = self
            .reader
            .usage_limit_cut(
                &binding.session_id,
                &binding.epoch,
                thread,
                turn,
                Some(binding.fence),
            )
            .map_err(|error| ResumeError::new(error.reason_code(), "无法确认原始限额轮次"))?;
        let Some(account) = row.str_at("expected_account_key").filter(|s| !s.is_empty()) else {
            return unsupported("credentials_changed");
        };
        if let Err(error) = self
            .check_guard(row, store, binding)
            .and_then(|_| self.after_claim_recheck(row, binding))
        {
            return unsupported(&error.code);
        }
        let cut = Cut {
            target: Target {
                host: Host::Orca,
                execution_host: "local".into(),
                profile,
                session: binding.session_id.clone(),
                epoch: binding.epoch.clone(),
                provider_thread: thread.into(),
                workspace,
            },
            old_turn: turn.into(),
            host_item: Some((limit.turn_item_id, limit.owner_fence)),
        };
        let now = self.clock.now_unix();
        let runtime = binding.fence.to_string();
        let Some(reserved) = exec::reserve(
            store,
            row,
            cut,
            TurnCondition::UsageLimit,
            &runtime,
            &binding.ordinal.to_string(),
            account,
            &runtime,
            now,
        )
        .map_err(machine_error)?
        else {
            return Ok(DispatchOutcome::new(DispatchStatus::AlreadyClaimed));
        };
        if self.attempt_profile().as_ref() != Some(&reserved.action().cut.target.profile) {
            exec::change(store, &reserved, now, |a| {
                a.stop_before_dispatch(State::Superseded)
            })
            .map_err(machine_error)?;
            return unsupported("source_changed");
        }
        if let Err(error) = self.final_binding_check(row, binding) {
            exec::change(store, &reserved, now, |a| {
                a.stop_before_dispatch(State::Superseded)
            })
            .map_err(machine_error)?;
            return unsupported(&error.code);
        }
        let Some(pending) =
            exec::change(store, &reserved, now, Attempt::begin).map_err(machine_error)?
        else {
            return Ok(DispatchOutcome::new(DispatchStatus::AlreadyClaimed));
        };
        let session = format!("orca_session_id:{}", binding.session_id);
        let send = execute_cli(self.runner, &["agent", "send", &session, message]);
        match send {
            Ok(value) => match Self::parse_send_receipt(&value, binding, None) {
                Ok(receipt) => self.accept_unified(store, &pending, receipt),
                Err(_) => {
                    self.unknown_unified(store, &pending, extract_request_id(&value).as_deref())
                }
            },
            Err(error) if error.kind == CliFailureKind::NotSubmitted => {
                if let Some(ready) = exec::change(store, &pending, now, |a| {
                    a.record_admission(Admission::NotInvoked)
                })
                .map_err(machine_error)?
                {
                    exec::change(store, &ready, now, |a| {
                        a.stop_before_dispatch(State::Blocked)
                    })
                    .map_err(machine_error)?;
                }
                unsupported("orca_account_pending")
            }
            Err(error) => self.unknown_unified(store, &pending, error.request_id.as_deref()),
        }
    }

    fn accept_unified(
        &self,
        store: &mut ContinuationStore,
        attempt: &Attempt,
        receipt: Json,
    ) -> Result<DispatchOutcome, ResumeError> {
        let queued = receipt.bool_at("queued") == Some(true);
        let request = receipt.str_at("request");
        exec::admission(
            store,
            attempt,
            self.clock.now_unix(),
            receipt.str_at("operation"),
            request,
            queued,
        )
        .map_err(machine_error)?;
        let mut outcome = DispatchOutcome::new(DispatchStatus::Sent { queued });
        outcome.request_id = request.map(str::to_owned);
        outcome.receipt = Some(receipt);
        Ok(outcome)
    }

    fn unknown_unified(
        &self,
        store: &mut ContinuationStore,
        attempt: &Attempt,
        request: Option<&str>,
    ) -> Result<DispatchOutcome, ResumeError> {
        exec::admission(store, attempt, self.clock.now_unix(), None, request, false)
            .map_err(machine_error)?;
        let mut outcome = DispatchOutcome::new(match request {
            Some(request) => DispatchStatus::UnknownAdmission {
                request_id: request.into(),
            },
            None => DispatchStatus::Failed {
                reason: "orca_unconfirmed".into(),
            },
        });
        outcome.request_id = request.map(str::to_owned);
        Ok(outcome)
    }

    fn review_unified(
        &self,
        store: &mut ContinuationStore,
        attempt: &Attempt,
        fact: &nx_continuation::SwitchFact,
        message: &str,
    ) -> Result<Option<DispatchOutcome>, ResumeError> {
        let now = self.clock.now_unix();
        if attempt.state() == State::Reserved && now >= attempt.updated_at().saturating_add(30) {
            exec::change(store, attempt, now, |a| {
                a.stop_before_dispatch(State::Cancelled)
            })
            .map_err(machine_error)?;
            return Ok(None);
        }
        if attempt.state() == State::Dispatching
            && now >= attempt.dispatched_at().saturating_add(30)
        {
            exec::change(store, attempt, now, Attempt::reconcile).map_err(machine_error)?;
            return Ok(None);
        }
        // Persist expiry before any evidence read can return early. An exact
        // late receipt can still resolve the occupied cut from Reconciling.
        let reconciled;
        let attempt = if orca_start_expired(attempt, now) {
            reconciled =
                exec::change(store, attempt, now, Attempt::reconcile).map_err(machine_error)?;
            let Some(current) = reconciled.as_ref() else {
                return Ok(None);
            };
            current
        } else {
            attempt
        };
        if !matches!(
            attempt.state(),
            State::AwaitingStart | State::Reconciling | State::Started
        ) {
            return Ok(None);
        }
        let cut = &attempt.action().cut;
        let target = &cut.target;
        let Some(request) = attempt.host_request() else {
            return Ok(None);
        };
        if self.attempt_profile().as_ref() != Some(&target.profile) {
            return Ok(None);
        }
        let thread = &target.provider_thread;
        let session = &target.session;
        let epoch = &target.epoch;
        let Some(Admission::Accepted {
            operation, queued, ..
        }) = attempt.admission()
        else {
            let Ok((binding, _)) = self.reader.shadow_binding(thread, &cut.old_turn) else {
                return Ok(None);
            };
            if binding.session_id != *session
                || binding.epoch != *epoch
                || cut
                    .host_item
                    .as_ref()
                    .is_none_or(|(_, fence)| binding.fence != *fence)
            {
                return Ok(None);
            }
            // Replay addresses only the old request in the same host receipt store.
            let address = format!("orca_session_id:{session}");
            return match execute_cli(
                self.runner,
                &[
                    "agent",
                    "send",
                    &address,
                    message,
                    "--retry-request",
                    request,
                ],
            ) {
                Ok(value) => match Self::parse_send_receipt(&value, &binding, Some(request)) {
                    Ok(receipt) => self.accept_unified(store, attempt, receipt).map(Some),
                    Err(_) => Ok(None),
                },
                Err(_) => Ok(None),
            };
        };
        let proof = self
            .reader
            .receipt_evidence(session, epoch, thread, operation, *queued)
            .map_err(map_read_error)?;
        let wait = wait_result(self.runner, request, session);
        let wait = wait.as_ref();
        let shared = wait.is_some_and(|w| {
            w.str_at("status") == Some("done") && w.str_at("turn") == Some("shared")
        });
        let fenced = wait.is_some_and(|w| w.str_at("status") == Some("fenced"));
        if proof.withdrawn || proof.other_provider || shared || fenced {
            let (state, reason) = if proof.withdrawn {
                (State::Cancelled, "orca_cancelled")
            } else if shared {
                (State::Superseded, "orca_shared_turn")
            } else if fenced {
                (State::Superseded, "source_changed")
            } else {
                (State::Superseded, "orca_provider_changed")
            };
            exec::change(store, attempt, now, |a| a.close_admitted(operation, state))
                .map_err(machine_error)?;
            return Ok(Some(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: reason.into(),
            })));
        }
        // Running/queued wait responses do not distinguish an exclusive turn
        // from a shared one. Require 'own' before counting an automatic start.
        let Some(wait) =
            wait.filter(|w| w.str_at("status") == Some("done") && w.str_at("turn") == Some("own"))
        else {
            return Ok(None);
        };
        let (Some(turn), Some(fence)) = (proof.turn_id, proof.fence) else {
            return Ok(None);
        };
        if !valid_thread_id(&turn)
            || turn == cut.old_turn
            || cut.host_item.as_ref().is_none_or(|(_, old)| fence <= *old)
            || attempt.action().expected.switch_operation.as_ref() != Some(&fact.operation_id)
            || attempt.account_route() != fact.expected_account_key
            || self
                .check_credential(&Json::object([
                    ("target", Json::from(&fact.target)),
                    ("target_auth_sha", Json::from(&fact.target_auth_sha)),
                ]))
                .is_err()
        {
            return Ok(None);
        }
        let b = self
            .reader
            .submission_binding(thread, &turn, None, Some(&self.codex_home))
            .map_err(map_read_error)?;
        if b.session_id != *session
            || b.epoch != *epoch
            || b.fence != fence
            || !b.system_route
            || b.unreconciled != Some(false)
            || b.launched_fence != Some(fence)
            || !((b.claim_status.as_deref() == Some("live") && b.runtime_fence == Some(fence))
                || (b.claim_status.as_deref() == Some("released")
                    && b.retired_owner == Some(fence)))
            || b.owner_start_ms
                .is_none_or(|start| start <= fact.commit_fence)
            || b.submitted_ms
                .is_none_or(|stamp| stamp <= fact.commit_fence)
        {
            return Ok(None);
        }
        let Some(mut start) = exec::history_start(
            &self.codex_home,
            thread,
            &turn,
            attempt.dispatched_at().max(fact.commit_fence / 1000),
        ) else {
            return Ok(None);
        };
        let failed = match wait.str_at("outcome") {
            Some("success") => false,
            Some("failure" | "cancellation") => true,
            _ => return Ok(None),
        };
        if start.started_at > now || start.finished.is_some_and(|history| history != failed) {
            return Ok(None);
        }
        start.finished = Some(failed);
        if exec::confirm(store, attempt, now, &turn, &start)
            .map_err(machine_error)?
            .is_none()
        {
            return Ok(None);
        }
        Ok(Some(DispatchOutcome::new(if failed {
            DispatchStatus::Failed {
                reason: "orca_turn_failed".into(),
            }
        } else {
            DispatchStatus::Done { linked_turn: turn }
        })))
    }

    // 2.3 stored the session and runtime under different keys and could
    // time out after admission. Never retry that operation. Only archive it
    // when its exact receipt led to a distinct, earlier accepted turn.
    fn prior_admission(
        &self,
        store: &ContinuationStore,
        old: &Json,
        head: &SubmissionBinding,
    ) -> Option<String> {
        if old.str_at("state") != Some("failed")
            || old.bool_at("unresolved") != Some(true)
            || old.str_at("orca_role") != Some("local_bot_home")
            || old.str_at("route") != Some("orca")
            || old.str_at("channel") != Some("orca")
            || old.get("request_id").is_some_and(Json::truthy)
            || exact_ledger_claim(&store.ledger_path, old)
                .ok()
                .flatten()?
                .is_empty()
        {
            return None;
        }
        let receipt = old.get("receipt")?;
        let saved = receipt.get("binding")?;
        let thread = old.str_at("thread_id")?;
        let op = receipt.str_at("operation")?;
        if saved.str_at("session")? != head.session_id
            || saved.str_at("epoch")? != head.epoch
            || saved.str_at("role")? != "local_bot_home"
            || op.is_empty()
            || receipt.str_at("request")?.is_empty()
        {
            return None;
        }
        let proof = self
            .reader
            .receipt_evidence(
                &head.session_id,
                &head.epoch,
                thread,
                op,
                receipt.bool_at("queued")?,
            )
            .ok()?;
        let turn = proof.turn_id?;
        if proof.other_provider
            || proof.withdrawn
            || !valid_thread_id(&turn)
            || old.str_at("turn_id")? == turn
        {
            return None;
        }
        let linked = self
            .reader
            .submission_binding(thread, &turn, None, Some(&self.codex_home))
            .ok()?;
        let original = self
            .reader
            .submission_binding(thread, old.str_at("turn_id")?, None, Some(&self.codex_home))
            .ok()?;
        if original.session_id != head.session_id
            || original.epoch != head.epoch
            || original.ordinal < 0
            || original.ordinal >= linked.ordinal
            || !original.system_route
            || original.fence > linked.fence
            || linked.session_id != head.session_id
            || linked.epoch != head.epoch
            || linked.ordinal < 0
            || linked.ordinal >= head.ordinal
            || !linked.system_route
            || linked.fence != proof.fence?
            || linked.fence < saved.int_at("runtime")?
        {
            return None;
        }
        Some(turn)
    }

    /// A switch can finish before the ordinary history scan sees a bot's
    /// usage-limit status. Recover the exact cut while its old owner is live.
    pub fn discover_switched_bots(
        &self,
        options: &ResumeDispatchOptions,
    ) -> Result<usize, ResumeError> {
        if !options.enabled
            || options.blocked
            || !self.store_dir.join("continuation.json").is_file()
        {
            return Ok(0);
        }
        let now = self.clock.now_unix() as f64;
        let mut store = self.open_store(now)?;
        if store.blocked {
            return Ok(0);
        }
        let switches = nx_continuation::SwitchFact::from_switches(&store.data);
        let Some(fact) = switches
            .last()
            .filter(|f| f.enabled && f.target != f.origin && !f.operation_id.is_empty())
        else {
            return Ok(0);
        };
        let Some(facts) =
            nx_vault::credential::credential_facts(&self.codex_home.join("auth.json"))
        else {
            return Ok(0);
        };
        if facts.mtime_ms() != fact.commit_fence
            || facts.digest != fact.target_auth_sha
            || facts.email.as_deref() != Some(&fact.target)
            || facts.account_key.as_deref() != Some(&fact.expected_account_key)
        {
            return Ok(0);
        }
        let replaceable = |old: &Json, turn: &str| {
            old.str_at("turn_id").is_some_and(|v| v != turn)
                && matches!(old.str_at("state"), Some("done" | "retired"))
                && !old.get("unresolved").is_some_and(Json::truthy)
        };
        let mut added = 0;
        let home_heads = self.reader.bot_heads().map_err(map_read_error)?;
        let mut candidates = home_heads.clone();
        if self.unified {
            let since = fact.commit_fence.saturating_sub(5 * 3_600_000);
            for (thread, turn) in self
                .reader
                .shadow_submissions_since(since)
                .map_err(map_read_error)?
            {
                if let Ok(session) = self.reader.submission_session(&thread, &turn) {
                    candidates.push((session, thread, turn));
                }
            }
            candidates.sort();
            candidates.dedup();
        }
        for (id, thread, turn) in candidates {
            if !valid_thread_id(&thread) || !valid_thread_id(&turn) {
                continue;
            }
            let Ok(b) =
                self.reader
                    .submission_binding(&thread, &turn, None, Some(&self.codex_home))
            else {
                continue;
            };
            if b.session_id != id
                || !b.latest_submission
                || b.provider_change_pending
                || !b.system_route
                || !(b.role == "local_bot_home"
                    && home_heads
                        .iter()
                        .any(|head| head.0 == id && head.1 == thread && head.2 == turn)
                    || self.unified && matches!(b.role.as_str(), "bot_thread" | "ordinary_chat"))
                || b.asleep
            {
                continue;
            }
            let Ok(cut) = self
                .reader
                .usage_limit_cut(&id, &b.epoch, &thread, &turn, Some(b.fence))
            else {
                continue;
            };
            if cut.resets_at_ms <= fact.commit_fence
                || cut.resets_at_ms <= self.clock.now_unix() * 1000
                || b.cancelled_turn.as_deref() == Some(&cut.turn_item_id)
            {
                continue;
            }
            let previous = Self::find_row(&store, &thread);
            let mut linked = None;
            if let Some(old) = &previous {
                if old.str_at("turn_id") == Some(&turn)
                    || ["hidden", "paused"]
                        .iter()
                        .any(|k| old.get(k).is_some_and(Json::truthy))
                {
                    continue;
                }
                let machine_finished = store.attempts().any(|attempt| {
                    attempt.action().cut.target.provider_thread == thread
                        && Some(attempt.action().cut.old_turn.as_str()) == old.str_at("turn_id")
                        && matches!(
                            attempt.state(),
                            State::Finished
                                | State::TurnFailed
                                | State::Cancelled
                                | State::Superseded
                        )
                });
                if !replaceable(old, &turn) && !machine_finished {
                    linked = self.prior_admission(&store, old, &b);
                    if linked.is_none() {
                        continue;
                    }
                }
            }
            let mut row = Json::object([
                ("thread_id", Json::from(&thread)),
                ("turn_id", Json::from(&turn)),
                ("route", Json::from("orca")),
                ("orca_role", Json::from(&b.role)),
                ("failure_kind", Json::from("usage_limit")),
                ("require_target_owner", Json::Bool(true)),
                ("orca_reset_ms", Json::Int(cut.resets_at_ms)),
                ("orca_turn_item", Json::from(cut.turn_item_id)),
            ]);
            if self.unified {
                row.set("unified_orca", Json::Bool(true));
            }
            nx_continuation::switch::ready_account(&mut row, fact, now);
            if row.str_at("state") != Some("queued")
                || store.consumed(&row)
                || self.check_idle_bot(&row, &b).is_err()
            {
                continue;
            }
            let Ok(Some(owner)) = self.reader.owner_evidence(&self.codex_home, &row) else {
                continue;
            };
            if Self::retired_origin(&b, &switches, &store.data) {
                row.set("retired_orca_fence", Json::Int(b.fence));
                row.set("retired_orca_session", Json::from(&b.session_id));
                row.set("retired_orca_epoch", Json::from(&b.epoch));
            } else {
                if !nx_continuation::switch::prove_old_process(
                    Some(&owner),
                    fact,
                    &switches,
                    Some(fact.commit_fence),
                ) || owner.dispatch_fence != Some(b.fence)
                    || owner.owner_start_ms != b.owner_start_ms
                {
                    continue;
                }
                row.set(
                    "prior_orca_owner",
                    Self::owner_snapshot(
                        &row,
                        &b,
                        owner.owner_start_ms.unwrap(),
                        fact.commit_fence,
                    ),
                );
            }
            let inserted = store
                .transaction(now, |s| {
                    if s.consumed(&row)
                        || nx_continuation::SwitchFact::from_switches(&s.data).last() != Some(fact)
                    {
                        return Ok(false);
                    }
                    if Self::find_row(s, &thread) != previous {
                        return Ok(false);
                    }
                    if let Some(mut old) = previous {
                        if let Some(link) = linked {
                            if exact_ledger_claim(&s.ledger_path, &old)
                                .ok()
                                .flatten()
                                .is_none()
                            {
                                return Ok(false);
                            }
                            old.set("state", "retired".into());
                            old.set("linked", link.into());
                            old.set("unresolved", false.into());
                            old.set("reason", "orca_prior_admission".into());
                            old.set("note", "原请求已受理，后续已有新轮次".into());
                        }
                        let Some(Json::Array(history)) = s.data.get_mut("history") else {
                            return Ok(false);
                        };
                        history.push(old);
                    }
                    Self::replace_work_row(s, &thread, row);
                    Ok(true)
                })
                .map_err(|error| ResumeError::new("continuation_store", error.to_string()))?;
            added += usize::from(inserted);
        }
        Ok(added)
    }

    /// Reconcile only the original operation, even after a new account switch.
    /// This path never invokes the CLI or creates a new admission.
    fn reconcile_bot_receipt(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        fact: &nx_continuation::SwitchFact,
    ) -> Result<Option<DispatchOutcome>, ResumeError> {
        let Some(receipt) = row.get("receipt") else {
            return Ok(None);
        };
        let (Some(saved), Some(op), Some(thread), Some(rev), Some(claim)) = (
            receipt.get("binding"),
            receipt.str_at("operation"),
            row.str_at("thread_id"),
            row.str_at("revision"),
            row.str_at("claim"),
        ) else {
            return Ok(None);
        };
        let (Some(session), Some(epoch), Some(original)) = (
            saved.str_at("session_id"),
            saved.str_at("epoch"),
            saved.int_at("fence"),
        ) else {
            return Ok(None);
        };
        if op.is_empty()
            || receipt.str_at("request").is_none()
            || receipt.str_at("request") != row.str_at("request_id")
            || !store.consumed(row)
        {
            return Ok(None);
        }
        let queued = receipt.bool_at("queued") == Some(true);
        let evidence = self
            .reader
            .receipt_evidence(session, epoch, thread, op, queued)
            .map_err(map_read_error)?;
        let (status, changes) = if evidence.other_provider {
            (
                DispatchStatus::Blocked {
                    reason: "orca_provider_changed".into(),
                },
                Json::object([
                    ("state", "retired".into()),
                    ("reason", "orca_provider_changed".into()),
                    ("note", "Orca 已交给其他模型，不再重复发送".into()),
                    ("unresolved", false.into()),
                ]),
            )
        } else if evidence.withdrawn {
            (
                DispatchStatus::Failed {
                    reason: "orca_cancelled".into(),
                },
                Json::object([
                    ("state", Json::from("retired")),
                    ("reason", Json::from("orca_cancelled")),
                    ("note", Json::from("Orca 排队消息已撤回")),
                ]),
            )
        } else if let (Some(turn), Some(fence)) = (evidence.turn_id, evidence.fence) {
            if !valid_thread_id(&turn)
                || Some(turn.as_str()) == row.str_at("turn_id")
                || fence <= original
            {
                return Ok(None);
            }
            if row.int_at("commit_fence") != Some(fact.commit_fence)
                || row.str_at("target_auth_sha") != Some(fact.target_auth_sha.as_str())
                || row.str_at("target") != Some(fact.target.as_str())
                || row.str_at("operation_id") != Some(fact.operation_id.as_str())
            {
                let mut outcome = DispatchOutcome::new(DispatchStatus::Blocked {
                    reason: "orca_switch_changed".into(),
                });
                outcome.row = self.commit_row(
                    store,
                    thread,
                    rev,
                    Some(claim),
                    Json::object([
                        ("state", Json::from("retired")),
                        ("linked", Json::from(turn)),
                        ("reason", Json::from("orca_switch_changed")),
                        (
                            "note",
                            Json::from("Orca 已受理，账号已再次切换，请核对原轮次"),
                        ),
                    ]),
                )?;
                return Ok(Some(outcome));
            }
            let b = self
                .reader
                .submission_binding(thread, &turn, None, Some(&self.codex_home))
                .map_err(map_read_error)?;
            if b.session_id != session
                || b.epoch != epoch
                || b.fence != fence
                || !b.system_route
                || b.unreconciled != Some(false)
            {
                return Ok(None);
            }
            // The accepted attempt ties the original operation to a specific
            // Codex turn and dispatch fence. A later owner cannot attest to
            // that earlier launch, so preserve its link for inspection only.
            let Some(owner) = b.launched_fence else {
                return Ok(None);
            };
            if owner < fence
                || !(b.runtime_fence == Some(owner) && b.claim_status.as_deref() == Some("live")
                    || b.retired_owner == Some(owner)
                        && b.claim_status.as_deref() == Some("released"))
            {
                return Ok(None);
            }
            if owner > fence {
                let mut outcome = DispatchOutcome::new(DispatchStatus::Blocked {
                    reason: "orca_owner_changed".into(),
                });
                outcome.row = self.commit_row(
                    store,
                    thread,
                    rev,
                    Some(claim),
                    Json::object([
                        ("state", Json::from("retired")),
                        ("linked", Json::from(turn)),
                        ("reason", Json::from("orca_owner_changed")),
                        ("note", Json::from("Orca 已受理，进程已更换，请核对原轮次")),
                    ]),
                )?;
                return Ok(Some(outcome));
            }
            if row.bool_at("verify_new_owner") == Some(true) {
                let Some(commit) = row.int_at("commit_fence") else {
                    return Ok(None);
                };
                if b.claim_status.as_deref() != Some("live")
                    || b.runtime_fence != Some(fence)
                    || b.launched_fence != Some(fence)
                    || b.owner_start_ms.is_none_or(|ms| ms <= commit)
                    || b.submitted_ms.is_none_or(|ms| ms <= commit)
                {
                    return Ok(None);
                }
            }
            (
                DispatchStatus::Done {
                    linked_turn: turn.clone(),
                },
                Json::object([
                    ("state", Json::from("done")),
                    ("linked", Json::from(turn)),
                    ("note", Json::from("已在 Orca 接续")),
                ]),
            )
        } else {
            return Ok(Some(DispatchOutcome::new(DispatchStatus::Sent { queued })));
        };
        let mut outcome = DispatchOutcome::new(status);
        outcome.row = self.commit_row(store, thread, rev, Some(claim), changes)?;
        Ok(Some(outcome))
    }

    /// Only switch-bound, unclaimed bot rows are eligible. The original
    /// admission id is never retried by the automatic poller.
    pub fn poll_switched_bots(
        &self,
        message: &str,
        options: &ResumeDispatchOptions,
    ) -> Result<Vec<DispatchOutcome>, ResumeError> {
        if !options.enabled
            || options.blocked
            || !self.store_dir.join("continuation.json").is_file()
        {
            return Ok(vec![]);
        }
        let now = self.clock.now_unix() as f64;
        let mut store = self.open_store(now)?;
        if store.blocked {
            return Ok(vec![]);
        }
        let Some(fact) = nx_continuation::SwitchFact::from_switches(&store.data)
            .pop()
            .filter(|f| f.enabled)
        else {
            return Ok(vec![]);
        };
        let mut results = Vec::new();
        if self.unified {
            let attempts = store
                .attempts()
                .filter(|a| a.action().cut.target.host == Host::Orca)
                .cloned()
                .collect::<Vec<_>>();
            for attempt in attempts {
                if let Some(outcome) = self.review_unified(&mut store, &attempt, &fact, message)? {
                    results.push(outcome);
                }
            }
        }
        for row in store.work_rows() {
            if row.str_at("state") == Some("sent")
                && row.str_at("route") == Some("orca")
                && matches!(
                    row.str_at("orca_role"),
                    Some("local_bot_home" | "bot_thread")
                )
            {
                if let Some(outcome) = self.reconcile_bot_receipt(&mut store, &row, &fact)? {
                    results.push(outcome)
                }
                continue;
            }
            if row.str_at("route") != Some("orca")
                || !self.pollable_role(&row)
                || row.str_at("state") != Some("queued")
                || row.str_at("failure_kind") != Some("usage_limit")
                || row.int_at("commit_fence") != Some(fact.commit_fence)
                || row.str_at("target_auth_sha") != Some(fact.target_auth_sha.as_str())
                || row.str_at("target") != Some(fact.target.as_str())
                || row.str_at("operation_id") != Some(fact.operation_id.as_str())
                || row.str_at("revision").is_none_or(str::is_empty)
                || ["hidden", "paused", "claim", "request_id", "unresolved"]
                    .iter()
                    .any(|k| row.get(k).is_some_and(Json::truthy))
                || store.consumed(&row)
            {
                continue;
            }
            if row.number_at("wake_at").is_some_and(|wake| wake > now) {
                results.push(DispatchOutcome::new(DispatchStatus::Blocked {
                    reason: "orca_waiting".into(),
                }));
                continue;
            }
            results.push(self.dispatch(
                &row,
                message,
                &ResumeDispatchOptions {
                    replay_unknown: false,
                    ..options.clone()
                },
            )?);
        }
        Ok(results)
    }

    fn pollable_role(&self, row: &Json) -> bool {
        matches!(
            row.str_at("orca_role"),
            Some("local_bot_home" | "bot_thread")
        ) || self.unified
            && row.str_at("orca_role") == Some("ordinary_chat")
            && row.bool_at("unified_orca") == Some(true)
    }

    pub fn pending_bot_deadline(&self) -> Result<Option<i64>, ResumeError> {
        let now = self.clock.now_unix();
        let store = self.open_store(now as f64)?;
        let mut deadline = None;
        if self.unified {
            for attempt in store
                .attempts()
                .filter(|a| a.action().cut.target.host == Host::Orca)
            {
                if matches!(
                    attempt.state(),
                    State::Reserved | State::Dispatching | State::AwaitingStart | State::Started
                ) || attempt.state() == State::Reconciling && attempt.host_request().is_some()
                {
                    let until = attempt.dispatched_at().saturating_add(ORCA_START_TIMEOUT);
                    // An attempt can expire between its review and this scan.
                    // Keep the elapsed deadline until local reconciliation is durable.
                    if until > now || attempt.state() == State::AwaitingStart {
                        deadline = Some(until.max(deadline.unwrap_or(0)));
                    }
                }
            }
        }
        for row in store.work_rows() {
            if !matches!(row.str_at("state"), Some("queued" | "sent"))
                || row.str_at("route") != Some("orca")
                || !self.pollable_role(&row)
                || row.bool_at("hidden") == Some(true)
            {
                continue;
            }
            let Some(commit) = row.int_at("commit_fence") else {
                continue;
            };
            let until = row
                .int_at("orca_reset_ms")
                .unwrap_or_else(|| commit.saturating_add(5 * 3_600_000))
                .min(commit.saturating_add(7 * 86_400_000))
                / 1000;
            if until > now {
                deadline = Some(until.max(deadline.unwrap_or(0)))
            }
        }
        Ok(deadline)
    }

    fn open_store(&self, now: f64) -> Result<ContinuationStore, ResumeError> {
        ContinuationStore::open(&self.store_dir, now)
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn find_row(store: &ContinuationStore, thread_id: &str) -> Option<Json> {
        store
            .work_rows()
            .into_iter()
            .find(|item| item.str_at("thread_id") == Some(thread_id))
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

    fn commit_row(
        &self,
        store: &mut ContinuationStore,
        thread_id: &str,
        expected_revision: &str,
        expected_claim: Option<&str>,
        changes: Json,
    ) -> Result<Option<Json>, ResumeError> {
        let now = self.clock.now_unix() as f64;
        if store.blocked {
            return Err(ResumeError::new(
                "continuation_blocked",
                "continuation storage",
            ));
        }
        store
            .transaction(now, |store| {
                let mut live = Self::find_row(store, thread_id);
                let Some(live_row) = live.as_mut() else {
                    return Ok(None);
                };
                if live_row.str_at("revision") != Some(expected_revision) {
                    return Ok(None);
                }
                if let Some(claim) = expected_claim {
                    if live_row.str_at("claim") != Some(claim) {
                        return Ok(None);
                    }
                }
                stamp_json(live_row, &changes, now);
                let updated = live_row.clone();
                Self::replace_work_row(store, thread_id, updated.clone());
                Ok(Some(updated))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn abort_claim(
        &self,
        store: &mut ContinuationStore,
        thread_id: &str,
        revision: &str,
        claim: &str,
        reason: &str,
        delegated: bool,
    ) -> Result<Option<Json>, ResumeError> {
        let now = self.clock.now_unix() as f64;
        if store.blocked {
            return Err(ResumeError::new(
                "continuation_blocked",
                "continuation storage",
            ));
        }
        store
            .transaction(now, |store| {
                let mut live = Self::find_row(store, thread_id);
                let Some(live_row) = live.as_mut() else {
                    return Ok(None);
                };
                if live_row.str_at("revision") != Some(revision)
                    || live_row.str_at("claim") != Some(claim)
                {
                    return Ok(None);
                }
                let aborted = store.append(
                    live_row,
                    AppendMode::Abort {
                        reason: Some(reason.to_owned()),
                    },
                    now,
                )?;
                if !aborted {
                    return Ok(None);
                }
                let mut changes = if delegated {
                    delegated_changes()
                } else {
                    Json::object([
                        (
                            "state",
                            Json::from(if reason == "orca_dispatch_ended" {
                                "skipped"
                            } else {
                                "blocked"
                            }),
                        ),
                        ("reason", Json::from(reason)),
                        ("note", Json::from(note(reason).unwrap_or("发送条件已变化"))),
                    ])
                };
                if matches!(
                    reason,
                    "orca_runtime_pending" | "orca_account_pending" | "orca_native_pending"
                ) && !live_row.get("request_id").is_some_and(Json::truthy)
                {
                    changes.set("state", Json::from("queued"));
                    changes.set("note", Json::from("等待 Orca 完成账号和进程切换"));
                    changes.set("wake_at", Json::Float(now + 15.0));
                    if let Some(Json::Array(chain)) = live_row.get_mut("chain") {
                        chain.pop();
                    }
                }
                changes.set("claim", Json::Null);
                changes.set("retry_until", Json::Int(0));
                stamp_json(live_row, &changes, now);
                let updated = live_row.clone();
                Self::replace_work_row(store, thread_id, updated.clone());
                Ok(Some(updated))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn switched_bot(row: &Json, binding: &SubmissionBinding) -> bool {
        (matches!(
            binding.role.as_str(),
            "local_bot_home" | "bot_thread" | "external_bot_thread"
        ) || binding.role == "ordinary_chat" && row.bool_at("unified_orca") == Some(true))
            && (row.get("commit_fence").is_some()
                || row.str_at("failure_kind") == Some("usage_limit"))
    }

    // Accepted work under the same lease proves that it was already in use
    // before the switch. Require matching exit evidence on every read.
    fn retired_origin(
        b: &SubmissionBinding,
        switches: &[nx_continuation::SwitchFact],
        data: &Json,
    ) -> bool {
        if data
            .get("switches")
            .and_then(Json::as_array)
            .is_none_or(|raw| raw.len() != switches.len())
            || switches
                .windows(2)
                .any(|w| w[0].commit_fence >= w[1].commit_fence)
        {
            return false;
        }
        let Some(last) = switches.last() else {
            return false;
        };
        let (Some(first), Some(submitted)) = (b.first_submission_ms, b.submitted_ms) else {
            return false;
        };
        if first <= 1_000_000_000_000
            || submitted < first
            || submitted >= last.commit_fence
            || switches
                .iter()
                .any(|f| f.commit_fence == first || f.commit_fence == submitted)
        {
            return false;
        }
        let Some(pos) = switches.iter().position(|f| f.commit_fence > first) else {
            return false;
        };
        let chain = &switches[pos..];
        if chain[0].origin == last.target
            || chain
                .iter()
                .any(|f| !f.enabled || f.operation_id.is_empty())
            || chain.windows(2).any(|w| {
                w[0].commit_fence >= w[1].commit_fence
                    || w[0].target != w[1].origin
                    || w[0].target_auth_sha.is_empty()
                    || w[0].target_auth_sha != w[1].origin_auth_sha
            })
        {
            return false;
        }
        b.system_route
            && b.unreconciled == Some(false)
            && b.fence > 0
            && b.claim_status.as_deref() == Some("released")
            && b.retired_owner == Some(b.fence)
            && b.runtime_fence.is_some_and(|n| n > b.fence)
            && b.launched_fence == Some(b.fence)
    }

    // Orca can keep an idle app-server until the next normal admission.
    // Only the exact journal-proven limit cut may request that handoff.
    // Successful delivery still requires a new process after the commit.
    fn handoff_on_send(row: &Json, b: &SubmissionBinding) -> bool {
        let (Some(saved), Some(start), Some(commit), Some(submitted)) = (
            row.get("prior_orca_owner"),
            b.owner_start_ms,
            row.int_at("commit_fence"),
            b.submitted_ms,
        ) else {
            return false;
        };
        b.role == "local_bot_home"
            && b.latest_submission
            && b.system_route
            && !b.provider_change_pending
            && b.claim_status.as_deref() == Some("live")
            && b.unreconciled == Some(false)
            && b.runtime_fence == Some(b.fence)
            && b.launched_fence == Some(b.fence)
            && b.fence > 0
            && start <= submitted
            && submitted < commit
            && row.bool_at("require_target_owner") == Some(true)
            && row.str_at("failure_kind") == Some("usage_limit")
            && row.str_at("orca_turn_item").is_some_and(|v| !v.is_empty())
            && row.int_at("orca_reset_ms").is_some_and(|ms| ms > commit)
            && saved == &Self::owner_snapshot(row, b, start, commit)
    }

    fn check_runtime(row: &Json, binding: &SubmissionBinding) -> Result<(), ResumeError> {
        if binding.provider_change_pending {
            return Err(ResumeError::new(
                "orca_provider_changed",
                "Orca 下一条消息已选择其他模型",
            ));
        }
        if !Self::switched_bot(row, binding) {
            return Ok(());
        }
        let commit = row
            .int_at("commit_fence")
            .filter(|v| *v > 0)
            .ok_or_else(|| ResumeError::new("credentials_changed", "未确认切换时间"))?;
        if !binding.latest_submission || !binding.system_route || binding.fence <= 0 {
            return Err(ResumeError::new("source_changed", "会话或账号归属已变化"));
        }
        if Self::handoff_on_send(row, binding) {
            return Ok(());
        }
        let fresh = match (binding.claim_status.as_deref(), binding.runtime_fence) {
            (Some("released"), Some(n)) => {
                n > binding.fence
                    && binding.retired_owner == Some(binding.fence)
                    && binding.launched_fence == Some(binding.fence)
            }
            (Some("live"), Some(n)) => {
                n > binding.fence
                    && binding.launched_fence == Some(n)
                    && binding.owner_start_ms.is_some_and(|start| start > commit)
            }
            _ => false,
        };
        if !fresh || binding.unreconciled != Some(false) {
            return Err(ResumeError::new(
                "orca_runtime_pending",
                "等待 Orca 释放切号前的会话进程",
            ));
        }
        Ok(())
    }

    fn check_idle_bot(&self, row: &Json, binding: &SubmissionBinding) -> Result<(), ResumeError> {
        if Self::switched_bot(row, binding) {
            if row.str_at("failure_kind") == Some("usage_limit") {
                let cut = self
                    .reader
                    .usage_limit_cut(
                        &binding.session_id,
                        &binding.epoch,
                        row.str_at("thread_id").unwrap_or(""),
                        row.str_at("turn_id").unwrap_or(""),
                        Some(binding.fence),
                    )
                    .map_err(|e| ResumeError::new(e.reason_code(), "无法确认原始限额轮次"))?;
                if binding.cancelled_turn.as_deref() == Some(&cut.turn_item_id)
                    || row
                        .str_at("orca_turn_item")
                        .is_some_and(|id| id != cut.turn_item_id)
                    || row
                        .int_at("orca_reset_ms")
                        .is_some_and(|ms| ms != cut.resets_at_ms)
                    || cut.resets_at_ms <= self.clock.now_unix() * 1000
                {
                    return Err(ResumeError::new(
                        "source_changed",
                        "原限额已解除或接续已取消",
                    ));
                }
                if binding.native_continue_pending
                    && binding
                        .native_turn
                        .as_deref()
                        .is_none_or(|id| id == cut.turn_item_id)
                {
                    return Err(ResumeError::new("orca_native_pending", "Orca 已安排接续"));
                }
            }
            self.reader
                .idle_journal(
                    &binding.session_id,
                    &binding.epoch,
                    row,
                    binding.fence,
                    false,
                )
                .map_err(|error| {
                    ResumeError::new(error.reason_code(), "Orca 会话有新输入或尚未空闲")
                })?;
        }
        Ok(())
    }

    fn check_host(&self, row: &Json, binding: &SubmissionBinding) -> Result<(), ResumeError> {
        Self::check_runtime(row, binding)?;
        let facts = if Self::switched_bot(row, binding) {
            Some(
                nx_vault::credential::credential_facts(&self.codex_home.join("auth.json"))
                    .ok_or_else(|| ResumeError::new("credentials_changed", "未确认目标凭据"))?,
            )
        } else {
            None
        };
        verify_host_account_list(self.runner, facts.as_ref())?;
        Ok(())
    }

    fn check_credential(&self, row: &Json) -> Result<(), ResumeError> {
        let target = row.str_at("target");
        let Some(target) = target.filter(|value| !value.is_empty()) else {
            return Ok(());
        };
        let facts = nx_vault::credential::credential_facts(&self.codex_home.join("auth.json"));
        let Some(facts) = facts else {
            return Err(ResumeError::new("credentials_changed", "未确认目标身份"));
        };
        if let Some(expected) = row.str_at("target_auth_sha") {
            if facts.digest != expected {
                return Err(ResumeError::new("credentials_changed", "发送条件已变化"));
            }
        }
        if facts
            .email
            .as_deref()
            .is_none_or(|email| !email.eq_ignore_ascii_case(target))
        {
            return Err(ResumeError::new("credentials_changed", "发送条件已变化"));
        }
        Ok(())
    }

    fn check_guard(
        &self,
        row: &Json,
        store: &ContinuationStore,
        binding: &SubmissionBinding,
    ) -> Result<(), ResumeError> {
        let facts = nx_vault::credential::credential_facts(&self.codex_home.join("auth.json"));
        let current = facts.as_ref().and_then(|value| value.email.as_deref());
        let switches = nx_continuation::SwitchFact::from_switches(&store.data);
        let mut verified;
        let row = if Self::switched_bot(row, binding)
            && row.int_at("retired_orca_fence") == Some(binding.fence)
            && row.str_at("retired_orca_session") == Some(&binding.session_id)
            && row.str_at("retired_orca_epoch") == Some(&binding.epoch)
            && Self::retired_origin(binding, &switches, &store.data)
        {
            verified = row.clone();
            verified.set("require_target_owner", Json::Bool(false));
            &verified
        } else {
            row
        };
        let evidence = if row.get("require_target_owner").is_some_and(Json::truthy) {
            // Old-process attribution and permission to launch are different
            // observations. Retain the former only for this exact submission.
            let saved = row.get("prior_orca_owner").filter(|p| {
                Self::switched_bot(row, binding)
                    && p.str_at("session") == Some(binding.session_id.as_str())
                    && p.str_at("epoch") == Some(binding.epoch.as_str())
                    && p.str_at("turn") == row.str_at("turn_id")
                    && p.int_at("fence") == Some(binding.fence)
                    && p.int_at("commit") == row.int_at("commit_fence")
            });
            if let Some(p) = saved {
                Some(nx_continuation::switch::OwnerEvidence {
                    dispatch_fence: p.int_at("fence"),
                    runtime: p.int_at("runtime"),
                    claim_status: p.str_at("claim").map(str::to_owned),
                    unreconciled: p.bool_at("unreconciled"),
                    owner_start_ms: p.int_at("start"),
                    launched_fence: p.int_at("launch"),
                    launched_route: p.str_at("route").map(str::to_owned),
                    auth_mtime_ms: p.int_at("commit"),
                })
            } else {
                self.reader
                    .owner_evidence(&self.codex_home, row)
                    .ok()
                    .flatten()
            }
        } else {
            None
        };
        dispatch_fence_guard_with_evidence(
            row,
            facts.as_ref(),
            current,
            &switches,
            evidence.as_ref(),
        )
        .map_err(|failure| ResumeError::new(&failure.code(), failure.to_string()))
    }

    fn owner_snapshot(row: &Json, binding: &SubmissionBinding, start: i64, commit: i64) -> Json {
        Json::object([
            ("session", Json::from(&binding.session_id)),
            ("epoch", Json::from(&binding.epoch)),
            ("turn", Json::from(row.str_at("turn_id").unwrap_or(""))),
            ("fence", Json::Int(binding.fence)),
            ("runtime", Json::Int(binding.fence)),
            ("claim", Json::from("live")),
            ("unreconciled", Json::Bool(false)),
            ("start", Json::Int(start)),
            ("launch", Json::Int(binding.fence)),
            ("route", Json::from("system")),
            ("commit", Json::Int(commit)),
        ])
    }

    fn wait_for_host(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        error: &ResumeError,
        now: f64,
    ) -> Result<DispatchOutcome, ResumeError> {
        if row.str_at("reason") == Some(error.code.as_str())
            && (row.bool_at("require_target_owner") != Some(true)
                || row.get("prior_orca_owner").is_some())
        {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: error.code.clone(),
            }));
        }
        let mut changes = Json::object([
            ("reason", Json::from(&error.code)),
            ("note", Json::from(&error.message)),
            ("wake_at", Json::Float(now + 15.0)),
        ]);
        if error.code == "orca_runtime_pending"
            && row.bool_at("require_target_owner") == Some(true)
            && row.get("prior_orca_owner").is_none()
        {
            let binding = self
                .reader
                .submission_binding(
                    row.str_at("thread_id").unwrap_or(""),
                    row.str_at("turn_id").unwrap_or(""),
                    None,
                    Some(&self.codex_home),
                )
                .map_err(map_read_error)?;
            if binding.system_route
                && binding.latest_submission
                && binding.claim_status.as_deref() == Some("live")
                && binding.runtime_fence == Some(binding.fence)
                && binding.launched_fence == Some(binding.fence)
                && binding.unreconciled == Some(false)
                && Self::switched_bot(row, &binding)
            {
                if let (Some(start), Some(commit)) =
                    (binding.owner_start_ms, row.int_at("commit_fence"))
                {
                    self.check_guard(row, store, &binding)?;
                    changes.set(
                        "prior_orca_owner",
                        Self::owner_snapshot(row, &binding, start, commit),
                    );
                }
            }
        }
        let mut outcome = DispatchOutcome::new(DispatchStatus::Blocked {
            reason: error.code.clone(),
        });
        outcome.row = self.commit_row(
            store,
            row.str_at("thread_id").unwrap_or(""),
            row.str_at("revision").unwrap_or(""),
            None,
            changes,
        )?;
        Ok(outcome)
    }

    fn preflight(
        &self,
        row: &Json,
        options: &ResumeDispatchOptions,
    ) -> Result<SubmissionBinding, ResumeError> {
        if !options.enabled {
            return Err(ResumeError::new("continuation_disabled", "未启用本次接续"));
        }
        if options.blocked {
            return Err(ResumeError::new(
                "recovery_needed",
                "账号操作尚未完成或需要恢复",
            ));
        }

        let thread_id = row.str_at("thread_id").unwrap_or("");
        let turn_id = row.str_at("turn_id").unwrap_or("");
        if !valid_thread_id(thread_id) || turn_id.is_empty() {
            return Err(ResumeError::new("orca_no_binding", "任务编号不合法"));
        }
        let binding = self
            .reader
            .submission_binding(
                thread_id,
                turn_id,
                row.str_at("orca_role"),
                Some(&self.codex_home),
            )
            .map_err(map_read_error)?;
        let decision = classify_ownership(Some("orca"), Some(&binding.role));
        if decision.ownership == Ownership::TerminatedDispatch {
            return Err(ResumeError::new("orca_dispatch_ended", "Orca 派工已结束"));
        }
        if decision.is_unknown() || binding.role == "unknown" {
            return Err(ResumeError::new(
                "orca_dispatch_unknown",
                "未确认 Orca 派工结构",
            ));
        }
        if decision.ownership == Ownership::OrcaNative {
            return Err(ResumeError::new("owned_by_orca_native", "由 Orca 管理"));
        }
        if binding.asleep {
            return Err(ResumeError::new(
                "orca_sleeping",
                "Orca 工作区已睡眠，等待唤醒",
            ));
        }
        if let Some(explicit) = row.str_at("orca_role").filter(|value| !value.is_empty()) {
            if explicit != binding.role {
                return Err(ResumeError::new("source_changed", "任务来源已变化"));
            }
        }
        self.check_idle_bot(row, &binding)?;
        Self::check_runtime(row, &binding)?;
        verify_capabilities_schema(self.runner)?;
        self.check_host(row, &binding)?;
        self.check_credential(row)?;
        verify_chat_placement(
            self.runner,
            &binding,
            self.unified && binding.role == "ordinary_chat",
        )?;
        self.check_idle_bot(row, &binding)?;
        Ok(binding)
    }

    fn after_claim_recheck(
        &self,
        row: &Json,
        before: &SubmissionBinding,
    ) -> Result<(), ResumeError> {
        self.final_binding_check(row, before)?;
        self.check_host(row, before)?;
        let placement = verify_chat_placement(
            self.runner,
            before,
            self.unified && before.role == "ordinary_chat",
        )?;
        if placement.state != "done" {
            return Err(ResumeError::new(
                "orca_state_pending",
                "等待 Orca 会话转为空闲",
            ));
        }
        self.check_idle_bot(row, before)?;
        self.final_binding_check(row, before)
    }

    fn final_binding_check(
        &self,
        row: &Json,
        before: &SubmissionBinding,
    ) -> Result<(), ResumeError> {
        let thread_id = row.str_at("thread_id").unwrap_or("");
        let turn_id = row.str_at("turn_id").unwrap_or("");
        let after = self
            .reader
            .submission_binding(
                thread_id,
                turn_id,
                row.str_at("orca_role"),
                Some(&self.codex_home),
            )
            .map_err(map_read_error)?;
        let decision = classify_ownership(Some("orca"), Some(&after.role));
        if decision.ownership == Ownership::TerminatedDispatch {
            return Err(ResumeError::new("orca_dispatch_ended", "Orca 派工已结束"));
        }
        if decision.is_unknown() || after.role == "unknown" {
            return Err(ResumeError::new(
                "orca_dispatch_unknown",
                "未确认 Orca 派工结构",
            ));
        }
        if decision.ownership == Ownership::OrcaNative {
            return Err(ResumeError::new("owned_by_orca_native", "由 Orca 管理"));
        }
        if after.asleep {
            return Err(ResumeError::new(
                "orca_sleeping",
                "Orca 工作区已睡眠，等待唤醒",
            ));
        }
        if after.session_id != before.session_id
            || after.epoch != before.epoch
            || after.role != before.role
            || after.fence != before.fence
        {
            return Err(ResumeError::new("source_changed", "任务来源已变化"));
        }
        Self::check_runtime(row, &after)?;
        self.check_credential(row)?;
        self.check_idle_bot(row, &after)?;
        Ok(())
    }

    fn claim(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        now: f64,
        verify_new_owner: bool,
    ) -> Result<Option<(Json, String)>, ResumeError> {
        if store.blocked {
            return Err(ResumeError::new(
                "continuation_blocked",
                "continuation storage",
            ));
        }
        let thread_id = row.str_at("thread_id").unwrap_or("").to_owned();
        let revision = row.str_at("revision").unwrap_or("").to_owned();
        store
            .transaction(now, |store| {
                let mut live = Self::find_row(store, &thread_id);
                let Some(live_row) = live.as_mut() else {
                    return Ok(None);
                };
                if live_row.str_at("revision") != Some(revision.as_str())
                    || live_row.get("hidden").is_some_and(Json::truthy)
                    || live_row.str_at("state") != Some("queued")
                    || live_row.get("claim").is_some_and(Json::truthy)
                {
                    return Ok(None);
                }
                if store.consumed(live_row) {
                    block_duplicate_claim(live_row, now);
                    let updated = live_row.clone();
                    Self::replace_work_row(store, &thread_id, updated);
                    return Ok(None);
                }
                if !store.append(live_row, AppendMode::Claim, now)? {
                    block_duplicate_claim(live_row, now);
                    let updated = live_row.clone();
                    Self::replace_work_row(store, &thread_id, updated);
                    return Ok(None);
                }
                let claim = live_row.str_at("claim").unwrap_or("").to_owned();
                let mut chain: Vec<Json> = live_row
                    .get("chain")
                    .and_then(Json::as_array)
                    .map(<[Json]>::to_vec)
                    .unwrap_or_default();
                let failure_kind = live_row.str_at("failure_kind").unwrap_or("").to_owned();
                chain.push(Json::from(failure_kind));
                let changes = Json::object([
                    ("state", Json::from("sending")),
                    ("verify_new_owner", verify_new_owner.into()),
                    ("reason", Json::Null),
                    ("channel", Json::from("orca")),
                    ("occupied_at", Json::Float(now)),
                    ("chain", Json::Array(chain)),
                    ("note", Json::from("正在发送")),
                ]);
                stamp_json(live_row, &changes, now);
                let updated = live_row.clone();
                Self::replace_work_row(store, &thread_id, updated.clone());
                Ok(Some((updated, claim)))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn parse_send_receipt(
        result: &Json,
        binding: &SubmissionBinding,
        retry_request: Option<&str>,
    ) -> Result<Json, ResumeError> {
        let invalid = || ResumeError::new("orca_unconfirmed", "未确认 Orca 发送回执");
        if result.str_at("status") != Some("accepted") {
            return Err(invalid());
        }
        let receipt = result.get("receipt").ok_or_else(invalid)?;
        if receipt.str_at("kind") != Some("chat")
            || receipt.str_at("orcaSessionId") != Some(binding.session_id.as_str())
        {
            return Err(invalid());
        }
        let chat = receipt.get("chat").ok_or_else(invalid)?;
        if chat.str_at("sessionId") != Some(binding.session_id.as_str())
            || chat.str_at("epoch") != Some(binding.epoch.as_str())
        {
            return Err(invalid());
        }
        let request_id = receipt
            .str_at("requestId")
            .filter(|value| {
                !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
            })
            .ok_or_else(invalid)?;
        let operation = chat
            .str_at("operationId")
            .filter(|value| {
                !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
            })
            .ok_or_else(invalid)?;
        if let Some(expected) = retry_request {
            if request_id != expected {
                return Err(invalid());
            }
        }
        let delivery = receipt.str_at("delivery").ok_or_else(invalid)?;
        if !matches!(delivery, "admitted_submitted" | "admitted_queued") {
            return Err(invalid());
        }
        Ok(Json::object([
            (
                "binding",
                Json::object([
                    ("session_id", Json::from(&binding.session_id)),
                    ("epoch", Json::from(&binding.epoch)),
                    ("fence", Json::Int(binding.fence)),
                ]),
            ),
            ("operation", Json::from(operation)),
            ("request", Json::from(request_id)),
            ("queued", Json::Bool(delivery == "admitted_queued")),
        ]))
    }

    fn observe_receipt(
        &self,
        binding: &SubmissionBinding,
        row: &Json,
        receipt: &Json,
    ) -> Result<ReceiptObservation, ResumeError> {
        let operation = receipt.str_at("operation").unwrap_or("");
        let queued = receipt.bool_at("queued") == Some(true);
        let evidence = self
            .reader
            .receipt_evidence(
                &binding.session_id,
                &binding.epoch,
                row.str_at("thread_id").unwrap_or(""),
                operation,
                queued,
            )
            .map_err(map_read_error)?;
        if evidence.other_provider {
            return Ok(ReceiptObservation::Sent);
        }
        if evidence.withdrawn {
            return Ok(ReceiptObservation::Revoked("orca_cancelled".to_owned()));
        }
        if queued {
            return Ok(ReceiptObservation::Sent);
        }
        let mask = |reason: &str| ReceiptObservation::Failed(reason.to_owned());
        match (&evidence, evidence.turn_id.as_deref(), evidence.fence) {
            (_, Some(turn), Some(fence)) => {
                if !valid_thread_id(turn) || row.str_at("turn_id") == Some(turn) {
                    return Ok(mask("orca_turn_not_latest"));
                }
                if let Some(runtime) = binding.runtime_fence {
                    if fence < runtime {
                        return Ok(mask("orca_unconfirmed"));
                    }
                }
                if binding.claim_status.as_deref() == Some("released")
                    && binding
                        .runtime_fence
                        .is_some_and(|runtime| fence <= runtime)
                {
                    return Ok(mask("orca_unconfirmed"));
                }
                let owner = self
                    .reader
                    .owner_evidence(
                        &self.codex_home,
                        &Json::object([
                            (
                                "thread_id",
                                Json::from(row.str_at("thread_id").unwrap_or("")),
                            ),
                            ("turn_id", Json::from(turn)),
                        ]),
                    )
                    .ok()
                    .flatten();
                let owner_ok = owner.is_some_and(|evidence| {
                    evidence.dispatch_fence == Some(fence)
                        && evidence.runtime.is_some_and(|value| value > 0)
                        && evidence.unreconciled == Some(false)
                        && matches!(evidence.claim_status.as_deref(), Some("live" | "released"))
                });
                if !owner_ok {
                    return Ok(mask("orca_no_death_evidence"));
                }
                Ok(ReceiptObservation::Done(turn.to_owned()))
            }
            _ => {
                if evidence.consumed {
                    Ok(mask("orca_unconfirmed"))
                } else {
                    Ok(ReceiptObservation::Sent)
                }
            }
        }
    }

    fn finish_sent(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        binding: &SubmissionBinding,
        receipt: Json,
        claimed_claim: &str,
    ) -> Result<DispatchOutcome, ResumeError> {
        let queued = receipt.bool_at("queued") == Some(true);
        let needs_handoff =
            row.bool_at("verify_new_owner") == Some(true) || Self::handoff_on_send(row, binding);
        let sent_changes = Json::object([
            ("state", Json::from("sent")),
            ("verify_new_owner", needs_handoff.into()),
            (
                "note",
                Json::from(if queued {
                    "排队中"
                } else {
                    "已受理，等待启动"
                }),
            ),
            ("reason", Json::Null),
            ("receipt", receipt.clone()),
            (
                "request_id",
                receipt.get("request").cloned().unwrap_or(Json::Null),
            ),
            ("unresolved", Json::Bool(false)),
        ]);
        let Some(sent_row) = self.commit_row(
            store,
            row.str_at("thread_id").unwrap_or(""),
            row.str_at("revision").unwrap_or(""),
            Some(claimed_claim),
            sent_changes,
        )?
        else {
            let mut outcome = DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            });
            outcome.request_id = receipt.str_at("request").map(str::to_owned);
            outcome.receipt = Some(receipt);
            return Ok(outcome);
        };
        // Use the delayed receipt path for host-driven handoffs. An
        // immediate CLI acceptance says nothing about the new owner.
        if needs_handoff {
            let mut result = DispatchOutcome::new(DispatchStatus::Sent { queued });
            result.request_id = receipt.str_at("request").map(str::to_owned);
            result.receipt = Some(receipt);
            result.row = Some(sent_row);
            return Ok(result);
        }
        match self.observe_receipt(binding, &sent_row, &receipt)? {
            ReceiptObservation::Done(turn) => {
                let done_changes = Json::object([
                    ("state", Json::from("done")),
                    ("linked", Json::from(&turn)),
                    ("unresolved", Json::Bool(false)),
                    ("reason", Json::Null),
                    ("note", Json::from("已在 Orca 接续")),
                ]);
                let Some(done_row) = self.commit_row(
                    store,
                    row.str_at("thread_id").unwrap_or(""),
                    sent_row.str_at("revision").unwrap_or(""),
                    Some(claimed_claim),
                    done_changes,
                )?
                else {
                    return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                        reason: "stale".to_owned(),
                    }));
                };
                let mut outcome = DispatchOutcome::new(DispatchStatus::Done { linked_turn: turn });
                outcome.request_id = receipt.str_at("request").map(str::to_owned);
                outcome.receipt = Some(receipt);
                outcome.row = Some(done_row);
                Ok(outcome)
            }
            ReceiptObservation::Sent => {
                let mut outcome = DispatchOutcome::new(DispatchStatus::Sent { queued });
                outcome.request_id = receipt.str_at("request").map(str::to_owned);
                outcome.receipt = Some(receipt);
                outcome.row = Some(sent_row);
                Ok(outcome)
            }
            ReceiptObservation::Revoked(reason) | ReceiptObservation::Failed(reason) => {
                let changes = Json::object([
                    ("state", Json::from("failed")),
                    ("reason", Json::from(reason.clone())),
                    (
                        "note",
                        Json::from(note(&reason).unwrap_or("发送结果待核实")),
                    ),
                    ("unresolved", Json::Bool(true)),
                    ("receipt", receipt.clone()),
                ]);
                let failed = self.commit_row(
                    store,
                    row.str_at("thread_id").unwrap_or(""),
                    sent_row.str_at("revision").unwrap_or(""),
                    Some(claimed_claim),
                    changes,
                )?;
                let mut outcome = DispatchOutcome::new(DispatchStatus::Failed {
                    reason: reason.clone(),
                });
                outcome.request_id = receipt.str_at("request").map(str::to_owned);
                outcome.receipt = Some(receipt);
                outcome.row = failed;
                Ok(outcome)
            }
        }
    }

    pub fn dispatch(
        &self,
        input: &Json,
        message: &str,
        options: &ResumeDispatchOptions,
    ) -> Result<DispatchOutcome, ResumeError> {
        if !valid_message(message) {
            return Err(ResumeError::new("invalid_message", "请检查接续消息"));
        }
        let now = self.clock.now_unix() as f64;
        let thread_id = input.str_at("thread_id").unwrap_or("").to_owned();
        if !valid_thread_id(&thread_id) {
            return Err(ResumeError::new("orca_no_binding", "任务编号不合法"));
        }
        let mut store = self.open_store(now)?;
        if store.blocked {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "continuation_blocked".to_owned(),
            }));
        }
        let Some(row) = Self::find_row(&store, &thread_id) else {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        };
        let expected_revision = input.str_at("revision").unwrap_or("").to_owned();
        if !expected_revision.is_empty()
            && row.str_at("revision") != Some(expected_revision.as_str())
        {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        }
        if row.get("hidden").is_some_and(Json::truthy) {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        }
        if options.blocked {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "recovery_needed".to_owned(),
            }));
        }
        if !options.enabled {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "continuation_disabled".to_owned(),
            }));
        }
        // Unknown admission is tracked by its original request id; never
        // create a fresh send for a row that already recorded one.
        if let Some(request_id) = row
            .str_at("request_id")
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
        {
            if !options.replay_unknown {
                let mut outcome = DispatchOutcome::new(DispatchStatus::UnknownAdmission {
                    request_id: request_id.clone(),
                });
                outcome.request_id = Some(request_id);
                return Ok(outcome);
            }
            return self.dispatch_replay(&mut store, &row, message, &request_id, options);
        }
        if store.consumed(&row)
            || row.get("claim").is_some_and(Json::truthy)
            || row.str_at("state") != Some("queued")
        {
            return Ok(DispatchOutcome::new(DispatchStatus::AlreadyClaimed));
        }
        if row.number_at("wake_at").is_some_and(|wake| wake > now)
            && matches!(
                row.str_at("reason"),
                Some("orca_runtime_pending" | "orca_account_pending" | "orca_native_pending")
            )
        {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: row.str_at("reason").unwrap().to_owned(),
            }));
        }
        let binding = match self.preflight(&row, options) {
            Ok(binding) => binding,
            Err(error) => {
                if matches!(
                    error.code.as_str(),
                    "orca_runtime_pending" | "orca_account_pending" | "orca_native_pending"
                ) {
                    return self.wait_for_host(&mut store, &row, &error, now);
                }
                if error.code == "owned_by_orca_native" {
                    let changes = {
                        let mut changes = delegated_changes();
                        changes.set("orca_role", Json::from("structworker"));
                        changes
                    };
                    let _ = self.commit_row(
                        &mut store,
                        &thread_id,
                        row.str_at("revision").unwrap_or(""),
                        None,
                        changes,
                    )?;
                    return Ok(DispatchOutcome::new(DispatchStatus::Delegated));
                }
                if matches!(
                    error.code.as_str(),
                    "orca_dispatch_unknown"
                        | "orca_provider_changed"
                        | "orca_new_input"
                        | "user_stop"
                        | "orca_limit_unverified"
                        | "orca_submission_unverified"
                        | "orca_sleeping"
                        | "orca_state_pending"
                        | "source_changed"
                        | "credentials_changed"
                        | "external_managed"
                        | "orca_ambiguous_place"
                        | "orca_no_active_place"
                        | "orca_dispatch_ended"
                        | "orca_no_binding"
                ) {
                    let changes = Json::object([
                        (
                            "state",
                            Json::from(if error.code == "orca_dispatch_ended" {
                                "skipped"
                            } else {
                                "blocked"
                            }),
                        ),
                        ("reason", Json::from(error.code.clone())),
                        (
                            "note",
                            Json::from(note(&error.code).unwrap_or(&error.message)),
                        ),
                    ]);
                    let _ = self.commit_row(
                        &mut store,
                        &thread_id,
                        row.str_at("revision").unwrap_or(""),
                        None,
                        changes,
                    )?;
                    return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                        reason: error.code,
                    }));
                }
                return Err(error);
            }
        };
        if self.unified {
            return self.dispatch_unified(&mut store, &row, &binding, message);
        }
        let Some((claimed_row, claim)) =
            self.claim(&mut store, &row, now, Self::handoff_on_send(&row, &binding))?
        else {
            return Ok(DispatchOutcome::new(DispatchStatus::AlreadyClaimed));
        };
        if let Err(error) = self
            .check_guard(&claimed_row, &store, &binding)
            .and_then(|_| self.after_claim_recheck(&claimed_row, &binding))
        {
            let delegated = error.code == "owned_by_orca_native";
            let _ = self.abort_claim(
                &mut store,
                &thread_id,
                claimed_row.str_at("revision").unwrap_or(""),
                &claim,
                &error.code,
                delegated,
            )?;
            if delegated {
                return Ok(DispatchOutcome::new(DispatchStatus::Delegated));
            }
            return Ok(DispatchOutcome::new(DispatchStatus::Failed {
                reason: error.code,
            }));
        }
        if !self.claim_still_exact(&mut store, &claimed_row, &claim, now)? {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        }
        if Self::switched_bot(&claimed_row, &binding) {
            if let Err(error) = self.final_binding_check(&claimed_row, &binding) {
                self.abort_claim(
                    &mut store,
                    &thread_id,
                    claimed_row.str_at("revision").unwrap_or(""),
                    &claim,
                    &error.code,
                    false,
                )?;
                return Ok(DispatchOutcome::new(DispatchStatus::Failed {
                    reason: error.code,
                }));
            }
        }
        let args = [
            "agent".to_owned(),
            "send".to_owned(),
            format!("orca_session_id:{}", binding.session_id),
            message.to_owned(),
        ];
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let send = execute_cli(self.runner, &arg_refs);
        match send {
            Ok(result) => match Self::parse_send_receipt(&result, &binding, None) {
                Ok(receipt) => {
                    let claim = claim.clone();
                    self.finish_sent(&mut store, &claimed_row, &binding, receipt, &claim)
                }
                Err(error) => self.fail_send(&mut store, &claimed_row, &claim, &error.code, None),
            },
            Err(failure) => match failure.kind {
                CliFailureKind::NotSubmitted => {
                    self.abort_claim(
                        &mut store,
                        &thread_id,
                        claimed_row.str_at("revision").unwrap_or(""),
                        &claim,
                        "orca_account_pending",
                        false,
                    )?;
                    Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                        reason: "orca_account_pending".into(),
                    }))
                }
                CliFailureKind::AmbiguousAdmission => {
                    if let Some(request_id) = failure.request_id {
                        return self.fail_unknown_admission(
                            &mut store,
                            &claimed_row,
                            &claim,
                            &request_id,
                        );
                    }
                    self.fail_send(&mut store, &claimed_row, &claim, "orca_unconfirmed", None)
                }
                CliFailureKind::Unavailable => {
                    self.fail_send(&mut store, &claimed_row, &claim, "orca_cli_missing", None)
                }
                CliFailureKind::Timeout => {
                    self.fail_send(&mut store, &claimed_row, &claim, "orca_unavailable", None)
                }
                CliFailureKind::Failed => {
                    self.fail_send(&mut store, &claimed_row, &claim, "orca_unconfirmed", None)
                }
            },
        }
    }

    fn fail_send(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        claim: &str,
        reason: &str,
        request_id: Option<&str>,
    ) -> Result<DispatchOutcome, ResumeError> {
        let mut changes = Json::object([
            ("state", Json::from("failed")),
            ("reason", Json::from(reason)),
            ("note", Json::from(note(reason).unwrap_or("发送结果待核实"))),
            ("receipt", Json::Null),
            ("unresolved", Json::Bool(true)),
        ]);
        if let Some(request_id) = request_id {
            changes.set("request_id", Json::from(request_id));
        }
        let updated = self.commit_row(
            store,
            row.str_at("thread_id").unwrap_or(""),
            row.str_at("revision").unwrap_or(""),
            Some(claim),
            changes,
        )?;
        let mut outcome = DispatchOutcome::new(DispatchStatus::Failed {
            reason: reason.to_owned(),
        });
        outcome.request_id = request_id.map(str::to_owned);
        outcome.row = updated;
        Ok(outcome)
    }

    fn fail_unknown_admission(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        claim: &str,
        request_id: &str,
    ) -> Result<DispatchOutcome, ResumeError> {
        let changes = Json::object([
            ("state", Json::from("failed")),
            ("reason", Json::from("orca_unconfirmed")),
            ("note", Json::from("发送结果待核实")),
            ("receipt", Json::Null),
            ("unresolved", Json::Bool(true)),
            ("request_id", Json::from(request_id)),
        ]);
        let updated = self.commit_row(
            store,
            row.str_at("thread_id").unwrap_or(""),
            row.str_at("revision").unwrap_or(""),
            Some(claim),
            changes,
        )?;
        let mut outcome = DispatchOutcome::new(DispatchStatus::UnknownAdmission {
            request_id: request_id.to_owned(),
        });
        outcome.request_id = Some(request_id.to_owned());
        outcome.row = updated;
        Ok(outcome)
    }

    fn prepare_replay_claim(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        request_id: &str,
        now: f64,
    ) -> Result<Option<(Json, String)>, ResumeError> {
        if store.blocked {
            return Err(ResumeError::new(
                "continuation_blocked",
                "continuation storage",
            ));
        }
        let thread_id = row.str_at("thread_id").unwrap_or("").to_owned();
        let revision = row.str_at("revision").unwrap_or("").to_owned();
        let request_id = request_id.to_owned();
        store
            .transaction(now, |store| {
                let mut live = Self::find_row(store, &thread_id);
                let Some(live_row) = live.as_mut() else {
                    return Ok(None);
                };
                if live_row.str_at("revision") != Some(revision.as_str())
                    || live_row.str_at("request_id") != Some(request_id.as_str())
                    || live_row.get("hidden").is_some_and(Json::truthy)
                    || live_row.get("linked").is_some_and(Json::truthy)
                    || matches!(live_row.str_at("state"), Some("done" | "delegated"))
                {
                    return Ok(None);
                }
                if let Some(claim) = live_row
                    .str_at("claim")
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                {
                    if !store.has_claim(live_row) {
                        return Ok(None);
                    }
                    let verified = exact_ledger_claim(&store.ledger_path, live_row)
                        .map_err(ContinuationError::store)?;
                    if verified.as_deref() != Some(claim.as_str()) {
                        return Ok(None);
                    }
                    return Ok(Some((live_row.clone(), claim)));
                }
                if store.consumed(live_row) {
                    return Ok(None);
                }
                if !store.append(live_row, AppendMode::Claim, now)? {
                    return Ok(None);
                }
                let Some(claim) = live_row
                    .str_at("claim")
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                else {
                    return Ok(None);
                };
                let verified = exact_ledger_claim(&store.ledger_path, live_row)
                    .map_err(ContinuationError::store)?;
                if verified.as_deref() != Some(claim.as_str()) {
                    return Err(ContinuationError::store("ledger claim verification failed"));
                }
                let updated = live_row.clone();
                Self::replace_work_row(store, &thread_id, updated.clone());
                Ok(Some((updated, claim)))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn claim_still_exact(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        claim: &str,
        now: f64,
    ) -> Result<bool, ResumeError> {
        if store.blocked {
            return Err(ResumeError::new(
                "continuation_blocked",
                "continuation storage",
            ));
        }
        let thread_id = row.str_at("thread_id").unwrap_or("").to_owned();
        let revision = row.str_at("revision").unwrap_or("").to_owned();
        let claim = claim.to_owned();
        store
            .transaction(now, |store| {
                let Some(live) = Self::find_row(store, &thread_id) else {
                    return Ok(false);
                };
                if live.str_at("revision") != Some(revision.as_str())
                    || live.get("hidden").is_some_and(Json::truthy)
                    || live.get("linked").is_some_and(Json::truthy)
                    || live.str_at("claim") != Some(claim.as_str())
                {
                    return Ok(false);
                }
                let verified = exact_ledger_claim(&store.ledger_path, &live)
                    .map_err(ContinuationError::store)?;
                Ok(verified.as_deref() == Some(claim.as_str()))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
    }

    fn dispatch_replay(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
        message: &str,
        request_id: &str,
        options: &ResumeDispatchOptions,
    ) -> Result<DispatchOutcome, ResumeError> {
        if options.blocked {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "recovery_needed".to_owned(),
            }));
        }
        if !options.enabled {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "continuation_disabled".to_owned(),
            }));
        }
        let now = self.clock.now_unix() as f64;
        let Some((claimed_row, claim)) = self.prepare_replay_claim(store, row, request_id, now)?
        else {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        };
        let binding = match self.preflight(&claimed_row, options) {
            Ok(binding) => binding,
            Err(error) => {
                return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                    reason: error.code,
                }))
            }
        };
        if let Err(error) = self
            .check_guard(&claimed_row, store, &binding)
            .and_then(|_| self.after_claim_recheck(&claimed_row, &binding))
        {
            let _ = self.abort_claim(
                store,
                claimed_row.str_at("thread_id").unwrap_or(""),
                claimed_row.str_at("revision").unwrap_or(""),
                &claim,
                &error.code,
                false,
            )?;
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: error.code,
            }));
        }
        if !self.claim_still_exact(store, &claimed_row, &claim, now)? {
            return Ok(DispatchOutcome::new(DispatchStatus::Blocked {
                reason: "stale".to_owned(),
            }));
        }
        let args = [
            "agent".to_owned(),
            "send".to_owned(),
            format!("orca_session_id:{}", binding.session_id),
            message.to_owned(),
            "--retry-request".to_owned(),
            request_id.to_owned(),
        ];
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match execute_cli(self.runner, &arg_refs) {
            Ok(result) => match Self::parse_send_receipt(&result, &binding, Some(request_id)) {
                Ok(receipt) => self.finish_sent(store, &claimed_row, &binding, receipt, &claim),
                Err(error) => {
                    self.fail_send(store, &claimed_row, &claim, &error.code, Some(request_id))
                }
            },
            Err(failure) => {
                if failure.kind == CliFailureKind::AmbiguousAdmission
                    && failure.request_id.as_deref() == Some(request_id)
                {
                    let mut outcome = DispatchOutcome::new(DispatchStatus::UnknownAdmission {
                        request_id: request_id.to_owned(),
                    });
                    outcome.request_id = Some(request_id.to_owned());
                    return Ok(outcome);
                }
                self.fail_send(
                    store,
                    &claimed_row,
                    &claim,
                    if failure.kind == CliFailureKind::Unavailable {
                        "orca_cli_missing"
                    } else {
                        "orca_unconfirmed"
                    },
                    Some(request_id),
                )
            }
        }
    }
}

enum ReceiptObservation {
    Done(String),
    Sent,
    Revoked(String),
    Failed(String),
}

#[cfg(windows)]
mod win_cli {
    use super::{base_cli_command, reap_child_bounded, CliFailure, OrcaCliCommand};
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;
    type FarProc = Option<unsafe extern "system" fn() -> isize>;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const MAX_CLI_CAPTURE_BYTES: usize = 1024 * 1024;
    const DRAIN_CHUNKS_PER_TICK: usize = 16;

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            info_class: i32,
            info: *mut c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const std::os::raw::c_char) -> FarProc;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn PeekNamedPipe(
            pipe: Handle,
            buffer: *mut c_void,
            size: u32,
            bytes_read: *mut u32,
            total_available: *mut u32,
            bytes_left: *mut u32,
        ) -> i32;
        fn ReadFile(
            file: Handle,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    struct WinJob(Handle);

    impl WinJob {
        fn create() -> Option<Self> {
            // SAFETY: unnamed job creation has no preconditions.
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Self(handle);
            // SAFETY: the zeroed POD structure matches the Win32 layout and
            // the handle is a live job object.
            let mut info: JobObjectExtendedLimitInformation = unsafe { std::mem::zeroed() };
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: info is valid for the declared size and job is live.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&mut info as *mut JobObjectExtendedLimitInformation).cast(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                return None;
            }
            Some(job)
        }

        fn assign(&self, process: Handle) -> bool {
            // SAFETY: process is the live owned handle from CreateProcessW.
            unsafe { AssignProcessToJobObject(self.0, process) != 0 }
        }

        fn terminate(&self) -> bool {
            // SAFETY: self.0 is a live job handle until Drop.
            unsafe { TerminateJobObject(self.0, 1) != 0 }
        }
    }

    impl Drop for WinJob {
        fn drop(&mut self) {
            // Closing the last handle with KILL_ON_JOB_CLOSE also terminates
            // any descendant still associated with the job.
            // SAFETY: self.0 is owned by this wrapper and closed once.
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Drain available bytes without blocking. Returns true once the pipe is
    /// closed (EOF) and false when more data may still arrive.
    fn drain_pipe(handle: Handle, buffer: &mut Vec<u8>) -> bool {
        for _ in 0..DRAIN_CHUNKS_PER_TICK {
            let mut available = 0u32;
            // SAFETY: handle is a live pipe handle owned by ChildStdout/Err.
            let ok = unsafe {
                PeekNamedPipe(
                    handle,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return true;
            }
            if available == 0 {
                return false;
            }
            let mut chunk = [0u8; 4096];
            let to_read = available.min(chunk.len() as u32);
            let mut read = 0u32;
            // SAFETY: chunk is valid writable storage and read is a local out.
            let ok = unsafe {
                ReadFile(
                    handle,
                    chunk.as_mut_ptr().cast(),
                    to_read,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                return true;
            }
            if buffer.len() < MAX_CLI_CAPTURE_BYTES {
                let keep = (MAX_CLI_CAPTURE_BYTES - buffer.len()).min(read as usize);
                buffer.extend_from_slice(&chunk[..keep]);
            }
        }
        false
    }

    /// `std::process::Command` exposes the spawned child's process handle via
    /// `AsRawHandle` but not its primary thread handle, so `ResumeThread` is
    /// unavailable. The child is spawned with `CREATE_SUSPENDED`, assigned to
    /// the Job Object, then resumed through ntdll's `NtResumeProcess` using
    /// that same owned process handle (never reopened by PID).
    fn resume_process(process: Handle) -> bool {
        let module_name: Vec<u16> = "ntdll.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: module_name is NUL-terminated; ntdll is a system DLL.
        let module = unsafe { LoadLibraryW(module_name.as_ptr()) };
        if module.is_null() {
            return false;
        }
        // SAFETY: module is live and symbol is NUL-terminated.
        let procedure = unsafe { GetProcAddress(module, c"NtResumeProcess".as_ptr()) };
        let resumed = if let Some(procedure) = procedure {
            // SAFETY: NtResumeProcess has this NTAPI signature.
            let resume: unsafe extern "system" fn(Handle) -> i32 =
                unsafe { std::mem::transmute(procedure) };
            // SAFETY: process is the live owned child process handle.
            unsafe { resume(process) == 0 }
        } else {
            false
        };
        // SAFETY: module is owned by this function and freed once.
        unsafe {
            let _ = FreeLibrary(module);
        }
        resumed
    }

    fn wait_owned_child(handle: Handle) -> bool {
        // The CreateProcessW child handle is owned by std::process::Child and
        // already carries SYNCHRONIZE; it is never reopened by PID.
        for _ in 0..2 {
            // SAFETY: handle is the live owned child handle and has SYNCHRONIZE.
            match unsafe { WaitForSingleObject(handle, 100) } {
                WAIT_OBJECT_0 => return true,
                WAIT_TIMEOUT => continue,
                WAIT_FAILED => return false,
                _ => return false,
            }
        }
        false
    }

    struct TreeCleanup {
        job_terminated: bool,
        child_waited: bool,
    }

    impl TreeCleanup {
        fn clean(&self) -> bool {
            self.job_terminated && self.child_waited
        }

        fn describe(&self) -> &'static str {
            match (self.job_terminated, self.child_waited) {
                (true, true) => "TerminateJobObject succeeded; child wait succeeded",
                (true, false) => "TerminateJobObject succeeded; child wait failed",
                (false, true) => {
                    "TerminateJobObject failed; descendant termination not confirmed"
                }
                (false, false) => {
                    "TerminateJobObject failed and child wait failed; descendant termination not confirmed"
                }
            }
        }
    }

    fn stop_owned_tree(
        job: &WinJob,
        child: &mut std::process::Child,
        child_handle: Handle,
    ) -> TreeCleanup {
        let job_terminated = job.terminate();
        if job_terminated {
            // TerminateJobObject returned success: the kernel Job Object has
            // terminated all assigned processes, including descendants.
        } else {
            // TerminateJobObject failed: descendant termination is NOT
            // confirmed; only the direct owned Child handle is killed below.
        }
        let _ = child.kill();
        let waited = wait_owned_child(child_handle);
        reap_child_bounded(child);
        TreeCleanup {
            job_terminated,
            child_waited: waited,
        }
    }

    fn abort_suspended_child(job: &WinJob, child: &mut std::process::Child, child_handle: Handle) {
        let _ = job.terminate();
        let _ = child.kill();
        let _ = wait_owned_child(child_handle);
        reap_child_bounded(child);
    }

    pub fn run(plan: &OrcaCliCommand) -> Result<(Vec<u8>, bool, Option<&'static str>), CliFailure> {
        let Some(job) = WinJob::create() else {
            // Never spawn a child without kernel-owned job containment.
            return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
        };
        let mut command = base_cli_command(plan);
        // Spawn suspended so the Job Object is assigned before the child runs
        // any code. std::process::Command does not expose the primary thread
        // handle, so resume_process uses NtResumeProcess on the owned process
        // handle instead of ResumeThread.
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = command
            .spawn()
            .map_err(|_| CliFailure::unavailable("Orca 账号接口暂不可用"))?;
        let child_handle = child.as_raw_handle() as Handle;
        if !job.assign(child_handle) {
            abort_suspended_child(&job, &mut child, child_handle);
            return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
        }
        if !resume_process(child_handle) {
            abort_suspended_child(&job, &mut child, child_handle);
            return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_handle = stdout
            .as_ref()
            .map(|stream| stream.as_raw_handle() as Handle);
        let stderr_handle = stderr
            .as_ref()
            .map(|stream| stream.as_raw_handle() as Handle);
        let mut output = Vec::new();
        let mut error_output = Vec::new();
        let mut stdout_eof = stdout_handle.is_none();
        let mut stderr_eof = stderr_handle.is_none();
        let mut child_exited = false;
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
        let mut timed_out = false;
        let mut cleanup_note: Option<&'static str> = None;
        loop {
            if !stdout_eof {
                if let Some(handle) = stdout_handle {
                    stdout_eof = drain_pipe(handle, &mut output);
                }
            }
            if !stderr_eof {
                if let Some(handle) = stderr_handle {
                    stderr_eof = drain_pipe(handle, &mut error_output);
                }
            }
            if !child_exited {
                match child.try_wait() {
                    Ok(Some(_)) => child_exited = true,
                    Ok(None) => {}
                    Err(_) => {
                        let cleanup = stop_owned_tree(&job, &mut child, child_handle);
                        if !cleanup.clean() {
                            let _ = job.terminate();
                            return Err(CliFailure::unavailable(format!(
                                "Orca 账号接口暂不可用: {}",
                                cleanup.describe()
                            )));
                        }
                        return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
                    }
                }
            }
            if child_exited && stdout_eof && stderr_eof {
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let cleanup = stop_owned_tree(&job, &mut child, child_handle);
                if !cleanup.clean() {
                    let _ = job.terminate();
                    cleanup_note = Some(cleanup.describe());
                }
                let cleanup_deadline = Instant::now() + Duration::from_millis(100);
                loop {
                    if !stdout_eof {
                        if let Some(handle) = stdout_handle {
                            stdout_eof = drain_pipe(handle, &mut output);
                        }
                    }
                    if !stderr_eof {
                        if let Some(handle) = stderr_handle {
                            stderr_eof = drain_pipe(handle, &mut error_output);
                        }
                    }
                    if (stdout_eof && stderr_eof) || Instant::now() >= cleanup_deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(stdout);
        drop(stderr);
        drop(job);
        Ok((output, timed_out, cleanup_note))
    }
}
