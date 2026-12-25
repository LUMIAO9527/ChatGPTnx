//! Credential store protection, encrypted snapshots, account vault,
//! password-protected backups and pure-Rust TOTP helpers for C-2b-1c.
//!
//! Layout (matching the Python client):
//! `accounts.txt`, `_data/state.json`, `_data/vault.json`,
//! `snapshots/<safe_email>.json`, `snapshots/removed/`,
//! `snapshots/recovery/`, plus a configurable `codex_home/auth.json`.
//! Snapshots and recovery copies are encrypted with current-user DPAPI;
//! the live `auth.json` stays raw client plaintext bytes.

use nx_vault::accounts;
use nx_vault::atomic;
use nx_vault::base64;
use nx_vault::credential;
use nx_vault::json::Json;
use nx_vault::settings;
use nx_vault::sha256;
use nx_vault::vault::{self, PutInput, Vault};
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAGIC: &[u8; 8] = b"NXBACK1\0";
pub const MAX_BACKUP_SIZE: usize = 32 * 1024 * 1024;
pub const PBKDF2_ITERATIONS: u32 = 600_000;
pub const MAX_CREDENTIAL_BYTES: usize = 2 * 1024 * 1024;
pub const PORTABLE_SETTINGS: [&str; 14] = [
    "appearance",
    "window_material",
    "notify_low",
    "notify_reset_expiry",
    "notify_credential",
    "auto_relay",
    "auto_relay_excluded",
    "early_anchor",
    "early_anchor_accounts",
    "task_continuation",
    "resume_message",
    "poll_minutes",
    "query_timeout",
    "query_workers",
];
pub const ACCOUNT_SETTINGS: [&str; 2] = ["auto_relay_excluded", "early_anchor_accounts"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultError(pub String);

impl VaultError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for VaultError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for VaultError {}

impl From<std::io::Error> for VaultError {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<nx_vault::Error> for VaultError {
    fn from(error: nx_vault::Error) -> Self {
        Self(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, VaultError>;
pub(crate) const SNAPSHOT_VERIFICATION_FAILED: &str = "Credential file verification failed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectReport {
    pub migrated: usize,
    pub protected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialDocument {
    pub email: String,
    pub workspace: String,
    pub access_token: String,
    pub account_id: String,
}

/// Location set for one ChatGPTnx data root and an explicit Codex home.
/// The live `auth.json` is never resolved from the real user profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
    data: PathBuf,
    snapshots: PathBuf,
    order: PathBuf,
    auth: PathBuf,
    codex_home: PathBuf,
}

impl Store {
    pub fn new(root: impl AsRef<Path>, codex_home: impl AsRef<Path>) -> Result<Self> {
        let root =
            std::path::absolute(root.as_ref()).map_err(|_| VaultError::new("账号目录不可用"))?;
        let codex_home = std::path::absolute(codex_home.as_ref())
            .map_err(|_| VaultError::new("登录目录不可用"))?;
        let data = root.join("_data");
        let snapshots = root.join("snapshots");
        let order = root.join("accounts.txt");
        let auth = codex_home.join("auth.json");
        Ok(Self {
            root,
            data,
            snapshots,
            order,
            auth,
            codex_home,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    pub fn snapshots_dir(&self) -> &Path {
        &self.snapshots
    }

    pub fn order_path(&self) -> &Path {
        &self.order
    }

    pub fn auth_path(&self) -> &Path {
        &self.auth
    }

    pub fn codex_home(&self) -> &Path {
        &self.codex_home
    }

    pub fn vault_path(&self) -> PathBuf {
        self.data.join("vault.json")
    }

    pub fn state_path(&self) -> PathBuf {
        self.data.join("state.json")
    }

    pub fn removed_dir(&self) -> PathBuf {
        self.snapshots.join("removed")
    }

    pub fn recovery_dir(&self) -> PathBuf {
        self.snapshots.join("recovery")
    }

    pub fn isolated_login_dir(&self) -> PathBuf {
        self.data.join("isolated-login")
    }

    pub fn ensure_layout(&self) -> Result<()> {
        for path in [
            self.root.as_path(),
            self.data.as_path(),
            self.snapshots.as_path(),
            &self.removed_dir(),
            &self.recovery_dir(),
            self.isolated_login_dir().as_path(),
        ] {
            atomic::assert_safe_path(path)?;
            fs::create_dir_all(path)?;
        }
        Ok(())
    }

    /// Startup protection: reject links/reparse points, verify every snapshot
    /// decrypts before touching permissions, then migrate legacy plaintext
    /// snapshots while preserving their timestamps. Fails closed.
    pub fn protect(&self) -> Result<ProtectReport> {
        self.ensure_layout()?;
        let _ = tree(&self.snapshots)?;
        let _ = tree(&self.data)?;
        let _ = tree(&self.order)?;
        let _lock = nx_vault::exclusive_store_lock(&self.snapshots)?;
        let snapshot_items = tree(&self.snapshots)?;
        let metadata_items = tree(&self.data)?;
        let order_items = tree(&self.order)?;
        let mut candidates = Vec::new();
        for path in &snapshot_items {
            if path.is_file()
                && path
                    .extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| value.eq_ignore_ascii_case("json"))
            {
                candidates.push(path.clone());
            }
        }
        for path in &candidates {
            let raw = fs::read(path)?;
            Json::parse_bytes(&raw).map_err(|_| VaultError::new(SNAPSHOT_VERIFICATION_FAILED))?;
            let decoded = credential::decode_credential_bytes(&raw)
                .map_err(|_| VaultError::new(SNAPSHOT_VERIFICATION_FAILED))?;
            Json::parse_bytes(&decoded)
                .map_err(|_| VaultError::new(SNAPSHOT_VERIFICATION_FAILED))?;
        }
        for path in snapshot_items
            .iter()
            .chain(metadata_items.iter())
            .chain(order_items.iter())
        {
            if path.file_name().and_then(|value| value.to_str()) != Some(".credentials.lock") {
                secure_private_path(path)?;
            }
        }
        let mut migrated = 0usize;
        for path in &candidates {
            let info = fs::metadata(path)?;
            let raw = fs::read(path)?;
            let envelope = Json::parse_bytes(&raw)
                .map_err(|_| VaultError::new("Credential file verification failed"))?;
            if envelope.get(nx_vault::FORMAT_KEY).is_none() {
                let decoded = credential::decode_credential_bytes(&raw)?;
                let accessed = info
                    .accessed()
                    .ok()
                    .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                    .map(|value| value.as_nanos().min(u128::from(u64::MAX)) as u64);
                let modified = info
                    .modified()
                    .ok()
                    .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                    .map(|value| value.as_nanos().min(u128::from(u64::MAX)) as u64);
                let times = match (accessed, modified) {
                    (Some(accessed), Some(modified)) => Some((accessed, modified)),
                    (None, Some(modified)) => Some((modified, modified)),
                    _ => None,
                };
                credential::write_credential_bytes(path, &decoded, times)?;
                migrated += 1;
            }
        }
        Ok(ProtectReport {
            migrated,
            protected: candidates.len(),
        })
    }

    pub fn snapshot_path(&self, email: &str) -> Result<PathBuf> {
        Ok(accounts::snapshot_path(&self.snapshots, email)?)
    }

    pub(crate) fn snapshot_notice(&self) -> Option<&'static str> {
        atomic::assert_safe_path(&self.order).ok()?;
        let accounts = self.read_accounts().ok()?;
        if accounts.is_empty() {
            return None;
        }
        let mut found = false;
        for email in accounts {
            if let Ok(path) = self.snapshot_path(&email) {
                if atomic::assert_safe_path(&path).is_ok_and(|path| path.is_file()) {
                    found = true;
                    if self
                        .read_snapshot(&email)
                        .ok()
                        .and_then(|bytes| credential_document(&bytes).ok())
                        .is_some_and(|doc| doc.email.eq_ignore_ascii_case(&email))
                    {
                        return None;
                    }
                }
            }
        }
        Some(if found { "unreadable" } else { "missing" })
    }

    pub fn read_snapshot(&self, email: &str) -> Result<Vec<u8>> {
        Ok(accounts::read_snapshot(&self.snapshots, email)?)
    }

    pub fn write_snapshot(&self, email: &str, plaintext: &[u8]) -> Result<()> {
        accounts::write_snapshot(&self.snapshots, email, plaintext)?;
        Ok(())
    }

    pub fn raw_fingerprint(&self, path: &Path) -> Option<String> {
        credential::fingerprint(path)
    }

    pub fn content_fingerprint(&self, path: &Path) -> Option<String> {
        credential::content_fingerprint(path)
    }

    pub fn snapshot_raw_fingerprint(&self, email: &str) -> Option<String> {
        self.snapshot_path(email)
            .ok()
            .and_then(|path| credential::fingerprint(&path))
    }

    pub fn snapshot_content_fingerprint(&self, email: &str) -> Option<String> {
        self.snapshot_path(email)
            .ok()
            .and_then(|path| credential::content_fingerprint(&path))
    }

    pub fn read_credential_file(&self, path: &Path) -> Result<Vec<u8>> {
        Ok(credential::read_credential_bytes(path)?)
    }

    /// Read a credential once and derive its on-disk fingerprint from the
    /// exact same bytes, avoiding a split read across credential and digest.
    pub fn read_credential_file_with_fingerprint(&self, path: &Path) -> Result<(Vec<u8>, String)> {
        let safe = atomic::assert_safe_path(path)?;
        let raw = fs::read(&safe)?;
        let fingerprint = sha256::digest_hex(&raw);
        let decoded = credential::decode_credential_bytes(&raw)?;
        Ok((decoded, fingerprint))
    }

    pub fn read_live_raw(&self) -> Result<Vec<u8>> {
        let path = atomic::assert_safe_path(&self.auth)?;
        Ok(fs::read(path)?)
    }

    /// Atomically replace live `auth.json` with raw client plaintext bytes.
    pub fn write_live_raw(&self, plaintext: &[u8]) -> Result<()> {
        let path = atomic::assert_safe_path(&self.auth)?;
        let expected = plaintext.to_vec();
        atomic::atomic_replace_with(&path, plaintext, false, None, |temp| {
            let written = fs::read(temp)?;
            if written != expected {
                return Err(nx_vault::Error::credential(
                    "Live credential verification failed",
                ));
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn write_raw_private(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let path = atomic::assert_safe_path(path)?;
        atomic::atomic_replace(&path, bytes, true)?;
        Ok(())
    }

    pub fn remove_if_exists(&self, path: &Path) -> Result<()> {
        let path = atomic::assert_safe_path(path)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Encrypted recovery copy under `snapshots/recovery/`.
    pub fn write_recovery_copy(&self, stem: &str, plaintext: &[u8]) -> Result<PathBuf> {
        self.ensure_layout()?;
        let path = self
            .recovery_dir()
            .join(format!("{stem}-{}.json", nx_vault::random_hex(8)));
        credential::write_credential_bytes(&path, plaintext, None)?;
        if credential::read_credential_bytes(&path)? != plaintext {
            return Err(VaultError::new("Recovery copy verification failed"));
        }
        Ok(path)
    }

    pub fn encrypt_credential(plaintext: &[u8]) -> Result<Vec<u8>> {
        Ok(credential::encode_credential_bytes(plaintext)?)
    }

    pub fn decrypt_credential(raw: &[u8]) -> Result<Vec<u8>> {
        Ok(credential::decode_credential_bytes(raw)?)
    }

    pub fn read_accounts(&self) -> Result<Vec<String>> {
        Ok(accounts::read_accounts(&self.order)?)
    }

    pub(crate) fn snapshot_created_at(&self, email: &str) -> Option<f64> {
        let path = atomic::assert_safe_path(&self.snapshot_path(email).ok()?).ok()?;
        Self::file_created_at(&path)
    }

    fn file_created_at(path: &Path) -> Option<f64> {
        let metadata = fs::metadata(path).ok()?;
        [metadata.created().ok(), metadata.modified().ok()]
            .into_iter()
            .flatten()
            .min()?
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs_f64())
    }

    pub(crate) fn account_created_at(&self, email: &str, meta: &Json) -> Option<f64> {
        nx_vault::account_date::created_at(meta)
            .or_else(|| self.snapshot_created_at(email))
            .or_else(|| Self::file_created_at(&self.order))
    }

    pub(crate) fn membership_expiry(&self, email: &str, meta: &Json) -> Json {
        use nx_vault::account_date::{local_day, membership_expiry};
        let recorded_on = self
            .account_created_at(email, meta)
            .map(|time| local_day(time as i64));
        membership_expiry(meta.str_at("subscription_date"), recorded_on.as_deref())
            .map(Json::from)
            .unwrap_or(Json::Null)
    }

    pub(crate) fn remember_account_dates(&self, emails: &[String]) -> Result<()> {
        let path = self.state_path();
        let _lock = nx_vault::exclusive_file_lock(&path.with_extension("mobile-settings.lock"))?;
        atomic::assert_safe_path(&path)?;
        let mut state = match fs::read(&path) {
            Ok(raw) => Json::parse_bytes(&raw).map_err(nx_vault::Error::from)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Json::Object(vec![]),
            Err(error) => return Err(error.into()),
        };
        let mut all = state
            .get("account_meta")
            .cloned()
            .unwrap_or(Json::Object(vec![]));
        if state.as_object().is_none() || all.as_object().is_none() {
            return Err(VaultError::new("账号资料格式不正确"));
        }
        let mut changed = false;
        for email in emails {
            let mut meta = all.get(email).cloned().unwrap_or(Json::Object(vec![]));
            if meta.as_object().is_none() || nx_vault::account_date::created_at(&meta).is_some() {
                continue;
            }
            if let Some(timestamp) = self.account_created_at(email, &meta) {
                meta.set("created_at", Json::Float(timestamp));
                all.set(email, meta);
                changed = true;
            }
        }
        if changed {
            state.set("account_meta", all);
            settings::write_state(&path, &state)?;
        }
        Ok(())
    }

    pub fn current_account(&self) -> Option<String> {
        let emails = self.read_accounts().ok()?;
        accounts::current_account(&self.snapshots, &self.auth, &emails)
    }

    pub fn activate_account(&self, email: &str) -> Result<()> {
        accounts::append_account(&self.order, email)?;
        // A snapshot can still supply the date if metadata is temporarily unwritable.
        let _ = self.remember_account_dates(&[email.to_owned()]);
        if let Ok(entries) = fs::read_dir(self.removed_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some((removed_email, _)) = credential::identity(&path) {
                    if removed_email.is_some_and(|value| value.eq_ignore_ascii_case(email)) {
                        let _ = atomic::assert_safe_path(&path)
                            .and_then(|safe| fs::remove_file(safe).map_err(Into::into));
                    }
                }
            }
        }
        Ok(())
    }

    // ---- account vault -------------------------------------------------

    pub fn vault_open(&self) -> Result<Vault> {
        Ok(Vault::open(&self.vault_path())?)
    }

    pub fn vault_public(&self, now: i64) -> Result<Json> {
        let vault = self.vault_open()?;
        let rows = vault.entries().map(|entry| {
            let mut row = entry.public();
            let (code, remain, expires_at) = match totp_code(&entry.secret, now as f64) {
                Ok(code) => {
                    let remain = totp_remaining(now as f64);
                    (code, remain, now.saturating_add(remain))
                }
                Err(_) => (String::new(), 0, 0),
            };
            row.set("code", code.into());
            row.set("remain", remain.into());
            row.set("code_expires_at", expires_at.into());
            row
        });
        Ok(Json::Array(rows.collect()))
    }

    pub fn vault_secret(&self, email: &str, field: &str) -> Result<String> {
        let field = if field.is_empty() { "password" } else { field };
        let vault = self.vault_open()?;
        let entry = vault
            .get(email)
            .ok_or_else(|| VaultError::new("没有这个账号的记录"))?;
        let value = match field {
            "password" => entry.password.clone(),
            "secret" => entry.secret.clone(),
            "exchange_code" => entry.exchange_code.clone(),
            "exchange_url" => entry.exchange_url.clone(),
            "recovery_codes" => entry.recovery_codes.clone(),
            _ => return Err(VaultError::new("没有这一项资料")),
        };
        if value.is_empty() {
            return Err(VaultError::new("没有保存这一项"));
        }
        Ok(value)
    }

    pub fn vault_save(&self, payload: &Json) -> Json {
        let email = payload.str_at("email").unwrap_or("");
        let material = payload.str_at("material").unwrap_or("");
        let exchange_url = payload.str_at("exchange_url").unwrap_or("");
        let mut fields = match material_fields(material, exchange_url) {
            Ok(fields) => fields,
            Err(error) => return vault_error_json(&error),
        };
        if let Some(password) = payload.str_at("password").filter(|value| !value.is_empty()) {
            fields.password = Some(password.to_owned());
        }
        if let Some(codes) = payload
            .str_at("recovery_codes")
            .filter(|value| !value.is_empty())
        {
            fields.recovery_codes = Some(codes.to_owned());
        }
        let create_only = payload.bool_at("create_only") == Some(true);
        if create_only {
            if fields.password.as_deref().is_none_or(str::is_empty) {
                return vault_error_json(&VaultError::new("请输入密码"));
            }
            if !material.is_empty() && fields.secret.is_none() {
                return vault_error_json(&VaultError::new("请填写验证器密钥，或将此项留空"));
            }
            if self
                .read_accounts()
                .unwrap_or_default()
                .iter()
                .any(|saved| saved.eq_ignore_ascii_case(email.trim()))
            {
                return vault_error_json(&VaultError::new("这个账号已在列表中"));
            }
            if self
                .vault_open()
                .ok()
                .and_then(|vault| vault.get(email).cloned())
                .is_some()
            {
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("existing", Json::Bool(true)),
                    ("error", Json::from("这个邮箱已有登录资料")),
                ]);
            }
        }
        let mut vault = match self.vault_open() {
            Ok(vault) => vault,
            Err(error) => return vault_error_json(&error),
        };
        let input = PutInput {
            password: fields.password,
            secret: fields.secret,
            label: payload.str_at("label").map(str::to_owned),
            exchange_code: fields.exchange_code,
            exchange_url: fields.exchange_url,
            recovery_codes: fields.recovery_codes,
            secret_source: payload.str_at("secret_source").map(str::to_owned),
            migrated_at: payload.number_at("migrated_at"),
            create_only,
        };
        match vault.put(Some(email), input) {
            Ok(_) => Json::object([("ok", Json::Bool(true))]),
            Err(error) => vault_error_json(&VaultError::from(error)),
        }
    }

    pub fn vault_forget(&self, email: &str) -> Result<bool> {
        let mut vault = self.vault_open()?;
        Ok(vault.forget(email)?)
    }

    pub fn vault_import(&self, text: &str) -> Json {
        let mut records = Vec::new();
        let mut errors = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match parse_line(line) {
                Ok(record) => records.push(record),
                Err(_) => errors.push(Json::Int(number as i64 + 1)),
            }
        }
        if records.is_empty() {
            return Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from("没有可导入的账号，请检查填写格式")),
                ("lines", Json::Array(errors)),
            ]);
        }
        let original = fs::read(self.vault_path()).ok();
        let mut vault = match self.vault_open() {
            Ok(vault) => vault,
            Err(error) => return vault_error_json(&error),
        };
        for record in &records {
            let input = PutInput {
                password: Some(record.password.clone()),
                secret: record.secret.clone(),
                label: None,
                exchange_code: record.exchange_code.clone(),
                exchange_url: record.exchange_url.clone(),
                recovery_codes: None,
                secret_source: None,
                migrated_at: None,
                create_only: false,
            };
            if let Err(_error) = vault.put(Some(&record.email), input) {
                let _ = restore_vault_bytes(self, original.as_deref());
                return Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("账号库保存失败，请重试")),
                ]);
            }
        }
        Json::object([
            ("ok", Json::Bool(true)),
            ("added", Json::Int(records.len() as i64)),
            ("skipped", Json::Int(errors.len() as i64)),
            ("lines", Json::Array(errors)),
        ])
    }

    pub fn vault_fill(&self, text: &str, replace: bool, commit: bool) -> Json {
        let accounts = match self.read_accounts() {
            Ok(accounts) => accounts,
            Err(error) => return vault_error_json(&error),
        };
        let vault = match self.vault_open() {
            Ok(vault) => vault,
            Err(error) => return vault_error_json(&error),
        };
        let mut records = Vec::new();
        let mut errors = Vec::new();
        let mut seen = BTreeSet::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match parse_line(line) {
                Ok(record) => {
                    let folded = record.email.to_lowercase();
                    if !seen.insert(folded) {
                        errors.push(Json::object([
                            ("line", Json::Int(number as i64 + 1)),
                            ("email", Json::from(&record.email)),
                            ("problem", Json::from("同一邮箱重复，保留第一行")),
                        ]));
                        continue;
                    }
                    records.push((number + 1, record));
                }
                Err(error) => errors.push(Json::object([
                    ("line", Json::Int(number as i64 + 1)),
                    ("problem", Json::from(error.0)),
                ])),
            }
        }
        let roster: std::collections::BTreeMap<String, String> = accounts
            .iter()
            .map(|email| (email.to_lowercase(), email.clone()))
            .collect();
        let mut rows = Vec::new();
        let mut writes: Vec<(String, String, String)> = Vec::new();
        for (line, record) in &records {
            let Some(saved) = roster.get(&record.email.to_lowercase()).cloned() else {
                rows.push(Json::object([
                    ("line", Json::Int(*line as i64)),
                    ("email", Json::from(&record.email)),
                    ("account", Json::Bool(false)),
                    ("fills", Json::Array(Vec::new())),
                    ("kept", Json::Array(Vec::new())),
                    ("problem", Json::from("没有这个账号")),
                    ("has_password", Json::Bool(false)),
                    ("has_secret", Json::Bool(false)),
                ]));
                continue;
            };
            let entry = vault.get(&saved);
            let has_password = entry.is_some_and(|item| !item.password.is_empty());
            let has_secret = entry.is_some_and(|item| !item.secret.is_empty());
            let mut fills = Vec::new();
            let mut kept = Vec::new();
            if !record.password.is_empty() {
                if has_password && !replace {
                    kept.push(Json::from("password"));
                } else {
                    fills.push(Json::from("password"));
                }
            }
            if let Some(secret) = record.secret.as_deref().filter(|value| !value.is_empty()) {
                if has_secret && !replace {
                    kept.push(Json::from("secret"));
                } else {
                    fills.push(Json::from("secret"));
                }
                let _ = secret;
            }
            let mut problem = Json::from("");
            let redemption = record.exchange_code.is_some() || record.exchange_url.is_some();
            if redemption && record.secret.as_deref().is_none_or(str::is_empty) && !has_secret {
                problem = Json::from("第 3 项不是 2FA 密钥");
            }
            if !fills.is_empty() {
                writes.push((
                    saved.clone(),
                    if fills.iter().any(|item| item.as_str() == Some("password")) {
                        record.password.clone()
                    } else {
                        String::new()
                    },
                    record.secret.clone().unwrap_or_default(),
                ));
            }
            rows.push(Json::object([
                ("line", Json::Int(*line as i64)),
                ("email", Json::from(&saved)),
                ("account", Json::Bool(true)),
                ("fills", Json::Array(fills)),
                ("kept", Json::Array(kept)),
                ("problem", problem),
                ("has_password", Json::Bool(has_password)),
                ("has_secret", Json::Bool(has_secret)),
            ]));
        }
        let matched = rows
            .iter()
            .filter(|row| row.bool_at("account") == Some(true))
            .count();
        let filling = writes.len();
        let password_count = writes
            .iter()
            .filter(|(_, password, _)| !password.is_empty())
            .count();
        let secret_count = writes
            .iter()
            .filter(|(_, _, secret)| !secret.is_empty())
            .count();
        if commit {
            if writes.is_empty() {
                return vault_error_json(&VaultError::new("没有可以补全的资料"));
            }
            let original = fs::read(self.vault_path()).ok();
            let mut vault = match self.vault_open() {
                Ok(vault) => vault,
                Err(error) => return vault_error_json(&error),
            };
            for (email, password, secret) in &writes {
                let input = PutInput {
                    password: (!password.is_empty()).then(|| password.clone()),
                    secret: (!secret.is_empty()).then(|| secret.clone()),
                    ..PutInput::default()
                };
                if vault.put(Some(email), input).is_err() {
                    let _ = restore_vault_bytes(self, original.as_deref());
                    return vault_error_json(&VaultError::new("账号库保存失败，请重试"));
                }
            }
        }
        Json::object([
            ("ok", Json::Bool(true)),
            ("rows", Json::Array(rows)),
            ("errors", Json::Array(errors)),
            ("replace", Json::Bool(replace)),
            (
                "written",
                Json::Int(if commit { writes.len() as i64 } else { 0 }),
            ),
            ("matched", Json::Int(matched as i64)),
            ("unmatched", Json::Int((records.len() - matched) as i64)),
            ("filling", Json::Int(filling as i64)),
            ("complete", Json::Int((matched - filling) as i64)),
            ("password", Json::Int(password_count as i64)),
            ("secret", Json::Int(secret_count as i64)),
        ])
    }
}

