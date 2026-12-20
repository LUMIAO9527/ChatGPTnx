//! Process-serialized continuation store. The append-only `send_once.jsonl`
//! ledger wins over the `continuation.json` projection.
use crate::model::{stamp_json, turn_digest};
use crate::policy::ContinuationError;
use nx_vault::atomic::{atomic_replace, exclusive_file_lock, preserve_recovery};
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClaimKey(pub Vec<String>);

impl ClaimKey {
    pub fn pair(thread_id: &str, turn_id: &str) -> Self {
        Self(vec![thread_id.to_owned(), turn_id.to_owned()])
    }

    pub fn from_row(row: &Json) -> Result<Self, ContinuationError> {
        if let Some(cut_key) = row.get("cut_key") {
            if cut_key.truthy() {
                let Some(items) = cut_key.as_array() else {
                    return Err(ContinuationError::store("cut_key must be an array"));
                };
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let Some(text) = item.as_str() else {
                        return Err(ContinuationError::store("cut_key must hold strings"));
                    };
                    values.push(text.to_owned());
                }
                if values.is_empty() {
                    return Err(ContinuationError::store("cut_key must not be empty"));
                }
                return Ok(Self(values));
            }
        }
        let thread_id = row
            .str_at("thread_id")
            .ok_or_else(|| ContinuationError::store("row thread_id missing"))?;
        let turn_id = row
            .str_at("turn_id")
            .ok_or_else(|| ContinuationError::store("row turn_id missing"))?;
        Ok(Self::pair(thread_id, turn_id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendMode {
    Claim,
    Ack,
    Abort { reason: Option<String> },
}

pub fn default_document() -> Json {
    Json::object([
        ("version", Json::Int(1)),
        ("work", Json::object([] as [(&str, Json); 0])),
        ("history", Json::Array(Vec::new())),
        ("switches", Json::Array(Vec::new())),
        ("legacy", Json::Array(Vec::new())),
        ("size", Json::Int(0)),
    ])
}

fn load_owned_document(path: &Path) -> Result<(Json, Option<PathBuf>), ContinuationError> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Json::Object(Vec::new()), None))
        }
        Err(error) => return Err(ContinuationError::store(error)),
    };
    match Json::parse_bytes(&raw) {
        Ok(document @ Json::Object(_)) => Ok((document, None)),
        _ => {
            let stem = path
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("continuation");
            let recovery = preserve_recovery(path, &raw, stem)?;
            Ok((Json::Object(Vec::new()), Some(recovery)))
        }
    }
}

pub struct ContinuationStore {
    pub path: PathBuf,
    pub ledger_path: PathBuf,
    lock_path: PathBuf,
    pub data: Json,
    pub blocked: bool,
    pub recovery_path: Option<PathBuf>,
    claims: HashMap<ClaimKey, String>,
    aliases: HashMap<(String, String), ClaimKey>,
    end: usize,
    depth: usize,
}

impl ContinuationStore {
    pub fn open(folder: &Path, now: f64) -> Result<Self, ContinuationError> {
        fs::create_dir_all(folder).map_err(ContinuationError::store)?;
        let path = folder.join("continuation.json");
        let ledger_path = folder.join("send_once.jsonl");
        let lock_path = folder.join("continuation.lock");
        let lock = exclusive_file_lock(&lock_path)?;
        let mut data = default_document();
        let mut blocked = false;
        let mut recovery_path = None;
        if path.exists() {
            match fs::read(&path) {
                Ok(raw) => match Json::parse_bytes(&raw) {
                    Ok(saved @ Json::Object(_)) => {
                        let mut valid = saved.int_at("version") == Some(1)
                            && ledger_path.exists()
                            && required_keys_present(&saved)
                            && matches!(saved.get("work"), Some(Json::Object(_)))
                            && matches!(saved.get("history"), Some(Json::Array(_)))
                            && matches!(saved.get("switches"), Some(Json::Array(_)))
                            && matches!(saved.get("legacy"), Some(Json::Array(_)))
                            && saved.int_at("size").is_some();
                        if valid {
                            if let Some(archive_hash) = saved.str_at("archive") {
                                valid = archive_matches(folder, archive_hash, &saved);
                            }
                        }
                        if valid {
                            for (key, value) in saved.as_object().unwrap_or(&[]) {
                                data.set(key, value.clone());
                            }
                        } else {
                            blocked = true;
                        }
                    }
                    _ => {
                        let recovery = preserve_recovery(&path, &raw, "continuation")?;
                        recovery_path = Some(recovery);
                        blocked = true;
                    }
                },
                Err(error) => return Err(ContinuationError::store(error)),
            }
        } else {
            // A fresh folder must not silently discard a non-empty ledger.
            if ledger_path.exists() && fs::metadata(&ledger_path).map(|m| m.len()).unwrap_or(0) > 0
            {
                blocked = true;
            } else if !ledger_path.exists() {
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(&ledger_path)
                    .map_err(ContinuationError::store)?;
            }
        }
        let mut store = Self {
            path,
            ledger_path,
            lock_path,
            data,
            blocked,
            recovery_path,
            claims: HashMap::new(),
            aliases: HashMap::new(),
            end: 0,
            depth: 1,
        };
        let result = store.transaction_inner(now, |store| {
            store.read_ledger()?;
            store.repair_after_crash(now)?;
            Ok(())
        });
        store.depth = 0;
        drop(lock);
        if result.is_err() {
            store.data.set("work", Json::Object(Vec::new()));
            store.data.set("history", Json::Array(Vec::new()));
            store.data.set("switches", Json::Array(Vec::new()));
            store.blocked = true;
        }
        if store.blocked && store.recovery_path.is_none() {
            store.recovery_path = Some(store.path.clone());
        }
        Ok(store)
    }

