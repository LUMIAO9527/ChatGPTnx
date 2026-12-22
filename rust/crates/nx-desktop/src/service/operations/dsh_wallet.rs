//! Read the signed-in DSH wallet only from the official account platform.
use super::*;
use std::sync::mpsc;

fn grant(path: &Path) -> Option<String> {
    nx_vault::atomic::assert_safe_path(path).ok()?;
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 262144 {
        return None;
    }
    parse_grant(&fs::read_to_string(path).ok()?)
}

fn parse_grant(text: &str) -> Option<String> {
    let docs = yaml_rust2::YamlLoader::load_from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let [doc] = docs.as_slice() else {
        return None;
    };
    let record = &doc["records"]["deepseek-account-platform/default"];
    let payload = &record["payload"];
    if record["kind"].as_str()? != "grant"
        || payload["version"].as_i64()? != 1
        || payload["issuer"].as_str()?.trim_end_matches('/') != "https://platform.deepseek.com"
    {
        return None;
    }
    let token = payload["token"].as_str()?;
    (!token.is_empty() && token.len() <= 8192 && token.bytes().all(|c| c.is_ascii_graphic()))
        .then(|| token.to_owned())
}

fn wallets(value: &Json) -> Option<Json> {
    if value.int_at("code")? != 0 || value.get("data")?.int_at("biz_code")? != 0 {
        return None;
    }
    let mut rows = vec![];
    for kind in ["normal", "bonus"] {
        let key = format!("{kind}_wallets");
        for row in value.get_path(&["data", "biz_data", &key])?.as_array()? {
            let currency = row.str_at("currency")?;
            let amount = row.str_at("balance")?;
            if !matches!(currency, "USD" | "CNY")
                || amount.len() > 48
                || !amount.parse::<f64>().ok()?.is_finite()
                || !amount
                    .bytes()
                    .all(|c| c.is_ascii_digit() || b"-+eE.".contains(&c))
            {
                return None;
            }
            rows.push(Json::object([
                ("kind", kind.into()),
                ("currency", currency.into()),
                ("amount", amount.into()),
            ]));
        }
    }
    (!rows.is_empty()).then_some(Json::Array(rows))
}

