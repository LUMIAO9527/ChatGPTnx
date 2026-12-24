//! Read-only Orca profile, dispatch, journal and continuation integration.
//!
//! All Orca databases are opened through [`crate::sqlite_ro`] with
//! `SQLITE_OPEN_READONLY | SQLITE_OPEN_URI` and a 250 ms busy timeout. This
//! module never writes to an Orca database, never guesses ownership from
//! titles, and fails closed (`unknown`) whenever WAL access, locking, schema
//! probing, or ownership attribution is not proven. Continuation projections
//! reuse `nx-continuation` and persist only in this application's own store.

use crate::ports::{empty_agent_usage_report, OrcaReadPort, PortError};
use crate::sqlite_ro::{SqlRow, SqlValue, SqliteError, SqliteRead, SqliteReadSession, Winsqlite3};
use nx_continuation::held_notice::{
    evaluate_held_notice, CommandReceipt, HeldNotice, HeldNoticeColumns, HeldNoticeInput, QueueCard,
};
use nx_continuation::model::{legacy_native, note, stamp_json, Ownership, SwitchFact};
use nx_continuation::ownership::{
    classify_ownership, dispatch_ownership as classify_dispatch_rows, is_nx_orca_role,
    DispatchContextRow, DispatchOwnership, OrcaDispatchSource,
};
use nx_continuation::policy::Failure;
use nx_continuation::presenter::{build_groups, build_summary, PresenterOptions};
use nx_continuation::store::{AppendMode, ContinuationStore};
use nx_continuation::switch::OwnerEvidence;
use nx_vault::json::Json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROFILE_ID_MAX_LEN: usize = 64;

const DOMAIN_REQUIRED: &[(&str, &[&str])] = &[
    ("agent_session_records", &["session_id", "record_json"]),
    ("agent_session_tabs", &["session_id"]),
    ("agent_session_background", &["session_id"]),
    (
        "journal_chat_state",
        &[
            "session_id",
            "epoch",
            "queue_manual_stop_json",
            "queue_latest_stop_json",
        ],
    ),
    (
        "journal_items",
        &[
            "session_id",
            "epoch",
            "item_id",
            "kind",
            "ordinal",
            "provider_turn_id",
            "owner_fence",
            "root",
            "hidden",
            "lifecycle_state",
            "message_role",
            "live_work",
            "unverified_end",
            "payload_json",
        ],
    ),
    (
        "journal_submission_attempts",
        &[
            "session_id",
            "epoch",
            "item_id",
            "message_id",
            "ordinal",
            "current",
            "dispatch_state",
            "dispatch_fence",
            "codex_thread_id",
            "codex_turn_id",
            "accepted_sequence",
        ],
    ),
    (
        "journal_queue_cards",
        &["session_id", "epoch", "state", "message_id"],
    ),
    (
        "agent_session_command_receipts",
        &["session_id", "operation_id", "caller_key", "status"],
    ),
    ("journal_connector_replies", &["session_id", "sent_at"]),
];

const JOURNAL_REQUIRED: &[(&str, &[&str])] = &[
    (
        "journal_chat_state",
        &[
            "session_id",
            "epoch",
            "queue_manual_stop_json",
            "queue_latest_stop_json",
        ],
    ),
    (
        "journal_items",
        &[
            "session_id",
            "epoch",
            "item_id",
            "kind",
            "ordinal",
            "provider_turn_id",
            "owner_fence",
            "root",
            "hidden",
            "lifecycle_state",
            "message_role",
            "live_work",
            "unverified_end",
            "payload_json",
        ],
    ),
    (
        "journal_submission_attempts",
        &[
            "session_id",
            "epoch",
            "item_id",
            "message_id",
            "ordinal",
            "current",
            "dispatch_state",
            "dispatch_fence",
            "codex_thread_id",
            "codex_turn_id",
            "accepted_sequence",
        ],
    ),
    (
        "journal_queue_cards",
        &["session_id", "epoch", "state", "message_id"],
    ),
    (
        "agent_session_command_receipts",
        &["session_id", "operation_id", "caller_key", "status"],
    ),
];

/// Errors from the read-only Orca adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrcaReadError {
    Unavailable(String),
    Busy(String),
    WalUnavailable(String),
    Io(String),
    Json(String),
    InvalidProfile(String),
    SelfManaged,
    NotFound(String),
    Ambiguous(String),
    Schema(String),
    Sqlite(String),
}

impl OrcaReadError {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::Unavailable(_)
            | Self::Busy(_)
            | Self::WalUnavailable(_)
            | Self::Io(_)
            | Self::NotFound(_) => "orca_unavailable",
            Self::Json(_) | Self::InvalidProfile(_) | Self::Schema(_) | Self::Sqlite(_) => {
                "orca_schema_drift"
            }
            Self::SelfManaged => "external_managed",
            Self::Ambiguous(_) => "orca_dispatch_unknown",
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    pub fn is_fail_closed_unknown(&self) -> bool {
        matches!(
            self,
            Self::Busy(_)
                | Self::WalUnavailable(_)
                | Self::NotFound(_)
                | Self::Schema(_)
                | Self::Sqlite(_)
                | Self::Io(_)
        )
    }

    fn from_sqlite(error: SqliteError) -> Self {
        match error {
            SqliteError::Unavailable(message) => Self::Unavailable(message),
            SqliteError::InvalidPath(message) | SqliteError::Io(message) => Self::Io(message),
            SqliteError::NotFound(message) => Self::NotFound(message),
            SqliteError::Busy(message) | SqliteError::Locked(message) => Self::Busy(message),
            SqliteError::WalUnavailable(message) => Self::WalUnavailable(message),
            SqliteError::Schema(message) => Self::Schema(message),
            SqliteError::Sqlite(message) => {
                let lower = message.to_lowercase();
                if lower.contains("no such table") || lower.contains("no such column") {
                    Self::Schema(message)
                } else {
                    Self::Sqlite(message)
                }
            }
        }
    }
}

impl fmt::Display for OrcaReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(message)
            | Self::Busy(message)
            | Self::WalUnavailable(message)
            | Self::Io(message)
            | Self::Json(message)
            | Self::InvalidProfile(message)
            | Self::NotFound(message)
            | Self::Ambiguous(message)
            | Self::Schema(message)
            | Self::Sqlite(message) => formatter.write_str(message),
            Self::SelfManaged => formatter.write_str("Orca self-managed account switching"),
        }
    }
}

impl std::error::Error for OrcaReadError {}

impl From<OrcaReadError> for PortError {
    fn from(error: OrcaReadError) -> Self {
        match error {
            OrcaReadError::Unavailable(_)
            | OrcaReadError::Busy(_)
            | OrcaReadError::WalUnavailable(_)
            | OrcaReadError::NotFound(_) => PortError::Unavailable,
            OrcaReadError::Io(message) | OrcaReadError::Json(message) => PortError::Io(message),
            OrcaReadError::InvalidProfile(_)
            | OrcaReadError::Ambiguous(_)
            | OrcaReadError::Schema(_)
            | OrcaReadError::Sqlite(_)
            | OrcaReadError::SelfManaged => PortError::Invalid(error.to_string()),
        }
    }
}

/// Validate the complete Orca profile identifier.
pub fn valid_profile_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= PROFILE_ID_MAX_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-'))
}

/// Resolve the Orca root: explicit root, `%APPDATA%\orca`, then the user home
/// `.orca` / `orca` fallback.
pub fn resolve_orca_root(explicit: Option<&Path>) -> Result<PathBuf, OrcaReadError> {
    if let Some(root) = explicit {
        return Ok(root.to_path_buf());
    }
    if let Some(appdata) = env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(appdata).join("orca"));
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Some(home) = home {
        let dotted = home.join(".orca");
        if dotted.exists() {
            return Ok(dotted);
        }
        let plain = home.join("orca");
        if plain.exists() {
            return Ok(plain);
        }
        return Ok(dotted);
    }
    Err(OrcaReadError::Unavailable(
        "cannot resolve Orca root: APPDATA/HOME is not set".to_owned(),
    ))
}

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// Validated active profile documents.
#[derive(Debug, Clone)]
pub struct ProfileState {
    pub profile_id: String,
    pub settings: Json,
    pub automatic_account_switching: bool,
    pub bots: Json,
    pub folder_workspaces: Json,
    pub worktree_meta: Json,
    pub worktree_meta_by_identity: Json,
}

impl ProfileState {
    pub fn self_managed(&self) -> bool {
        self.automatic_account_switching
    }

    pub fn native_auto_continue_flag(&self) -> Option<bool> {
        self.settings
            .get("nativeChatAutoContinueAfterUsageLimit")
            .and_then(Json::as_bool)
    }

    pub fn workspace_asleep(&self, workspace_id: Option<&str>) -> bool {
        let Some(workspace_id) = workspace_id else {
            return false;
        };
        let mut entries: Vec<(String, &Json)> = Vec::new();
        if let Some(folders) = self.folder_workspaces.as_array() {
            for folder in folders {
                let key = folder
                    .str_at("id")
                    .map(|id| format!("folder:{id}"))
                    .unwrap_or_default();
                entries.push((key, folder));
            }
        }
        if let Some(meta) = self.worktree_meta.as_object() {
            for (key, value) in meta {
                entries.push((key.clone(), value));
            }
        }
        if let Some(meta) = self.worktree_meta_by_identity.as_object() {
            for (key, value) in meta {
                entries.push((key.clone(), value));
            }
        }
        entries
            .iter()
            .filter(|(key, item)| key == workspace_id || item.str_at("id") == Some(workspace_id))
            .any(|(_, item)| {
                item.get("isSleeping").is_some_and(Json::truthy)
                    || item.get("isArchived").is_some_and(Json::truthy)
                    || matches!(item.str_at("workspaceStatus"), Some("sleeping" | "asleep"))
            })
    }
}

/// Probed columns and optional capabilities of an Orca database.
#[derive(Debug, Clone, Default)]
pub struct DomainSchema {
    pub tables: BTreeMap<String, BTreeSet<String>>,
    pub ended_turn_counts: bool,
    pub items_sequence: bool,
    pub items_signed_out: bool,
    pub attempts_attempt_sequence: bool,
    pub attempts_attempt_index: bool,
    pub attempts_submitted_at: bool,
    pub attempts_steer_turn_item_id: bool,
    pub attempts_signed_out: bool,
    pub attempts_payload_json: bool,
    pub cards_revision: bool,
    pub cards_payload_json: bool,
    pub receipts_method: bool,
    pub receipts_accepted_at: bool,
}

impl DomainSchema {
    pub fn has_column(&self, table: &str, column: &str) -> bool {
        self.tables
            .get(table)
            .is_some_and(|columns| columns.contains(column))
    }

    fn held_notice_columns(&self) -> HeldNoticeColumns {
        HeldNoticeColumns {
            queue_cards_revision: self.cards_revision,
            queue_cards_message_id: self.has_column("journal_queue_cards", "message_id"),
            queue_cards_payload_json: self.cards_payload_json,
            receipts_method: self.receipts_method,
            receipts_accepted_at: self.receipts_accepted_at,
            items_sequence: self.items_sequence,
        }
    }
}

/// Role and workspace state resolved from read-only Orca data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrcaRoleInfo {
    pub role: String,
    pub asleep: bool,
    pub ownership: DispatchOwnership,
}

impl OrcaRoleInfo {
    pub fn is_native(&self) -> bool {
        self.role == "structworker"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitCut {
    pub completed_ms: Option<i64>,
    pub turn_item_id: String,
    pub owner_fence: i64,
    pub resets_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitBounds {
    pub cut: UsageLimitCut,
    pub opened_ordinal: i64,
    pub failed_ordinal: i64,
}

/// Fail-closed journal error with stable reason codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrcaJournalError {
    Excluded(String),
    QueuePending {
        session: String,
        epoch: String,
        fence: i64,
    },
    Busy,
    SchemaDrift(String),
    Unavailable(String),
    Sqlite(String),
}

impl OrcaJournalError {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::Excluded(code) => match code.as_str() {
                "orca_dispatch_unknown" => "orca_dispatch_unknown",
                "orca_schema_drift" => "orca_schema_drift",
                "orca_limit_unverified" => "orca_limit_unverified",
                "orca_queue_pending" => "orca_queue_pending",
                "orca_live_work" => "orca_live_work",
                "orca_end_pending" => "orca_end_pending",
                "orca_new_input" => "orca_new_input",
                "orca_submission_unverified" => "orca_submission_unverified",
                "orca_queue_review" => "orca_queue_review",
                "user_stop" => "user_stop",
                _ => "unknown",
            },
            Self::QueuePending { .. } => "orca_queue_pending",
            Self::Busy | Self::Unavailable(_) => "orca_unavailable",
            Self::SchemaDrift(_) => "orca_schema_drift",
            Self::Sqlite(detail) if detail.to_lowercase().contains("no such") => {
                "orca_schema_drift"
            }
            Self::Sqlite(_) => "orca_adapter_error",
        }
    }

    pub fn excluded_code(&self) -> Option<&str> {
        match self {
            Self::Excluded(code) => Some(code.as_str()),
            Self::QueuePending { .. } => Some("orca_queue_pending"),
            _ => None,
        }
    }

    pub fn to_failure(&self) -> Failure {
        match self {
            Self::Excluded(code) => Failure::Excluded(code.clone()),
            Self::QueuePending {
                session,
                epoch,
                fence,
            } => Failure::queue_pending(session, epoch, *fence),
            Self::Busy => Failure::SqliteBusy,
            Self::SchemaDrift(message) => {
                Failure::SqliteError(format!("no such schema: {message}"))
            }
            Self::Unavailable(message) | Self::Sqlite(message) => {
                Failure::SqliteError(message.clone())
            }
        }
    }
}

