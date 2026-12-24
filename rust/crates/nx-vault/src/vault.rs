//! Encrypted sign-in account vault (`vault.json`): e-mail, password and TOTP
//! material protected by the same current-user DPAPI envelope as snapshots.
//! A bare plaintext JSON vault is refused; secrets are never returned by the
//! public roster projection.
use crate::credential::{decode_credential_bytes, write_credential_bytes};
use crate::error::{Error, Result};
use crate::json::Json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA: &str = "chatgptnx_vault";
pub const VERSION: i64 = 1;
pub const MAX_ENTRIES: usize = 200;
pub const MAX_PASSWORD: usize = 512;
pub const MAX_LABEL: usize = 64;
pub const RESULTS: [&str; 9] = [
    "ok",
    "email_code",
    "phone",
    "human_check",
    "wrong_password",
    "otp_rejected",
    "timeout",
    "stopped",
    "identity_mismatch",
];
const MIN_SECRET: usize = 16;
const MAX_SECRET: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub email: String,
    pub password: String,
    pub secret: String,
    pub exchange_code: String,
    pub exchange_url: String,
    pub recovery_codes: String,
    pub secret_source: String,
    pub migrated_at: f64,
    pub label: String,
    pub added_at: f64,
    pub last_login_at: f64,
    pub last_result: String,
}

impl Entry {
    fn to_json(&self) -> Json {
        Json::object([
            ("email", Json::from(&self.email)),
            ("password", Json::from(&self.password)),
            ("secret", Json::from(&self.secret)),
            ("exchange_code", Json::from(&self.exchange_code)),
            ("exchange_url", Json::from(&self.exchange_url)),
            ("recovery_codes", Json::from(&self.recovery_codes)),
            ("secret_source", Json::from(&self.secret_source)),
            ("migrated_at", Json::Float(self.migrated_at)),
            ("label", Json::from(&self.label)),
            ("added_at", Json::Float(self.added_at)),
            ("last_login_at", Json::Float(self.last_login_at)),
            ("last_result", Json::from(&self.last_result)),
        ])
    }

    /// Everything the UI may show; secrets are excluded.
    pub fn public(&self) -> Json {
        Json::object([
            ("email", Json::from(&self.email)),
            ("label", Json::from(&self.label)),
            ("has_password", Json::from(!self.password.is_empty())),
            ("has_secret", Json::from(!self.secret.is_empty())),
            (
                "has_exchange",
                Json::from(!self.exchange_code.is_empty() || !self.exchange_url.is_empty()),
            ),
            ("has_recovery", Json::from(!self.recovery_codes.is_empty())),
            ("secret_source", Json::from(&self.secret_source)),
            ("migrated_at", Json::Float(self.migrated_at)),
            ("added_at", Json::Float(self.added_at)),
            ("last_login_at", Json::Float(self.last_login_at)),
            ("last_result", Json::from(&self.last_result)),
        ])
    }
}

