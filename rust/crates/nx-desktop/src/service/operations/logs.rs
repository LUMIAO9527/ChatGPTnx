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
    fn drain(&mut self, now: i64) {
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
    }
    pub(super) fn prefetch(&mut self, store: &Store, now: i64, home: PathBuf) {
        self.drain(now);
        if self.work.is_none()
            && self
                .ready
                .get(&30)
                .is_none_or(|(t, _)| !(0..86400).contains(&(now - *t)))
        {
            let _ = self.read(store, 30, now, false, Some(home));
        }
    }
    pub(super) fn read(
        &mut self,
        s: &Store,
        days: i64,
        now: i64,
        force: bool,
        home: Option<PathBuf>,
    ) -> Json {
        self.drain(now);
        if force {
            if let Some((stamp, _)) = self.ready.get_mut(&days) {
                *stamp = 0;
            }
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
                if let Some(orca) = std::env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .filter(|p| p.starts_with(&home))
                {
                    roots.push(("antigravity", orca.join("orca/agy-sessions")));
                }
                roots.extend([
                    ("claude", home.join(".claude/projects")),
                    ("opencode", home.join(".local/share/opencode")),
                    ("gemini", home.join(".gemini/tmp")),
                    ("zcode", home.join(".zcode/v2")),
                    ("copilot", home.join(".copilot/session-state")),
                    ("dsh", home.join(".dsh/sessions")),
                    ("antigravity", home.join(".gemini/antigravity/brain")),
                    ("antigravity", home.join(".gemini/antigravity-cli/brain")),
                ]);
            }
            let path = s.data_dir().join("agent-usage.json");
            let (tx, rx) = mpsc::channel();
            self.work = Some(rx);
            std::thread::spawn(move || {
                let start = local_day(now - (days - 1) * 86400);
                let end = local_day(now);
                let mut report = scan(roots, &start, &end);
                if let Some(data) = path.parent() {
                    adapters::remember(data, &mut report, &start, &end);
                }
                if let Some(period) = period_key(days) {
                    if report
                        .get("available")
                        .and_then(Json::as_object)
                        .is_some_and(|a| !a.is_empty())
                    {
                        let mut saved = source(path.clone()).unwrap_or(Json::Object(vec![]));
                        saved.set(period, report.clone());
                        if let Ok(bytes) = saved.to_bytes() {
                            if bytes.len() <= 2_097_152 {
                                let _ = nx_vault::atomic::atomic_replace(&path, &bytes, true);
                            }
                        }
                    }
                }
                let _ = tx.send((days, report));
            });
        }
        // Serve the last matching period immediately, even during a forced refresh.
        let mut out = self
            .ready
            .get(&days)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| cached(s.data_dir(), days));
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
    cost: super::pricing::Cost,
    models: BTreeMap<String, u128>,
}
// DSH appends independent zstd frames. Bound both decompression and line sizes.
struct Frames(BufReader<fs::File>, std::io::Cursor<Vec<u8>>);
impl Read for Frames {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.1.read(out)?;
            if n != 0 || out.is_empty() || self.0.fill_buf()?.is_empty() {
                return Ok(n);
            }
            let mut frame =
                ruzstd::decoding::StreamingDecoder::new_with_max_window_size(&mut self.0, 32 << 20)
                    .map_err(std::io::Error::other)?;
            self.1.set_position(0);
            self.1.get_mut().clear();
            (&mut frame)
                .take((64 << 20) + 1)
                .read_to_end(self.1.get_mut())?;
            if self.1.get_ref().len() > 64 << 20 {
                return Err(std::io::Error::other("frame too large"));
            }
        }
    }
}
#[path = "agent_adapters.rs"]
pub(super) mod adapters;
fn scan(roots: Vec<(&str, PathBuf)>, start: &str, end: &str) -> Json {
    let mut totals = BTreeMap::<&str, Totals>::new();
    let mut labels = BTreeMap::new();
    let mut owners = BTreeMap::<String, Totals>::new();
    let mut seen = HashSet::new();
    for (agent, root) in roots {
        if matches!(agent, "zcode" | "opencode" | "gemini" | "copilot") {
            adapters::collect(
                agent,
                &root,
                start,
                end,
                &mut totals,
                &mut owners,
                &mut labels,
            );
            continue;
        }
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
            if path.extension().is_none_or(|e| {
                e != "jsonl"
                    && !(agent == "dsh" && (e == "zstd" || e == "zst"))
                    && !(agent == "antigravity" && e == "json")
            }) {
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

            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let input: Box<dyn Read> =
                if agent == "dsh" && path.extension().is_some_and(|e| e == "zstd" || e == "zst") {
                    Box::new(Frames(
                        BufReader::new(file),
                        std::io::Cursor::new(Vec::new()),
                    ))
                } else {
                    Box::new(file)
                };
            let mut reader = BufReader::new(input.take(512 * 1024 * 1024));
            let mut line = vec![];
            let mut owner = None;
            let mut previous = 0;
            let mut model = String::new();
            let max_line = if agent == "dsh" {
                4 * 1024 * 1024
            } else {
                1024 * 1024
            };
            let mut skip = false;
            let mut session = None;
            let mut committed = HashMap::new();
            loop {
                line.clear();
                if reader
                    .by_ref()
                    .take(max_line as u64)
                    .read_until(b'\n', &mut line)
                    .unwrap_or_default()
                    == 0
                {
                    break;
                }
                let more = line.len() == max_line && line.last() != Some(&b'\n');
                if skip || more {
                    skip = more;
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&line) else {
                    continue;
                };
                if !text.contains("turn_context")
                    && !(agent == "dsh" && text.contains("session"))
                    && !text.contains("request/context")
                    && !text.contains("model/selection")
                    && !text.contains("session_meta")
                    && !text.contains("token_count")
                    && !text.contains("assistant/message")
                    && !text.contains("input_tokens")
                {
                    continue;
                }
                let Ok(event) = Json::parse_bytes(&line) else {
                    continue;
                };
                if agent == "dsh" && event.str_at("type") == Some("session") {
                    session = event.str_at("id").map(str::to_owned);
                    continue;
                }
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
                if matches!(
                    event.str_at("type"),
                    Some("turn_context" | "request/context" | "model/selection")
                ) {
                    model = event
                        .get("payload")
                        .or_else(|| event.get("data"))
                        .and_then(|p| p.str_at("model"))
                        .unwrap_or_default()
                        .to_owned();
                    continue;
                }
                let stamp = event
                    .str_at("timestamp")
                    .or_else(|| event.str_at("created_at"))
                    .or_else(|| event.str_at("time"));
                let date = match stamp.and_then(|s| s.get(..10)) {
                    Some(d) => stamp
                        .and_then(timestamp)
                        .map(local_day)
                        .unwrap_or_else(|| d.to_owned()),
                    None => match event.int_at("time") {
                        Some(ms) => local_day(ms / 1000),
                        None => continue,
                    },
                };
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
                if date.as_str() < start
                    || date.as_str() > end
                    || !date.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                {
                    continue;
                }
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
                if total == 0
                    || (agent == "dsh"
                        && raw
                            .int_at("totalTokens")
                            .is_some_and(|n| n as u128 != total))
                    || (agent == "antigravity"
                        && raw
                            .int_at("total_tokens")
                            .is_some_and(|n| n as u128 != total))
                {
                    continue;
                }
                let key = match agent {
                    "antigravity" => event.int_at("step_index").map(|i| {
                        format!(
                            "ag:{stamp:?}:{i}:{:?}:{input}:{cached}:{output}",
                            event.str_at("model")
                        )
                    }),
                    "claude" => event
                        .get("message")
                        .and_then(|m| m.str_at("id"))
                        .map(|id| format!("claude:{id}")),
                    _ => None,
                };
                if agent != "dsh"
                    && !seen.insert(nx_vault::sha256::digest_hex(
                        key.as_ref().map_or(&line[..], |v| v.as_bytes()),
                    ))
                {
                    continue;
                }
                let raw_model = event
                    .str_at("model")
                    .or_else(|| {
                        event
                            .get("data")
                            .or_else(|| event.get("message"))
                            .and_then(|p| p.str_at("model"))
                    })
                    .unwrap_or(&model)
                    .to_ascii_lowercase();
                let label = if raw_model.len() <= 64
                    && !raw_model.contains("sk-")
                    && [
                        "gpt", "deepseek", "claude", "gemini", "qwen", "kimi", "glm", "o1", "o3",
                        "o4",
                    ]
                    .iter()
                    .any(|x| raw_model.starts_with(x))
                    && raw_model
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
                {
                    raw_model
                } else {
                    "未知模型".into()
                };
                if agent != "codex" {
                    owner = adapters::owner(agent, &event, &mut labels);
                }
                if agent == "dsh" {
                    if let (Some(turn), Some(step)) = (
                        event.get_path(&["data", "turn"]),
                        event.get_path(&["data", "step"]),
                    ) {
                        if [turn, step]
                            .iter()
                            .all(|v| matches!(v, Json::Int(_) | Json::Str(_)))
                        {
                            committed.insert(
                                format!("{turn:?}:{step:?}"),
                                (label, date, input, cached, output, owner.clone()),
                            );
                            continue;
                        }
                    }
                }
                if let Some(id) = &owner {
                    let t = owners.entry(id.clone()).or_default();
                    t.cost.record(&label, input, cached, output, 0, 0);
                    *t.models.entry(label.clone()).or_default() += total;
                    t.input += input;
                    t.cached += cached;
                    t.output += output;
                    *t.daily.entry(date.clone()).or_default() += total;
                }
                let t = totals.entry(agent).or_default();
                let write = num(&["cache_creation_input_tokens"]);
                let hour = raw
                    .get("cache_creation")
                    .and_then(|c| c.int_at("ephemeral_1h_input_tokens"))
                    .unwrap_or(0)
                    .max(0) as u128;
                t.cost
                    .record(&label, input, cached, output, write, hour.min(write));
                *t.models.entry(label).or_default() += total;
                t.input += input;
                t.cached += cached;
                t.output += output;
                *t.daily.entry(date).or_default() += total;
            }
            for (step, (label, date, input, cached, output, owner)) in committed {
                if session.as_ref().is_some_and(|s| {
                    !seen.insert(nx_vault::sha256::digest_hex(
                        format!("dsh:{s}:{step}").as_bytes(),
                    ))
                }) {
                    continue;
                }
                if let Some(id) = owner {
                    adapters::add(
                        owners.entry(id).or_default(),
                        &date,
                        &label,
                        input,
                        cached,
                        output,
                    );
                }
                let t = totals.entry(agent).or_default();
                let total = input + cached + output;
                t.cost.record(&label, input, cached, output, 0, 0);
                *t.models.entry(label).or_default() += total;
                t.input += input;
                t.cached += cached;
                t.output += output;
                *t.daily.entry(date).or_default() += total;
            }
        }
    }
    let mut report = empty_agent_usage_report();
    let mut combined = super::pricing::Cost::default();
    for t in totals.values() {
        combined.merge(&t.cost)
    }
    report.set("costs", combined.report());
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
        let mut models = t.models.into_iter().collect::<Vec<_>>();
        models.sort_by_key(|v| std::cmp::Reverse(v.1));
        // Subject-level ranking happens after all Antigravity aliases are merged.
        let model_limit = if name.starts_with("antigravity:") {
            models.len()
        } else {
            5
        };
        let models = models
            .into_iter()
            .take(model_limit)
            .map(|(m, n)| Json::object([("name", m.into()), ("tokens", n.to_string().into())]))
            .collect();
        let mut row = Json::object([
            ("tokens", Json::from(&total)),
            ("input", t.input.to_string().into()),
            ("output", t.output.to_string().into()),
            ("cached", t.cached.to_string().into()),
            ("daily", Json::Array(daily)),
            ("models", Json::Array(models)),
            ("costs", t.cost.report()),
        ]);
        if name.len() == 64 {
            per_account.set(name, row);
            continue;
        }
        if let Some((platform, label)) = labels.get(name) {
            row.set("name", Json::from(label.as_str()));
            row.set("platform", Json::from(platform.as_str()));
            row.set("id", name.into());
            row.set("period_tokens", total.into());
            row.set("included", false.into());
            rows.push(row);
            continue;
        }
        stats.set(name, row.clone());
        available.set(name, true.into());
        if name == "codex" {
            continue;
        }
        row.set("platform", name.into());
        row.set("name", name.into());
        row.set("id", name.into());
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

fn period_key(days: i64) -> Option<&'static str> {
    match days {
        7 => Some("7"),
        30 => Some("30"),
        180 => Some("180"),
        n if n > 3650 => Some("all"),
        _ => None,
    }
}

