//! Continuation commit boundary and Orca CLI probe/dispatch.
//!
//! External CLI and Orca SQLite reads happen outside persistence locks. The
//! continuation store is touched only in short transactions that re-check the
//! row revision and claim. Unknown admission outcomes only record the original
//! request id: a second send is never created.

use crate::orca_read::{OrcaRead, OrcaReadError, SubmissionBinding};
use crate::ports::Clock;
use nx_continuation::model::{delegated_changes, note, stamp_json, Ownership};
use nx_continuation::ownership::classify_ownership;
use nx_continuation::policy::ContinuationError;
use nx_continuation::store::{block_duplicate_claim, AppendMode, ClaimKey, ContinuationStore};
use nx_continuation::switch::dispatch_fence_guard_with_evidence;
use nx_vault::json::Json;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const CLI_TIMEOUT_MS: u64 = 8_000;
pub const STRIPPED_CLI_ENV: [&str; 2] = ["ORCA_ENVIRONMENT", "ORCA_PAIRING_CODE"];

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

type ActiveClaims = (
    HashMap<ClaimKey, String>,
    HashMap<(String, String), ClaimKey>,
);

fn ledger_active_claims(ledger_path: &Path) -> Result<ActiveClaims, String> {
    let raw = std::fs::read(ledger_path).map_err(|error| error.to_string())?;
    let end = raw
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let mut claims: HashMap<ClaimKey, String> = HashMap::new();
    let mut aliases: HashMap<(String, String), ClaimKey> = HashMap::new();
    for line in raw[..end].split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let event = Json::parse_bytes(line).map_err(|_| "invalid ledger record".to_owned())?;
        if !matches!(event, Json::Object(_)) {
            return Err("invalid ledger record".to_owned());
        }
        let thread = event
            .str_at("thread_id")
            .ok_or_else(|| "ledger thread_id missing".to_owned())?
            .to_owned();
        let turn = event
            .str_at("failed_turn_id")
            .ok_or_else(|| "ledger failed_turn_id missing".to_owned())?
            .to_owned();
        let claim = event
            .str_at("claim")
            .ok_or_else(|| "ledger claim missing".to_owned())?
            .to_owned();
        let cause = event
            .str_at("cause")
            .ok_or_else(|| "ledger cause missing".to_owned())?
            .to_owned();
        let cut_key = match event.get("cut_key") {
            None | Some(Json::Null) => None,
            Some(Json::Array(items)) if items.is_empty() => None,
            Some(Json::Array(items)) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let text = item
                        .as_str()
                        .ok_or_else(|| "ledger cut_key must hold strings".to_owned())?;
                    values.push(text.to_owned());
                }
                Some(ClaimKey(values))
            }
            Some(_) => {
                return Err("ledger cut_key must be an array or null".to_owned());
            }
        };
        let key = cut_key.unwrap_or_else(|| ClaimKey::pair(&thread, &turn));
        let alias = (thread, turn);
        if matches!(cause.as_str(), "manual_ack" | "pre_send_abort") {
            if claims.get(&key) != Some(&claim) {
                return Err("ledger claim mismatch".to_owned());
            }
            claims.remove(&key);
            if aliases.get(&alias) == Some(&key) {
                aliases.remove(&alias);
            }
        } else {
            claims.insert(key.clone(), claim);
            aliases.insert(alias, key);
        }
    }
    Ok((claims, aliases))
}

