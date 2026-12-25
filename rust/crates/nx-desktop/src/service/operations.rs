use super::{Json, Service, Store};
use crate::vault_store::{commit_transaction, strict_login_identity};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
mod agent_quota;
#[cfg(windows)]
mod dsh_wallet;
#[cfg(windows)]
mod jobs;
mod location;
pub(super) mod logs;
mod otp;
mod pricing;
#[cfg(windows)]
mod quota_jobs;
mod transfer;
pub(super) mod usage;
#[cfg(windows)]
mod zcode;
type Result<T> = std::result::Result<T, &'static str>;
#[derive(Default)]
pub(super) struct Pending {
    #[cfg(windows)]
    pub(super) jobs: jobs::Worker,
    #[cfg(windows)]
    pub(super) quota_jobs: Option<quota_jobs::QuotaJobs>,
    pub(super) operation: Option<Json>,
    pub(super) result: Option<Json>,
    logs: logs::Cache,
    last_discovery: Option<i64>,
    discovery: Option<std::thread::JoinHandle<()>>,
    agent_quota: agent_quota::Probe,
    #[cfg(windows)]
    dsh_wallet: dsh_wallet::Probe,
    #[cfg(windows)]
    zcode: zcode::Probe,
    #[cfg(windows)]
    hotkeys: Option<crate::shell::HotkeysController<crate::shell::Win32HotkeyPort>>,
    pub(super) usage_revision: i64,
    pub(super) error: Option<Json>,
    imports: Vec<(String, Vec<u8>)>,
    otp: Option<otp::Preview>,
    subscriptions: HashMap<String, Json>,
    setup: Option<location::Setup>,
    folder: Option<PathBuf>,
}
fn ok() -> Json {
    Json::object([("ok", true.into())])
}
fn token() -> Result<String> {
    crate::updater::random_token().map_err(|_| "random_failed")
}
fn raw_state(store: &Store) -> Result<Json> {
    let path = store.state_path();
    nx_vault::atomic::assert_safe_path(&path).map_err(|_| "unsafe_state")?;
    match fs::read(path) {
        Ok(b) => Json::parse_bytes(&b)
            .ok()
            .filter(|v| v.as_object().is_some())
            .ok_or("invalid_state"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Json::Object(vec![])),
        _ => Err("state_read_failed"),
    }
}
pub(super) fn update_state(store: &Store, f: impl FnOnce(&mut Json) -> Result<()>) -> Result<()> {
    let path = store.state_path();
    let _lock = nx_vault::exclusive_file_lock(&path.with_extension("mobile-settings.lock"))
        .map_err(|_| "busy")?;
    let mut state = raw_state(store)?;
    f(&mut state)?;
    store
        .write_raw_private(&path, &state.to_bytes().map_err(|_| "invalid_state")?)
        .map_err(|_| "state_write_failed")
}
fn archives(store: &Store) -> Result<Vec<Json>> {
    let dir = store.removed_dir();
    nx_vault::atomic::assert_safe_path(&dir).map_err(|_| "unsafe_archive")?;
    if !dir.exists() {
        return Ok(vec![]);
    }
    let active = store.read_accounts().map_err(|_| "accounts_unavailable")?;
    let mut rows = vec![];
    for item in fs::read_dir(dir).map_err(|_| "archive_unavailable")? {
        let item = item.map_err(|_| "archive_unavailable")?;
        let path = item.path();
        if path.extension().is_none_or(|x| x != "json")
            || nx_vault::atomic::assert_safe_path(&path).is_err()
        {
            continue;
        }
        let key = item.file_name().to_string_lossy().into_owned();
        let Ok(raw) = store.read_credential_file(&path) else {
            continue;
        };
        let Ok((email, _)) = strict_login_identity(&raw) else {
            continue;
        };
        if active.contains(&email) || !key.starts_with(&format!("{email}.")) {
            continue;
        }
        let stamp = item
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        rows.push(Json::object([
            ("email", email.into()),
            ("key", key.into()),
            ("archived_at", stamp.into()),
        ]));
    }
    rows.sort_by_key(|v| std::cmp::Reverse(v.int_at("archived_at")));
    Ok(rows)
}
impl Service {
    pub(super) fn operation(&mut self, m: &str, args: &[Json]) -> Json {
        if matches!(
            m,
            "choose_program_folder" | "keep_current_location" | "install_location"
        ) {
            return self
                .location(m, args.first().and_then(Json::as_str).unwrap_or(""))
                .unwrap_or_else(|e| super::error_result_with_method(e, m));
        }
        let Some(store) = self.store.clone() else {
            if m == "refresh" && self.unreadable_store.is_some() {
                return Json::object([
                    ("ok", false.into()),
                    ("error_code", "credential_unreadable".into()),
                ]);
            }
            return super::error_result_with_method("store_unavailable", m);
        };
        let first = args.first().unwrap_or(&Json::Null);
        let email = first
            .as_str()
            .or_else(|| first.str_at("email"))
            .unwrap_or("");
        let result = match m {
            "get_archives" => archives(&store).map(Json::Array),

            "remove" | "restore" | "adopt_current" | "set_relay_pick" | "cancel_relay_pick"
            | "set_account_hotkey" => {
                self.roster(&store, m, email, args.get(1).and_then(Json::as_str))
            }
            "refresh"
            | "retry_query"
            | "dismiss_error"
            | "read_usage"
            | "get_usage_all"
            | "read_usage_all"
            | "read_agent_usage"
            | "refresh_usage_scope"
            | "get_subscription" => self.usage_operation(&store, m, args, email),
            _ if m.starts_with("mfa_") || m.starts_with("authenticator_") => {
                self.otp_operation(&store, m, first, email)
            }
            _ => self.transfer(&store, m, first, email),
        };
        match result {
            Ok(v) => {
                #[cfg(windows)]
                if matches!(
                    m,
                    "remove"
                        | "restore"
                        | "set_account_hotkey"
                        | "adopt_current"
                        | "credential_import_save"
                ) {
                    self.sync_hotkeys()
                }
                if !matches!(
                    m,
                    "get_archives" | "read_usage" | "read_usage_all" | "read_agent_usage"
                ) {
                    self.bump_revision()
                }
                v
            }
            Err(e) => super::error_result_with_method(e, m),
        }
    }
    pub(super) fn relay_wait(&self) -> Json {
        let Some(store) = &self.store else {
            return Json::Null;
        };
        let Ok(state) = raw_state(store) else {
            return Json::Null;
        };
        let Some(row) = state
            .get("relay_wait")
            .filter(|v| v.str_at("email").is_some())
        else {
            return Json::Null;
        };
        Json::object(
            ["id", "email", "origin"].map(|k| (k, Json::from(row.str_at(k).map(str::to_owned)))),
        )
    }
    #[cfg(windows)]
    pub fn enable_hotkeys(&mut self) {
        self.extra.hotkeys = Some(crate::shell::HotkeysController::new(
            crate::shell::Win32HotkeyPort,
        ));
        self.sync_hotkeys();
    }
    #[cfg(windows)]
    pub(crate) fn handle_hotkey(&mut self, id: i32) {
        if self.quitting || self.switching() || self.active_operations() != 0 {
            return;
        }
        if let Some(email) = self
            .extra
            .hotkeys
            .as_ref()
            .and_then(|h| h.email_for_id(id))
            .map(str::to_owned)
        {
            self.switch_method(&[email.into()]);
        }
    }
    #[cfg(windows)]
    pub(super) fn close_hotkeys(&mut self) {
        if let Some(mut h) = self.extra.hotkeys.take() {
            h.close()
        }
    }
    #[cfg(windows)]
    fn sync_hotkeys(&mut self) {
        if self.extra.hotkeys.is_none() {
            return;
        }
        let rows = self.hotkey_rows();
        let assignments: Vec<_> = rows
            .as_array()
            .unwrap_or_default()
            .iter()
            .filter_map(|row| {
                Some((
                    row.str_at("email")?.to_owned(),
                    row.str_at("shortcut")?.to_owned(),
                ))
            })
            .collect();
        if let Some(h) = self.extra.hotkeys.as_mut() {
            h.configure(&assignments);
        }
    }
    pub(super) fn hotkey_rows(&self) -> Json {
        let Some(store) = &self.store else {
            return Json::Array(vec![]);
        };
        let state = raw_state(store).unwrap_or(Json::Null);
        Json::Array(
            store
                .read_accounts()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, email)| {
                    let key = match state.get("hotkeys").and_then(|v| v.get(&email)) {
                        Some(v) => v.as_str().map(str::to_owned),
                        None => (i < 9).then(|| format!("ctrl+alt+{}", i + 1)),
                    };
                    #[cfg(windows)]
                    let registered = self
                        .extra
                        .hotkeys
                        .as_ref()
                        .and_then(|h| h.is_registered(&email))
                        .unwrap_or(false);
                    #[cfg(not(windows))]
                    let registered = false;
                    Json::object([
                        ("email", email.into()),
                        ("shortcut", key.into()),
                        ("registered", registered.into()),
                    ])
                })
                .collect(),
        )
    }
    fn roster(&mut self, s: &Store, m: &str, email: &str, shortcut: Option<&str>) -> Result<Json> {
        if self.active_operations() > 0 {
            return Err("busy");
        }
        let _lock = nx_vault::exclusive_store_lock(s.snapshots_dir()).map_err(|_| "busy")?;
        let mut accounts = s.read_accounts().map_err(|_| "accounts_unavailable")?;
        let current = s.current_account();
        let mut out = ok();
        if m == "adopt_current" {
            let raw = s.read_live_raw().map_err(|_| "invalid_login")?;
            let (name, _) = strict_login_identity(&raw).map_err(|_| "invalid_login")?;
            if accounts.contains(&name) {
                return Err("already_saved");
            }
            out.set("email", Json::from(&name));
            transfer::add_accounts(s, &mut accounts, &[(name, raw)])?;
            return Ok(out);
        }
        if m == "restore" || m == "remove" {
            let (name, from, to) = if m == "restore" {
                let rows = archives(s)?;
                let name = rows
                    .iter()
                    .find(|v| v.str_at("key") == Some(email))
                    .and_then(|v| v.str_at("email"))
                    .ok_or("invalid_archive")?;
                accounts.push(name.to_owned());
                (
                    name.to_owned(),
                    s.removed_dir().join(email),
                    s.snapshot_path(name).map_err(|_| "invalid_account")?,
                )
            } else {
                if !accounts.iter().any(|e| e == email)
                    || current.as_deref() == Some(email)
                    || (s.auth_path().exists() && current.is_none())
                {
                    return Err("cannot_remove");
                }
                accounts.retain(|e| e != email);
                let dir = s.removed_dir();
                nx_vault::atomic::assert_safe_path(&dir).map_err(|_| "unsafe_archive")?;
                fs::create_dir_all(&dir).map_err(|_| "archive_unavailable")?;
                (
                    email.to_owned(),
                    s.snapshot_path(email).map_err(|_| "invalid_account")?,
                    dir.join(format!(
                        "{email}.{}.{}.json",
                        self.ports.clock.now_unix(),
                        &token()?[..8]
                    )),
                )
            };
            for path in [&from, &to] {
                nx_vault::atomic::assert_safe_path(path).map_err(|_| "unsafe_archive")?;
            }
            if to.exists() {
                return Err("already_saved");
            }
            let order = nx_vault::accounts::order_bytes(s.order_path(), &accounts)
                .map_err(|_| "order_failed")?;
            let state_path = s.state_path();
            let _state =
                nx_vault::exclusive_file_lock(&state_path.with_extension("mobile-settings.lock"))
                    .map_err(|_| "busy")?;
            let mut state = raw_state(s)?;
            if state.str_at("relay_pick") == Some(&name) {
                state.set("relay_pick", Json::Null)
            }
            if state.get("relay_wait").and_then(|w| w.str_at("email")) == Some(&name) {
                state.set("relay_wait", Json::Null)
            }
            let raw = s
                .read_credential_file(&from)
                .map_err(|_| "invalid_snapshot")?;
            if strict_login_identity(&raw)
                .map_err(|_| "invalid_snapshot")?
                .0
                != name
            {
                return Err("identity_changed");
            }
            let encrypted = Store::encrypt_credential(&raw).map_err(|_| "encrypt_failed")?;
            crate::vault_store::commit_changes(
                s,
                &[
                    (to, encrypted),
                    (state_path, state.to_bytes().map_err(|_| "invalid_state")?),
                    (s.order_path().into(), order),
                ],
                Some(&from),
            )
            .map_err(|_| "archive_move_failed")?;
            self.settings.set(
                "relay_pick",
                state.get("relay_pick").cloned().unwrap_or(Json::Null),
            );
            self.extra.otp = None;
            self.usage_results.remove(&name);
            self.quota_results.remove(&name);
            self.extra.subscriptions.remove(&name);
            out.set("email", name.into());
            return Ok(out);
        }
        if !(m == "cancel_relay_pick"
            || accounts.iter().any(|e| e == email)
            || email.is_empty() && m == "set_relay_pick")
        {
            return Err("账号不存在");
        }
        let rows = self.public_accounts();
        let keys = self.hotkey_rows();
        update_state(s, |state| {
            if m == "set_account_hotkey" {
                let mut map = Json::Object(vec![]);
                if let Some(k) = shortcut {
                    crate::shell::parse_hotkey(k).map_err(|_| "invalid_shortcut")?;
                }
                for row in keys.as_array().unwrap_or_default() {
                    let name = row.str_at("email").unwrap_or("");
                    if name != email
                        && shortcut.is_some_and(|k| {
                            row.str_at("shortcut")
                                .is_some_and(|x| x.eq_ignore_ascii_case(k))
                        })
                    {
                        return Err("shortcut_in_use");
                    }
                    map.set(name, row.get("shortcut").cloned().unwrap_or(Json::Null));
                }
                map.set(email, Json::from(shortcut.map(str::to_lowercase)));
                state.set("hotkeys", map);
                return Ok(());
            }
            let clear = m == "cancel_relay_pick" || email.is_empty();
            let mut mode = "cancelled";
            if email.is_empty() || state.str_at("relay_pick") == Some(email) {
                state.set("relay_pick", Json::Null)
            }
            if email.is_empty()
                || state.get("relay_wait").and_then(|v| v.str_at("email")) == Some(email)
            {
                state.set("relay_wait", Json::Null)
            }
            if !clear {
                let row = rows
                    .as_array()
                    .unwrap_or_default()
                    .iter()
                    .find(|r| r.str_at("email") == Some(email))
                    .ok_or("invalid_account")?;
                if current.is_none()
                    || current.as_deref() == Some(email)
                    || row.str_at("plan") == Some("free")
                {
                    return Err("invalid_relay");
                }
                if row
                    .get("windows")
                    .and_then(Json::as_array)
                    .unwrap_or_default()
                    .iter()
                    .any(|w| w.number_at("used").unwrap_or_default() >= 100.0)
                {
                    state.set(
                        "relay_wait",
                        Json::object([
                            ("id", token()?.into()),
                            ("email", email.into()),
                            ("origin", current.clone().ok_or("missing_current")?.into()),
                        ]),
                    );
                    mode = "waiting";
                } else {
                    state.set("relay_pick", email.into());
                    mode = "picked";
                }
            }
            out.set("mode", mode.into());
            Ok(())
        })?;
        self.settings.set(
            "relay_pick",
            raw_state(s)?
                .get("relay_pick")
                .cloned()
                .unwrap_or(Json::Null),
        );
        Ok(out)
    }
}
