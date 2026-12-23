//! Read-only quota probes, independent of the slower local transcript scan.
use super::*;
use crate::resume_dispatch::run_local_tool;
use nx_providers::refresh_schedule::{Queues, Role};
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc;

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
        if !force && self.last.is_some_and(|t| (0..30).contains(&(now - t))) {
            return;
        }
        let agy = installed(home);
        let orca = home.join("AppData/Local/Programs/orca/resources/bin/orca.exe");
        let orca = (orca.is_absolute()
            && orca.is_file()
            && nx_vault::atomic::assert_safe_path(&orca).is_ok())
        .then_some(orca);
        if agy.is_none() && orca.is_none() {
            return;
        }
        self.last = Some(now);

        let path = data.join("agent-quota.json");
        let (tx, rx) = mpsc::channel();
        self.task = Some(rx);
        std::thread::spawn(move || {
            let roster = orca.as_ref().and_then(|exe| {
                let reply = run_local_tool(exe, &["account", "list", "--json"], 10000)?;
                Roster::parse(&Json::parse_bytes(&reply).ok()?)
            });
            update_cache(
                &path,
                roster.as_ref(),
                now,
                force,
                target.as_deref(),
                |args| {
                    run_local_tool(
                        agy.as_ref()?,
                        args,
                        if args[0] == "usage" { 25000 } else { 8000 },
                    )
                },
            );
            let _ = tx.send(());
        });
    }
}