pub(crate) fn cached(data: &Path, days: i64) -> Json {
    period_key(days)
        .and_then(|period| {
            let saved = source(data.join("agent-usage.json"))?;
            let result = crate::service::project_usage_report(saved.get(period)?);
            result.get("rows")?.as_array()?;
            result.get("available")?.as_object()?;
            Some(result)
        })
        .unwrap_or_else(empty_agent_usage_report)
}

pub(super) fn source(path: PathBuf) -> Option<Json> {
    nx_vault::atomic::assert_safe_path(&path).ok()?;
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(2_097_153).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 2_097_152 {
        return None;
    }
    Json::parse_bytes(&bytes).ok()
}
pub(crate) fn enrich(report: &mut Json, data: &std::path::Path) {
    let mut rows = report
        .get("rows")
        .and_then(Json::as_array)
        .unwrap_or_default()
        .to_vec();
    let mut available = report
        .get("available")
        .cloned()
        .unwrap_or(Json::Object(vec![]));
    for (agent, file) in [
        ("antigravity", "agent-quota.json"),
        ("dsh", "dsh-balance.json"),
        ("zcode", "zcode-quota.json"),
    ] {
        let Some(src) = source(data.join(file)) else {
            continue;
        };
        let src = if agent == "zcode" {
            src.get("quota").cloned().unwrap_or(src)
        } else {
            src
        };
        let mut accounts = vec![];
        let mut ids = HashSet::new();
        let usage_ids = src.get("usage_ids").cloned();
        if agent == "antigravity" {
            for entry in src
                .get("accounts")
                .and_then(Json::as_array)
                .unwrap_or_default()
            {
                if src.bool_at("orca_managed").is_none()
                    && src.int_at("version") != Some(2)
                    && entry.str_at("source") != Some("agy")
                {
                    continue;
                }
                let Some(id) = entry.str_at("id").filter(|v| {
                    v.strip_prefix("antigravity:").is_some_and(|hash| {
                        hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())
                    })
                }) else {
                    continue;
                };
                if !ids.insert(id) {
                    continue;
                }
                let mut account = Json::object([
                    ("id", id.into()),
                    ("name", entry.str_at("name").unwrap_or(agent).into()),
                    ("platform", agent.into()),
                    ("stale", true.into()),
                    ("included", false.into()),
                ]);
                account.set("active", entry.bool_at("active").unwrap_or(false).into());
                if let Some(q) = src.get_path(&["snapshots", id]) {
                    let mut quota = q.clone();
                    let active = entry.bool_at("active") == Some(true);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;
                    let stale = entry.bool_at("failed") == Some(true)
                        || q.bool_at("stale") == Some(true)
                        || !active
                        || q.int_at("updated_at")
                            .is_none_or(|t| !(0..=300).contains(&(now - t)));
                    quota.set("stale", stale.into());
                    account.set("stale", stale.into());
                    account.set("quota", quota)
                }
                accounts.push(account);
            }
        }
        if agent == "dsh" {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            for (id, record) in src
                .get("wallet_history")
                .and_then(Json::as_object)
                .unwrap_or_default()
            {
                if !nx_vault::credential::is_lower_hex_64(id) {
                    continue;
                }
                let active = src.str_at("wallet_id") == Some(id.as_str());
                let mut row = record.clone();
                row.set("platform", "dsh".into());
                row.set("id", format!("dsh:grant:{id}").into());
                row.set("grant_only", true.into());
                row.set("name", format!("钱包授权 · {}", &id[..8]).into());
                row.set("active", active.into());
                row.set("included", false.into());
                row.set(
                    "stale",
                    (record.str_at("wallet_status") != Some("ready")
                        || record
                            .int_at("wallet_at")
                            .is_none_or(|t| !(0..300).contains(&(now - t))))
                    .into(),
                );
                if active {
                    for key in ["route", "balances"] {
                        if let Some(v) = src.get(key) {
                            row.set(key, v.clone())
                        }
                    }
                }
                accounts.push(row);
            }
        }
        if accounts.is_empty()
            && (if agent == "dsh" {
                src.get("wallet_id").is_none()
                    && !matches!(
                        src.str_at("route"),
                        Some("custom" | "official" | "tsinghua")
                    )
            } else {
                src.get("groups")
                    .and_then(Json::as_array)
                    .is_none_or(|a| a.is_empty())
            })
        {
            continue;
        }
        available.set(agent, true.into());
        let pos = rows.iter().position(|r| r.str_at("id") == Some(agent));
        if !accounts.is_empty() {
            if agent == "antigravity" {
                if let Some(i) = pos {
                    report.set("device_usage", rows.remove(i));
                }
            }
        } else {
            let mut row = if agent == "dsh" {
                src
            } else {
                Json::object([("quota", src)])
            };
            if let Some(i) = pos {
                let mut existing = rows.remove(i);
                for key in [
                    "quota",
                    "wallets",
                    "wallet_status",
                    "wallet_at",
                    "balances",
                    "updated_at",
                    "route",
                ] {
                    if let Some(v) = row.get(key) {
                        existing.set(key, v.clone())
                    }
                }
                row = existing;
            }
            for k in ["id", "name", "platform"] {
                row.set(k, agent.into())
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let stale = agent != "dsh"
                || row
                    .int_at("wallet_at")
                    .is_none_or(|t| !(0..=300).contains(&(now - t)));
            row.set("stale", stale.into());
            accounts.push(row);
        }
        for row in &mut accounts {
            merge_account_usage(
                row,
                &mut rows,
                usage_ids.as_ref().filter(|_| agent == "antigravity"),
            );
        }
        rows.extend(
            crate::service::project_usage_report(&Json::object([("rows", Json::Array(accounts))]))
                .get("rows")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .cloned(),
        );
    }
    #[cfg(windows)]
    zcode::enrich(data, &mut rows, &mut available);
    adapters::merge_known(data, &mut rows, &mut available);
    report.set("rows", Json::Array(rows));
    report.set("available", available);
}