impl fmt::Display for OrcaJournalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Excluded(code) => formatter.write_str(code),
            Self::QueuePending { .. } => formatter.write_str("orca_queue_pending"),
            Self::Busy => formatter.write_str("database is locked"),
            Self::SchemaDrift(message) | Self::Unavailable(message) | Self::Sqlite(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for OrcaJournalError {}

impl From<OrcaReadError> for OrcaJournalError {
    fn from(error: OrcaReadError) -> Self {
        match error {
            OrcaReadError::Unavailable(message) => Self::Unavailable(message),
            OrcaReadError::Busy(_)
            | OrcaReadError::WalUnavailable(_)
            | OrcaReadError::NotFound(_) => Self::Busy,
            OrcaReadError::Schema(message)
            | OrcaReadError::InvalidProfile(message)
            | OrcaReadError::Json(message) => Self::SchemaDrift(message),
            OrcaReadError::Io(message) => Self::Unavailable(message),
            OrcaReadError::Sqlite(message) => Self::Sqlite(message),
            OrcaReadError::SelfManaged => Self::Unavailable("Orca self-managed".to_owned()),
            OrcaReadError::Ambiguous(message) => Self::Sqlite(message),
        }
    }
}

/// Snapshot used by the resume details and summary projections.
#[derive(Debug, Clone)]
pub struct ResumeSnapshot {
    pub groups: Vec<Json>,
    pub summary: Option<Json>,
    pub blocked: bool,
    pub self_managed: bool,
}

/// Resolved binding for one exact Orca submission in the current epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionBinding {
    pub session_id: String,
    pub epoch: String,
    pub fence: i64,
    pub role: String,
    pub asleep: bool,
    pub background: bool,
    pub tabs: i64,
    pub runtime_fence: Option<i64>,
    pub claim_status: Option<String>,
    pub unreconciled: Option<bool>,
    pub owner_start_ms: Option<i64>,
    pub launched_fence: Option<i64>,
    pub system_route: bool,
    pub provider_change_pending: bool,
    pub retired_owner: Option<i64>,
    pub latest_submission: bool,
    pub first_submission_ms: Option<i64>,
    pub submitted_ms: Option<i64>,
    pub ordinal: i64,
    pub native_turn: Option<String>,
    pub native_continue_pending: bool,
    pub cancelled_turn: Option<String>,
}

/// Evidence that a submitted/queued Orca message produced a new turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptEvidence {
    pub other_provider: bool,
    pub withdrawn: bool,
    pub consumed: bool,
    pub turn_id: Option<String>,
    pub fence: Option<i64>,
}

struct HeldNoticeCheck<'a> {
    session: &'a dyn SqliteReadSession,
    session_id: &'a str,
    epoch: &'a str,
    item: &'a Json,
    fence: i64,
    schema: &'a DomainSchema,
    bounds: Option<&'a UsageLimitBounds>,
}

/// Read-only Orca integration.
#[derive(Clone)]
pub struct OrcaRead {
    root: Option<PathBuf>,
    store_dir: Option<PathBuf>,
    sqlite: Rc<dyn SqliteRead>,
}

impl fmt::Debug for OrcaRead {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OrcaRead")
            .field("root", &self.root)
            .field("store_dir", &self.store_dir)
            .finish_non_exhaustive()
    }
}

impl Default for OrcaRead {
    fn default() -> Self {
        Self::system()
    }
}

impl OrcaRead {
    /// Create a reader for an optional explicit root. `None` resolves the
    /// default `%APPDATA%\orca` (or user-home) location.
    pub fn new(root: Option<PathBuf>) -> Self {
        match root {
            Some(root) => Self::with_root(root),
            None => Self::system(),
        }
    }

