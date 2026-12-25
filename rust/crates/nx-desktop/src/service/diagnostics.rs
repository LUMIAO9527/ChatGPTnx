use super::{error_result, Json, Service, Store, PRODUCT_VERSION};
use nx_vault::atomic;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};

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
        let upper = match key {
            "timestamp" => 253_402_300_799,
            "elapsed_ms" => 600_000,
            _ => 65_535,
        };
        if let Some(value) = value.filter(|&number| (0..=upper).contains(&number)) {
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

pub(super) type ExportJob = mpsc::Receiver<Option<PathBuf>>;

fn environment(store: &Store) -> Json {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_ref().and_then(|path| path.parent());
    let same = exe_dir
        .and_then(|dir| Some(fs::canonicalize(dir).ok()? == fs::canonicalize(store.root()).ok()?));
    let exists = |path: &Path| atomic::assert_safe_path(path).is_ok_and(|path| path.is_file());
    let dir = store.data_dir();
    Json::object([
        ("os", os_version()),
        ("exe_directory_known", exe_dir.is_some().into()),
        ("root_is_exe_directory", same.map_or(Json::Null, Json::from)),
        (
            "exe_location_marker",
            exe_dir
                .is_some_and(|dir| exists(&dir.join(crate::lifecycle::LOCATION_MARKER)))
                .into(),
        ),
        (
            "data_location_marker",
            exists(&store.root().join(crate::lifecycle::LOCATION_MARKER)).into(),
        ),
        (
            "home_override_present",
            std::env::var_os("CHATGPTNX_HOME")
                .is_some_and(|home| !home.is_empty())
                .into(),
        ),
        ("data_exists", dir.is_dir().into()),
        ("data_readable", fs::read_dir(dir).is_ok().into()),
        ("data_writable", directory_writable(dir)),
        (
            "files",
            Json::object([
                ("account_list", exists(store.order_path()).into()),
                ("state", exists(&store.state_path()).into()),
                ("vault", exists(&store.vault_path()).into()),
                ("live_credential", exists(store.auth_path()).into()),
                ("refresh_log", exists(&dir.join(LOG_NAME)).into()),
                (
                    "provider_index",
                    exists(&dir.join("provider-accounts.json")).into(),
                ),
                ("snapshot_directory", store.snapshots_dir().is_dir().into()),
            ]),
        ),
    ])
}

#[cfg(windows)]
fn directory_writable(path: &Path) -> Json {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_ADD_FILE: u32 = 2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    atomic::assert_safe_path(path)
        .is_ok_and(|path| {
            OpenOptions::new()
                .access_mode(FILE_ADD_FILE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .is_ok()
        })
        .into()
}

#[cfg(not(windows))]
fn directory_writable(_: &Path) -> Json {
    Json::Null
}

#[cfg(windows)]
fn os_version() -> Json {
    #[repr(C)]
    struct Version {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(version: *mut Version) -> i32;
    }
    let mut version = Version {
        size: std::mem::size_of::<Version>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // SAFETY: `version` has the documented layout and carries its buffer length.
    let ok = unsafe { RtlGetVersion(&mut version) } == 0;
    Json::object([
        ("name", "windows".into()),
        (
            "major",
            if ok {
                i64::from(version.major).into()
            } else {
                Json::Null
            },
        ),
        (
            "minor",
            if ok {
                i64::from(version.minor).into()
            } else {
                Json::Null
            },
        ),
        (
            "build",
            if ok {
                i64::from(version.build).into()
            } else {
                Json::Null
            },
        ),
    ])
}

#[cfg(not(windows))]
fn os_version() -> Json {
    Json::object([("name", std::env::consts::OS.into())])
}

fn tokens(document: &Json, now: i64) -> Json {
    Json::object(["access_token", "refresh_token", "id_token"].map(|key| {
        let token = document
            .get_path(&["tokens", key])
            .and_then(Json::as_str)
            .filter(|token| !token.is_empty());
        let expiry = token.and_then(|token| {
            let piece = token.split('.').nth(1)?;
            let payload = nx_vault::base64::decode_url(piece).ok()?;
            let expiry = Json::parse_bytes(&payload).ok()?.int_at("exp")?;
            (0..=253_402_300_799).contains(&expiry).then_some(expiry)
        });
        (
            key,
            Json::object([
                ("present", token.is_some().into()),
                (
                    "expired",
                    expiry.map_or(Json::Null, |expiry| (expiry <= now).into()),
                ),
                (
                    "remaining_seconds",
                    expiry.map_or(Json::Null, |expiry| {
                        expiry.saturating_sub(now).max(0).into()
                    }),
                ),
            ]),
        )
    }))
}

fn read_snapshot_bytes(path: &Path) -> Option<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let file = File::open(path).ok()?;
    if atomic::checked_metadata(&file).ok()?.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= LIMIT).then_some(bytes)
}

fn account_health(
    store: &Store,
    quota: Option<&crate::quota_net::QuotaState>,
    live: &HashMap<String, Json>,
    now: i64,
) -> (Json, Json) {
    let accounts = store.read_accounts();
    let readable = accounts.is_ok();
    let current = store.current_account();
    let state = nx_vault::settings::read_state(&store.state_path()).ok();
    let cache = state
        .as_ref()
        .and_then(|state| state.get_path(&["cache", "accounts"]))
        .and_then(Json::as_array)
        .unwrap_or_default();
    let mut ids = Vec::new();
    let mut rows: Vec<_> = accounts
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(index, email)| {
            let is_current = current.as_deref() == Some(email.as_str());
            let snapshot_path = store
                .snapshot_path(&email)
                .ok()
                .and_then(|path| atomic::assert_safe_path(&path).ok());
            let exists = snapshot_path.as_ref().is_some_and(|path| path.is_file());
            let raw = snapshot_path.as_deref().and_then(read_snapshot_bytes);
            let protected = raw
                .as_ref()
                .and_then(|raw| Json::parse_bytes(raw).ok())
                .is_some_and(|doc| doc.get(nx_vault::credential::FORMAT_KEY).is_some());
            let decoded = raw
                .as_ref()
                .and_then(|raw| nx_vault::credential::decode_credential_bytes(raw).ok());
            let credential = if is_current {
                store.read_live_raw().ok()
            } else {
                decoded.clone()
            };
            let fingerprint = credential
                .as_deref()
                .and_then(|raw| crate::vault_store::credential_fingerprint(raw).ok());
            let quota_row = super::operations::usage::cached_quota(
                store,
                cache,
                live.get(&email),
                &email,
                is_current,
            );
            ids.push((email, fingerprint));
            let document = decoded
                .as_deref()
                .and_then(|raw| Json::parse_bytes(raw).ok());
            Json::object([
                ("account", format!("#{}", index + 1).into()),
                ("current", is_current.into()),
                ("snapshot_exists", exists.into()),
                ("snapshot_readable", raw.is_some().into()),
                ("snapshot_protected", protected.into()),
                (
                    "snapshot_dpapi_ok",
                    if protected {
                        decoded.is_some().into()
                    } else {
                        Json::Null
                    },
                ),
                (
                    "snapshot_tokens",
                    document
                        .as_ref()
                        .map_or(Json::Null, |document| tokens(document, now)),
                ),
                ("cache_hit", quota_row.is_some().into()),
                (
                    "cache_ok",
                    quota_row
                        .as_ref()
                        .and_then(|row| row.bool_at("ok"))
                        .map_or(Json::Null, Json::from),
                ),
                (
                    "cache_has_windows",
                    quota_row
                        .as_ref()
                        .and_then(|row| row.get("windows"))
                        .and_then(Json::as_array)
                        .is_some_and(|rows| !rows.is_empty())
                        .into(),
                ),
            ])
        })
        .collect();
    let (policy, statuses) = if let Some(quota) = quota {
        crate::quota_net::diagnostic_policy(quota, now, &ids)
    } else {
        let fallback = crate::quota_net::QuotaState::new(store.clone());
        crate::quota_net::diagnostic_policy(&fallback, now, &ids)
    };
    for (row, policy) in rows.iter_mut().zip(statuses) {
        row.set("policy", policy);
    }
    (
        Json::object([
            ("list_readable", readable.into()),
            ("count", (rows.len() as i64).into()),
            ("items", Json::Array(rows)),
        ]),
        policy,
    )
}