fn merge_account_usage(account: &mut Json, rows: &mut Vec<Json>, aliases: Option<&Json>) {
    const COUNTERS: [&str; 5] = ["tokens", "input", "output", "cached", "period_tokens"];
    const DETAILS: [&str; 3] = ["daily", "models", "costs"];
    let id = account.str_at("id");
    let usages: Vec<_> = rows
        .extract_if(.., |row| {
            row.str_at("id").is_some_and(|key| {
                Some(key) == id || aliases.and_then(|aliases| aliases.str_at(key)) == id
            })
        })
        .collect();
    if let [usage] = usages.as_slice() {
        for field in COUNTERS.into_iter().chain(DETAILS) {
            if let Some(value) = usage.get(field) {
                account.set(field, value.clone());
            }
        }
    } else if !usages.is_empty() {
        for field in COUNTERS {
            let total = usages
                .iter()
                .filter_map(|row| token_count(row, field))
                .reduce(u128::saturating_add);
            if let Some(total) = total {
                account.set(field, total.to_string().into());
            }
        }
        for (field, key) in [("daily", "date"), ("models", "name")] {
            let mut buckets = BTreeMap::<&str, (u128, bool)>::new();
            for bucket in usages.iter().flat_map(|row| usage_detail(row, field)) {
                if let (Some(label), Some(count)) =
                    (bucket.str_at(key), token_count(bucket, "tokens"))
                {
                    let (tokens, complete) = buckets.entry(label).or_insert((0, true));
                    *tokens = tokens.saturating_add(count);
                    *complete &= bucket.bool_at("complete") == Some(true);
                }
            }
            let buckets = buckets.into_iter().map(|(label, (tokens, complete))| {
                let mut bucket =
                    Json::object([(key, label.into()), ("tokens", tokens.to_string().into())]);
                if field == "daily" {
                    bucket.set("complete", complete.into());
                }
                bucket
            });
            account.set(field, Json::Array(buckets.collect()));
        }
        let mut cost = super::pricing::Cost::default();
        for entry in usages.iter().flat_map(|row| usage_detail(row, "costs")) {
            cost.add_report_entry(entry);
        }
        account.set("costs", cost.report());
    }
    for field in DETAILS {
        if account.get(field).and_then(Json::as_array).is_none() {
            account.set(field, Json::Array(vec![]));
        }
    }
}