fn update_cache(
    path: &Path,
    roster: Option<&Roster>,
    now: i64,
    force: bool,
    target: Option<&str>,
    mut run: impl FnMut(&[&str]) -> Option<Vec<u8>>,
) {
    let saved = logs::source(path.to_owned());
    if saved.is_none() && path.exists() {
        return;
    }
    let previous = saved.as_ref().filter(|s| {
        !is_managed(s)
            && s.get("accounts")
                .and_then(Json::as_array)
                .is_none_or(|rows| rows.iter().all(|r| r.str_at("source") == Some("agy")))
    });
    let report = if let Some(roster) = roster.filter(|r| !r.accounts.is_empty() || !r.local) {
        Some(roster.reconcile(saved.as_ref(), now, force, target, &mut run))
    } else if roster.is_none() && saved.is_some() && previous.is_none() {
        None
    } else {
        if let Some(s) = previous.filter(|_| !force) {
            if run(&["login", "--status"])
                .and_then(|bytes| identity(&bytes))
                .is_some_and(|current| {
                    s.get("accounts")
                        .and_then(Json::as_array)
                        .is_some_and(|rows| {
                            rows.iter().any(|entry| {
                                entry.bool_at("active") == Some(true)
                                    && entry.str_at("id") == Some(current.id.as_str())
                            })
                        })
                        && fresh(s.get_path(&["snapshots", &current.id]), now)
                })
            {
                return;
            }
        }
        read(previous, now, target, &mut run).or_else(|| {
            saved
                .as_ref()
                .filter(|_| roster.is_some() && previous.is_none())
                .map(|_| empty_managed())
        })
    };
    if let Some(bytes) = report
        .filter(|result| saved.as_ref() != Some(result))
        .and_then(|result| result.to_bytes().ok())
        .filter(|bytes| bytes.len() <= 2_097_152)
    {
        let _ = nx_vault::atomic::atomic_replace(path, &bytes, true);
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
    if line.matches('@').count() != 1 {
        return None;
    }
    let email = text.split_whitespace().next()?.to_ascii_lowercase();
    account_email(&email)
}
pub(super) fn email_key(email: &str) -> Option<(String, String)> {
    let a = account_email(&email.trim().to_ascii_lowercase())?;
    Some((a.id, a.name))
}
fn account_email(email: &str) -> Option<Account> {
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
        || email.matches('@').count() != 1
    {
        return None;
    }
    let name = if user.len() > 5 {
        format!("{}***{}@{domain}", &user[..3], &user[user.len() - 2..])
    } else {
        format!("{}***@{domain}", &user[..1])
    };
    Some(Account {
        id: key(&format!("agy:{email}")),
        name,
    })
}

fn key(identity: &str) -> String {
    format!(
        "antigravity:{}",
        nx_vault::sha256::digest_hex(identity.as_bytes())
    )
}

fn is_managed(cache: &Json) -> bool {
    cache.bool_at("orca_managed") == Some(true) || cache.int_at("version") == Some(2)
}

fn empty_managed() -> Json {
    Json::object([
        ("orca_managed", true.into()),
        ("accounts", Json::Array(vec![])),
        ("snapshots", Json::Object(vec![])),
    ])
}

fn fresh(reading: Option<&Json>, now: i64) -> bool {
    reading.is_some_and(|q| {
        q.str_at("source") != Some("orca")
            && q.bool_at("stale") != Some(true)
            && Role::Active.fresh(now, q.int_at("updated_at"))
    })
}

struct Roster {
    accounts: Vec<Json>,
    aliases: BTreeMap<String, String>,
    usage_ids: BTreeMap<String, String>,
    active: Option<(String, String)>,
    readings: Json,
    local: bool,
}

impl Roster {
    fn parse(reply: &Json) -> Option<Self> {
        if reply.bool_at("ok") != Some(true) {
            return None;
        }
        let result = reply.get("result")?;
        let provider = result.get("antigravity")?;
        let entries = provider.get("accounts")?.as_array()?;
        let active_id = provider.str_at("activeAccountId");
        let mut subjects = BTreeMap::<String, HashSet<&str>>::new();
        let mut inputs = Vec::new();
        for entry in entries {
            let uid = entry.str_at("id").filter(|s| !s.is_empty())?;
            let email = entry.str_at("email")?.trim().to_ascii_lowercase();
            let account = account_email(&email)?;
            let subject = entry.str_at("subject").filter(|s| !s.is_empty());
            if let Some(subject) = subject {
                subjects.entry(email.clone()).or_default().insert(subject);
            }
            inputs.push((uid, email, account, subject));
        }
        let mut roster = Self {
            accounts: vec![],
            aliases: BTreeMap::new(),
            usage_ids: BTreeMap::new(),
            active: None,
            readings: Json::Object(vec![]),
            local: matches!(
                result
                    .get_path(&["rateLimits", "antigravityTarget", "runtime"])
                    .and_then(Json::as_str),
                None | Some("host")
            ),
        };
        let mut raw_ids = BTreeMap::new();
        for (uid, email, account, subject) in inputs {
            let known = subjects.get(&email);
            let unambiguous = known.is_none_or(|values| values.len() < 2);
            let subject = subject.or_else(|| known.filter(|_| unambiguous)?.iter().next().copied());
            let email_key = key(&format!("email:{email}"));
            let id =
                subject.map_or_else(|| email_key.clone(), |sub| key(&format!("subject:{sub}")));
            if raw_ids.insert(uid, id.clone()).is_some() {
                return None;
            }
            roster.aliases.insert(key(uid), id.clone());
            if unambiguous {
                roster.aliases.insert(email_key, id.clone());
                roster.aliases.insert(account.id.clone(), id.clone());
                roster.usage_ids.insert(account.id.clone(), id.clone());
            }
            let role = Role::for_account(uid, active_id, None);
            let active = role == Role::Active;
            if active {
                // agy login --status reports only an email. For an ambiguous
                // email, use only Orca readings keyed by the exact account ID.
                if unambiguous {
                    roster.active = Some((id.clone(), account.id));
                }
                roster.accounts.retain(|row| row.str_at("id") != Some(&id));
            }
            if !roster
                .accounts
                .iter()
                .any(|row| row.str_at("id") == Some(&id))
            {
                let row = Json::object([
                    ("id", id.into()),
                    ("name", account.name.into()),
                    ("active", active.into()),
                ]);
                if active {
                    roster.accounts.insert(0, row);
                } else {
                    roster.accounts.push(row);
                }
            }
        }
        for item in result
            .get_path(&["rateLimits", "antigravityAccounts"])
            .and_then(Json::as_array)
            .unwrap_or_default()
        {
            if let (Some(id), Some(reading)) = (
                item.str_at("accountId").and_then(|uid| raw_ids.get(uid)),
                item.get("rateLimits").and_then(orca_reading),
            ) {
                keep_latest(&mut roster.readings, id, &reading);
            }
        }
        Some(roster)
    }

    fn reconcile(
        &self,
        saved: Option<&Json>,
        now: i64,
        force: bool,
        target: Option<&str>,
        run: &mut impl FnMut(&[&str]) -> Option<Vec<u8>>,
    ) -> Json {
        let mut accounts = self.accounts.clone();
        let mut snapshots = self.readings.clone();
        for (key, reading) in saved
            .and_then(|s| s.get("snapshots"))
            .and_then(Json::as_object)
            .unwrap_or_default()
        {
            if accounts.iter().any(|row| row.str_at("id") == Some(key)) {
                keep_latest(&mut snapshots, key, reading);
            } else if let Some(id) = self.aliases.get(key) {
                keep_latest(&mut snapshots, id, reading);
            }
        }
        let mut queues = Queues::default();
        let active = self.active.as_ref().map(|(id, _)| id.as_str());
        for row in &accounts {
            let Some(id) = row.str_at("id") else { continue };
            let role = Role::for_account(id, active, None);
            let reading = snapshots.get(id);
            if force || !fresh(reading, now) {
                queues[role.index()]
                    .insert(id, (0, reading.and_then(|q| q.int_at("updated_at")), None));
            }
        }
        // Orca publishes Pool readings in its roster. Only the current local
        // login can be queried through agy; cached identities cannot authorize it.
        let selected = queues.select(
            Role::Active,
            0,
            |entry| *entry,
            |id| {
                self.local
                    && target.is_none_or(|t| {
                        t == *id || self.aliases.get(t).is_some_and(|a| a.as_str() == *id)
                    })
            },
        );
        if let Some((id, email_id)) = self
            .active
            .as_ref()
            .filter(|(id, _)| selected == Some(id.as_str()))
        {
            let status = ["login", "--status"];
            let before = run(&status).and_then(|s| identity(&s));
            if before.as_ref().is_some_and(|a| &a.id == email_id) {
                let quota =
                    run(&["usage", "--json"]).and_then(|v| groups(&Json::parse_bytes(&v).ok()?));
                let after = run(&status).and_then(|s| identity(&s));
                if let Some(groups) = quota.filter(|_| after == before) {
                    snapshots.set(
                        id,
                        Json::object([
                            ("groups", groups),
                            ("updated_at", now.into()),
                            ("source", "agy".into()),
                        ]),
                    );
                } else {
                    accounts[0].set("failed", true.into());
                }
            }
        }
        Json::object([
            ("orca_managed", true.into()),
            ("accounts", Json::Array(accounts)),
            ("snapshots", snapshots),
            (
                "usage_ids",
                Json::object(
                    self.usage_ids
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str().into())),
                ),
            ),
        ])
    }
}