fn restore_vault_bytes(store: &Store, original: Option<&[u8]>) -> Result<()> {
    let path = store.vault_path();
    match original {
        Some(bytes) => store.write_raw_private(&path, bytes),
        None => store.remove_if_exists(&path),
    }
}

fn vault_error_json(error: &VaultError) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("error", Json::from(error.0.clone())),
    ])
}

fn tree(path: &Path) -> Result<Vec<PathBuf>> {
    let path = atomic::assert_safe_path(path)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut found = vec![path.clone()];
    if metadata.is_dir() {
        let mut children = Vec::new();
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            children.push(entry.path());
        }
        children.sort();
        for child in children {
            found.extend(tree(&child)?);
        }
    }
    Ok(found)
}

// ---- vault line parsing ------------------------------------------------

#[derive(Debug, Clone)]
pub struct VaultRecord {
    pub email: String,
    pub password: String,
    pub secret: Option<String>,
    pub exchange_code: Option<String>,
    pub exchange_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MaterialFields {
    pub password: Option<String>,
    pub secret: Option<String>,
    pub exchange_code: Option<String>,
    pub exchange_url: Option<String>,
    pub recovery_codes: Option<String>,
}

pub fn clean_vault_email(value: &str) -> Result<String> {
    let email = value.trim();
    if email.is_empty()
        || email.len() > 254
        || !email.contains('@')
        || email.chars().any(char::is_whitespace)
    {
        return Err(VaultError::new("邮箱格式不正确"));
    }
    Ok(email.to_owned())
}

fn clean_vault_url(value: &str) -> Result<String> {
    let text = value.trim();
    if text.chars().count() > 4096 {
        return Err(VaultError::new("账号资料格式不正确"));
    }
    if text.is_empty() {
        return Ok(String::new());
    }
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .or_else(|| text.strip_prefix("HTTPS://"))
        .or_else(|| text.strip_prefix("HTTP://"))
        .ok_or_else(|| VaultError::new("兑换链接格式不正确"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(VaultError::new("兑换链接格式不正确"));
    }
    Ok(text.to_owned())
}

pub fn material_fields(material: &str, exchange_url: &str) -> Result<MaterialFields> {
    if material.chars().count() > 4096 {
        return Err(VaultError::new("账号资料格式不正确"));
    }
    let text = material.trim();
    let mut link = clean_vault_url(exchange_url)?;
    let mut fields = MaterialFields::default();
    let lower = text.to_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        link = clean_vault_url(text)?;
        fields.secret = vault::normalize_secret(text).ok();
    } else if lower.starts_with("otpauth://")
        || (!text.is_empty() && vault::looks_like_secret(text))
    {
        fields.secret = Some(vault::normalize_secret(text)?);
    } else if !text.is_empty() {
        fields.exchange_code = Some(text.to_owned());
    }
    if !link.is_empty() {
        fields.exchange_url = Some(link);
    }
    Ok(fields)
}

fn delivery_label(text: &str) -> Option<(usize, usize)> {
    let end = text.find(|ch: char| matches!(ch, ':' | '：') || ch.is_whitespace())?;
    let label = text[..end].to_ascii_lowercase();
    let tail = text[end..].trim_start_matches([' ', '\t']);
    let (field, tail) = match label.as_str() {
        "邮箱" | "账号" | "email" => (0, tail),
        "g密码" | "密码" | "password" | "pwd" => (1, tail),
        "g" => (
            1,
            tail.strip_prefix("密码")?.trim_start_matches([' ', '\t']),
        ),
        "2fa" => (
            2,
            tail.strip_prefix("密钥")
                .unwrap_or(tail)
                .trim_start_matches([' ', '\t']),
        ),
        "2fa密钥" | "密钥" | "totp" | "secret" => (2, tail),
        _ => return None,
    };
    let value = tail.strip_prefix([':', '：'])?;
    Some((field, text.len() - value.len()))
}

fn labeled_delivery(line: &str) -> Result<Option<Vec<&str>>> {
    let Some(mut current) = delivery_label(line) else {
        return Ok(None);
    };
    let mut fields = [None; 3];
    let mut boundary = false;
    for (index, ch) in line.char_indices() {
        if boundary && !ch.is_whitespace() && index >= current.1 {
            if let Some((field, offset)) = delivery_label(&line[index..]) {
                store_delivery_field(&mut fields[current.0], &line[current.1..index])?;
                current = (field, index + offset);
            }
        }
        boundary = ch.is_whitespace();
    }
    store_delivery_field(&mut fields[current.0], &line[current.1..])?;
    let [email, password, material] = fields.map(Option::unwrap_or_default);
    if password.is_empty() {
        return Err(VaultError::new("缺少密码"));
    }
    Ok(Some(vec![email, password, material]))
}

fn store_delivery_field<'a>(slot: &mut Option<&'a str>, value: &'a str) -> Result<()> {
    let value = value.trim();
    if slot.is_some() || value.contains(['\r', '\n']) {
        return Err(VaultError::new("资料格式无法识别"));
    }
    *slot = Some(value);
    Ok(())
}

