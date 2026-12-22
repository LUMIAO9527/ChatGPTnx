//! Read-only quota probes, independent of the slower local transcript scan.
use super::*;
use crate::resume_dispatch::run_local_tool;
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
        let Some(agy) = installed(home) else {
            return;
        };
        self.last = Some(now);
        let path = data.join("agent-quota.json");
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        std::thread::spawn(move || {
            let saved = logs::source(path.clone());
            let report = read(saved.as_ref(), now, |args| {
                run_local_tool(&agy, args, if args[0] == "usage" { 25000 } else { 8000 })
            });
            if let Some(result) = report {
                if saved.as_ref() != Some(&result) {
                    if let Ok(bytes) = result.to_bytes() {
                        if bytes.len() <= 2_097_152 {
                            let _ = nx_vault::atomic::atomic_replace(&path, &bytes, true);
                        }
                    }
                }
            }
            let _ = tx.send(());
        });
    }
}
fn installed(home: &Path) -> Option<PathBuf> {
    let local = home.join("AppData/Local");
    [
        local.join("agy/bin/agy.exe"),
        local.join("Programs/Antigravity/bin/agy.exe"),
        home.join(".local/bin/agy.exe"),
        home.join(".antigravity/bin/agy.exe"),
    ]
    .into_iter()
    .find(|p| p.is_absolute() && p.is_file() && nx_vault::atomic::assert_safe_path(p).is_ok())
}

#[derive(PartialEq, Debug)]
struct Account {
    id: String,
    name: String,
}

fn identity(output: &[u8]) -> Option<Account> {
    let line = std::str::from_utf8(output).ok()?.trim();
    let text = line.strip_prefix("Signed in as ")?;
    let email = text.split_whitespace().next()?.to_ascii_lowercase();
    let (user, domain) = email.split_once('@')?;
    if email.len() > 254
        || user.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || !domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
        || line.matches('@').count() != 1
    {
        return None;
    }
    let name = if user.len() > 5 {
        format!("{}***{}@{domain}", &user[..3], &user[user.len() - 2..])
    } else {
        format!("{}***@{domain}", &user[..1])
    };
    Some(Account {
        id: format!(
            "antigravity:{}",
            nx_vault::sha256::digest_hex(format!("agy:{email}").as_bytes())
        ),
        name,
    })
}

fn read(
    saved: Option<&Json>,
    now: i64,
    mut run: impl FnMut(&[&str]) -> Option<Vec<u8>>,
) -> Option<Json> {
    let status = ["login", "--status"];
    let before = run(&status).and_then(|s| identity(&s));
    let quota = before
        .as_ref()
        .and_then(|_| run(&["usage", "--json"]))
        .and_then(|s| Json::parse_bytes(&s).ok())
        .and_then(|v| groups(&v));
    let after = if before.is_some() {
        run(&status).and_then(|s| identity(&s))
    } else {
        None
    };
    let verified = after.as_ref().filter(|a| Some(*a) == before.as_ref());
    let mut rows = Vec::new();
    let mut snapshots = Json::Object(vec![]);
    let old = saved
        .and_then(|v| v.get("accounts"))
        .and_then(Json::as_array)
        .unwrap_or_default();
    if old.is_empty() && verified.is_none() {
        return None;
    }
    // Replace a unique legacy display placeholder only with a fresh reading.
    // A masked display name is never an identity or a source of quota values.
    let replace = verified.filter(|a| {
        quota.is_some()
            && old
                .iter()
                .filter(|r| r.str_at("name") == Some(&a.name))
                .count()
                == 1
    });
    for row in old {
        let Some(key) = row.str_at("id") else {
            continue;
        };
        if row.str_at("source").is_none()
            && replace.is_some_and(|a| row.str_at("name") == Some(&a.name) && key != a.id)
        {
            continue;
        }
        if !verified.is_some_and(|a| key == a.id) {
            let mut item = row.clone();
            item.set("active", false.into());
            rows.push(item);
        }
        if let Some(q) = saved.and_then(|v| v.get_path(&["snapshots", key])) {
            snapshots.set(key, q.clone());
        }
    }
    if let Some(account) = verified {
        if let Some(groups) = quota {
            snapshots.set(
                &account.id,
                Json::object([("updated_at", now.into()), ("groups", groups)]),
            );
        }
        rows.insert(
            0,
            Json::object([
                ("id", account.id.as_str().into()),
                ("name", account.name.as_str().into()),
                ("active", true.into()),
                ("source", "agy".into()),
            ]),
        );
    }
    Some(Json::object([
        ("accounts", Json::Array(rows)),
        ("snapshots", snapshots),
    ]))
}