fn usage_detail<'a>(row: &'a Json, key: &str) -> &'a [Json] {
    row.get(key).and_then(Json::as_array).unwrap_or_default()
}

fn token_count(row: &Json, key: &str) -> Option<u128> {
    row.str_at(key)
        .and_then(|value| value.parse().ok())
        .or_else(|| row.int_at(key).and_then(|value| value.try_into().ok()))
}

#[test]
fn quota_boundary_merges_all_subject_alias_usage() {
    let mut account = Json::parse(r#"{"id":"subject","active":true}"#).unwrap();
    let aliases = Json::parse(r#"{"first-email":"subject","second-email":"subject"}"#).unwrap();
    let mut rows = Json::parse(r#"[
        {"id":"first-email","tokens":"30","input":"20","output":"9","cached":"1","period_tokens":"30",
         "daily":[{"date":"2026-12-21","tokens":"30","complete":true}],
         "models":[{"name":"shared","tokens":"30"}],
         "costs":[{"currency":"USD","amount":"0.32","amount_min":"0.20","unpriced_models":["missing"]}]},
        {"id":"second-email","tokens":"50","input":"35","output":"10","cached":"5","period_tokens":"50",
         "daily":[{"date":"2026-12-21","tokens":"10","complete":false},{"date":"2026-12-22","tokens":"40","complete":true}],
         "models":[{"name":"shared","tokens":"10"},{"name":"other","tokens":"40"}],
         "costs":[{"currency":"USD","amount":"0.18","unpriced_models":["missing","unknown"]}]},
        {"id":"subject","tokens":"3"}, {"id":"unmapped-email","tokens":"99"}
    ]"#).unwrap().as_array().unwrap().to_vec();
    merge_account_usage(&mut account, &mut rows, Some(&aliases));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].str_at("id"), Some("unmapped-email"));
    assert_eq!(account.bool_at("active"), Some(true));
    for (field, total) in [
        ("tokens", "83"),
        ("period_tokens", "80"),
        ("input", "55"),
        ("output", "19"),
        ("cached", "6"),
    ] {
        assert_eq!(account.str_at(field), Some(total));
    }
    let daily = usage_detail(&account, "daily");
    assert_eq!(daily.len(), 2);
    assert_eq!(daily[0].str_at("tokens"), Some("40"));
    assert_eq!(daily[0].bool_at("complete"), Some(false));
    assert_eq!(daily[1].str_at("tokens"), Some("40"));
    let models = usage_detail(&account, "models");
    assert_eq!(models.len(), 2);
    assert_eq!(models[1].str_at("name"), Some("shared"));
    assert_eq!(models[1].str_at("tokens"), Some("40"));
    let costs = usage_detail(&account, "costs");
    assert_eq!(costs[0].str_at("amount"), Some("0.50"));
    assert_eq!(costs[0].str_at("amount_min"), Some("0.38"));
    assert_eq!(usage_detail(&costs[1], "unpriced_models").len(), 2);
}