#[derive(Debug, Clone, Default)]
pub struct PutInput {
    pub password: Option<String>,
    pub secret: Option<String>,
    pub label: Option<String>,
    pub exchange_code: Option<String>,
    pub exchange_url: Option<String>,
    pub recovery_codes: Option<String>,
    pub secret_source: Option<String>,
    pub migrated_at: Option<f64>,
    pub create_only: bool,
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

fn clean_email(value: Option<&str>) -> Result<String> {
    let Some(value) = value else {
        return Err(Error::invalid("邮箱不能为空"));
    };
    let email = value.trim();
    if email.is_empty()
        || !email.contains('@')
        || email.len() > 254
        || email.chars().any(char::is_whitespace)
    {
        return Err(Error::invalid("邮箱格式不正确"));
    }
    Ok(email.to_owned())
}

fn clean_password(value: Option<&str>) -> Result<String> {
    match value {
        None | Some("") => Ok(String::new()),
        Some(text) if text.len() > MAX_PASSWORD => Err(Error::invalid("密码格式不正确")),
        Some(text) => Ok(text.to_owned()),
    }
}

fn clean_secret(value: Option<&str>) -> Result<String> {
    match value {
        None | Some("") => Ok(String::new()),
        Some(text) => normalize_secret(text),
    }
}

fn clean_text(value: Option<&str>, maximum: usize) -> Result<String> {
    let Some(text) = value else {
        return Err(Error::invalid("账号资料格式不正确"));
    };
    if text.len() > maximum {
        return Err(Error::invalid("账号资料格式不正确"));
    }
    Ok(text.trim().to_owned())
}

fn clean_url(value: Option<&str>) -> Result<String> {
    let text = clean_text(value, 4096)?;
    if text.is_empty() {
        return Ok(text);
    }
    let remainder = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .ok_or_else(|| Error::invalid("兑换链接格式不正确"))?;
    let authority = remainder.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('?') {
        return Err(Error::invalid("兑换链接格式不正确"));
    }
    Ok(text)
}

fn base32_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'2'..=b'7' => Some(byte - b'2' + 26),
        _ => None,
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                output.push(((high << 4) | low) as u8);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn uri_secret(scheme: &str, remainder: &str) -> Result<String> {
    let invalid = || Error::invalid("2FA 密钥格式不正确");
    let remainder = remainder.split('#').next().unwrap_or("");
    let (address, query) = remainder.split_once('?').unwrap_or((remainder, ""));
    let (host, path) = address.split_once('/').unwrap_or((address, ""));
    let otpauth = scheme.eq_ignore_ascii_case("otpauth");
    if host.is_empty()
        || host.contains('@')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
        || (otpauth && !host.eq_ignore_ascii_case("totp"))
        || (!otpauth
            && !scheme.eq_ignore_ascii_case("http")
            && !scheme.eq_ignore_ascii_case("https"))
    {
        return Err(invalid());
    }
    let mut secret = None;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = key.to_ascii_lowercase();
        if key == "secret" || (!otpauth && matches!(key.as_str(), "key" | "seed" | "totp")) {
            if secret.is_some() || value.is_empty() {
                return Err(invalid());
            }
            secret = Some(value);
        }
        if otpauth {
            match key.as_str() {
                "digits" if value != "6" => {
                    return Err(Error::invalid("仅支持 6 位验证码"));
                }
                "period" if value != "30" => {
                    return Err(Error::invalid("仅支持 30 秒周期"));
                }
                "algorithm"
                    if !value.eq_ignore_ascii_case("SHA1")
                        && !value.eq_ignore_ascii_case("SHA-1") =>
                {
                    return Err(Error::invalid("仅支持 SHA-1"));
                }
                _ => {}
            }
        }
    }
    if let Some(value) = secret {
        return Ok(percent_decode(&value.replace('+', " ")));
    }
    if otpauth {
        return Err(invalid());
    }
    let (route, candidate) = path
        .trim_end_matches('/')
        .rsplit_once('/')
        .ok_or_else(invalid)?;
    // A plain page slug can satisfy Base32, so require an explicit OTP route.
    let route = route.rsplit('/').next().unwrap_or_default();
    if !["2fa", "totp", "otp", "tok"]
        .iter()
        .any(|name| route.eq_ignore_ascii_case(name))
    {
        return Err(invalid());
    }
    Ok(percent_decode(candidate))
}

