use super::{error_result, Json, Service, Store, PRODUCT_VERSION};
use nx_vault::atomic;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const LOG_NAME: &str = "quota-refresh.jsonl";
const READ_LIMIT: u64 = 64 * 1024;
const LOG_LIMIT: u64 = 256 * 1024;
const MODES: &[&str] = &[
    "direct",
    "env_proxy",
    "system_proxy",
    "auto_proxy",
    "direct_fallback",
];
static LOG: Mutex<()> = Mutex::new(());

fn safe_row(row: &Json) -> Option<Json> {
    let mut out = Json::Object(Vec::new());
    for key in ["account", "round", "attempt", "elapsed_ms", "timestamp"] {
        let value = row.int_at(key).or_else(|| {
            // Older refresh logs serialized the anonymized account number as a float.
            let number = row.number_at(key)?;
            (key == "account" && (1.0..=65535.0).contains(&number) && number.fract() == 0.0)
                .then_some(number as i64)
        });
        if let Some(value) = value.filter(|&number| number >= 0) {
            out.set(key, value.into());
        }
    }
    for key in [
        "request_sent",
        "retained_snapshot",
        "recovering",
        "policy_shortcut",
    ] {
        if let Some(value) = row.bool_at(key) {
            out.set(key, value.into());
        }
    }
    for (key, allowed) in [
        ("tier", &["active", "next_up", "pool"][..]),
        (
            "trigger",
            &[
                "initial",
                "wake",
                "panel",
                "manual",
                "manual_all",
                "manual_one",
                "manual_pool",
                "credentials_changed",
                "near_limit",
                "fallback",
                "periodic",
                "details",
                "relay_preflight",
                "promoted",
                "reset",
                "startup",
                "switch",
                "switch_pool",
                "candidate",
                "window_reset",
            ][..],
        ),
        (
            "phase",
            &[
                "quota",
                "delivery",
                "profile",
                "oauth_refresh",
                "reset_credits",
                "reset_consume",
                "subscription",
                "usage",
                "preflight",
                "policy",
                "credentials",
            ][..],
        ),
        ("proxy_mode", MODES),
        (
            "result",
            &[
                "ok",
                "network",
                "timeout",
                "tls_certificate",
                "reauth_required",
                "missing_snapshot",
                "credential_unreadable",
                "identity_mismatch",
                "schema",
                "cancelled",
                "response_too_large",
                "query_policy_unavailable",
                "deferred",
                "unexpected",
                "reset_uncertain",
                "connection_failed",
            ][..],
        ),
        (
            "transport_error",
            &[
                "timeout",
                "dns",
                "tls",
                "tls_certificate",
                "connection_error",
                "connection_refused",
                "connection_reset",
                "connection_closed",
                "incomplete_response",
                "http_protocol",
                "cancelled",
            ][..],
        ),
    ] {
        if let Some(value) = row.str_at(key).filter(|value| allowed.contains(value)) {
            out.set(key, value.into());
        }
    }
    if let Some(status) = row
        .int_at("result")
        .filter(|status| (100..=599).contains(status))
    {
        out.set("result", status.into());
    }
    (out.get("phase").is_some() && out.get("result").is_some()).then_some(out)
}