fn export(
    store: &Store,
    now: i64,
    quota: Option<&crate::quota_net::QuotaState>,
    live: &HashMap<String, Json>,
    mut components: Json,
    network: impl FnOnce() -> Json,
) -> Option<PathBuf> {
    let mut recent = {
        let _guard = LOG.lock().unwrap_or_else(|error| error.into_inner());
        let log = store.data_dir().join(LOG_NAME);
        let mut rows = read_tail(&log.with_extension("jsonl.1"));
        rows.extend(read_tail(&log));
        rows
    };
    recent.drain(..recent.len().saturating_sub(50));
    for row in &mut recent {
        let duration = row.get("elapsed_ms").cloned().unwrap_or(Json::Null);
        let policy = row.get("policy_shortcut").cloned().unwrap_or(Json::Null);
        let error = row
            .get("transport_error")
            .cloned()
            .or_else(|| {
                if row.int_at("result").is_some_and(|status| status >= 400) {
                    Some("http".into())
                } else {
                    row.str_at("result")
                        .filter(|&result| result != "ok")
                        .map(Json::from)
                }
            })
            .unwrap_or(Json::Null);
        row.set("duration_ms", duration);
        row.set("policy_short_circuit", policy);
        row.set("error_kind", error);
        for key in ["request_sent", "proxy_mode"] {
            if row.get(key).is_none() {
                row.set(key, Json::Null);
            }
        }
    }
    let (accounts, policy) = account_health(store, quota, live, now);
    let view = crate::webview_host::DynamicWebView2Loader::default().probe();
    components.set(
        "webview2",
        Json::object([
            (
                "panel_visible",
                components.bool_at("panel_visible").unwrap_or(false).into(),
            ),
            ("loader_present", view.loader_present.into()),
            ("entrypoint_present", view.entrypoint_present.into()),
            ("runtime_present", view.runtime_present.into()),
        ]),
    );
    components.remove("panel_visible");
    let value = Json::object([
        ("schema_version", 3.into()),
        ("version", PRODUCT_VERSION.into()),
        ("generated_at", now.into()),
        ("environment", environment(store)),
        ("accounts", accounts),
        ("network", network()),
        ("query_policy", policy),
        ("components", components),
        ("quota_refresh", Json::Array(recent)),
    ]);
    let report_path = Path::new("diagnostics").join("chatgptnx-diagnostics.json");
    let path = store.data_dir().join(&report_path);
    let report = value.to_pretty().ok()?;
    if atomic::atomic_replace(&path, report.as_bytes(), true).is_ok() {
        return Some(path);
    }
    // Private writes harden the immediate parent, so keep it below the program root.
    let fallback = store.root().join(report_path);
    atomic::atomic_replace(&fallback, report.as_bytes(), true).ok()?;
    Some(fallback)
}