fn keep_latest(snapshots: &mut Json, id: &str, candidate: &Json) {
    if candidate.int_at("updated_at").is_some_and(|updated| {
        snapshots
            .get(id)
            .and_then(|v| v.int_at("updated_at"))
            .is_none_or(|old| updated > old)
    }) {
        snapshots.set(id, candidate.clone());
    }
}

fn orca_reading(reading: &Json) -> Option<Json> {
    if reading.str_at("status") != Some("ok") {
        return None;
    }
    let updated = reading.int_at("updatedAt").filter(|v| *v > 0)? / 1000;
    let buckets = reading.get("buckets")?.as_array()?;
    let mut groups = Vec::new();
    for (group, name) in [
        ("Gemini Models", "Gemini"),
        ("Claude and GPT models", "Claude & GPT"),
    ] {
        let mut windows = Vec::new();
        for (minutes, window) in [(300, "5h"), (10080, "weekly")] {
            if let Some((used, reset)) = buckets.iter().find_map(|b| {
                (b.str_at("group") == Some(group) && b.int_at("windowMinutes") == Some(minutes))
                    .then_some(())?;
                let used = b
                    .number_at("usedPercent")
                    .filter(|num| (0.0..=100.0).contains(num))?;
                let reset = b
                    .int_at("resetsAt")
                    .filter(|t| (1..=8_640_000_000_000_000).contains(t));
                Some((used, reset))
            }) {
                windows.push(Json::object([
                    ("window", window.into()),
                    ("remaining_fraction", Json::Float((100.0 - used) / 100.0)),
                    ("reset_time", reset.map_or(Json::Null, Json::Int)),
                ]));
            }
        }
        if !windows.is_empty() {
            groups.push(Json::object([
                ("name", name.into()),
                ("buckets", Json::Array(windows)),
            ]));
        }
    }
    (!groups.is_empty()).then(|| {
        Json::object([
            ("groups", Json::Array(groups)),
            ("updated_at", updated.into()),
            ("source", "orca".into()),
            ("stale", true.into()),
        ])
    })
}