#[derive(Default)]
pub(super) struct Probe {
    task: Option<mpsc::Receiver<()>>,
    last: Option<i64>,
    queued: Option<Option<String>>,
}
impl Probe {
    pub(super) fn refresh(
        &mut self,
        home: &Path,
        data: &Path,
        now: i64,
        force: bool,
        target: Option<&str>,
    ) {
        if let Some(task) = &self.task {
            if matches!(task.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                if force {
                    self.queued = Some(target.map(str::to_owned));
                }
                return;
            }
            self.task = None;
        }
        let queued = self.queued.take();
        let target = if force {
            target.map(str::to_owned)
        } else {
            queued.clone().flatten()
        };
        let force = force || queued.is_some();
        if !force && self.last.is_some_and(|t| (0..15).contains(&(now - t))) {
            return;
        }
        self.last = Some(now);
        let credentials = home.join(".dsh/.credentials.yaml");
        let data = data.to_owned();

        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        std::thread::spawn(move || {
            let _ = refresh_wallet(&credentials, &data, now, force, target.as_deref(), query);
            let _ = tx.send(());
        });
    }
}
enum Reply {
    Ready(Json),
    Revoked,
    Failed,
}
fn query(token: &str) -> Reply {
    let Ok(response) = crate::quota_net::dsh_wallet(token) else {
        return Reply::Failed;
    };
    let value = Json::parse_bytes(&response.body).ok();
    if response.status == 401 || value.as_ref().and_then(|v| v.int_at("code")) == Some(40003) {
        return Reply::Revoked;
    }
    if response.status == 200 {
        if let Some(w) = value.as_ref().and_then(wallets) {
            return Reply::Ready(w);
        }
    }
    Reply::Failed
}
fn fingerprint(t: &str) -> String {
    nx_vault::sha256::digest_hex(t.as_bytes())
}
fn secret_path(data: &Path, id: &str) -> PathBuf {
    data.join(format!("dsh-grant-{id}.dpapi"))
}
fn retained(data: &Path, id: &str) -> Option<String> {
    use nx_vault::credential::{decode_credential_bytes, is_lower_hex_64};
    if !is_lower_hex_64(id) {
        return None;
    }
    let path = secret_path(data, id);
    let envelope = logs::source(path)?;
    if envelope.int_at(nx_vault::credential::FORMAT_KEY) != Some(1)
        || envelope.str_at("protection") != Some("dpapi-current-user")
    {
        return None;
    }
    let raw = decode_credential_bytes(&envelope.to_bytes().ok()?).ok()?;
    let doc = Json::parse_bytes(&raw).ok()?;
    let token = doc.str_at("nx_dsh_wallet_v1")?;
    (fingerprint(token) == id
        && token.len() <= 8192
        && !token.is_empty()
        && token.bytes().all(|v| v.is_ascii_graphic()))
    .then(|| token.into())
}
fn retain(data: &Path, id: &str, token: &str) -> Option<()> {
    if retained(data, id).as_deref() == Some(token) {
        return Some(());
    }
    let doc = Json::object([("nx_dsh_wallet_v1", token.into())]);
    let encrypted = nx_vault::credential::encode_credential_bytes(&doc.to_bytes().ok()?).ok()?;
    nx_vault::atomic::atomic_replace(&secret_path(data, id), &encrypted, true).ok()?;
    (retained(data, id).as_deref() == Some(token)).then_some(())
}
fn refresh_wallet(
    credentials: &Path,
    data: &Path,
    now: i64,
    force: bool,
    target: Option<&str>,
    mut fetch: impl FnMut(&str) -> Reply,
) -> Option<()> {
    if target.is_some_and(|v| !v.starts_with("dsh:grant:")) {
        return Some(());
    }
    let path = data.join("dsh-balance.json");
    let current = grant(credentials);
    let active = current.as_deref().map(fingerprint);
    if current.is_none() && !path.exists() {
        return None;
    }
    let mut state = if path.exists() {
        logs::source(path.clone())?
    } else {
        Json::Object(vec![])
    };
    let original = state.clone();
    let mut records = state
        .remove("wallet_history")
        .unwrap_or(Json::Object(vec![]));
    if let Some(id) = state
        .str_at("wallet_id")
        .filter(|v| nx_vault::credential::is_lower_hex_64(v))
    {
        if records.get(id).is_none() {
            let mut r = Json::Object(vec![]);
            for k in ["wallets", "wallet_at", "wallet_status"] {
                if let Some(v) = state.get(k) {
                    r.set(k, v.clone());
                }
            }
            records.set(id, r);
        }
    }
    for key in ["wallet_id", "wallets", "wallet_at", "wallet_status"] {
        state.remove(key);
    }
    if let Some(id) = &active {
        if records.get(id).is_none() {
            records.set(id, Json::Object(vec![]));
        }
    }
    let mut ids = records
        .as_object()?
        .iter()
        .map(|(k, _)| k.clone())
        .collect::<Vec<_>>();
    ids.sort_by_key(|k| Some(k) != active.as_ref());
    for id in ids {
        if !nx_vault::credential::is_lower_hex_64(&id) {
            continue;
        }
        let live = Some(&id) == active.as_ref();
        let r = records.get_mut(&id)?;
        let requested = force && target.is_none_or(|t| t == format!("dsh:grant:{id}"));
        if force && target.is_some_and(|t| t.starts_with("dsh:")) && !requested {
            continue;
        }
        if !requested
            && (!live
                || r.int_at("checked")
                    .is_some_and(|t| (0..300).contains(&(now - t))))
        {
            continue;
        }
        let token = if live {
            current.clone()
        } else {
            retained(data, &id)
        };
        let Some(token) = token else {
            r.set("wallet_status", "reauth".into());
            continue;
        };
        r.set("checked", now.into());
        match fetch(&token) {
            Reply::Ready(w) => {
                let saved = !live || retain(data, &id, &token).is_some();
                r.set("retained", saved.into());
                r.set("wallets", w);
                r.set("wallet_at", now.into());
                r.set("wallet_status", "ready".into());
            }
            Reply::Revoked => {
                let p = secret_path(data, &id);
                if nx_vault::atomic::assert_safe_path(&p).is_ok() {
                    let _ = fs::remove_file(p);
                }
                r.set("retained", false.into());
                r.set("wallet_status", "reauth".into());
            }
            Reply::Failed => {
                r.set("wallet_status", "failed".into());
            }
        }
    }
    if current == grant(credentials) {
        if let Some(id) = active {
            state.set("wallet_id", id.as_str().into());
            for key in ["wallets", "wallet_at", "wallet_status"] {
                if let Some(v) = records.get(&id)?.get(key) {
                    state.set(key, v.clone());
                }
            }
        }
    }
    state.set("wallet_history", records);
    if original != state {
        let bytes = state.to_bytes().ok()?;
        if bytes.len() > 2097152 {
            return None;
        }
        nx_vault::atomic::atomic_replace(&path, &bytes, true).ok()?;
    }
    Some(())
}

