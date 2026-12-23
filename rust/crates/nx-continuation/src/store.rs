//! Process-serialized continuation store. The append-only `send_once.jsonl`
//! ledger wins over the `continuation.json` projection.
use crate::machine::{Admission, Attempt, Cut, PreparedAction, Request, Snapshot, State};
use crate::model::{stamp_json, turn_digest};
use crate::policy::ContinuationError;
use nx_vault::atomic::{atomic_replace, exclusive_file_lock, preserve_recovery};
use nx_vault::json::Json;
use nx_vault::sha256::digest_hex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Process-wide serialization keyed by canonical store lock path. A single
/// global mutex would deadlock when a transaction callback opens a store in
/// another directory, so each directory gets its own mutex.
static PROCESS_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn process_lock_key(lock_path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(lock_path) {
        return canonical;
    }
    let parent = lock_path.parent().unwrap_or_else(|| Path::new("."));
    let canonical_parent = fs::canonicalize(parent)
        .or_else(|_| std::path::absolute(parent))
        .unwrap_or_else(|_| parent.to_path_buf());
    match lock_path.file_name() {
        Some(name) => canonical_parent.join(name),
        None => canonical_parent,
    }
}

fn process_lock(lock_path: &Path) -> Arc<Mutex<()>> {
    let key = process_lock_key(lock_path);
    let locks = PROCESS_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn lock_process(slot: Option<&Arc<Mutex<()>>>) -> Option<MutexGuard<'_, ()>> {
    slot.map(|mutex| {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    })
}

fn lock_store(lock_path: &Path) -> Result<nx_vault::FileLock, ContinuationError> {
    let mut last_error = None;
    for delay_ms in [0u64, 1, 2, 5, 10, 20, 40, 80] {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        match exclusive_file_lock(lock_path) {
            Ok(lock) => return Ok(lock),
            Err(error) => last_error = Some(error),
        }
    }
    Err(ContinuationError::store(last_error.unwrap_or_else(|| {
        nx_vault::Error::credential("Cannot acquire continuation store lock")
    })))
}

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
                return Ok(Self::canonical(values));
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

    /// Normalizes persisted cut keys from before the owner fence was removed.
    pub fn canonical(mut values: Vec<String>) -> Self {
        if let [version, host, _, _, _, _, _, fence] = values.as_slice() {
            if version == "nx-cut-v1"
                && matches!(host.as_str(), "ChatGptDesktop" | "CodexCli" | "Orca")
                && fence.parse::<i64>().is_ok_and(|fence| fence > 0)
            {
                values.pop();
            }
        }
        Self(values)
    }

    fn matches_session(&self, target: &crate::machine::Target) -> bool {
        match self.0.as_slice() {
            [version, host, execution_host, profile, session, _, _] if version == "nx-cut-v1" => {
                *host == format!("{:?}", target.host)
                    && execution_host == &target.execution_host
                    && profile == &target.profile
                    && session == &target.session
            }
            [profile, session, _, _] => {
                target.host == crate::machine::Host::Orca
                    && target.execution_host == "local"
                    && profile == &target.profile
                    && session == &target.session
            }
            _ => false,
        }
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
    ledger: Ledger,
    live_dispatches: HashMap<String, u64>,
    depth: usize,
}

#[derive(Default)]
struct Ledger {
    claims: HashMap<ClaimKey, String>,
    aliases: HashMap<(String, String), ClaimKey>,
    attempts: BTreeMap<String, Attempt>,
    collisions: HashSet<ClaimKey>,
    dispatched_fallbacks: HashSet<String>,
    end: usize,
}

