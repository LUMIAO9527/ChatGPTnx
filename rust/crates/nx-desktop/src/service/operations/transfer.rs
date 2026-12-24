use super::*;
use crate::panel_focus::BlurReason;
use nx_vault::vault::{looks_like_secret, PutInput};
fn parse(doc: &Json) -> Result<(String, Vec<u8>)> {
    if doc.get("auth_mode").is_some() && doc.str_at("auth_mode") != Some("chatgpt") {
        return Err("需要 ChatGPT 登录凭据");
    }
    let tokens = doc.get("tokens").unwrap_or(doc);
    let mut fields = Json::Object(vec![]);
    for k in ["access_token", "refresh_token", "id_token"] {
        let v = tokens
            .str_at(k)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
            .ok_or("缺少完整的登录令牌")?;
        if k == "id_token" && v.split('.').count() != 3 {
            return Err("身份令牌格式不合法");
        }
        fields.set(k, v.into());
    }
    let claims = crate::vault_store::token_claims(&Json::object([("tokens", fields.clone())]));
    let workspace = tokens
        .str_at("account_id")
        .or_else(|| doc.str_at("account_id"))
        .or_else(|| {
            claims
                .get("https://api.openai.com/auth")?
                .str_at("chatgpt_account_id")
        })
        .ok_or("缺少工作区标识")?;
    fields.set("account_id", workspace.into());
    let raw = Json::object([
        ("auth_mode", "chatgpt".into()),
        ("OPENAI_API_KEY", Json::Null),
        ("tokens", fields),
        (
            "last_refresh",
            doc.str_at("last_refresh")
                .filter(|value| !value.is_empty())
                .unwrap_or("1970-01-01T00:00:00Z")
                .into(),
        ),
    ])
    .to_bytes()
    .map_err(|_| "凭据无效")?;
    let (email, _) = strict_login_identity(&raw).map_err(|_| "凭据身份无效")?;
    if doc.get("email").is_some()
        && !doc
            .str_at("email")
            .is_some_and(|s| s.eq_ignore_ascii_case(&email))
    {
        return Err("邮箱与身份令牌不匹配");
    }
    Ok((email, raw))
}
pub(super) fn add_accounts(
    s: &Store,
    accounts: &mut Vec<String>,
    batch: &[(String, Vec<u8>)],
) -> Result<()> {
    if batch.is_empty() {
        return Err("没有待保存账号");
    }
    let old = archives(s)?;
    let mut writes = Vec::new();
    for (name, raw) in batch {
        let path = s.snapshot_path(name).map_err(|_| "invalid_account")?;
        if accounts.iter().any(|a| a.eq_ignore_ascii_case(name))
            || path.exists()
            || old.iter().any(|v| {
                v.str_at("email")
                    .is_some_and(|a| a.eq_ignore_ascii_case(name))
            })
        {
            return Err("账号已存在或已归档");
        }
        if strict_login_identity(raw).map_err(|_| "invalid_login")?.0 != *name {
            return Err("identity_changed");
        }
        accounts.push(name.clone());
        writes.push((
            path,
            Store::encrypt_credential(raw).map_err(|_| "encrypt_failed")?,
        ));
    }
    writes.push((
        s.order_path().into(),
        nx_vault::accounts::order_bytes(s.order_path(), accounts).map_err(|_| "order_failed")?,
    ));
    commit_transaction(s, &writes).map_err(|_| "import_failed")
}
fn documents(paths: Vec<PathBuf>) -> Result<Vec<Json>> {
    let mut rows = vec![];
    let mut total = 0;
    for path in paths {
        nx_vault::atomic::assert_safe_path(&path).map_err(|_| "unsafe_path")?;
        total += path.metadata().map_err(|_| "read_failed")?.len();
        if total > 16 * 1024 * 1024 {
            return Err("文件过大");
        }
        let bytes = fs::read(path).map_err(|_| "read_failed")?;
        let raw = bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes);
        let mut doc = Json::parse_bytes(raw).map_err(|_| "JSON 格式无效")?;
        if doc.get(nx_vault::credential::FORMAT_KEY).is_some() {
            let decoded = nx_vault::credential::decode_credential_bytes(raw)
                .map_err(|_| "无法读取受保护的登录凭据")?;
            doc = Json::parse_bytes(&decoded).map_err(|_| "JSON 格式无效")?;
        }
        if doc.get("accounts").and_then(Json::as_array).is_some() {
            doc = doc.get("accounts").cloned().unwrap_or(Json::Null);
        }
        match doc {
            Json::Array(items) => rows.extend(items),
            other => rows.push(other),
        }
        if rows.len() > 500 {
            return Err("一次最多导入 500 个账号");
        }
    }
    Ok(rows)
}
fn save(s: &Store, path: &Path, bytes: &[u8]) -> Result<Json> {
    nx_vault::atomic::assert_safe_path(path).map_err(|_| "unsafe_path")?;
    let parent = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or("invalid_folder")?;
    let parent = parent.to_string_lossy().to_lowercase();
    for root in [s.root(), s.codex_home()] {
        let root = root
            .canonicalize()
            .map_err(|_| "unsafe_path")?
            .to_string_lossy()
            .to_lowercase();
        if Path::new(&parent).starts_with(root) {
            return Err("请选择程序和账号目录外的位置");
        }
    }
    let filename = path.file_name().ok_or("invalid_filename")?;
    s.write_raw_private(path, bytes)
        .map_err(|_| "save_failed")?;
    Ok(Json::object([
        ("ok", true.into()),
        ("filename", filename.to_string_lossy().as_ref().into()),
    ]))
}
impl Service {
    pub(in crate::service) fn choose_native_paths(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Vec<std::path::PathBuf>> {
        let _blur = self.blur_leases.acquire(BlurReason::NativeDialog);
        self.ports
            .process
            .choose_paths(kind, name)
            .map_err(|_| "无法打开文件选择器")
    }

    pub(super) fn transfer(&mut self, s: &Store, m: &str, p: &Json, email: &str) -> Result<Json> {
        let mut out = ok();
        let mut accounts = s.read_accounts().map_err(|_| "accounts_unavailable")?;
        let choose = |kind: &str, name: &str| self.choose_native_paths(kind, name);
        let cancelled = || Json::object([("ok", true.into()), ("cancelled", true.into())]);
        match m {
            "credential_import_clear" => {
                self.extra.imports.clear();
                return Ok(out);
            }
            "credential_import_choose" => {
                let paths = choose("bulk", "")?;
                if paths.is_empty() {
                    return Ok(cancelled());
                }
                self.extra.imports.clear();
                let old = archives(s)?;
                let mut issues = vec![];
                let mut rows = vec![];
                for (i, doc) in documents(paths)?.iter().enumerate() {
                    let source = format!("记录 {}", i + 1);
                    match parse(doc) {
                        Ok((name, raw)) => {
                            if accounts.iter().any(|a| a.eq_ignore_ascii_case(&name))
                                || old.iter().any(|v| v.str_at("email") == Some(&name))
                            {
                                issues.push(Json::object([
                                    ("source", source.into()),
                                    ("email", name.into()),
                                    ("problem", "账号重复或已归档".into()),
                                ]));
                                continue;
                            }
                            rows.push(Json::object([
                                ("source", source.into()),
                                ("email", Json::from(&name)),
                            ]));
                            accounts.push(name.clone());
                            self.extra.imports.push((name, raw));
                        }
                        Err(e) => issues.push(Json::object([
                            ("source", source.into()),
                            ("problem", e.into()),
                        ])),
                    }
                }
                out.set("accounts", Json::Array(rows));
                out.set("issues", Json::Array(issues));
                return Ok(out);
            }
            "credential_import_save" => {
                let _guard =
                    nx_vault::exclusive_store_lock(s.snapshots_dir()).map_err(|_| "busy")?;
                let mut current = s.read_accounts().map_err(|_| "accounts_unavailable")?;
                add_accounts(s, &mut current, &self.extra.imports)?;
                out.set("added", (self.extra.imports.len() as i64).into());
                out.set(
                    "emails",
                    Json::Array(
                        self.extra
                            .imports
                            .drain(..)
                            .map(|(n, _)| n.into())
                            .collect(),
                    ),
                );
                out.set("issues", Json::Array(vec![]));
                return Ok(out);
            }
            _ => {}
        }
        if !accounts.iter().any(|v| v == email) {
            return Err("账号不存在");
        }
        match m {
            "account_import_credential" => {
                let paths = choose("credential", "")?;
                if paths.is_empty() {
                    return Ok(cancelled());
                }
                let docs = documents(paths)?;
                if docs.len() != 1 {
                    return Err("请选择一个账号");
                }
                let (name, raw) = parse(&docs[0])?;
                let _guard =
                    nx_vault::exclusive_store_lock(s.snapshots_dir()).map_err(|_| "busy")?;
                let old = s.read_snapshot(email).map_err(|_| "账号不存在")?;
                if name != email
                    || strict_login_identity(&old).map_err(|_| "invalid_login")?
                        != strict_login_identity(&raw).map_err(|_| "invalid_login")?
                {
                    return Err("账号或工作区不一致");
                }
                s.write_snapshot(email, &raw).map_err(|_| "save_failed")?;
                self.usage_results.remove(email);
                self.quota_results.remove(email);
                self.extra.subscriptions.remove(email);
            }
            "account_import_login" => {
                let text = p.str_at("text").unwrap_or("").trim();
                if text.is_empty() || text.len() > 8192 || text.contains(['\r', '\n']) {
                    return Err("请只粘贴一行账号资料");
                }
                let line = if text
                    .split(['|', '\t'])
                    .next()
                    .unwrap_or("")
                    .split("----")
                    .next()
                    .unwrap_or("")
                    .contains('@')
                {
                    text.to_owned()
                } else if looks_like_secret(text) {
                    format!("{email}||{text}")
                } else {
                    format!("{email}|{}", text.replace("----", "|"))
                };
                let row = crate::vault_store::parse_line(&line).map_err(|_| "账号资料格式错误")?;
                if !row.email.eq_ignore_ascii_case(email)
                    || row.exchange_code.is_some()
                    || row.exchange_url.is_some()
                    || row.password.is_empty() && row.secret.is_none()
                {
                    return Err("请核对邮箱、密码和 2FA");
                }
                let _guard =
                    nx_vault::exclusive_store_lock(s.snapshots_dir()).map_err(|_| "busy")?;
                let input = PutInput {
                    password: (!row.password.is_empty()).then_some(row.password),
                    secret: row.secret,
                    ..Default::default()
                };
                out.set("password", input.password.is_some().into());
                out.set("secret", input.secret.is_some().into());
                s.vault_open()
                    .map_err(|_| "vault_unavailable")?
                    .put(Some(email), input)
                    .map_err(|_| "save_failed")?;
            }
            "account_export_credential" => {
                if p.bool_at("confirm_plaintext") != Some(true) {
                    return Err("导出文件包含未加密的登录凭据，请先确认");
                }
                let raw = s.read_snapshot(email).map_err(|_| "invalid_login")?;
                let document = Json::parse_bytes(&raw).map_err(|_| "invalid_login")?;
                let (account, portable) = parse(&document)?;
                if !account.eq_ignore_ascii_case(email) {
                    return Err("identity_changed");
                }
                let Some(path) = choose("credential", &format!("{email}.json"))?.pop() else {
                    return Ok(cancelled());
                };
                return save(s, &path, &portable);
            }
            "account_save_login" | "account_copy_login" | "vault_open_exchange" => {
                let vault = s.vault_open().map_err(|_| "vault_unavailable")?;
                let v = vault.get(email).ok_or("账号库未录入")?;
                if m == "vault_open_exchange" {
                    self.ports
                        .process
                        .open_exchange(&v.exchange_url)
                        .map_err(|_| "无法打开兑换链接")?;
                    return Ok(out);
                }
                let line = match (v.password.is_empty(), v.secret.is_empty()) {
                    (true, true) => return Err("尚未录入密码与 2FA"),
                    (true, false) => format!("{email}||{}", v.secret),
                    (false, true) => format!("{email}----{}", v.password),
                    _ => format!("{email}----{}----{}", v.password, v.secret),
                };
                if m == "account_copy_login" {
                    self.ports
                        .process
                        .copy_text(&line)
                        .map_err(|_| "无法写入剪贴板")?
                } else {
                    let Some(path) = choose("login", &format!("{email}.txt"))?.pop() else {
                        return Ok(cancelled());
                    };
                    return save(s, &path, line.as_bytes());
                }
            }
            _ => return Err("unknown_method"),
        }
        Ok(out)
    }
}