/// Resolve the exact active claim token stored in the append-only ledger for
/// one row. Missing rows, missing tokens, malformed ledgers and token
/// mismatches all return `None` so callers fail closed.
fn exact_ledger_claim(ledger_path: &Path, row: &Json) -> Result<Option<String>, String> {
    let (claims, aliases) = ledger_active_claims(ledger_path)?;
    let mut key = None;
    if let Ok(candidate) = ClaimKey::from_row(row) {
        if claims.contains_key(&candidate) {
            key = Some(candidate);
        }
    }
    if key.is_none() {
        if let (Some(thread), Some(turn)) = (row.str_at("thread_id"), row.str_at("turn_id")) {
            let pair = ClaimKey::pair(thread, turn);
            if claims.contains_key(&pair) {
                key = Some(pair);
            } else if let Some(alias) = aliases.get(&(thread.to_owned(), turn.to_owned())) {
                if claims.contains_key(alias) {
                    key = Some(alias.clone());
                }
            }
        }
    }
    let Some(key) = key else {
        return Ok(None);
    };
    let Some(stored) = claims.get(&key) else {
        return Ok(None);
    };
    let Some(current) = row.str_at("claim").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if stored.is_empty() || stored != current {
        return Ok(None);
    }
    Ok(Some(stored.clone()))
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
        let (output, timed_out) = run_planned_command(&plan)?;
        if timed_out {
            let reply = Json::parse_bytes(&output).unwrap_or_else(|_| Json::Object(Vec::new()));
            let send = args.first() == Some(&"agent") && args.get(1) == Some(&"send");
            return Err(CliFailure::from_reply(reply, true, send));
        }
        let reply = Json::parse_bytes(&output)
            .map_err(|_| CliFailure::unavailable("Orca 账号接口暂不可用"))?;
        Ok(reply)
    }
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(windows)]
fn run_planned_command(plan: &OrcaCliCommand) -> Result<(Vec<u8>, bool), CliFailure> {
    win_cli::run(plan)
}