impl ContinuationStore {
    pub fn open(folder: &Path, now: f64) -> Result<Self, ContinuationError> {
        fs::create_dir_all(folder).map_err(ContinuationError::store)?;
        let path = folder.join("continuation.json");
        let ledger_path = folder.join("send_once.jsonl");
        let lock_path = folder.join("continuation.lock");
        let process_slot = Some(process_lock(&lock_path));
        let _process_guard = lock_process(process_slot.as_ref());
        let lock = lock_store(&lock_path)?;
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
                            if let Some(archive_hash) = saved.get("archive") {
                                valid = archive_hash
                                    .as_str()
                                    .is_some_and(|hash| archive_matches(folder, hash, &saved));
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
            } else {
                if !ledger_path.exists() {
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&ledger_path)
                        .map_err(ContinuationError::store)?
                        .sync_all()
                        .map_err(ContinuationError::store)?;
                }
                if folder.join("resume.json").exists() {
                    match import_legacy_resume(folder, &path, now) {
                        Ok(migrated) => data = migrated,
                        Err(_) => {
                            blocked = true;
                            recovery_path = Some(folder.join("resume.json"));
                        }
                    }
                }
            }
        }
        let mut store = Self {
            path,
            ledger_path,
            lock_path,
            data,
            blocked,
            recovery_path,
            ledger: Ledger::default(),
            live_dispatches: HashMap::new(),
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
            let parsed_has_cut_key = row.get("cut_key").is_some_and(Json::truthy);
            // A crash between ledger fsync and projection replacement leaves a
            // queued row with a missing/null `cut_key` or provider-only IDs.
            // Resolve the canonical alias identity while holding the lock.
            if let Some(canonical) = self.ledger.claimed_identity(&row) {
                let differs_from_pair = match (row.str_at("thread_id"), row.str_at("turn_id")) {
                    (Some(thread_id), Some(turn)) => canonical != ClaimKey::pair(thread_id, turn),
                    _ => true,
                };
                if !parsed_has_cut_key && differs_from_pair {
                    row.set(
                        "cut_key",
                        Json::Array(canonical.0.iter().map(Json::from).collect()),
                    );
                }
                key = canonical;
            }
            let state = row.str_at("state").unwrap_or("");
            let claim = self.ledger.claims.get(&key);
            let machine_owned = claim.is_some_and(|claim| self.ledger.attempts.contains_key(claim));
            if !machine_owned && (state == "sending" || (state == "queued" && claim.is_some())) {
                let claim = if self.ledger.collisions.contains(&key) {
                    Json::Null
                } else {
                    self.ledger
                        .claims
                        .get(&key)
                        .map(Json::from)
                        .unwrap_or(Json::Null)
                };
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
        let recorded = self.data.int_at("size").unwrap_or(0).max(0) as usize;
        self.ledger = Ledger::read(&self.ledger_path, recorded)?;
        if !self.ledger.attempts.is_empty() || self.data.contains_key("attempts") {
            self.data.set(
                "attempts",
                Json::Object(
                    self.ledger
                        .attempts
                        .iter()
                        .map(|(operation, attempt)| (operation.clone(), attempt.document()))
                        .collect(),
                ),
            );
        }
        self.data.set("size", Json::Int(self.ledger.end as i64));
        Ok(())
    }

    /// Verify a legacy row's exact active token from the same replay used by
    /// writers. A collision never authorizes the legacy adapter to act.
    pub fn exact_ledger_claim(
        path: &Path,
        row: &Json,
    ) -> Result<Option<String>, ContinuationError> {
        let ledger = Ledger::read(path, 0)?;
        Ok(ledger
            .claimed_identity(row)
            .filter(|key| !ledger.collisions.contains(key))
            .and_then(|key| ledger.claims.get(&key))
            .filter(|claim| !claim.is_empty() && row.str_at("claim") == Some(claim.as_str()))
            .cloned())
    }
}