fn delimited_delivery(line: &str) -> Result<Vec<&str>> {
    let bytes = line.as_bytes();
    let mut separator: Option<(usize, usize)> = None;
    let mut index = 0;
    while index < bytes.len() {
        let candidate = match bytes[index] {
            b'|' => Some((index, 1)),
            b'\t' => {
                let mut end = index + 1;
                while end < bytes.len() && bytes[end] == b'\t' {
                    end += 1;
                }
                Some((index, end - index))
            }
            b'-' => {
                let mut end = index;
                while end < bytes.len() && bytes[end] == b'-' {
                    end += 1;
                }
                if end - index >= 4 {
                    Some((index, end - index))
                } else {
                    index = end;
                    continue;
                }
            }
            _ => None,
        };
        if let Some(candidate) = candidate {
            separator = Some(candidate);
            break;
        }
        index += 1;
    }
    let Some((start, length)) = separator else {
        return Err(VaultError::new("未识别账号资料的分隔符"));
    };
    let separator = &line[start..start + length];
    let parts: Vec<&str> = line.split(separator).map(str::trim).collect();
    if !(2..=4).contains(&parts.len()) {
        return Err(VaultError::new("请使用邮箱、密码、2FA 资料和可选兑换链接"));
    }
    Ok(parts)
}

pub fn parse_line(line: &str) -> Result<VaultRecord> {
    let line = line.trim();
    let parts = match labeled_delivery(line)? {
        Some(parts) => parts,
        None => delimited_delivery(line)?,
    };
    let email = clean_vault_email(parts[0])?;
    let password = parts[1];
    if password.chars().count() > 512 {
        return Err(VaultError::new("密码格式不正确"));
    }
    let mut secret = None;
    let mut exchange_code = None;
    let mut exchange_url = None;
    if parts.len() >= 3 {
        let fields = material_fields(parts[2], parts.get(3).copied().unwrap_or(""))?;
        secret = fields.secret;
        exchange_code = fields.exchange_code;
        exchange_url = fields.exchange_url;
    }
    Ok(VaultRecord {
        email,
        password: password.to_owned(),
        secret,
        exchange_code,
        exchange_url,
    })
}

// ---- credential parsing ------------------------------------------------

#[derive(Debug, Clone)]
pub struct TokenDocument {
    pub document: Json,
    pub email: String,
    pub workspace: String,
    pub access_token: String,
    pub account_id: String,
}

pub fn token_claims(data: &Json) -> Json {
    let Some(id_token) = data
        .get_path(&["tokens", "id_token"])
        .and_then(Json::as_str)
    else {
        return Json::Object(Vec::new());
    };
    let Some(piece) = id_token.split('.').nth(1) else {
        return Json::Object(Vec::new());
    };
    let Ok(decoded) = base64::decode_url(piece) else {
        return Json::Object(Vec::new());
    };
    match Json::parse_bytes(&decoded) {
        Ok(value @ Json::Object(_)) => value,
        _ => Json::Object(Vec::new()),
    }
}

fn decode_jwt_payload(token: &str) -> Json {
    let Some(piece) = token.split('.').nth(1) else {
        return Json::Object(Vec::new());
    };
    let Ok(decoded) = base64::decode_url(piece) else {
        return Json::Object(Vec::new());
    };
    match Json::parse_bytes(&decoded) {
        Ok(value @ Json::Object(_)) => value,
        _ => Json::Object(Vec::new()),
    }
}

fn parse_credential_document(raw: &[u8]) -> Result<TokenDocument> {
    if raw.is_empty() || raw.len() > MAX_CREDENTIAL_BYTES {
        return Err(VaultError::new("登录凭据大小异常"));
    }
    let decoded = credential::decode_credential_bytes(raw)?;
    let document =
        Json::parse_bytes(&decoded).map_err(|_| VaultError::new("Invalid credential document"))?;
    let Some(tokens) = document
        .get("tokens")
        .filter(|value| matches!(value, Json::Object(_)))
        .cloned()
    else {
        return Err(VaultError::new("登录凭据不完整"));
    };
    let claims = token_claims(&document);
    let email = claims
        .str_at("email")
        .ok_or_else(|| VaultError::new("登录凭据不完整"))?;
    accounts::safe_email(email).map_err(|_| VaultError::new("账号标识不合法"))?;
    let workspace = tokens
        .str_at("account_id")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| VaultError::new("登录凭据不完整"))?;
    let access_token = tokens
        .str_at("access_token")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| VaultError::new("登录凭据不完整"))?;
    let account_id = tokens.str_at("account_id").unwrap_or(workspace).to_owned();
    for jwt in [&claims, &decode_jwt_payload(access_token)] {
        match jwt.get("https://api.openai.com/auth") {
            None => {}
            Some(Json::Object(_)) => {
                let auth = jwt
                    .get("https://api.openai.com/auth")
                    .unwrap_or(&Json::Null);
                match auth.get("chatgpt_account_id") {
                    None => {}
                    Some(value) if value.as_str() == Some(workspace) => {}
                    Some(_) => return Err(VaultError::new("账号信息与现有快照不一致")),
                }
            }
            Some(_) => return Err(VaultError::new("账号信息与现有快照不一致")),
        }
    }
    Ok(TokenDocument {
        document,
        email: email.to_owned(),
        workspace: workspace.to_owned(),
        access_token: access_token.to_owned(),
        account_id,
    })
}

/// Strict login identity check matching `storage.strict_login_identity`.
pub fn strict_login_identity(raw: &[u8]) -> Result<(String, String)> {
    let parsed = parse_credential_document(raw)?;
    Ok((parsed.email, parsed.workspace))
}

/// Validated credential document for quota/login wiring.
pub fn credential_document(raw: &[u8]) -> Result<TokenDocument> {
    parse_credential_document(raw)
}

