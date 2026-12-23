//! Credential envelope (current-user DPAPI), byte/content fingerprints and
//! single-handle credential facts. Tokens never leave this module.
use crate::atomic::{assert_safe_path, atomic_replace_with};
use crate::base64;
use crate::error::{Error, Result};
use crate::json::Json;
use crate::sha256;
use crate::win32;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub const FORMAT_KEY: &str = "chatgptnx_credential";
const FORMAT_VERSION: i64 = 1;
const PROTECTION: &str = "dpapi-current-user";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialFacts {
    /// SHA-256 of the on-disk bytes (wrapper included).
    pub digest: String,
    /// SHA-256 of the decrypted credential document.
    pub content: String,
    pub email: Option<String>,
    pub subject: Option<String>,
    pub chatgpt_user_id: Option<String>,
    pub workspace: Option<String>,
    pub account_key: Option<String>,
    pub mtime_ns: u64,
}

impl CredentialFacts {
    pub fn mtime_ms(&self) -> i64 {
        (self.mtime_ns / 1_000_000) as i64
    }

    pub fn commit_fence(&self) -> i64 {
        self.mtime_ms()
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("digest", Json::from(&self.digest)),
            ("content", Json::from(&self.content)),
            ("email", Json::from(self.email.clone())),
            ("subject", Json::from(self.subject.clone())),
            ("workspace", Json::from(self.workspace.clone())),
            ("account_key", Json::from(self.account_key.clone())),
            ("mtime_ns", Json::Float(self.mtime_ns as f64)),
        ])
    }
}

pub fn commit_fence_ms(mtime_ns: u64) -> i64 {
    (mtime_ns / 1_000_000) as i64
}

pub fn is_lower_hex_64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn decode_credential_bytes(raw: &[u8]) -> Result<Vec<u8>> {
    let document =
        Json::parse_bytes(raw).map_err(|_| Error::credential("Invalid credential document"))?;
    let Some(entries) = document.as_object() else {
        return Err(Error::credential("Invalid credential document"));
    };
    if !entries.iter().any(|(key, _)| key == FORMAT_KEY) {
        // Plain auth.json stays byte-for-byte compatible.
        return Ok(raw.to_vec());
    }
    if document.get(FORMAT_KEY).and_then(Json::as_i64) != Some(FORMAT_VERSION)
        || document.str_at("protection") != Some(PROTECTION)
    {
        return Err(Error::credential(
            "Unsupported credential protection format",
        ));
    }
    let data = document
        .str_at("data")
        .ok_or_else(|| Error::credential("Invalid protected credential"))?;
    let encrypted =
        base64::decode(data).map_err(|_| Error::credential("Invalid protected credential"))?;
    win32::dpapi_unprotect(&encrypted)
}

pub fn read_credential_bytes(path: &Path) -> Result<Vec<u8>> {
    let path = assert_safe_path(path)?;
    let raw = fs::read(path)?;
    decode_credential_bytes(&raw)
}

pub fn encode_credential_bytes(plaintext: &[u8]) -> Result<Vec<u8>> {
    let encrypted = win32::dpapi_protect(plaintext)?;
    let envelope = Json::object([
        (FORMAT_KEY, Json::Int(FORMAT_VERSION)),
        ("protection", Json::from(PROTECTION)),
        ("data", Json::from(base64::encode(&encrypted))),
    ]);
    let bytes = envelope.to_bytes()?;
    if decode_credential_bytes(&bytes)? != plaintext {
        return Err(Error::credential(
            "Credential encryption verification failed",
        ));
    }
    Ok(bytes)
}

pub fn write_credential_bytes(
    path: &Path,
    plaintext: &[u8],
    preserve_times_ns: Option<(u64, u64)>,
) -> Result<()> {
    let path = assert_safe_path(path)?;
    let envelope = encode_credential_bytes(plaintext)?;
    atomic_replace_with(&path, &envelope, true, preserve_times_ns, |temp| {
        let raw = fs::read(temp)?;
        let decoded = decode_credential_bytes(&raw)?;
        if decoded != plaintext {
            return Err(Error::credential("Credential file verification failed"));
        }
        Ok(())
    })
}

fn token_claims(data: &Json) -> Option<Json> {
    let id_token = data.get_path(&["tokens", "id_token"])?.as_str()?;
    let piece = id_token.split('.').nth(1)?;
    let decoded = base64::decode_url(piece).ok()?;
    Json::parse_bytes(&decoded).ok()
}