/// Validate the Base32 pairing key from an authenticator or delivery link, or from plain text.
pub fn normalize_secret(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let material;
    let text = if let Some((scheme, remainder)) = raw.split_once("://") {
        material = uri_secret(scheme, remainder)?;
        &material
    } else {
        raw
    };
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .map(|character| character.to_ascii_uppercase())
        .collect();
    let cleaned = cleaned.trim_end_matches('=');
    if cleaned.is_empty() || !cleaned.bytes().all(|byte| base32_value(byte).is_some()) {
        return Err(Error::invalid("2FA 密钥不是有效的 Base32"));
    }
    if cleaned.len() < MIN_SECRET {
        return Err(Error::invalid("2FA 密钥太短"));
    }
    if cleaned.len() > MAX_SECRET {
        return Err(Error::invalid("2FA 密钥太长"));
    }
    if !matches!(cleaned.len() % 8, 0 | 2 | 4 | 5 | 7) {
        return Err(Error::invalid("2FA 密钥不是有效的 Base32"));
    }
    // RFC 4648 requires the low bits beyond the last complete byte to be zero.
    let padding_bits = (cleaned.len() * 5) % 8;
    let padding_mask = (1u8 << padding_bits) - 1;
    if !cleaned
        .bytes()
        .last()
        .and_then(base32_value)
        .is_some_and(|value| value & padding_mask == 0)
    {
        return Err(Error::invalid("2FA 密钥不是有效的 Base32"));
    }
    Ok(cleaned.to_owned())
}

#[test]
fn pairing_key_accepts_authenticator_delivery_and_plain_material() {
    let expected = "JBSWY3DPEHPK3PXP";
    assert_eq!(
        normalize_secret("OTPAUTHAAAAAAAAA").unwrap(),
        "OTPAUTHAAAAAAAAA"
    );
    for material in [
        "otpauth://totp/Example%3Aalice?secret=JBSWY3DP%20EHPK3PXP&digits=6&period=30",
        "https://cards.example.test/redeem?secret=jbswy3dp%2Dehpk3pxp&source=card#code",
        "https://cards.example.test/redeem?secret=jbswy3dp+ehpk3pxp",
        "https://cards.example.test/pair?totp=JBSWY3DPEHPK3PXP",
        "https://cards.example.test/vendor/2FA/jbswy3dp-ehpk3pxp/?source=card",
        " jbsw-y3dp ehpk 3pxp ",
    ] {
        assert_eq!(normalize_secret(material).unwrap(), expected);
    }
    for invalid in [
        "otpauth://hotp/Example?secret=JBSWY3DPEHPK3PXP",
        "otpauth://totp/Example?secret=JBSWY3DPEHPK3PXP&digits=8",
        "https://cards.example.test/?secret=INVALID&secret=JBSWY3DPEHPK3PXP",
        "https://JBSWY3DPEHPK3PXP",
        "https://example.test/accountdashboard",
        "https://example.test/profile/JBSWY3DPEHPK3PXP",
        "https://example.test/nototp/JBSWY3DPEHPK3PXP",
        "https://example.test/otp/help/accountdashboard",
    ] {
        assert!(normalize_secret(invalid).is_err());
    }
}

pub fn looks_like_secret(raw: &str) -> bool {
    normalize_secret(raw).is_ok()
}

#[derive(Debug)]
pub struct Vault {
    path: PathBuf,
    entries: BTreeMap<String, Entry>,
}