pub(crate) fn append(store: &Store, row: &Json) {
    let Some(row) = safe_row(row) else { return };
    let Ok(line) = row.to_compact() else { return };
    let _guard = LOG.lock().unwrap_or_else(|error| error.into_inner());
    let path = store.data_dir().join(LOG_NAME);
    if atomic::assert_safe_path(&path).is_err() {
        return;
    }
    if fs::metadata(&path).is_ok_and(|info| info.len() >= LOG_LIMIT) {
        let previous = path.with_extension("jsonl.1");
        if atomic::assert_safe_path(&previous).is_err() {
            return;
        }
        let _ = fs::remove_file(&previous);
        if fs::rename(&path, previous).is_err() {
            return;
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        if atomic::checked_metadata(&file).is_ok() {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn read_tail(path: &Path) -> Vec<Json> {
    let read = || -> Option<Vec<Json>> {
        let mut file = File::open(atomic::assert_safe_path(path).ok()?).ok()?;
        let size = atomic::checked_metadata(&file).ok()?.len();
        let start = size.saturating_sub(READ_LIMIT);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new();
        file.take(READ_LIMIT).read_to_end(&mut bytes).ok()?;
        let mut lines = bytes.split_inclusive(|&byte| byte == b'\n');
        if start > 0 {
            lines.next();
        }
        Some(
            lines
                .filter(|line| line.ends_with(b"\n") && line.len() <= 4096)
                .filter_map(|line| safe_row(&Json::parse_bytes(line).ok()?))
                .collect(),
        )
    };
    read().unwrap_or_default()
}

fn export(store: &Store, now: i64) -> Option<PathBuf> {
    let mut recent = {
        let _guard = LOG.lock().unwrap_or_else(|error| error.into_inner());
        let log = store.data_dir().join(LOG_NAME);
        let mut rows = read_tail(&log.with_extension("jsonl.1"));
        rows.extend(read_tail(&log));
        rows
    };
    recent.drain(..recent.len().saturating_sub(50));
    let detect = |host| nx_providers::proxy::detect("https", host, 443).mode.label();
    let value = Json::object([
        ("version", PRODUCT_VERSION.into()),
        ("generated_at", now.into()),
        (
            "proxy_detection",
            Json::object([
                ("quota", detect("chatgpt.com").into()),
                ("token_refresh", detect("auth.openai.com").into()),
            ]),
        ),
        ("quota_refresh", Json::Array(recent)),
    ]);
    let path = store
        .data_dir()
        .join("diagnostics")
        .join("chatgptnx-diagnostics.json");
    atomic::atomic_replace(&path, value.to_pretty().ok()?.as_bytes(), true).ok()?;
    Some(path)
}

impl Service {
    pub(super) fn export_diagnostics(&self) -> Json {
        let Some(store) = self.store.as_ref().or(self.unreadable_store.as_ref()) else {
            return error_result("无法找到程序数据目录");
        };
        let Some(path) = export(store, self.ports.clock.now_unix()) else {
            return error_result("诊断日志保存失败");
        };
        if self
            .ports
            .process
            .copy_text(&path.to_string_lossy())
            .is_ok()
        {
            return Json::object([("ok", true.into()), ("copied", true.into())]);
        }
        #[cfg(windows)]
        if std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn()
            .is_ok()
        {
            return Json::object([("ok", true.into()), ("opened", true.into())]);
        }
        Json::object([
            ("ok", true.into()),
            ("path", path.to_string_lossy().as_ref().into()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_rebuilds_rows_from_an_allowlist() {
        let root = std::env::temp_dir().join(format!(
            "nx-diag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::new(&root, root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        fs::write(store.data_dir().join(LOG_NAME), concat!(
                "{\"phase\":\"quota\",\"result\":\"ok\",\"proxy_mode\":\"direct_fallback\",\"account\":1.0,",
            "\"email\":\"private@example.com\",\"password\":\"my-secret\",\"Authorization\":\"Bearer private-token\",",
            "\"transport_error\":\"http://user:secret@localhost\",\"trigger\":\"private@example.com\",",
            "\"request\":{\"auth.json\":\"sensitive body\"}}\n",
            "{\"phase\":\"sensitive body\",\"result\":\"ok\"}\n"
        )).unwrap();
        let path = export(&store, 42).unwrap();
        let text = fs::read_to_string(path).unwrap();
        let data = Json::parse_bytes(text.as_bytes()).unwrap();
        let rows = data.get("quota_refresh").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str_at("proxy_mode"), Some("direct_fallback"));
        assert_eq!(rows[0].int_at("account"), Some(1));
        for forbidden in [
            "@",
            "password",
            "Authorization",
            "private-token",
            "secret",
            "sensitive body",
            "auth.json",
            "state.json",
            "vault.json",
            "accounts.txt",
        ] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
