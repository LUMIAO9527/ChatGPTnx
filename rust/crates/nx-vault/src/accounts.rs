//! Account roster (`accounts.txt`) and encrypted snapshot compatibility.
use crate::atomic::{assert_safe_path, atomic_replace};
use crate::credential::{identity, read_credential_bytes, write_credential_bytes};
use crate::error::{Error, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_COMMENT: &str = "# 行序 = 面板顺序 = 全局热键序号；不要放入凭据。";

pub fn safe_email(email: &str) -> Result<()> {
    if email.is_empty() || email.len() > 200 {
        return Err(Error::invalid("账号标识不合法"));
    }
    let mut parts = email.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return Err(Error::invalid("账号标识不合法"));
    }
    let local_ok = local
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
    let domain_ok = domain
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    if !local_ok || !domain_ok {
        return Err(Error::invalid("账号标识不合法"));
    }
    Ok(())
}

fn strip_bom(raw: &[u8]) -> &[u8] {
    raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw)
}

pub fn read_accounts(path: &Path) -> Result<Vec<String>> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    parse_accounts(&raw)
}

pub fn parse_accounts(raw: &[u8]) -> Result<Vec<String>> {
    let text =
        std::str::from_utf8(strip_bom(raw)).map_err(|_| Error::invalid("账号清单编码不正确"))?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for line in text.lines() {
        let row = line.trim();
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        safe_email(row)?;
        let folded = row.to_lowercase();
        if seen.insert(folded) {
            result.push(row.to_owned());
        }
    }
    Ok(result)
}

pub fn order_bytes(path: &Path, emails: &[String]) -> Result<Vec<u8>> {
    for email in emails {
        safe_email(email)?;
    }
    let comments: Vec<String> = match fs::read(path) {
        Ok(raw) => std::str::from_utf8(strip_bom(&raw))
            .map_err(|_| Error::invalid("账号清单编码不正确"))?
            .lines()
            .filter(|line| line.trim().starts_with('#'))
            .map(str::to_owned)
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            vec![DEFAULT_COMMENT.to_owned()]
        }
        Err(error) => return Err(error.into()),
    };
    let mut lines = comments;
    lines.extend(emails.iter().cloned());
    Ok((lines.join("\n") + "\n").into_bytes())
}

pub fn write_accounts(path: &Path, emails: &[String]) -> Result<()> {
    let bytes = order_bytes(path, emails)?;
    atomic_replace(path, &bytes, true)
}

pub fn append_account(path: &Path, email: &str) -> Result<()> {
    safe_email(email)?;
    let mut emails = read_accounts(path)?;
    if !emails
        .iter()
        .any(|item| item.to_lowercase() == email.to_lowercase())
    {
        emails.push(email.to_owned());
        write_accounts(path, &emails)?;
    }
    Ok(())
}

pub fn snapshot_path(snapshots: &Path, email: &str) -> Result<PathBuf> {
    safe_email(email)?;
    Ok(snapshots.join(format!("{email}.json")))
}

pub fn read_snapshot(snapshots: &Path, email: &str) -> Result<Vec<u8>> {
    read_credential_bytes(&snapshot_path(snapshots, email)?)
}

pub fn write_snapshot(snapshots: &Path, email: &str, plaintext: &[u8]) -> Result<()> {
    write_credential_bytes(&snapshot_path(snapshots, email)?, plaintext, None)
}

/// Match the live `auth.json` identity against the roster and its snapshots.
pub fn current_account(snapshots: &Path, auth: &Path, accounts: &[String]) -> Option<String> {
    let (email, account_id) = identity(auth)?;
    let email = email?;
    let folded = email.to_lowercase();
    for item in accounts {
        if item.to_lowercase() != folded {
            continue;
        }
        let snapshot = snapshot_path(snapshots, item).ok()?;
        let (snap_email, snap_id) = identity(&snapshot)?;
        if account_id.is_some() && snap_id.is_some() && account_id != snap_id {
            continue;
        }
        if snap_email.is_some_and(|value| value.to_lowercase() != folded) {
            continue;
        }
        return Some(item.clone());
    }
    None
}

/// Read-only check that rejects links/reparse points before any credential I/O.
pub fn safe_path(path: &Path) -> Result<PathBuf> {
    assert_safe_path(path)
}