fn groups(reply: &Json) -> Option<Json> {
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
    (!groups.is_empty()).then_some(Json::Array(groups))
}
#[cfg(test)]
mod tests {
    use super::*;
    const FIRST: &[u8] = b"Signed in as example@example.test (Google OAuth).";
    const SECOND: &[u8] = b"Signed in as example2@example.test (Google OAuth).";
    const USAGE:&[u8]=br#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.56},{"window":"weekly","remaining_fraction":1.5}]}]}}}"#;
    fn simulate(saved: Option<&Json>, first: &[u8], second: &[u8], now: i64) -> Option<Json> {
        let mut replies = [first, USAGE, second].into_iter();
        read(saved, now, |args| {
            assert!(args == ["login", "--status"] || args == ["usage", "--json"]);
            replies.next().map(|v| v.to_vec())
        })
    }
    #[test]
    fn clean_install_tracks_local_accounts_and_rejects_cross_identity_results() {
        let first = simulate(None, FIRST, FIRST, 1).unwrap();
        let text = first.to_compact().unwrap();
        assert!(text.contains("0.56") && !text.contains("1.5") && !text.contains("example@"));
        let changed = simulate(Some(&first), FIRST, SECOND, 2).unwrap();
        assert_eq!(changed.get("snapshots"), first.get("snapshots"));
        let both = simulate(Some(&changed), SECOND, SECOND, 3).unwrap();
        let again = simulate(Some(&both), FIRST, FIRST, 4).unwrap();
        let rows = again.get("accounts").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].bool_at("active"), Some(true));
        assert_eq!(rows[1].bool_at("active"), Some(false));
        assert_eq!(
            again.get("snapshots").unwrap().as_object().unwrap().len(),
            2
        );
        assert!(simulate(None, b"Signed out", SECOND, 5).is_none());
        assert!(identity(b"Signed in as a@b.test c@d.test").is_none());
    }
    #[test]
    fn legacy_placeholder_never_supplies_a_new_accounts_quota() {
        let legacy=Json::parse(r#"{"accounts":[{"id":"old","name":"exa***le@example.test","active":true},{"id":"other","name":"other"}],"snapshots":{"old":{"updated_at":1},"other":{"updated_at":2}}}"#).unwrap();
        let report = simulate(Some(&legacy), FIRST, FIRST, 3).unwrap();
        assert_eq!(report.get("accounts").unwrap().as_array().unwrap().len(), 2);
        assert_eq!(
            report.get_path(&["snapshots", "other", "updated_at"]),
            Some(&Json::Int(2))
        );
        assert!(report.get_path(&["snapshots", "old"]).is_none());
    }
    #[test]
    #[ignore = "requires a signed-in Antigravity installation"]
    fn inspect_live_quota() {
        let home = PathBuf::from(std::env::var_os("NX_TEST_HOME").unwrap());
        let agy = installed(&home).unwrap();
        let mut calls = 0;
        let value = read(None, 1, |args| {
            assert!(args == ["login", "--status"] || args == ["usage", "--json"]);
            calls += 1;
            run_local_tool(&agy, args, 25000)
        })
        .expect("standalone account");
        assert_eq!(calls, 3);
        let rows = value.get("accounts").unwrap().as_array().unwrap();
        let key = rows[0].str_at("id").unwrap();
        let groups = value
            .get_path(&["snapshots", key, "groups"])
            .unwrap()
            .as_array()
            .unwrap();
        assert!(!groups.is_empty());
        eprintln!(
            "standalone accounts={} quota groups={}",
            rows.len(),
            groups.len()
        );
    }
}