fn sort_json_keys(value: &Json) -> Json {
    match value {
        Json::Object(entries) => {
            let mut sorted: Vec<(String, Json)> = entries
                .iter()
                .map(|(key, child)| (key.clone(), sort_json_keys(child)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            Json::Object(sorted)
        }
        Json::Array(items) => Json::Array(items.iter().map(sort_json_keys).collect()),
        other => other.clone(),
    }
}

/// Stable credential fingerprint across DPAPI wrapping, matching
/// `quota_http.credential_fingerprint`.
pub fn credential_fingerprint(raw: &[u8]) -> Result<String> {
    let parsed = parse_credential_document(raw)?;
    let tokens = parsed
        .document
        .get("tokens")
        .cloned()
        .unwrap_or(Json::Object(Vec::new()));
    let canonical = sort_json_keys(&tokens)
        .to_compact()
        .map_err(|_| VaultError::new("登录凭据不完整"))?;
    Ok(sha256::digest_hex(canonical.as_bytes()))
}

pub fn credential_identity_key(raw: &[u8], email: &str) -> Result<String> {
    let document = credential::decode_credential_bytes(raw)?;
    let data = Json::parse_bytes(&document).unwrap_or(Json::Object(Vec::new()));
    let payload = token_claims(&data);
    let workspace = data
        .get_path(&["tokens", "account_id"])
        .and_then(Json::as_str)
        .or_else(|| data.str_at("account_id"))
        .or_else(|| {
            payload
                .get_path(&["https://api.openai.com/auth", "chatgpt_account_id"])
                .and_then(Json::as_str)
        });
    let subject = payload.str_at("sub").filter(|value| !value.is_empty());
    let stable = match (subject, workspace.filter(|value| !value.is_empty())) {
        (Some(subject), Some(workspace)) => format!("{subject}|{workspace}"),
        _ => email.to_lowercase(),
    };
    Ok(sha256::digest_hex(stable.as_bytes()))
}

// ---- backup container (PBKDF2-HMAC-SHA256 + AES-256-GCM) ---------------

fn validate_backup_password(password: &str) -> Result<()> {
    let length = password.chars().count();
    if !(8..=128).contains(&length) {
        return Err(VaultError::new("备份密码需要 8 至 128 位"));
    }
    Ok(())
}

pub fn password_key(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    validate_backup_password(password)?;
    if salt.is_empty() {
        return Err(VaultError::new("备份盐值不合法"));
    }
    let mut key = [0u8; 32];
    cng::pbkdf2_sha256(password.as_bytes(), salt, PBKDF2_ITERATIONS, &mut key)?;
    Ok(key)
}

/// Decode a backup document to compact canonical JSON bytes.
fn dump_document(document: &Json) -> Result<Vec<u8>> {
    let compact = document
        .to_compact()
        .map_err(|_| VaultError::new("备份内容无法编码"))?;
    let bytes = compact.into_bytes();
    if bytes.len() > MAX_BACKUP_SIZE - 128 {
        return Err(VaultError::new("所选备份内容过大"));
    }
    Ok(bytes)
}

pub fn seal_document_with(
    document: &Json,
    password: &str,
    salt: &[u8; 16],
    nonce: &[u8; 12],
) -> Result<Vec<u8>> {
    validate_backup_password(password)?;
    let raw = dump_document(document)?;
    let key = password_key(password, salt)?;
    let mut sealed = Vec::with_capacity(MAGIC.len() + 16 + 12 + raw.len() + 16);
    sealed.extend_from_slice(MAGIC);
    sealed.extend_from_slice(salt);
    sealed.extend_from_slice(nonce);
    cng::aes_gcm_seal(&key, nonce, MAGIC, &raw, &mut sealed)?;
    Ok(sealed)
}

pub fn seal_document(document: &Json, password: &str) -> Result<Vec<u8>> {
    validate_backup_password(password)?;
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    cng::random_bytes(&mut salt)?;
    cng::random_bytes(&mut nonce)?;
    seal_document_with(document, password, &salt, &nonce)
}

pub fn unseal_document(raw: &[u8], password: &str) -> Result<Json> {
    if raw.len() > MAX_BACKUP_SIZE || raw.len() < MAGIC.len() + 44 || !raw.starts_with(MAGIC) {
        return Err(VaultError::new("这个文件不是完整的 NX 备份，请重新选择"));
    }
    validate_backup_password(password)?;
    let offset = MAGIC.len();
    let salt = &raw[offset..offset + 16];
    let nonce: &[u8; 12] = raw[offset + 16..offset + 28]
        .try_into()
        .map_err(|_| VaultError::new("这个文件不是完整的 NX 备份，请重新选择"))?;
    let body = &raw[offset + 28..];
    let key = password_key(password, salt)?;
    let plain = cng::aes_gcm_open(&key, nonce, MAGIC, body)?;
    let document =
        Json::parse_bytes(&plain).map_err(|_| VaultError::new("备份内容不完整，请重新导出"))?;
    validate_backup_document(&document)
}

pub fn validate_backup_document(document: &Json) -> Result<Json> {
    let Some(entries) = document.as_object() else {
        return Err(VaultError::new("不支持的 NX 备份格式"));
    };
    let schema = entries
        .iter()
        .rev()
        .find(|(key, _)| key == "schema")
        .and_then(|(_, value)| value.as_i64());
    let accounts = entries
        .iter()
        .rev()
        .find(|(key, _)| key == "accounts")
        .and_then(|(_, value)| value.as_array())
        .map(<[Json]>::to_vec);
    if schema != Some(1) || accounts.is_none() {
        return Err(VaultError::new("不支持的 NX 备份格式"));
    }
    let accounts = accounts.unwrap_or_default();
    if accounts.is_empty() || accounts.len() > 500 {
        return Err(VaultError::new("备份账号数量不合法"));
    }
    let mut result = Json::object([
        ("schema", Json::Int(1)),
        ("accounts", Json::Array(Vec::new())),
    ]);
    if let Some(created) = document.get("created_at") {
        if !created.is_null() {
            let value =
                observation_time(created).ok_or_else(|| VaultError::new("备份采集时间不合法"))?;
            result.set("created_at", Json::Float(value));
        }
    }
    let mut seen = BTreeSet::new();
    let mut clean_accounts = Vec::new();
    for raw in &accounts {
        if raw.as_object().is_none() {
            return Err(VaultError::new("备份账号格式不合法"));
        }
        let email = raw
            .str_at("email")
            .ok_or_else(|| VaultError::new("账号标识不合法"))?;
        accounts::safe_email(email).map_err(|_| VaultError::new("账号标识不合法"))?;
        let folded = email.to_lowercase();
        if !seen.insert(folded) {
            return Err(VaultError::new("备份中有重复账号"));
        }
        let decoded = backup_credential(raw.get("credential"), email)?;
        let archived = match raw.get("archived") {
            None => false,
            Some(Json::Bool(value)) => *value,
            Some(_) => return Err(VaultError::new("备份归档状态不合法")),
        };
        if archived && decoded.is_none() {
            return Err(VaultError::new("归档账号缺少登录资料，请重新导出"));
        }
        let mut item = Json::object([("email", Json::from(email))]);
        if let Some(credential) = raw.get("credential") {
            item.set("credential", credential.clone());
        }
        if raw.contains_key("archived") {
            item.set("archived", Json::Bool(archived));
        }
        let supplied_key = match raw.get("identity_key") {
            None | Some(Json::Null) => None,
            Some(Json::Str(value))
                if value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                Some(value.clone())
            }
            Some(_) => return Err(VaultError::new("备份账号身份不合法")),
        };
        let mut key = supplied_key;
        if let Some(decoded) = decoded.as_deref() {
            let actual = credential_identity_key(decoded, email)?;
            if let Some(key) = key.as_deref() {
                if key != actual {
                    return Err(VaultError::new("备份账号与登录身份不匹配"));
                }
            }
            key = Some(actual);
        }
        if let Some(key) = key {
            item.set("identity_key", Json::from(key));
        }
        for field in ["meta", "quota", "usage", "subscription"] {
            if let Some(value) = raw.get(field) {
                if !value.is_null() && !matches!(value, Json::Object(_)) {
                    return Err(VaultError::new("备份资料格式不合法"));
                }
                if !value.is_null() {
                    item.set(field, value.clone());
                }
            }
        }
        clean_accounts.push(item);
    }
    result.set("accounts", Json::Array(clean_accounts));
    if let Some(settings_value) = document.get("settings") {
        if !matches!(settings_value, Json::Object(_)) {
            return Err(VaultError::new("备份设置不合法"));
        }
        let mut portable = Vec::new();
        for (key, value) in settings_value.as_object().unwrap_or(&[]) {
            if !PORTABLE_SETTINGS.contains(&key.as_str()) {
                return Err(VaultError::new("备份设置不合法"));
            }
            if ACCOUNT_SETTINGS.contains(&key.as_str()) {
                let items = value
                    .as_array()
                    .ok_or_else(|| VaultError::new("备份接力账号设置不合法"))?;
                if items.len() > 100 {
                    return Err(VaultError::new("备份接力账号设置不合法"));
                }
                for item in items {
                    let Some(email) = item.as_str() else {
                        return Err(VaultError::new("备份接力账号设置不合法"));
                    };
                    accounts::safe_email(email)
                        .map_err(|_| VaultError::new("备份接力账号设置不合法"))?;
                }
            } else if !settings::valid_setting(key, value) {
                return Err(VaultError::new("备份设置不合法"));
            }
            portable.push((key.clone(), value.clone()));
        }
        result.set("settings", Json::Object(portable));
    }
    Ok(result)
}

fn observation_time(value: &Json) -> Option<f64> {
    let number = match value {
        Json::Int(value) => *value as f64,
        Json::Float(value) if value.is_finite() => *value,
        _ => return None,
    };
    if !(0.0..253_402_300_800.0).contains(&number) {
        return None;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0);
    if number > now + 300.0 {
        return None;
    }
    Some(number)
}

fn backup_credential(value: Option<&Json>, email: &str) -> Result<Option<Vec<u8>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(VaultError::new("备份账号资料不合法"));
    };
    if text.len() > 3 * 1024 * 1024 {
        return Err(VaultError::new("备份账号资料不合法"));
    }
    let decoded = base64::decode(text).map_err(|_| VaultError::new("备份账号与登录资料不匹配"))?;
    if decoded.len() > MAX_CREDENTIAL_BYTES {
        return Err(VaultError::new("备份账号资料不合法"));
    }
    let document =
        Json::parse_bytes(&decoded).map_err(|_| VaultError::new("备份账号与登录资料不匹配"))?;
    let tokens = document
        .get("tokens")
        .filter(|value| matches!(value, Json::Object(_)))
        .ok_or_else(|| VaultError::new("备份账号与登录资料不匹配"))?;
    let id_token = tokens.str_at("id_token").unwrap_or("");
    let piece = id_token
        .split('.')
        .nth(1)
        .ok_or_else(|| VaultError::new("备份账号与登录资料不匹配"))?;
    let claims_bytes =
        base64::decode_url(piece).map_err(|_| VaultError::new("备份账号与登录资料不匹配"))?;
    let claims = Json::parse_bytes(&claims_bytes)
        .map_err(|_| VaultError::new("备份账号与登录资料不匹配"))?;
    let claim_email = claims
        .str_at("email")
        .ok_or_else(|| VaultError::new("备份账号与登录资料不匹配"))?;
    if !claim_email.eq_ignore_ascii_case(email) {
        return Err(VaultError::new("备份账号与登录资料不匹配"));
    }
    Ok(Some(decoded))
}

// ---- backup session / import ------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct BackupSession {
    encrypted: Option<Vec<u8>>,
    document: Option<Json>,
    name: String,
}

