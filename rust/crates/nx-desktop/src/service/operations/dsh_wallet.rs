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
}
impl Probe {
    pub(super) fn refresh(&mut self, home: &Path, data: &Path, now: i64, force: bool) {
        if let Some(task) = &self.task {
            if matches!(task.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return;
            }
            self.task = None;
        }
        if !force && self.last.is_some_and(|t| (0..300).contains(&(now - t))) {
            return;
        }
        self.last = Some(now);
        let credentials = home.join(".dsh/.credentials.yaml");
        let path = data.join("dsh-balance.json");
        if !credentials.is_file() && !path.is_file() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        std::thread::spawn(move || {
            let _ = refresh_wallet(&credentials, &path, now);
            let _ = tx.send(());
        });
    }
}
fn refresh_wallet(credentials: &Path, path: &Path, now: i64) -> Option<()> {
    let token = grant(credentials);
    let mut state = logs::source(path.to_owned()).unwrap_or(Json::Object(vec![]));
    let id = token
        .as_ref()
        .map(|t| nx_vault::sha256::digest_hex(t.as_bytes()));
    if id.is_none() || state.str_at("wallet_id") != id.as_deref() {
        for field in ["wallet_id", "wallets", "wallet_at"] {
            state.remove(field);
        }
        state.set("wallet_status", "signed-out".into());
        nx_vault::atomic::atomic_replace(path, &state.to_bytes().ok()?, true).ok()?;
    }
    let token = token?;
    let response = crate::quota_net::dsh_wallet(&token).ok()?;
    if grant(credentials).as_deref() != Some(&token) {
        return None;
    }
    let value = Json::parse_bytes(&response.body).ok();
    if response.status == 401 || value.as_ref().and_then(|v| v.int_at("code")) == Some(40003) {
        state.remove("wallets");
        state.remove("wallet_at");
        state.set("wallet_status", "signed-out".into());
    } else if response.status == 200 {
        let rows = wallets(&value?)?;
        state.set("wallets", rows);
        state.set("wallet_status", "ready".into());
        state.set("wallet_id", id?.into());
        state.set("wallet_at", now.into());
    } else {
        return None;
    }
    nx_vault::atomic::atomic_replace(path, &state.to_bytes().ok()?, true).ok()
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