impl Service {
    pub(super) fn export_diagnostics(&mut self, poll: bool) -> Json {
        let pending = || Json::object([("ok", true.into()), ("pending", true.into())]);
        if !poll {
            if self.diagnostics_job.is_some() {
                return pending();
            }
            let Some(store) = self
                .store
                .as_ref()
                .or(self.unreadable_store.as_ref())
                .cloned()
            else {
                return error_result("无法找到程序数据目录");
            };
            let now = self.ports.clock.now_unix();
            let quota = self.quota_state.clone();
            let live = self.quota_results.clone();
            let components = self.diagnostic_components();
            let (sender, receiver) = mpsc::channel();
            let result = std::thread::Builder::new()
                .name("nx-diagnostics".into())
                .spawn(move || {
                    let _ = sender.send(export(
                        &store,
                        now,
                        quota.as_deref(),
                        &live,
                        components,
                        network_report,
                    ));
                });
            if result.is_err() {
                return error_result("体检报告无法启动");
            }
            self.diagnostics_job = Some(receiver);
            return pending();
        }
        let Some(job) = &self.diagnostics_job else {
            return error_result("体检报告尚未启动");
        };
        let result = match job.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return pending(),
            result => result,
        };
        self.diagnostics_job = None;
        let Ok(Some(path)) = result else {
            return error_result("体检报告保存失败");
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
        Json::object([("ok", true.into())])
    }

    fn diagnostic_components(&self) -> Json {
        #[cfg(windows)]
        let relay_ready = self
            .relay_task
            .as_ref()
            .is_some_and(|link| link.client.is_ready());
        #[cfg(not(windows))]
        let relay_ready = false;
        Json::object([
            (
                "relay",
                Json::object([
                    ("enabled", self.mobile_enabled.into()),
                    ("configured", (!self.mobile_relay.is_empty()).into()),
                    ("registered", self.relay_identity.is_some().into()),
                    ("connected", relay_ready.into()),
                ]),
            ),
            ("panel_visible", self.panel_focus_visible.into()),
            (
                "providers",
                self.provider_billing
                    .as_ref()
                    .map_or(Json::Null, |billing| billing.diagnostic_summary()),
            ),
        ])
    }
}