    pub fn system() -> Self {
        Self {
            root: None,
            store_dir: default_store_dir(),
            sqlite: Rc::new(Winsqlite3::system()),
        }
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            store_dir: default_store_dir(),
            sqlite: Rc::new(Winsqlite3::system()),
        }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self::with_root(root)
    }

    pub fn with_root_and_store(root: impl Into<PathBuf>, store_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            store_dir: Some(store_dir.into()),
            sqlite: Rc::new(Winsqlite3::system()),
        }
    }

    pub fn with_paths(root: impl Into<PathBuf>, store_dir: impl Into<PathBuf>) -> Self {
        Self::with_root_and_store(root, store_dir)
    }

    pub fn with_store_dir(mut self, store_dir: impl Into<PathBuf>) -> Self {
        self.store_dir = Some(store_dir.into());
        self
    }

    pub fn with_continuation_dir(self, store_dir: impl Into<PathBuf>) -> Self {
        self.with_store_dir(store_dir)
    }

    /// Explicitly disable continuation-store access for this reader. Useful
    /// when only read-only Orca state is requested and no NX data directory
    /// should be touched.
    pub fn without_store(mut self) -> Self {
        self.store_dir = None;
        self
    }

    pub fn with_sqlite(mut self, sqlite: Rc<dyn SqliteRead>) -> Self {
        self.sqlite = sqlite;
        self
    }

    pub fn with_dll_path(mut self, dll_path: impl Into<PathBuf>) -> Self {
        self.sqlite = Rc::new(Winsqlite3::with_dll_path(dll_path));
        self
    }

    pub fn root(&self) -> Result<PathBuf, OrcaReadError> {
        resolve_orca_root(self.root.as_deref())
    }

    fn query_in(
        &self,
        session: &dyn SqliteReadSession,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, OrcaReadError> {
        session
            .query(sql, params)
            .map_err(OrcaReadError::from_sqlite)
    }

    fn require_table_in(
        &self,
        session: &dyn SqliteReadSession,
        table: &str,
        required: &[&str],
    ) -> Result<BTreeSet<String>, OrcaReadError> {
        if !session
            .table_exists(table)
            .map_err(OrcaReadError::from_sqlite)?
        {
            return Err(OrcaReadError::Schema(format!("missing table: {table}")));
        }
        let columns = session
            .table_columns(table)
            .map_err(OrcaReadError::from_sqlite)?;
        for column in required {
            if !columns.contains(*column) {
                return Err(OrcaReadError::Schema(format!(
                    "missing column: {table}.{column}"
                )));
            }
        }
        Ok(columns)
    }

    fn probe_selected_in(
        &self,
        session: &dyn SqliteReadSession,
        tables: &[(&str, &[&str])],
    ) -> Result<BTreeMap<String, BTreeSet<String>>, OrcaReadError> {
        let mut result = BTreeMap::new();
        for (table, required) in tables {
            result.insert(
                (*table).to_owned(),
                self.require_table_in(session, table, required)?,
            );
        }
        Ok(result)
    }

    fn with_session<T>(
        &self,
        db: &Path,
        operation: impl FnOnce(&dyn SqliteReadSession) -> Result<T, OrcaReadError>,
    ) -> Result<T, OrcaReadError> {
        let session = self
            .sqlite
            .open_session(db)
            .map_err(OrcaReadError::from_sqlite)?;
        match operation(session.as_ref()) {
            Ok(value) => {
                session.commit().map_err(OrcaReadError::from_sqlite)?;
                Ok(value)
            }
            Err(error) => {
                let _ = session.rollback();
                Err(error)
            }
        }
    }

    fn with_journal_session<T>(
        &self,
        db: &Path,
        operation: impl FnOnce(&dyn SqliteReadSession) -> Result<T, OrcaJournalError>,
    ) -> Result<T, OrcaJournalError> {
        let session = self
            .sqlite
            .open_session(db)
            .map_err(|error| OrcaJournalError::from(OrcaReadError::from_sqlite(error)))?;
        match operation(session.as_ref()) {
            Ok(value) => {
                session
                    .commit()
                    .map_err(|error| OrcaJournalError::from(OrcaReadError::from_sqlite(error)))?;
                Ok(value)
            }
            Err(error) => {
                let _ = session.rollback();
                Err(error)
            }
        }
    }

    pub fn active_profile_id(&self) -> Result<String, OrcaReadError> {
        let root = self.root()?;
        let path = root.join("orca-profile-index.json");
        let raw = fs::read(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                OrcaReadError::NotFound(format!("missing Orca profile index: {}", path.display()))
            } else {
                OrcaReadError::Io(format!("cannot read Orca profile index: {error}"))
            }
        })?;
        let document = Json::parse_bytes(&raw)
            .map_err(|error| OrcaReadError::Json(format!("invalid profile index JSON: {error}")))?;
        let active = document
            .get("activeProfileId")
            .and_then(Json::as_str)
            .ok_or_else(|| {
                OrcaReadError::InvalidProfile("activeProfileId must be a string".to_owned())
            })?;
        if !valid_profile_id(active) {
            return Err(OrcaReadError::InvalidProfile(
                "activeProfileId does not match the profile identifier pattern".to_owned(),
            ));
        }
        Ok(active.to_owned())
    }

    pub fn read_profile_state(&self) -> Result<ProfileState, OrcaReadError> {
        let root = self.root()?;
        let profile_id = self.active_profile_id()?;
        let db = root
            .join("profiles")
            .join(&profile_id)
            .join("profile-state.db");
        self.with_session(&db, |session| {
            self.require_table_in(session, "profile_state_documents", &["domain", "payload"])?;
            let rows = self.query_in(
                session,
                "SELECT domain, payload FROM profile_state_documents \
                 WHERE domain IN (?1, ?2, ?3, ?4, ?5)",
                &[
                    SqlValue::Text("settings".to_owned()),
                    SqlValue::Text("bots".to_owned()),
                    SqlValue::Text("folderWorkspaces".to_owned()),
                    SqlValue::Text("worktreeMeta".to_owned()),
                    SqlValue::Text("worktreeMetaByIdentity".to_owned()),
                ],
            )?;
            let mut documents: BTreeMap<String, String> = BTreeMap::new();
            for row in rows {
                let domain = row.str("domain").ok_or_else(|| {
                    OrcaReadError::Schema("profile domain is not text".to_owned())
                })?;
                let payload = row.str("payload").ok_or_else(|| {
                    OrcaReadError::Schema("profile payload is not text".to_owned())
                })?;
                documents.insert(domain.to_owned(), payload.to_owned());
            }
            let settings = match documents.get("settings") {
                Some(raw) => parse_json_object(raw, "settings")?,
                None => Json::object([] as [(&str, Json); 0]),
            };
            let automatic_account_switching = match settings.get("automaticAccountSwitching") {
                None => false,
                Some(Json::Bool(value)) => *value,
                Some(_) => {
                    return Err(OrcaReadError::Schema(
                        "settings.automaticAccountSwitching must be a boolean".to_owned(),
                    ))
                }
            };
            let bots = required_array_document(&documents, "bots")?;
            let folder_workspaces = required_array_document(&documents, "folderWorkspaces")?;
            let worktree_meta = required_object_document(&documents, "worktreeMeta")?;
            let worktree_meta_by_identity = match documents.get("worktreeMetaByIdentity") {
                Some(raw) => parse_json_object(raw, "worktreeMetaByIdentity")?,
                None => Json::object([] as [(&str, Json); 0]),
            };
            Ok(ProfileState {
                profile_id: profile_id.clone(),
                settings,
                automatic_account_switching,
                bots,
                folder_workspaces,
                worktree_meta,
                worktree_meta_by_identity,
            })
        })
    }

    pub fn profile_state(&self) -> Result<ProfileState, OrcaReadError> {
        self.read_profile_state()
    }

    pub fn profile_settings(&self) -> Result<Json, OrcaReadError> {
        self.read_profile_state().map(|state| state.settings)
    }

    pub fn automatic_account_switching(&self) -> Result<bool, OrcaReadError> {
        self.read_profile_state()
            .map(|state| state.automatic_account_switching)
    }

    pub fn is_self_managed(&self) -> Result<bool, OrcaReadError> {
        self.automatic_account_switching()
    }

    pub fn probe_database(
        &self,
        db: &Path,
    ) -> Result<crate::sqlite_ro::DatabaseProbe, OrcaReadError> {
        self.sqlite.probe(db).map_err(OrcaReadError::from_sqlite)
    }

    pub fn probe_domain_schema(&self) -> Result<DomainSchema, OrcaReadError> {
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            self.probe_schema_in(session, DOMAIN_REQUIRED, true)
        })
    }

    fn probe_schema_in(
        &self,
        session: &dyn SqliteReadSession,
        required_tables: &[(&str, &[&str])],
        probe_json: bool,
    ) -> Result<DomainSchema, OrcaReadError> {
        let tables = self.probe_selected_in(session, required_tables)?;
        let ended_turn_counts = session
            .table_exists("journal_ended_turn_counts")
            .map_err(OrcaReadError::from_sqlite)?;
        if ended_turn_counts {
            let columns = session
                .table_columns("journal_ended_turn_counts")
                .map_err(OrcaReadError::from_sqlite)?;
            for required in ["session_id", "epoch", "count"] {
                if !columns.contains(required) {
                    return Err(OrcaReadError::Schema(format!(
                        "missing column: journal_ended_turn_counts.{required}"
                    )));
                }
            }
        }
        let schema = DomainSchema {
            ended_turn_counts,
            items_sequence: column_has(&tables, "journal_items", "sequence"),
            items_signed_out: column_has(&tables, "journal_items", "signed_out"),
            attempts_attempt_sequence: column_has(
                &tables,
                "journal_submission_attempts",
                "attempt_sequence",
            ),
            attempts_attempt_index: column_has(
                &tables,
                "journal_submission_attempts",
                "attempt_index",
            ),
            attempts_submitted_at: column_has(
                &tables,
                "journal_submission_attempts",
                "submitted_at",
            ),
            attempts_steer_turn_item_id: column_has(
                &tables,
                "journal_submission_attempts",
                "steer_turn_item_id",
            ),
            attempts_signed_out: column_has(&tables, "journal_submission_attempts", "signed_out"),
            attempts_payload_json: column_has(
                &tables,
                "journal_submission_attempts",
                "payload_json",
            ),
            cards_revision: column_has(&tables, "journal_queue_cards", "revision"),
            cards_payload_json: column_has(&tables, "journal_queue_cards", "payload_json"),
            receipts_method: column_has(&tables, "agent_session_command_receipts", "method"),
            receipts_accepted_at: column_has(
                &tables,
                "agent_session_command_receipts",
                "accepted_at",
            ),
            tables,
        };
        if probe_json {
            // Probe JSON capability on this same connection/transaction;
            // callers relying on JSON functions fail closed when unavailable.
            let _ = session
                .has_json_extract()
                .map_err(OrcaReadError::from_sqlite)?;
        }
        Ok(schema)
    }

    fn probe_journal_schema_in(
        &self,
        session: &dyn SqliteReadSession,
    ) -> Result<DomainSchema, OrcaReadError> {
        self.probe_schema_in(session, JOURNAL_REQUIRED, false)
    }

    /// Inspect only the current accepted turn of local bot homes. Never scan
    /// historical prompts or treat managed child dispatches as home chats.
    pub(crate) fn bot_heads(&self) -> Result<Vec<(String, String, String)>, OrcaReadError> {
        let profile = self.read_profile_state()?;
        if profile.self_managed() {
            return Err(OrcaReadError::SelfManaged);
        }
        let db = self.root()?.join("agent-session-domain.db");
        const HEAD: &str = "SELECT a.codex_thread_id AS thread, a.codex_turn_id AS turn, \
            a.dispatch_state AS state FROM journal_submission_attempts a \
            JOIN journal_chat_state USING(session_id,epoch) \
            WHERE a.session_id=?1 AND a.current=1 ORDER BY a.ordinal DESC LIMIT 1";
        self.with_session(&db, |session| {
            let mut heads = Vec::new();
            for bot in profile.bots.as_array().unwrap_or(&[]) {
                if bot.str_at("hostId") != Some("local") || bot.bool_at("paused") == Some(true) {
                    continue;
                }
                let Some(id) = bot.str_at("chatSessionId") else {
                    continue;
                };
                let rows = self.query_in(session, HEAD, &[SqlValue::Text(id.to_owned())])?;
                if let Some(row) = rows
                    .first()
                    .filter(|row| row.str("state") == Some("accepted"))
                {
                    if let (Some(thread), Some(turn)) = (row.str("thread"), row.str("turn")) {
                        heads.push((id.to_owned(), thread.to_owned(), turn.to_owned()));
                    }
                }
            }
            Ok(heads)
        })
    }

    fn quota_failure_heads(
        &self,
        after: i64,
        now: i64,
        only: Option<&str>,
    ) -> Result<Vec<(String, String, String)>, OrcaReadError> {
        let db = self.root()?.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            let items = self.require_table_in(session, "journal_items", &[
                "session_id", "epoch", "item_id", "kind", "provider_turn_id",
                "lifecycle_state", "root", "hidden", "payload_json",
            ])?;
            let (completed, recent_turn) = if items.contains("turn_completed_at") {
                ("COALESCE(t.turn_completed_at,a.submitted_at)",
                    "AND (t.turn_completed_at BETWEEN ?1 AND ?2 OR t.turn_completed_at IS NULL)")
            } else {
                ("a.submitted_at", "")
            };
            let turn_key = if items.contains("turn_item_id") {
                "s.turn_item_id"
            } else {
                "CASE WHEN json_valid(s.payload_json) THEN json_extract(s.payload_json,'$.turnScope.turnItemId') END"
            };
            let sql = format!(
                "SELECT DISTINCT a.session_id AS id, a.codex_thread_id AS thread, \
                   a.codex_turn_id AS turn, {completed} AS completed \
                 FROM journal_items s \
                 JOIN journal_items t USING(session_id,epoch) \
                 JOIN journal_submission_attempts a USING(session_id,epoch) \
                 JOIN journal_chat_state USING(session_id,epoch) \
                 WHERE t.kind='turn' AND t.lifecycle_state='completed' AND t.root=1 AND t.hidden=0 \
                   {recent_turn} \
                   AND s.kind='status' AND s.root=1 AND s.hidden=0 AND {turn_key}=t.item_id \
                   AND (CASE WHEN json_valid(s.payload_json) THEN \
                       json_extract(s.payload_json,'$.body.failure.kind') END)='usageLimitReached' \
                   AND a.current=1 AND a.dispatch_state='accepted' AND a.codex_turn_id=t.provider_turn_id \
                   AND (?3 IS NULL OR a.session_id=?3) AND {completed} BETWEEN ?1 AND ?2 \
                 ORDER BY completed DESC, id, thread, turn"
            );
            Ok(self.query_in(session, &sql, &[
                SqlValue::Integer(after), SqlValue::Integer(now),
                only.map_or(SqlValue::Null, |id| SqlValue::Text(id.to_owned())),
            ])?.iter().filter_map(|row| Some((
                row.str("id")?.to_owned(), row.str("thread")?.to_owned(),
                row.str("turn")?.to_owned(),
            ))).collect())
        })
    }

    pub fn submission_session(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<String, OrcaReadError> {
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            self.require_table_in(
                session,
                "journal_submission_attempts",
                &[
                    "session_id",
                    "epoch",
                    "codex_thread_id",
                    "codex_turn_id",
                    "current",
                    "dispatch_state",
                ],
            )?;
            self.require_table_in(session, "journal_chat_state", &["session_id", "epoch"])?;
            self.require_table_in(session, "agent_session_records", &["session_id"])?;
            let rows = self.query_in(
                session,
                "SELECT DISTINCT a.session_id AS session_id \
                 FROM journal_submission_attempts a \
                 JOIN journal_chat_state USING(session_id, epoch) \
                 JOIN agent_session_records r USING(session_id) \
                 WHERE a.codex_thread_id=?1 AND a.codex_turn_id=?2 \
                   AND a.current=1 AND a.dispatch_state='accepted'",
                &[
                    SqlValue::Text(thread_id.to_owned()),
                    SqlValue::Text(turn_id.to_owned()),
                ],
            )?;
            let sessions: BTreeSet<String> = rows
                .iter()
                .filter_map(|row| row.str("session_id").map(str::to_owned))
                .collect();
            match sessions.len() {
                1 => Ok(sessions.into_iter().next().unwrap_or_default()),
                0 => Err(OrcaReadError::NotFound(
                    "no accepted submission attribution".to_owned(),
                )),
                _ => Err(OrcaReadError::Ambiguous(
                    "duplicate ownership attribution".to_owned(),
                )),
            }
        })
    }

    // The shadow classifier must distinguish a positively absent Orca
    // submission from an old epoch or an unreadable journal.
    pub(crate) fn shadow_submission_seen(
        &self,
        thread: &str,
        turn: &str,
    ) -> Result<bool, OrcaReadError> {
        let db = self.root()?.join("agent-session-domain.db");
        if !db
            .try_exists()
            .map_err(|e| OrcaReadError::Io(e.to_string()))?
        {
            return Ok(false);
        }
        self.with_session(&db, |session| {
            Ok(!self
                .query_in(
                    session,
                    "SELECT 1 FROM journal_submission_attempts
                 WHERE codex_thread_id=?1 AND codex_turn_id=?2 LIMIT 1",
                    &[SqlValue::Text(thread.into()), SqlValue::Text(turn.into())],
                )?
                .is_empty())
        })
    }

    pub(crate) fn shadow_submissions_since(
        &self,
        since_ms: i64,
    ) -> Result<Vec<(String, String)>, OrcaReadError> {
        let db = self.root()?.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            Ok(self
                .query_in(
                    session,
                    "SELECT DISTINCT codex_thread_id, codex_turn_id
                 FROM journal_submission_attempts JOIN journal_chat_state USING(session_id, epoch)
                 WHERE current=1 AND dispatch_state='accepted' AND submitted_at>=?1",
                    &[SqlValue::Integer(since_ms)],
                )?
                .iter()
                .filter_map(|row| {
                    Some((
                        row.str("codex_thread_id")?.to_owned(),
                        row.str("codex_turn_id")?.to_owned(),
                    ))
                })
                .collect())
        })
    }

    pub(crate) fn shadow_receipt_columns_present(&self) -> bool {
        self.probe_domain_schema().is_ok_and(|schema| {
            schema.attempts_payload_json
                && schema.cards_payload_json
                && schema.items_sequence
                && schema.has_column("journal_submission_attempts", "message_id")
                && schema.has_column("journal_queue_cards", "message_id")
                && schema.has_column("journal_submission_attempts", "dispatch_fence")
        })
    }

    fn dispatch_ownership_checked(
        &self,
        session_id: &str,
    ) -> Result<DispatchOwnership, OrcaReadError> {
        let root = self.root()?;
        let db = root.join("orchestration.db");
        self.with_session(&db, |session| {
            self.dispatch_ownership_in(session, session_id)
        })
    }

    fn dispatch_ownership_in(
        &self,
        session: &dyn SqliteReadSession,
        session_id: &str,
    ) -> Result<DispatchOwnership, OrcaReadError> {
        self.require_table_in(
            session,
            "dispatch_contexts",
            &["assignee_orca_session_id", "status", "completed_at"],
        )?;
        let rows = self.query_in(
            session,
            "SELECT COALESCE(status,'') AS status, completed_at AS completed_at \
             FROM dispatch_contexts WHERE assignee_orca_session_id=?1",
            &[SqlValue::Text(session_id.to_owned())],
        )?;
        let contexts: Vec<DispatchContextRow> = rows
            .iter()
            .map(|row| DispatchContextRow {
                status: row.string_or("status", ""),
                completed_at: match row.get("completed_at") {
                    None | Some(SqlValue::Null) => None,
                    Some(SqlValue::Integer(value)) => Some(*value as f64),
                    Some(SqlValue::Real(value)) => Some(*value),
                    Some(_) => Some(1.0),
                },
            })
            .collect();
        Ok(classify_dispatch_rows(&contexts))
    }

    /// Classify dispatch ownership. Missing SQLite itself is an explicit
    /// unavailable error; busy/WAL/schema/inactive probes fail closed `Unknown`.
    pub fn dispatch_ownership(&self, session_id: &str) -> Result<DispatchOwnership, OrcaReadError> {
        match self.dispatch_ownership_checked(session_id) {
            Ok(ownership) => Ok(ownership),
            Err(error @ OrcaReadError::Unavailable(_)) => Err(error),
            Err(error) if error.is_fail_closed_unknown() => Ok(DispatchOwnership::Unknown),
            Err(error) => Err(error),
        }
    }

    pub fn ownership_for_session(
        &self,
        session_id: &str,
    ) -> Result<DispatchOwnership, OrcaReadError> {
        self.dispatch_ownership(session_id)
    }

    pub fn resolve_orca_role_checked(
        &self,
        thread_id: Option<&str>,
        turn_id: Option<&str>,
        explicit_role: Option<&str>,
    ) -> Result<String, OrcaReadError> {
        let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) else {
            return Ok("unknown".to_owned());
        };
        if thread_id.is_empty() || turn_id.is_empty() {
            return Ok("unknown".to_owned());
        }
        let session = match self.submission_session(thread_id, turn_id) {
            Ok(session) => session,
            Err(error @ OrcaReadError::Unavailable(_))
            | Err(error @ OrcaReadError::Ambiguous(_)) => return Err(error),
            Err(_) => return Ok("unknown".to_owned()),
        };
        let ownership = self.dispatch_ownership(&session)?;
        Ok(match ownership {
            DispatchOwnership::Managed => "structworker".to_owned(),
            DispatchOwnership::Terminated => "terminated_structworker".to_owned(),
            DispatchOwnership::Inactive => {
                if is_nx_orca_role(explicit_role) {
                    explicit_role.unwrap_or("ordinary_chat").to_owned()
                } else {
                    "ordinary_chat".to_owned()
                }
            }
            DispatchOwnership::Unknown => "unknown".to_owned(),
        })
    }

    /// Resolve the factual role, failing closed to `"unknown"` on any error.
    pub fn resolve_orca_role(
        &self,
        thread_id: Option<&str>,
        turn_id: Option<&str>,
        explicit_role: Option<&str>,
    ) -> String {
        self.resolve_orca_role_checked(thread_id, turn_id, explicit_role)
            .unwrap_or_else(|_| "unknown".to_owned())
    }

    pub fn role_for_record(
        &self,
        session_id: &str,
        record: &Json,
    ) -> Result<OrcaRoleInfo, OrcaReadError> {
        let profile = self.read_profile_state()?;
        let root = self.root()?;
        let orchestration = root.join("orchestration.db");
        // Ownership and bot acts must come from one snapshot so a concurrent
        // managed dispatch cannot be paired with a newer/older acts read.
        let (ownership, acts) = self.with_session(&orchestration, |session| {
            let ownership = self.dispatch_ownership_in(session, session_id)?;
            self.require_table_in(session, "bot_conversation_acts_for", &["session_id"])?;
            let acts = !self
                .query_in(
                    session,
                    "SELECT 1 FROM bot_conversation_acts_for \
                     WHERE session_id=?1 LIMIT 1",
                    &[SqlValue::Text(session_id.to_owned())],
                )?
                .is_empty();
            Ok((ownership, acts))
        })?;
        let workspace_id = record
            .get_path(&["location", "workspaceId"])
            .and_then(Json::as_str);
        let asleep = profile.workspace_asleep(workspace_id)
            || profile.bots.as_array().unwrap_or(&[]).iter().any(|bot| {
                bot.str_at("chatSessionId") == Some(session_id)
                    && bot.bool_at("paused") == Some(true)
            });
        if ownership == DispatchOwnership::Managed {
            return Ok(OrcaRoleInfo {
                role: "structworker".to_owned(),
                asleep,
                ownership,
            });
        }
        if ownership == DispatchOwnership::Terminated {
            return Ok(OrcaRoleInfo {
                role: "terminated_structworker".to_owned(),
                asleep,
                ownership,
            });
        }
        if ownership == DispatchOwnership::Unknown {
            return Ok(OrcaRoleInfo {
                role: "unknown".to_owned(),
                asleep,
                ownership,
            });
        }
        let domain = root.join("agent-session-domain.db");
        let pending_reply = self.with_session(&domain, |session| {
            self.require_table_in(
                session,
                "journal_connector_replies",
                &["session_id", "sent_at"],
            )?;
            Ok(!self
                .query_in(
                    session,
                    "SELECT 1 FROM journal_connector_replies \
                     WHERE session_id=?1 AND sent_at IS NULL LIMIT 1",
                    &[SqlValue::Text(session_id.to_owned())],
                )?
                .is_empty())
        })?;
        let links = workspace_links(&profile, session_id);
        let connector_claim = record.get("connectorClaim").is_some_and(Json::truthy);
        let external_link = links
            .iter()
            .any(|link| link.get("bot").and_then(|bot| bot.str_at("kind")) != Some("bot-chat"));
        if pending_reply || connector_claim || external_link {
            return Ok(OrcaRoleInfo {
                role: "external_bot_thread".to_owned(),
                asleep,
                ownership,
            });
        }
        let homes: Vec<&Json> = profile
            .bots
            .as_array()
            .map(|bots| {
                bots.iter()
                    .filter(|bot| bot.str_at("chatSessionId") == Some(session_id))
                    .collect()
            })
            .unwrap_or_default();
        if !homes.is_empty() || acts || !links.is_empty() {
            let local_home = homes.len() == 1
                && homes[0].str_at("hostId") == Some("local")
                && links.iter().all(|link| {
                    link.get("bot").and_then(|bot| bot.str_at("botId")) == homes[0].str_at("id")
                });
            return Ok(OrcaRoleInfo {
                role: if local_home {
                    "local_bot_home".to_owned()
                } else {
                    "bot_thread".to_owned()
                },
                asleep,
                ownership,
            });
        }
        Ok(OrcaRoleInfo {
            role: "ordinary_chat".to_owned(),
            asleep,
            ownership,
        })
    }

    pub fn pending_card(&self, session_id: &str, epoch: &str) -> Result<bool, OrcaReadError> {
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            self.pending_card_in(session, session_id, epoch)
        })
    }

    fn pending_card_in(
        &self,
        session: &dyn SqliteReadSession,
        session_id: &str,
        epoch: &str,
    ) -> Result<bool, OrcaReadError> {
        self.require_table_in(
            session,
            "journal_queue_cards",
            &["session_id", "epoch", "state"],
        )?;
        Ok(!self
            .query_in(
                session,
                "SELECT 1 FROM journal_queue_cards \
                 WHERE session_id=?1 AND epoch=?2 \
                   AND COALESCE(state,'') NOT IN ('dispatched','withdrawn') LIMIT 1",
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                ],
            )?
            .is_empty())
    }

    pub fn idle_journal(
        &self,
        session_id: &str,
        epoch: &str,
        item: &Json,
        fence: i64,
        notice: bool,
    ) -> Result<Option<HeldNotice>, OrcaJournalError> {
        let root = self.root().map_err(OrcaJournalError::from)?;
        let db = root.join("agent-session-domain.db");
        self.with_journal_session(&db, |session| {
            self.idle_journal_in(session, session_id, epoch, item, fence, notice)
        })
    }

    fn idle_journal_in(
        &self,
        session: &dyn SqliteReadSession,
        session_id: &str,
        epoch: &str,
        item: &Json,
        fence: i64,
        notice: bool,
    ) -> Result<Option<HeldNotice>, OrcaJournalError> {
        let schema = self
            .probe_journal_schema_in(session)
            .map_err(OrcaJournalError::from)?;
        let thread_id = item
            .str_at("thread_id")
            .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
        let turn_id = item
            .str_at("turn_id")
            .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
        let limited = item.str_at("failure_kind") == Some("usage_limit");
        let sequence = if schema.has_column("journal_submission_attempts", "accepted_sequence") {
            "a.accepted_sequence"
        } else {
            "NULL"
        };
        let pending = if schema.has_column("journal_items", "unverified_end") {
            "original.unverified_end"
        } else {
            "0"
        };
        let steer = if limited && schema.attempts_steer_turn_item_id {
            "a.steer_turn_item_id"
        } else {
            "NULL"
        };
        let scope = if limited {
            "json_extract(original.payload_json,'$.turnScope.turnItemId')"
        } else {
            "NULL"
        };
        let owner = if limited {
            "original.owner_fence"
        } else {
            "NULL"
        };
        let mut flags = String::new();
        if schema.attempts_signed_out {
            flags.push_str(" AND NOT a.signed_out");
        }
        if schema.items_signed_out {
            flags.push_str(" AND NOT original.signed_out");
        }
        let sql = format!(
            "SELECT c.queue_manual_stop_json AS manual_stop, \
                    c.queue_latest_stop_json AS latest_stop, \
                    {sequence} AS accepted_sequence, \
                    original.ordinal AS original_ordinal, \
                    {pending} AS unverified_end, \
                    original.item_id AS item_id, \
                    {steer} AS steer_turn_item_id, \
                    {scope} AS turn_scope, \
                    {owner} AS owner_fence \
             FROM journal_submission_attempts a \
             JOIN journal_items original USING(session_id, epoch, item_id) \
             JOIN journal_chat_state c USING(session_id, epoch) \
             WHERE a.session_id=?1 AND a.epoch=?2 AND a.codex_thread_id=?3 \
               AND a.codex_turn_id=?4 AND a.dispatch_fence=?5 {flags} \
               AND a.current=1 AND a.dispatch_state='accepted' \
               AND original.message_role='user' \
             ORDER BY original.ordinal"
        );
        let rows = self
            .query_in(
                session,
                &sql,
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Text(thread_id.to_owned()),
                    SqlValue::Text(turn_id.to_owned()),
                    SqlValue::Integer(fence),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        if rows.is_empty() {
            return Err(OrcaJournalError::Excluded(
                "orca_submission_unverified".to_owned(),
            ));
        }
        let first = rows[0]
            .int("original_ordinal")
            .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
        let first_item = rows[0].str("item_id").unwrap_or("").to_owned();
        let mut owned: HashSet<(i64, String)> = HashSet::from([(first, first_item)]);
        if limited
            && (rows[0].str("steer_turn_item_id").is_some() || rows[0].str("turn_scope").is_some())
        {
            return Err(OrcaJournalError::Excluded("orca_new_input".to_owned()));
        }
        let mut bounds: Option<UsageLimitBounds> = None;
        if limited {
            let bounds_value = self.usage_limit_bounds_in(
                session,
                session_id,
                epoch,
                thread_id,
                turn_id,
                Some(fence),
            )?;
            if rows.len() > 1 {
                if first >= bounds_value.opened_ordinal {
                    return Err(OrcaJournalError::Excluded("orca_new_input".to_owned()));
                }
                for row in rows.iter().skip(1) {
                    let ordinal = row.int("original_ordinal").ok_or_else(|| {
                        OrcaJournalError::Excluded("orca_schema_drift".to_owned())
                    })?;
                    let item_id = row.str("item_id").unwrap_or("").to_owned();
                    let target = row.str("steer_turn_item_id");
                    let scope_id = row.str("turn_scope");
                    let owner_fence = row.int("owner_fence");
                    if !(bounds_value.opened_ordinal < ordinal
                        && ordinal < bounds_value.failed_ordinal
                        && target == scope_id
                        && target == Some(bounds_value.cut.turn_item_id.as_str())
                        && owner_fence == Some(fence))
                    {
                        return Err(OrcaJournalError::Excluded("orca_new_input".to_owned()));
                    }
                    owned.insert((ordinal, item_id));
                }
            }
            bounds = Some(bounds_value);
        }
        let users = self
            .query_in(
                session,
                "SELECT ordinal, item_id FROM journal_items \
                 WHERE session_id=?1 AND epoch=?2 AND message_role='user' AND ordinal>=?3",
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Integer(first),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        for user in users {
            let ordinal = user
                .int("ordinal")
                .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
            let item_id = user.str("item_id").unwrap_or("").to_owned();
            if !owned.contains(&(ordinal, item_id)) {
                return Err(OrcaJournalError::Excluded("orca_new_input".to_owned()));
            }
        }
        let queued = self
            .pending_card_in(session, session_id, epoch)
            .map_err(OrcaJournalError::from)?;
        let live = self
            .query_in(
                session,
                "SELECT 1 FROM journal_items \
                 WHERE session_id=?1 AND epoch=?2 AND live_work LIMIT 1",
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        if !live.is_empty() {
            return Err(if queued {
                OrcaJournalError::QueuePending {
                    session: session_id.to_owned(),
                    epoch: epoch.to_owned(),
                    fence,
                }
            } else {
                OrcaJournalError::Excluded("orca_live_work".to_owned())
            });
        }
        for row in &rows {
            let manual = parse_stop_document(row.get("manual_stop"))?;
            let latest = parse_stop_document(row.get("latest_stop"))?;
            let accepted = row.int("accepted_sequence");
            for (is_manual, stop) in [(true, manual), (false, latest)] {
                let Some(stop) = stop else {
                    continue;
                };
                if (is_manual || stop.reason.as_deref() == Some("user-stop"))
                    && (stop.turn_id.as_deref() == Some(turn_id)
                        || !accepted.is_some_and(|value| value != 0)
                        || accepted.is_some_and(|value| stop.sequence >= value))
                {
                    return Err(OrcaJournalError::Excluded("user_stop".to_owned()));
                }
            }
            let unverified = row.int("unverified_end").unwrap_or(0);
            if unverified != 0 {
                return Err(if queued {
                    OrcaJournalError::QueuePending {
                        session: session_id.to_owned(),
                        epoch: epoch.to_owned(),
                        fence,
                    }
                } else {
                    OrcaJournalError::Excluded("orca_end_pending".to_owned())
                });
            }
        }
        if schema.ended_turn_counts {
            let ended = self
                .query_in(
                    session,
                    "SELECT 1 FROM journal_ended_turn_counts \
                     WHERE session_id=?1 AND epoch=?2 AND count<=0 LIMIT 1",
                    &[
                        SqlValue::Text(session_id.to_owned()),
                        SqlValue::Text(epoch.to_owned()),
                    ],
                )
                .map_err(OrcaJournalError::from)?;
            if !ended.is_empty() {
                return Err(if queued {
                    OrcaJournalError::QueuePending {
                        session: session_id.to_owned(),
                        epoch: epoch.to_owned(),
                        fence,
                    }
                } else {
                    OrcaJournalError::Excluded("orca_end_pending".to_owned())
                });
            }
        }
        let held = if queued && notice {
            self.held_notice_in(HeldNoticeCheck {
                session,
                session_id,
                epoch,
                item,
                fence,
                schema: &schema,
                bounds: bounds.as_ref(),
            })?
        } else {
            None
        };
        if queued && held.is_none() {
            return Err(OrcaJournalError::QueuePending {
                session: session_id.to_owned(),
                epoch: epoch.to_owned(),
                fence,
            });
        }
        if notice {
            let expected = held.as_ref().map(HeldNotice::to_json).unwrap_or(Json::Null);
            if let Some(existing) = item.get("_held_notice") {
                if existing != &expected {
                    return Err(OrcaJournalError::Excluded("orca_queue_review".to_owned()));
                }
            }
        }
        Ok(if notice { held } else { None })
    }

    pub fn check_held_notice(
        &self,
        session_id: &str,
        epoch: &str,
        item: &Json,
        fence: i64,
    ) -> Result<Option<HeldNotice>, OrcaJournalError> {
        let root = self.root().map_err(OrcaJournalError::from)?;
        let db = root.join("agent-session-domain.db");
        self.with_journal_session(&db, |session| {
            let schema = self
                .probe_journal_schema_in(session)
                .map_err(OrcaJournalError::from)?;
            self.held_notice_in(HeldNoticeCheck {
                session,
                session_id,
                epoch,
                item,
                fence,
                schema: &schema,
                bounds: None,
            })
        })
    }

    fn held_notice_in(
        &self,
        check: HeldNoticeCheck<'_>,
    ) -> Result<Option<HeldNotice>, OrcaJournalError> {
        let HeldNoticeCheck {
            session,
            session_id,
            epoch,
            item,
            fence,
            schema,
            bounds,
        } = check;
        if item.str_at("failure_kind") != Some("usage_limit")
            || !matches!(item.str_at("source"), Some("auto-limit" | "manual"))
            || item.str_at("operation_id").is_none_or(str::is_empty)
            || item.get("queue_watch").is_some_and(Json::truthy)
            || item.get("target_review").is_some_and(Json::truthy)
            || item.get("missed_operation").is_some_and(Json::truthy)
            || item.get("require_cancel").is_some_and(Json::truthy)
        {
            return Ok(None);
        }
        let columns = schema.held_notice_columns();
        if !columns.all_present() {
            return Ok(None);
        }
        let rows = self
            .query_in(
                session,
                "SELECT c.message_id AS message_id, c.state AS state, c.revision AS revision, \
                        c.payload_json AS payload_json, r.accepted_at AS accepted_at, \
                        r.caller_key AS caller_key, r.method AS method, r.status AS status \
                 FROM journal_queue_cards c \
                 LEFT JOIN agent_session_command_receipts r \
                   ON r.session_id=c.session_id AND r.operation_id=c.message_id \
                  AND r.caller_key='trusted-local:orchestration:session:'||c.session_id \
                  AND r.method='agentSession.send' AND r.status='accepted' \
                 WHERE c.session_id=?1 AND c.epoch=?2 \
                   AND COALESCE(c.state,'') NOT IN ('dispatched','withdrawn') \
                 LIMIT 2",
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        if rows.len() != 1 {
            return Ok(None);
        }
        let row = &rows[0];
        let state = row.str("state").unwrap_or("");
        let revision = row.int("revision");
        let message_id = row.str("message_id").unwrap_or("").to_owned();
        if state != "waiting" || revision != Some(1) || message_id.is_empty() {
            return Ok(None);
        }
        let payload_json = row.str("payload_json").map(str::to_owned);
        let receipt = if row.str("caller_key").is_some()
            || row.str("method").is_some()
            || row.str("status").is_some()
            || row.get("accepted_at").is_some_and(|value| !value.is_null())
        {
            Some(CommandReceipt {
                accepted_at: row.int("accepted_at"),
                caller_key: row.str("caller_key").unwrap_or("").to_owned(),
                method: row.str("method").unwrap_or("").to_owned(),
                status: row.str("status").unwrap_or("").to_owned(),
            })
        } else {
            None
        };
        let card = QueueCard {
            session_id: session_id.to_owned(),
            epoch: epoch.to_owned(),
            message_id,
            state: state.to_owned(),
            revision,
            payload_json,
            receipt,
        };
        let (sequence, clean) = card.payload_state();
        if !clean {
            return Ok(None);
        }
        let Some(_sequence) = sequence else {
            return Ok(None);
        };
        let bounds_value = if let Some(bounds) = bounds {
            bounds.clone()
        } else {
            match self.usage_limit_bounds_in(
                session,
                session_id,
                epoch,
                item.str_at("thread_id").unwrap_or(""),
                item.str_at("turn_id").unwrap_or(""),
                Some(fence),
            ) {
                Ok(bounds) => bounds,
                Err(_) => return Ok(None),
            }
        };
        let status_rows = self
            .query_in(
                session,
                "SELECT sequence FROM journal_items \
                 WHERE session_id=?1 AND epoch=?2 AND ordinal=?3 \
                   AND kind='status' AND owner_fence=?4",
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Integer(bounds_value.failed_ordinal),
                    SqlValue::Integer(fence),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        let status_sequence = if status_rows.len() == 1 {
            status_rows[0].int("sequence")
        } else {
            None
        };
        let commit_fence = item.int_at("commit_fence").unwrap_or(fence);
        let cards = [card];
        let input = HeldNoticeInput {
            session: session_id,
            epoch,
            item,
            commit_fence,
            columns,
            cards: &cards,
            failure_bounds_verified: true,
            status_sequence,
            manual_stop: false,
            extra_user_input: false,
        };
        Ok(evaluate_held_notice(&input).ok())
    }

    fn usage_limit_bounds_checked(
        &self,
        session_id: &str,
        epoch: &str,
        thread_id: &str,
        provider_turn_id: &str,
        required_owner_fence: Option<i64>,
    ) -> Result<UsageLimitBounds, OrcaJournalError> {
        let root = self.root().map_err(OrcaJournalError::from)?;
        let db = root.join("agent-session-domain.db");
        self.with_journal_session(&db, |session| {
            self.usage_limit_bounds_in(
                session,
                session_id,
                epoch,
                thread_id,
                provider_turn_id,
                required_owner_fence,
            )
        })
    }

    fn usage_limit_bounds_in(
        &self,
        session: &dyn SqliteReadSession,
        session_id: &str,
        epoch: &str,
        thread_id: &str,
        provider_turn_id: &str,
        required_owner_fence: Option<i64>,
    ) -> Result<UsageLimitBounds, OrcaJournalError> {
        let tables = self
            .probe_selected_in(
                session,
                &[
                    (
                        "journal_items",
                        &[
                            "session_id",
                            "epoch",
                            "item_id",
                            "kind",
                            "ordinal",
                            "provider_turn_id",
                            "owner_fence",
                            "root",
                            "hidden",
                            "lifecycle_state",
                            "payload_json",
                        ],
                    ),
                    (
                        "journal_submission_attempts",
                        &[
                            "session_id",
                            "epoch",
                            "ordinal",
                            "current",
                            "dispatch_state",
                            "dispatch_fence",
                            "codex_thread_id",
                            "codex_turn_id",
                        ],
                    ),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        let json_available = session
            .has_json_extract()
            .map_err(|error| OrcaJournalError::from(OrcaReadError::from_sqlite(error)))?;
        if !json_available {
            return Err(OrcaJournalError::Excluded("orca_schema_drift".to_owned()));
        }
        let mut rank = vec!["ordinal"];
        if column_has(&tables, "journal_submission_attempts", "attempt_sequence") {
            rank.push("attempt_sequence");
        }
        if column_has(&tables, "journal_submission_attempts", "attempt_index") {
            rank.push("attempt_index");
        }
        let left = rank
            .iter()
            .map(|column| format!("b.{column}"))
            .collect::<Vec<_>>()
            .join(",");
        let right = rank
            .iter()
            .map(|column| format!("a.{column}"))
            .collect::<Vec<_>>()
            .join(",");
        let completed = if column_has(&tables, "journal_items", "turn_completed_at") {
            "CAST(t.turn_completed_at AS INTEGER)"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT {completed} AS completed_ms, t.item_id AS item_id, t.owner_fence AS turn_owner, \
                    s.owner_fence AS status_owner, s.root AS root, s.hidden AS hidden, \
                    s.payload_json AS payload_json, a.dispatch_fence AS accepted, \
                    t.ordinal AS turn_ordinal, s.ordinal AS status_ordinal \
             FROM journal_items t \
             JOIN journal_items s USING(session_id, epoch) \
             JOIN journal_submission_attempts a USING(session_id, epoch) \
             WHERE t.session_id=?1 AND t.epoch=?2 AND t.provider_turn_id=?3 \
               AND t.kind='turn' AND t.lifecycle_state='completed' \
               AND t.root=1 AND t.hidden=0 \
               AND a.codex_thread_id=?4 AND a.codex_turn_id=t.provider_turn_id \
               AND a.current=1 AND a.dispatch_state='accepted' \
               AND NOT EXISTS ( \
                 SELECT 1 FROM journal_submission_attempts b \
                 WHERE b.session_id=a.session_id AND b.epoch=a.epoch \
                   AND b.codex_thread_id=a.codex_thread_id \
                   AND b.codex_turn_id=a.codex_turn_id \
                   AND b.current=1 AND b.dispatch_state='accepted' \
                   AND ({left}) > ({right}) \
               ) \
               AND s.kind='status' AND s.ordinal>t.ordinal \
               AND json_extract(s.payload_json,'$.turnScope.turnItemId')=t.item_id \
               AND json_extract(s.payload_json,'$.body.failure.kind')='usageLimitReached'"
        );
        let rows = self
            .query_in(
                session,
                &sql,
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Text(provider_turn_id.to_owned()),
                    SqlValue::Text(thread_id.to_owned()),
                ],
            )
            .map_err(OrcaJournalError::from)?;
        let mut facts: BTreeSet<(String, i64, i64)> = BTreeSet::new();
        let mut any_root_hidden = false;
        let mut failed_ordinal: Option<i64> = None;
        let mut opened_ordinal: Option<i64> = None;
        for row in &rows {
            let turn = row.str("item_id").unwrap_or("");
            let owner = row.int("turn_owner");
            let status_owner = row.int("status_owner");
            let accepted = row.int("accepted");
            let root = row.int("root");
            let hidden = row.int("hidden");
            let (Some(owner), Some(status_owner), Some(accepted)) = (owner, status_owner, accepted)
            else {
                return Err(OrcaJournalError::Excluded(
                    "orca_limit_unverified".to_owned(),
                ));
            };
            if turn.is_empty()
                || owner <= 0
                || owner != status_owner
                || owner != accepted
                || required_owner_fence.is_some_and(|required| owner != required)
            {
                return Err(OrcaJournalError::Excluded(
                    "orca_limit_unverified".to_owned(),
                ));
            }
            if root == Some(1) && hidden == Some(0) {
                any_root_hidden = true;
            }
            let payload = row
                .str("payload_json")
                .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
            let document = Json::parse(payload)
                .map_err(|_| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
            let mut cursor = &document;
            for key in ["body", "failure", "usageLimit"] {
                cursor = cursor
                    .get(key)
                    .filter(|value| matches!(value, Json::Object(_)))
                    .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
            }
            let resets = match cursor.get("resetsAt") {
                Some(Json::Int(value))
                    if (1_000_000_000_000..10_000_000_000_000).contains(value) =>
                {
                    *value
                }
                _ => {
                    return Err(OrcaJournalError::Excluded(
                        "orca_limit_unverified".to_owned(),
                    ))
                }
            };
            facts.insert((turn.to_owned(), owner, resets));
            if opened_ordinal.is_none() {
                opened_ordinal = row.int("turn_ordinal");
            }
            if let Some(status_ordinal) = row.int("status_ordinal") {
                failed_ordinal = Some(
                    failed_ordinal.map_or(status_ordinal, |current| current.min(status_ordinal)),
                );
            }
        }
        if facts.len() != 1 || !any_root_hidden {
            return Err(OrcaJournalError::Excluded(
                "orca_limit_unverified".to_owned(),
            ));
        }
        let (turn_item_id, owner_fence, resets_at_ms) =
            facts.into_iter().next().unwrap_or_default();
        let opened_ordinal = opened_ordinal
            .ok_or_else(|| OrcaJournalError::Excluded("orca_limit_unverified".to_owned()))?;
        let failed_ordinal = failed_ordinal
            .ok_or_else(|| OrcaJournalError::Excluded("orca_limit_unverified".to_owned()))?;
        Ok(UsageLimitBounds {
            cut: UsageLimitCut {
                completed_ms: rows.first().and_then(|r| r.int("completed_ms")),
                turn_item_id,
                owner_fence,
                resets_at_ms,
            },
            opened_ordinal,
            failed_ordinal,
        })
    }

    pub fn usage_limit_cut(
        &self,
        session_id: &str,
        epoch: &str,
        thread_id: &str,
        provider_turn_id: &str,
        required_owner_fence: Option<i64>,
    ) -> Result<UsageLimitCut, OrcaJournalError> {
        self.usage_limit_bounds_checked(
            session_id,
            epoch,
            thread_id,
            provider_turn_id,
            required_owner_fence,
        )
        .map(|bounds| bounds.cut)
    }

    pub fn usage_limit_bounds(
        &self,
        session_id: &str,
        epoch: &str,
        thread_id: &str,
        provider_turn_id: &str,
        required_owner_fence: Option<i64>,
    ) -> Result<UsageLimitBounds, OrcaJournalError> {
        self.usage_limit_bounds_checked(
            session_id,
            epoch,
            thread_id,
            provider_turn_id,
            required_owner_fence,
        )
    }

    /// Only a fresh failure from a system Bot launched under the current
    /// credentials can initiate an account change. Never send from this probe.
    pub fn orca_limit_trigger(
        &self,
        home: &Path,
        ledger: &ContinuationStore,
        now: i64,
        digest: &str,
        only: Option<&str>,
    ) -> Option<Json> {
        if ledger.blocked {
            return None;
        }
        let auth = nx_vault::credential::credential_facts(&home.join("auth.json"))?;
        if auth.digest != digest {
            return None;
        }
        // The scheduler's wall clock is in seconds, while the host records
        // commits in milliseconds. Include the already-visible current second.
        let ms = now.checked_mul(1000)?.checked_add(999)?;
        self.quota_failure_heads(ms.saturating_sub(300_000), ms, only)
            .ok()?
            .into_iter()
            .find_map(|(id, thread, turn)| {
                if !crate::resume_dispatch::valid_thread_id(&thread)
                    || !crate::resume_dispatch::valid_thread_id(&turn)
                {
                    return None;
                }
                let b = self
                    .submission_binding(&thread, &turn, None, Some(home))
                    .ok()?;
                let start = b.owner_start_ms?;
                let submitted = b.submitted_ms?;
                if b.session_id != id
                    || !(is_nx_orca_role(Some(&b.role)) || b.role == "structworker")
                    || !b.latest_submission
                    || !b.system_route
                    || b.provider_change_pending
                    || b.asleep
                    || b.claim_status.as_deref() != Some("live")
                    || b.unreconciled != Some(false)
                    || b.fence <= 0
                    || b.runtime_fence != Some(b.fence)
                    || b.launched_fence != Some(b.fence)
                    || start <= auth.mtime_ms()
                    || submitted < start
                    || submitted > ms
                {
                    return None;
                }
                let cut = self
                    .usage_limit_cut(&id, &b.epoch, &thread, &turn, Some(b.fence))
                    .ok()?;
                // Older Orca versions only record submission time.
                let completed = cut.completed_ms.unwrap_or(submitted);
                if completed < submitted
                    || !(ms.saturating_sub(300_000)..=ms).contains(&completed)
                    || (b.role != "structworker"
                        && b.native_continue_pending
                        && b.native_turn
                            .as_deref()
                            .is_none_or(|t| t == cut.turn_item_id))
                    || cut.resets_at_ms <= ms
                    || b.cancelled_turn.as_deref() == Some(&cut.turn_item_id)
                {
                    return None;
                }
                let row = Json::object([
                    ("thread_id", Json::from(&thread)),
                    ("turn_id", Json::from(&turn)),
                    ("failure_kind", "usage_limit".into()),
                    ("route", "orca".into()),
                    ("orca_role", Json::from(&b.role)),
                    ("orca_proof", "live_system_v1".into()),
                    ("session", id.as_str().into()),
                    ("epoch", b.epoch.as_str().into()),
                    ("owner_start", start.into()),
                    ("fence", b.fence.into()),
                    ("submitted", submitted.into()),
                    ("completed", completed.into()),
                    ("completion_recorded", cut.completed_ms.is_some().into()),
                    ("orca_turn_item", cut.turn_item_id.into()),
                    ("orca_reset_ms", cut.resets_at_ms.into()),
                    ("origin_auth_sha", digest.into()),
                ]);
                if ledger.consumed(&row)
                    || ledger
                        .data
                        .get("work")
                        .and_then(|w| w.get(&thread))
                        .is_some_and(|r| {
                            r.str_at("turn_id") == Some(&turn)
                                || !matches!(r.str_at("state"), Some("done" | "retired"))
                                || ["hidden", "paused", "unresolved"]
                                    .iter()
                                    .any(|k| r.get(k).is_some_and(Json::truthy))
                        })
                {
                    return None;
                }
                self.idle_journal(&id, &b.epoch, &row, b.fence, false)
                    .ok()?;
                Some(row)
            })
    }

    pub fn owner_evidence(
        &self,
        codex_home: &Path,
        item: &Json,
    ) -> Result<Option<OwnerEvidence>, OrcaReadError> {
        let (Some(thread_id), Some(turn_id)) = (item.str_at("thread_id"), item.str_at("turn_id"))
        else {
            return Ok(None);
        };
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        let result = self.with_session(&db, |session| {
            let rows = self.query_in(
                session,
                "SELECT a.dispatch_fence AS dispatch_fence, r.record_json AS record_json \
                 FROM journal_submission_attempts a \
                 JOIN journal_chat_state USING(session_id, epoch) \
                 JOIN agent_session_records r USING(session_id) \
                 WHERE a.codex_thread_id=?1 AND a.codex_turn_id=?2 \
                   AND a.current=1 AND a.dispatch_state='accepted' \
                   AND a.ordinal=(SELECT MAX(b.ordinal) FROM journal_submission_attempts b \
                     WHERE b.session_id=a.session_id AND b.epoch=a.epoch \
                       AND b.codex_thread_id=a.codex_thread_id \
                       AND b.codex_turn_id=a.codex_turn_id \
                       AND b.current=1 AND b.dispatch_state='accepted') \
                 ORDER BY a.ordinal DESC LIMIT 2",
                &[
                    SqlValue::Text(thread_id.to_owned()),
                    SqlValue::Text(turn_id.to_owned()),
                ],
            )?;
            if rows.len() != 1 {
                return Ok(None);
            }
            let dispatch_fence = rows[0].int("dispatch_fence");
            let Some(raw) = rows[0].str("record_json") else {
                return Ok(None);
            };
            let Ok(record) = Json::parse(raw) else {
                return Ok(None);
            };
            let Some(lease) = record.get("lease").and_then(Json::as_object) else {
                return Ok(None);
            };
            let lease_json = Json::Object(lease.to_vec());
            let owner = lease_json
                .get("ownerProcess")
                .filter(|value| value.as_object().is_some());
            let launched = record
                .get("launchedAccount")
                .filter(|value| value.as_object().is_some());
            let auth = codex_home.join("auth.json");
            let auth_mtime_ms = file_mtime_ms(&auth);
            Ok(Some(OwnerEvidence {
                dispatch_fence,
                runtime: lease_json.int_at("runtimeFence"),
                claim_status: lease_json.str_at("claimStatus").map(str::to_owned),
                unreconciled: lease_json.bool_at("unreconciled"),
                owner_start_ms: owner.and_then(|value| value.int_at("processStartTimeMs")),
                launched_fence: launched.and_then(|value| value.int_at("fence")),
                launched_route: launched
                    .and_then(|value| value.str_at("route"))
                    .map(str::to_owned),
                auth_mtime_ms,
            }))
        });
        match result {
            Ok(value) => Ok(value),
            Err(OrcaReadError::Unavailable(message)) => Err(OrcaReadError::Unavailable(message)),
            Err(_) => Ok(None),
        }
    }

    /// Continuation state is only ever accessed through an explicitly
    /// configured NX data directory (constructor/env). Never derive one under
    /// the Orca root.
    pub fn continuation_dir(&self) -> Option<PathBuf> {
        self.store_dir
            .clone()
            .filter(|path| !path.as_os_str().is_empty())
    }

    fn load_store_rows(
        &self,
        details: bool,
    ) -> Result<(Vec<Json>, Vec<SwitchFact>, bool), OrcaReadError> {
        let Some(dir) = self.continuation_dir() else {
            return Ok((Vec::new(), Vec::new(), false));
        };
        let store = ContinuationStore::open(&dir, now_unix())
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        let blocked = store.blocked;
        let mut rows = store.work_rows();
        if !blocked {
            for attempt in store.attempts() {
                let cut = &attempt.action().cut;
                let existing = rows.iter().position(|row| {
                    row.str_at("thread_id") == Some(&cut.target.provider_thread)
                        && row.str_at("turn_id") == Some(&cut.old_turn)
                });
                let visible = store.attempt_is_visible(attempt);
                match existing {
                    Some(index) if visible => {
                        let projection = nx_continuation::presenter::attempt_row(attempt);
                        for (key, value) in projection.as_object().unwrap_or_default() {
                            rows[index].set(key, value.clone());
                        }
                    }
                    Some(index) => {
                        rows.remove(index);
                    }
                    None if details && visible => {
                        rows.push(nx_continuation::presenter::attempt_row(attempt))
                    }
                    None => (),
                }
            }
        }
        rows.retain(|row| !row.get("hidden").is_some_and(Json::truthy));
        if details {
            if let Some(history) = store.data.get("history").and_then(Json::as_array) {
                rows.extend(
                    history
                        .iter()
                        .filter(|row| {
                            !store.attempts().any(|attempt| {
                                let cut = &attempt.action().cut;
                                row.str_at("thread_id") == Some(&cut.target.provider_thread)
                                    && row.str_at("turn_id") == Some(&cut.old_turn)
                            })
                        })
                        .cloned(),
                );
            }
        }
        let switches = SwitchFact::from_switches(&store.data);
        Ok((rows, switches, blocked))
    }

    fn read_record_metadata(&self) -> BTreeMap<String, Json> {
        let mut metadata = BTreeMap::new();
        let Ok(root) = self.root() else {
            return metadata;
        };
        let db = root.join("agent-session-domain.db");
        let Ok(rows) = self.with_session(&db, |session| {
            self.query_in(
                session,
                "SELECT record_json FROM agent_session_records",
                &[],
            )
        }) else {
            return metadata;
        };
        for row in rows {
            let Some(raw) = row.str("record_json") else {
                continue;
            };
            let Ok(record) = Json::parse(raw) else {
                continue;
            };
            let title = ["conversationName", "title", "name"]
                .into_iter()
                .filter_map(|key| record.str_at(key))
                .map(str::trim)
                .find(|name| !name.is_empty())
                .map(|name| Json::from(name.chars().take(240).collect::<String>()))
                .unwrap_or(Json::Null);
            let kind = record
                .get("kind")
                .cloned()
                .unwrap_or_else(|| Json::from("unknown"));
            let parent_id = record
                .get("parentId")
                .or_else(|| record.get("parent_id"))
                .cloned()
                .unwrap_or(Json::Null);
            let info = Json::object([("kind", kind), ("title", title), ("parent_id", parent_id)]);
            if let Some(chain) = record.get("providerHandleChain").and_then(Json::as_array) {
                for entry in chain {
                    if let Some(thread_id) = entry
                        .get_path(&["handle", "threadId"])
                        .and_then(Json::as_str)
                    {
                        metadata.insert(thread_id.to_owned(), info.clone());
                    }
                }
            }
        }
        metadata
    }

    pub fn continuation_snapshot(&self, details: bool) -> Result<ResumeSnapshot, OrcaReadError> {
        let profile = self.read_profile_state()?;
        if profile.self_managed() {
            return Ok(ResumeSnapshot {
                groups: Vec::new(),
                summary: None,
                blocked: false,
                self_managed: true,
            });
        }
        let (mut rows, switches, blocked) = self.load_store_rows(details)?;
        if details {
            for row in &mut rows {
                if row.str_at("route") == Some("orca")
                    && row.str_at("reason") == Some("orca_ambiguous_place")
                    && self.resolve_orca_role(row.str_at("thread_id"), row.str_at("turn_id"), None)
                        == "terminated_structworker"
                {
                    row.set("state", "skipped".into());
                    row.set("reason", "orca_dispatch_ended".into());
                    row.set(
                        "note",
                        nx_continuation::model::note("orca_dispatch_ended")
                            .unwrap()
                            .into(),
                    );
                }
            }
        }
        // External read-only metadata I/O happens after the continuation store
        // lock has been released by ContinuationStore::open.
        let metadata = if details {
            self.read_record_metadata()
        } else {
            BTreeMap::new()
        };
        let now = now_unix();
        let retry_ready = |_row: &Json| false;
        let lookup = |thread: &str| {
            metadata.get(thread).cloned().unwrap_or_else(|| {
                Json::object([
                    ("kind", Json::from("unknown")),
                    ("title", Json::Null),
                    ("parent_id", Json::Null),
                ])
            })
        };
        let options = PresenterOptions {
            details,
            retry_ready: Some(&retry_ready),
            metadata: Some(&lookup),
        };
        let groups = build_groups(&rows, &switches, now, &options);
        let summary = if details {
            None
        } else {
            build_summary(&groups, None, now)
        };
        Ok(ResumeSnapshot {
            groups,
            summary,
            blocked,
            self_managed: false,
        })
    }

    pub fn resume_groups(&self, details: bool) -> Result<Vec<Json>, OrcaReadError> {
        self.continuation_snapshot(details)
            .map(|snapshot| snapshot.groups)
    }

    pub fn continuation_summary(&self) -> Result<Option<Json>, OrcaReadError> {
        self.continuation_snapshot(false)
            .map(|snapshot| snapshot.summary)
    }

    /// Claim one continuation row exactly once in the application store.
    ///
    /// This writes only to the configured NX continuation store (never an Orca
    /// database). A restart re-reads the append-only ledger, so the second
    /// claim returns `false` instead of duplicating a send.
    pub fn claim_once(&self, row: &mut Json) -> Result<bool, OrcaReadError> {
        use nx_continuation::store::AppendMode;
        let Some(dir) = self.continuation_dir() else {
            return Err(OrcaReadError::Unavailable(
                "no continuation store directory configured".to_owned(),
            ));
        };
        let mut store = ContinuationStore::open(&dir, now_unix())
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        store
            .transaction(now_unix(), |store| {
                store.append(row, AppendMode::Claim, now_unix())
            })
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))
    }

    fn normalized_home(path: &str) -> String {
        path.replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }

    fn record_account_home_matches(
        record: &Json,
        codex_home: Option<&Path>,
    ) -> Result<(), OrcaReadError> {
        let Some(home) = codex_home else {
            return Ok(());
        };
        let expected = Self::normalized_home(&home.to_string_lossy());
        let check = |value: &Json| -> Result<(), OrcaReadError> {
            if value.str_at("variable") != Some("CODEX_HOME") {
                return Err(OrcaReadError::NotFound("orca_account_home".to_owned()));
            }
            let Some(path) = value.str_at("path") else {
                return Err(OrcaReadError::NotFound("orca_account_home".to_owned()));
            };
            if Self::normalized_home(path) != expected {
                return Err(OrcaReadError::NotFound("orca_account_home".to_owned()));
            }
            Ok(())
        };
        let account_home = record
            .get("accountHome")
            .ok_or_else(|| OrcaReadError::Schema("accountHome missing".to_owned()))?;
        check(account_home)?;
        if let Some(launched) = record
            .get("launchedAccount")
            .filter(|value| matches!(value, Json::Object(_)))
        {
            let launched_home = launched
                .get("accountHome")
                .ok_or_else(|| OrcaReadError::Schema("launchedAccount.accountHome".to_owned()))?;
            check(launched_home)?;
        }
        Ok(())
    }

    /// Resolve one exact accepted submission, its role and process evidence.
    pub fn submission_binding(
        &self,
        thread_id: &str,
        turn_id: &str,
        _explicit_role: Option<&str>,
        codex_home: Option<&Path>,
    ) -> Result<SubmissionBinding, OrcaReadError> {
        self.read_submission_binding(thread_id, turn_id, codex_home, false)
            .map(|(binding, _)| binding)
    }

    pub(crate) fn shadow_binding(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<(SubmissionBinding, Json), OrcaReadError> {
        self.read_submission_binding(thread_id, turn_id, None, true)
    }

    fn read_submission_binding(
        &self,
        thread_id: &str,
        turn_id: &str,
        codex_home: Option<&Path>,
        shadow: bool,
    ) -> Result<(SubmissionBinding, Json), OrcaReadError> {
        let profile = self.read_profile_state()?;
        if !shadow && profile.self_managed() {
            return Err(OrcaReadError::SelfManaged);
        }
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        let rows = self.with_session(&db, |session| {
            self.require_table_in(
                session,
                "journal_submission_attempts",
                &[
                    "session_id",
                    "epoch",
                    "ordinal",
                    "current",
                    "dispatch_state",
                    "dispatch_fence",
                    "codex_thread_id",
                    "codex_turn_id",
                ],
            )?;
            self.require_table_in(session, "journal_chat_state", &["session_id", "epoch"])?;
            self.require_table_in(session, "agent_session_records", &["session_id", "record_json"])?;
            self.require_table_in(session, "agent_session_tabs", &["session_id"])?;
            self.require_table_in(session, "agent_session_background", &["session_id"])?;
            self.query_in(
                session,
                "SELECT a.session_id AS session_id, a.epoch AS epoch, \
                 a.dispatch_fence AS dispatch_fence, r.record_json AS record_json, \
                 a.submitted_at AS submitted_ms, a.ordinal AS attempt_ordinal, \
                 (SELECT MIN(old.submitted_at) FROM journal_submission_attempts old \
                  WHERE old.session_id=a.session_id AND old.epoch=a.epoch AND old.dispatch_fence=a.dispatch_fence \
                  AND old.codex_thread_id=a.codex_thread_id AND old.dispatch_state='accepted' AND old.current=1) AS first_submission_ms, \
                 NOT EXISTS(SELECT 1 FROM journal_submission_attempts newer \
                    WHERE newer.session_id=a.session_id AND newer.epoch=a.epoch \
                    AND newer.current=1 AND newer.ordinal>a.ordinal) AS latest_submission, \
                 (SELECT count(*) FROM agent_session_tabs WHERE session_id=a.session_id) AS tabs, \
                 EXISTS(SELECT 1 FROM agent_session_background WHERE session_id=a.session_id) AS background \
                 FROM journal_submission_attempts a \
                 JOIN journal_chat_state USING(session_id, epoch) \
                 JOIN agent_session_records r USING(session_id) \
                 WHERE a.codex_thread_id=?1 AND a.codex_turn_id=?2 \
                   AND a.current=1 AND a.dispatch_state='accepted' \
                   AND a.ordinal=(SELECT MAX(b.ordinal) FROM journal_submission_attempts b \
                     WHERE b.session_id=a.session_id AND b.epoch=a.epoch \
                       AND b.codex_thread_id=a.codex_thread_id \
                       AND b.codex_turn_id=a.codex_turn_id \
                       AND b.current=1 AND b.dispatch_state='accepted') \
                 ORDER BY a.ordinal DESC LIMIT 2",
                &[
                    SqlValue::Text(thread_id.to_owned()),
                    SqlValue::Text(turn_id.to_owned()),
                ],
            )
        })?;
        if rows.is_empty() {
            return Err(OrcaReadError::NotFound(
                "no accepted submission attribution".to_owned(),
            ));
        }
        if rows.len() != 1 {
            return Err(OrcaReadError::Ambiguous(
                "duplicate ownership attribution".to_owned(),
            ));
        }
        let row = &rows[0];
        let session_id = row.string_or("session_id", "");
        let epoch = row.string_or("epoch", "");
        let fence = row.int("dispatch_fence").unwrap_or(0);
        let tabs = row.int("tabs").unwrap_or(0);
        let background = row
            .get("background")
            .and_then(SqlValue::as_i64)
            .unwrap_or(0)
            != 0;
        let raw_record = row
            .str("record_json")
            .ok_or_else(|| OrcaReadError::Schema("record_json missing".to_owned()))?;
        let record =
            Json::parse(raw_record).map_err(|error| OrcaReadError::Json(error.to_string()))?;
        if !matches!(record, Json::Object(_))
            || record.str_at("sessionId") != Some(session_id.as_str())
            || record.str_at("provider") != Some("codex")
        {
            return Err(OrcaReadError::NotFound("orca_no_binding".to_owned()));
        }
        let location = record
            .get("location")
            .ok_or_else(|| OrcaReadError::Schema("location missing".to_owned()))?;
        if !shadow
            && (location.str_at("executionHostId") != Some("local")
                || location
                    .str_at("wslDistro")
                    .is_some_and(|value| !value.is_empty()))
        {
            return Err(OrcaReadError::NotFound("orca_no_binding".to_owned()));
        }
        let thread_matches = record
            .get("providerHandleChain")
            .and_then(Json::as_array)
            .and_then(|chain| chain.last())
            .and_then(|entry| entry.get_path(&["handle", "threadId"]))
            .and_then(Json::as_str)
            == Some(thread_id);
        if !thread_matches {
            return Err(OrcaReadError::NotFound("orca_no_binding".to_owned()));
        }
        Self::record_account_home_matches(&record, codex_home)?;
        let lease = record
            .get("lease")
            .filter(|value| matches!(value, Json::Object(_)))
            .ok_or_else(|| OrcaReadError::Schema("lease missing".to_owned()))?;
        let runtime_fence = lease.int_at("runtimeFence");
        let claim_status = lease.str_at("claimStatus").map(str::to_owned);
        let unreconciled = lease.bool_at("unreconciled");
        let owner_start_ms = lease
            .get("ownerProcess")
            .and_then(|owner| owner.int_at("processStartTimeMs"));
        let launched_fence = record
            .get("launchedAccount")
            .and_then(|launched| launched.int_at("fence"));
        let info = self.role_for_record(&session_id, &record)?;
        let binding = SubmissionBinding {
            session_id,
            epoch,
            fence,
            role: info.role,
            asleep: info.asleep,
            background,
            tabs,
            runtime_fence,
            claim_status,
            unreconciled,
            owner_start_ms,
            launched_fence,
            provider_change_pending: record
                .get("stagedTargetSelection")
                .is_some_and(|v| !v.is_null() && v.str_at("agent") != Some("codex")),
            system_route: record
                .get("launchedAccount")
                .and_then(|a| a.str_at("route"))
                == Some("system"),
            retired_owner: lease
                .get("deathEvidence")
                .filter(|e| {
                    matches!(e.str_at("kind"), Some("exit-observed" | "pid-absent"))
                        && lease.get("ownerProcess").is_some_and(Json::is_null)
                })
                .and_then(|e| e.int_at("ownerFence")),
            latest_submission: row.int("latest_submission") == Some(1),
            first_submission_ms: row.int("first_submission_ms"),
            submitted_ms: row.int("submitted_ms"),
            ordinal: row.int("attempt_ordinal").unwrap_or(-1),
            native_turn: record
                .get("usageLimitContinue")
                .and_then(|v| v.str_at("turnItemId"))
                .map(str::to_owned),
            cancelled_turn: record
                .get("usageLimitContinueCancel")
                .and_then(|v| v.str_at("turnItemId"))
                .map(str::to_owned),
            native_continue_pending: record.get("usageLimitContinue").is_some_and(|plan| {
                !plan.is_null()
                    && !matches!(plan.str_at("state"), Some("cancelled" | "failed" | "off"))
            }),
        };
        Ok((binding, record))
    }

    /// Verify that a submitted or queued message was consumed into exactly one
    /// new turn, or detect withdrawal/regression.
    pub fn receipt_evidence(
        &self,
        session_id: &str,
        epoch: &str,
        thread_id: &str,
        operation: &str,
        queued: bool,
    ) -> Result<ReceiptEvidence, OrcaReadError> {
        let root = self.root()?;
        let db = root.join("agent-session-domain.db");
        self.with_session(&db, |session| {
            let schema = self.probe_journal_schema_in(session)?;
            let card_payload = if schema.cards_payload_json {
                "payload_json"
            } else {
                "NULL"
            };
            let card_rows = self.query_in(
                session,
                &format!(
                    "SELECT message_id AS message_id, state AS state, {card_payload} AS payload_json \
                     FROM journal_queue_cards WHERE session_id=?1 AND epoch=?2 AND message_id=?3"
                ),
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Text(operation.to_owned()),
                ],
            )?;
            let withdrawn = card_rows
                .iter()
                .any(|row| row.str("state") == Some("withdrawn"));
            let mut consumed_ids: HashSet<String> = HashSet::new();
            for row in &card_rows {
                if let Some(raw) = row.str("payload_json") {
                    if let Ok(card) = Json::parse(raw) {
                        if let Some(consumed) = card
                            .str_at("consumedAs")
                            .filter(|value| !value.is_empty())
                        {
                            consumed_ids.insert(consumed.to_owned());
                        }
                    }
                }
            }
            let attempt_payload = if schema.attempts_payload_json {
                "payload_json"
            } else {
                "NULL"
            };
            let attempts = self.query_in(
                session,
                &format!(
                    "SELECT message_id AS message_id, {attempt_payload} AS payload_json, \
                     codex_thread_id AS thread_id, codex_turn_id AS codex_turn_id, dispatch_fence AS dispatch_fence \
                     FROM journal_submission_attempts \
                     WHERE session_id=?1 AND epoch=?2 AND (codex_thread_id=?3 OR codex_thread_id IS NULL) \
                       AND current=1 AND dispatch_state='accepted'"
                ),
                &[
                    SqlValue::Text(session_id.to_owned()),
                    SqlValue::Text(epoch.to_owned()),
                    SqlValue::Text(thread_id.to_owned()),
                ],
            )?;
            let mut matched: BTreeSet<(String, i64)> = BTreeSet::new();
            let mut other_provider=false;
            let cards_present = !card_rows.is_empty();
            for row in &attempts {
                let message_id = row.str("message_id").unwrap_or("");
                let payload = row
                    .str("payload_json")
                    .and_then(|raw| Json::parse(raw).ok())
                    .unwrap_or_else(|| Json::Object(Vec::new()));
                let queued_id = payload.str_at("queuedMessageId");
                if queued {
                    if queued_id != Some(operation) {
                        continue;
                    }
                    if cards_present && !consumed_ids.contains(message_id) {
                        continue;
                    }
                    if !cards_present && message_id == operation {
                        continue;
                    }
                } else if message_id != operation
                    || !(queued_id.is_none() || queued_id == Some(operation))
                {
                    continue;
                }
                if payload.get_path(&["targetSelection","agent"]).and_then(Json::as_str).is_some_and(|v|!v.is_empty()&&v!="codex"){
                 other_provider=true;continue
                }
                if row.str("thread_id")!=Some(thread_id){continue}
                let turn = row.str("codex_turn_id").unwrap_or("").to_owned();
                let fence = row.int("dispatch_fence").unwrap_or(0);
                matched.insert((turn, fence));
            }
            if matched.len() > 1 || other_provider&&!matched.is_empty() {
                return Err(OrcaReadError::Ambiguous(
                    "multiple receipt survivors".to_owned(),
                ));
            }
            let consumed = !consumed_ids.is_empty() || !matched.is_empty();
            let (turn_id, fence) = match matched.into_iter().next() {
                Some((turn, fence)) => (Some(turn), Some(fence)),
                None => (None, None),
            };
            Ok(ReceiptEvidence {
                other_provider,
                withdrawn,
                consumed,
                turn_id,
                fence,
            })
        })
    }

    fn resume_error(message: &str) -> Json {
        Json::object([("ok", Json::Bool(false)), ("error", Json::from(message))])
    }

    fn retry_probe(&self, row: &Json, until: f64) -> Result<(), OrcaReadError> {
        let profile = self.read_profile_state()?;
        if profile.self_managed() {
            return Err(OrcaReadError::SelfManaged);
        }
        let target = row.get("target").is_some_and(Json::truthy);
        if target {
            if row.str_at("route") == Some("orca") {
                let role = self.resolve_orca_role_checked(
                    row.str_at("thread_id"),
                    row.str_at("turn_id"),
                    row.str_at("orca_role"),
                )?;
                let decision = classify_ownership(Some("orca"), Some(&role));
                if !matches!(decision.ownership, Ownership::Nx) || role == "unknown" {
                    return Err(OrcaReadError::SelfManaged);
                }
            }
        } else {
            let settings = self.profile_settings()?;
            if settings.bool_at("automaticAccountSwitching") == Some(true)
                || settings.bool_at("experimentalSharedCodexServers") == Some(true)
            {
                return Err(OrcaReadError::SelfManaged);
            }
            if !row.get("retry_source").is_some_and(Json::truthy)
                || row.str_at("route") != Some("orca")
                || row.get("unresolved").is_some_and(Json::truthy)
                || row.str_at("failure_kind") != Some("usage_limit")
            {
                return Err(OrcaReadError::Schema(
                    "retry source is not eligible".to_owned(),
                ));
            }
            let role = self.resolve_orca_role_checked(
                row.str_at("thread_id"),
                row.str_at("turn_id"),
                row.str_at("orca_role"),
            )?;
            let decision = classify_ownership(Some("orca"), Some(&role));
            if !matches!(decision.ownership, Ownership::Nx) || role == "unknown" {
                return Err(OrcaReadError::SelfManaged);
            }
            let _ = until;
        }
        Ok(())
    }

    fn update_work_row(store: &mut ContinuationStore, thread_id: &str, row: Json) {
        if let Some(entries) = store.data.get_mut("work").and_then(Json::as_object_mut) {
            if let Some((_, slot)) = entries.iter_mut().find(|(key, _)| key == thread_id) {
                *slot = row;
            } else {
                entries.push((thread_id.to_owned(), row));
            }
        }
    }

    pub fn mark_resume_seen(&self, session_id: &str) -> Result<Json, OrcaReadError> {
        let Some(dir) = self.continuation_dir() else {
            return Err(OrcaReadError::Unavailable(
                "no continuation store directory configured".to_owned(),
            ));
        };
        let now = now_unix();
        let mut store = ContinuationStore::open(&dir, now)
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        store
            .transaction(now, |store| {
                if let Some(entries) = store.data.get_mut("work").and_then(Json::as_object_mut) {
                    for (_, row) in entries.iter_mut() {
                        let key = row
                            .str_at("operation_id")
                            .filter(|value| !value.is_empty())
                            .or_else(|| row.str_at("revision"))
                            .unwrap_or("");
                        if key == session_id {
                            row.set("seen", Json::Bool(true));
                        }
                    }
                }
                Ok(())
            })
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    pub fn clear_resume_history(&self) -> Result<Json, OrcaReadError> {
        let Some(dir) = self.continuation_dir() else {
            return Err(OrcaReadError::Unavailable(
                "no continuation store directory configured".to_owned(),
            ));
        };
        let now = now_unix();
        let mut store = ContinuationStore::open(&dir, now)
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        store
            .transaction(now, |store| {
                store.data.set("history", Json::Array(Vec::new()));
                store.hide_finished_attempts();
                if let Some(entries) = store.data.get_mut("work").and_then(Json::as_object_mut) {
                    for (_, row) in entries.iter_mut() {
                        let state = row.str_at("state").unwrap_or("");
                        let unresolved = row.get("unresolved").is_some_and(Json::truthy);
                        if !matches!(state, "sending" | "sent" | "queued") && !unresolved {
                            let changes = Json::object([("hidden", Json::Bool(true))]);
                            stamp_json(row, &changes, now);
                        }
                    }
                }
                Ok(())
            })
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        Ok(Json::object([("ok", Json::Bool(true))]))
    }

    pub fn retry_resume_task(
        &self,
        revision: &str,
        thread_id: &str,
        confirm: bool,
    ) -> Result<Json, OrcaReadError> {
        let Some(dir) = self.continuation_dir() else {
            return Err(OrcaReadError::Unavailable(
                "no continuation store directory configured".to_owned(),
            ));
        };
        let now = now_unix();
        let mut store = ContinuationStore::open(&dir, now)
            .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
        if store.blocked {
            return Ok(Self::resume_error("接续记录不可用，请检查数据文件"));
        }
        let row = store
            .work_rows()
            .into_iter()
            .find(|item| item.str_at("thread_id") == Some(thread_id));
        let Some(row) = row else {
            return Ok(Self::resume_error("接续条件已变化，请刷新记录"));
        };
        if revision.is_empty()
            || row.str_at("revision") != Some(revision)
            || row.get("hidden").is_some_and(Json::truthy)
        {
            return Ok(Self::resume_error("接续条件已变化，请刷新记录"));
        }
        if confirm && row.get("unresolved").is_some_and(Json::truthy) {
            let changed = store
                .transaction(now, |store| {
                    let mut live = store
                        .work_rows()
                        .into_iter()
                        .find(|item| item.str_at("thread_id") == Some(thread_id));
                    let Some(live_row) = live.as_mut() else {
                        return Ok(false);
                    };
                    if live_row.str_at("revision") != Some(revision) {
                        return Ok(false);
                    }
                    if !store.append(live_row, AppendMode::Ack, now)? {
                        return Ok(false);
                    }
                    let changes = Json::object([
                        ("state", Json::from("blocked")),
                        ("note", Json::from("已人工核对未发送")),
                        ("unresolved", Json::Bool(false)),
                        ("receipt", Json::Null),
                        ("manual", Json::Bool(true)),
                    ]);
                    stamp_json(live_row, &changes, now);
                    let updated = live_row.clone();
                    Self::update_work_row(store, thread_id, updated);
                    Ok(true)
                })
                .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
            return Ok(if changed {
                Json::object([("ok", Json::Bool(true))])
            } else {
                Self::resume_error("接续条件已变化，请刷新记录")
            });
        }
        if row.str_at("state") == Some("blocked") && !confirm && !legacy_native(&row) {
            let until = now + 30.0;
            self.retry_probe(&row, until)?;
            let changed = store
                .transaction(now, |store| {
                    let mut live = store
                        .work_rows()
                        .into_iter()
                        .find(|item| item.str_at("thread_id") == Some(thread_id));
                    let Some(live_row) = live.as_mut() else {
                        return Ok(false);
                    };
                    if live_row.str_at("revision") != Some(revision)
                        || live_row.str_at("state") != Some("blocked")
                    {
                        return Ok(false);
                    }
                    if live_row.get("target").is_some_and(Json::truthy) {
                        let changes = Json::object([
                            ("state", Json::from("queued")),
                            ("note", Json::from("等待接续")),
                            ("wake_at", Json::Int(0)),
                            ("retry_until", Json::Float(until)),
                            ("recheck_until", Json::Float(until)),
                        ]);
                        stamp_json(live_row, &changes, now);
                    } else {
                        let changes = Json::object([
                            ("state", Json::from("queued")),
                            ("note", Json::from("等待可用账号")),
                            ("wake_at", Json::Int(0)),
                            ("retry_source", Json::Bool(false)),
                            ("recheck_until", Json::Float(until)),
                        ]);
                        stamp_json(live_row, &changes, now);
                    }
                    let updated = live_row.clone();
                    Self::update_work_row(store, thread_id, updated);
                    Ok(true)
                })
                .map_err(|error| OrcaReadError::Io(format!("continuation store: {error}")))?;
            return Ok(if changed {
                Json::object([("ok", Json::Bool(true))])
            } else {
                Self::resume_error("接续条件已变化，请刷新记录")
            });
        }
        Ok(Self::resume_error("接续条件已变化，请刷新记录"))
    }
}

impl OrcaDispatchSource for OrcaRead {
    fn submission_session(&self, thread_id: &str, turn_id: &str) -> Option<String> {
        OrcaRead::submission_session(self, thread_id, turn_id).ok()
    }

    fn dispatch_ownership(&self, session_id: &str) -> Option<DispatchOwnership> {
        OrcaRead::dispatch_ownership(self, session_id).ok()
    }
}

impl OrcaReadPort for OrcaRead {
    fn resume_details(&self) -> Result<Json, PortError> {
        let snapshot = self.continuation_snapshot(true)?;
        Ok(Json::Array(snapshot.groups))
    }

    fn cached_agent_usage(&self) -> Result<Json, PortError> {
        Ok(empty_agent_usage_report())
    }

    fn resume_summary(&self) -> Result<Option<Json>, PortError> {
        let snapshot = self.continuation_snapshot(false)?;
        Ok(snapshot.summary)
    }

    fn mark_resume_seen(&self, session_id: &str) -> Result<Json, PortError> {
        Ok(OrcaRead::mark_resume_seen(self, session_id)?)
    }

    fn clear_resume_history(&self) -> Result<Json, PortError> {
        Ok(OrcaRead::clear_resume_history(self)?)
    }

    fn retry_resume_task(
        &self,
        revision: &str,
        thread_id: &str,
        confirm: bool,
    ) -> Result<Json, PortError> {
        Ok(OrcaRead::retry_resume_task(
            self, revision, thread_id, confirm,
        )?)
    }
}

fn column_has(tables: &BTreeMap<String, BTreeSet<String>>, table: &str, column: &str) -> bool {
    tables
        .get(table)
        .is_some_and(|columns| columns.contains(column))
}

fn parse_json_object(raw: &str, name: &str) -> Result<Json, OrcaReadError> {
    let value = Json::parse(raw)
        .map_err(|error| OrcaReadError::Schema(format!("invalid {name} JSON: {error}")))?;
    if matches!(value, Json::Object(_)) {
        Ok(value)
    } else {
        Err(OrcaReadError::Schema(format!(
            "profile document {name} must be an object"
        )))
    }
}

fn required_array_document(
    documents: &BTreeMap<String, String>,
    name: &str,
) -> Result<Json, OrcaReadError> {
    let raw = documents
        .get(name)
        .ok_or_else(|| OrcaReadError::Schema(format!("missing profile document: {name}")))?;
    let value = Json::parse(raw)
        .map_err(|error| OrcaReadError::Schema(format!("invalid {name} JSON: {error}")))?;
    if matches!(value, Json::Array(_)) {
        Ok(value)
    } else {
        Err(OrcaReadError::Schema(format!(
            "profile document {name} must be an array"
        )))
    }
}

fn required_object_document(
    documents: &BTreeMap<String, String>,
    name: &str,
) -> Result<Json, OrcaReadError> {
    let raw = documents
        .get(name)
        .ok_or_else(|| OrcaReadError::Schema(format!("missing profile document: {name}")))?;
    parse_json_object(raw, name)
}

fn workspace_links<'a>(profile: &'a ProfileState, session_id: &str) -> Vec<&'a Json> {
    let mut links = Vec::new();
    let mut visit = |workspace: &'a Json| {
        if let Some(conversations) = workspace
            .get("externalConversations")
            .and_then(Json::as_array)
        {
            for link in conversations {
                if link.str_at("sessionId") == Some(session_id) {
                    links.push(link);
                }
            }
        }
    };
    if let Some(folders) = profile.folder_workspaces.as_array() {
        for folder in folders {
            visit(folder);
        }
    }
    if let Some(meta) = profile.worktree_meta.as_object() {
        for (_, value) in meta {
            visit(value);
        }
    }
    if let Some(meta) = profile.worktree_meta_by_identity.as_object() {
        for (_, value) in meta {
            visit(value);
        }
    }
    links
}

fn default_store_dir() -> Option<PathBuf> {
    if let Some(path) = env::var_os("NX_DESKTOP_DATA_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    env::var_os("CHATGPTNX_HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join("_data"))
}

fn file_mtime_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_millis()).ok()
}