fn nonempty_str(value: Option<&Json>) -> Option<String> {
    value
        .and_then(Json::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn workspace_of(data: &Json, payload: Option<&Json>) -> Option<String> {
    let auth_workspace = payload.and_then(|value| {
        nonempty_str(value.get_path(&["https://api.openai.com/auth", "chatgpt_account_id"]))
    });
    nonempty_str(data.get_path(&["tokens", "account_id"]))
        .or_else(|| nonempty_str(data.get("account_id")))
        .or(auth_workspace)
}

fn account_key_from(data: &Json, payload: Option<&Json>, email: &str) -> String {
    let workspace = workspace_of(data, payload);
    let subject = nonempty_str(payload.and_then(|value| value.get("sub")));
    let stable = match (&subject, &workspace) {
        (Some(subject), Some(workspace)) => format!("{subject}|{workspace}"),
        _ => email.to_lowercase(),
    };
    sha256::digest_hex(stable.as_bytes())
}

pub fn parse_credential(raw: &[u8]) -> Option<CredentialFacts> {
    let document = decode_credential_bytes(raw).ok()?;
    let data = Json::parse_bytes(&document).ok()?;
    let data = if matches!(data, Json::Object(_)) {
        data
    } else {
        Json::Object(Vec::new())
    };
    let payload = token_claims(&data);
    let email = nonempty_str(payload.as_ref().and_then(|value| value.get("email")));
    let subject = nonempty_str(payload.as_ref().and_then(|value| value.get("sub")));
    let chatgpt_user_id = payload.as_ref().and_then(|claims| {
        let auth = claims.get("https://api.openai.com/auth")?;
        nonempty_str(auth.get("chatgpt_user_id")).or_else(|| nonempty_str(auth.get("user_id")))
    });
    let workspace = workspace_of(&data, payload.as_ref());
    let account_key = email
        .as_deref()
        .map(|email| account_key_from(&data, payload.as_ref(), email));
    Some(CredentialFacts {
        digest: sha256::digest_hex(raw),
        content: sha256::digest_hex(&document),
        email,
        subject,
        chatgpt_user_id,
        workspace,
        account_key,
        mtime_ns: 0,
    })
}

/// One open handle: bytes, identity and mtime all describe the same file.
pub fn credential_facts(path: &Path) -> Option<CredentialFacts> {
    let path = assert_safe_path(path).ok()?;
    let mut stream = fs::File::open(path).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let metadata = stream.metadata().ok()?;
    let mtime_ns = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64;
    let mut facts = parse_credential(&raw)?;
    facts.mtime_ns = mtime_ns;
    Some(facts)
}

pub fn fingerprint(path: &Path) -> Option<String> {
    let path = assert_safe_path(path).ok()?;
    let raw = fs::read(path).ok()?;
    Some(sha256::digest_hex(&raw))
}

pub fn content_fingerprint(path: &Path) -> Option<String> {
    let document = read_credential_bytes(path).ok()?;
    Some(sha256::digest_hex(&document))
}

pub fn identity(path: &Path) -> Option<(Option<String>, Option<String>)> {
    let document = read_credential_bytes(path).ok()?;
    let data = Json::parse_bytes(&document).ok()?;
    let data = if matches!(data, Json::Object(_)) {
        data
    } else {
        Json::Object(Vec::new())
    };
    let payload = token_claims(&data);
    let email = nonempty_str(payload.as_ref().and_then(|value| value.get("email")));
    let workspace = workspace_of(&data, payload.as_ref());
    Some((email, workspace))
}

pub fn account_identity_key(path: &Path, email: &str) -> String {
    let Some(document) = read_credential_bytes(path).ok() else {
        return sha256::digest_hex(email.to_lowercase().as_bytes());
    };
    let data = Json::parse_bytes(&document).unwrap_or(Json::Object(Vec::new()));
    let data = if matches!(data, Json::Object(_)) {
        data
    } else {
        Json::Object(Vec::new())
    };
    let payload = token_claims(&data);
    account_key_from(&data, payload.as_ref(), email)
}

/// Exclusive cross-process lock for the credential store, matching the
/// PowerShell transaction helper's share-none `.credentials.lock` handle.
pub fn exclusive_store_lock(snapshots: &Path) -> Result<win32::FileLock> {
    fs::create_dir_all(snapshots)?;
    let snapshots = assert_safe_path(snapshots)?;
    win32::secure_path(&snapshots)?;
    let path = assert_safe_path(&snapshots.join(".credentials.lock"))?;
    win32::FileLock::acquire(&path)
}

/// Bind a continuation action to the queued account identity, not just a file.
pub fn live_credential(
    facts: &CredentialFacts,
    expected_key: &str,
) -> std::result::Result<(), &'static str> {
    if !facts
        .subject
        .as_deref()
        .is_some_and(|value| !value.is_empty())
        || !facts
            .email
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        || !facts
            .workspace
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        || !is_lower_hex_64(expected_key)
    {
        return Err("account_guard_unavailable");
    }
    if facts.account_key.as_deref() != Some(expected_key) {
        return Err("account_changed");
    }
    Ok(())
}