#[cfg(windows)]
use nx_providers::proxy::network_report;
#[cfg(not(windows))]
fn network_report() -> Json {
    Json::object([("status", "unsupported_platform".into())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn dacl_snapshot(path: &Path) -> (u32, Vec<u64>) {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;

        const DACL_SECURITY_INFORMATION: u32 = 4;
        #[link(name = "advapi32")]
        extern "system" {
            fn GetFileSecurityW(
                file: *const u16,
                info: u32,
                descriptor: *mut c_void,
                length: u32,
                needed: *mut u32,
            ) -> i32;
        }

        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut needed = 0u32;
        // SAFETY: the path is NUL-terminated and the null buffer queries the required size.
        unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                null_mut(),
                0,
                &mut needed,
            )
        };
        assert!(needed > 0);
        let mut descriptor = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: the aligned buffer has space for the requested DACL and descriptor flags.
        let ok = unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
        (needed, descriptor)
    }

    #[cfg(windows)]
    #[test]
    fn export_fallback_preserves_program_root_dacl() {
        let root =
            std::env::temp_dir().join(format!("nx-diag-fallback-{}", nx_vault::random_hex(12)));
        fs::create_dir(&root).unwrap();
        let store = Store::new(&root, root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        // A regular file at the primary directory forces the backup path.
        let blocked = store.data_dir().join("diagnostics");
        fs::write(&blocked, b"fixture").unwrap();
        let before = dacl_snapshot(&root);
        let exported = export(
            &store,
            42,
            None,
            &HashMap::new(),
            Json::Object(Vec::new()),
            || Json::Null,
        );
        let after = dacl_snapshot(&root);
        let report = exported.as_ref().map(fs::read_to_string);
        let primary = fs::read(&blocked).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(
            before == after,
            "fallback export changed the program root DACL"
        );
        assert_eq!(
            exported,
            Some(root.join("diagnostics").join("chatgptnx-diagnostics.json"))
        );
        assert_eq!(primary, b"fixture");
        let report = Json::parse(&report.unwrap().unwrap()).unwrap();
        assert_eq!(report.int_at("generated_at"), Some(42));
    }

    #[cfg(windows)]
    #[test]
    fn exported_report_never_contains_proxy_hosts_or_credentials() {
        let root = std::env::temp_dir().join(format!(
            "nx-diag-proxy-alice-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let store = Store::new(&root, root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let vars = [
            ("USERNAME".into(), "alice".into()),
            (
                "HTTP_PROXY".into(),
                "http://alice-pc.proxy.invalid:8080".into(),
            ),
            (
                "HTTPS_PROXY".into(),
                "https://proxy-login:proxy-password@dns-shaped-secret.proxy.invalid:9443".into(),
            ),
            ("NO_PROXY".into(), "alice-pc.proxy.invalid".into()),
        ];
        let path = export(
            &store,
            42,
            None,
            &HashMap::new(),
            Json::Object(Vec::new()),
            || nx_providers::proxy::network_report_fixture(&vars),
        )
        .unwrap();
        let text = fs::read_to_string(path).unwrap();
        fs::remove_dir_all(root).unwrap();
        let report = Json::parse_bytes(text.as_bytes()).unwrap();
        assert_eq!(report.int_at("schema_version"), Some(3));
        assert_eq!(
            report
                .get_path(&["network", "probe", "effective", "status"])
                .and_then(Json::as_str),
            Some("unavailable")
        );
        let env = report
            .get_path(&["network", "environment", "HTTP_PROXY", "endpoint"])
            .unwrap();
        assert_eq!(env.str_at("source"), Some("environment"));
        assert_eq!(env.str_at("host_kind"), Some("remote_host"));
        assert_eq!(env.int_at("port"), Some(8080));
        assert_eq!(env.bool_at("has_auth"), Some(false));
        let effective = report
            .get_path(&["network", "effective_routes", "chatgpt.com", "endpoint"])
            .unwrap();
        assert_eq!(effective.str_at("scheme"), Some("https"));
        assert_eq!(effective.int_at("port"), Some(9443));
        assert_eq!(effective.bool_at("has_auth"), Some(true));
        assert_eq!(effective.bool_at("pac_configured"), Some(false));
        for forbidden in [
            "alice",
            "alice-pc.proxy.invalid",
            "dns-shaped-secret.proxy.invalid",
            "proxy-login",
            "proxy-password",
            "://",
        ] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn export_rebuilds_rows_from_an_allowlist() {
        let root = std::env::temp_dir().join(format!(
            "nx-diag-PrivateWindowsUser-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::new(&root, root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let email = "private@example.com";
        nx_vault::accounts::write_accounts(store.order_path(), &[email.into()]).unwrap();
        let claims =
            nx_vault::base64::encode_url_nopad(br#"{"email":"private@example.com","exp":40}"#);
        let jwt = format!("eyJhbGciOiJub25lIn0.{claims}.fixture-signature");
        let credential = Json::object([(
            "tokens",
            Json::object([
                ("id_token", jwt.as_str().into()),
                ("account_id", "fixture-workspace".into()),
                ("access_token", jwt.as_str().into()),
                ("refresh_token", "sk-refresh-secret".into()),
            ]),
        )])
        .to_bytes()
        .unwrap();
        store.write_snapshot(email, &credential).unwrap();
        let policy_key = nx_vault::sha256::digest_hex(format!("query:{email}").as_bytes());
        let fingerprint = crate::vault_store::credential_fingerprint(&credential).unwrap();
        let policy = Json::object([
            ("version", 1.into()),
            (
                "accounts",
                Json::object([(
                    policy_key.as_str(),
                    Json::object([
                        ("credential", fingerprint.as_str().into()),
                        ("paused", true.into()),
                        ("error_code", 403.into()),
                        ("updated_at", 41.into()),
                        ("request_id", "private-request-identifier".into()),
                    ]),
                )]),
            ),
        ]);
        fs::write(
            store.data_dir().join("query-policy.json"),
            policy.to_bytes().unwrap(),
        )
        .unwrap();
        fs::write(store.data_dir().join(LOG_NAME), concat!(
                "{\"phase\":\"quota\",\"result\":\"ok\",\"proxy_mode\":\"direct_fallback\",\"account\":1.0,",
            "\"email\":\"private@example.com\",\"password\":\"my-secret\",\"Authorization\":\"Bearer private-token\",",
            "\"transport_error\":\"http://user:secret@localhost\",\"trigger\":\"private@example.com\",",
            "\"request\":{\"auth.json\":\"sensitive body\"}}\n",
            "{\"phase\":\"sensitive body\",\"result\":\"ok\"}\n"
        )).unwrap();
        let path = export(
            &store,
            42,
            None,
            &HashMap::new(),
            Json::object([] as [(&str, Json); 0]),
            || Json::object([("probe", Json::object([("status", "timeout".into())]))]),
        )
        .unwrap();
        let text = fs::read_to_string(path).unwrap();
        let data = Json::parse_bytes(text.as_bytes()).unwrap();
        let rows = data.get("quota_refresh").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str_at("proxy_mode"), Some("direct_fallback"));
        assert_eq!(rows[0].int_at("account"), Some(1));
        let accounts = data.get("accounts").unwrap();
        assert_eq!(accounts.int_at("count"), Some(1));
        let account = &accounts.get("items").unwrap().as_array().unwrap()[0];
        assert_eq!(account.str_at("account"), Some("#1"));
        assert_eq!(account.bool_at("snapshot_dpapi_ok"), Some(true));
        assert_eq!(
            account
                .get_path(&["snapshot_tokens", "access_token", "expired"])
                .and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            account
                .get_path(&["policy", "high", "reason"])
                .and_then(Json::as_i64),
            Some(403)
        );
        assert_eq!(
            account
                .get_path(&["policy", "manual", "policy_short_circuit"])
                .and_then(Json::as_bool),
            Some(false)
        );
        for key in [
            "environment",
            "accounts",
            "network",
            "components",
            "query_policy",
        ] {
            assert!(data.get(key).is_some(), "{key}");
        }
        assert_eq!(
            data.get_path(&["network", "probe", "status"])
                .and_then(Json::as_str),
            Some("timeout")
        );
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
            "PrivateWindowsUser",
            "sk-refresh",
            jwt.as_str(),
            policy_key.as_str(),
            fingerprint.as_str(),
            "private-request-identifier",
        ] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