    fn repair_after_crash(&mut self, now: f64) -> Result<(), ContinuationError> {
        let Some(entries) = self
            .data
            .get("work")
            .and_then(Json::as_object)
            .map(<[(String, Json)]>::to_vec)
        else {
            return Ok(());
        };
        let mut repaired = Vec::with_capacity(entries.len());
        for (thread, mut row) in entries {
            let mut key = ClaimKey::from_row(&row)?;
            // A crash between ledger fsync and projection replacement leaves a
            // queued row with only the old provider IDs.
            if !row.contains_key("cut_key") {
                if let Some(alias) = self
                    .aliases
                    .get(&(thread.clone(), turn_id(&row).to_owned()))
                {
                    key = alias.clone();
                    row.set(
                        "cut_key",
                        Json::Array(key.0.iter().map(Json::from).collect()),
                    );
                }
            }
            let state = row.str_at("state").unwrap_or("");
            if state == "sending" || (state == "queued" && self.claims.contains_key(&key)) {
                let claim = self.claims.get(&key).map(Json::from).unwrap_or(Json::Null);
                let changes = Json::object([
                    ("state", Json::from("failed")),
                    ("note", Json::from("发送结果待核实")),
                    ("unresolved", Json::Bool(true)),
                    ("claim", claim),
                ]);
                stamp_json(&mut row, &changes, now);
            }
            repaired.push((thread, row));
        }
        let mut work = Json::Object(Vec::new());
        for (thread, row) in repaired {
            work.set(&thread, row);
        }
        self.data.set("work", work);
        Ok(())
    }