#[test]
fn quota_boundary_rounds_cost_after_merging_subject_aliases() {
    let mut combined = super::pricing::Cost::default();
    let rows = ["first-email", "second-email"]
        .into_iter()
        .map(|id| {
            let mut cost = super::pricing::Cost::default();
            cost.record("claude-haiku-4-5", 4_000, 0, 0, 0, 0);
            combined.merge(&cost);
            let row = Json::object([("id", id.into()), ("costs", cost.report())]);
            assert_eq!(
                usage_detail(&row, "costs")[0].str_at("amount"),
                Some("0.00")
            );
            row
        })
        .collect();
    let report = Json::object([("rows", Json::Array(rows))]);
    let cached = Json::parse_bytes(&report.to_bytes().unwrap()).unwrap();
    let projected = crate::service::project_usage_report(&cached);
    let mut rows = usage_detail(&projected, "rows").to_vec();
    let aliases = Json::parse(r#"{"first-email":"subject","second-email":"subject"}"#).unwrap();
    let mut account = Json::object([("id", "subject".into())]);
    merge_account_usage(&mut account, &mut rows, Some(&aliases));
    assert!(rows.is_empty());
    let cost = &usage_detail(&account, "costs")[0];
    assert_eq!(cost.str_at("amount"), Some("0.01"));
    assert_eq!(cost.str_at("amount_min"), Some("0.01"));
    assert_eq!(account.get("costs"), Some(&combined.report()));
}

#[test]
#[ignore = "requires explicit local fixture roots"]
fn inspect_local_sources() {
    let home = PathBuf::from(std::env::var_os("NX_TEST_HOME").unwrap());
    let data = PathBuf::from(std::env::var_os("NX_TEST_DATA").unwrap());
    let mut report = scan(
        vec![
            (
                "antigravity",
                home.join("AppData/Roaming/orca/agy-sessions"),
            ),
            ("antigravity", home.join(".gemini/antigravity/brain")),
            ("dsh", home.join(".dsh/sessions")),
        ],
        "1970-01-01",
        "2099-12-31",
    );
    enrich(&mut report, &data);
    for agent in ["antigravity", "dsh"] {
        let count = report
            .get("rows")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r.str_at("platform") == Some(agent))
            .count();
        eprintln!(
            "{agent} accounts={count} tokens={:?}",
            report.get_path(&["stats", agent, "tokens"])
        );
        assert!(count > 0 && report.get_path(&["stats", agent]).is_some());
        for row in report.get("rows").unwrap().as_array().unwrap() {
            for key in ["daily", "costs", "models"] {
                assert!(
                    row.get(key).and_then(Json::as_array).is_some(),
                    "{agent} missing {key}"
                )
            }
        }
    }
}

