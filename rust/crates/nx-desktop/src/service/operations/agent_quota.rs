//! Read-only quota probes, independent of the slower local transcript scan.
use super::*;
use crate::resume_dispatch::{NativeOrcaCli, OrcaCliRunner};
use std::sync::mpsc;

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
        let local = home.join("AppData/Local");
        let orca = local.join("Programs/orca/resources/bin/orca.exe");
        let Some(agy) = [
            local.join("agy/bin/agy.exe"),
            local.join("Programs/Antigravity/bin/agy.exe"),
            home.join(".local/bin/agy.exe"),
            home.join(".antigravity/bin/agy.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file()) else {
            return;
        };
        if !orca.is_file()
            || !orca.is_absolute()
            || nx_vault::atomic::assert_safe_path(&orca).is_err()
            || nx_vault::atomic::assert_safe_path(&agy).is_err()
        {
            return;
        }
        self.last = Some(now);
        let path = data.join("agent-quota.json");
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        std::thread::spawn(move || {
            let mut cli = NativeOrcaCli::new(agy);
            cli.timeout_ms = 25000;
            if let Some(result) = read(&NativeOrcaCli::new(orca), &cli, &path, now) {
                if let Ok(bytes) = result.to_bytes() {
                    let _ = nx_vault::atomic::atomic_replace(&path, &bytes, true);
                }
            }
            let _ = tx.send(());
        });
    }
}

fn accounts(cli: &dyn OrcaCliRunner) -> Option<(Json, String)> {
    let reply = cli
        .run(&["account", "list", "--agent", "antigravity"])
        .ok()?;
    if reply.bool_at("ok") != Some(true) {
        return None;
    }
    let result = reply.get("result")?;
    let active = result.str_at("activeAccountId")?;
    let mut rows = vec![];
    let mut current = None;
    for entry in result.get("accounts")?.as_array()? {
        let uid = entry.str_at("id")?;
        let email = entry.str_at("email")?;
        let (user, domain) = email.split_once('@')?;
        let name = format!(
            "{}***{}@{}",
            user.chars().take(3).collect::<String>(),
            user.chars()
                .skip(user.chars().count().saturating_sub(2))
                .collect::<String>(),
            domain
        );
        let key = format!(
            "antigravity:{}",
            nx_vault::sha256::digest_hex(uid.as_bytes())
        );
        if uid == active {
            if current.is_some()
                || !result
                    .get("currentAccount")?
                    .str_at("email")?
                    .eq_ignore_ascii_case(email)
            {
                return None;
            }
            current = Some(key.clone());
        }
        rows.push(Json::object([
            ("id", key.into()),
            ("name", name.into()),
            ("active", (uid == active).into()),
        ]));
    }
    Some((Json::Array(rows), current?))
}

fn read(orca: &dyn OrcaCliRunner, agy: &dyn OrcaCliRunner, path: &Path, now: i64) -> Option<Json> {
    let (_, id) = accounts(orca)?;
    let reply = agy.run(&["usage"]).ok()?;
    if reply.str_at("status") != Some("SUCCESS") {
        return None;
    }
    let mut groups = vec![];
    for group in reply.get_path(&["command", "data", "groups"])?.as_array()? {
        let label = match group.str_at("name") {
            Some("Gemini Models") => "Gemini",
            Some("Claude and GPT models") => "Claude & GPT",
            _ => continue,
        };
        let mut buckets = vec![];
        for b in group.get("buckets")?.as_array()? {
            let Some(window @ ("5h" | "weekly")) = b.str_at("window") else {
                continue;
            };
            let Some(value) = b
                .number_at("remaining_fraction")
                .filter(|n| (0.0..=1.0).contains(n))
            else {
                continue;
            };
            let reset = b
                .str_at("reset_time")
                .filter(|s| {
                    s.len() <= 48
                        && s.bytes()
                            .all(|c| c.is_ascii_digit() || b"TZ:+.-".contains(&c))
                })
                .map(Json::from)
                .unwrap_or(Json::Null);
            buckets.push(Json::object([
                ("window", window.into()),
                ("remaining_fraction", Json::Float(value)),
                ("reset_time", reset),
            ]));
        }
        if !buckets.is_empty() {
            groups.push(Json::object([
                ("name", label.into()),
                ("buckets", Json::Array(buckets)),
            ]));
        }
    }
    if groups.is_empty() {
        return None;
    }
    let (rows, after) = accounts(orca)?;
    if after != id {
        return None;
    }
    let saved = logs::source(path.to_path_buf());
    let mut snapshots = Json::Object(vec![]);
    for row in rows.as_array()? {
        let key = row.str_at("id")?;
        if let Some(q) = saved.as_ref().and_then(|v| v.get_path(&["snapshots", key])) {
            snapshots.set(key, q.clone());
        }
    }
    snapshots.set(
        &id,
        Json::object([("updated_at", now.into()), ("groups", Json::Array(groups))]),
    );
    Some(Json::object([("accounts", rows), ("snapshots", snapshots)]))
}
#[test]
#[ignore = "requires installed local quota tools"]
fn inspect_live_quota() {
    let home = PathBuf::from(std::env::var_os("NX_TEST_HOME").unwrap());
    let local = home.join("AppData/Local");
    let orca = NativeOrcaCli::new(local.join("Programs/orca/resources/bin/orca.exe"));
    let mut agy = NativeOrcaCli::new(local.join("agy/bin/agy.exe"));
    agy.timeout_ms = 25000;
    assert!(accounts(&orca).is_some(), "account list");
    let data = PathBuf::from(std::env::var_os("NX_TEST_DATA").unwrap());
    let report = read(&orca, &agy, &data.join("agent-quota.json"), 1).expect("live quota");
    let rows = report.get("accounts").unwrap().as_array().unwrap();
    let id = rows
        .iter()
        .find(|v| v.bool_at("active") == Some(true))
        .unwrap()
        .str_at("id")
        .unwrap();
    eprintln!(
        "accounts={} snapshots={} active_groups={}",
        rows.len(),
        report.get("snapshots").unwrap().as_object().unwrap().len(),
        report
            .get_path(&["snapshots", id, "groups"])
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resume_dispatch::CliFailure;
    use std::cell::Cell;

    struct Fake {
        calls: Cell<usize>,
        change: bool,
    }
    impl OrcaCliRunner for Fake {
        fn run(&self, args: &[&str]) -> std::result::Result<Json, CliFailure> {
            if args == ["usage"] {
                return Ok(Json::parse(r#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.56},{"window":"weekly","remaining_fraction":1.5}]}]}}}"#).unwrap());
            }
            assert_eq!(args, ["account", "list", "--agent", "antigravity"]);
            let uid = if self.change && self.calls.replace(1) > 0 {
                "two"
            } else {
                "one"
            };
            Ok(Json::parse(&r#"{"ok":true,"result":{"accounts":[{"id":"uid","email":"example@example.test"}],"activeAccountId":"uid","currentAccount":{"email":"example@example.test"}}}"#.replace("uid",uid)).unwrap())
        }
    }
    #[test]
    fn only_publish_verified_active_quota() {
        let cli = Fake {
            calls: Cell::new(0),
            change: false,
        };
        let path = std::env::temp_dir().join("nx-missing-quota-fixture");
        let value = read(&cli, &cli, &path, 123).unwrap();
        let text = value.to_compact().unwrap();
        assert!(text.contains("0.56") && !text.contains("1.5") && !text.contains("example@"));
        let changed = Fake {
            calls: Cell::new(0),
            change: true,
        };
        assert!(read(&changed, &cli, &path, 123).is_none());
    }
}