#[test]
#[ignore = "requires explicit permission and an isolated empty directory"]
fn live_saved_wallet() {
    let dir = PathBuf::from(std::env::var_os("NX_WALLET_TEST").unwrap());
    fs::create_dir(&dir).unwrap();
    let src =
        PathBuf::from(std::env::var_os("NX_TEST_HOME").unwrap()).join(".dsh/.credentials.yaml");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    refresh_wallet(&src, &dir, now, true, None, query).unwrap();
    let read = || logs::source(dir.join("dsh-balance.json")).unwrap();
    let id = read().str_at("wallet_id").unwrap().to_owned();
    assert!(retained(&dir, &id).is_some());
    assert_eq!(read().str_at("wallet_status"), Some("ready"));
    let mut calls = 0;
    refresh_wallet(
        &dir.join("no-current-login"),
        &dir,
        now + 1,
        true,
        Some(&format!("dsh:grant:{id}")),
        |t| {
            calls += 1;
            query(t)
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    let result = read();
    assert!(result.get("wallet_id").is_none());
    let old = result.get_path(&["wallet_history", &id]).unwrap();
    assert_eq!(old.int_at("wallet_at"), Some(now + 1));
    assert_eq!(old.str_at("wallet_status"), Some("ready"));
    assert!(!result
        .to_compact()
        .unwrap()
        .contains(&retained(&dir, &id).unwrap()));
    eprintln!("current and detached grant queries succeeded");
}

#[test]
fn requires_official_grant_and_valid_wallets() {
    let doc="records:\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      issuer: https://platform.deepseek.com\n      version: 1\n      token: fixture";
    assert!(parse_grant(doc).is_some());
    assert!(parse_grant(&doc.replace("deepseek.com", "deepseek.com.invalid")).is_none());
    let json = r#"{"code":0,"data":{"biz_code":0,"biz_data":{"normal_wallets":[{"currency":"CNY","balance":"1.25"}],"bonus_wallets":[]}}}"#;
    assert!(wallets(&Json::parse(json).unwrap()).is_some());
    assert!(wallets(&Json::parse(&json.replace("1.25", "NaN")).unwrap()).is_none());
}

#[test]
fn retained_wallets_are_bound_to_the_selected_grant_and_revoked_individually() {
    let dir = std::env::temp_dir().join(format!("nx-wallet-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let src = dir.join("grant.yaml");
    for token in ["fixture1", "fixture2"] {
        fs::write(&src,format!("records:\n  deepseek-account-platform/default:\n    kind: grant\n    payload:\n      issuer: https://platform.deepseek.com\n      version: 1\n      token: {token}")).unwrap();
        refresh_wallet(&src, &dir, 1, false, None, |t| {
            assert_eq!(t, token);
            Reply::Ready(Json::Array(vec![]))
        })
        .unwrap();
    }
    refresh_wallet(&src, &dir, 2, true, Some("dsh"), |_| {
        panic!("device refresh must not use any grant")
    })
    .unwrap();
    let first = fingerprint("fixture1");
    let second = fingerprint("fixture2");
    let path = secret_path(&dir, &first);
    let raw = fs::read(&path).unwrap();
    fs::write(
        &path,
        br#"{"protection":"dpapi-current-user","nx_dsh_wallet_v1":"fixture1"}"#,
    )
    .unwrap();
    assert!(retained(&dir, &first).is_none());
    fs::write(&path, &raw).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("fixture1"));
    fs::copy(secret_path(&dir, &second), &path).unwrap();
    assert!(retained(&dir, &first).is_none());
    fs::write(&path, raw).unwrap();
    refresh_wallet(
        &src,
        &dir,
        3,
        true,
        Some(&format!("dsh:grant:{first}")),
        |t| {
            assert_eq!(t, "fixture1");
            Reply::Revoked
        },
    )
    .unwrap();
    assert!(!path.exists() && retained(&dir, &second).is_some());
    let mut report = crate::ports::empty_agent_usage_report();
    logs::enrich(&mut report, &dir);
    let rows = report.get("rows").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.bool_at("active") == Some(false)
        && r.str_at("wallet_status") == Some("reauth")
        && r.int_at("wallet_at") == Some(1)));
    fs::remove_dir_all(dir).unwrap();
}
