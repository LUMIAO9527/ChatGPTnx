use super::Service;
use nx_vault::json::Json;
use nx_vault::settings::{settings_from_state, valid_setting, write_state};
const STORE_ERROR: &str = "无法保存设置，请检查数据目录";

fn valid_date(s: &str) -> bool {
    if s.len() != 10
        || !s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let year = s[..4].parse::<u32>().unwrap_or_default();
    let month = &s[5..7];
    let day = s[8..].parse::<u32>().unwrap_or_default();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last = match month {
        "02" => 28 + u32::from(leap),
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => 0,
    };
    year > 0 && (1..=last).contains(&day)
}

impl Service {
    pub(super) fn change_meta(&mut self, method: &str, args: &[Json]) -> Json {
        match self.save_meta(method, args) {
            Ok(meta) => {
                self.bump_revision();
                Json::object([("ok", Json::Bool(true)), ("meta", meta)])
            }
            Err(error) => Json::object([("ok", Json::Bool(false)), ("error", Json::from(error))]),
        }
    }
    fn save_meta(&self, method: &str, args: &[Json]) -> Result<Json, &'static str> {
        let store = self.store.as_ref().ok_or(STORE_ERROR)?;
        let email = args.first().and_then(Json::as_str).ok_or("账号不存在")?;
        let patch = if method == "set_account_meta" {
            Json::object([
                ("alias", args.get(1).cloned().unwrap_or(Json::from(""))),
                (
                    "subscription_date",
                    args.get(2).cloned().unwrap_or(Json::Null),
                ),
            ])
        } else {
            args.get(1).cloned().ok_or("请指定要修改的字段")?
        };
        let entries = patch
            .as_object()
            .filter(|v| !v.is_empty())
            .ok_or("账号信息字段不合法")?;
        let path = store.state_path();
        let _account =
            nx_vault::exclusive_store_lock(store.snapshots_dir()).map_err(|_| STORE_ERROR)?;
        if !store
            .read_accounts()
            .map_err(|_| STORE_ERROR)?
            .iter()
            .any(|s| s == email)
        {
            return Err("账号不存在");
        }
        let _lock = nx_vault::exclusive_file_lock(&path.with_extension("mobile-settings.lock"))
            .map_err(|_| STORE_ERROR)?;
        nx_vault::atomic::assert_safe_path(&path).map_err(|_| STORE_ERROR)?;
        let mut state = match std::fs::read(&path) {
            Ok(raw) => Json::parse_bytes(&raw).map_err(|_| STORE_ERROR)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Json::Object(vec![]),
            Err(_) => return Err(STORE_ERROR),
        };
        let mut all = state
            .get("account_meta")
            .cloned()
            .unwrap_or(Json::Object(vec![]));
        let mut meta = all.get(email).cloned().unwrap_or(Json::Object(vec![]));
        if state.as_object().is_none() || all.as_object().is_none() || meta.as_object().is_none() {
            return Err(STORE_ERROR);
        }
        for (k, v) in entries {
            let value=match (k.as_str(),v){
            ("alias",Json::Str(s)) if s.trim().chars().count()<=24 && !s.chars().any(|c|c.is_control()||matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))=>Json::from(s.trim()),
            ("alias",_)=>return Err("昵称最多 24 个可显示字符"),
            ("subscription_date",Json::Null)=>Json::Null,
            ("subscription_date",Json::Str(s)) if s.is_empty()=>Json::Null,
            ("subscription_date",Json::Str(s)) if valid_date(s)=>v.clone(),
            ("subscription_date",_)=>return Err("请输入有效的到期日期"),
            _=>return Err("账号信息字段不合法"),
          };
            meta.set(k, value);
        }
        all.set(email, meta.clone());
        state.set("account_meta", all);
        write_state(&path, &state).map_err(|_| STORE_ERROR)?;
        Ok(meta)
    }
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
                        | "autostart"
                        | "poll_minutes"
                        | "query_timeout"
                        | "query_workers"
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
        let autostart = args
            .first()
            .and_then(|v| v.bool_at("autostart"))
            .filter(|_| method == "set_preferences");
        #[cfg(windows)]
        let mut previous = self.settings.bool_at("autostart").unwrap_or(false);
        #[cfg(windows)]
        let exe = store.root().join("ChatGPTnx.exe");
        #[cfg(windows)]
        if let Some(enable) = autostart {
            if self.updates.is_none() || std::env::current_exe().ok().as_ref() != Some(&exe) {
                return Err("请从安装目录运行后修改开机自启");
            }
            if !crate::shell::set_autostart(
                &mut crate::shell::Win32Registry,
                &exe,
                enable,
                &mut previous,
            )
            .ok
            {
                return Err("无法修改开机自启");
            }
        }
        #[cfg(not(windows))]
        if autostart.is_some() {
            return Err("当前系统不支持开机自启");
        }
        if write_state(&path, &state).is_err() {
            #[cfg(windows)]
            if autostart.is_some() {
                let _ = crate::shell::set_autostart(
                    &mut crate::shell::Win32Registry,
                    &exe,
                    self.settings.bool_at("autostart").unwrap_or(false),
                    &mut previous,
                );
            }
            return Err(STORE_ERROR);
        }
        self.cancel_bot_poll();
        self.settings = settings_from_state(&state);
        self.settings.set(
            "relay_pick",
            state.get("relay_pick").cloned().unwrap_or(Json::Null),
        );
        Ok(())
    }
}