struct StopDocument {
    sequence: i64,
    reason: Option<String>,
    turn_id: Option<String>,
}

fn parse_stop_document(value: Option<&SqlValue>) -> Result<Option<StopDocument>, OrcaJournalError> {
    let raw = match value {
        None | Some(SqlValue::Null) => return Ok(None),
        Some(SqlValue::Text(raw)) => raw,
        Some(_) => return Err(OrcaJournalError::Excluded("orca_schema_drift".to_owned())),
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let document =
        Json::parse(raw).map_err(|_| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
    if document.is_null() {
        return Ok(None);
    }
    if !matches!(document, Json::Object(_)) {
        return Err(OrcaJournalError::Excluded("orca_schema_drift".to_owned()));
    }
    let sequence = match document.get("sequence") {
        Some(Json::Int(value)) => *value,
        _ => return Err(OrcaJournalError::Excluded("orca_schema_drift".to_owned())),
    };
    let event = document
        .get("event")
        .filter(|event| matches!(event, Json::Object(_)))
        .ok_or_else(|| OrcaJournalError::Excluded("orca_schema_drift".to_owned()))?;
    Ok(Some(StopDocument {
        sequence,
        reason: event.str_at("reason").map(str::to_owned),
        turn_id: event.str_at("turnId").map(str::to_owned),
    }))
}

// Re-export the continuation ownership classifier surface for callers that
// already imported it from the adapter in previous milestones.
pub use nx_continuation::model::Ownership as OrcaOwnership;
pub use nx_continuation::ownership::DispatchOwnership as OrcaDispatchOwnership;

/// Helper used by tests/callers that want a simple ownership decision from a
/// resolved Orca role without importing the continuation crate directly.
pub fn ownership_for_role(route: Option<&str>, role: Option<&str>) -> Ownership {
    classify_ownership(route, role).ownership
}

/// Return a short note for a reason code, matching the continuation policy.
pub fn reason_note(code: &str) -> &'static str {
    note(code).unwrap_or("")
}

#[cfg(windows)]
#[test]
#[ignore = "read-only display coverage against local continuation history"]
fn inspect_resume_names() {
    let dir = PathBuf::from(std::env::var("NX_INSPECT_ROOT").unwrap()).join("_data");
    let home = PathBuf::from(std::env::var("USERPROFILE").unwrap()).join(".codex");
    let doc = Json::parse_bytes(&std::fs::read(dir.join("continuation.json")).unwrap()).unwrap();
    let metadata = OrcaRead::system().read_record_metadata();
    let items = doc
        .get("work")
        .unwrap()
        .as_object()
        .unwrap()
        .iter()
        .map(|(_, v)| v)
        .chain(doc.get("history").unwrap().as_array().unwrap())
        .map(|r| {
            let id = r.str_at("thread_id").unwrap();
            let title = metadata
                .get(id)
                .and_then(|v| v.str_at("title"))
                .unwrap_or("");
            Json::object([
                ("thread_id", Json::from(id)),
                ("route", Json::from(r.str_at("route").unwrap_or(""))),
                ("title", Json::from(title)),
            ])
        })
        .collect();
    let mut groups = Json::Array(vec![Json::object([("items", Json::Array(items))])]);
    crate::desktop_resume::fill_names(&home, &mut groups);
    let items = groups.as_array().unwrap()[0]
        .get("items")
        .unwrap()
        .as_array()
        .unwrap();
    for route in ["desktop", "orca", ""] {
        let group = items
            .iter()
            .filter(|i| i.str_at("route") == Some(route))
            .collect::<Vec<_>>();
        println!(
            "route={route} named={} total={}",
            group
                .iter()
                .filter(|i| i.str_at("title").is_some_and(|s| !s.is_empty()))
                .count(),
            group.len()
        );
    }
}