    fn read_ledger(&mut self) -> Result<(), ContinuationError> {
        let raw = fs::read(&self.ledger_path).map_err(ContinuationError::store)?;
        let end = raw
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let recorded = self.data.int_at("size").unwrap_or(0).max(0) as usize;
        if end < recorded {
            return Err(ContinuationError::store("ledger shrank"));
        }
        let mut claims = HashMap::new();
        let mut aliases = HashMap::new();
        for line in raw[..end].split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let event = Json::parse_bytes(line)
                .map_err(|_| ContinuationError::store("invalid ledger record"))?;
            if !matches!(event, Json::Object(_)) {
                return Err(ContinuationError::store("invalid ledger record"));
            }
            let thread = event
                .str_at("thread_id")
                .ok_or_else(|| ContinuationError::store("ledger thread_id missing"))?
                .to_owned();
            let turn = event
                .str_at("failed_turn_id")
                .ok_or_else(|| ContinuationError::store("ledger failed_turn_id missing"))?
                .to_owned();
            let claim = event
                .str_at("claim")
                .ok_or_else(|| ContinuationError::store("ledger claim missing"))?
                .to_owned();
            let cause = event
                .str_at("cause")
                .ok_or_else(|| ContinuationError::store("ledger cause missing"))?
                .to_owned();
            let cut_key = match event.get("cut_key") {
                None | Some(Json::Null) => None,
                Some(Json::Array(items)) if items.is_empty() => None,
                Some(Json::Array(items)) => {
                    let mut values = Vec::with_capacity(items.len());
                    for item in items {
                        values.push(
                            item.as_str()
                                .ok_or_else(|| {
                                    ContinuationError::store("ledger cut_key must hold strings")
                                })?
                                .to_owned(),
                        );
                    }
                    Some(ClaimKey(values))
                }
                Some(_) => {
                    return Err(ContinuationError::store(
                        "ledger cut_key must be an array or null",
                    ))
                }
            };
            let key = cut_key
                .clone()
                .unwrap_or_else(|| ClaimKey::pair(&thread, &turn));
            let alias = (thread, turn);
            if matches!(cause.as_str(), "manual_ack" | "pre_send_abort") {
                if claims.get(&key) != Some(&claim) {
                    return Err(ContinuationError::store("ledger claim mismatch"));
                }
                claims.remove(&key);
                if aliases.get(&alias) == Some(&key) {
                    aliases.remove(&alias);
                }
            } else {
                claims.insert(key.clone(), claim);
                if let Some(cut_key) = cut_key {
                    aliases.insert(alias, cut_key);
                }
            }
        }
        self.claims = claims;
        self.aliases = aliases;
        self.end = end;
        self.data.set("size", Json::Int(end as i64));
        Ok(())
    }

    pub fn claim_key(&self, row: &Json) -> Result<ClaimKey, ContinuationError> {
        ClaimKey::from_row(row)
    }

    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    pub fn consumed(&self, row: &Json) -> bool {
        let turn = row.str_at("turn_id").unwrap_or("");
        let legacy_has = self
            .data
            .get("legacy")
            .and_then(Json::as_array)
            .is_some_and(|items| {
                let digest = turn_digest(turn);
                items
                    .iter()
                    .any(|item| item.as_str() == Some(digest.as_str()))
            });
        if legacy_has {
            return true;
        }
        let Ok(key) = ClaimKey::from_row(row) else {
            return false;
        };
        if self.claims.contains_key(&key) {
            return true;
        }
        if let (Some(thread), Some(turn)) = (row.str_at("thread_id"), row.str_at("turn_id")) {
            if self.claims.contains_key(&ClaimKey::pair(thread, turn)) {
                return true;
            }
        }
        false
    }

    pub fn has_claim(&self, row: &Json) -> bool {
        ClaimKey::from_row(row)
            .ok()
            .is_some_and(|key| self.claims.contains_key(&key))
    }

    /// Append one ledger record before any adapter send. A crash after fsync
    /// can only lose a send, never duplicate one.
    pub fn append(
        &mut self,
        row: &mut Json,
        mode: AppendMode,
        now: f64,
    ) -> Result<bool, ContinuationError> {
        if self.blocked {
            return Err(ContinuationError::Blocked("continuation storage".into()));
        }
        self.read_ledger()?;
        let key = ClaimKey::from_row(row)?;
        let (claim, cause, abort_reason) = match &mode {
            AppendMode::Claim => {
                if self.consumed(row) {
                    return Ok(false);
                }
                let failure_kind = row
                    .str_at("failure_kind")
                    .ok_or_else(|| ContinuationError::store("row failure_kind missing"))?
                    .to_owned();
                (nx_vault::random_hex(16), failure_kind, None)
            }
            AppendMode::Ack => {
                let claim = row
                    .str_at("claim")
                    .ok_or_else(|| ContinuationError::store("ack requires a claim"))?
                    .to_owned();
                if self.claims.get(&key) != Some(&claim) {
                    return Ok(false);
                }
                (claim, "manual_ack".to_owned(), None)
            }
            AppendMode::Abort { reason } => {
                let claim = row
                    .str_at("claim")
                    .ok_or_else(|| ContinuationError::store("abort requires a claim"))?
                    .to_owned();
                if self.claims.get(&key) != Some(&claim) {
                    return Ok(false);
                }
                (
                    claim,
                    "pre_send_abort".to_owned(),
                    reason.clone().filter(|value| !value.is_empty()),
                )
            }
        };
        let thread_id = row
            .str_at("thread_id")
            .ok_or_else(|| ContinuationError::store("row thread_id missing"))?
            .to_owned();
        let failed_turn_id = row
            .str_at("turn_id")
            .ok_or_else(|| ContinuationError::store("row turn_id missing"))?
            .to_owned();
        let cut_key = row.get("cut_key").cloned().unwrap_or(Json::Null);
        let mut event = Json::object([
            ("thread_id", Json::from(thread_id)),
            ("failed_turn_id", Json::from(failed_turn_id)),
            ("cut_key", cut_key),
            ("occupied_at", Json::Float(now)),
            ("claim", Json::from(&claim)),
            ("cause", Json::from(cause)),
        ]);
        if let Some(reason) = abort_reason {
            event.set("reason", Json::from(reason));
        }
        let write_result = (|| -> Result<(), ContinuationError> {
            let mut stream = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.ledger_path)
                .map_err(ContinuationError::store)?;
            stream
                .seek(SeekFrom::Start(self.end as u64))
                .map_err(ContinuationError::store)?;
            stream
                .set_len(self.end as u64)
                .map_err(ContinuationError::store)?;
            let mut payload = event.to_bytes().map_err(ContinuationError::store)?;
            payload.push(b'\n');
            stream
                .write_all(&payload)
                .map_err(ContinuationError::store)?;
            stream.flush().map_err(ContinuationError::store)?;
            stream.sync_all().map_err(ContinuationError::store)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            self.blocked = true;
            return Err(error);
        }
        if let Err(error) = self.read_ledger() {
            self.blocked = true;
            return Err(error);
        }
        row.set("claim", Json::from(claim));
        Ok(true)
    }

    pub fn persist(&self) -> Result<(), ContinuationError> {
        let bytes = self.data.to_bytes().map_err(ContinuationError::store)?;
        atomic_replace(&self.path, &bytes, false)?;
        Ok(())
    }

    /// Load-modify-write transaction with rollback and atomic replacement.
    pub fn transaction<T>(
        &mut self,
        now: f64,
        operation: impl FnOnce(&mut Self) -> Result<T, ContinuationError>,
    ) -> Result<T, ContinuationError> {
        let outer = self.depth == 0;
        let _lock = if outer {
            Some(exclusive_file_lock(&self.lock_path)?)
        } else {
            None
        };
        self.depth += 1;
        let result = self.transaction_inner(now, operation);
        self.depth -= 1;
        result
    }

    fn transaction_inner<T>(
        &mut self,
        _now: f64,
        operation: impl FnOnce(&mut Self) -> Result<T, ContinuationError>,
    ) -> Result<T, ContinuationError> {
        if self.blocked {
            return Err(ContinuationError::Blocked("continuation storage".into()));
        }
        if self.depth == 1 && self.path.exists() {
            let (saved, recovery) = load_owned_document(&self.path)?;
            if recovery.is_some() || saved.int_at("version") != Some(1) {
                if let Some(recovery) = recovery {
                    self.recovery_path = Some(recovery);
                }
                self.blocked = true;
            } else if saved != self.data {
                for (key, value) in saved.as_object().unwrap_or(&[]) {
                    self.data.set(key, value.clone());
                }
                self.read_ledger()?;
            }
        }
        if self.blocked {
            return Err(ContinuationError::Blocked("continuation storage".into()));
        }
        let previous = self.data.clone();
        match operation(self) {
            Ok(value) => {
                if previous != self.data || !self.path.exists() {
                    self.persist()?;
                }
                Ok(value)
            }
            Err(error) => {
                self.data = previous;
                Err(error)
            }
        }
    }

    pub fn work_rows(&self) -> Vec<Json> {
        self.data
            .get("work")
            .and_then(Json::as_object)
            .map(|entries| entries.iter().map(|(_, row)| row.clone()).collect())
            .unwrap_or_default()
    }

    pub fn legacy(&self) -> Vec<String> {
        self.data
            .get("legacy")
            .and_then(Json::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn digest_turn(turn: &str) -> String {
        digest_hex(turn.as_bytes())
    }
}

fn turn_id(row: &Json) -> &str {
    row.str_at("turn_id").unwrap_or("")
}

fn required_keys_present(saved: &Json) -> bool {
    ["version", "work", "history", "switches", "legacy", "size"]
        .iter()
        .all(|key| saved.contains_key(key))
}

fn archive_matches(folder: &Path, expected: &str, saved: &Json) -> bool {
    let Ok(archive) = fs::read(folder.join("resume.legacy.json")) else {
        return false;
    };
    if digest_hex(&archive) != expected {
        return false;
    }
    let Ok(document) = Json::parse_bytes(&archive) else {
        return false;
    };
    let claims: Vec<&str> = match document.get("claims") {
        None => Vec::new(),
        Some(Json::Array(items)) => {
            let Some(values) = items
                .iter()
                .map(Json::as_str)
                .collect::<Option<Vec<&str>>>()
            else {
                return false;
            };
            values
        }
        Some(_) => return false,
    };
    let legacy: Vec<&str> = match saved.get("legacy").and_then(Json::as_array) {
        Some(items) => {
            let Some(values) = items
                .iter()
                .map(Json::as_str)
                .collect::<Option<Vec<&str>>>()
            else {
                return false;
            };
            values
        }
        None => return false,
    };
    claims.iter().all(|claim| legacy.contains(claim))
}

/// Helper used by the scheduler when a claim reservation is refused because
/// the turn is already consumed: keep the row blocked, never resend.
pub fn block_duplicate_claim(row: &mut Json, now: f64) {
    let changes = Json::object([
        ("state", Json::from("blocked")),
        ("note", Json::from("该回合已有发送记录")),
    ]);
    stamp_json(row, &changes, now);
}