impl BackupSession {
    pub fn clear(&mut self) {
        self.encrypted = None;
        self.document = None;
        self.name.clear();
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn has_selection(&self) -> bool {
        self.encrypted.is_some()
    }

    pub fn unlocked(&self) -> bool {
        self.document.is_some()
    }

    pub fn select_bytes(&mut self, raw: Vec<u8>, name: &str) -> Result<()> {
        self.document = None;
        self.encrypted = None;
        if raw.len() > MAX_BACKUP_SIZE {
            return Err(VaultError::new("备份文件过大"));
        }
        if !raw.starts_with(MAGIC) {
            return Err(VaultError::new("这个文件不是 NX 备份，请重新选择"));
        }
        self.encrypted = Some(raw);
        self.name = name.to_owned();
        Ok(())
    }

    pub fn select_path(&mut self, path: &Path) -> Result<()> {
        let safe = atomic::assert_safe_path(path)?;
        let info = fs::metadata(&safe)?;
        if info.len() as usize > MAX_BACKUP_SIZE {
            return Err(VaultError::new("备份文件过大"));
        }
        let raw = fs::read(&safe)?;
        let name = safe
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("backup.nxbackup")
            .to_owned();
        self.select_bytes(raw, &name)
    }

    pub fn info(&self, store: &Store) -> Json {
        let mut archived = Vec::new();
        let meta = settings::read_state(&store.state_path())
            .ok()
            .and_then(|state| state.get("account_meta").cloned())
            .unwrap_or(Json::Object(Vec::new()));
        if let Ok(entries) = fs::read_dir(store.removed_dir()) {
            let mut rows: Vec<(String, String)> = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) != Some("json") {
                    continue;
                }
                if let Some((Some(email), _)) = credential::identity(&path) {
                    let alias = meta
                        .get(&email)
                        .and_then(|item| item.str_at("alias"))
                        .unwrap_or("")
                        .to_owned();
                    rows.push((email, alias));
                }
            }
            rows.sort();
            rows.dedup_by(|left, right| left.0.eq_ignore_ascii_case(&right.0));
            for (email, alias) in rows {
                archived.push(Json::object([
                    ("email", Json::from(email)),
                    ("alias", Json::from(alias)),
                    ("archived", Json::Bool(true)),
                ]));
            }
        }
        Json::object([
            ("ok", Json::Bool(true)),
            ("archived_count", Json::Int(archived.len() as i64)),
            ("archived_accounts", Json::Array(archived)),
        ])
    }

    pub fn unlock(&mut self, store: &Store, password: &str) -> Json {
        let Some(encrypted) = self.encrypted.clone() else {
            return vault_error_json(&VaultError::new("请先选择备份文件"));
        };
        let document = match unseal_document(&encrypted, password) {
            Ok(document) => document,
            Err(error) => return vault_error_json(&error),
        };
        let active: BTreeSet<String> = store
            .read_accounts()
            .unwrap_or_default()
            .into_iter()
            .map(|email| email.to_lowercase())
            .collect();
        let mut archived = BTreeSet::new();
        if let Ok(entries) = fs::read_dir(store.removed_dir()) {
            for entry in entries.flatten() {
                if let Some((Some(email), _)) = credential::identity(&entry.path()) {
                    archived.insert(email.to_lowercase());
                }
            }
        }
        let mut rows = Vec::new();
        let mut usage = false;
        for row in document
            .get("accounts")
            .and_then(Json::as_array)
            .unwrap_or(&[])
        {
            let email = row.str_at("email").unwrap_or("");
            let folded = email.to_lowercase();
            let alias = row
                .get_path(&["meta", "alias"])
                .and_then(Json::as_str)
                .unwrap_or("");
            if row.get("quota").is_some_and(|value| !value.is_null())
                || row.get("usage").is_some_and(|value| !value.is_null())
            {
                usage = true;
            }
            rows.push(Json::object([
                ("email", Json::from(email)),
                ("alias", Json::from(alias)),
                (
                    "archived",
                    Json::Bool(row.bool_at("archived").unwrap_or(false)),
                ),
                (
                    "duplicate",
                    Json::Bool(active.contains(&folded) || archived.contains(&folded)),
                ),
                (
                    "needsLogin",
                    Json::Bool(row.get("credential").is_none_or(Json::is_null)),
                ),
            ]));
        }
        let preferences = document
            .get("settings")
            .is_some_and(|value| !value.is_null());
        self.document = Some(document);
        Json::object([
            ("ok", Json::Bool(true)),
            ("accounts", Json::Array(rows)),
            ("usage", Json::Bool(usage)),
            ("preferences", Json::Bool(preferences)),
        ])
    }

    pub fn import_selected(&mut self, store: &Store, options: &Json) -> Json {
        let Some(document) = self.document.clone() else {
            return vault_error_json(&VaultError::new("请先解锁备份"));
        };
        let merge = match options.str_at("merge") {
            Some("merge") => "merge",
            Some("skip") => "skip",
            _ => return vault_error_json(&VaultError::new("导入选项不合法")),
        };
        let Some(selected) = options.get("accounts").and_then(Json::as_array) else {
            return vault_error_json(&VaultError::new("请选择备份中的账号"));
        };
        if selected.is_empty() || selected.iter().any(|item| item.as_str().is_none()) {
            return vault_error_json(&VaultError::new("请选择备份中的账号"));
        }
        let document_accounts = document
            .get("accounts")
            .and_then(Json::as_array)
            .unwrap_or(&[])
            .to_vec();
        let known: BTreeSet<&str> = document_accounts
            .iter()
            .filter_map(|row| row.str_at("email"))
            .collect();
        let selected_emails: BTreeSet<&str> = selected.iter().filter_map(Json::as_str).collect();
        if selected_emails.is_empty() || !selected_emails.is_subset(&known) {
            return vault_error_json(&VaultError::new("请选择备份中的账号"));
        }
        for key in ["usage", "preferences"] {
            if options
                .get(key)
                .is_some_and(|value| !matches!(value, Json::Bool(_)))
            {
                return vault_error_json(&VaultError::new("导入选项不合法"));
            }
        }
        let mut emails = match store.read_accounts() {
            Ok(emails) => emails,
            Err(error) => return vault_error_json(&error),
        };
        let mut active: std::collections::BTreeMap<String, String> = emails
            .iter()
            .map(|email| (email.to_lowercase(), email.clone()))
            .collect();
        let mut archived: std::collections::BTreeMap<String, (String, String)> =
            std::collections::BTreeMap::new();
        if let Ok(entries) = fs::read_dir(store.removed_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some((Some(email), _)) = credential::identity(&path) {
                    if !active.contains_key(&email.to_lowercase()) {
                        if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                            archived
                                .entry(email.to_lowercase())
                                .or_insert((email, name.to_owned()));
                        }
                    }
                }
            }
        }
        let mut state = match settings::read_state(&store.state_path()) {
            Ok(state) => state,
            Err(error) => return vault_error_json(&VaultError::from(error)),
        };
        let mut writes: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let mut added = 0i64;
        let mut merged = 0i64;
        let mut needs_login = 0i64;
        let mut usage_count = 0i64;
        let mut imported_active = BTreeSet::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0);
        for row in &document_accounts {
            let Some(email) = row.str_at("email") else {
                continue;
            };
            if !selected_emails.contains(email) {
                continue;
            }
            let folded = email.to_lowercase();
            let duplicate = active.contains_key(&folded) || archived.contains_key(&folded);
            if duplicate && merge == "skip" {
                continue;
            }
            let final_email = active
                .get(&folded)
                .cloned()
                .or_else(|| archived.get(&folded).map(|(saved, _)| saved.clone()))
                .unwrap_or_else(|| email.to_owned());
            if duplicate {
                merged += 1;
            } else {
                added += 1;
            }
            let target = if let Some((_, key)) = archived.get(&folded) {
                store.removed_dir().join(key)
            } else if row.bool_at("archived") == Some(true) && !active.contains_key(&folded) {
                store.removed_dir().join(format!(
                    "{final_email}.{now}.{}.json",
                    &nx_vault::random_hex(4)[..8]
                ))
            } else {
                match store.snapshot_path(&final_email) {
                    Ok(path) => {
                        if !active.contains_key(&folded) {
                            emails.push(final_email.clone());
                            active.insert(folded.clone(), final_email.clone());
                        }
                        path
                    }
                    Err(error) => return vault_error_json(&error),
                }
            };
            if active.contains_key(&folded) {
                imported_active.insert(folded.clone());
            }
            let decoded = match backup_credential(row.get("credential"), email) {
                Ok(value) => value,
                Err(error) => return vault_error_json(&error),
            };
            let actual_key = credential::account_identity_key(&target, &final_email);
            let bound = !target.exists()
                || row.get("identity_key").and_then(Json::as_str) == Some(actual_key.as_str());
            if let Some(decoded) = decoded {
                if !target.exists() {
                    match Store::encrypt_credential(&decoded) {
                        Ok(envelope) => writes.push((target.clone(), envelope)),
                        Err(error) => return vault_error_json(&error),
                    }
                }
            } else if !target.exists() {
                needs_login += 1;
            }
            let old_meta = state
                .get("account_meta")
                .and_then(|meta| meta.get(&final_email))
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            let incoming_meta = row.get("meta").cloned().unwrap_or(Json::Object(Vec::new()));
            let mut merged_meta = Json::Object(Vec::new());
            for key in ["alias", "subscription_date"] {
                let old = old_meta.get(key).cloned().unwrap_or(Json::Null);
                let incoming = incoming_meta.get(key).cloned().unwrap_or(Json::Null);
                let chosen = if old.truthy() { old } else { incoming };
                if !chosen.is_null() && chosen.as_str() != Some("") {
                    merged_meta.set(key, chosen);
                }
            }
            let created = nx_vault::account_date::created_at(&old_meta)
                .or_else(|| nx_vault::account_date::created_at(&incoming_meta))
                .or_else(|| store.snapshot_created_at(&final_email))
                .unwrap_or(now as f64);
            merged_meta.set("created_at", Json::Float(created));
            let mut all_meta = state
                .get("account_meta")
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            all_meta.set(&final_email, merged_meta);
            state.set("account_meta", all_meta);
            if bound && options.bool_at("usage") == Some(true) {
                if let Some(quota) = row
                    .get("quota")
                    .filter(|value| matches!(value, Json::Object(_)))
                {
                    let cache = state.get_mut("cache");
                    if let Some(cache) = cache {
                        if !matches!(cache.get("accounts"), Some(Json::Array(_))) {
                            cache.set("accounts", Json::Array(Vec::new()));
                        }
                        if let Some(Json::Array(rows)) = cache.get_mut("accounts") {
                            let mut replaced = false;
                            let mut quota = quota.clone();
                            quota.set("email", Json::from(&final_email));
                            for existing in rows.iter_mut() {
                                if existing
                                    .str_at("email")
                                    .is_some_and(|value| value.eq_ignore_ascii_case(&final_email))
                                {
                                    *existing = quota.clone();
                                    replaced = true;
                                    break;
                                }
                            }
                            if !replaced {
                                rows.push(quota);
                            }
                        }
                    }
                    usage_count += 1;
                }
                if let Some(usage) = row
                    .get("usage")
                    .filter(|value| matches!(value, Json::Object(_)))
                {
                    if let Some(map) = state.get_mut("usage") {
                        map.set(&final_email, usage.clone());
                    }
                    usage_count += 1;
                }
            }
            if bound && options.bool_at("usage") == Some(true) {
                if let Some(subscription) = row
                    .get("subscription")
                    .filter(|value| matches!(value, Json::Object(_)))
                {
                    if let Some(map) = state.get_mut("subscriptions") {
                        map.set(&final_email, subscription.clone());
                    }
                }
            }
        }
        if added == 0 && merged == 0 {
            return vault_error_json(&VaultError::new("没有需要导入的账号"));
        }
        let applied_settings = options.bool_at("preferences") == Some(true)
            && document
                .get("settings")
                .is_some_and(|value| matches!(value, Json::Object(_)));
        if applied_settings {
            let portable = document
                .get("settings")
                .cloned()
                .unwrap_or(Json::Object(Vec::new()));
            let mut merged_settings = state
                .get("settings")
                .cloned()
                .unwrap_or_else(settings::default_settings);
            for (key, value) in portable.as_object().unwrap_or(&[]) {
                if ACCOUNT_SETTINGS.contains(&key.as_str()) {
                    let kept: Vec<Json> = merged_settings
                        .get(key)
                        .and_then(Json::as_array)
                        .unwrap_or(&[])
                        .iter()
                        .filter(|item| {
                            item.as_str().is_none_or(|email| {
                                !imported_active.contains(&email.to_lowercase())
                            })
                        })
                        .cloned()
                        .collect();
                    let mut combined = kept;
                    if let Some(items) = value.as_array() {
                        for email in items.iter().filter_map(Json::as_str) {
                            if imported_active.contains(&email.to_lowercase()) {
                                combined.push(Json::from(email));
                            }
                        }
                    }
                    if combined.len() > 100 {
                        return vault_error_json(&VaultError::new(
                            "合并后的接力或预热名单超过 100 个账号",
                        ));
                    }
                    merged_settings.set(key, Json::Array(combined));
                } else {
                    merged_settings.set(key, value.clone());
                }
            }
            state.set("settings", merged_settings);
        }
        let revision = state
            .int_at("usage_revision")
            .unwrap_or(0)
            .saturating_add(1);
        state.set("usage_revision", Json::Int(revision));
        let order_bytes = match accounts::order_bytes(store.order_path(), &emails) {
            Ok(bytes) => bytes,
            Err(error) => return vault_error_json(&VaultError::from(error)),
        };
        let state_bytes = match state.to_bytes() {
            Ok(bytes) => bytes,
            Err(_) => return vault_error_json(&VaultError::new("状态文件无法编码")),
        };
        writes.push((store.order_path().to_path_buf(), order_bytes));
        writes.push((store.state_path(), state_bytes));
        if let Err(error) = commit_transaction(store, &writes) {
            return vault_error_json(&error);
        }
        self.clear();
        Json::object([
            ("ok", Json::Bool(true)),
            ("added", Json::Int(added)),
            ("merged", Json::Int(merged)),
            ("needs_login", Json::Int(needs_login)),
            ("usage_count", Json::Int(usage_count)),
            ("preferences_applied", Json::Bool(applied_settings)),
        ])
    }

    pub fn export(
        &self,
        store: &Store,
        options: &Json,
        password: &str,
        destination: &Path,
    ) -> Result<Json> {
        if !matches!(options, Json::Object(_)) {
            return Err(VaultError::new("导出选项不合法"));
        }
        for key in ["usage", "preferences"] {
            if options
                .get(key)
                .is_some_and(|value| !matches!(value, Json::Bool(_)))
            {
                return Err(VaultError::new("导出选项不合法"));
            }
        }
        let archived_option = options
            .get("archived")
            .cloned()
            .unwrap_or(Json::Bool(false));
        if !matches!(archived_option, Json::Bool(_))
            && archived_option
                .as_array()
                .is_none_or(|items| items.iter().any(|item| item.as_str().is_none()))
        {
            return Err(VaultError::new("导出选项不合法"));
        }
        let emails = store.read_accounts()?;
        let selected = options
            .get("accounts")
            .and_then(Json::as_array)
            .ok_or_else(|| VaultError::new("所选账号已变化，请重新选择"))?;
        let selected_set: BTreeSet<&str> = selected.iter().filter_map(Json::as_str).collect();
        if selected_set.is_empty()
            || selected_set
                .iter()
                .any(|email| !emails.iter().any(|saved| saved == email))
        {
            return Err(VaultError::new("所选账号已变化，请重新选择"));
        }
        let state = settings::read_state(&store.state_path())?;
        let current = store.current_account();
        let mut rows = Vec::new();
        for email in &emails {
            if !selected_set.contains(email.as_str()) {
                continue;
            }
            let source =
                if current.as_deref() == Some(email.as_str()) && store.auth_path().is_file() {
                    store.auth_path().to_path_buf()
                } else {
                    store.snapshot_path(email)?
                };
            let raw = if source.is_file() {
                Some(credential::read_credential_bytes(&source)?)
            } else {
                None
            };
            let credential_text = raw.as_ref().map(|bytes| base64::encode(bytes));
            let mut item = Json::object([
                ("email", Json::from(email)),
                ("archived", Json::Bool(false)),
                ("credential", Json::from(credential_text)),
                (
                    "meta",
                    state
                        .get("account_meta")
                        .and_then(|meta| meta.get(email))
                        .cloned()
                        .unwrap_or(Json::Object(Vec::new())),
                ),
                (
                    "identity_key",
                    Json::from(credential::account_identity_key(&source, email)),
                ),
            ]);
            if let Some(subscription) = state
                .get("subscriptions")
                .and_then(|subscriptions| subscriptions.get(email))
            {
                item.set("subscription", subscription.clone());
            }
            if options.bool_at("usage") == Some(true) {
                if let Some(quota) = state
                    .get("cache")
                    .and_then(|cache| cache.get("accounts"))
                    .and_then(Json::as_array)
                    .and_then(|rows| {
                        rows.iter()
                            .find(|row| row.str_at("email") == Some(email.as_str()))
                    })
                {
                    item.set("quota", quota.clone());
                }
                if let Some(usage) = state.get("usage").and_then(|usage| usage.get(email)) {
                    item.set("usage", usage.clone());
                }
            }
            rows.push(item);
        }
        let mut document = Json::object([
            ("schema", Json::Int(1)),
            (
                "created_at",
                Json::Int(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|value| value.as_secs() as i64)
                        .unwrap_or(0),
                ),
            ),
            ("accounts", Json::Array(rows)),
        ]);
        if options.bool_at("preferences") == Some(true) {
            let saved = state
                .get("settings")
                .cloned()
                .unwrap_or_else(settings::default_settings);
            let mut portable = Json::Object(Vec::new());
            for key in PORTABLE_SETTINGS {
                if let Some(value) = saved.get(key) {
                    if ACCOUNT_SETTINGS.contains(&key) {
                        let filtered: Vec<Json> = value
                            .as_array()
                            .unwrap_or(&[])
                            .iter()
                            .filter(|item| {
                                item.as_str()
                                    .is_some_and(|email| selected_set.contains(email))
                            })
                            .cloned()
                            .collect();
                        portable.set(key, Json::Array(filtered));
                    } else {
                        portable.set(key, value.clone());
                    }
                }
            }
            document.set("settings", portable);
        }
        let validated = validate_backup_document(&document)?;
        let encrypted = seal_document(&validated, password)?;
        let destination = atomic::assert_safe_path(destination)?;
        if destination
            .extension()
            .and_then(|value| value.to_str())
            .is_none_or(|value| !value.eq_ignore_ascii_case("nxbackup"))
        {
            return Err(VaultError::new("请选择 .nxbackup 文件"));
        }
        atomic::atomic_replace(&destination, &encrypted, true)?;
        let name = destination
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("backup.nxbackup")
            .to_owned();
        Ok(Json::object([
            ("ok", Json::Bool(true)),
            ("filename", Json::from(name)),
            ("count", Json::Int(selected_set.len() as i64)),
        ]))
    }
}