#[cfg(not(windows))]
fn run_planned_command(plan: &OrcaCliCommand) -> Result<(Vec<u8>, bool), CliFailure> {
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
    Ok((output, timed_out))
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

fn execute_cli(runner: &dyn OrcaCliRunner, args: &[&str]) -> Result<Json, CliFailure> {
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

fn command_supports(commands: &[Json], name: &str, flags: &[&str], positional: &[&str]) -> bool {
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

fn verify_host_account_list(
    runner: &dyn OrcaCliRunner,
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
    let host = runtime.get("host").cloned().unwrap_or(Json::Null);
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
    let host_identities = verify_host_account_list(runner)?;
    Ok(OrcaCapabilities { host_identities })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub pane_key: String,
    pub state: String,
    pub agent: String,
}

fn eligible_place(place: &Json, session_id: &str) -> bool {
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
        "background",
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
    true
}

pub fn verify_placement(
    runner: &dyn OrcaCliRunner,
    binding: &SubmissionBinding,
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
    if matches.len() != 1 || !eligible_place(matches[0], &binding.session_id) {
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
    if places.len() != 1
        || !eligible_place(&places[0], &binding.session_id)
        || places[0].str_at("paneKey") != Some(pane_key.as_str())
    {
        return Err(ResumeError::new(
            "orca_ambiguous_place",
            "Orca session place changed",
        ));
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

fn valid_thread_id(value: &str) -> bool {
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
        }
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
                        ("state", Json::from("blocked")),
                        ("reason", Json::from(reason)),
                        ("note", Json::from(note(reason).unwrap_or("发送条件已变化"))),
                    ])
                };
                changes.set("claim", Json::Null);
                changes.set("retry_until", Json::Int(0));
                stamp_json(live_row, &changes, now);
                let updated = live_row.clone();
                Self::replace_work_row(store, thread_id, updated.clone());
                Ok(Some(updated))
            })
            .map_err(|error| ResumeError::new("continuation_store", error.to_string()))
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

    fn check_guard(&self, row: &Json, store: &ContinuationStore) -> Result<(), ResumeError> {
        let facts = nx_vault::credential::credential_facts(&self.codex_home.join("auth.json"));
        let current = facts.as_ref().and_then(|value| value.email.as_deref());
        let switches = nx_continuation::SwitchFact::from_switches(&store.data);
        let evidence = if row.get("require_target_owner").is_some_and(Json::truthy) {
            self.reader
                .owner_evidence(&self.codex_home, row)
                .ok()
                .flatten()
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
        probe_capabilities(self.runner)?;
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
        self.check_credential(row)?;
        verify_placement(self.runner, &binding)?;
        Ok(binding)
    }

    fn after_claim_recheck(
        &self,
        row: &Json,
        before: &SubmissionBinding,
    ) -> Result<(), ResumeError> {
        let _identities = verify_host_account_list(self.runner)?;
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
        self.check_credential(row)?;
        let placement = verify_placement(self.runner, &after)?;
        if placement.state != "done" {
            return Err(ResumeError::new(
                "orca_state_pending",
                "等待 Orca 会话转为空闲",
            ));
        }
        Ok(())
    }

    fn claim(
        &self,
        store: &mut ContinuationStore,
        row: &Json,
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
        let sent_changes = Json::object([
            ("state", Json::from("sent")),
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
        let binding = match self.preflight(&row, options) {
            Ok(binding) => binding,
            Err(error) => {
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
                        | "orca_sleeping"
                        | "orca_state_pending"
                        | "source_changed"
                        | "credentials_changed"
                        | "external_managed"
                        | "orca_ambiguous_place"
                        | "orca_no_binding"
                ) {
                    let changes = Json::object([
                        ("state", Json::from("blocked")),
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
        let Some((claimed_row, claim)) = self.claim(&mut store, &row, now)? else {
            return Ok(DispatchOutcome::new(DispatchStatus::AlreadyClaimed));
        };
        if let Err(error) = self
            .check_guard(&claimed_row, &store)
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
            .check_guard(&claimed_row, store)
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
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;

    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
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

    #[repr(C)]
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

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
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
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
        fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn GetProcessTimes(
            process: Handle,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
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

        fn assign(&self, process_id: u32) {
            // SAFETY: OpenProcess returns an owned handle checked before use.
            unsafe {
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, process_id);
                if !process.is_null() {
                    let _ = AssignProcessToJobObject(self.0, process);
                    let _ = CloseHandle(process);
                }
            }
        }

        fn terminate(&self) {
            // SAFETY: self.0 is a live job handle until Drop.
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
            }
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

    fn query_creation_time(handle: Handle) -> Option<u64> {
        // SAFETY: the four FILETIME outputs are valid writable locals.
        let mut creation = FileTime { low: 0, high: 0 };
        let mut exit = FileTime { low: 0, high: 0 };
        let mut kernel = FileTime { low: 0, high: 0 };
        let mut user = FileTime { low: 0, high: 0 };
        let ok =
            unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
        if ok == 0 {
            return None;
        }
        Some((u64::from(creation.high) << 32) | u64::from(creation.low))
    }

    fn query_pid_creation_time(process_id: u32) -> Option<u64> {
        // SAFETY: OpenProcess returns an owned handle checked before use.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if handle.is_null() {
            return None;
        }
        let creation = query_creation_time(handle);
        // SAFETY: handle is owned by this function and closed once.
        unsafe {
            let _ = CloseHandle(handle);
        }
        creation
    }

    fn open_cleanup_handle(process_id: u32) -> Option<Handle> {
        // SAFETY: OpenProcess returns an owned handle checked before use.
        let handle = unsafe {
            OpenProcess(
                PROCESS_TERMINATE | SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                process_id,
            )
        };
        (!handle.is_null()).then_some(handle)
    }

    fn parent_identity_reused(process_id: u32, expected_creation: u64) -> bool {
        // SAFETY: OpenProcess returns an owned handle checked before use.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if handle.is_null() {
            // The parent exited and its PID is not currently mapped.
            return false;
        }
        let current = query_creation_time(handle);
        // SAFETY: handle is owned by this function and closed once.
        unsafe {
            let _ = CloseHandle(handle);
        }
        match current {
            Some(creation) => creation != expected_creation,
            None => true,
        }
    }

    fn terminate_and_wait(handle: Handle) -> bool {
        for _ in 0..2 {
            // SAFETY: handle was opened with PROCESS_TERMINATE and SYNCHRONIZE.
            let terminated = unsafe { TerminateProcess(handle, 1) };
            // SAFETY: handle is live and owned by the caller.
            let wait = unsafe { WaitForSingleObject(handle, 100) };
            match wait {
                WAIT_OBJECT_0 => return true,
                WAIT_TIMEOUT => {
                    if terminated == 0 {
                        // The process may have exited between calls; retry wait once.
                        // SAFETY: handle is still live and owned by the caller.
                        return matches!(
                            unsafe { WaitForSingleObject(handle, 100) },
                            WAIT_OBJECT_0
                        );
                    }
                }
                WAIT_FAILED => return false,
                _ => return false,
            }
        }
        false
    }

    fn terminate_process_tree(root_pid: u32, root_creation: Option<u64>) -> bool {
        struct SnapshotProcess {
            process_id: u32,
            parent_process_id: u32,
            creation_time: Option<u64>,
            handle: Option<Handle>,
        }
        // SAFETY: snapshot creation has no preconditions; handle is checked.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }
        let mut entries: Vec<SnapshotProcess> = Vec::new();
        // SAFETY: PROCESSENTRY32W is a POD layout and zeroed is valid.
        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        // SAFETY: snapshot is live and entry is valid writable storage.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let handle = open_cleanup_handle(entry.process_id);
            let (creation_time, handle) = match handle {
                Some(handle) => match query_creation_time(handle) {
                    Some(creation_time) => (Some(creation_time), Some(handle)),
                    None => {
                        // SAFETY: handle is owned by this branch and closed once.
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        (None, None)
                    }
                },
                None => (None, None),
            };
            entries.push(SnapshotProcess {
                process_id: entry.process_id,
                parent_process_id: entry.parent_process_id,
                creation_time,
                handle,
            });
            // SAFETY: snapshot is live and entry is valid writable storage.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: snapshot is owned by this function and closed once.
        unsafe {
            let _ = CloseHandle(snapshot);
        }
        let mut targets: Vec<(Handle, u64)> = Vec::new();
        let mut frontier: Vec<(u32, u64)> = Vec::new();
        if let Some(root_creation) = root_creation {
            if let Some(handle) = open_cleanup_handle(root_pid) {
                match query_creation_time(handle) {
                    Some(current) if current == root_creation => {
                        targets.push((handle, root_creation));
                        frontier.push((root_pid, root_creation));
                    }
                    _ => {
                        // The root exited and its PID is gone or reused; never
                        // terminate a process that is not our verified root.
                        // SAFETY: handle is owned by this branch and closed once.
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                    }
                }
            }
        }
        let mut visited = vec![root_pid];
        while let Some((parent_pid, parent_creation)) = frontier.pop() {
            if parent_identity_reused(parent_pid, parent_creation) {
                continue;
            }
            for entry in &mut entries {
                if entry.parent_process_id != parent_pid
                    || entry.process_id == 0
                    || visited.contains(&entry.process_id)
                {
                    continue;
                }
                visited.push(entry.process_id);
                let (Some(creation), Some(handle)) = (entry.creation_time, entry.handle.take())
                else {
                    continue;
                };
                if creation < parent_creation {
                    // PID reuse or an unrelated process: refuse to terminate.
                    // SAFETY: handle is owned by this branch and closed once.
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    continue;
                }
                targets.push((handle, creation));
                frontier.push((entry.process_id, creation));
            }
        }
        for entry in &mut entries {
            if let Some(handle) = entry.handle.take() {
                // SAFETY: handle is owned by snapshot entry and closed once.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
        let mut all_confirmed = true;
        for (handle, snapshot_creation) in targets {
            // Re-check the exact snapshot-time creation time on the same kept
            // handle before terminating; a PID-reused process cannot pass.
            let confirmed = query_creation_time(handle) == Some(snapshot_creation)
                && terminate_and_wait(handle);
            // SAFETY: handle is owned by this loop and closed exactly once.
            let closed = unsafe { CloseHandle(handle) } != 0;
            if !confirmed || !closed {
                all_confirmed = false;
            }
        }
        all_confirmed
    }

    fn terminate_tree(job: Option<&WinJob>, root_pid: u32, root_creation: Option<u64>) {
        if let Some(job) = job {
            job.terminate();
        }
        if !terminate_process_tree(root_pid, root_creation) {
            // The verified tree wait failed; the Job Object handle drop still
            // terminates any members that were assigned to it.
            if let Some(job) = job {
                job.terminate();
            }
        }
    }

    pub fn run(plan: &OrcaCliCommand) -> Result<(Vec<u8>, bool), CliFailure> {
        let job = WinJob::create();
        let mut child = base_cli_command(plan)
            .spawn()
            .map_err(|_| CliFailure::unavailable("Orca 账号接口暂不可用"))?;
        let root_pid = child.id();
        let root_creation = query_pid_creation_time(root_pid);
        if let Some(job) = &job {
            job.assign(root_pid);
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
                        terminate_tree(job.as_ref(), root_pid, root_creation);
                        let _ = child.kill();
                        reap_child_bounded(&mut child);
                        return Err(CliFailure::unavailable("Orca 账号接口暂不可用"));
                    }
                }
            }
            if child_exited && stdout_eof && stderr_eof {
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                terminate_tree(job.as_ref(), root_pid, root_creation);
                let _ = child.kill();
                reap_child_bounded(&mut child);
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
        Ok((output, timed_out))
    }
}