impl Vault {
    pub fn open(path: &Path) -> Result<Self> {
        let path = crate::atomic::assert_safe_path(path)?;
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path: path.to_path_buf(),
                    entries: BTreeMap::new(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        Self::from_encrypted_bytes(&path, &raw)
    }

    pub fn from_encrypted_bytes(path: &Path, raw: &[u8]) -> Result<Self> {
        let mut vault = Self {
            path: path.to_path_buf(),
            entries: BTreeMap::new(),
        };
        // A vault is always written as a DPAPI envelope. Refusing bare JSON
        // prevents a plaintext downgrade from seeding credentials in the open.
        let envelope = Json::parse_bytes(raw)
            .map_err(|_| Error::invalid("账号库内容无法识别，已保留原文件"))?;
        if envelope.get(crate::FORMAT_KEY).is_none() {
            return Err(Error::invalid("账号库未加密，已保留原文件"));
        }
        let plain = decode_credential_bytes(raw)?;
        let document = Json::parse_bytes(&plain)
            .map_err(|_| Error::invalid("账号库内容无法识别，已保留原文件"))?;
        if document.str_at("schema") != Some(SCHEMA) || document.int_at("version") != Some(VERSION)
        {
            return Err(Error::invalid("账号库版本不受支持"));
        }
        let Some(items) = document.get("accounts").and_then(Json::as_array) else {
            return Err(Error::invalid("账号库内容无法识别，已保留原文件"));
        };
        if items.len() > MAX_ENTRIES {
            return Err(Error::invalid("账号库内容无法识别，已保留原文件"));
        }
        for item in items {
            let entry = parse_entry(item)?;
            vault.entries.insert(entry.email.to_lowercase(), entry);
        }
        Ok(vault)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn emails(&self) -> Vec<String> {
        self.entries
            .values()
            .map(|entry| entry.email.clone())
            .collect()
    }

    pub fn get(&self, email: &str) -> Option<&Entry> {
        self.entries.get(&email.trim().to_lowercase())
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    /// Roster projection without password or secret material.
    pub fn public(&self) -> Json {
        Json::Array(self.entries().map(Entry::public).collect())
    }

    fn save(&self) -> Result<()> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(Error::invalid("账号库条目过多"));
        }
        let document = Json::object([
            ("schema", Json::from(SCHEMA)),
            ("version", Json::Int(VERSION)),
            (
                "accounts",
                Json::Array(self.entries.values().map(Entry::to_json).collect()),
            ),
        ]);
        let plain = document.to_bytes()?;
        write_credential_bytes(&self.path, &plain, None)
    }

    pub fn put(&mut self, email: Option<&str>, input: PutInput) -> Result<Entry> {
        let previous = self.entries.clone();
        let result = self
            .stage(email, input)
            .and_then(|entry| self.save().map(|_| entry));
        if result.is_err() {
            self.entries = previous;
        }
        result
    }

    pub fn put_many(&mut self, changes: Vec<(String, PutInput)>) -> Result<()> {
        let previous = self.entries.clone();
        let result = changes
            .into_iter()
            .try_for_each(|(email, input)| self.stage(Some(&email), input).map(|_| ()))
            .and_then(|_| self.save());
        if result.is_err() {
            self.entries = previous;
        }
        result
    }

    fn stage(&mut self, email: Option<&str>, input: PutInput) -> Result<Entry> {
        let clean_email = clean_email(email)?;
        let key = clean_email.to_lowercase();
        let current = self.entries.get(&key).cloned();
        if input.create_only && current.is_some() {
            return Err(Error::invalid("这个邮箱已有登录资料"));
        }
        let base = current.clone().unwrap_or_else(|| Entry {
            email: clean_email.clone(),
            password: String::new(),
            secret: String::new(),
            exchange_code: String::new(),
            exchange_url: String::new(),
            recovery_codes: String::new(),
            secret_source: "imported".to_owned(),
            migrated_at: 0.0,
            label: String::new(),
            added_at: 0.0,
            last_login_at: 0.0,
            last_result: String::new(),
        });
        let password = match input.password.as_deref() {
            None => base.password.clone(),
            Some(value) => clean_password(Some(value))?,
        };
        let secret = match input.secret.as_deref() {
            None => base.secret.clone(),
            Some(value) => clean_secret(Some(value))?,
        };
        let label = match input.label.as_deref() {
            None => base.label.clone(),
            Some(value) => value.chars().take(MAX_LABEL).collect(),
        };
        let changed = secret != base.secret;
        let source = match input.secret_source.as_deref() {
            Some(value) => value.to_owned(),
            None if changed => "imported".to_owned(),
            None => base.secret_source.clone(),
        };
        if !matches!(source.as_str(), "imported" | "enrolled") {
            return Err(Error::invalid("2FA 来源不正确"));
        }
        let exchange_code = match input.exchange_code.as_deref() {
            None => base.exchange_code.clone(),
            Some(value) => clean_text(Some(value), 4096)?,
        };
        let exchange_url = match input.exchange_url.as_deref() {
            None => base.exchange_url.clone(),
            Some(value) => clean_url(Some(value))?,
        };
        let recovery_codes = match input.recovery_codes.as_deref() {
            None => base.recovery_codes.clone(),
            Some(value) => clean_text(Some(value), 16384)?,
        };
        let migrated_at = match input.migrated_at {
            Some(value) => value,
            None if changed => 0.0,
            None => base.migrated_at,
        };
        let now = now_seconds();
        let entry = Entry {
            email: clean_email,
            password: password.clone(),
            secret,
            exchange_code,
            exchange_url,
            recovery_codes,
            secret_source: source,
            migrated_at,
            label,
            added_at: current.as_ref().map_or(now, |entry| entry.added_at),
            last_login_at: current.as_ref().map_or(0.0, |entry| entry.last_login_at),
            last_result: if changed || password != base.password {
                String::new()
            } else {
                base.last_result.clone()
            },
        };
        self.entries.insert(key.clone(), entry.clone());
        Ok(entry)
    }

    pub fn forget(&mut self, email: &str) -> Result<bool> {
        let key = email.trim().to_lowercase();
        let Some(current) = self.entries.remove(&key) else {
            return Ok(false);
        };
        if let Err(error) = self.save() {
            self.entries.insert(key, current);
            return Err(error);
        }
        Ok(true)
    }

    pub fn record_login(&mut self, email: &str, result: &str) -> Result<Option<Entry>> {
        let key = email.trim().to_lowercase();
        let Some(current) = self.entries.get(&key).cloned() else {
            return Ok(None);
        };
        let mut updated = current.clone();
        updated.last_login_at = now_seconds();
        updated.last_result = if RESULTS.contains(&result) {
            result.to_owned()
        } else {
            "stopped".to_owned()
        };
        self.entries.insert(key.clone(), updated.clone());
        if let Err(error) = self.save() {
            self.entries.insert(key, current);
            return Err(error);
        }
        Ok(Some(updated))
    }
}

fn parse_entry(item: &Json) -> Result<Entry> {
    if !matches!(item, Json::Object(_)) {
        return Err(Error::invalid("账号库内容无法识别，已保留原文件"));
    }
    let email = clean_email(item.str_at("email"))?;
    let password = clean_password(item.str_at("password"))?;
    // Keep malformed legacy material intact when saving unrelated entries.
    // Code generation validates it separately, and new writes still validate it.
    let raw_secret = item.str_at("secret").unwrap_or_default();
    let secret = clean_secret(Some(raw_secret)).unwrap_or_else(|_| raw_secret.to_owned());
    let exchange_code = clean_text(Some(item.str_at("exchange_code").unwrap_or("")), 4096)?;
    let exchange_url = clean_url(Some(item.str_at("exchange_url").unwrap_or("")))?;
    let recovery_codes = clean_text(Some(item.str_at("recovery_codes").unwrap_or("")), 16384)?;
    let secret_source = if item.str_at("secret_source") == Some("enrolled") {
        "enrolled".to_owned()
    } else {
        "imported".to_owned()
    };
    let label: String = item
        .str_at("label")
        .unwrap_or("")
        .chars()
        .take(MAX_LABEL)
        .collect();
    Ok(Entry {
        email,
        password,
        secret,
        exchange_code,
        exchange_url,
        recovery_codes,
        secret_source,
        migrated_at: item.number_at("migrated_at").unwrap_or(0.0),
        label,
        added_at: item.number_at("added_at").unwrap_or(0.0),
        last_login_at: item.number_at("last_login_at").unwrap_or(0.0),
        last_result: item.string_or("last_result", ""),
    })
}

/// Decode a Base32 TOTP secret after validating its length and padding bits.
pub fn decode_secret(secret: &str) -> Result<Vec<u8>> {
    let normalized = normalize_secret(secret)?;
    let bytes = normalized.as_bytes();
    let mut bits = 0u32;
    let mut accumulator = 0u32;
    let mut output = Vec::new();
    for &byte in bytes {
        let value =
            base32_value(byte).ok_or_else(|| Error::invalid("2FA 密钥不是有效的 Base32"))?;
        accumulator = (accumulator << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            output.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    if output.is_empty() {
        return Err(Error::invalid("2FA 密钥不是有效的 Base32"));
    }
    Ok(output)
}
