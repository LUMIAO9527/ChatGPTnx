use super::Service;
use nx_vault::json::Json;
use nx_vault::settings::{settings_from_state, valid_setting, write_state};
const STORE_ERROR: &str = "无法保存设置，请检查数据目录";

impl Service {
    pub(super) fn change_preferences(&mut self, method: &str, args: &[Json]) -> Json {
        match self.save_preferences(method, args) {
            Ok(()) => Json::object([("ok", Json::Bool(true))]),
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error))]),
        }
    }

    // Desktop and phone share a lock. Patch only requested keys, preserving
    // newer fields and refusing to overwrite malformed data with defaults.
    pub(super) fn save_preferences(
        &mut self,
        method: &str,
        args: &[Json],
    ) -> Result<(), &'static str> {
        let store = self.store.as_ref().ok_or(STORE_ERROR)?;
        let path = store.state_path();
        let _lock = nx_vault::exclusive_file_lock(&path.with_extension("mobile-settings.lock"))
            .map_err(|_| STORE_ERROR)?;
        nx_vault::atomic::assert_safe_path(&path).map_err(|_| STORE_ERROR)?;
        let mut state = match std::fs::read(&path) {
            Ok(raw) => Json::parse_bytes(&raw).map_err(|_| STORE_ERROR)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Json::Object(vec![]),
            Err(_) => return Err(STORE_ERROR),
        };
        if state.as_object().is_none() {
            return Err(STORE_ERROR);
        }
        let mut settings = state
            .get("settings")
            .cloned()
            .unwrap_or(Json::Object(vec![]));
        if settings.as_object().is_none() {
            return Err(STORE_ERROR);
        }
        if method == "set_preferences" {
            for (key, value) in args
                .first()
                .and_then(Json::as_object)
                .ok_or("设置格式不合法")?
            {
                if !matches!(
                    key.as_str(),
                    "appearance"
                        | "notify_low"
                        | "notify_reset_expiry"
                        | "notify_credential"
                        | "auto_relay"
                        | "early_anchor"
                        | "task_continuation"
                        | "resume_message"
                        | "terminal_profiles"
                ) || !valid_setting(key, value)
                {
                    return Err("设置项或值不合法");
                }
                if key == "terminal_profiles" {
                    if let Some(dir) = value.as_str().filter(|s| !s.is_empty()) {
                        let folder = std::path::Path::new(dir);
                        let resolved = folder.canonicalize().map_err(|_| "终端配置目录无效")?;
                        let home = store
                            .codex_home()
                            .canonicalize()
                            .map_err(|_| "无法核对登录目录")?;
                        if !folder.is_absolute()
                            || !resolved.is_dir()
                            || resolved.starts_with(&home)
                            || resolved.ancestors().any(|p| {
                                p.as_os_str()
                                    .to_string_lossy()
                                    .eq_ignore_ascii_case(&home.to_string_lossy())
                            })
                        {
                            return Err("请选择桌面端登录目录以外的终端配置目录");
                        }
                    }
                }
                settings.set(key, value.clone());
            }
        } else {
            let email = args
                .first()
                .and_then(Json::as_str)
                .ok_or("账号设置不合法")?;
            let enabled = args
                .get(1)
                .and_then(Json::as_bool)
                .ok_or("账号设置不合法")?;
            if !store
                .read_accounts()
                .map_err(|_| STORE_ERROR)?
                .iter()
                .any(|s| s == email)
            {
                return Err("账号不在清单中");
            }
            let (key, include) = match method {
                "set_auto_relay_account" => ("auto_relay_excluded", !enabled),
                "set_early_anchor_account" => {
                    let raw = store.read_snapshot(email).map_err(|_| "无法确认账号套餐")?;
                    let doc = Json::parse_bytes(&raw).map_err(|_| "无法确认账号套餐")?;
                    let claims = crate::vault_store::token_claims(&doc);
                    if claims
                        .get_path(&["https://api.openai.com/auth", "chatgpt_plan_type"])
                        .and_then(Json::as_str)
                        != Some("plus")
                    {
                        return Err("提前计时适用于 Plus 账号");
                    }
                    ("early_anchor_accounts", enabled)
                }
                _ => return Err("设置项不合法"),
            };
            let mut members = std::collections::BTreeSet::new();
            if let Some(list) = settings.get(key) {
                for member in list.as_array().ok_or(STORE_ERROR)? {
                    let name = member.as_str().ok_or(STORE_ERROR)?;
                    if name != email {
                        members.insert(name.to_owned());
                    }
                }
            }
            if include {
                members.insert(email.to_owned());
            }
            settings.set(
                key,
                Json::Array(members.into_iter().map(Json::from).collect()),
            );
        }
        state.set("settings", settings);
        write_state(&path, &state).map_err(|_| STORE_ERROR)?;
        self.cancel_bot_poll();
        self.settings = settings_from_state(&state);
        self.settings.set(
            "relay_pick",
            state.get("relay_pick").cloned().unwrap_or(Json::Null),
        );
        Ok(())
    }
}