impl Ledger {
    fn read(path: &Path, recorded: usize) -> Result<Self, ContinuationError> {
        let raw = fs::read(path).map_err(ContinuationError::store)?;
        let end = raw
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        if end < recorded {
            return Err(ContinuationError::store("ledger shrank"));
        }
        // Validate each historical fence independently. The canonical
        // projection is built after exact claims, revisions and releases replay.
        let mut active: HashMap<ClaimKey, HashMap<ClaimKey, String>> = HashMap::new();
        // Multiple live fences can share a provider alias. Keep their order so
        // releasing the most recent owner exposes any earlier live owner.
        let mut alias_owners: HashMap<(String, String), Vec<(ClaimKey, ClaimKey)>> = HashMap::new();
        let mut attempts: BTreeMap<String, Attempt> = BTreeMap::new();
        let mut dispatched_fallbacks = HashSet::new();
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
            let raw_key = cut_key.unwrap_or_else(|| ClaimKey::pair(&thread, &turn));
            let key = ClaimKey::canonical(raw_key.0.clone());
            let alias = (thread, turn);
            let previous_alias = alias_owners
                .get(&alias)
                .and_then(|owners| owners.last())
                .map(|(canonical, _)| canonical);
            let group = active.entry(key.clone()).or_default();
            let owner_fence;
            if cause == "nx_attempt_v1" {
                let mut attempt = event
                    .get("attempt")
                    .and_then(Attempt::from_document)
                    .ok_or_else(|| ContinuationError::store("invalid continuation attempt"))?;
                let previous = attempts.get(&claim);
                let existing_fence = previous.and_then(|_| {
                    Self::matching_claim(group, (raw_key != key).then_some(&raw_key), &claim)
                });
                if attempt.request.operation != claim
                    || attempt.action.cut.key() != key
                    || alias
                        != (
                            attempt.action.cut.target.provider_thread.clone(),
                            attempt.action.cut.old_turn.clone(),
                        )
                    || match previous {
                        Some(previous) => {
                            existing_fence.is_none()
                                || previous.action.cut != attempt.action.cut
                                || previous.revision.checked_add(1) != Some(attempt.revision)
                        }
                        None => {
                            attempt.revision != 0
                                || attempt.state != State::Reserved
                                || group.contains_key(&raw_key)
                                || (raw_key == key && !group.is_empty())
                                || previous_alias
                                    .is_some_and(|saved| saved != &key || raw_key == key)
                        }
                    }
                {
                    return Err(ContinuationError::store(
                        "continuation attempt identity mismatch",
                    ));
                }
                owner_fence = existing_fence.cloned().unwrap_or_else(|| raw_key.clone());
                if let Some(previous) = previous {
                    if previous.state == State::Reconciling
                        && previous.request != attempt.request
                        && matches!(
                            attempt.state,
                            State::Dispatching
                                | State::AwaitingStart
                                | State::Reconciling
                                | State::Started
                                | State::SameTurnResumed
                                | State::Ready
                                | State::Finished
                                | State::TurnFailed
                        )
                    {
                        dispatched_fallbacks.insert(claim.clone());
                    }
                    if dispatched_fallbacks.contains(&claim) {
                        // The old fallback might also have run. Evidence about
                        // the original request alone cannot release this session.
                        let revision = attempt.revision;
                        attempt.clone_from(previous);
                        attempt.revision = revision;
                    } else {
                        attempt.replay_reconciliation(previous);
                    }
                } else {
                    group.insert(raw_key, claim.clone());
                }
                attempts.insert(claim, attempt);
            } else if matches!(cause.as_str(), "manual_ack" | "pre_send_abort") {
                if attempts.contains_key(&claim) {
                    return Err(ContinuationError::store(
                        "continuation attempt cannot be released by a legacy event",
                    ));
                }
                let matched = Self::matching_claim(group, None, &claim).cloned();
                let Some(matched) = matched else {
                    return Err(ContinuationError::store("ledger claim mismatch"));
                };
                group.remove(&matched);
                Self::remove_alias_owner(&mut alias_owners, &matched);
                if group.is_empty() {
                    active.remove(&key);
                }
                continue;
            } else {
                if group
                    .get(&raw_key)
                    .is_some_and(|old| attempts.contains_key(old) && old != &claim)
                    || (raw_key == key
                        && group
                            .values()
                            .any(|old| attempts.contains_key(old) && old != &claim))
                    || (previous_alias.is_some_and(|previous| previous != &key)
                        && attempts.values().any(|attempt| {
                            attempt.action.cut.target.provider_thread == alias.0
                                && attempt.action.cut.old_turn == alias.1
                        }))
                {
                    return Err(ContinuationError::store("continuation attempt overwritten"));
                }
                if group.get(&raw_key).is_some_and(|saved| saved != &claim) {
                    Self::remove_alias_owner(&mut alias_owners, &raw_key);
                }
                owner_fence = raw_key.clone();
                group.insert(raw_key, claim);
            }
            let owners = alias_owners.entry(alias).or_default();
            owners.retain(|(_, fence)| fence != &owner_fence);
            owners.push((key, owner_fence));
        }
        let mut claims = HashMap::new();
        let mut collisions = HashSet::new();
        for (key, group) in active {
            if group.len() > 1 {
                collisions.insert(key.clone());
            }
            if let Some(claim) = group.into_values().max_by(|a, b| {
                Self::claim_priority(attempts.get(a))
                    .cmp(&Self::claim_priority(attempts.get(b)))
                    .then_with(|| a.cmp(b))
            }) {
                claims.insert(key, claim);
            }
        }
        Ok(Self {
            claims,
            aliases: alias_owners
                .into_iter()
                .filter_map(|(alias, mut owners)| owners.pop().map(|(key, _)| (alias, key)))
                .collect(),
            attempts,
            collisions,
            dispatched_fallbacks,
            end,
        })
    }

    fn remove_alias_owner(
        alias_owners: &mut HashMap<(String, String), Vec<(ClaimKey, ClaimKey)>>,
        released_fence: &ClaimKey,
    ) {
        alias_owners.retain(|_, owners| {
            owners.retain(|(_, fence)| fence != released_fence);
            !owners.is_empty()
        });
    }

    fn matching_claim<'a>(
        group: &'a HashMap<ClaimKey, String>,
        fenced: Option<&ClaimKey>,
        token: &str,
    ) -> Option<&'a ClaimKey> {
        if let Some(raw) = fenced {
            return group
                .get_key_value(raw)
                .filter(|(_, claim)| *claim == token)
                .map(|(key, _)| key);
        }
        // New revisions and releases of pre-migration records use the canonical
        // key. Match their exact token to the original fenced record.
        let mut matches = group.iter().filter(|(_, claim)| *claim == token);
        let (key, _) = matches.next()?;
        matches.next().is_none().then_some(key)
    }

    fn claim_priority(attempt: Option<&Attempt>) -> u8 {
        match attempt.map(Attempt::review_state) {
            Some(State::Reconciling | State::AwaitingStart) => 4,
            None => 3, // Legacy claim with no admission evidence.
            Some(State::Started | State::SameTurnResumed) => 2,
            Some(State::Ready | State::Reserved) => 1,
            _ => 0,
        }
    }
}