fn local_day(seconds: i64) -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn FileTimeToSystemTime(ft: *const u64, utc: *mut [u16; 8]) -> i32;
            fn SystemTimeToTzSpecificLocalTime(
                zone: *const std::ffi::c_void,
                utc: *const [u16; 8],
                local: *mut [u16; 8],
            ) -> i32;
        }
        if let Some(ft) = seconds
            .checked_add(11644473600)
            .and_then(|s| u64::try_from(s).ok())
            .and_then(|s| s.checked_mul(10_000_000))
        {
            let mut utc = [0; 8];
            let mut local = [0; 8];
            // Both SYSTEMTIME buffers have eight aligned WORDs. Null selects the host zone.
            if unsafe {
                FileTimeToSystemTime(&ft, &mut utc) != 0
                    && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
            } {
                return format!("{:04}-{:02}-{:02}", local[0], local[1], local[3]);
            }
        }
    }
    usage::day(seconds)
}
fn timestamp(s: &str) -> Option<i64> {
    if !s.is_ascii() || s.len() < 20 {
        return None;
    }
    let n = |a, b| s.get(a..b)?.parse::<i64>().ok();
    let (mut y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let offset = if s.ends_with('Z') {
        0
    } else {
        let k = s.len() - 6;
        let sign = match s.as_bytes()[k] {
            b'-' => -1,
            b'+' => 1,
            _ => return None,
        };
        sign * (n(k + 1, k + 3)? * 3600 + n(k + 4, k + 6)? * 60)
    };
    y -= i64::from(m <= 2);
    let era = y.div_euclid(400);
    let year = y.rem_euclid(400);
    let days =
        era * 146097 + year * 365 + year / 4 - year / 100 + (153 * ((m + 9) % 12) + 2) / 5 + d
            - 1
            - 719468;
    Some(days * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)? - offset)
}
#[test]
fn timestamp_respects_offset() {
    assert_eq!(timestamp("1970-01-01T08:00:00+08:00"), Some(0));
    assert_eq!(
        timestamp("2026-12-22T00:01:00+08:00"),
        timestamp("2026-12-21T16:01:00.001Z")
    );
}

#[test]
#[ignore = "requires local summary fixtures"]
fn inspect_cached_usage() {
    let data = PathBuf::from(std::env::var_os("NX_TEST_DATA").unwrap());
    for days in [7, 30, 180, 20000] {
        let mut report = cached(&data, days);
        enrich(&mut report, &data);
        let rows = report.get("rows").unwrap().as_array().unwrap();
        let groups = rows
            .iter()
            .filter(|r| {
                r.get_path(&["quota", "groups"])
                    .and_then(Json::as_array)
                    .is_some_and(|a| !a.is_empty())
            })
            .count();
        eprintln!("period={days} rows={} quotas={groups}", rows.len());
        assert!(groups >= 1 && report.get_path(&["stats", "codex", "input"]).is_some());
        assert!(report.get("device_usage").is_some());
        assert!(rows
            .iter()
            .any(|r| r.str_at("platform") == Some("dsh") && r.get("wallets").is_some()));
    }
}