const TRANSFER_JOURNAL: &str = "transfer-transaction.json";

pub(crate) fn commit_transaction(store: &Store, writes: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    commit_changes(store, writes, None)
}
pub(crate) fn commit_changes(
    store: &Store,
    writes: &[(PathBuf, Vec<u8>)],
    remove: Option<&Path>,
) -> Result<()> {
    if store.data_dir().join(TRANSFER_JOURNAL).exists() {
        return Err(VaultError::new("请先恢复未完成的事务"));
    }
    let mut entries = Vec::new();

    for target in writes.iter().map(|(p, _)| p.as_path()).chain(remove) {
        let safe = atomic::assert_safe_path(target)?;
        let relative = safe
            .strip_prefix(&store.root)
            .map_err(|_| VaultError::new("恢复记录路径不合法"))?
            .to_string_lossy()
            .replace('\\', "/");
        let old_bytes = match fs::read(&safe) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let old = old_bytes.as_ref().map(|bytes| base64::encode(bytes));
        entries.push(Json::object([
            ("path", Json::from(relative)),
            ("old", Json::from(old)),
        ]));
    }
    let journal_path = store.data_dir().join(TRANSFER_JOURNAL);
    let journal = Json::object([("schema", Json::Int(1)), ("entries", Json::Array(entries))]);
    store.write_raw_private(&journal_path, &dump_document(&journal)?)?;
    for (target, data) in writes {
        if let Err(error) = store.write_raw_private(target, data) {
            recover_transaction(store)?;
            return Err(error);
        }
    }
    if let Some(path) = remove {
        if let Err(error) = store.remove_if_exists(path) {
            recover_transaction(store)?;
            return Err(error);
        }
    }
    store.remove_if_exists(&journal_path)?;
    Ok(())
}

pub fn recover_transaction(store: &Store) -> Result<()> {
    let journal_path = store.data_dir().join(TRANSFER_JOURNAL);
    if !journal_path.exists() {
        return Ok(());
    }
    let safe = atomic::assert_safe_path(&journal_path)?;
    let raw = fs::read(&safe)?;
    let document = Json::parse_bytes(&raw).map_err(|_| VaultError::new("导入恢复记录不完整"))?;
    if document.int_at("schema") != Some(1) {
        return Err(VaultError::new("导入恢复记录不完整"));
    }
    let entries = document
        .get("entries")
        .and_then(Json::as_array)
        .ok_or_else(|| VaultError::new("导入恢复记录不完整"))?;
    if entries.is_empty() || entries.len() > 502 {
        return Err(VaultError::new("导入恢复记录不完整"));
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        let relative = entry
            .str_at("path")
            .ok_or_else(|| VaultError::new("恢复记录路径不合法"))?;
        if relative.is_empty()
            || relative.starts_with('/')
            || relative.contains('\\')
            || relative
                .split('/')
                .any(|part| part == ".." || part.is_empty())
        {
            return Err(VaultError::new("恢复记录路径不合法"));
        }
        let allowed = relative == "accounts.txt"
            || relative == "_data/state.json"
            || (relative.starts_with("snapshots/")
                && relative.ends_with(".json")
                && relative.matches('/').count() >= 1);
        if !allowed {
            return Err(VaultError::new("恢复记录路径不合法"));
        }
        let target = atomic::assert_safe_path(&store.root.join(relative))?;
        if !seen.insert(target.clone()) {
            return Err(VaultError::new("导入恢复记录存在重复路径"));
        }
        match entry.get("old") {
            None | Some(Json::Null) => {
                store.remove_if_exists(&target)?;
            }
            Some(Json::Str(encoded)) => {
                let old =
                    base64::decode(encoded).map_err(|_| VaultError::new("导入恢复记录不完整"))?;
                atomic::atomic_replace(&target, &old, true)?;
            }
            Some(_) => return Err(VaultError::new("导入恢复记录不完整")),
        }
    }
    store.remove_if_exists(&safe)?;
    Ok(())
}

// ---- TOTP (RFC 6238 SHA-1, 30s, 6 digits) -----------------------------

pub fn totp_code(secret: &str, unix_seconds: f64) -> Result<String> {
    let normalized = vault::normalize_secret(secret)?;
    let key = vault::decode_secret(&normalized)?;
    let counter = (unix_seconds / 30.0).floor().max(0.0) as u64;
    let digest = hmac_sha1(&key, &counter.to_be_bytes());
    let offset = usize::from(digest[19] & 0x0f);
    let value = u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7fff_ffff;
    Ok(format!("{:06}", value % 1_000_000))
}

