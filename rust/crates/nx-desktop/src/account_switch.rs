//! Unified atomic account switch, workspace migration and crash recovery.
//!
//! Every account entry point (manual switch, relay and automatic switching)
//! runs through one transaction. The transaction is serialized by the
//! credential store lock, keeps encrypted recovery evidence, preserves the
//! original bytes and timestamps on rollback, and only commits a continuation
//! `SwitchFact` after the live credential, workspace and desktop state have
//! all been verified.

#![allow(clippy::result_large_err)]

use crate::ports::{Clock, ProcessPort};
use crate::vault_store::{secure_private_path, Store};
use nx_continuation::store::ContinuationStore;
use nx_continuation::switch::{apply_commit, CommitInput};
use nx_vault::atomic::assert_safe_path;
use nx_vault::credential::{
    credential_facts, decode_credential_bytes, read_credential_bytes, write_credential_bytes,
};
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;
use std::collections::BTreeMap;
use std::fs::{self, FileTimes, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SWITCH_JOURNAL_FILE: &str = "switch-journal.json";
pub const WORKSPACE_RECOVERY_FILE: &str = "desktop-workspace-recovery.json";
pub const AUTH_RECOVERY_PREFIX: &str = "auth-recovery-";
pub const DEFAULT_DESKTOP_WAIT_MS: u64 = 25_000;
pub const DEFAULT_DESKTOP_STOP_MS: u64 = 12_000;
pub const WORKSPACE_STATE_FILE: &str = ".codex-global-state.json";

type WorkspaceUpdate = (Vec<u8>, Vec<u8>);

const JOURNAL_VERSION: i64 = 1;
const MISSING_AUTH_ORIGIN: &str = "missing";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchKind {
    Manual,
    Relay,
    Auto,
    AutoLimit,
    Park,
}

impl SwitchKind {
    pub fn source(self) -> &'static str {
        match self {
            Self::Manual | Self::Park => "manual",
            Self::Relay => "relay",
            Self::Auto => "auto",
            Self::AutoLimit => "auto-limit",
        }
    }

    fn user_requested(self) -> bool {
        matches!(self, Self::Manual | Self::Relay)
    }

    pub fn is_automatic(self) -> bool {
        matches!(self, Self::Auto | Self::AutoLimit)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPreconditions {
    pub from: String,
    pub expected_auth_sha: String,
    pub expected_target_sha: String,
    pub quota_valid_until: i64,
}

#[derive(Debug, Clone)]
pub struct SwitchRequest {
    pub kind: SwitchKind,
    pub target: Option<String>,
    pub automatic: Option<AutoPreconditions>,
    pub operation_id: Option<String>,
    pub events: Option<Vec<Json>>,
    pub source_events: Option<Vec<Json>>,
    pub balance: bool,
    pub task_continuation: bool,
    pub desktop_wait_ms: u64,
    pub continuation_dir: Option<PathBuf>,
    pub(crate) preflight_expiry: Option<std::time::Instant>,
    pub(crate) timing: Option<crate::switch_timing::SwitchTiming>,
    pub(crate) cli_processes: Option<std::sync::Arc<crate::codex_cli_resume::CliProcesses>>,
}

impl SwitchRequest {
    fn mark_timing(&self, stage: &'static str) {
        if let Some(timing) = &self.timing {
            timing.mark(stage);
        }
    }

    pub fn manual(email: &str) -> Self {
        Self {
            kind: SwitchKind::Manual,
            target: Some(email.to_owned()),
            automatic: None,
            operation_id: None,
            events: None,
            source_events: Some(Vec::new()),
            balance: false,
            task_continuation: true,
            desktop_wait_ms: DEFAULT_DESKTOP_WAIT_MS,
            continuation_dir: None,
            timing: None,
            cli_processes: None,
            preflight_expiry: None,
        }
    }

    pub fn relay(email: &str) -> Self {
        let mut request = Self::manual(email);
        request.kind = SwitchKind::Relay;
        request
    }

    pub fn automatic(
        kind: SwitchKind,
        from: &str,
        target: &str,
        expected_auth_sha: &str,
        expected_target_sha: &str,
        quota_valid_until: i64,
    ) -> Self {
        Self {
            kind,
            target: Some(target.to_owned()),
            automatic: Some(AutoPreconditions {
                from: from.to_owned(),
                expected_auth_sha: expected_auth_sha.to_owned(),
                expected_target_sha: expected_target_sha.to_owned(),
                quota_valid_until,
            }),
            operation_id: None,
            events: Some(Vec::new()),
            source_events: Some(Vec::new()),
            balance: false,
            task_continuation: true,
            desktop_wait_ms: DEFAULT_DESKTOP_WAIT_MS,
            continuation_dir: None,
            timing: None,
            cli_processes: None,
            preflight_expiry: None,
        }
    }

    pub fn auto(
        from: &str,
        target: &str,
        expected_auth_sha: &str,
        expected_target_sha: &str,
        quota_valid_until: i64,
    ) -> Self {
        Self::automatic(
            SwitchKind::Auto,
            from,
            target,
            expected_auth_sha,
            expected_target_sha,
            quota_valid_until,
        )
    }

    pub fn auto_limit(
        from: &str,
        target: &str,
        expected_auth_sha: &str,
        expected_target_sha: &str,
        quota_valid_until: i64,
    ) -> Self {
        Self::automatic(
            SwitchKind::AutoLimit,
            from,
            target,
            expected_auth_sha,
            expected_target_sha,
            quota_valid_until,
        )
    }

    pub fn park() -> Self {
        Self {
            kind: SwitchKind::Park,
            target: None,
            automatic: None,
            operation_id: None,
            events: None,
            source_events: None,
            balance: false,
            task_continuation: false,
            desktop_wait_ms: DEFAULT_DESKTOP_WAIT_MS,
            continuation_dir: None,
            timing: None,
            cli_processes: None,
            preflight_expiry: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SwitchOutcome {
    pub committed: bool,
    pub already_current: bool,
    pub source: String,
    pub operation_id: Option<String>,
    pub origin: Option<String>,
    pub target: Option<String>,
    pub origin_auth_sha: Option<String>,
    pub target_auth_sha: Option<String>,
    pub commit_fence: Option<i64>,
    pub workspace_migrated: bool,
    pub desktop_was_running: bool,
    pub desktop_restarted: bool,
    pub recovery_file: Option<PathBuf>,
    pub workspace_recovery_file: Option<PathBuf>,
    pub journal_path: PathBuf,
    pub fact: Option<nx_continuation::SwitchFact>,
}

#[derive(Debug, Clone)]
pub struct SwitchFailure {
    pub code: &'static str,
    pub message: String,
    pub recovery_needed: bool,
    pub rollback_complete: bool,
    pub rollback_order: Vec<&'static str>,
    pub recovery_file: Option<PathBuf>,
    pub workspace_recovery_file: Option<PathBuf>,
    pub journal_path: Option<PathBuf>,
}

impl SwitchFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            recovery_needed: false,
            rollback_complete: true,
            rollback_order: Vec::new(),
            recovery_file: None,
            workspace_recovery_file: None,
            journal_path: None,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from(self.message.clone())),
            ("code", Json::from(self.code)),
            ("recovery_needed", Json::Bool(self.recovery_needed)),
            ("rollback_complete", Json::Bool(self.rollback_complete)),
            (
                "rollback_order",
                Json::Array(
                    self.rollback_order
                        .iter()
                        .map(|item| Json::from(*item))
                        .collect(),
                ),
            ),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialIdentity {
    pub email: String,
    pub account_id: String,
    pub subject: Option<String>,
    pub user_id: Option<String>,
    pub renderer_owner: Option<String>,
    pub account_key: String,
}

fn valid_email(email: &str) -> bool {
    let mut parts = email.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    let local_ok = local
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
    let domain_ok = domain
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    local_ok && domain_ok
}

fn string_at(value: &Json, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Json::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Parse one plaintext credential document into its exact account identity.
pub fn credential_identity(raw_plaintext: &[u8]) -> Result<CredentialIdentity, String> {
    let plain = decode_credential_bytes(raw_plaintext)
        .map_err(|_| "Invalid credential document".to_owned())?;
    let document =
        Json::parse_bytes(&plain).map_err(|_| "Invalid credential document".to_owned())?;
    let data = match &document {
        Json::Object(_) => document.clone(),
        _ => return Err("Invalid credential document".to_owned()),
    };
    let id_token = data
        .get_path(&["tokens", "id_token"])
        .and_then(Json::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "id_token missing; no changes made".to_owned())?;
    let mut pieces = id_token.split('.');
    let _header = pieces.next();
    let payload = pieces
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "invalid credential format".to_owned())?;
    let decoded = nx_vault::base64::decode_url(payload)
        .map_err(|_| "invalid credential format".to_owned())?;
    let claim = Json::parse_bytes(&decoded).map_err(|_| "invalid credential format".to_owned())?;
    let email = string_at(&claim, "email").ok_or_else(|| "unsafe or missing email".to_owned())?;
    if !valid_email(&email) {
        return Err("unsafe or missing email".to_owned());
    }
    let auth = claim.get("https://api.openai.com/auth");
    let account_id = data
        .get_path(&["tokens", "account_id"])
        .and_then(Json::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            data.get("account_id")
                .and_then(Json::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            auth.and_then(|value| {
                value
                    .get("chatgpt_account_id")
                    .and_then(Json::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
        })
        .ok_or_else(|| "account id missing".to_owned())?;
    let user_id = auth.and_then(|value| {
        string_at(value, "chatgpt_user_id").or_else(|| string_at(value, "user_id"))
    });
    let renderer_owner = user_id.as_ref().map(|user| {
        let array = Json::Array(vec![Json::from(user), Json::from(&account_id)]);
        digest_hex(
            array
                .to_compact()
                .unwrap_or_else(|_| "[]".to_owned())
                .as_bytes(),
        )
    });
    let facts = nx_vault::credential::parse_credential(&plain)
        .ok_or_else(|| "Invalid credential document".to_owned())?;
    let account_key = facts
        .account_key
        .ok_or_else(|| "account identity missing".to_owned())?;
    Ok(CredentialIdentity {
        email,
        account_id,
        subject: facts.subject,
        user_id,
        renderer_owner,
        account_key,
    })
}

fn raw_digest(bytes: &[u8]) -> String {
    digest_hex(bytes)
}

fn utf8_strip_bom(raw: &[u8]) -> Result<String, String> {
    let text = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    String::from_utf8(text.to_vec()).map_err(|_| "workspace document is not UTF-8".to_owned())
}

fn json_map(value: Option<&Json>) -> BTreeMap<String, Json> {
    let mut map = BTreeMap::new();
    if let Some(entries) = value.and_then(Json::as_object) {
        for (key, value) in entries {
            map.insert(key.clone(), value.clone());
        }
    }
    map
}

fn map_json<T: Clone + Into<Json>>(map: &BTreeMap<String, T>) -> Json {
    Json::Object(
        map.iter()
            .map(|(key, value)| (key.clone(), value.clone().into()))
            .collect(),
    )
}

fn json_compact(value: &Json) -> String {
    value.to_compact().unwrap_or_default()
}

fn project_roots(project: &Json) -> Option<Vec<String>> {
    let roots = project.get("rootPaths")?.as_array()?;
    if roots.is_empty() {
        return None;
    }
    let mut result = Vec::with_capacity(roots.len());
    for root in roots {
        let text = root.as_str()?;
        let bytes = text.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        let extended = text.starts_with("\\\\?\\")
            && bytes.len() >= 7
            && bytes[4].is_ascii_alphabetic()
            && bytes[5] == b':'
            && bytes[6] == b'\\';
        if !drive && !extended {
            return None;
        }
        result.push(text.to_owned());
    }
    Some(result)
}

#[derive(Debug, Clone)]
struct LocalWorkspace {
    globals: Json,
    atoms: Json,
}

fn local_workspace(globals: &Json, atoms: &Json) -> Result<Option<LocalWorkspace>, String> {
    let g = json_map(Some(globals));
    let local = json_map(g.get("local-projects"));
    let mut projects: BTreeMap<String, Json> = BTreeMap::new();
    for (id, project) in &local {
        let Some(project_id) = project.get("id").and_then(Json::as_str) else {
            continue;
        };
        if project_id != id || project_roots(project).is_none() {
            continue;
        }
        projects.insert(id.clone(), project.clone());
    }
    if projects.is_empty() {
        return Ok(None);
    }
    let mut result = BTreeMap::new();
    result.insert("local-projects".to_owned(), map_json(&projects));
    let members = json_map(g.get("thread-project-membership-host-ids"));
    let original = json_map(g.get("thread-project-assignments"));
    let mut assignments: BTreeMap<String, Json> = BTreeMap::new();
    for (id, entry) in &original {
        let project_kind = entry.get("projectKind").and_then(Json::as_str);
        let project_id = entry.get("projectId").and_then(Json::as_str);
        let local_member = match members.get(id) {
            None => true,
            Some(value) => value.as_str() == Some("local"),
        };
        if project_kind == Some("local")
            && project_id.is_some_and(|value| projects.contains_key(value))
            && local_member
        {
            assignments.insert(id.clone(), entry.clone());
        }
    }
    result.insert(
        "thread-project-assignments".to_owned(),
        map_json(&assignments),
    );
    let mut memberships = BTreeMap::new();
    for id in assignments.keys() {
        memberships.insert(id.clone(), Json::from("local"));
    }
    result.insert(
        "thread-project-membership-host-ids".to_owned(),
        map_json(&memberships),
    );
    for key in ["project-order", "pinned-project-ids"] {
        if let Some(value) = g.get(key) {
            let filtered: Vec<Json> = value
                .as_array()
                .unwrap_or(&[])
                .iter()
                .filter(|item| item.as_str().is_some_and(|id| projects.contains_key(id)))
                .cloned()
                .collect();
            result.insert(key.to_owned(), Json::Array(filtered));
        }
    }
    if let Some(selected) = g.get("selected-project") {
        if selected.get("projectKind").and_then(Json::as_str) == Some("local")
            && selected
                .get("projectId")
                .and_then(Json::as_str)
                .is_some_and(|id| projects.contains_key(id))
        {
            result.insert("selected-project".to_owned(), selected.clone());
        }
    }
    for key in [
        "app-server-project-id-by-legacy-project-id-by-host",
        "app-server-projects-migration-by-host",
    ] {
        let hosts = json_map(g.get(key));
        let mut out = BTreeMap::new();
        for (host_key, host_value) in &hosts {
            if !host_key.starts_with("local:") {
                continue;
            }
            if key == "app-server-project-id-by-legacy-project-id-by-host" {
                let ids = json_map(Some(host_value));
                let kept: BTreeMap<String, Json> = ids
                    .into_iter()
                    .filter(|(id, _)| projects.contains_key(id))
                    .collect();
                out.insert(host_key.clone(), map_json(&kept));
            } else {
                let mut migration = json_map(Some(host_value));
                migration.insert("threadAssignmentsMigrated".to_owned(), Json::Bool(false));
                migration.insert(
                    "threadAssignmentsReadMigrated".to_owned(),
                    Json::Bool(false),
                );
                migration.insert(
                    "pendingThreadAssignmentIds".to_owned(),
                    Json::Array(assignments.keys().map(Json::from).collect()),
                );
                out.insert(host_key.clone(), map_json(&migration));
            }
        }
        result.insert(key.to_owned(), map_json(&out));
    }
    let a = json_map(Some(atoms));
    let mut atoms_out = BTreeMap::new();
    for id in projects.keys() {
        let key = format!("sidebar-project-expanded-v1-codex:{id}");
        if let Some(value) = a.get(&key) {
            atoms_out.insert(key, value.clone());
        }
    }
    if let Some(value) = a.get("flat-project-sidebar-preferences-v1") {
        atoms_out.insert(
            "flat-project-sidebar-preferences-v1".to_owned(),
            value.clone(),
        );
    }
    Ok(Some(LocalWorkspace {
        globals: map_json(&result),
        atoms: map_json(&atoms_out),
    }))
}

fn merge_workspace_map(
    destination: Option<&Json>,
    source: Option<&Json>,
    key: &str,
) -> Result<Json, String> {
    let mut dest = json_map(destination);
    let src = json_map(source);
    for (id, value) in src {
        if let std::collections::btree_map::Entry::Vacant(entry) = dest.entry(id.clone()) {
            entry.insert(value);
            continue;
        }
        if key == "local-projects" {
            let left = json_compact(
                dest.get(&id)
                    .and_then(|item| item.get("rootPaths"))
                    .unwrap_or(&Json::Null),
            );
            let right = json_compact(value.get("rootPaths").unwrap_or(&Json::Null));
            if left != right {
                return Err("Local project roots conflict; no workspace changes made".to_owned());
            }
        } else if key == "thread-project-assignments" {
            let existing = dest.get(&id).cloned().unwrap_or(Json::Null);
            let existing_kind = existing.get("projectKind").and_then(Json::as_str);
            let existing_project = existing.get("projectId").and_then(Json::as_str);
            let source_project = value.get("projectId").and_then(Json::as_str);
            if existing_kind != Some("local") || existing_project != source_project {
                return Err(
                    "Local task project assignments conflict; no workspace changes made".to_owned(),
                );
            }
        } else if key == "app-server-project-id-by-legacy-project-id-by-host" {
            let merged = merge_workspace_map(dest.get(&id), Some(&value), "project-id-map")?;
            dest.insert(id, merged);
        } else if key == "project-id-map" && json_compact(&dest[&id]) != json_compact(&value) {
            return Err(
                "Local server project identities conflict; no workspace changes made".to_owned(),
            );
        }
    }
    Ok(map_json(&dest))
}

fn workspace_project_identity(workspace: &LocalWorkspace) -> String {
    let projects = json_map(workspace.globals.get("local-projects"));
    let parts: Vec<String> = projects
        .iter()
        .map(|(id, project)| {
            Json::Array(vec![
                Json::from("project"),
                Json::from(id),
                project
                    .get("rootPaths")
                    .cloned()
                    .unwrap_or(Json::Array(Vec::new())),
            ])
            .to_compact()
            .unwrap_or_default()
        })
        .collect();
    parts.join("\n")
}

fn is_hex64(value: &Json) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 64
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn shared_workspace_update(document: &Json, target_owner: &str) -> Result<Option<Json>, String> {
    if !target_owner
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        || target_owner.len() != 64
    {
        return Err("Desktop account identity unavailable; no workspace changes made".to_owned());
    }
    let mut doc = json_map(Some(document));
    let owner = doc.get("electron-renderer-content-owner").cloned();
    let owner_text = match &owner {
        None | Some(Json::Null) => None,
        Some(value) if is_hex64(value) => Some(value.as_str().unwrap_or("").to_owned()),
        Some(_) => {
            return Err(
                "Desktop account identity unavailable; no workspace changes made".to_owned(),
            )
        }
    };
    if let Some(owner) = &owner_text {
        let selected_key = format!("electron-owner-value:selected-project:{owner}");
        doc.insert(
            "selected-project".to_owned(),
            doc.get(&selected_key).cloned().unwrap_or(Json::Null),
        );
    } else {
        doc.insert("selected-project".to_owned(), Json::Null);
    }
    let doc_json = map_json(&doc);
    let source_atoms = owner_text
        .as_ref()
        .and_then(|owner| doc.get(&format!("electron-owner-atoms:{owner}")))
        .cloned()
        .unwrap_or_else(|| Json::Object(Vec::new()));
    let Some(source) = local_workspace(&doc_json, &source_atoms)? else {
        return Ok(None);
    };
    let migration_prefix = "electron-owner-value:app-server-projects-migration-by-host:";
    let source_migrations = owner_text
        .as_ref()
        .and_then(|owner| doc.get(&format!("{migration_prefix}{owner}")))
        .map(|value| json_map(Some(value)))
        .unwrap_or_default();
    let key = format!("{migration_prefix}{target_owner}");
    let mut migrations = json_map(doc.get(&key));
    let mut hosts: Vec<String> = migrations
        .keys()
        .chain(
            json_map(
                source
                    .globals
                    .get("app-server-project-id-by-legacy-project-id-by-host"),
            )
            .keys(),
        )
        .filter(|host| host.starts_with("local:"))
        .cloned()
        .collect();
    hosts.sort();
    hosts.dedup();
    let members = json_map(doc.get("thread-project-membership-host-ids"));
    let assignments = json_map(doc.get("thread-project-assignments"));
    let projectless: Vec<String> = doc
        .get("projectless-thread-ids")
        .and_then(Json::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Json::as_str)
        .filter(|id| {
            !assignments.contains_key(*id)
                && match members.get(*id) {
                    None => true,
                    Some(value) => value.as_str() == Some("local"),
                }
        })
        .map(str::to_owned)
        .collect();
    let source_assignments = json_map(source.globals.get("thread-project-assignments"));
    let mut thread_ids: Vec<String> = source_assignments.keys().cloned().collect();
    for id in projectless {
        if !thread_ids.contains(&id) {
            thread_ids.push(id);
        }
    }
    let mut changed = false;
    for host_key in hosts {
        let mut migration = json_map(migrations.get(&host_key));
        let mut ids_to_sync = thread_ids.clone();
        let source_migration = json_map(source_migrations.get(&host_key));
        if !migration.is_empty()
            && source_migration
                .get("threadAssignmentsReadMigrated")
                .and_then(Json::as_bool)
                == Some(true)
        {
            ids_to_sync = source_migration
                .get("pendingThreadAssignmentIds")
                .and_then(Json::as_array)
                .unwrap_or(&[])
                .iter()
                .filter_map(Json::as_str)
                .filter(|id| thread_ids.iter().any(|wanted| wanted == id))
                .map(str::to_owned)
                .collect();
        }
        if ids_to_sync.is_empty() {
            continue;
        }
        let existing_pending: Vec<String> = migration
            .get("pendingThreadAssignmentIds")
            .and_then(Json::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect();
        let old_pending: Vec<String> = {
            let mut values = existing_pending.clone();
            values.sort();
            values.dedup();
            values
        };
        let mut pending = existing_pending;
        pending.extend(ids_to_sync);
        pending.sort();
        pending.dedup();
        let old_json = Json::Array(old_pending.iter().map(Json::from).collect());
        let new_json = Json::Array(pending.iter().map(Json::from).collect());
        let migrated_false = migration
            .get("threadAssignmentsMigrated")
            .and_then(Json::as_bool)
            == Some(false);
        if !migrated_false || json_compact(&old_json) != json_compact(&new_json) {
            migration
                .entry("version".to_owned())
                .or_insert(Json::Int(1));
            migration
                .entry("projectsMigrated".to_owned())
                .or_insert(Json::Bool(false));
            migration
                .entry("threadAssignmentsReadMigrated".to_owned())
                .or_insert(Json::Bool(false));
            migration.insert("threadAssignmentsMigrated".to_owned(), Json::Bool(false));
            migration.insert(
                "pendingThreadAssignmentIds".to_owned(),
                Json::Array(pending.iter().map(Json::from).collect()),
            );
            migrations.insert(host_key, map_json(&migration));
            changed = true;
        }
    }
    if changed {
        doc.insert(key, map_json(&migrations));
    }
    let atom_key = format!("electron-owner-atoms:{target_owner}");
    let mut atoms = json_map(doc.get(&atom_key));
    let mut atoms_changed = false;
    for (atom, value) in json_map(Some(&source.atoms)) {
        if let std::collections::btree_map::Entry::Vacant(entry) = atoms.entry(atom) {
            entry.insert(value);
            atoms_changed = true;
        }
    }
    if atoms_changed {
        doc.insert(atom_key, map_json(&atoms));
        changed = true;
    }
    let selected_key = format!("electron-owner-value:selected-project:{target_owner}");
    if let std::collections::btree_map::Entry::Vacant(entry) = doc.entry(selected_key) {
        if let Some(selected) = source.globals.get("selected-project") {
            if selected.truthy() {
                entry.insert(selected.clone());
                changed = true;
            }
        }
    }
    if changed {
        Ok(Some(map_json(&doc)))
    } else {
        Ok(None)
    }
}

fn workspace_update(document: &Json, target_owner: &str) -> Result<Option<Json>, String> {
    let shared = document.get("electron-renderer-content-owner").is_some()
        || document.as_object().is_some_and(|entries| {
            entries.iter().any(|(key, _)| {
                key.starts_with("electron-owner-value:") || key.starts_with("electron-owner-atoms:")
            })
        });
    if shared {
        return shared_workspace_update(document, target_owner);
    }
    let scope = json_map(document.get("electron-account-renderer-state-v1"));
    if scope.is_empty() {
        return Ok(None);
    }
    if let Some(owner) = scope.get("owner") {
        if !matches!(owner, Json::Null) && !is_hex64(owner) {
            return Err("Unsupported desktop account state; no workspace changes made".to_owned());
        }
    }
    if !scope.contains_key("inactive") {
        return Err("Unsupported desktop account state; no workspace changes made".to_owned());
    }
    if target_owner.len() != 64
        || !target_owner
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("Desktop account identity unavailable; no workspace changes made".to_owned());
    }
    let mut inactive = json_map(scope.get("inactive"));
    let mut doc = json_map(Some(document));
    let source_atoms = document
        .get("electron-persisted-atom-state")
        .cloned()
        .unwrap_or_else(|| Json::Object(Vec::new()));
    let mut source = local_workspace(document, &source_atoms)?;
    if source.is_none() {
        let mut candidates = Vec::new();
        for entry in inactive.values() {
            let globals = entry
                .get("globals")
                .cloned()
                .unwrap_or_else(|| Json::Object(Vec::new()));
            let atoms = entry
                .get("atoms")
                .cloned()
                .unwrap_or_else(|| Json::Object(Vec::new()));
            if let Some(found) = local_workspace(&globals, &atoms)? {
                candidates.push(found);
            }
        }
        if candidates.is_empty() {
            return Ok(None);
        }
        let assignments_count = |workspace: &LocalWorkspace| {
            json_map(workspace.globals.get("thread-project-assignments")).len()
        };
        let mut best = candidates[0].clone();
        for candidate in candidates.iter().skip(1) {
            if assignments_count(candidate) > assignments_count(&best) {
                best = candidate.clone();
            }
        }
        let identity = workspace_project_identity(&best);
        for candidate in candidates.iter().skip(1) {
            if workspace_project_identity(candidate) != identity {
                return Err(
                    "Multiple inactive local project layouts; select the original account before switching"
                        .to_owned(),
                );
            }
        }
        let mut globals = json_map(best.globals.as_object().map(|_| &best.globals));
        for candidate in &candidates {
            for key in [
                "thread-project-assignments",
                "thread-project-membership-host-ids",
                "app-server-project-id-by-legacy-project-id-by-host",
            ] {
                let merged =
                    merge_workspace_map(globals.get(key), candidate.globals.get(key), key)?;
                globals.insert(key.to_owned(), merged);
            }
        }
        source = Some(LocalWorkspace {
            globals: map_json(&globals),
            atoms: best.atoms,
        });
    }
    let source = source.expect("source was established above");
    let active = scope.get("owner").and_then(Json::as_str) == Some(target_owner);
    let mut target_entry: BTreeMap<String, Json> = BTreeMap::new();
    let mut target_globals;
    let mut target_atoms;
    if active {
        target_globals = json_map(Some(document));
        target_atoms = json_map(document.get("electron-persisted-atom-state"));
    } else {
        let saved = inactive.get(target_owner).cloned().unwrap_or(Json::Null);
        if !saved.is_null() {
            target_entry = json_map(Some(&saved));
        }
        target_globals = json_map(target_entry.get("globals"));
        target_atoms = json_map(target_entry.get("atoms"));
    }
    let before = Json::object([
        ("globals", map_json(&target_globals)),
        ("atoms", map_json(&target_atoms)),
    ]);
    let assignment_count = json_map(target_globals.get("thread-project-assignments")).len();
    let source_globals = json_map(Some(&source.globals));
    for (key, source_value) in &source_globals {
        if matches!(key.as_str(), "project-order" | "pinned-project-ids") {
            let mut combined: Vec<Json> = Vec::new();
            for item in target_globals
                .get(key)
                .and_then(Json::as_array)
                .unwrap_or(&[])
                .iter()
                .chain(source_value.as_array().unwrap_or(&[]).iter())
            {
                if !item.is_null() && !combined.iter().any(|existing| existing == item) {
                    combined.push(item.clone());
                }
            }
            target_globals.insert(key.clone(), Json::Array(combined));
        } else if key == "selected-project" {
            let existing_truthy = target_globals.get(key).is_some_and(Json::truthy);
            if !existing_truthy {
                target_globals.insert(key.clone(), source_value.clone());
            }
        } else {
            let merged = merge_workspace_map(target_globals.get(key), Some(source_value), key)?;
            target_globals.insert(key.clone(), merged);
        }
    }
    for (atom, value) in json_map(Some(&source.atoms)) {
        target_atoms.entry(atom).or_insert(value);
    }
    if json_map(target_globals.get("thread-project-assignments")).len() > assignment_count {
        let key = "app-server-projects-migration-by-host";
        let mut migrations = json_map(target_globals.get(key));
        for (host_key, value) in migrations.clone() {
            if !host_key.starts_with("local:") {
                continue;
            }
            let mut migration = json_map(Some(&value));
            migration.insert("threadAssignmentsMigrated".to_owned(), Json::Bool(false));
            migration.insert(
                "threadAssignmentsReadMigrated".to_owned(),
                Json::Bool(false),
            );
            let mut pending: Vec<Json> = migration
                .get("pendingThreadAssignmentIds")
                .and_then(Json::as_array)
                .unwrap_or(&[])
                .to_vec();
            for id in json_map(source.globals.get("thread-project-assignments")).keys() {
                let value = Json::from(id);
                if !pending.contains(&value) {
                    pending.push(value);
                }
            }
            migration.insert(
                "pendingThreadAssignmentIds".to_owned(),
                Json::Array(pending),
            );
            migrations.insert(host_key, map_json(&migration));
        }
        target_globals.insert(key.to_owned(), map_json(&migrations));
    }
    let after = Json::object([
        ("globals", map_json(&target_globals)),
        ("atoms", map_json(&target_atoms)),
    ]);
    if json_compact(&before) == json_compact(&after) {
        return Ok(None);
    }
    if active {
        for key in source_globals.keys() {
            if let Some(value) = target_globals.get(key) {
                doc.insert(key.clone(), value.clone());
            }
        }
        doc.insert(
            "electron-persisted-atom-state".to_owned(),
            map_json(&target_atoms),
        );
    } else {
        target_entry.insert("globals".to_owned(), map_json(&target_globals));
        target_entry.insert("atoms".to_owned(), map_json(&target_atoms));
        inactive.insert(target_owner.to_owned(), map_json(&target_entry));
        let mut updated_scope = scope;
        updated_scope.insert("inactive".to_owned(), map_json(&inactive));
        doc.insert(
            "electron-account-renderer-state-v1".to_owned(),
            map_json(&updated_scope),
        );
    }
    Ok(Some(map_json(&doc)))
}

/// Result of reading a credential path that distinguishes proven absence from
/// any unreadable file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRead {
    Missing,
    Present(Vec<u8>),
}

/// Replaceable file/credential I/O boundary for deterministic failure injection.
pub trait SwitchIo {
    fn assert_safe(&self, path: &Path) -> Result<(), String>;
    fn read_raw(&self, path: &Path) -> Result<FileRead, String>;
    fn read_credential(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String>;
    fn write_snapshot(&self, store: &Store, email: &str, raw: &[u8]) -> Result<(), String>;
    fn read_snapshot(&self, store: &Store, email: &str) -> Result<Vec<u8>, String>;
    fn write_recovery(&self, store: &Store, path: &Path, raw: &[u8]) -> Result<(), String>;
    fn read_recovery(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String>;
    fn stage_temp(
        &self,
        directory: &Path,
        bytes: &[u8],
        times: Option<(u64, u64)>,
    ) -> Result<PathBuf, String>;
    fn publish_temp(
        &self,
        temp: &Path,
        destination: &Path,
        expected: Option<&[u8]>,
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String>;
    fn remove_temp(&self, path: &Path);
    fn read_live_readback(&self, store: &Store) -> Result<Vec<u8>, String>;
    fn remove_file(&self, path: &Path) -> Result<(), String>;
    fn file_times(&self, path: &Path) -> Result<(u64, u64), String>;
    fn write_journal(&self, store: &Store, document: &Json) -> Result<(), String>;
    fn read_journal(&self, store: &Store) -> Result<Option<Json>, String>;
    fn write_workspace_backup(&self, store: &Store, path: &Path, raw: &[u8]) -> Result<(), String>;
    fn read_workspace_backup(&self, store: &Store, path: &Path) -> Result<Vec<u8>, String>;
    fn replace_workspace(
        &self,
        store: &Store,
        path: &Path,
        new_bytes: &[u8],
        expected: &[u8],
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String>;
    fn restore_workspace(
        &self,
        path: &Path,
        original: &[u8],
        expected_current: &[u8],
        times: (u64, u64),
    ) -> Result<(), String>;
    fn restore_live(
        &self,
        store: &Store,
        original: Option<&[u8]>,
        expected_current: Option<&[u8]>,
        times: Option<(u64, u64)>,
    ) -> Result<(), String>;
    fn park_remove_live(&self, store: &Store, expected_current: &[u8]) -> Result<(), String>;
}

/// Production file implementation backed by the portable credential store.
pub struct StoreSwitchIo;

static STORE_SWITCH_IO: StoreSwitchIo = StoreSwitchIo;

/// Publish a rotation under the credential store lock held by the caller.
pub(crate) fn publish_credential_rotation(
    path: &Path,
    previous: &[u8],
    replacement: &[u8],
) -> Result<(), String> {
    // The caller holds auth.lock for cooperative atomic writers; deny writes
    // to the original file handle as well while it is compared and replaced.
    #[cfg(windows)]
    let _write_guard = {
        use std::os::windows::fs::OpenOptionsExt;
        let path = assert_safe_path(path).map_err(|error| error.to_string())?;
        OpenOptions::new()
            .read(true)
            .share_mode(5)
            .open(path)
            .map_err(|error| error.to_string())?
    };
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid credential path".to_owned())?;
    let io = &STORE_SWITCH_IO;
    let temp = io.stage_temp(parent, replacement, None)?;
    let result = io.publish_temp(&temp, path, Some(previous), &mut || Ok(()));
    if result.is_err() {
        io.remove_temp(&temp);
    }
    result
}

fn system_time(nanoseconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(nanoseconds)
}

fn time_ns(value: Result<SystemTime, std::io::Error>) -> Option<u64> {
    value
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
}

impl StoreSwitchIo {
    fn read_raw_impl(path: &Path) -> Result<FileRead, String> {
        match fs::read(path) {
            Ok(bytes) => Ok(FileRead::Present(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(FileRead::Missing),
            Err(error) => Err(error.to_string()),
        }
    }

    fn stage_temp_impl(
        directory: &Path,
        bytes: &[u8],
        times: Option<(u64, u64)>,
    ) -> Result<PathBuf, String> {
        assert_safe_path(directory).map_err(|error| error.to_string())?;
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let mut attempt = 0;
        let temp = loop {
            let candidate = directory.join(format!(".nx-{}.tmp", nx_vault::random_hex(16)));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(_) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 4 => {
                    attempt += 1;
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        let result = (|| -> Result<(), String> {
            secure_private_path(&temp).map_err(|error| error.0)?;
            let mut stream = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&temp)
                .map_err(|error| error.to_string())?;
            stream
                .write_all(bytes)
                .and_then(|_| stream.flush())
                .and_then(|_| stream.sync_all())
                .map_err(|error| error.to_string())?;
            let verify = fs::read(&temp).map_err(|error| error.to_string())?;
            if verify != bytes {
                return Err("Credential file verification failed".to_owned());
            }
            if let Some((accessed, modified)) = times {
                let stream = OpenOptions::new()
                    .write(true)
                    .open(&temp)
                    .map_err(|error| error.to_string())?;
                stream
                    .set_times(
                        FileTimes::new()
                            .set_accessed(system_time(accessed))
                            .set_modified(system_time(modified)),
                    )
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map(|_| temp)
    }

    fn publish_temp_impl(
        temp: &Path,
        destination: &Path,
        expected: Option<&[u8]>,
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        const DELAYS_MS: [u64; 6] = [0, 10, 20, 40, 80, 160];
        let mut last_error: Option<String> = None;
        for (attempt, delay) in DELAYS_MS.iter().enumerate() {
            if *delay > 0 {
                std::thread::sleep(Duration::from_millis(*delay));
            }
            assert_safe_path(destination).map_err(|error| error.to_string())?;
            match Self::read_raw_impl(destination)? {
                FileRead::Missing => {
                    if expected.is_some() {
                        return Err(
                            "Active credential disappeared during account switch".to_owned()
                        );
                    }
                }
                FileRead::Present(current) => match expected {
                    None => {
                        return Err("Active credential appeared during account switch".to_owned())
                    }
                    Some(bytes) if current != bytes => {
                        return Err(
                            "Desktop state changed concurrently; no workspace changes made"
                                .to_owned(),
                        )
                    }
                    Some(_) => {}
                },
            }
            before_publish()?;
            match fs::rename(temp, destination) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    last_error = Some(error.to_string());
                    if attempt + 1 == DELAYS_MS.len() {
                        break;
                    }
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        Err(last_error.unwrap_or_else(|| "atomic replacement failed".to_owned()))
    }
}

impl SwitchIo for StoreSwitchIo {
    fn assert_safe(&self, path: &Path) -> Result<(), String> {
        assert_safe_path(path)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn read_raw(&self, path: &Path) -> Result<FileRead, String> {
        Self::read_raw_impl(path)
    }

    fn read_credential(&self, _store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        read_credential_bytes(path).map_err(|error| error.to_string())
    }

    fn write_snapshot(&self, store: &Store, email: &str, raw: &[u8]) -> Result<(), String> {
        store.write_snapshot(email, raw).map_err(|error| error.0)
    }

    fn read_snapshot(&self, store: &Store, email: &str) -> Result<Vec<u8>, String> {
        store.read_snapshot(email).map_err(|error| error.0)
    }

    fn write_recovery(&self, _store: &Store, path: &Path, raw: &[u8]) -> Result<(), String> {
        write_credential_bytes(path, raw, None).map_err(|error| error.to_string())
    }

    fn read_recovery(&self, _store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        read_credential_bytes(path).map_err(|error| error.to_string())
    }

    fn stage_temp(
        &self,
        directory: &Path,
        bytes: &[u8],
        times: Option<(u64, u64)>,
    ) -> Result<PathBuf, String> {
        Self::stage_temp_impl(directory, bytes, times)
    }

    fn publish_temp(
        &self,
        temp: &Path,
        destination: &Path,
        expected: Option<&[u8]>,
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        Self::publish_temp_impl(temp, destination, expected, before_publish)
    }

    fn remove_temp(&self, path: &Path) {
        let _ = fs::remove_file(path);
    }

    fn read_live_readback(&self, store: &Store) -> Result<Vec<u8>, String> {
        match Self::read_raw_impl(store.auth_path())? {
            FileRead::Missing => Err("live credential missing after publish".to_owned()),
            FileRead::Present(raw) => {
                decode_credential_bytes(&raw).map_err(|error| error.to_string())
            }
        }
    }

    fn remove_file(&self, path: &Path) -> Result<(), String> {
        assert_safe_path(path).map_err(|error| error.to_string())?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn file_times(&self, path: &Path) -> Result<(u64, u64), String> {
        let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
        let modified = time_ns(metadata.modified()).unwrap_or(0);
        let accessed = time_ns(metadata.accessed()).unwrap_or(modified);
        Ok((accessed, modified))
    }

    fn write_journal(&self, store: &Store, document: &Json) -> Result<(), String> {
        let path = store.data_dir().join(SWITCH_JOURNAL_FILE);
        store
            .write_raw_private(
                &path,
                &document.to_bytes().map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.0)
    }

    fn read_journal(&self, store: &Store) -> Result<Option<Json>, String> {
        let path = store.data_dir().join(SWITCH_JOURNAL_FILE);
        match Self::read_raw_impl(&path)? {
            FileRead::Missing => Ok(None),
            FileRead::Present(raw) => {
                let value =
                    Json::parse_bytes(&raw).map_err(|_| "invalid switch journal".to_owned())?;
                if matches!(value, Json::Object(_)) {
                    Ok(Some(value))
                } else {
                    Err("invalid switch journal".to_owned())
                }
            }
        }
    }

    fn write_workspace_backup(&self, store: &Store, path: &Path, raw: &[u8]) -> Result<(), String> {
        let _ = (store, path);
        write_credential_bytes(path, raw, None).map_err(|error| error.to_string())
    }

    fn read_workspace_backup(&self, _store: &Store, path: &Path) -> Result<Vec<u8>, String> {
        read_credential_bytes(path).map_err(|error| error.to_string())
    }

    fn replace_workspace(
        &self,
        _store: &Store,
        path: &Path,
        new_bytes: &[u8],
        expected: &[u8],
        before_publish: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "workspace path has no parent".to_owned())?;
        let temp = self.stage_temp(parent, new_bytes, None)?;
        let result = self.publish_temp(&temp, path, Some(expected), before_publish);
        if result.is_err() {
            self.remove_temp(&temp);
        }
        result
    }

    fn restore_workspace(
        &self,
        path: &Path,
        original: &[u8],
        expected_current: &[u8],
        times: (u64, u64),
    ) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "workspace path has no parent".to_owned())?;
        let temp = self.stage_temp(parent, original, Some(times))?;
        let result = self.publish_temp(&temp, path, Some(expected_current), &mut || Ok(()));
        if result.is_err() {
            self.remove_temp(&temp);
        }
        result
    }

    fn restore_live(
        &self,
        store: &Store,
        original: Option<&[u8]>,
        expected_current: Option<&[u8]>,
        times: Option<(u64, u64)>,
    ) -> Result<(), String> {
        match original {
            Some(bytes) => {
                let parent = store
                    .auth_path()
                    .parent()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| "live credential path has no parent".to_owned())?;
                let temp = self.stage_temp(&parent, bytes, times)?;
                let result =
                    self.publish_temp(&temp, store.auth_path(), expected_current, &mut || Ok(()));
                if result.is_err() {
                    self.remove_temp(&temp);
                }
                result
            }
            None => self.restore_live_removal(store, expected_current),
        }
    }

    fn park_remove_live(&self, store: &Store, expected_current: &[u8]) -> Result<(), String> {
        self.assert_safe(store.auth_path())?;
        match Self::read_raw_impl(store.auth_path())? {
            FileRead::Present(current) if current == expected_current => {
                fs::remove_file(store.auth_path()).map_err(|error| error.to_string())
            }
            FileRead::Missing => {
                Err("Active credential disappeared during account switch".to_owned())
            }
            FileRead::Present(_) => {
                Err("Active credential changed during account switch".to_owned())
            }
        }
    }
}

impl StoreSwitchIo {
    fn restore_live_removal(
        &self,
        store: &Store,
        expected_current: Option<&[u8]>,
    ) -> Result<(), String> {
        self.assert_safe(store.auth_path())?;
        match Self::read_raw_impl(store.auth_path())? {
            FileRead::Missing => Ok(()),
            FileRead::Present(current) => match expected_current {
                Some(expected) if current == expected => {
                    fs::remove_file(store.auth_path()).map_err(|error| error.to_string())
                }
                _ => Err("Active credential changed during account switch".to_owned()),
            },
        }
    }
}

#[derive(Debug, Clone)]
struct CrashJournal {
    stage: String,
    recovery_needed: bool,
    hashes: BTreeMap<String, String>,
    history: Vec<(String, String)>,
}

impl CrashJournal {
    fn new() -> Self {
        Self {
            stage: "preparing".to_owned(),
            recovery_needed: false,
            hashes: BTreeMap::new(),
            history: Vec::new(),
        }
    }

    fn from_json(document: &Json) -> Result<Self, String> {
        let stage = document
            .str_at("stage")
            .ok_or_else(|| "invalid switch journal".to_owned())?
            .to_owned();
        let recovery_needed = document
            .bool_at("recovery_needed")
            .ok_or_else(|| "invalid switch journal".to_owned())?;
        let hashes = json_map(document.get("hashes"))
            .into_iter()
            .map(|(key, value)| {
                Ok((
                    key,
                    value
                        .as_str()
                        .ok_or_else(|| "invalid switch journal".to_owned())?
                        .to_owned(),
                ))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut history = Vec::new();
        for item in document
            .get("history")
            .and_then(Json::as_array)
            .ok_or_else(|| "invalid switch journal".to_owned())?
        {
            let stage = item
                .str_at("stage")
                .ok_or_else(|| "invalid switch journal".to_owned())?
                .to_owned();
            let hash = item
                .str_at("hash")
                .ok_or_else(|| "invalid switch journal".to_owned())?
                .to_owned();
            history.push((stage, hash));
        }
        Ok(Self {
            stage,
            recovery_needed,
            hashes,
            history,
        })
    }

    fn to_json(&self) -> Json {
        Json::object([
            ("version", Json::Int(JOURNAL_VERSION)),
            ("stage", Json::from(self.stage.clone())),
            ("recovery_needed", Json::Bool(self.recovery_needed)),
            ("hashes", map_json(&self.hashes)),
            (
                "history",
                Json::Array(
                    self.history
                        .iter()
                        .map(|(stage, hash)| {
                            Json::object([
                                ("stage", Json::from(stage.clone())),
                                ("hash", Json::from(hash.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }

    fn set_hash(&mut self, key: &str, bytes: Option<&[u8]>) {
        let value = match bytes {
            Some(bytes) => raw_digest(bytes),
            None => "missing".to_owned(),
        };
        self.hashes.insert(key.to_owned(), value);
    }

    fn record(&mut self, stage: &str, recovery_needed: bool) -> Json {
        self.stage = stage.to_owned();
        self.recovery_needed = recovery_needed;
        let mut payload = format!("{stage}|{recovery_needed}");
        for (key, value) in &self.hashes {
            payload.push('|');
            payload.push_str(key);
            payload.push('=');
            payload.push_str(value);
        }
        let hash = raw_digest(payload.as_bytes());
        self.history.push((stage.to_owned(), hash));
        self.to_json()
    }
}

fn is_terminal_journal(journal: &CrashJournal) -> bool {
    matches!(
        journal.stage.as_str(),
        "committed" | "rolled_back" | "recovery_cleared"
    ) && !journal.recovery_needed
}

fn is_concurrent_switch_error(error: &str) -> bool {
    error.contains("changed concurrently")
        || error.contains("changed during account switch")
        || error.contains("appeared during")
        || error.contains("disappeared during")
        || error.contains("Desktop restarted during account switch")
        || error.contains("Desktop started during account switch")
        || error.contains("Desktop process state unavailable")
}

/// Report whether an unfinished or recovery-needed switch journal blocks a
/// blind replay. Unreadable journals fail closed.
pub fn recovery_needed(store: &Store) -> bool {
    recover_journal_state(store).is_err()
}

/// Inspect the crash journal without changing any file.
pub fn journal_requires_recovery(store: &Store) -> Result<bool, String> {
    let io = &STORE_SWITCH_IO;
    match io.read_journal(store)? {
        None => Ok(false),
        Some(document) => {
            let journal = CrashJournal::from_json(&document)?;
            Ok(journal.recovery_needed || !is_terminal_journal(&journal))
        }
    }
}

fn recover_journal_state(store: &Store) -> Result<(), String> {
    match journal_requires_recovery(store)? {
        true => Err("recovery_needed".to_owned()),
        false => Ok(()),
    }
}

/// Confirm a coherent state left on disk without overwriting credentials or
/// replaying a switch. Legacy journals identify the target by snapshot hash.
pub(crate) fn recover_switch(store: &Store) -> Result<(), String> {
    let _lock = nx_vault::exclusive_store_lock(store.snapshots_dir())
        .map_err(|_| "账号正在使用，请稍后重试".to_owned())?;
    let io = &STORE_SWITCH_IO;
    let cannot_confirm = || "无法确认当前账号与恢复记录一致，请检查桌面端登录状态后重试".to_owned();
    let Some(document) = io.read_journal(store).map_err(|_| cannot_confirm())? else {
        return Ok(());
    };
    let mut journal = CrashJournal::from_json(&document).map_err(|_| cannot_confirm())?;
    if is_terminal_journal(&journal) {
        return Ok(());
    }
    let hash = |key: &str| journal.hashes.get(key).map(String::as_str);
    let live = match io
        .read_raw(store.auth_path())
        .map_err(|_| cannot_confirm())?
    {
        FileRead::Missing => None,
        FileRead::Present(raw) => Some(raw),
    };
    let live_hash = live.as_deref().map(raw_digest);
    let live_hash = live_hash.as_deref().unwrap_or("missing");
    let workspace = store.codex_home().join(WORKSPACE_STATE_FILE);
    let workspace_matches = |key: &str| {
        hash(key)
            .is_none_or(|expected| store.raw_fingerprint(&workspace).as_deref() == Some(expected))
    };
    let origin_verified =
        hash("origin_auth") == Some(live_hash) && workspace_matches("workspace_before");
    let pending = journal.stage == "commit_pending"
        || journal
            .history
            .iter()
            .any(|(stage, _)| stage == "commit_pending");
    let legacy_committed = !pending
        && journal
            .history
            .iter()
            .any(|(stage, _)| stage == "committed");
    let target_verified = (pending || legacy_committed)
        && workspace_matches("workspace_after")
        && live.as_deref().is_some_and(|raw| {
            let Ok(identity) = credential_identity(raw) else {
                return false;
            };
            if pending {
                // The pending marker is written before the continuation commit.
                // Match its transaction and credential to the durable fact.
                if hash("live_after") != Some(live_hash) {
                    return false;
                }
                let Ok(FileRead::Present(data)) =
                    io.read_raw(&store.data_dir().join("continuation.json"))
                else {
                    return false;
                };
                return Json::parse_bytes(&data).is_ok_and(|data| {
                    data.int_at("version") == Some(1)
                        && nx_continuation::SwitchFact::from_switches(&data)
                            .last()
                            .is_some_and(|fact| {
                                hash("operation")
                                    == Some(raw_digest(fact.operation_id.as_bytes()).as_str())
                                    && hash("commit_origin") == Some(fact.origin_auth_sha.as_str())
                                    && fact.target_auth_sha == live_hash
                                    && fact.target.eq_ignore_ascii_case(&identity.email)
                                    && fact.expected_account_key == identity.account_key
                            })
                });
            }
            if hash("live_after") == Some(live_hash) {
                return true;
            }
            if hash("target_identity") == Some(switch_identity_hash(&identity).as_str()) {
                return true;
            }
            let Ok(path) = store.snapshot_path(&identity.email) else {
                return false;
            };
            let Ok(FileRead::Present(snapshot)) = io.read_raw(&path) else {
                return false;
            };
            hash("target_file") == Some(raw_digest(raw_digest(&snapshot).as_bytes()).as_str())
                && credential_identity(&snapshot).is_ok_and(|target| target == identity)
        });
    if !origin_verified && !target_verified {
        return Err(cannot_confirm());
    }
    update_journal(io, store, &mut journal, "recovery_cleared", false)
        .map_err(|_| "无法保存账号恢复状态，请重试".to_owned())
}

fn switch_identity_hash(identity: &CredentialIdentity) -> String {
    raw_digest(
        json_compact(&Json::Array(vec![
            Json::from(identity.email.to_ascii_lowercase()),
            Json::from(&identity.account_id),
            Json::from(&identity.account_key),
            identity
                .renderer_owner
                .as_ref()
                .map_or(Json::Null, Json::from),
        ]))
        .as_bytes(),
    )
}

fn update_journal(
    io: &dyn SwitchIo,
    store: &Store,
    journal: &mut CrashJournal,
    stage: &str,
    recovery_needed: bool,
) -> Result<(), String> {
    let document = journal.record(stage, recovery_needed);
    io.write_journal(store, &document)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdentitySnapshot {
    email: String,
    account_id: String,
    raw: Vec<u8>,
    raw_sha: String,
    content_sha: String,
    account_key: String,
    renderer_owner: Option<String>,
}

fn identity_snapshot(raw: &[u8]) -> Result<IdentitySnapshot, String> {
    let plain =
        decode_credential_bytes(raw).map_err(|_| "Invalid credential document".to_owned())?;
    let identity = credential_identity(&plain)?;
    Ok(IdentitySnapshot {
        email: identity.email,
        account_id: identity.account_id,
        raw: plain.clone(),
        raw_sha: raw_digest(raw),
        content_sha: raw_digest(&plain),
        account_key: identity.account_key,
        renderer_owner: identity.renderer_owner,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveState {
    Missing,
    Present {
        raw: Vec<u8>,
        identity: Box<IdentitySnapshot>,
        times: Option<(u64, u64)>,
    },
}

type RotationVerifier<'a> = dyn Fn(&CredentialIdentity, &[u8]) -> bool + 'a;

pub struct AccountSwitch<'a> {
    pub store: &'a Store,
    pub process: &'a dyn ProcessPort,
    pub clock: &'a dyn Clock,
    pub io: &'a dyn SwitchIo,
    progress: Option<&'a dyn Fn(SwitchStage)>,
    verify_rotation: Option<&'a RotationVerifier<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchStage {
    CheckingTarget,
    StoppingDesktop,
    SavingCredential,
    ReplacingCredential,
    VerifyingCredential,
    RestoringProjects,
    RestartingDesktop,
    RollingBack,
}

impl<'a> AccountSwitch<'a> {
    pub fn new(
        store: &'a Store,
        process: &'a dyn ProcessPort,
        clock: &'a dyn Clock,
        io: &'a dyn SwitchIo,
    ) -> Self {
        Self {
            store,
            process,
            clock,
            io,
            progress: None,
            verify_rotation: None,
        }
    }

    fn report(&self, stage: SwitchStage) {
        if let Some(progress) = self.progress {
            progress(stage);
        }
    }

    pub fn execute(&self, request: &SwitchRequest) -> Result<SwitchOutcome, SwitchFailure> {
        request.mark_timing("transaction_entry");
        let operation_id = request
            .operation_id
            .clone()
            .unwrap_or_else(|| nx_vault::random_hex(16));
        let source = request.kind.source().to_owned();
        let journal_path = self.store.data_dir().join(SWITCH_JOURNAL_FILE);
        let mut failure = SwitchFailure::new("switch_failed", "账号切换失败");
        failure.journal_path = Some(journal_path.clone());

        if let Err(error) = self.store.ensure_layout() {
            failure.code = "layout_failed";
            failure.message = error.0;
            return Err(failure);
        }
        if let Err(error) = self.io.assert_safe(self.store.root()) {
            failure.code = "reparse_point";
            failure.message = error;
            return Err(failure);
        }
        if let Err(error) = self.io.assert_safe(self.store.snapshots_dir()) {
            failure.code = "reparse_point";
            failure.message = error;
            return Err(failure);
        }
        let _lock = match nx_vault::exclusive_store_lock(self.store.snapshots_dir()) {
            Ok(lock) => lock,
            Err(_) => {
                let mut failure = SwitchFailure::new(
                    "lock_busy",
                    "Credential store is busy; retry after the current operation finishes",
                );
                failure.journal_path = Some(journal_path);
                return Err(failure);
            }
        };
        request.mark_timing("transaction_lock_acquired");
        if request
            .preflight_expiry
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            request.mark_timing("candidate_preflight_expired");
            return Err(SwitchFailure::new(
                "quota_expired",
                "Candidate preflight expired",
            ));
        }
        self.ensure_no_pending_journal(&journal_path)?;

        // Validate all relevant paths for links/reparse points before any I/O.
        for path in [
            self.store.auth_path(),
            self.store.snapshots_dir(),
            &self.store.recovery_dir(),
            self.store.data_dir(),
        ] {
            if let Err(error) = self.io.assert_safe(path) {
                failure.code = "reparse_point";
                failure.message = error;
                return Err(failure);
            }
        }
        let workspace_path = self.store.codex_home().join(WORKSPACE_STATE_FILE);
        if let Err(error) = self.io.assert_safe(&workspace_path) {
            failure.code = "reparse_point";
            failure.message = error;
            return Err(failure);
        }

        // Validate request shape and read the current live credential fail-closed.
        let target_email = match request.kind {
            SwitchKind::Park => None,
            _ => match request.target.as_deref() {
                Some(email) if valid_email(email) => {
                    if let Err(error) = nx_vault::accounts::safe_email(email) {
                        failure.code = "invalid_target";
                        failure.message = error.to_string();
                        return Err(failure);
                    }
                    Some(email.to_owned())
                }
                _ => {
                    failure.code = "invalid_target";
                    failure.message = "invalid target".to_owned();
                    return Err(failure);
                }
            },
        };
        if target_email.is_some() {
            self.report(SwitchStage::CheckingTarget);
        }
        let target_path = match &target_email {
            Some(email) => match self.store.snapshot_path(email) {
                Ok(path) => {
                    if let Err(error) = self.io.assert_safe(&path) {
                        failure.code = "reparse_point";
                        failure.message = error;
                        return Err(failure);
                    }
                    Some(path)
                }
                Err(error) => {
                    failure.code = "invalid_target";
                    failure.message = error.0;
                    return Err(failure);
                }
            },
            None => None,
        };
        let live_state = match self.read_live_state() {
            Ok(state) => state,
            Err((code, message)) => {
                failure.code = code;
                failure.message = message;
                return Err(failure);
            }
        };
        let target = match &target_path {
            Some(path) => match self.read_target(path, &target_email.clone().unwrap_or_default()) {
                Ok(target) => Some(target),
                Err((code, message)) => {
                    failure.code = code;
                    failure.message = message;
                    return Err(failure);
                }
            },
            None => None,
        };

        // Same email with a different workspace/account identity is never a
        // harmless already-current switch.
        if let (LiveState::Present { identity, .. }, Some(target)) = (&live_state, target.as_ref())
        {
            if identity.email.eq_ignore_ascii_case(&target.identity.email)
                && (identity.account_id != target.identity.account_id
                    || identity.account_key != target.identity.account_key)
            {
                failure.code = "identity_mismatch";
                failure.message = "目标账号工作区身份与当前账号不一致".to_owned();
                return Err(failure);
            }
        }
        if let Some(target) = target.as_ref() {
            if let Some(automatic) = &request.automatic {
                if let Err((code, message)) =
                    self.check_automatic_preconditions(automatic, &live_state, target, request)
                {
                    failure.code = code;
                    failure.message = message;
                    return Err(failure);
                }
            }
            if live_state_is_same_identity(&live_state, target) {
                return Ok(SwitchOutcome {
                    committed: false,
                    already_current: true,
                    source,
                    operation_id: Some(operation_id),
                    origin: Some(target.identity.email.clone()),
                    target: Some(target.identity.email.clone()),
                    origin_auth_sha: Some(target.content_sha.clone()),
                    target_auth_sha: Some(target.content_sha.clone()),
                    commit_fence: None,
                    workspace_migrated: false,
                    desktop_was_running: false,
                    desktop_restarted: false,
                    recovery_file: None,
                    workspace_recovery_file: None,
                    journal_path,
                    fact: None,
                });
            }
            if request.automatic.is_none() {
                if let Err(error) = self.workspace_for_target(&workspace_path, target) {
                    failure.code = "workspace_not_migratable";
                    failure.message = error;
                    return Err(failure);
                }
            }
        }
        // Automatic switching requires migratable workspace state whenever it exists.
        if request.kind.is_automatic() {
            if let Some(target) = target.as_ref() {
                if let Err(error) = self.workspace_for_target(&workspace_path, target) {
                    failure.code = "workspace_not_migratable";
                    failure.message = error;
                    return Err(failure);
                }
            }
        }

        let desktop_was_running = match self.desktop_running() {
            Ok(value) => value,
            Err(error) => {
                failure.code = "process_unavailable";
                failure.message = error;
                return Err(failure);
            }
        };
        if desktop_was_running
            && !request.kind.user_requested()
            && !self
                .process
                .can_stop_desktop(self.store.codex_home(), self.clock.now_unix())
        {
            failure.code = "desktop_busy";
            failure.message = "桌面端仍有任务运行或无法确认空闲，请待任务结束后再切换".to_owned();
            return Err(failure);
        }
        if let Some(automatic) = &request.automatic {
            if self.clock.now_unix() >= automatic.quota_valid_until {
                failure.code = "quota_expired";
                failure.message =
                    "Quota confirmation expired during automatic account switch".to_owned();
                return Err(failure);
            }
        }
        self.execute_under_lock(
            request,
            operation_id,
            source,
            journal_path,
            live_state,
            target,
            workspace_path,
            desktop_was_running,
        )
    }

    fn ensure_no_pending_journal(&self, journal_path: &Path) -> Result<(), SwitchFailure> {
        match self.io.read_journal(self.store) {
            Err(error) => {
                let mut failure = SwitchFailure::new("journal_blocked", error);
                failure.recovery_needed = true;
                failure.rollback_complete = false;
                failure.journal_path = Some(journal_path.to_path_buf());
                Err(failure)
            }
            Ok(None) => Ok(()),
            Ok(Some(document)) => match CrashJournal::from_json(&document) {
                Err(error) => {
                    let mut failure = SwitchFailure::new("journal_blocked", error);
                    failure.recovery_needed = true;
                    failure.rollback_complete = false;
                    failure.journal_path = Some(journal_path.to_path_buf());
                    Err(failure)
                }
                Ok(journal) => {
                    if journal.recovery_needed || !is_terminal_journal(&journal) {
                        let mut failure = SwitchFailure::new(
                            "recovery_needed",
                            "上次账号切换未完成；已保留恢复记录，请先人工恢复",
                        );
                        failure.recovery_needed = true;
                        failure.rollback_complete = false;
                        failure.journal_path = Some(journal_path.to_path_buf());
                        Err(failure)
                    } else {
                        Ok(())
                    }
                }
            },
        }
    }

    fn read_live_state(&self) -> Result<LiveState, (&'static str, String)> {
        let path = self.store.auth_path();
        let raw = match self.io.read_raw(path) {
            Ok(FileRead::Missing) => return Ok(LiveState::Missing),
            Ok(FileRead::Present(raw)) => raw,
            Err(error) => return Err(("live_unreadable", error)),
        };
        let identity = identity_snapshot(&raw).map_err(|error| ("live_unreadable", error))?;
        let times = self.io.file_times(path).ok();
        Ok(LiveState::Present {
            raw,
            identity: Box::new(identity),
            times,
        })
    }

    fn read_target(
        &self,
        path: &Path,
        email: &str,
    ) -> Result<TargetCredential, (&'static str, String)> {
        let raw = match self.io.read_raw(path) {
            Ok(FileRead::Present(raw)) => raw,
            Ok(FileRead::Missing) => {
                return Err(("target_missing", "snapshot not found".to_owned()))
            }
            Err(error) => return Err(("target_unreadable", error)),
        };
        let raw_sha = raw_digest(&raw);
        let plain = self
            .io
            .read_credential(self.store, path)
            .map_err(|error| ("target_unreadable", error))?;
        let identity = credential_identity(&plain).map_err(|error| ("target_identity", error))?;
        if !identity.email.eq_ignore_ascii_case(email) {
            return Err((
                "target_identity",
                "target email does not match snapshot".to_owned(),
            ));
        }
        let content_sha = raw_digest(&plain);
        Ok(TargetCredential {
            path: path.to_path_buf(),
            raw_file_sha: raw_sha,
            plaintext: plain,
            content_sha,
            identity,
        })
    }

    fn check_automatic_preconditions(
        &self,
        automatic: &AutoPreconditions,
        live: &LiveState,
        target: &TargetCredential,
        _request: &SwitchRequest,
    ) -> Result<(), (&'static str, String)> {
        if self.clock.now_unix() >= automatic.quota_valid_until {
            return Err((
                "quota_expired",
                "Quota confirmation expired during automatic account switch".to_owned(),
            ));
        }
        let LiveState::Present { raw, identity, .. } = live else {
            return Err((
                "live_missing",
                "Active credential disappeared during account switch".to_owned(),
            ));
        };
        if !identity.email.eq_ignore_ascii_case(&automatic.from) {
            return Err((
                "source_mismatch",
                "Active account changed before automatic relay".to_owned(),
            ));
        }
        if raw_digest(raw) != automatic.expected_auth_sha {
            return Err((
                "expected_auth_mismatch",
                "Active credential changed during account switch".to_owned(),
            ));
        }
        if target.raw_file_sha != automatic.expected_target_sha {
            return Err((
                "expected_target_mismatch",
                "Target credential changed before automatic relay".to_owned(),
            ));
        }
        Ok(())
    }

    fn desktop_running(&self) -> Result<bool, String> {
        let processes = self
            .process
            .desktop_processes()
            .map_err(|error| error.to_string())?;
        let session = self
            .process
            .current_session_id()
            .map_err(|error| error.to_string())?;
        Ok(processes
            .iter()
            .any(|process| process.session_id == session))
    }

    fn verify_writers_stopped(&self, desktop_was_running: bool) -> Result<(), String> {
        match self.desktop_running() {
            Ok(true) if desktop_was_running => {
                Err("Desktop restarted during account switch".to_owned())
            }
            Ok(true) => Err("Desktop started during account switch".to_owned()),
            Ok(false) => Ok(()),
            Err(error) => Err(format!("Desktop process state unavailable: {error}")),
        }
    }

    fn workspace_for_target(
        &self,
        workspace_path: &Path,
        target: &TargetCredential,
    ) -> Result<Option<WorkspaceUpdate>, String> {
        let raw = match self.io.read_raw(workspace_path)? {
            FileRead::Missing => return Ok(None),
            FileRead::Present(raw) => raw,
        };
        let text = utf8_strip_bom(&raw)?;
        let document =
            Json::parse(&text).map_err(|_| "Invalid desktop workspace state".to_owned())?;
        if !matches!(document, Json::Object(_)) {
            return Err("Invalid desktop workspace state".to_owned());
        }
        let shared = document.get("electron-renderer-content-owner").is_some()
            || document.as_object().is_some_and(|entries| {
                entries.iter().any(|(key, _)| {
                    key.starts_with("electron-owner-value:")
                        || key.starts_with("electron-owner-atoms:")
                })
            });
        let has_legacy_scope = document
            .get("electron-account-renderer-state-v1")
            .and_then(Json::as_object)
            .is_some_and(|entries| !entries.is_empty());
        if !shared && !has_legacy_scope {
            return Ok(None);
        }
        let owner = target.identity.renderer_owner.as_deref().ok_or_else(|| {
            "Desktop account identity unavailable; no workspace changes made".to_owned()
        })?;
        match workspace_update(&document, owner)? {
            None => Ok(None),
            Some(updated) => {
                let bytes = updated
                    .to_compact()
                    .map_err(|_| "Invalid desktop workspace state".to_owned())?
                    .into_bytes();
                Ok(Some((raw, bytes)))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_under_lock(
        &self,
        request: &SwitchRequest,
        operation_id: String,
        source: String,
        journal_path: PathBuf,
        live_state: LiveState,
        target: Option<TargetCredential>,
        workspace_path: PathBuf,
        desktop_was_running: bool,
    ) -> Result<SwitchOutcome, SwitchFailure> {
        let switch_started_at = self.clock.now_unix() as f64;
        let mut journal = CrashJournal::new();
        let origin_email = match &live_state {
            LiveState::Present { identity, .. } => Some(identity.email.clone()),
            LiveState::Missing => None,
        };
        let target_identity = target.as_ref().map(|item| item.identity.clone());
        let target_email = target_identity.as_ref().map(|item| item.email.clone());
        match &live_state {
            LiveState::Present { raw, .. } => journal.set_hash("origin_auth", Some(raw)),
            LiveState::Missing => journal.set_hash("origin_auth", None),
        }
        if let Some(target) = target.as_ref() {
            journal.set_hash("target_auth", Some(&target.plaintext));
            journal.set_hash("target_file", Some(target.raw_file_sha.as_bytes()));
        }
        if let Err(error) = update_journal(self.io, self.store, &mut journal, "prepared", false) {
            let mut failure = SwitchFailure::new("journal_failed", error);
            failure.journal_path = Some(journal_path);
            return Err(failure);
        }

        let mut had_auth = matches!(live_state, LiveState::Present { .. });
        let initial_raw = match &live_state {
            LiveState::Present { raw, .. } => Some(raw.clone()),
            LiveState::Missing => None,
        };
        let baseline_sha = initial_raw
            .as_deref()
            .map(raw_digest)
            .unwrap_or_else(|| raw_digest(MISSING_AUTH_ORIGIN.as_bytes()));
        let live_times = match &live_state {
            LiveState::Present { times, .. } => *times,
            LiveState::Missing => None,
        };
        let live_parent = self
            .store
            .auth_path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.store.codex_home().to_path_buf());

        let mut recovery_path: Option<PathBuf> = None;
        let mut recovery_plain: Option<Vec<u8>> = None;
        let mut recovery_expected_sha: Option<String> = None;
        let mut app_stopped = false;
        let mut auth_changed = false;
        let mut published_live: Option<Vec<u8>> = None;
        let mut rejected_live: Option<Vec<u8>> = None;
        let mut workspace_new: Option<Vec<u8>> = None;
        let mut workspace_original_sha: Option<String> = None;
        let mut workspace_times: Option<(u64, u64)> = None;
        let mut workspace_backup_path: Option<PathBuf> = None;
        let mut workspace_changed = false;
        let mut desktop_restarted = false;
        let mut launch_attempted = false;
        let mut rollback_order: Vec<&'static str> = Vec::new();
        let mut recovery_needed = false;
        let mut failure_code: &'static str = "switch_failed";

        let outcome = (|| -> Result<SwitchOutcome, SwitchFailure> {
            // 1. Encrypted backup of the original live credential.
            if let Some(raw) = &initial_raw {
                let path = self.store.recovery_dir().join(format!(
                    "{AUTH_RECOVERY_PREFIX}{}.json",
                    nx_vault::random_hex(16)
                ));
                if let Err(error) = self.io.assert_safe(&path) {
                    return Err(SwitchFailure::new("reparse_point", error));
                }
                if let Err(error) = self.io.write_recovery(self.store, &path, raw) {
                    return Err(SwitchFailure::new("backup_failed", error));
                }
                match self.io.read_recovery(self.store, &path) {
                    Ok(readback) if readback == *raw => {}
                    Ok(_) => {
                        return Err(SwitchFailure::new(
                            "backup_failed",
                            "Credential encryption verification failed".to_owned(),
                        ))
                    }
                    Err(error) => return Err(SwitchFailure::new("backup_failed", error)),
                }
                recovery_path = Some(path);
                recovery_plain = Some(raw.clone());
                recovery_expected_sha = Some(raw_digest(raw));
                journal.set_hash("recovery", Some(raw));
                update_journal(self.io, self.store, &mut journal, "backup_written", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
            }

            // 2. Stop desktop writers only when the desktop was already running.
            // Prove the current runtime before stopping it. Thread creation
            // metadata survives transfers between Orca and the desktop.
            #[cfg(windows)]
            let limit_trigger = if request.kind == SwitchKind::AutoLimit {
                request
                    .events
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|row| {
                        row.str_at("desktop_proof") == Some("submission_process_v1")
                            || row.str_at("orca_proof") == Some("live_system_v1")
                            || row.str_at("route") == Some("cli")
                    })
            } else {
                None
            };
            #[cfg(not(windows))]
            let limit_trigger: Option<&Json> = None;
            let desktop_trigger =
                limit_trigger.is_some_and(|row| row.str_at("route") == Some("desktop"));
            let cli_trigger = limit_trigger.is_some_and(|row| row.str_at("route") == Some("cli"));
            let mut desktop_turns = if desktop_was_running
                && (request.task_continuation || desktop_trigger)
                && request.kind != SwitchKind::Park
            {
                crate::desktop_resume::capture_for_switch(
                    request.kind.user_requested(),
                    self.store,
                    self.process,
                    self.clock.now_unix(),
                    &baseline_sha,
                )
            } else {
                Vec::new()
            };
            let cli_turns =
                if (request.task_continuation || cli_trigger) && request.kind != SwitchKind::Park {
                    crate::codex_cli_resume::capture(
                        self.store,
                        self.clock.now_unix(),
                        &baseline_sha,
                        request.cli_processes.as_deref(),
                    )
                } else {
                    Vec::new()
                };
            #[cfg(windows)]
            if let Some(trigger) = limit_trigger {
                let now = self.clock.now_unix();
                let ledger =
                    ContinuationStore::open(self.store.data_dir(), now as f64).map_err(|_| {
                        SwitchFailure::new("continuation_store_failed", "无法确认接续记录")
                    })?;
                if ledger.blocked
                    || ledger.consumed(trigger)
                    || !(if trigger.str_at("orca_proof") == Some("live_system_v1") {
                        crate::OrcaRead::system()
                            .with_store_dir(self.store.data_dir())
                            .orca_limit_trigger(
                                self.store.codex_home(),
                                &ledger,
                                now,
                                &baseline_sha,
                                trigger.str_at("session"),
                            )
                            .as_ref()
                            == Some(trigger)
                    } else if cli_trigger {
                        crate::codex_cli_resume::is_limit_proof(trigger)
                            && cli_turns.contains(trigger)
                    } else {
                        desktop_turns.iter().any(|row| {
                            row.as_object().is_some_and(|fields| {
                                fields.iter().all(|(key, value)| {
                                    key == "detected_at" || trigger.get(key) == Some(value)
                                })
                            })
                        })
                    })
                    || !crate::desktop_resume::switch_idle(
                        self.store.codex_home(),
                        now,
                        self.process,
                        trigger,
                    )
                {
                    return Err(SwitchFailure::new(
                        "trigger_changed",
                        "原轮次已变化或仍有任务运行",
                    ));
                }
            }
            if desktop_was_running {
                if !request.kind.user_requested()
                    && !self
                        .process
                        .can_stop_desktop(self.store.codex_home(), self.clock.now_unix())
                {
                    return Err(SwitchFailure::new(
                        "desktop_busy",
                        "桌面端出现新任务，已取消切换",
                    ));
                }
                self.report(SwitchStage::StoppingDesktop);
                crate::desktop_resume::before_stop(
                    self.store.codex_home(),
                    &mut desktop_turns,
                    self.clock.now_unix(),
                );
                if let Err(error) = self.process.stop_desktop() {
                    recovery_needed = true;
                    failure_code = "stop_failed";
                    return Err(SwitchFailure::new(
                        "stop_failed",
                        format!("无法停止桌面客户端: {error}"),
                    ));
                }
                app_stopped = true;
                update_journal(self.io, self.store, &mut journal, "writers_stopped", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
            }

            // 3. Re-read after writers stopped and refresh the same recovery file.
            let mut previous_raw: Option<Vec<u8>> = initial_raw.clone();
            if had_auth {
                self.report(SwitchStage::SavingCredential);
                let path = self.store.auth_path();
                let raw_now = match self.io.read_raw(path) {
                    Ok(FileRead::Present(raw)) => raw,
                    Ok(FileRead::Missing) => {
                        return Err(SwitchFailure::new(
                            "concurrent_mutation",
                            "Active credential disappeared during account switch".to_owned(),
                        ))
                    }
                    Err(error) => return Err(SwitchFailure::new("live_unreadable", error)),
                };
                let identity = match identity_snapshot(&raw_now) {
                    Ok(identity) => identity,
                    Err(error) => return Err(SwitchFailure::new("live_unreadable", error)),
                };
                if raw_digest(&raw_now) != baseline_sha {
                    return Err(SwitchFailure::new(
                        "concurrent_mutation",
                        "Active credential changed during account switch".to_owned(),
                    ));
                }
                if let Some(automatic) = &request.automatic {
                    if raw_digest(&raw_now) != automatic.expected_auth_sha
                        || !identity.email.eq_ignore_ascii_case(&automatic.from)
                    {
                        return Err(SwitchFailure::new(
                            "concurrent_mutation",
                            "Active credential changed during account switch".to_owned(),
                        ));
                    }
                }
                previous_raw = Some(raw_now.clone());
                if let Err(error) = self
                    .io
                    .write_snapshot(self.store, &identity.email, &raw_now)
                {
                    return Err(SwitchFailure::new("snapshot_failed", error));
                }
                match self.io.read_snapshot(self.store, &identity.email) {
                    Ok(stored) if stored == raw_now => {}
                    Ok(_) => {
                        return Err(SwitchFailure::new(
                            "snapshot_failed",
                            "账号快照回读不一致".to_owned(),
                        ))
                    }
                    Err(error) => return Err(SwitchFailure::new("snapshot_failed", error)),
                }
                journal.set_hash("snapshot", Some(&raw_now));
                update_journal(self.io, self.store, &mut journal, "snapshot_saved", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                if let Some(path) = recovery_path.as_ref() {
                    if let Err(error) = self.io.write_recovery(self.store, path, &raw_now) {
                        return Err(SwitchFailure::new("backup_failed", error));
                    }
                    match self.io.read_recovery(self.store, path) {
                        Ok(readback) if readback == raw_now => {}
                        Ok(_) => {
                            return Err(SwitchFailure::new(
                                "backup_failed",
                                "Credential encryption verification failed".to_owned(),
                            ))
                        }
                        Err(error) => return Err(SwitchFailure::new("backup_failed", error)),
                    }
                    recovery_plain = Some(raw_now.clone());
                    recovery_expected_sha = Some(raw_digest(&raw_now));
                    journal.set_hash("recovery", Some(&raw_now));
                    update_journal(
                        self.io,
                        self.store,
                        &mut journal,
                        "recovery_refreshed",
                        false,
                    )
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                } else {
                    // A live file emerged for a previously missing credential.
                    return Err(SwitchFailure::new(
                        "concurrent_mutation",
                        "Active credential appeared during account switch".to_owned(),
                    ));
                }
                previous_raw = Some(raw_now);
            } else {
                match self.io.read_raw(self.store.auth_path()) {
                    Ok(FileRead::Missing) => {}
                    Ok(FileRead::Present(_)) => {
                        return Err(SwitchFailure::new(
                            "concurrent_mutation",
                            "Active credential appeared during account switch".to_owned(),
                        ))
                    }
                    Err(error) => return Err(SwitchFailure::new("live_unreadable", error)),
                }
            }

            // 4. Park moves live out only after the verified backup.
            if request.kind == SwitchKind::Park {
                if let Err(error) = self.verify_writers_stopped(desktop_was_running) {
                    return Err(SwitchFailure::new("concurrent_mutation", error));
                }
                if let Some(raw) = previous_raw.as_ref() {
                    if let Err(error) = self.io.park_remove_live(self.store, raw) {
                        return Err(SwitchFailure::new("concurrent_mutation", error));
                    }
                    auth_changed = true;
                    had_auth = true;
                    published_live = None;
                    journal.set_hash("live_after", None);
                    update_journal(self.io, self.store, &mut journal, "parked", false)
                        .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                }
            } else if let Some(target) = target.as_ref() {
                self.report(SwitchStage::ReplacingCredential);
                // 5. Stage private temp in the same directory, re-check the
                // previous bytes/preconditions, publish and verify identity.
                let temp = match self.io.stage_temp(&live_parent, &target.plaintext, None) {
                    Ok(temp) => temp,
                    Err(error) => return Err(SwitchFailure::new("publish_failed", error)),
                };
                let mut before_publish = || -> Result<(), String> {
                    self.verify_writers_stopped(desktop_was_running)?;
                    if cli_trigger {
                        let generation = limit_trigger
                            .and_then(|row| row.int_at("origin_auth_mtime_ns"))
                            .and_then(|stamp| u64::try_from(stamp).ok());
                        if !credential_facts(self.store.auth_path()).is_some_and(|auth| {
                            auth.digest == baseline_sha && Some(auth.mtime_ns) == generation
                        }) {
                            return Err(
                                "Active credential changed during account switch".to_owned()
                            );
                        }
                    }
                    match self.io.read_raw(self.store.auth_path())? {
                        FileRead::Present(raw) => {
                            if previous_raw.is_none() {
                                return Err(
                                    "Active credential appeared during account switch".to_owned()
                                );
                            }
                            if raw_digest(&raw) != baseline_sha {
                                return Err(
                                    "Active credential changed during account switch".to_owned()
                                );
                            }
                        }
                        FileRead::Missing => {
                            if previous_raw.is_some() {
                                return Err("Active credential disappeared during account switch"
                                    .to_owned());
                            }
                        }
                    }
                    if let Some(automatic) = &request.automatic {
                        if self.clock.now_unix() >= automatic.quota_valid_until
                            || request
                                .preflight_expiry
                                .is_some_and(|at| std::time::Instant::now() >= at)
                        {
                            return Err(
                                "Quota confirmation expired during automatic account switch"
                                    .to_owned(),
                            );
                        }
                    }
                    let target_now = match self.io.read_raw(&target.path)? {
                        FileRead::Present(raw) => raw,
                        FileRead::Missing => {
                            return Err(
                                "Target credential disappeared during account switch".to_owned()
                            )
                        }
                    };
                    if raw_digest(&target_now) != target.raw_file_sha {
                        return Err("Target credential changed during account switch".to_owned());
                    }
                    Ok(())
                };
                let expected = previous_raw.as_deref();
                if let Err(error) = self.io.publish_temp(
                    &temp,
                    self.store.auth_path(),
                    expected,
                    &mut before_publish,
                ) {
                    let live_now_target = matches!(
                        self.io.read_raw(self.store.auth_path()),
                        Ok(FileRead::Present(raw)) if raw == target.plaintext
                    ) && previous_raw.as_deref()
                        != Some(target.plaintext.as_slice());
                    if live_now_target {
                        auth_changed = true;
                        had_auth = previous_raw.is_some();
                        published_live = Some(target.plaintext.clone());
                        journal.set_hash("live_after", Some(&target.plaintext));
                        let _ = update_journal(
                            self.io,
                            self.store,
                            &mut journal,
                            "live_replaced",
                            false,
                        );
                    }
                    if !is_concurrent_switch_error(&error) {
                        self.io.remove_temp(&temp);
                        return Err(SwitchFailure::new("publish_failed", error));
                    }
                    self.io.remove_temp(&temp);
                    return Err(SwitchFailure::new("concurrent_mutation", error));
                }
                auth_changed = true;
                had_auth = previous_raw.is_some();
                published_live = Some(target.plaintext.clone());
                journal.set_hash("live_after", Some(&target.plaintext));
                update_journal(self.io, self.store, &mut journal, "live_replaced", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;

                self.report(SwitchStage::VerifyingCredential);
                let readback = match self.io.read_live_readback(self.store) {
                    Ok(bytes) => bytes,
                    Err(error) => return Err(SwitchFailure::new("readback_failed", error)),
                };
                let readback_identity = match credential_identity(&readback) {
                    Ok(identity) => identity,
                    Err(error) => return Err(SwitchFailure::new("readback_failed", error)),
                };
                if !readback_identity
                    .email
                    .eq_ignore_ascii_case(&target.identity.email)
                    || readback_identity.account_id != target.identity.account_id
                {
                    return Err(SwitchFailure::new(
                        "readback_failed",
                        "identity verification failed".to_owned(),
                    ));
                }
                if readback != target.plaintext {
                    return Err(SwitchFailure::new(
                        "readback_failed",
                        "Credential file verification failed".to_owned(),
                    ));
                }
                request.mark_timing("credentials_verified");
                update_journal(self.io, self.store, &mut journal, "live_verified", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
            }

            // 6. Workspace migration for manual/relay and automatic-with-desktop.
            let migrate_workspace = !request.kind.is_automatic() || desktop_was_running;
            if migrate_workspace && request.kind != SwitchKind::Park {
                if let Some(target) = target.as_ref() {
                    let computed = match self.workspace_for_target(&workspace_path, target) {
                        Ok(value) => value,
                        Err(error) => {
                            return Err(SwitchFailure::new("workspace_not_migratable", error))
                        }
                    };
                    if let Some((original, updated)) = computed {
                        self.report(SwitchStage::RestoringProjects);
                        let backup_path = self.store.recovery_dir().join(WORKSPACE_RECOVERY_FILE);
                        if let Err(error) = self.io.assert_safe(&backup_path) {
                            return Err(SwitchFailure::new("reparse_point", error));
                        }
                        if let Err(error) =
                            self.io
                                .write_workspace_backup(self.store, &backup_path, &original)
                        {
                            return Err(SwitchFailure::new("workspace_backup_failed", error));
                        }
                        match self.io.read_workspace_backup(self.store, &backup_path) {
                            Ok(readback) if readback == original => {}
                            Ok(_) => {
                                return Err(SwitchFailure::new(
                                    "workspace_backup_failed",
                                    "workspace recovery verification failed".to_owned(),
                                ))
                            }
                            Err(error) => {
                                return Err(SwitchFailure::new("workspace_backup_failed", error))
                            }
                        }
                        workspace_times = self.io.file_times(&workspace_path).ok();
                        workspace_backup_path = Some(backup_path);
                        workspace_original_sha = Some(raw_digest(&original));
                        journal.set_hash("workspace_before", Some(&original));
                        journal.set_hash("workspace_after", Some(&updated));
                        update_journal(
                            self.io,
                            self.store,
                            &mut journal,
                            "workspace_backed_up",
                            false,
                        )
                        .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                        let mut before_workspace =
                            || self.verify_writers_stopped(desktop_was_running);
                        if let Err(error) = self.io.replace_workspace(
                            self.store,
                            &workspace_path,
                            &updated,
                            &original,
                            &mut before_workspace,
                        ) {
                            if matches!(
                                self.io.read_raw(&workspace_path),
                                Ok(FileRead::Present(current)) if current == updated
                            ) {
                                workspace_new = Some(updated.clone());
                                workspace_changed = true;
                                let _ = update_journal(
                                    self.io,
                                    self.store,
                                    &mut journal,
                                    "workspace_replaced",
                                    false,
                                );
                            }
                            if is_concurrent_switch_error(&error) {
                                return Err(SwitchFailure::new("concurrent_mutation", error));
                            }
                            return Err(SwitchFailure::new("workspace_replace_failed", error));
                        }
                        workspace_new = Some(updated);
                        workspace_changed = true;
                        update_journal(
                            self.io,
                            self.store,
                            &mut journal,
                            "workspace_replaced",
                            false,
                        )
                        .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                    }
                }
            }

            // 7. Restart the desktop only when it was already running.
            if desktop_was_running {
                self.report(SwitchStage::RestartingDesktop);
                launch_attempted = true;
                update_journal(self.io, self.store, &mut journal, "desktop_restart", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                if let Err(error) = self.process.start_desktop() {
                    return Err(SwitchFailure::new(
                        "desktop_restart_failed",
                        format!("无法启动桌面客户端: {error}"),
                    ));
                }
                match self.process.wait_desktop_window(request.desktop_wait_ms) {
                    Ok(true) => {
                        desktop_restarted = true;
                        request.mark_timing("window_ready");
                    }
                    Ok(false) => {
                        return Err(SwitchFailure::new(
                            "desktop_restart_failed",
                            "ChatGPT window did not appear after launch".to_owned(),
                        ))
                    }
                    Err(error) => {
                        return Err(SwitchFailure::new(
                            "desktop_restart_failed",
                            error.to_string(),
                        ))
                    }
                }
            }

            if !desktop_was_running {
                request.mark_timing("window_not_required");
            }

            // 8. Verify the live credential after the desktop has started.
            let origin_for_commit = origin_email
                .clone()
                .unwrap_or_else(|| MISSING_AUTH_ORIGIN.to_owned());
            let mut outcome = SwitchOutcome {
                committed: true,
                already_current: false,
                source: source.clone(),
                operation_id: Some(operation_id.clone()),
                origin: origin_email.clone(),
                target: target_email.clone(),
                origin_auth_sha: previous_raw.as_ref().map(|raw| raw_digest(raw)),
                target_auth_sha: published_live.as_ref().map(|raw| raw_digest(raw)),
                commit_fence: None,
                workspace_migrated: workspace_changed,
                desktop_was_running,
                desktop_restarted,
                recovery_file: recovery_path.clone(),
                workspace_recovery_file: workspace_backup_path.clone(),
                journal_path: journal_path.clone(),
                fact: None,
            };
            if request.kind != SwitchKind::Park {
                let Some(target) = target.as_ref() else {
                    unreachable!("non-park switch requires target");
                };
                let observed_live = if desktop_restarted {
                    match self.io.read_raw(self.store.auth_path()) {
                        Ok(FileRead::Present(raw)) => Some(raw),
                        _ => None,
                    }
                } else {
                    None
                };
                let live_facts = match credential_facts(self.store.auth_path()) {
                    Some(facts) => facts,
                    None => {
                        rejected_live = observed_live;
                        return Err(SwitchFailure::new(
                            "commit_failed",
                            "切换后未确认目标凭据".to_owned(),
                        ));
                    }
                };
                if live_facts.content != target.content_sha {
                    let rotated = match observed_live {
                        Some(raw)
                            if raw_digest(&raw) == live_facts.digest
                                && credential_identity(&raw).is_ok_and(|actual| {
                                    switch_identity_hash(&actual)
                                        == switch_identity_hash(&target.identity)
                                })
                                && (crate::vault_store::credential_fingerprint(&raw)
                                    .ok()
                                    .zip(
                                        crate::vault_store::credential_fingerprint(
                                            &target.plaintext,
                                        )
                                        .ok(),
                                    )
                                    .is_some_and(|(actual, expected)| actual == expected)
                                    || self
                                        .verify_rotation
                                        .is_some_and(|verify| verify(&target.identity, &raw)))
                                && self
                                    .store
                                    .raw_fingerprint(self.store.auth_path())
                                    .as_deref()
                                    == Some(live_facts.digest.as_str()) =>
                        {
                            raw
                        }
                        rejected => {
                            rejected_live = rejected;
                            return Err(SwitchFailure::new(
                                "commit_failed",
                                "切换后未确认目标凭据",
                            ));
                        }
                    };
                    // The desktop can refresh the target credentials as it starts.
                    // Keep the latest verified bytes as the rollback fence.
                    journal.set_hash("live_after", Some(&rotated));
                    published_live = Some(rotated);
                }
                journal.hashes.insert(
                    "target_identity".to_owned(),
                    switch_identity_hash(&target.identity),
                );
                journal.set_hash("operation", Some(operation_id.as_bytes()));
                journal
                    .hashes
                    .insert("commit_origin".to_owned(), baseline_sha.clone());
                let wanted_key = target.identity.account_key.clone();
                let continuation_dir = request
                    .continuation_dir
                    .clone()
                    .unwrap_or_else(|| self.store.data_dir().to_path_buf());
                let now = self.clock.now_unix() as f64;
                let started = switch_started_at;
                let mut store = match ContinuationStore::open(&continuation_dir, now) {
                    Ok(store) => store,
                    Err(error) => {
                        return Err(SwitchFailure::new(
                            "continuation_store_failed",
                            error.to_string(),
                        ))
                    }
                };
                update_journal(self.io, self.store, &mut journal, "commit_pending", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
                let events = request.events.as_deref().unwrap_or(&[]);
                let source_events = request.source_events.as_deref();
                let before_sha = baseline_sha.clone();
                let commit = store.transaction(now, |store| {
                    let legacy = store
                        .data
                        .get("legacy")
                        .cloned()
                        .unwrap_or(Json::Array(Vec::new()));
                    let mut data =
                        std::mem::replace(&mut store.data, Json::object([("legacy", legacy)]));
                    let result = {
                        let input = CommitInput {
                            origin: &origin_for_commit,
                            target: &target.identity.email,
                            source: &source,
                            before_auth_sha: &before_sha,
                            expected_content_sha: Some(&live_facts.content),
                            live: Some(&live_facts),
                            wanted_account_key: Some(&wanted_key),
                            events: Some(events),
                            source_events,
                            balance: request.balance,
                            switch_started_at: Some(started),
                            enabled: request.task_continuation,
                            operation_id: &operation_id,
                            now,
                            consumed: &|row| store.consumed(row),
                        };
                        apply_commit(&mut data, &input).map(|result| {
                            crate::desktop_resume::bind(
                                &mut data,
                                &cli_turns,
                                &result.fact,
                                now,
                                store,
                            );
                            if desktop_restarted {
                                crate::desktop_resume::bind(
                                    &mut data,
                                    &desktop_turns,
                                    &result.fact,
                                    now,
                                    store,
                                );
                            }
                            result.fact
                        })
                    };
                    store.data = data;
                    result
                });
                let fact = match commit {
                    Ok(fact) => fact,
                    Err(error) => {
                        return Err(SwitchFailure::new("commit_failed", error.to_string()))
                    }
                };
                if let Err(error) =
                    update_journal(self.io, self.store, &mut journal, "committed", false)
                {
                    // A durable continuation fact already exists. Leave the
                    // verified target in place and retain the recovery fence.
                    let mut failure = SwitchFailure::new("journal_failed", error);
                    failure.recovery_needed = true;
                    failure.rollback_complete = false;
                    failure.journal_path = Some(journal_path.clone());
                    return Err(failure);
                }
                outcome.origin = Some(origin_for_commit);
                outcome.commit_fence = Some(fact.commit_fence);
                outcome.target_auth_sha = Some(fact.target_auth_sha.clone());
                outcome.origin_auth_sha = Some(fact.origin_auth_sha.clone());
                outcome.fact = Some(fact);
                request.mark_timing("committed");
            } else {
                update_journal(self.io, self.store, &mut journal, "committed", false)
                    .map_err(|error| SwitchFailure::new("journal_failed", error))?;
            }
            Ok(outcome)
        })();

        let mut failure = match outcome {
            Ok(outcome) => return Ok(outcome),
            Err(failure) if failure.recovery_needed => return Err(failure),
            Err(failure) => {
                if failure.code == "concurrent_mutation" {
                    recovery_needed = true;
                }
                failure
            }
        };

        // Any failure after a side effect must roll back in reverse order:
        // confirm writers stopped, workspace, live, prior desktop state.
        let mut rollback_failed = false;
        let touched = app_stopped || auth_changed || workspace_changed || launch_attempted;
        if touched {
            self.report(SwitchStage::RollingBack);
            // Confirm desktop writers are stopped before touching either file.
            let mut writers_confirmed = true;
            match self.desktop_running() {
                Ok(true) => {
                    if let Err(_error) = self.process.stop_desktop() {
                        writers_confirmed = false;
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    writers_confirmed = false;
                }
            }
            if !writers_confirmed {
                // Without confirmed stopped writers, overwriting the live
                // credential or workspace could race the desktop client.
                rollback_failed = true;
                recovery_needed = true;
            } else {
                if workspace_changed {
                    rollback_order.push("workspace");
                    let original = workspace_backup_path
                        .as_deref()
                        .map(|path| self.io.read_workspace_backup(self.store, path))
                        .transpose()
                        .ok()
                        .flatten();
                    let expected = workspace_new.as_deref().unwrap_or(&[]);
                    let times = workspace_times.unwrap_or_default();
                    let backup_verified =
                        match (original.as_deref(), workspace_original_sha.as_deref()) {
                            (Some(bytes), Some(expected_sha)) => raw_digest(bytes) == expected_sha,
                            _ => false,
                        };
                    let restored = match (backup_verified, original.as_deref()) {
                        (true, Some(bytes)) => self
                            .io
                            .restore_workspace(&workspace_path, bytes, expected, times)
                            .is_ok(),
                        _ => false,
                    };
                    if !restored {
                        rollback_failed = true;
                        recovery_needed = true;
                    }
                }
                if auth_changed {
                    rollback_order.push("live");
                    let rejected_secured = rejected_live.as_deref().is_none_or(|raw| {
                        let path = self
                            .store
                            .recovery_dir()
                            .join(format!("auth-rejected-{}.json", nx_vault::random_hex(16)));
                        self.verify_writers_stopped(desktop_was_running).is_ok()
                            && matches!(self.io.read_raw(self.store.auth_path()),
                                Ok(FileRead::Present(current)) if current == raw)
                            && self.io.assert_safe(&path).is_ok()
                            && self.io.write_recovery(self.store, &path, raw).is_ok()
                            && self
                                .io
                                .read_recovery(self.store, &path)
                                .is_ok_and(|saved| saved == raw)
                    });
                    let expected = rejected_live.as_deref().or(published_live.as_deref());
                    let backup_verified =
                        match (recovery_path.as_deref(), recovery_expected_sha.as_deref()) {
                            (Some(path), Some(expected_sha)) => self
                                .io
                                .read_recovery(self.store, path)
                                .map(|bytes| raw_digest(&bytes) == expected_sha)
                                .unwrap_or(false),
                            _ => false,
                        };
                    let rollback_ok = rejected_secured
                        && match (had_auth, recovery_plain.as_ref()) {
                            (true, Some(original)) => {
                                backup_verified
                                    && self
                                        .io
                                        .restore_live(
                                            self.store,
                                            Some(original),
                                            expected,
                                            live_times,
                                        )
                                        .is_ok()
                            }
                            (true, None) => false,
                            (false, _) => self
                                .io
                                .restore_live(self.store, None, expected, None)
                                .is_ok(),
                        };
                    if !rollback_ok {
                        rollback_failed = true;
                        recovery_needed = true;
                    }
                }
                if desktop_was_running
                    && (app_stopped || launch_attempted || auth_changed || workspace_changed)
                {
                    if rollback_failed {
                        // A failed file rollback must not blindly relaunch over a
                        // live credential that might still be the target.
                        recovery_needed = true;
                    } else {
                        rollback_order.push("desktop");
                        let started = self.process.start_desktop().is_ok()
                            && self
                                .process
                                .wait_desktop_window(request.desktop_wait_ms)
                                .unwrap_or(false);
                        if !started {
                            rollback_failed = true;
                            recovery_needed = true;
                        }
                    }
                }
            }
        }
        if rollback_failed {
            recovery_needed = true;
            failure_code = if failure.code == "stop_failed" {
                "stop_failed"
            } else {
                "rollback_failed"
            };
        } else if recovery_needed && failure.code != "stop_failed" {
            failure_code = "concurrent_mutation";
        } else if failure.code != "switch_failed" {
            failure_code = failure.code;
        }
        failure.code = failure_code;
        failure.recovery_needed = recovery_needed;
        failure.rollback_complete = !rollback_failed && failure.code != "stop_failed";
        failure.rollback_order = rollback_order;
        failure.recovery_file = recovery_path;
        failure.workspace_recovery_file = workspace_backup_path;
        failure.journal_path = Some(journal_path);
        if update_journal(
            self.io,
            self.store,
            &mut journal,
            if recovery_needed {
                "recovery_needed"
            } else {
                "rolled_back"
            },
            recovery_needed,
        )
        .is_err()
        {
            failure.recovery_needed = true;
            failure.rollback_complete = false;
        }
        Err(failure)
    }
}

struct TargetCredential {
    path: PathBuf,
    raw_file_sha: String,
    plaintext: Vec<u8>,
    content_sha: String,
    identity: CredentialIdentity,
}

fn live_state_is_same_identity(live: &LiveState, target: &TargetCredential) -> bool {
    match live {
        LiveState::Missing => false,
        LiveState::Present { identity, .. } => {
            identity.email.eq_ignore_ascii_case(&target.identity.email)
                && identity.account_id == target.identity.account_id
                && identity.account_key == target.identity.account_key
        }
    }
}

/// Convenience entry point using the production file I/O implementation.
pub fn switch_account(
    store: &Store,
    process: &dyn ProcessPort,
    clock: &dyn Clock,
    request: &SwitchRequest,
) -> Result<SwitchOutcome, SwitchFailure> {
    AccountSwitch::new(store, process, clock, &STORE_SWITCH_IO).execute(request)
}

pub(crate) fn switch_account_with_progress(
    store: &Store,
    process: &dyn ProcessPort,
    clock: &dyn Clock,
    request: &SwitchRequest,
    progress: &dyn Fn(SwitchStage),
    verify_rotation: &RotationVerifier<'_>,
) -> Result<SwitchOutcome, SwitchFailure> {
    let mut switch = AccountSwitch::new(store, process, clock, &STORE_SWITCH_IO);
    switch.progress = Some(progress);
    switch.verify_rotation = Some(verify_rotation);
    switch.execute(request)
}

/// Restore the local workspace layout for the *currently live* credential
/// without replacing `auth.json` and without emitting a continuation switch
/// fact. This entry point is deliberately separate from Park and from the
/// account-switch transaction.
pub fn restore_projects(
    store: &Store,
    process: &dyn ProcessPort,
    clock: &dyn Clock,
    io: &dyn SwitchIo,
) -> Result<SwitchOutcome, SwitchFailure> {
    let journal_path = store.data_dir().join(SWITCH_JOURNAL_FILE);
    let mut failure = SwitchFailure::new("restore_failed", "恢复项目归属失败");
    failure.journal_path = Some(journal_path.clone());
    if let Err(error) = store.ensure_layout() {
        failure.code = "layout_failed";
        failure.message = error.0;
        return Err(failure);
    }
    for path in [
        store.root(),
        store.snapshots_dir(),
        store.auth_path(),
        &store.recovery_dir(),
        store.data_dir(),
    ] {
        if let Err(error) = io.assert_safe(path) {
            failure.code = "reparse_point";
            failure.message = error;
            return Err(failure);
        }
    }
    let _lock = match nx_vault::exclusive_store_lock(store.snapshots_dir()) {
        Ok(lock) => lock,
        Err(_) => {
            failure.code = "lock_busy";
            failure.message =
                "Credential store is busy; retry after the current operation finishes".to_owned();
            return Err(failure);
        }
    };
    let owner_switch = AccountSwitch::new(store, process, clock, io);
    owner_switch.ensure_no_pending_journal(&journal_path)?;
    let live_state = match owner_switch.read_live_state() {
        Ok(LiveState::Present { raw, identity, .. }) => (raw, *identity),
        Ok(LiveState::Missing) => {
            failure.code = "live_missing";
            failure.message = "当前账号凭据不存在".to_owned();
            return Err(failure);
        }
        Err((code, message)) => {
            failure.code = code;
            failure.message = message;
            return Err(failure);
        }
    };
    let workspace_path = store.codex_home().join(WORKSPACE_STATE_FILE);
    if let Err(error) = io.assert_safe(&workspace_path) {
        failure.code = "reparse_point";
        failure.message = error;
        return Err(failure);
    }
    let original_workspace = match io.read_raw(&workspace_path) {
        Ok(FileRead::Missing) => {
            return Ok(restore_noop_outcome(
                &live_state.1.email,
                journal_path,
                &live_state.0,
            ))
        }
        Ok(FileRead::Present(raw)) => raw,
        Err(error) => {
            failure.code = "workspace_unreadable";
            failure.message = error;
            return Err(failure);
        }
    };
    let owner = match live_state.1.renderer_owner.as_deref() {
        Some(owner) => owner.to_owned(),
        None => {
            failure.code = "workspace_not_migratable";
            failure.message =
                "Desktop account identity unavailable; no workspace changes made".to_owned();
            return Err(failure);
        }
    };
    let workspace_text = match utf8_strip_bom(&original_workspace) {
        Ok(text) => text,
        Err(error) => {
            failure.code = "workspace_not_migratable";
            failure.message = error;
            return Err(failure);
        }
    };
    let workspace_document = match Json::parse(&workspace_text) {
        Ok(document) => document,
        Err(_) => {
            failure.code = "workspace_not_migratable";
            failure.message = "Invalid desktop workspace state".to_owned();
            return Err(failure);
        }
    };
    let updated = match workspace_update(&workspace_document, &owner) {
        Ok(Some(updated)) => match updated.to_compact() {
            Ok(compact) => compact.into_bytes(),
            Err(_) => {
                failure.code = "workspace_not_migratable";
                failure.message = "Invalid desktop workspace state".to_owned();
                return Err(failure);
            }
        },
        Ok(None) => {
            return Ok(restore_noop_outcome(
                &live_state.1.email,
                journal_path,
                &live_state.0,
            ))
        }
        Err(error) => {
            failure.code = "workspace_not_migratable";
            failure.message = error;
            return Err(failure);
        }
    };

    let desktop_was_running = match owner_switch.desktop_running() {
        Ok(value) => value,
        Err(error) => {
            failure.code = "process_unavailable";
            failure.message = error;
            return Err(failure);
        }
    };
    let workspace_times = io.file_times(&workspace_path).ok();
    let workspace_backup = store.recovery_dir().join(WORKSPACE_RECOVERY_FILE);
    if let Err(error) = io.assert_safe(&workspace_backup) {
        failure.code = "reparse_point";
        failure.message = error;
        return Err(failure);
    }
    let original_workspace_sha = raw_digest(&original_workspace);
    let mut journal = CrashJournal::new();
    journal.set_hash("origin_auth", Some(&live_state.0));
    journal.set_hash("workspace_before", Some(&original_workspace));
    journal.set_hash("workspace_after", Some(&updated));
    if let Err(error) = update_journal(io, store, &mut journal, "prepared", false) {
        failure.code = "journal_failed";
        failure.message = error;
        return Err(failure);
    }
    let mut app_stopped = false;
    let mut workspace_changed = false;
    let mut desktop_restarted = false;
    let mut rollback_order: Vec<&'static str> = Vec::new();
    let mut recovery_needed = false;
    let mut rollback_failed = false;
    let result = (|| -> Result<(), SwitchFailure> {
        if desktop_was_running {
            if !process.can_stop_desktop(store.codex_home(), clock.now_unix()) {
                return Err(SwitchFailure::new(
                    "desktop_busy",
                    "桌面端仍有任务运行或无法确认空闲",
                ));
            }
            if let Err(error) = process.stop_desktop() {
                recovery_needed = true;
                return Err(SwitchFailure::new(
                    "stop_failed",
                    format!("无法停止桌面客户端: {error}"),
                ));
            }
            app_stopped = true;
            update_journal(io, store, &mut journal, "writers_stopped", false)
                .map_err(|error| SwitchFailure::new("journal_failed", error))?;
        }
        // Re-read the live credential after writers stop.
        match owner_switch.read_live_state() {
            Ok(LiveState::Present { raw, identity, .. }) => {
                if raw_digest(&raw) != raw_digest(&live_state.0)
                    || identity.email != live_state.1.email
                    || identity.account_id != live_state.1.account_id
                {
                    return Err(SwitchFailure::new(
                        "concurrent_mutation",
                        "Active credential changed during account switch".to_owned(),
                    ));
                }
            }
            _ => {
                return Err(SwitchFailure::new(
                    "concurrent_mutation",
                    "Active credential disappeared during account switch".to_owned(),
                ))
            }
        }
        if let Err(error) = io.write_workspace_backup(store, &workspace_backup, &original_workspace)
        {
            return Err(SwitchFailure::new("workspace_backup_failed", error));
        }
        match io.read_workspace_backup(store, &workspace_backup) {
            Ok(readback) if readback == original_workspace => {}
            Ok(_) => {
                return Err(SwitchFailure::new(
                    "workspace_backup_failed",
                    "workspace recovery verification failed".to_owned(),
                ))
            }
            Err(error) => {
                return Err(SwitchFailure::new("workspace_backup_failed", error));
            }
        }
        update_journal(io, store, &mut journal, "workspace_backed_up", false)
            .map_err(|error| SwitchFailure::new("journal_failed", error))?;
        let mut before_workspace = || owner_switch.verify_writers_stopped(desktop_was_running);
        if let Err(error) = io.replace_workspace(
            store,
            &workspace_path,
            &updated,
            &original_workspace,
            &mut before_workspace,
        ) {
            if matches!(
                io.read_raw(&workspace_path),
                Ok(FileRead::Present(current)) if current == updated
            ) {
                workspace_changed = true;
            }
            let code = if is_concurrent_switch_error(&error) {
                "concurrent_mutation"
            } else {
                "workspace_replace_failed"
            };
            return Err(SwitchFailure::new(code, error));
        }
        workspace_changed = true;
        update_journal(io, store, &mut journal, "workspace_replaced", false)
            .map_err(|error| SwitchFailure::new("journal_failed", error))?;
        if desktop_was_running {
            update_journal(io, store, &mut journal, "desktop_restart", false)
                .map_err(|error| SwitchFailure::new("journal_failed", error))?;
            if let Err(error) = process.start_desktop() {
                return Err(SwitchFailure::new(
                    "desktop_restart_failed",
                    format!("无法启动桌面客户端: {error}"),
                ));
            }
            match process.wait_desktop_window(DEFAULT_DESKTOP_WAIT_MS) {
                Ok(true) => desktop_restarted = true,
                Ok(false) => {
                    return Err(SwitchFailure::new(
                        "desktop_restart_failed",
                        "ChatGPT window did not appear after launch".to_owned(),
                    ))
                }
                Err(error) => {
                    return Err(SwitchFailure::new(
                        "desktop_restart_failed",
                        error.to_string(),
                    ))
                }
            }
        }
        update_journal(io, store, &mut journal, "committed", false)
            .map_err(|error| SwitchFailure::new("journal_failed", error))?;
        Ok(())
    })();
    if let Err(mut error) = result {
        if app_stopped || workspace_changed {
            let mut writers_confirmed = true;
            match owner_switch.desktop_running() {
                Ok(true) => {
                    if process.stop_desktop().is_err() {
                        writers_confirmed = false;
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    writers_confirmed = false;
                }
            }
            if !writers_confirmed {
                rollback_failed = true;
                recovery_needed = true;
            } else {
                if workspace_changed {
                    rollback_order.push("workspace");
                    let restored = match io.read_workspace_backup(store, &workspace_backup) {
                        Ok(original) if raw_digest(&original) == original_workspace_sha => io
                            .restore_workspace(
                                &workspace_path,
                                &original,
                                &updated,
                                workspace_times.unwrap_or_default(),
                            )
                            .is_ok(),
                        _ => false,
                    };
                    if !restored {
                        rollback_failed = true;
                        recovery_needed = true;
                    }
                }
                if desktop_was_running && (app_stopped || workspace_changed) {
                    if rollback_failed {
                        recovery_needed = true;
                    } else {
                        rollback_order.push("desktop");
                        if process.start_desktop().is_ok()
                            && process
                                .wait_desktop_window(DEFAULT_DESKTOP_WAIT_MS)
                                .unwrap_or(false)
                        {
                        } else {
                            rollback_failed = true;
                            recovery_needed = true;
                        }
                    }
                }
            }
        }
        if error.code == "concurrent_mutation" {
            recovery_needed = true;
        }
        if rollback_failed {
            error.code = "rollback_failed";
        }
        error.recovery_needed = recovery_needed;
        error.rollback_complete = !rollback_failed && error.code != "stop_failed";
        error.rollback_order = rollback_order;
        error.workspace_recovery_file = Some(workspace_backup);
        error.journal_path = Some(journal_path);
        let _ = update_journal(
            io,
            store,
            &mut journal,
            if recovery_needed {
                "recovery_needed"
            } else {
                "rolled_back"
            },
            recovery_needed,
        );
        return Err(error);
    }
    Ok(SwitchOutcome {
        committed: true,
        already_current: false,
        source: "restore-projects".to_owned(),
        operation_id: None,
        origin: Some(live_state.1.email),
        target: None,
        origin_auth_sha: Some(raw_digest(&live_state.0)),
        target_auth_sha: None,
        commit_fence: None,
        workspace_migrated: true,
        desktop_was_running,
        desktop_restarted,
        recovery_file: None,
        workspace_recovery_file: Some(workspace_backup),
        journal_path,
        fact: None,
    })
}

fn restore_noop_outcome(email: &str, journal_path: PathBuf, live_raw: &[u8]) -> SwitchOutcome {
    SwitchOutcome {
        committed: false,
        already_current: true,
        source: "restore-projects".to_owned(),
        operation_id: None,
        origin: Some(email.to_owned()),
        target: None,
        origin_auth_sha: Some(raw_digest(live_raw)),
        target_auth_sha: None,
        commit_fence: None,
        workspace_migrated: false,
        desktop_was_running: false,
        desktop_restarted: false,
        recovery_file: None,
        workspace_recovery_file: None,
        journal_path,
        fact: None,
    }
}

/// Build the exact `SwitchFact` JSON emitted by a committed switch.
pub fn outcome_fact(outcome: &SwitchOutcome) -> Option<Json> {
    let origin = outcome.origin.clone()?;
    let target = outcome.target.clone()?;
    let origin_sha = outcome.origin_auth_sha.clone()?;
    let target_sha = outcome.target_auth_sha.clone()?;
    Some(Json::object([
        ("origin", Json::from(origin)),
        ("target", Json::from(target)),
        ("source", Json::from(outcome.source.clone())),
        ("origin_auth_sha", Json::from(origin_sha)),
        ("target_auth_sha", Json::from(target_sha)),
        (
            "switch_at",
            Json::Float(outcome.commit_fence.unwrap_or(0) as f64 / 1000.0),
        ),
        ("commit_fence", Json::Int(outcome.commit_fence.unwrap_or(0))),
    ]))
}

/// Internal helper reused by workspace tests and diagnostics.
pub fn migrate_workspace_document(
    raw: &[u8],
    target_owner: &str,
) -> Result<Option<Vec<u8>>, String> {
    let text = utf8_strip_bom(raw)?;
    let document = Json::parse(&text).map_err(|_| "Invalid desktop workspace state".to_owned())?;
    match workspace_update(&document, target_owner)? {
        None => Ok(None),
        Some(updated) => Ok(Some(
            updated
                .to_compact()
                .map_err(|_| "Invalid desktop workspace state".to_owned())?
                .into_bytes(),
        )),
    }
}

/// Hash/identity helper for tests and callers without exposing tokens.
pub fn identity_fingerprint(raw: &[u8]) -> Option<(String, String, String)> {
    let identity = credential_identity(raw).ok()?;
    Some((identity.email, identity.account_id, identity.account_key))
}