fn read(
    saved: Option<&Json>,
    now: i64,
    target: Option<&str>,
    mut run: impl FnMut(&[&str]) -> Option<Vec<u8>>,
) -> Option<Json> {
    let status = ["login", "--status"];
    let before = run(&status).and_then(|s| identity(&s));
    if target.is_some_and(|id| before.as_ref().is_none_or(|a| a.id != id)) {
        return None;
    }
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
    // A masked label is never sufficient evidence to merge accounts.
    for row in old {
        let Some(key) = row.str_at("id") else {
            continue;
        };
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
        let failed = quota.is_none();
        if let Some(groups) = quota {
            snapshots.set(
                &account.id,
                Json::object([
                    ("updated_at", now.into()),
                    ("groups", groups),
                    ("source", "agy".into()),
                ]),
            );
        }
        rows.insert(
            0,
            Json::object([
                ("id", account.id.as_str().into()),
                ("name", account.name.as_str().into()),
                ("active", true.into()),
                ("source", "agy".into()),
                ("failed", failed.into()),
            ]),
        );
    }
    Some(Json::object([
        ("orca_managed", false.into()),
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
    const ORCA: &str = r#"{"ok":true,"result":{
        "antigravity":{"activeAccountId":"current","accounts":[
            {"id":"alias","email":" EXAMPLE@example.test ","subject":"google-one"},
            {"id":"current","email":"example@example.test","subject":"google-one"},
            {"id":"email-alias","email":"Example@example.test"},
            {"id":"inactive","email":"example2@example.test","subject":"google-two"},
            {"id":"distinct","email":"examplesle@example.test","subject":"google-three"},
            {"id":"fallback","email":"FALLBACK@example.test"}
        ]},
        "rateLimits":{"antigravityTarget":{"runtime":"host"},"antigravityAccounts":[
            {"accountId":"inactive","rateLimits":{"status":"ok","updatedAt":42000,"buckets":[
                {"group":"Gemini Models","windowMinutes":300,"usedPercent":100,"resetsAt":123000},
                {"group":"Claude and GPT models","windowMinutes":10080,"usedPercent":15},
                {"group":"Gemini Models","windowMinutes":10080,"usedPercent":140}
            ]}}
        ]}
    }}"#;

    #[test]
    fn orca_roster_deduplicates_by_subject_and_reads_inactive_cache() {
        let roster = Roster::parse(&Json::parse(ORCA).unwrap()).unwrap();
        let active = key("subject:google-one");
        let inactive = key("subject:google-two");
        assert_eq!(roster.accounts.len(), 4);
        assert_eq!(roster.accounts[0].str_at("id"), Some(active.as_str()));
        assert_eq!(
            roster.accounts[0].get("name"),
            roster.accounts[2].get("name")
        );
        assert_eq!(roster.aliases[&key("alias")], active);
        assert_eq!(roster.aliases[&key("email-alias")], active);
        assert_eq!(
            roster.aliases[&key("fallback")],
            key("email:fallback@example.test")
        );
        let result = roster.reconcile(None, 50, true, Some(&inactive), &mut |_| {
            panic!("inactive refresh must use only the Orca reading")
        });
        let reading = result.get_path(&["snapshots", &inactive]).unwrap();
        assert_eq!(reading.int_at("updated_at"), Some(42));
        assert_eq!(reading.str_at("source"), Some("orca"));
        assert_eq!(reading.bool_at("stale"), Some(true));
        let groups = reading.get("groups").unwrap().as_array().unwrap();
        let buckets = groups[0].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].number_at("remaining_fraction"), Some(0.0));
        assert_eq!(buckets[0].int_at("reset_time"), Some(123000));
    }

    #[test]
    fn orca_migration_rewrites_disk_cache_and_projects_timestamp_and_source() {
        let work = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        let dir = std::env::var_os("NX_AGY_TEST_TMP")
            .map_or_else(|| work.join("_wip/temp"), PathBuf::from)
            .join(format!(
                "nx-agy-migration-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        let path = dir.join("agent-quota.json");
        let roster = Roster::parse(&Json::parse(ORCA).unwrap()).unwrap();
        let old = key("alias");
        let standalone = key("agy:example@example.test");
        let orphan = key("removed");
        let active = key("subject:google-one");
        let inactive = key("subject:google-two");
        let reading = |at: i64| Json::object([("updated_at", at.into())]);
        let cache = Json::object([(
            "snapshots",
            Json::object([
                (old.as_str(), reading(15)),
                (standalone.as_str(), reading(21)),
                (orphan.as_str(), reading(99)),
            ]),
        )]);
        std::fs::write(&path, cache.to_bytes().unwrap()).unwrap();
        update_cache(&path, Some(&roster), 50, true, Some(&inactive), |_| None);
        let migrated = logs::source(path.clone()).unwrap();
        assert_eq!(
            migrated.get("accounts").unwrap().as_array().unwrap().len(),
            4
        );
        assert_eq!(
            migrated.get_path(&["snapshots", &active, "updated_at"]),
            Some(&Json::Int(21))
        );
        for removed in [&old, &orphan, &standalone] {
            assert!(migrated.get_path(&["snapshots", removed]).is_none());
        }

        let mut report = Json::object([(
            "rows",
            Json::Array(vec![Json::object([
                ("id", standalone.into()),
                ("platform", "antigravity".into()),
                ("tokens", "120".into()),
            ])]),
        )]);
        logs::enrich(&mut report, &dir);
        let rows = report.get("rows").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].str_at("tokens"), Some("120"));
        let quota = rows
            .iter()
            .find(|r| r.str_at("id") == Some(inactive.as_str()))
            .unwrap()
            .get("quota")
            .unwrap();
        assert_eq!(quota.int_at("updated_at"), Some(42));
        assert_eq!(quota.str_at("source"), Some("orca"));
        assert_eq!(quota.bool_at("stale"), Some(true));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn quota_boundary_rejects_email_only_proof_for_multiple_subjects() {
        let reply = ORCA.replace("example2@example.test", "EXAMPLE@example.test");
        for active_uid in ["current", "email-alias"] {
            let reply = reply.replace(
                "\"activeAccountId\":\"current\"",
                &format!("\"activeAccountId\":\"{active_uid}\""),
            );
            let roster = Roster::parse(&Json::parse(&reply).unwrap()).unwrap();
            let result = roster.reconcile(None, 50, true, None, &mut |args| {
                if args == ["login", "--status"] {
                    Some(FIRST.to_vec())
                } else {
                    panic!("email-only status must not authorize a quota probe");
                }
            });
            let rows = result.get("accounts").unwrap().as_array().unwrap();
            assert_eq!(rows[0].bool_at("active"), Some(true));
            assert!(result
                .get_path(&["snapshots", &key("subject:google-one")])
                .is_none());
            assert!(result
                .get_path(&["snapshots", &key("email:example@example.test")])
                .is_none());
            assert_eq!(
                result.get_path(&["snapshots", &key("subject:google-two"), "source"]),
                Some(&"orca".into())
            );
            assert!(roster
                .usage_ids
                .get(&key("agy:example@example.test"))
                .is_none());
        }
    }

    #[test]
    fn orca_active_quota_checks_which_login_responded() {
        let roster = Roster::parse(&Json::parse(ORCA).unwrap()).unwrap();
        let active = key("subject:google-one");
        let simulate = |after| {
            let mut answers = [FIRST, USAGE, after].into_iter();
            roster.reconcile(None, 50, true, Some(&active), &mut |_| {
                answers.next().map(Vec::from)
            })
        };
        assert!(simulate(SECOND).get_path(&["snapshots", &active]).is_none());
        assert_eq!(
            simulate(FIRST).get_path(&["snapshots", &active, "source"]),
            Some(&"agy".into())
        );
    }
    fn simulate(saved: Option<&Json>, first: &[u8], second: &[u8], now: i64) -> Option<Json> {
        let mut replies = [first, USAGE, second].into_iter();
        read(saved, now, None, |args| {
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
    fn targeted_refresh_never_queries_another_login() {
        let target = identity(FIRST).unwrap().id;
        let mut calls = 0;
        let report = read(None, 1, Some(&target), |args| {
            assert_eq!(args, ["login", "--status"]);
            calls += 1;
            Some(SECOND.to_vec())
        });
        assert_eq!(calls, 1);
        assert!(report.is_none());
    }
    #[test]
    fn legacy_placeholder_never_supplies_a_new_accounts_quota() {
        let legacy=Json::parse(r#"{"accounts":[{"id":"old","name":"exa***le@example.test","active":true},{"id":"other","name":"other"}],"snapshots":{"old":{"updated_at":1},"other":{"updated_at":2}}}"#).unwrap();
        let report = simulate(Some(&legacy), FIRST, FIRST, 3).unwrap();
        assert_eq!(report.get("accounts").unwrap().as_array().unwrap().len(), 3);
        assert_eq!(
            report.get_path(&["snapshots", "other", "updated_at"]),
            Some(&Json::Int(2))
        );
        assert!(report.get_path(&["snapshots", "old"]).is_some());
    }
    #[test]
    #[ignore = "requires a signed-in Antigravity installation"]
    fn inspect_live_quota() {
        let home = PathBuf::from(std::env::var_os("NX_TEST_HOME").unwrap());
        let agy = installed(&home).unwrap();
        let mut calls = 0;
        let value = read(None, 1, None, |args| {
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
