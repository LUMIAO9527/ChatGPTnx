use super::*;
use crate::ports::empty_agent_usage_report;
use std::{
    collections::{BTreeMap, HashSet},
    io::{BufRead, BufReader, Read},
    sync::mpsc,
};
#[derive(Default)]
pub(super) struct Cache {
    work: Option<mpsc::Receiver<(i64, Json)>>,
    ready: HashMap<i64, (i64, Json)>,
}
impl Cache {
    pub(super) fn read(
        &mut self,
        s: &Store,
        days: i64,
        now: i64,
        force: bool,
        home: Option<PathBuf>,
    ) -> Json {
        if let Some(rx) = &self.work {
            match rx.try_recv() {
                Ok((period, data)) => {
                    self.work = None;
                    self.ready.insert(period, (now, data));
                }
                Err(mpsc::TryRecvError::Disconnected) => self.work = None,
                _ => {}
            }
        }
        if force {
            self.ready.remove(&days);
        }
        if let Some((stamp, v)) = self.ready.get(&days) {
            if (0..300).contains(&(now - *stamp)) {
                return v.clone();
            }
        }
        if self.work.is_none() {
            let mut roots = vec![
                ("codex", s.codex_home().join("sessions")),
                ("codex", s.codex_home().join("archived_sessions")),
            ];
            if let Some(home) = home {
                roots.extend([
                    ("claude", home.join(".claude/projects")),
                    ("dsh", home.join(".dsh/sessions")),
                    ("antigravity", home.join(".gemini/antigravity/brain")),
                ]);
            }
            let (tx, rx) = mpsc::channel();
            self.work = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send((
                    days,
                    scan(
                        roots,
                        &usage::day(now - (days - 1) * 86400),
                        &usage::day(now),
                    ),
                ));
            });
        }
        let mut out = empty_agent_usage_report();
        out.set("pending", true.into());
        out.set("scanning", true.into());
        out
    }
}
#[derive(Default)]
struct Totals {
    input: u128,
    output: u128,
    cached: u128,
    daily: BTreeMap<String, u128>,
}
fn scan(roots: Vec<(&str, PathBuf)>, start: &str, end: &str) -> Json {
    let mut totals = BTreeMap::<&str, Totals>::new();
    let mut owners = BTreeMap::<String, Totals>::new();
    let mut seen = HashSet::new();
    for (agent, root) in roots {
        let mut paths = vec![root];
        while let Some(path) = paths.pop() {
            if nx_vault::atomic::assert_safe_path(&path).is_err() {
                continue;
            }
            if path.is_dir() {
                if let Ok(entries) = fs::read_dir(path) {
                    paths.extend(entries.flatten().map(|e| e.path()))
                }
                continue;
            }
            if path
                .extension()
                .is_none_or(|e| e != "jsonl" && !(agent == "antigravity" && e == "json"))
            {
                continue;
            }
            if agent == "codex"
                && !path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .starts_with("rollout-")
            {
                continue;
            }
            let Ok(file) = fs::File::open(path) else {
                continue;
            };
            let mut reader = BufReader::new(file);
            let mut line = vec![];
            let mut owner = None;
            let mut previous = 0;
            let mut skip = false;
            loop {
                line.clear();
                if reader
                    .by_ref()
                    .take(1024 * 1024)
                    .read_until(b'\n', &mut line)
                    .unwrap_or_default()
                    == 0
                {
                    break;
                }
                let more = line.len() == 1024 * 1024 && line.last() != Some(&b'\n');
                if skip || more {
                    skip = more;
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&line) else {
                    continue;
                };
                if !text.contains("session_meta")
                    && !text.contains("token_count")
                    && !text.contains("assistant/message")
                    && !text.contains("input_tokens")
                {
                    continue;
                }
                let Ok(event) = Json::parse_bytes(&line) else {
                    continue;
                };
                if agent == "codex" && event.str_at("type") == Some("session_meta") {
                    owner = event.get("payload").and_then(|p| {
                        let user = p.str_at("user_id")?;
                        let workspace = p.str_at("account_id")?;
                        if [user, workspace]
                            .iter()
                            .any(|s| s.is_empty() || s.contains('|'))
                        {
                            return None;
                        }
                        Some(nx_vault::sha256::digest_hex(
                            format!("{user}|{workspace}").as_bytes(),
                        ))
                    });
                    continue;
                }
                let stamp = event
                    .str_at("timestamp")
                    .or_else(|| event.str_at("created_at"))
                    .or_else(|| event.str_at("time"));
                let date = match stamp.and_then(|s| s.get(..10)) {
                    Some(d) => d.to_owned(),
                    None => match event.int_at("time") {
                        Some(ms) => usage::day(ms / 1000),
                        None => continue,
                    },
                };
                if date.as_str() < start
                    || date.as_str() > end
                    || !date.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                {
                    continue;
                }
                let (raw, subtract) = match agent {
                    "codex"
                        if event.get_path(&["payload", "type"]).and_then(Json::as_str)
                            == Some("token_count") =>
                    {
                        let Some(info) = event.get_path(&["payload", "info"]) else {
                            continue;
                        };
                        let Some(total) = info
                            .get("total_token_usage")
                            .and_then(|v| v.int_at("total_tokens"))
                        else {
                            continue;
                        };
                        let Some(last) = info.get("last_token_usage") else {
                            continue;
                        };
                        let delta = total.saturating_sub(previous);
                        previous = total;
                        if delta == 0 || delta > 0 && Some(delta) != last.int_at("total_tokens") {
                            continue;
                        }
                        (last, true)
                    }
                    "dsh" if event.str_at("type") == Some("assistant/message") => (
                        event.get_path(&["data", "usage"]).unwrap_or(&Json::Null),
                        false,
                    ),
                    "claude" if event.str_at("type") == Some("assistant") => (
                        event.get_path(&["message", "usage"]).unwrap_or(&Json::Null),
                        false,
                    ),
                    "antigravity"
                        if event.str_at("type") == Some("PLANNER_RESPONSE")
                            && event.str_at("status") == Some("DONE")
                            && event.str_at("source") == Some("MODEL") =>
                    {
                        (
                            &event,
                            event.int_at("total_tokens")
                                == event
                                    .int_at("input_tokens")
                                    .zip(event.int_at("output_tokens"))
                                    .and_then(|(i, o)| i.checked_add(o)),
                        )
                    }
                    _ => continue,
                };
                let num = |keys: &[&str]| {
                    keys.iter()
                        .find_map(|k| raw.int_at(k))
                        .unwrap_or_default()
                        .max(0) as u128
                };
                let cached = num(&[
                    "cached_input_tokens",
                    "cache_read_input_tokens",
                    "cacheReadTokens",
                    "cache_read_tokens",
                ]);
                let input =
                    num(&["input_tokens", "inputTokens"]) + num(&["cache_creation_input_tokens"]);
                let output = num(&["output_tokens", "outputTokens"]);
                let Some(input) = input.checked_sub(if subtract { cached } else { 0 }) else {
                    continue;
                };
                let total = input + cached + output;
                if total == 0 || !seen.insert(nx_vault::sha256::digest_hex(&line)) {
                    continue;
                }
                if let Some(id) = &owner {
                    let t = owners.entry(id.clone()).or_default();
                    t.input += input;
                    t.cached += cached;
                    t.output += output;
                    *t.daily.entry(date.clone()).or_default() += total;
                }
                let t = totals.entry(agent).or_default();
                t.input += input;
                t.cached += cached;
                t.output += output;
                *t.daily.entry(date).or_default() += total;
            }
        }
    }
    let mut report = empty_agent_usage_report();
    let mut stats = Json::Object(vec![]);
    let mut available = Json::Object(vec![]);
    let mut rows = vec![];
    let mut per_account = Json::Object(vec![]);
    for (name, t) in totals.into_iter().chain(
        owners
            .iter_mut()
            .map(|(name, t)| (name.as_str(), std::mem::take(t))),
    ) {
        let daily = t
            .daily
            .into_iter()
            .map(|(date, n)| {
                Json::object([
                    ("date", date.into()),
                    ("tokens", n.to_string().into()),
                    ("complete", true.into()),
                ])
            })
            .collect();
        let total = (t.input + t.output + t.cached).to_string();
        let mut row = Json::object([
            ("tokens", Json::from(&total)),
            ("input", t.input.to_string().into()),
            ("output", t.output.to_string().into()),
            ("cached", t.cached.to_string().into()),
            ("daily", Json::Array(daily)),
            ("models", Json::Array(vec![])),
            ("costs", Json::Array(vec![])),
        ]);
        if name.len() == 64 {
            per_account.set(name, row);
            continue;
        }
        stats.set(name, row.clone());
        available.set(name, true.into());
        row.set("platform", name.into());
        row.set("name", name.into());
        row.set("id", format!("agent:{name}").into());
        row.set("period_tokens", total.into());
        row.set("device_total", true.into());
        row.set("included", true.into());
        rows.push(row)
    }
    report.set("available", available);
    stats.set("codex_accounts", per_account);
    report.set("stats", stats);
    report.set("rows", Json::Array(rows));
    report
}