pub fn totp_remaining(unix_seconds: f64) -> i64 {
    let seconds = unix_seconds.max(0.0) as i64;
    30 - seconds % 30
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha1(key);
        block[..20].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = [0x36u8; 64];
    let mut outer = [0x5cu8; 64];
    for index in 0..64 {
        inner[index] ^= block[index];
        outer[index] ^= block[index];
    }
    let mut inner_data = Vec::with_capacity(64 + data.len());
    inner_data.extend_from_slice(&inner);
    inner_data.extend_from_slice(data);
    let inner_digest = sha1(&inner_data);
    let mut outer_data = Vec::with_capacity(64 + 20);
    outer_data.extend_from_slice(&outer);
    outer_data.extend_from_slice(&inner_digest);
    sha1(&outer_data)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut message = data.to_vec();
    let bit_length = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (index, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut output = [0u8; 20];
    for (index, word) in h.iter().enumerate() {
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    output
}

// ---- platform FFI: private DACLs and CNG PBKDF2/AES-GCM ---------------

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const FILE_SHARE_ALL: u32 = 7;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const SE_DACL_PROTECTED: u16 = 0x1000;
    const ACL_SIZE_INFORMATION: u32 = 2;
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation: FileTime,
        access: FileTime,
        write: FileTime,
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[repr(C)]
    struct AclSizeInformation {
        ace_count: u32,
        acl_bytes_in_use: u32,
        acl_bytes_free: u32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct FileIdentity {
        volume: u32,
        index_high: u32,
        index_low: u32,
    }

    struct OwnedHandle(*mut c_void);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: this guard owns the handle opened by CreateFileW.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedLocal(*mut c_void);

    impl Drop for OwnedLocal {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: this guard owns memory allocated by LocalAlloc/GetSecurityInfo.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process: *mut std::ffi::c_void,
            access: u32,
            token: *mut *mut std::ffi::c_void,
        ) -> i32;
        fn GetTokenInformation(
            token: *mut std::ffi::c_void,
            class: i32,
            info: *mut std::ffi::c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut std::ffi::c_void, text: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut std::ffi::c_void,
            size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            descriptor: *mut std::ffi::c_void,
            present: *mut i32,
            dacl: *mut *mut std::ffi::c_void,
            defaulted: *mut i32,
        ) -> i32;
        fn GetSecurityDescriptorControl(
            descriptor: *mut c_void,
            control: *mut u16,
            revision: *mut u32,
        ) -> i32;
        fn SetSecurityInfo(
            handle: *mut c_void,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
        fn GetSecurityInfo(
            handle: *mut c_void,
            object_type: u32,
            security_info: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            descriptor: *mut *mut c_void,
        ) -> u32;
        fn GetAclInformation(
            acl: *mut c_void,
            information: *mut c_void,
            length: u32,
            class: u32,
        ) -> i32;
        fn GetAce(acl: *mut c_void, index: u32, ace: *mut *mut c_void) -> i32;
        fn EqualSid(first: *mut c_void, second: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            handle: *mut c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    fn current_sid() -> Result<String> {
        const TOKEN_QUERY: u32 = 8;
        let mut token = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle and token is local
        // out storage.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
            || token.is_null()
        {
            return Err(VaultError::new("Cannot identify current Windows user"));
        }
        let result = (|| {
            let mut needed = 0u32;
            // SAFETY: null probe with zero length is the documented sizing call.
            unsafe {
                GetTokenInformation(token, 1, std::ptr::null_mut(), 0, &mut needed);
            }
            if needed == 0 {
                return Err(VaultError::new("Cannot identify current Windows user"));
            }
            let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
            // SAFETY: buffer is aligned and sized to `needed`; the API writes
            // one TOKEN_USER value.
            let ok = unsafe {
                GetTokenInformation(token, 1, buffer.as_mut_ptr().cast(), needed, &mut needed)
            };
            if ok == 0 {
                return Err(VaultError::new("Cannot identify current Windows user"));
            }
            // SAFETY: TOKEN_USER starts with one PSID pointer written by the API.
            let sid = unsafe { *buffer.as_ptr().cast::<*mut std::ffi::c_void>() };
            let mut text = std::ptr::null_mut();
            // SAFETY: sid is owned by the token buffer and text is local storage.
            let converted = unsafe { ConvertSidToStringSidW(sid, &mut text) };
            if converted == 0 || text.is_null() {
                return Err(VaultError::new("Cannot identify current Windows user"));
            }
            let mut length = 0usize;
            // SAFETY: ConvertSidToStringSidW returns a NUL-terminated UTF-16
            // string that this function frees once.
            unsafe {
                while *text.add(length) != 0 {
                    length += 1;
                }
                let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
                LocalFree(text.cast());
                Ok(value)
            }
        })();
        // SAFETY: this function owns the token opened above.
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_with_identity(path: &Path) -> Result<(OwnedHandle, FileIdentity, u32)> {
        let mut path_wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        path_wide.push(0);
        // SAFETY: path_wide is NUL-terminated and all optional pointers are null.
        let handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(VaultError::new(
                "Cannot open credential path for protection",
            ));
        }
        let handle = OwnedHandle(handle);
        let (identity, attributes) = handle_facts(handle.0)?;
        Ok((handle, identity, attributes))
    }

    fn handle_facts(handle: *mut c_void) -> Result<(FileIdentity, u32)> {
        // SAFETY: BY_HANDLE_FILE_INFORMATION is plain-old-data.
        let mut information: ByHandleFileInformation = unsafe { std::mem::zeroed() };
        // SAFETY: handle is live and information points to writable storage.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut information) };
        if ok == 0 {
            return Err(VaultError::new("Cannot verify credential file identity"));
        }
        let identity = FileIdentity {
            volume: information.volume,
            index_high: information.index_high,
            index_low: information.index_low,
        };
        Ok((identity, information.attributes))
    }

    fn verify_identity(expected: FileIdentity, actual: FileIdentity) -> Result<()> {
        if expected == actual {
            Ok(())
        } else {
            Err(VaultError::new("Credential file identity changed"))
        }
    }

    fn descriptor_dacl(descriptor: *mut c_void) -> Result<*mut c_void> {
        let mut present = 0i32;
        let mut defaulted = 0i32;
        let mut dacl = null_mut();
        // SAFETY: descriptor is live and outputs are local storage.
        let read = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        };
        if read == 0 || present == 0 || dacl.is_null() {
            return Err(VaultError::new(
                "Cannot prepare private credential permissions",
            ));
        }
        Ok(dacl)
    }

    fn acl_ace_count(dacl: *mut c_void) -> Result<u32> {
        // SAFETY: ACL_SIZE_INFORMATION is plain-old-data.
        let mut information: AclSizeInformation = unsafe { std::mem::zeroed() };
        // SAFETY: dacl is live and information is writable for its size.
        let ok = unsafe {
            GetAclInformation(
                dacl,
                (&mut information as *mut AclSizeInformation).cast(),
                std::mem::size_of::<AclSizeInformation>() as u32,
                ACL_SIZE_INFORMATION,
            )
        };
        if ok == 0 {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        Ok(information.ace_count)
    }

    fn ace_signature(ace: *mut c_void) -> Result<(u8, u8, u32, *mut c_void)> {
        if ace.is_null() {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        let bytes = ace.cast::<u8>();
        // SAFETY: GetAce returns a pointer to a complete ACE header.
        let (kind, flags, size) = unsafe {
            (
                *bytes,
                *bytes.add(1),
                bytes.add(2).cast::<u16>().read_unaligned(),
            )
        };
        // The fields of an ACCESS_ALLOWED_ACE start with ACE_HEADER (4 bytes)
        // followed by Mask (4 bytes) and SidStart; a SID is at least 8 bytes.
        if kind != ACCESS_ALLOWED_ACE_TYPE || (size as usize) < 16 {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        // SAFETY: the ACE size covers the mask and SID fields read here.
        let (mask, sid) = unsafe {
            (
                bytes.add(4).cast::<u32>().read_unaligned(),
                bytes.add(8).cast::<c_void>(),
            )
        };
        Ok((kind, flags, mask, sid))
    }

    fn verify_private_acl(expected_sd: *mut c_void, actual_sd: *mut c_void) -> Result<()> {
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: actual_sd is a valid security descriptor for this call.
        let ok = unsafe { GetSecurityDescriptorControl(actual_sd, &mut control, &mut revision) };
        if ok == 0 || control & SE_DACL_PROTECTED == 0 {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        let expected = descriptor_dacl(expected_sd)?;
        let actual = descriptor_dacl(actual_sd)?;
        let expected_count = acl_ace_count(expected)?;
        let actual_count = acl_ace_count(actual)?;
        if expected_count == 0 || expected_count != actual_count {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        let mut matched = vec![false; expected_count as usize];
        for index in 0..actual_count {
            let mut ace = null_mut();
            // SAFETY: actual DACL is live and ace receives a borrowed ACE pointer.
            if unsafe { GetAce(actual, index, &mut ace) } == 0 || ace.is_null() {
                return Err(VaultError::new("Cannot verify credential ACL"));
            }
            let (kind, flags, mask, sid) = ace_signature(ace)?;
            let mut found = None;
            for expected_index in 0..expected_count {
                if matched[expected_index as usize] {
                    continue;
                }
                let mut expected_ace = null_mut();
                // SAFETY: expected DACL is live and index is in range.
                if unsafe { GetAce(expected, expected_index, &mut expected_ace) } == 0
                    || expected_ace.is_null()
                {
                    return Err(VaultError::new("Cannot verify credential ACL"));
                }
                let (other_kind, other_flags, other_mask, other_sid) = ace_signature(expected_ace)?;
                // SAFETY: both SID pointers are valid for the duration of the ACL.
                if kind == other_kind
                    && flags == other_flags
                    && mask == other_mask
                    && unsafe { EqualSid(sid, other_sid) } != 0
                {
                    found = Some(expected_index);
                    break;
                }
            }
            let Some(found) = found else {
                return Err(VaultError::new("Cannot verify credential ACL"));
            };
            matched[found as usize] = true;
        }
        if !matched.iter().all(|value| *value) {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        Ok(())
    }

    fn read_verified_acl(handle: *mut c_void, expected_sd: *mut c_void) -> Result<()> {
        let mut actual_sd_ptr = null_mut();
        // SAFETY: handle is live and actual_sd_ptr receives an owned descriptor.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut actual_sd_ptr,
            )
        };
        if status != 0 || actual_sd_ptr.is_null() {
            return Err(VaultError::new("Cannot verify credential ACL"));
        }
        let actual_sd = OwnedLocal(actual_sd_ptr);
        verify_private_acl(expected_sd, actual_sd.0)
    }

    pub fn secure_private_path(path: &Path) -> Result<()> {
        let path = atomic::assert_safe_path(path)?;
        let sid = current_sid()?;
        let (first, identity_before, attributes) = open_with_identity(&path)?;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(VaultError::new(
                "Credential path contains a link or reparse point",
            ));
        }
        let is_directory = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let inherit = if is_directory { "OICI" } else { "" };
        let sddl = format!("D:P(A;{inherit};FA;;;{sid})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)");
        let sddl_wide = wide(&sddl);
        let mut descriptor_ptr = null_mut();
        // SAFETY: sddl is NUL-terminated and descriptor_ptr is local out storage.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                1,
                &mut descriptor_ptr,
                null_mut(),
            )
        };
        if converted == 0 || descriptor_ptr.is_null() {
            return Err(VaultError::new(
                "Cannot prepare private credential permissions",
            ));
        }
        let descriptor = OwnedLocal(descriptor_ptr);
        let expected_dacl = descriptor_dacl(descriptor.0)?;
        // SAFETY: first owns a live handle and descriptor owns the DACL passed in.
        let status = unsafe {
            SetSecurityInfo(
                first.0,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                expected_dacl,
                null_mut(),
            )
        };
        if status != 0 {
            return Err(VaultError::new("Cannot restrict credential permissions"));
        }
        let (identity_after, _) = handle_facts(first.0)?;
        verify_identity(identity_before, identity_after)?;
        read_verified_acl(first.0, descriptor.0)?;
        // Re-open by path to ensure the path still resolves to the same
        // protected object and that its on-disk ACL matches the expected DACL.
        let (second, identity_by_path, path_attributes) = open_with_identity(&path)?;
        if path_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || identity_by_path != identity_before
        {
            return Err(VaultError::new("Credential file identity changed"));
        }
        let (identity_rechecked, _) = handle_facts(second.0)?;
        verify_identity(identity_before, identity_rechecked)?;
        read_verified_acl(second.0, descriptor.0)?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn descriptor(sddl: &str) -> OwnedLocal {
            let sddl_wide = wide(sddl);
            let mut pointer = null_mut();
            // SAFETY: sddl_wide is NUL-terminated and pointer is local storage.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_wide.as_ptr(),
                    1,
                    &mut pointer,
                    null_mut(),
                )
            };
            assert_ne!(ok, 0);
            assert!(!pointer.is_null());
            OwnedLocal(pointer)
        }

        #[test]
        fn identity_and_acl_checks_reject_mismatches() {
            let identity = FileIdentity {
                volume: 1,
                index_high: 2,
                index_low: 3,
            };
            assert!(verify_identity(identity, identity).is_ok());
            let error = verify_identity(
                identity,
                FileIdentity {
                    index_low: 4,
                    ..identity
                },
            )
            .expect_err("identity mismatch must fail");
            assert!(error.0.contains("identity"));

            let expected = descriptor("D:P(A;;FA;;;WD)");
            let same = descriptor("D:P(A;;FA;;;WD)");
            assert!(verify_private_acl(expected.0, same.0).is_ok());
            let different = descriptor("D:P(A;;FA;;;WD)(A;;FA;;;SY)");
            let error =
                verify_private_acl(expected.0, different.0).expect_err("extra ACE must fail");
            assert!(error.0.contains("ACL"));
            let unprotected = descriptor("D:(A;;FA;;;WD)");
            let error = verify_private_acl(expected.0, unprotected.0)
                .expect_err("unprotected DACL must fail");
            assert!(error.0.contains("ACL"));
            let wrong_rights = descriptor("D:P(A;;FR;;;WD)");
            let error =
                verify_private_acl(expected.0, wrong_rights.0).expect_err("wrong mask must fail");
            assert!(error.0.contains("ACL"));
        }
    }

    pub mod cng_impl {
        use super::*;
        use std::ffi::c_void;
        use std::ptr::null_mut;

        const BCRYPT_ALG_HANDLE_HMAC_FLAG: u32 = 0x0000_0008;
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
        const AUTH_MODE_INFO_VERSION: u32 = 1;

        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptOpenAlgorithmProvider(
                algorithm: *mut *mut c_void,
                alg_id: *const u16,
                implementation: *const u16,
                flags: u32,
            ) -> i32;
            fn BCryptCloseAlgorithmProvider(algorithm: *mut c_void, flags: u32) -> i32;
            fn BCryptGetProperty(
                object: *mut c_void,
                property: *const u16,
                output: *mut u8,
                output_length: u32,
                result: *mut u32,
                flags: u32,
            ) -> i32;
            fn BCryptSetProperty(
                object: *mut c_void,
                property: *const u16,
                input: *const u8,
                input_length: u32,
                flags: u32,
            ) -> i32;
            fn BCryptGenerateSymmetricKey(
                algorithm: *mut c_void,
                key: *mut *mut c_void,
                key_object: *mut u8,
                key_object_length: u32,
                secret: *const u8,
                secret_length: u32,
                flags: u32,
            ) -> i32;
            fn BCryptDestroyKey(key: *mut c_void) -> i32;
            fn BCryptEncrypt(
                key: *mut c_void,
                input: *const u8,
                input_length: u32,
                padding_info: *mut c_void,
                iv: *mut u8,
                iv_length: u32,
                output: *mut u8,
                output_length: u32,
                result: *mut u32,
                flags: u32,
            ) -> i32;
            fn BCryptDecrypt(
                key: *mut c_void,
                input: *const u8,
                input_length: u32,
                padding_info: *mut c_void,
                iv: *mut u8,
                iv_length: u32,
                output: *mut u8,
                output_length: u32,
                result: *mut u32,
                flags: u32,
            ) -> i32;
            fn BCryptDeriveKeyPBKDF2(
                prf: *mut c_void,
                password: *const u8,
                password_length: u32,
                salt: *const u8,
                salt_length: u32,
                iterations: u64,
                derived_key: *mut u8,
                derived_key_length: u32,
                flags: u32,
            ) -> i32;
            fn BCryptGenRandom(
                algorithm: *mut c_void,
                buffer: *mut u8,
                length: u32,
                flags: u32,
            ) -> i32;
        }

        #[repr(C)]
        struct AuthModeInfo {
            cb_size: u32,
            info_version: u32,
            nonce: *mut u8,
            nonce_length: u32,
            auth_data: *mut u8,
            auth_data_length: u32,
            tag: *mut u8,
            tag_length: u32,
            mac_context: *mut u8,
            mac_context_length: u32,
            aad_length: u32,
            data_length: u64,
            flags: u32,
        }

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }

        struct AlgHandle(*mut c_void);
        impl Drop for AlgHandle {
            fn drop(&mut self) {
                // SAFETY: this guard owns the algorithm handle opened by
                // BCryptOpenAlgorithmProvider.
                unsafe {
                    BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }

        fn open_algorithm(name: &str, flags: u32) -> Result<AlgHandle> {
            let name_wide = wide(name);
            let mut handle = null_mut();
            // SAFETY: name_wide is NUL-terminated and handle is local storage.
            let status = unsafe {
                BCryptOpenAlgorithmProvider(&mut handle, name_wide.as_ptr(), null_mut(), flags)
            };
            if status < 0 || handle.is_null() {
                return Err(VaultError::new("加密组件不可用"));
            }
            Ok(AlgHandle(handle))
        }

        pub fn pbkdf2_sha256(
            password: &[u8],
            salt: &[u8],
            iterations: u32,
            output: &mut [u8],
        ) -> Result<()> {
            if password.is_empty() || salt.is_empty() || output.is_empty() {
                return Err(VaultError::new("备份密码需要 8 至 128 位"));
            }
            let password_length = u32::try_from(password.len())
                .map_err(|_| VaultError::new("备份密码需要 8 至 128 位"))?;
            let salt_length =
                u32::try_from(salt.len()).map_err(|_| VaultError::new("备份盐值不合法"))?;
            let output_length =
                u32::try_from(output.len()).map_err(|_| VaultError::new("备份密钥长度不合法"))?;
            let algorithm = open_algorithm("SHA256", BCRYPT_ALG_HANDLE_HMAC_FLAG)?;
            // SAFETY: algorithm is live, input slices are valid for the call
            // and output is writable for output_length bytes.
            let status = unsafe {
                BCryptDeriveKeyPBKDF2(
                    algorithm.0,
                    password.as_ptr(),
                    password_length,
                    salt.as_ptr(),
                    salt_length,
                    u64::from(iterations),
                    output.as_mut_ptr(),
                    output_length,
                    0,
                )
            };
            if status < 0 {
                return Err(VaultError::new("备份密钥派生失败"));
            }
            Ok(())
        }

        pub fn random_bytes(buffer: &mut [u8]) -> Result<()> {
            if buffer.is_empty() {
                return Ok(());
            }
            let length =
                u32::try_from(buffer.len()).map_err(|_| VaultError::new("随机请求过大"))?;
            // SAFETY: buffer is writable for length bytes and the system
            // preferred RNG flag is the documented usage.
            let status = unsafe {
                BCryptGenRandom(
                    null_mut(),
                    buffer.as_mut_ptr(),
                    length,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status < 0 {
                return Err(VaultError::new("无法生成随机数据"));
            }
            Ok(())
        }

        fn object_length(algorithm: *mut c_void) -> Result<Vec<u8>> {
            let property = wide("ObjectLength");
            let mut value = 0u32;
            let mut result = 0u32;
            // SAFETY: property is NUL-terminated and value/result are local
            // storage for a DWORD property query.
            let status = unsafe {
                BCryptGetProperty(
                    algorithm,
                    property.as_ptr(),
                    (&mut value as *mut u32).cast(),
                    4,
                    &mut result,
                    0,
                )
            };
            if status < 0 || value == 0 {
                return Err(VaultError::new("加密组件不可用"));
            }
            Ok(vec![0u8; value as usize])
        }

        fn symmetric_key(
            algorithm: *mut c_void,
            key: &[u8; 32],
            object: &mut [u8],
        ) -> Result<*mut c_void> {
            let mut handle = null_mut();
            let object_length =
                u32::try_from(object.len()).map_err(|_| VaultError::new("加密组件不可用"))?;
            // SAFETY: algorithm is live, object is writable for object_length
            // bytes and key points to 32 bytes.
            let status = unsafe {
                BCryptGenerateSymmetricKey(
                    algorithm,
                    &mut handle,
                    object.as_mut_ptr(),
                    object_length,
                    key.as_ptr(),
                    32,
                    0,
                )
            };
            if status < 0 || handle.is_null() {
                return Err(VaultError::new("加密组件不可用"));
            }
            Ok(handle)
        }

        fn aes_gcm_provider() -> Result<AlgHandle> {
            let algorithm = open_algorithm("AES", 0)?;
            let property = wide("ChainingMode");
            let value = wide("ChainingModeGCM");
            let value_length =
                u32::try_from(value.len() * 2).map_err(|_| VaultError::new("加密组件不可用"))?;
            // SAFETY: property and value are NUL-terminated UTF-16 strings and
            // value_length is their byte length.
            let status = unsafe {
                BCryptSetProperty(
                    algorithm.0,
                    property.as_ptr(),
                    value.as_ptr().cast(),
                    value_length,
                    0,
                )
            };
            if status < 0 {
                return Err(VaultError::new("加密组件不可用"));
            }
            Ok(algorithm)
        }

        fn auth_info(nonce: &[u8; 12], aad: &[u8], tag: &mut [u8; 16]) -> AuthModeInfo {
            AuthModeInfo {
                cb_size: std::mem::size_of::<AuthModeInfo>() as u32,
                info_version: AUTH_MODE_INFO_VERSION,
                nonce: nonce.as_ptr().cast_mut(),
                nonce_length: 12,
                auth_data: aad.as_ptr().cast_mut(),
                auth_data_length: u32::try_from(aad.len()).expect("bounded AES-GCM AAD"),
                tag: tag.as_mut_ptr(),
                tag_length: 16,
                mac_context: null_mut(),
                mac_context_length: 0,
                aad_length: 0,
                data_length: 0,
                flags: 0,
            }
        }

        pub fn aes_gcm_seal(
            key: &[u8; 32],
            nonce: &[u8; 12],
            aad: &[u8],
            plaintext: &[u8],
            output: &mut Vec<u8>,
        ) -> Result<()> {
            let algorithm = aes_gcm_provider()?;
            let mut object = object_length(algorithm.0)?;
            let key_handle = symmetric_key(algorithm.0, key, &mut object)?;
            let mut ciphertext = vec![0u8; plaintext.len()];
            let mut tag = [0u8; 16];
            let mut info = auth_info(nonce, aad, &mut tag);
            let mut result = 0u32;
            let input_length =
                u32::try_from(plaintext.len()).map_err(|_| VaultError::new("所选备份内容过大"))?;
            let output_length =
                u32::try_from(ciphertext.len()).map_err(|_| VaultError::new("所选备份内容过大"))?;
            // SAFETY: all pointers reference buffers valid for the call; the
            // auth info describes nonce, AAD and tag storage.
            let status = unsafe {
                BCryptEncrypt(
                    key_handle,
                    plaintext.as_ptr(),
                    input_length,
                    (&mut info as *mut AuthModeInfo).cast(),
                    null_mut(),
                    0,
                    ciphertext.as_mut_ptr(),
                    output_length,
                    &mut result,
                    0,
                )
            };
            // SAFETY: key_handle was created by symmetric_key and is owned here.
            unsafe {
                BCryptDestroyKey(key_handle);
            }
            if status < 0 || result as usize != plaintext.len() {
                return Err(VaultError::new("备份加密失败"));
            }
            output.extend_from_slice(&ciphertext);
            output.extend_from_slice(&tag);
            Ok(())
        }

        pub fn aes_gcm_open(
            key: &[u8; 32],
            nonce: &[u8; 12],
            aad: &[u8],
            sealed: &[u8],
        ) -> Result<Vec<u8>> {
            if sealed.len() < 16 {
                return Err(VaultError::new("密码不正确或备份文件已损坏，请检查后重试"));
            }
            let split = sealed.len() - 16;
            let ciphertext = &sealed[..split];
            let mut tag = [0u8; 16];
            tag.copy_from_slice(&sealed[split..]);
            let algorithm = aes_gcm_provider()?;
            let mut object = object_length(algorithm.0)?;
            let key_handle = symmetric_key(algorithm.0, key, &mut object)?;
            let mut plaintext = vec![0u8; ciphertext.len()];
            let mut info = auth_info(nonce, aad, &mut tag);
            let mut result = 0u32;
            let input_length =
                u32::try_from(ciphertext.len()).map_err(|_| VaultError::new("所选备份内容过大"))?;
            let output_length =
                u32::try_from(plaintext.len()).map_err(|_| VaultError::new("所选备份内容过大"))?;
            // SAFETY: all pointers reference buffers valid for the call; the
            // auth info describes nonce, AAD and the received tag.
            let status = unsafe {
                BCryptDecrypt(
                    key_handle,
                    ciphertext.as_ptr(),
                    input_length,
                    (&mut info as *mut AuthModeInfo).cast(),
                    null_mut(),
                    0,
                    plaintext.as_mut_ptr(),
                    output_length,
                    &mut result,
                    0,
                )
            };
            // SAFETY: key_handle was created by symmetric_key and is owned here.
            unsafe {
                BCryptDestroyKey(key_handle);
            }
            if status < 0 {
                return Err(VaultError::new("密码不正确或备份文件已损坏，请检查后重试"));
            }
            plaintext.truncate(result as usize);
            Ok(plaintext)
        }
    }
}

#[cfg(windows)]
pub fn secure_private_path(path: &Path) -> Result<()> {
    platform::secure_private_path(path)
}

#[cfg(not(windows))]
pub fn secure_private_path(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
pub(crate) use platform::cng_impl as cng;

#[cfg(not(windows))]
pub(crate) mod cng {
    use super::*;

    pub fn pbkdf2_sha256(
        _password: &[u8],
        _salt: &[u8],
        _iterations: u32,
        _output: &mut [u8],
    ) -> Result<()> {
        Err(VaultError::new("Windows backup encryption is required"))
    }

    pub fn random_bytes(_buffer: &mut [u8]) -> Result<()> {
        Err(VaultError::new("Windows backup encryption is required"))
    }

    pub fn aes_gcm_seal(
        _key: &[u8; 32],
        _nonce: &[u8; 12],
        _aad: &[u8],
        _plaintext: &[u8],
        _output: &mut Vec<u8>,
    ) -> Result<()> {
        Err(VaultError::new("Windows backup encryption is required"))
    }

    pub fn aes_gcm_open(
        _key: &[u8; 32],
        _nonce: &[u8; 12],
        _aad: &[u8],
        _sealed: &[u8],
    ) -> Result<Vec<u8>> {
        Err(VaultError::new("Windows backup encryption is required"))
    }
}

// Maintenance tokens must come from the system RNG on Windows.
#[cfg(windows)]
pub(crate) fn maintenance_random_bytes(buffer: &mut [u8]) -> std::io::Result<()> {
    cng::random_bytes(buffer).map_err(|error| std::io::Error::other(error.0))
}