impl ContinuationStore {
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
        self.ledger.claimed_identity(row).is_some()
    }

    pub fn has_claim(&self, row: &Json) -> bool {
        self.ledger.claimed_identity(row).is_some()
    }
}

impl Ledger {
    /// Resolve the canonical claimed key for a row from its explicit
    /// `cut_key`, the provider `(thread_id, turn_id)` key, and any recorded
    /// alias mapping. Checks every identity before admitting a claim.
    fn claimed_identity(&self, row: &Json) -> Option<ClaimKey> {
        if let Ok(key) = ClaimKey::from_row(row) {
            if self.claims.contains_key(&key) {
                return Some(key);
            }
        }
        let (Some(thread), Some(turn)) = (row.str_at("thread_id"), row.str_at("turn_id")) else {
            return None;
        };
        let pair = ClaimKey::pair(thread, turn);
        if self.claims.contains_key(&pair) {
            return Some(pair);
        }
        let alias = self.aliases.get(&(thread.to_owned(), turn.to_owned()))?;
        self.claims.contains_key(alias).then(|| alias.clone())
    }
}

impl ContinuationStore {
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
        let outer = self.depth == 0;
        let process_slot = outer.then(|| process_lock(&self.lock_path));
        let _process_guard = lock_process(process_slot.as_ref());
        let _file_lock = if outer {
            Some(lock_store(&self.lock_path)?)
        } else {
            None
        };
        // Read the ledger while holding the exclusive lock so identity checks
        // and the append observe one coherent state across processes.
        self.read_ledger()?;
        let row_key = ClaimKey::from_row(row)?;
        let thread_id = row
            .str_at("thread_id")
            .ok_or_else(|| ContinuationError::store("row thread_id missing"))?
            .to_owned();
        let failed_turn_id = row
            .str_at("turn_id")
            .ok_or_else(|| ContinuationError::store("row turn_id missing"))?
            .to_owned();
        let (key, claim, cause, abort_reason) = match &mode {
            AppendMode::Claim => {
                if self.consumed(row)
                    || self.attempts().any(|attempt| {
                        attempt.holds_session()
                            && attempt.action.cut.target.provider_thread == thread_id
                    })
                {
                    return Ok(false);
                }
                let failure_kind = row
                    .str_at("failure_kind")
                    .ok_or_else(|| ContinuationError::store("row failure_kind missing"))?
                    .to_owned();
                (
                    row_key.clone(),
                    nx_vault::random_hex(16),
                    failure_kind,
                    None,
                )
            }
            AppendMode::Ack => {
                let claim = row
                    .str_at("claim")
                    .ok_or_else(|| ContinuationError::store("ack requires a claim"))?
                    .to_owned();
                let Some(key) = self.ledger.claimed_identity(row) else {
                    return Ok(false);
                };
                if self.ledger.claims.get(&key) != Some(&claim)
                    || self.ledger.collisions.contains(&key)
                    || self.ledger.attempts.contains_key(&claim)
                {
                    return Ok(false);
                }
                (key, claim, "manual_ack".to_owned(), None)
            }
            AppendMode::Abort { reason } => {
                let claim = row
                    .str_at("claim")
                    .ok_or_else(|| ContinuationError::store("abort requires a claim"))?
                    .to_owned();
                let Some(key) = self.ledger.claimed_identity(row) else {
                    return Ok(false);
                };
                if self.ledger.claims.get(&key) != Some(&claim)
                    || self.ledger.collisions.contains(&key)
                    || self.ledger.attempts.contains_key(&claim)
                {
                    return Ok(false);
                }
                (
                    key,
                    claim,
                    "pre_send_abort".to_owned(),
                    reason.clone().filter(|value| !value.is_empty()),
                )
            }
        };
        let cut_key = if key == ClaimKey::pair(&thread_id, &failed_turn_id) {
            Json::Null
        } else {
            Json::Array(key.0.iter().map(Json::from).collect())
        };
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
        self.write_event(&event)?;
        row.set("claim", Json::from(claim));
        Ok(true)
    }

    fn write_event(&mut self, event: &Json) -> Result<(), ContinuationError> {
        let write_result = (|| -> Result<(), ContinuationError> {
            let mut stream = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.ledger_path)
                .map_err(ContinuationError::store)?;
            let current_len = stream.metadata().map_err(ContinuationError::store)?.len();
            let end = self.ledger.end as u64;
            if current_len < end {
                return Err(ContinuationError::store("ledger shrank"));
            }
            // Under the exclusive lock, trim only an incomplete trailing
            // record lacking a terminating newline. Complete records written
            // by a concurrent process are never truncated.
            if current_len > end {
                stream.set_len(end).map_err(ContinuationError::store)?;
            }
            stream
                .seek(SeekFrom::Start(end))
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
        Ok(())
    }

    /// A fresh reservation and every subsequent revision are fsynced before
    /// replacing the compatible JSON projection. A failed projection write
    /// leaves the reservation discoverable through journal replay.
    pub fn reserve_attempt(
        &mut self,
        snapshot: &Snapshot,
        action: PreparedAction,
        runtime_generation: &str,
        now: f64,
    ) -> Result<Option<Attempt>, ContinuationError> {
        if snapshot.assess().state != State::Detected
            || snapshot.cut != action.cut
            || snapshot.revision != action.expected
            || runtime_generation.is_empty()
            || snapshot.account_route.is_empty()
            || action.expected.cursor.is_empty()
            || action.expected.owner_generation.is_empty()
        {
            return Ok(None);
        }
        self.transaction(now, |store| {
            store.read_ledger()?;
            let row = Self::cut_row(&action.cut);
            let target = &action.cut.target;
            if store.consumed(&row)
                || store.attempts().any(|attempt| {
                    let old = &attempt.action.cut.target;
                    // A new epoch on the same placement cannot release unknown admission.
                    attempt.holds_session()
                        && (old.provider_thread == target.provider_thread
                            || (old.host == target.host
                                && old.execution_host == target.execution_host
                                && old.profile == target.profile
                                && old.session == target.session))
                })
                || store.review_rows().any(|old| {
                    (old.bool_at("unresolved") == Some(true)
                        || matches!(old.str_at("state"), Some("sending" | "sent")))
                        && store.legacy_row_matches(old, &action.cut)
                        && store
                            .ledger
                            .claimed_identity(old)
                            .and_then(|key| store.ledger.claims.get(&key))
                            .is_none_or(|claim| !store.ledger.attempts.contains_key(claim))
                })
            {
                return Ok(None);
            }
            let attempt = Attempt {
                action,
                request: Request {
                    operation: nx_vault::random_hex(16),
                    request: nx_vault::random_hex(16),
                    attempt: 1,
                },
                account_route: snapshot.account_route.clone(),
                runtime_generation: runtime_generation.to_owned(),
                state: State::Reserved,
                revision: 0,
                admission: None,
                successor: None,
                resumed_generation: None,
                evidence_cursor: None,
                host_request: None,
                dispatched_at: None,
                updated_at: now as i64,
            };
            store.write_attempt(&attempt, now)?;
            Ok(Some(attempt))
        })
    }

    /// Compare and swap a single state-machine transition. A caller must
    /// successfully commit Dispatching here before calling an external writer.
    /// Only the store instance that began the dispatch can record a synchronous,
    /// unbound rejection. Recovery needs proof bound to the original request.
    pub fn update_attempt(
        &mut self,
        operation: &str,
        expected_revision: u64,
        now: f64,
        transition: impl FnOnce(&mut Attempt) -> bool,
    ) -> Result<Option<Attempt>, ContinuationError> {
        let updated = self.transaction(now, |store| {
            store.read_ledger()?;
            if store.ledger.dispatched_fallbacks.contains(operation) {
                return Ok(None);
            }
            let Some(mut attempt) = store.ledger.attempts.get(operation).cloned() else {
                return Ok(None);
            };
            let previous_state = attempt.state;
            if attempt.revision != expected_revision || !transition(&mut attempt) {
                return Ok(None);
            }
            if matches!(attempt.state, State::Dispatching | State::Reserved)
                && store.ledger.collisions.contains(&attempt.action.cut.key())
            {
                return Ok(None);
            }
            if previous_state == State::Dispatching
                && matches!(
                    attempt.admission,
                    Some(Admission::NotInvoked | Admission::RejectedBeforeAdmission)
                )
                && store.live_dispatches.get(operation) != Some(&expected_revision)
            {
                return Ok(None);
            }
            if attempt.revision != expected_revision + 1 || attempt.request.operation != operation {
                return Err(ContinuationError::store(
                    "expected one continuation transition",
                ));
            }
            attempt.updated_at = now as i64;
            if attempt.state == State::Dispatching {
                attempt.dispatched_at = Some(now as i64);
            }
            store.write_attempt(&attempt, now)?;
            Ok(Some(attempt))
        })?;
        if let Some(attempt) = &updated {
            if attempt.state == State::Dispatching {
                self.live_dispatches
                    .insert(operation.to_owned(), attempt.revision);
            } else {
                self.live_dispatches.remove(operation);
            }
        }
        Ok(updated)
    }

    pub fn attempt(&self, cut: &Cut) -> Option<&Attempt> {
        let key = self.ledger.claimed_identity(&Self::cut_row(cut))?;
        self.ledger.attempts.get(self.ledger.claims.get(&key)?)
    }

    pub fn attempts(&self) -> impl Iterator<Item = &Attempt> {
        self.ledger.attempts.values()
    }

    pub fn visible_attempts(&self) -> impl Iterator<Item = &Attempt> {
        self.attempts()
            .filter(|attempt| self.attempt_is_visible(attempt))
    }

    pub fn attempt_is_visible(&self, attempt: &Attempt) -> bool {
        !self
            .data
            .get("hidden_attempts")
            .is_some_and(|hidden| hidden.bool_at(&attempt.request.operation) == Some(true))
    }

    /// Presentation only. An unresolved attempt remains visible and every
    /// terminal attempt keeps its journal claim.
    pub fn hide_finished_attempts(&mut self) {
        let mut hidden = self
            .data
            .get("hidden_attempts")
            .cloned()
            .filter(|value| value.as_object().is_some())
            .unwrap_or(Json::Object(Vec::new()));
        for attempt in self.attempts().filter(|attempt| !attempt.holds_session()) {
            hidden.set(&attempt.request.operation, Json::Bool(true));
        }
        if hidden.truthy() {
            self.data.set("hidden_attempts", hidden);
        }
    }

    /// Includes legacy claims without a projected row and manually hidden rows.
    pub fn legacy_review(&self, cut: &Cut) -> Option<(Option<&str>, bool)> {
        let key = self.ledger.claimed_identity(&Self::cut_row(cut));
        let claim = key.as_ref().and_then(|key| self.ledger.claims.get(key));
        if claim.is_some_and(|claim| self.ledger.attempts.contains_key(claim)) {
            return None;
        }
        let unresolved = self.review_rows().any(|row| {
            row.bool_at("unresolved") == Some(true) && self.legacy_row_matches(row, cut)
        });
        (claim.is_some() || unresolved).then_some((claim.map(String::as_str), unresolved))
    }

    fn legacy_row_matches(&self, row: &Json, cut: &Cut) -> bool {
        let target = &cut.target;
        let cut_key = cut.key();
        row.str_at("thread_id") == Some(target.provider_thread.as_str())
            || ClaimKey::from_row(row)
                .ok()
                .into_iter()
                .chain(
                    row.str_at("thread_id")
                        .zip(row.str_at("turn_id"))
                        .and_then(|(thread, turn)| {
                            self.ledger.aliases.get(&(thread.into(), turn.into()))
                        })
                        .cloned(),
                )
                .any(|key| key == cut_key || key.matches_session(target))
            || (target.host == crate::machine::Host::Orca
                && target.execution_host == "local"
                && (row.str_at("retired_orca_session") == Some(target.session.as_str())
                    || row
                        .get("prior_orca_owner")
                        .and_then(|owner| owner.str_at("session"))
                        == Some(target.session.as_str())
                    || row
                        .get_path(&["receipt", "binding"])
                        .is_some_and(|binding| {
                            binding
                                .str_at("session_id")
                                .or_else(|| binding.str_at("session"))
                                == Some(target.session.as_str())
                        })))
    }

    fn review_rows(&self) -> impl Iterator<Item = &Json> {
        self.data
            .get("work")
            .and_then(Json::as_object)
            .unwrap_or_default()
            .iter()
            .map(|(_, row)| row)
            .chain(
                self.data
                    .get("history")
                    .and_then(Json::as_array)
                    .unwrap_or_default(),
            )
    }

    fn cut_row(cut: &Cut) -> Json {
        Json::object([
            ("thread_id", Json::from(&cut.target.provider_thread)),
            ("turn_id", Json::from(&cut.old_turn)),
            (
                "cut_key",
                Json::Array(cut.key().0.iter().map(Json::from).collect()),
            ),
        ])
    }

    fn write_attempt(&mut self, attempt: &Attempt, now: f64) -> Result<(), ContinuationError> {
        let mut event = Self::cut_row(&attempt.action.cut);
        event.remove("turn_id");
        event.set("failed_turn_id", Json::from(&attempt.action.cut.old_turn));
        event.set("claim", Json::from(&attempt.request.operation));
        event.set("cause", Json::from("nx_attempt_v1"));
        event.set("occupied_at", Json::Float(now));
        event.set("attempt", attempt.document());
        self.write_event(&event)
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
        let process_slot = outer.then(|| process_lock(&self.lock_path));
        let _process_guard = lock_process(process_slot.as_ref());
        let _file_lock = if outer {
            Some(lock_store(&self.lock_path)?)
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

fn required_keys_present(saved: &Json) -> bool {
    ["version", "work", "history", "switches", "legacy", "size"]
        .iter()
        .all(|key| saved.contains_key(key))
}

fn legacy_claims(
    legacy: &Json,
    now: f64,
    mut visit: impl FnMut(&Json, f64),
) -> Result<BTreeSet<String>, ContinuationError> {
    let malformed = || ContinuationError::store("Invalid legacy continuation record");
    if legacy.as_object().is_none()
        || legacy
            .get("blocked")
            .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err(malformed());
    }
    let mut claims = BTreeSet::new();
    if let Some(items) = legacy.get("claims") {
        for item in items.as_array().ok_or_else(malformed)? {
            let hash = item
                .as_str()
                .filter(|hash| {
                    hash.len() == 64
                        && hash
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .ok_or_else(malformed)?;
            claims.insert(hash.to_owned());
        }
    }
    let mut add_items = |items: &Json, timestamp: f64| -> Result<(), ContinuationError> {
        for row in items.as_array().ok_or_else(malformed)? {
            if row.as_object().is_none() {
                return Err(malformed());
            }
            let state = row.str_at("state");
            let reason = row.str_at("reason");
            if matches!(state, Some("acting" | "done" | "failed"))
                || row
                    .get("attempts")
                    .is_some_and(|value| !matches!(value, Json::Int(0)))
                || matches!(
                    reason,
                    Some(
                        "action_outcome_unknown"
                            | "start_not_observed"
                            | "orca_unconfirmed"
                            | "orca_chat_queued"
                    )
                )
            {
                let turn = row
                    .str_at("turn_id")
                    .filter(|turn| !turn.is_empty())
                    .ok_or_else(malformed)?;
                claims.insert(ContinuationStore::digest_turn(turn));
            }
            visit(row, timestamp);
        }
        Ok(())
    };
    if let Some(sessions) = legacy.get("sessions") {
        for session in sessions.as_array().ok_or_else(malformed)? {
            let timestamp = session
                .get("updated_at")
                .and_then(Json::as_number)
                .filter(|stamp| stamp.is_finite() && *stamp > 0.0)
                .unwrap_or(now);
            add_items(session.get("items").ok_or_else(malformed)?, timestamp)?;
        }
    }
    if let Some(pending) = legacy.get("pending") {
        add_items(pending, now)?;
    }
    Ok(claims)
}

fn import_legacy_resume(folder: &Path, path: &Path, now: f64) -> Result<Json, ContinuationError> {
    let original = nx_vault::atomic::assert_safe_path(&folder.join("resume.json"))
        .map_err(ContinuationError::store)?;
    let raw = fs::read(original).map_err(ContinuationError::store)?;
    let legacy = Json::parse_bytes(&raw).map_err(ContinuationError::store)?;
    let mut history = Vec::new();
    let claims = legacy_claims(&legacy, now, |row, timestamp| {
        if let Some(thread) = row.str_at("thread_id").filter(|thread| !thread.is_empty()) {
            history.push(Json::object([
                ("thread_id", thread.into()),
                ("state", "blocked".into()),
                ("updated_at", Json::Float(timestamp)),
                ("revision", nx_vault::random_hex(16).into()),
                (
                    "note",
                    if row.str_at("state") == Some("done") {
                        "旧版记录 · 已接续"
                    } else {
                        "旧版记录 · 请查看原任务"
                    }
                    .into(),
                ),
            ]));
        }
    })?;
    let archive = folder.join("resume.legacy.json");
    let archive = nx_vault::atomic::assert_safe_path(&archive).map_err(ContinuationError::store)?;
    match fs::read(&archive) {
        Ok(existing) if existing == raw => {}
        Ok(_) => {
            return Err(ContinuationError::store(
                "Invalid legacy continuation record",
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            atomic_replace(&archive, &raw, true).map_err(ContinuationError::store)?;
        }
        Err(error) => return Err(ContinuationError::store(error)),
    }
    let mut migrated = default_document();
    migrated.set("archive", digest_hex(&raw).into());
    migrated.set(
        "legacy",
        Json::Array(claims.into_iter().map(Json::from).collect()),
    );
    migrated.set("history", Json::Array(history));
    let encoded = migrated.to_bytes().map_err(ContinuationError::store)?;
    atomic_replace(path, &encoded, true).map_err(ContinuationError::store)?;
    Ok(migrated)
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
    let Ok(claims) = legacy_claims(&document, 0.0, |_, _| {}) else {
        return false;
    };
    let legacy: BTreeSet<&str> = match saved.get("legacy").and_then(Json::as_array) {
        Some(items) => {
            let Some(values) = items
                .iter()
                .map(Json::as_str)
                .collect::<Option<BTreeSet<&str>>>()
            else {
                return false;
            };
            values
        }
        None => return false,
    };
    claims.iter().all(|claim| legacy.contains(claim.as_str()))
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
