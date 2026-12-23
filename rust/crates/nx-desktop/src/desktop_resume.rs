//! Cross-client handoff for a failed, user-owned desktop turn.
//! Originator describes creation, never the owner of a later submission.
use crate::{
    continuation_exec as exec,
    ports::ProcessPort,
    resume_dispatch::valid_thread_id,
    sqlite_ro::{SqlValue, SqliteRead, Winsqlite3},
    vault_store::Store,
    OrcaRead,
};
use nx_continuation::{
    machine::{Admission, Attempt, Cut, Host, State, Target, TurnCondition},
    model::stamp_json,
    store::ContinuationStore,
    switch::ready_account,
    SwitchFact,
};
use nx_vault::{credential::credential_facts, json::Json};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{desktop_runtime, desktop_since, pin_standalone_cli, PinnedCli};
#[cfg(not(windows))]
pub(crate) fn desktop_runtime(_: u32, _: i64) -> bool {
    false
}

pub(crate) fn shadow_process(
    pid: u32,
    started: i64,
) -> Option<crate::continuation_shadow::ProcessOwner> {
    #[cfg(windows)]
    {
        windows::shadow_process(pid, started)
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, started);
        None
    }
}

const WINDOW: i64 = 300;

pub(crate) fn database(home: &Path, prefix: &str) -> Option<PathBuf> {
    let mut versions = Vec::new();
    for item in std::fs::read_dir(home).ok()? {
        let item = item.ok()?;
        let name = item.file_name();
        let Some(v) = name
            .to_str()
            .and_then(|s| s.strip_prefix(prefix))
            .and_then(|s| s.strip_suffix(".sqlite"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        versions.push((v, item.path()));
    }
    let (_, path) = versions.into_iter().max()?;
    nx_vault::atomic::assert_safe_path(&path).ok()?;
    Some(path)
}

pub(crate) fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

#[cfg(windows)]
pub(crate) fn switch_idle(
    home: &Path,
    now: i64,
    process: &dyn ProcessPort,
    trigger: &Json,
) -> bool {
    if trigger.str_at("orca_proof") == Some("live_system_v1")
        || crate::codex_cli_resume::is_limit_proof(trigger)
    {
        match process.desktop_processes() {
            Ok(list) if list.is_empty() => return true,
            Err(_) => return false,
            _ => {}
        }
    }
    idle(home, now)
}

#[cfg(windows)]
pub(crate) fn idle(home: &Path, now: i64) -> bool {
    let Some(path) = database(home, "thread_history_") else {
        return false;
    };
    let db = Winsqlite3::system();
    let Some(since) = windows::desktop_since() else {
        return false;
    };
    let Ok(active)=db.query(&path,"SELECT thread_id,turn_id,started_at FROM thread_turns t WHERE (started_at>=?1 OR started_at IS NULL) AND completed_at IS NULL AND NOT EXISTS
 (SELECT 1 FROM thread_turns n WHERE n.thread_id=t.thread_id AND n.rollout_ordinal>t.rollout_ordinal)",&[SqlValue::Integer(since)]) else{return false};
    let Some(logs) = database(home, "logs_") else {
        return false;
    };
    active.iter().all(|r|{
        let (Some(id),Some(turn),Some(start))=(r.str("thread_id"),r.str("turn_id"),r.int("started_at")) else{return false};
        if !valid_thread_id(id)||!valid_thread_id(turn)||start>=now-2{return false}
        let Ok(rows)=db.query(&logs,"SELECT DISTINCT process_uuid FROM logs WHERE thread_id=?1 AND ts>=?2 AND target='codex_core::session::turn'
        AND instr(feedback_log_body,?3)>0 LIMIT 2",&[text(id),SqlValue::Integer(start),text(&format!("submission.id=\"{turn}\""))])else{return false};
        let values=rows.iter().map(|r|r.string_or("process_uuid","")).collect::<Vec<_>>();
        owner(&values,start,windows::independent_cli)
    })
}
// Only resolve display names for the details page. A desktop "title"
// can contain the entire first prompt, so never use it as a name.
pub(crate) fn fill_names(home: &Path, groups: &mut Json) {
    let Some(path) = database(home, "state_") else {
        return;
    };
    let Some(groups) = groups.as_array_mut() else {
        return;
    };
    let ids = groups
        .iter()
        .filter_map(|g| g.get("items").and_then(Json::as_array))
        .flatten()
        .filter_map(|i| i.str_at("thread_id"))
        .filter(|id| valid_thread_id(id))
        .collect::<std::collections::BTreeSet<_>>();
    let mut names = std::collections::BTreeMap::new();
    let ids: Vec<_> = ids.into_iter().map(text).collect();
    for batch in ids.chunks(200) {
        let sql=format!("SELECT id,substr(name,1,240) AS name FROM threads WHERE id IN ({}) AND length(trim(name))>0",vec!["?";batch.len()].join(","));
        let Ok(rows) = Winsqlite3::system().query(&path, &sql, batch) else {
            break;
        };
        for row in rows {
            if let (Some(id), Some(name)) = (row.str("id"), row.str("name")) {
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    names.insert(id.to_owned(), name);
                }
            }
        }
    }
    for group in groups {
        let Some(items) = group.get_mut("items").and_then(Json::as_array_mut) else {
            continue;
        };
        for item in items {
            if item.str_at("route") == Some("orca")
                && item.str_at("title").is_some_and(|v| !v.trim().is_empty())
            {
                continue;
            }
            if let Some(name) = item.str_at("thread_id").and_then(|id| names.get(id)) {
                item.set("title", Json::from(name.as_str()));
            }
        }
    }
}

fn user_thread(home: &Path, id: &str) -> bool {
    let Some(path) = database(home, "state_") else {
        return false;
    };
    valid_thread_id(id)&&Winsqlite3::system().query(&path,
 "SELECT id FROM threads WHERE id=?1 AND archived=0 AND attached_thread_parent_id IS NULL
 AND agent_role IS NULL AND agent_nickname IS NULL AND thread_source='user' AND source IN ('vscode','cli','appServer')",
 &[text(id)]).is_ok_and(|r|r.len()==1)
}

// Attached user chats have their own submission and receipt. Never use
// the parent as a substitute target, or an attached chat as the caller.
fn attached_parent(home: &Path, id: &str) -> Option<String> {
    if !valid_thread_id(id) {
        return None;
    }
    let path = database(home, "state_")?;
    let rows = Winsqlite3::system()
        .query(
            &path,
            "SELECT attached_thread_parent_id AS parent FROM threads
         WHERE id=?1 AND archived=0 AND source='vscode' AND thread_source='user'
         AND agent_role IS NULL AND agent_nickname IS NULL
         AND (agent_path IS NULL OR agent_path='/root')
         AND attached_thread_parent_id IS NOT NULL",
            &[text(id)],
        )
        .ok()?;
    let [row] = rows.as_slice() else { return None };
    let parent = row.str("parent")?;
    (parent != id && user_thread(home, parent)).then(|| parent.to_owned())
}

fn same_target(home: &Path, id: &str, row: &Json) -> bool {
    match row.get("desktop_parent") {
        None => user_thread(home, id),
        Some(Json::Str(parent)) => attached_parent(home, id).as_ref() == Some(parent),
        _ => false,
    }
}

pub(crate) fn no_orca(reader: &OrcaRead, id: &str, turn: &str) -> bool {
    let Ok(root) = reader.root() else {
        return false;
    };
    let db = root.join("agent-session-domain.db");
    match db.try_exists() {
        Ok(false) => true,
        Ok(true) => Winsqlite3::system()
            .query(
                &db,
                "SELECT 1 FROM journal_submission_attempts
      WHERE codex_thread_id=?1 AND codex_turn_id=?2 LIMIT 1",
                &[text(id), text(turn)],
            )
            .is_ok_and(|r| r.is_empty()),
        Err(_) => false,
    }
}

pub(super) fn owner(
    values: &[String],
    started: i64,
    verify: impl FnOnce(u32, i64) -> bool,
) -> bool {
    let [uuid] = values else { return false };
    let Some((pid, token)) = uuid.strip_prefix("pid:").and_then(|s| s.split_once(':')) else {
        return false;
    };
    valid_thread_id(token)
        && pid
            .parse::<u32>()
            .is_ok_and(|p| p != 0 && verify(p, started))
}

pub(super) fn latest(home: &Path, id: &str) -> Option<(String, String, i64, i64, bool)> {
    let path = database(home, "thread_history_")?;
    let rows=Winsqlite3::system().query(&path,
 "SELECT turn_id,status,started_at,completed_at,error_json,root_turn_id FROM thread_turns
 WHERE thread_id=?1 ORDER BY rollout_ordinal DESC LIMIT 1",&[text(id)]).ok()?;
    let r = rows.first()?;
    let turn = r.str("turn_id")?;
    if !valid_thread_id(turn) {
        return None;
    }
    if let Some(root) = r.str("root_turn_id").filter(|v| *v != turn) {
        // A user may explicitly continue from the side chat into its parent.
        // Prove both ends of that link instead of accepting arbitrary worker turns.
        if !valid_thread_id(root) {
            return None;
        }
        let roots=Winsqlite3::system().query(&path,
            "SELECT thread_id FROM thread_turns WHERE turn_id=?1 AND (root_turn_id IS NULL OR root_turn_id=turn_id) LIMIT 2",
            &[text(root)]).ok()?;
        let [origin] = roots.as_slice() else {
            return None;
        };
        let origin = origin.str("thread_id")?;
        if attached_parent(home, origin).as_deref() != Some(id)
            && attached_parent(home, id).as_deref() != Some(origin)
        {
            return None;
        }
    }
    let quota = r
        .str("error_json")
        .and_then(|s| Json::parse(s).ok())
        .is_some_and(|e| e.str_at("codexErrorInfo") == Some("usageLimitExceeded"));
    Some((
        turn.into(),
        r.str("status")?.into(),
        r.int("started_at")?,
        r.int("completed_at").unwrap_or_default(),
        quota,
    ))
}

pub(crate) fn capture(
    store: &Store,
    process: &dyn ProcessPort,
    now: i64,
    origin: &str,
) -> Vec<Json> {
    capture_for_switch(false, store, process, now, origin)
}

const INTERRUPTED: &str = "manual_restart";
pub(crate) fn capture_for_switch(
    manual: bool,
    store: &Store,
    process: &dyn ProcessPort,
    now: i64,
    origin: &str,
) -> Vec<Json> {
    let Some(auth) = credential_facts(store.auth_path()).filter(|a| a.digest == origin) else {
        return vec![];
    };
    let home = store.codex_home();
    let (Some(history), Some(logs)) = (database(home, "thread_history_"), database(home, "logs_"))
    else {
        return vec![];
    };
    let db = Winsqlite3::system();
    let Ok(rows) = db.query(
        &history,
        "SELECT DISTINCT thread_id FROM thread_turns
 WHERE (status='failed' AND completed_at BETWEEN ?1 AND ?2)
 OR (?3=1 AND status='inProgress' AND completed_at IS NULL AND started_at BETWEEN ?4 AND ?2)",
        &[
            SqlValue::Integer(now - WINDOW),
            SqlValue::Integer(now),
            SqlValue::Integer(i64::from(manual)),
            SqlValue::Integer(if manual {
                process
                    .desktop_started_at()
                    .unwrap_or(auth.mtime_ms() / 1000)
            } else {
                now
            }),
        ],
    ) else {
        return vec![];
    };
    rows.iter()
        .filter_map(|r| {
            let id = r.str("thread_id")?;
            let (turn, status, start, end, quota) = latest(home, id)?;
            let running = manual && status == "inProgress" && end == 0 && start <= now;
            if (!running
                && (!quota
                    || status != "failed"
                    || start > end
                    || !(now - WINDOW..=now).contains(&end)))
                || (!running && start < auth.mtime_ms() / 1000)
            {
                return None;
            }
            let parent = if user_thread(home, id) {
                None
            } else {
                Some(attached_parent(home, id)?)
            };
            let ids = db
                .query(
                    &logs,
                    r#"SELECT DISTINCT process_uuid FROM logs WHERE thread_id=?1
      AND ts BETWEEN ?2 AND ?3 AND target='codex_core::session::turn'
      AND instr(feedback_log_body,?4)>0 LIMIT 2"#,
                    &[
                        text(id),
                        SqlValue::Integer(start),
                        SqlValue::Integer(if running { now } else { end }),
                        text(&format!("submission.id=\"{turn}\"")),
                    ],
                )
                .ok()?;
            let values = ids
                .iter()
                .map(|r| r.string_or("process_uuid", ""))
                .collect::<Vec<_>>();
            if !owner(&values, start, |pid, s| {
                process.desktop_turn_owner(pid, s, id, &turn)
            }) || (running && !process.desktop_turn_active(id, &turn))
            {
                return None;
            }
            let mut row = Json::object([
                ("thread_id", Json::from(id)),
                ("turn_id", Json::from(turn)),
                ("started_at", Json::Int(start)),
                ("completed_at", Json::Int(end)),
                ("detected_at", Json::Int(now)),
                (
                    "failure_kind",
                    Json::from(if running { INTERRUPTED } else { "usage_limit" }),
                ),
                ("route", Json::from("desktop")),
                ("channel", Json::from("desktop")),
                ("desktop_proof", Json::from("submission_process_v1")),
                ("origin_auth_sha", Json::from(origin)),
            ]);
            if let Some(parent) = parent {
                row.set("desktop_parent", Json::from(parent));
            }
            if let Some((cwd, epoch)) = exec::thread_location(home, id) {
                row.set("desktop_cwd", cwd.into());
                row.set("desktop_rollout", epoch.into());
            }
            Some(row)
        })
        .collect()
}

pub(crate) fn before_stop(home: &Path, rows: &mut Vec<Json>, stop_at: i64) {
    // A credential refresh is not a task boundary. Recheck the live turn
    // immediately before stopping its owner, then bind the shutdown time.
    rows.retain_mut(|row| {
        if row.str_at("failure_kind") == Some(INTERRUPTED) {
            row.set("stop_at", Json::Int(stop_at));
        }
        row.str_at("failure_kind") != Some(INTERRUPTED)
            || row
                .str_at("thread_id")
                .and_then(|id| latest(home, id))
                .is_some_and(|(turn, status, start, end, _)| {
                    row.str_at("turn_id") == Some(&turn)
                        && row.int_at("started_at") == Some(start)
                        && status == "inProgress"
                        && end == 0
                })
    });
}

fn eligible(row: &Json, current: &(String, String, i64, i64, bool)) -> bool {
    let (turn, status, start, end, quota) = current;
    row.str_at("turn_id") == Some(turn)
        && row.int_at("started_at") == Some(*start)
        && match row.str_at("failure_kind") {
            Some(INTERRUPTED) => {
                row.int_at("completed_at") == Some(0)
                    && ((status == "inProgress" && *end == 0)
                        || (status == "interrupted"
                            && *end >= row.int_at("stop_at").unwrap_or(i64::MAX)
                            && *end <= row.int_at("commit_fence").unwrap_or(0) / 1000 + 30))
            }
            Some("usage_limit") => {
                status == "failed" && *quota && row.int_at("completed_at") == Some(*end)
            }
            _ => false,
        }
}

fn replaceable(old: &Json, row: &Json) -> bool {
    if ["hidden", "paused", "unresolved"]
        .iter()
        .any(|k| old.get(k).is_some_and(Json::truthy))
    {
        return false;
    }
    if old.str_at("turn_id") == row.str_at("turn_id") {
        old.str_at("state") == Some("blocked")
            && old.str_at("reason") == Some("orca_no_binding")
            && !["claim", "request_id", "receipt"]
                .iter()
                .any(|k| old.get(k).is_some_and(Json::truthy))
    } else {
        matches!(old.str_at("state"), Some("done" | "retired"))
    }
}

pub(crate) fn bind(
    data: &mut Json,
    rows: &[Json],
    fact: &SwitchFact,
    now: f64,
    ledger: &ContinuationStore,
) {
    if !fact.enabled || fact.origin == fact.target || fact.operation_id.is_empty() {
        return;
    }
    let Some(work) = data.get_mut("work") else {
        return;
    };
    for row in rows {
        let Some(id) = row.str_at("thread_id") else {
            continue;
        };
        if row.str_at("origin_auth_sha") != Some(&fact.origin_auth_sha)
            || ledger.consumed(row)
            || work.get(id).is_some_and(|old| !replaceable(old, row))
        {
            continue;
        }
        let mut row = row.clone();
        if row.str_at("route") == Some("desktop") {
            row.set("desktop_switch", Json::from(&fact.operation_id));
        }
        ready_account(&mut row, fact, now);
        work.set(id, row);
    }
}

trait Bridge {
    fn request(&mut self, method: &str, params: Json) -> Option<Json>;
}

fn compatible(doc: &Json) -> bool {
    bridge_capability(doc).1
}

fn bridge_capability(doc: &Json) -> (bool, bool) {
    let Some(tools) = doc.get("tools").and_then(Json::as_array) else {
        return (false, false);
    };
    let has_tool = |name, fields: &[&str]| {
        tools.iter().any(|tool| {
            tool.str_at("namespace") == Some("codex_app")
                && tool.str_at("name") == Some(name)
                && (fields.is_empty()
                    || tool
                        .get_path(&["inputSchema", "properties"])
                        .is_some_and(|p| fields.iter().all(|field| p.contains_key(field))))
        })
    };
    (
        has_tool("send_message_to_thread", &[]),
        has_tool("read_thread", &["threadId"])
            && has_tool("send_message_to_thread", &["threadId", "prompt"]),
    )
}

#[cfg(windows)]
pub(crate) fn shadow_probe(
    commit: i64,
    caller: Option<&str>,
    cut: &nx_continuation::machine::Cut,
) -> nx_continuation::machine::ChannelCapability {
    let Some((mut pipe, catalog)) = windows::Pipe::discover(commit) else {
        return Default::default();
    };
    let (command, parameters) = bridge_capability(&catalog);
    let reachable = caller
        .filter(|id| valid_thread_id(id) && *id != cut.target.provider_thread)
        .is_some_and(|id| {
            verify_state(
                &mut pipe,
                id,
                &cut.target.provider_thread,
                &cut.old_turn,
                Check::Quota,
            )
        });
    nx_continuation::machine::ChannelCapability {
        command,
        parameters,
        reachable,
        preserves_context: reachable,
        // The bridge can return a successor ID, but does not publish a
        // durable admission/operation lookup contract in its tool catalog.
        ..Default::default()
    }
}

#[cfg(not(windows))]
pub(crate) fn shadow_probe(
    _: i64,
    _: Option<&str>,
    _: &nx_continuation::machine::Cut,
) -> nx_continuation::machine::ChannelCapability {
    Default::default()
}

fn call(pipe: &mut dyn Bridge, source: &str, tool: &str, args: Json) -> Option<Json> {
    let call_id = format!("nx-{}", nx_vault::random_hex(16));
    call_with_id(pipe, source, tool, args, &call_id)
}

fn call_with_id(
    pipe: &mut dyn Bridge,
    source: &str,
    tool: &str,
    args: Json,
    call_id: &str,
) -> Option<Json> {
    let reply = pipe.request(
        "tools/call",
        Json::object([
            ("arguments", args),
            ("callerSource", Json::from("codex")),
            ("hostId", Json::from("local")),
            ("callId", Json::from(call_id)),
            ("namespace", Json::from("codex_app")),
            ("threadId", Json::from(source)),
            ("turnId", Json::from(call_id)),
            ("tool", Json::from(tool)),
        ]),
    )?;
    if reply.bool_at("success") != Some(true) {
        return None;
    }
    let [item] = reply.get("contentItems")?.as_array()? else {
        return None;
    };
    if item.str_at("type") != Some("inputText") {
        return None;
    }
    Json::parse(item.str_at("text")?).ok()
}

#[cfg(windows)]
pub(crate) fn active(id: &str, turn: &str) -> bool {
    windows::Pipe::connect(0)
        .is_some_and(|mut pipe| verify_state(&mut pipe, id, id, turn, Check::Running))
}
enum Check {
    Running,
    Restart,
    Quota,
}
fn verify_state(pipe: &mut dyn Bridge, source: &str, id: &str, turn: &str, check: Check) -> bool {
    let Some(doc) = call(
        pipe,
        source,
        "read_thread",
        Json::object([
            ("threadId", Json::from(id)),
            ("hostId", Json::from("local")),
            ("turnLimit", Json::Int(1)),
            ("includeOutputs", Json::Bool(false)),
            ("maxOutputCharsPerItem", Json::Int(0)),
        ]),
    ) else {
        return false;
    };
    let Some(thread) = doc.get("thread") else {
        return false;
    };
    let Some([last]) = doc.get("turns").and_then(Json::as_array) else {
        return false;
    };
    let state = thread.get("status").and_then(|s| s.str_at("type"));
    let idle = matches!(state, Some("idle" | "notLoaded"));
    thread.str_at("id") == Some(id)
        && thread.str_at("kind") == Some("codex")
        && last.str_at("id") == Some(turn)
        && match check {
            Check::Running => {
                state == Some("active") && last.str_at("status") == Some("inProgress")
            }
            Check::Quota => idle && last.str_at("status") == Some("failed"),
            Check::Restart => {
                idle && matches!(last.str_at("status"), Some("interrupted" | "inProgress"))
            }
        }
}

fn send(
    pipe: &mut dyn Bridge,
    source: &str,
    id: &str,
    turn: &str,
    message: &str,
    request: &str,
) -> Option<String> {
    let doc = call_with_id(
        pipe,
        source,
        "send_message_to_thread",
        Json::object([
            ("threadId", Json::from(id)),
            ("hostId", Json::from("local")),
            ("prompt", Json::from(message)),
        ]),
        &format!("nx-{request}"),
    )?;
    let next = doc.str_at("turnId")?;
    (doc.str_at("threadId") == Some(id) && valid_thread_id(next) && turn != next)
        .then(|| next.to_owned())
}

/// Durable checkpoint for the input log before the bridge could send.
struct DesktopCursor<'a> {
    ordinal: i64,
    offset: u64,
    message_sha: &'a str,
}

impl<'a> DesktopCursor<'a> {
    fn parse(value: &'a str) -> Option<Self> {
        let (ordinal, rest) = value.split_once(':')?;
        let (offset, message_sha) = rest.split_once(':')?;
        Some(Self {
            ordinal: ordinal.parse().ok()?,
            offset: offset.parse().ok()?,
            message_sha,
        })
    }

    fn input(&self, path: &Path, turn: &str) -> Option<bool> {
        const LIMIT: u64 = 8 * 1024 * 1024;
        let mut file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let delta = len.checked_sub(self.offset)?;
        if delta > LIMIT || !rollout_boundary(&mut file, self.offset) {
            return None;
        }
        let mut bytes = Vec::new();
        (&mut file).take(delta + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != delta || file.metadata().ok()?.len() != len {
            return None;
        }
        self.exclusive_input(&bytes, turn)
    }

    fn exclusive_input(&self, bytes: &[u8], turn: &str) -> Option<bool> {
        if !bytes.ends_with(b"\n") {
            return None;
        }
        let mut started = false;
        let mut submitted = false;
        for line in bytes[..bytes.len() - 1].split(|byte| *byte == b'\n') {
            let record = Json::parse_bytes(line).ok()?;
            let payload = record.get("payload")?;
            match record.str_at("type") {
                Some("event_msg")
                    if matches!(
                        payload.str_at("type"),
                        Some("task_started" | "turn_started")
                    ) =>
                {
                    if started || payload.str_at("turn_id")? != turn {
                        return Some(false);
                    }
                    started = true;
                }
                Some("response_item") if payload.str_at("role") == Some("user") => {
                    let metadata = payload.get("internal_chat_message_metadata_passthrough")?;
                    let kinds = metadata.get("content_item_kinds")?.as_array()?;
                    if !kinds.is_empty()
                        && kinds.iter().all(|kind| {
                            matches!(
                                kind.as_str(),
                                Some("agents_md.instructions" | "environments.environment_context")
                            )
                        })
                    {
                        continue;
                    }
                    if !started || submitted || metadata.str_at("turn_id")? != turn {
                        return Some(false);
                    }
                    let [kind] = kinds else { return Some(false) };
                    let [item] = payload.get("content")?.as_array()? else {
                        return Some(false);
                    };
                    if kind.as_str() != Some("user.text")
                        || item.str_at("type") != Some("input_text")
                        || message_sha(item.str_at("text")?) != self.message_sha
                    {
                        return Some(false);
                    }
                    submitted = true;
                }
                _ => {}
            }
        }
        submitted.then_some(true)
    }
}

fn message_sha(message: &str) -> String {
    nx_vault::sha256::hex(&nx_vault::sha256::sha256(message.as_bytes()))
}

fn rollout_boundary(file: &mut File, offset: u64) -> bool {
    offset.checked_sub(1).is_some_and(|end| {
        let mut byte = [0];
        file.seek(SeekFrom::Start(end)).is_ok()
            && file.read_exact(&mut byte).is_ok()
            && byte == [b'\n']
    })
}

fn confirm_desktop_start(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    now: i64,
    turn: &str,
    start: &exec::StartedTurn,
    input: Option<bool>,
) -> Option<Attempt> {
    match input {
        Some(true) => exec::confirm(ledger, attempt, now, turn, start)
            .ok()
            .flatten(),
        Some(false) => exec::supersede(ledger, attempt, now),
        None => None,
    }
}

fn caller(
    home: &Path,
    settings: &Json,
    target: &str,
    ledger: &ContinuationStore,
) -> Option<String> {
    let configured = settings.str_at("resume_source_thread_id")?;
    let allowed = |id: &str| {
        id != target
            && user_thread(home, id)
            && ledger
                .data
                .get_path(&["work", id])
                .is_none_or(|w| matches!(w.str_at("state"), Some("done" | "retired")))
    };
    let state = database(home, "state_")?;
    let db = Winsqlite3::system();
    if !configured.is_empty() {
        if !valid_thread_id(configured) {
            return None;
        }
        if allowed(configured) {
            return Some(configured.to_owned());
        }
    }
    // A configured caller can itself be interrupted, or disappear when the desktop replaces
    // its history. Current clients use thread_source even with has_user_event=0.
    let rows = db
        .query(
            &state,
            "SELECT b.id FROM threads a JOIN threads b ON b.id<>a.id WHERE a.id=?1 AND b.archived=0 AND b.thread_source='user'
      AND b.source='vscode' AND b.attached_thread_parent_id IS NULL AND b.agent_nickname IS NULL
      AND b.agent_role IS NULL AND (b.agent_path IS NULL OR b.agent_path='/root')
      ORDER BY CASE WHEN a.project_id=b.project_id THEN 0 WHEN a.cwd=b.cwd AND a.project_id IS NULL AND b.project_id IS NULL THEN 1 ELSE 2 END,
      b.updated_at DESC,b.id LIMIT 64",
            &[text(target)],
        )
        .ok()?;
    rows.iter()
        .filter_map(|r| r.str("id"))
        .find(|id| allowed(id))
        .map(str::to_owned)
}

fn matches_switch(row: &Json, f: &SwitchFact) -> bool {
    f.enabled
        && !f.balance
        && f.origin != f.target
        && !f.operation_id.is_empty()
        && row.str_at("route") == Some("desktop")
        && row.str_at("desktop_proof") == Some("submission_process_v1")
        && (row.str_at("failure_kind") == Some("usage_limit")
            || (row.str_at("failure_kind") == Some(INTERRUPTED)
                && matches!(f.source.as_str(), "manual" | "relay")
                && row.int_at("stop_at").is_some_and(|t| {
                    t <= f.commit_fence / 1000 && t >= row.int_at("detected_at").unwrap_or(i64::MAX)
                })))
        && row.str_at("desktop_switch") == Some(&f.operation_id)
        && row.str_at("operation_id") == Some(&f.operation_id)
        && row.int_at("commit_fence") == Some(f.commit_fence)
        && row.str_at("target_auth_sha") == Some(&f.target_auth_sha)
        && row.str_at("origin_auth_sha") == Some(&f.origin_auth_sha)
        && row.str_at("target") == Some(&f.target)
        && row.str_at("expected_account_key") == Some(&f.expected_account_key)
        && row.str_at("revision").is_some_and(|s| !s.is_empty())
        && !["hidden", "paused", "unresolved"]
            .iter()
            .any(|k| row.get(k).is_some_and(Json::truthy))
}

fn update(ledger: &mut ContinuationStore, row: &Json, changes: Json, now: i64) {
    let Some(id) = row.str_at("thread_id") else {
        return;
    };
    let _ = ledger.transaction(now as f64, |s| {
        if s.data.get_path(&["work", id]) == Some(row) {
            let mut next = row.clone();
            stamp_json(&mut next, &changes, now as f64);
            if let Some(work) = s.data.get_mut("work") {
                work.set(id, next)
            }
        }
        Ok(())
    });
}

pub(super) fn guard(
    store: &Store,
    f: &SwitchFact,
    settings: &Json,
    cancelled: &AtomicBool,
) -> bool {
    !cancelled.load(Ordering::Acquire)
        && crate::service::bot_resume::read_settings(store).as_ref() == Some(settings)
        && settings.bool_at("task_continuation") == Some(true)
        && !crate::account_switch::journal_requires_recovery(store).unwrap_or(true)
        && credential_facts(store.auth_path()).is_some_and(|a| {
            a.digest == f.target_auth_sha
                && a.mtime_ms() == f.commit_fence
                && a.email.as_deref() == Some(&f.target)
                && a.account_key.as_deref() == Some(&f.expected_account_key)
        })
}

struct Review<'a> {
    store: &'a Store,
    reader: &'a OrcaRead,
    settings: &'a Json,
    cancelled: &'a AtomicBool,
    fact: &'a SwitchFact,
}
impl Review<'_> {
    fn dispatch(
        &self,
        ledger: &mut ContinuationStore,
        row: &Json,
        pipe: &mut dyn Bridge,
        runtime: &str,
        now: i64,
    ) -> Option<()> {
        let Self {
            store,
            reader,
            settings,
            cancelled,
            fact,
        } = *self;
        let id = row.str_at("thread_id")?;
        let turn = row.str_at("turn_id")?;
        let home = store.codex_home();
        let source = caller(home, settings, id, ledger)?;
        let message = settings.str_at("resume_message")?;
        let interrupted = row.str_at("failure_kind") == Some(INTERRUPTED);
        let check = || {
            if interrupted {
                Check::Restart
            } else {
                Check::Quota
            }
        };
        if !verify_state(pipe, &source, id, turn, check()) {
            return None;
        }
        let _account = nx_vault::exclusive_store_lock(store.snapshots_dir()).ok()?;
        let _settings = nx_vault::exclusive_file_lock(
            &store.state_path().with_extension("mobile-settings.lock"),
        )
        .ok()?;
        if !eligible(row, &latest(home, id)?)
            || !same_target(home, id, row)
            || !user_thread(home, &source)
            || !no_orca(reader, id, turn)
            || !guard(store, fact, settings, cancelled)
        {
            return None;
        }
        let (workspace, epoch) = exec::thread_location(home, id)?;
        if row
            .str_at("desktop_cwd")
            .is_some_and(|cwd| cwd != workspace)
            || row
                .str_at("desktop_rollout")
                .is_some_and(|rollout| rollout != epoch)
        {
            return None;
        }
        let ordinal = exec::turn_ordinal(home, id, turn)?;
        let mut rollout = File::open(&epoch).ok()?;
        let offset = rollout.metadata().ok()?.len();
        if !rollout_boundary(&mut rollout, offset) {
            return None;
        }
        let cursor = format!("{ordinal}:{offset}:{}", message_sha(message));
        let cut = Cut {
            target: Target {
                host: Host::ChatGptDesktop,
                execution_host: "local".into(),
                profile: home.canonicalize().ok()?.to_str()?.into(),
                session: id.into(),
                epoch,
                provider_thread: id.into(),
                workspace,
            },
            old_turn: turn.into(),
            host_item: None,
        };
        let reserved = exec::reserve(
            ledger,
            row,
            cut,
            if interrupted {
                TurnCondition::SwitchInterrupted
            } else {
                TurnCondition::UsageLimit
            },
            runtime,
            &cursor,
            &fact.expected_account_key,
            runtime,
            now,
        )
        .ok()
        .flatten()?;
        let now = crate::ports::Clock::now_unix(&crate::ports::SystemClock).max(now);
        if !guard(store, fact, settings, cancelled)
            || !same_target(home, id, row)
            || !verify_state(pipe, &source, id, turn, check())
            || exec::single_successor(home, &reserved.action().cut, ordinal)
                != Some(exec::Successor::Pending)
        {
            exec::change(ledger, &reserved, now, |a| {
                a.stop_before_dispatch(State::Superseded)
            })
            .ok()?;
            return None;
        }
        dispatch_reserved(ledger, &reserved, pipe, &source, message, now)?;
        Some(())
    }
}

fn dispatch_reserved(
    ledger: &mut ContinuationStore,
    reserved: &Attempt,
    pipe: &mut dyn Bridge,
    source: &str,
    message: &str,
    now: i64,
) -> Option<Attempt> {
    let pending = exec::change(ledger, reserved, now, Attempt::begin)
        .ok()
        .flatten()?;
    let cut = &pending.action().cut;
    let ack = send(
        pipe,
        source,
        &cut.target.provider_thread,
        &cut.old_turn,
        message,
        &pending.request().request,
    );
    exec::admission(ledger, &pending, now, ack.as_deref(), None, false)
        .ok()
        .flatten()
}

fn uncertain() -> Json {
    Json::object([
        ("state", Json::from("blocked")),
        ("reason", Json::from("action_outcome_unknown")),
        ("pending_receipt", Json::Bool(false)),
        ("unresolved", Json::Bool(true)),
        ("note", Json::from("请核对原线程，接续结果未确认")),
    ])
}

#[cfg(windows)]
pub(crate) fn poll(
    store: &Store,
    reader: &OrcaRead,
    settings: &Json,
    cancelled: &AtomicBool,
) -> i64 {
    use crate::ports::{Clock, SystemClock};
    let now = SystemClock.now_unix();
    let Ok(mut ledger) = ContinuationStore::open(store.data_dir(), now as f64) else {
        return 0;
    };
    let facts = SwitchFact::from_switches(&ledger.data);
    let Some(fact) = facts.last() else {
        return 0;
    };
    let mut deadline = 0;
    let ctx = Review {
        store,
        reader,
        settings,
        cancelled,
        fact,
    };
    for attempt in ledger
        .attempts()
        .filter(|a| a.action().cut.target.host == Host::ChatGptDesktop)
        .cloned()
        .collect::<Vec<_>>()
    {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        deadline = deadline.max(review_attempt(
            &mut ledger,
            &attempt,
            store,
            reader,
            &facts,
            now,
        ));
    }
    for row in ledger.work_rows() {
        if row.str_at("desktop_proof") != Some("submission_process_v1")
            || cancelled.load(Ordering::Acquire)
        {
            continue;
        }
        let (Some(id), Some(turn)) = (row.str_at("thread_id"), row.str_at("turn_id")) else {
            continue;
        };
        if !valid_thread_id(id) || !valid_thread_id(turn) {
            continue;
        }
        if ledger
            .attempts()
            .any(|a| a.action().cut.target.provider_thread == id && a.action().cut.old_turn == turn)
        {
            continue;
        }
        let state = row.str_at("state");
        if !matches!(state, Some("queued" | "sent" | "sending")) {
            continue;
        }
        if state == Some("queued") && !matches_switch(&row, fact) {
            if row.str_at("desktop_switch") != Some(&fact.operation_id) && !ledger.consumed(&row) {
                update(
                    &mut ledger,
                    &row,
                    Json::object([
                        ("state", Json::from("retired")),
                        ("note", Json::from("账号再次变化，未发送")),
                    ]),
                    now,
                );
            }
            continue;
        }
        let Some(bound) = facts.iter().rev().find(|f| matches_switch(&row, f)) else {
            continue;
        };
        let until = (bound.commit_fence / 1000).saturating_add(WINDOW);
        let current = latest(store.codex_home(), id);
        if state == Some("sent") && ledger.consumed(&row) {
            if let Some(next) = row.get("receipt").and_then(|r| r.str_at("turn")) {
                if valid_thread_id(next)&&next!=turn&&database(store.codex_home(),"thread_history_").is_some_and(|path|
                  Winsqlite3::system().query(&path,"SELECT 1 FROM thread_turns WHERE thread_id=?1 AND turn_id=?2 AND started_at>=?3 LIMIT 2",
                     &[text(id),text(next),SqlValue::Integer(bound.commit_fence/1000)]).is_ok_and(|r|r.len()==1)) {
                    update(
                        &mut ledger,
                        &row,
                        Json::object([
                            ("state", Json::from("done")),
                            ("linked", Json::from(next)),
                            ("note", Json::from("已在桌面端接续")),
                        ]),
                        now,
                    );
                    continue;
                }
            }
        }
        if state == Some("queued")
            && (now >= until || current.as_ref().is_some_and(|v| !eligible(&row, v)))
        {
            update(
                &mut ledger,
                &row,
                Json::object([
                    ("state", Json::from("retired")),
                    ("note", Json::from("原轮次已变化或等待超时，未发送")),
                ]),
                now,
            );
            continue;
        }
        if now >= until {
            update(&mut ledger, &row, uncertain(), now);
            continue;
        }
        deadline = deadline.max(until);
        if state == Some("queued") && current.is_some() && guard(store, fact, settings, cancelled) {
            if let Some(mut pipe) = windows::Pipe::connect(fact.commit_fence) {
                let runtime = pipe.generation();
                ctx.dispatch(&mut ledger, &row, &mut pipe, &runtime, now);
            }
        }
    }
    deadline
}

#[cfg(windows)]
fn review_attempt(
    ledger: &mut ContinuationStore,
    attempt: &Attempt,
    store: &Store,
    reader: &OrcaRead,
    facts: &[SwitchFact],
    now: i64,
) -> i64 {
    if attempt.state() == State::Reserved {
        // Reservation alone is not evidence of a send. The original poller
        // still owns admission and must win the revision check before writing.
        if now >= attempt.updated_at().saturating_add(WINDOW) {
            let _ = exec::change(ledger, attempt, now, |a| {
                a.stop_before_dispatch(State::Cancelled)
            });
        }
        return attempt.updated_at().saturating_add(WINDOW);
    }
    if attempt.state() == State::Dispatching && now >= attempt.dispatched_at().saturating_add(15) {
        let _ = exec::change(ledger, attempt, now, Attempt::reconcile);
    }
    if !matches!(
        attempt.state(),
        State::AwaitingStart | State::Reconciling | State::Started
    ) {
        return 0;
    }
    let Some(Admission::Accepted {
        operation: turn, ..
    }) = attempt.admission()
    else {
        return 0;
    };
    let cut = &attempt.action().cut;
    let thread = &cut.target.provider_thread;
    let home = store.codex_home();
    let Some(fact) = facts.iter().find(|fact| {
        Some(&fact.operation_id) == attempt.action().expected.switch_operation.as_ref()
    }) else {
        return 0;
    };
    let until = (fact.commit_fence / 1000).saturating_add(WINDOW);
    let start = exec::history_start(
        home,
        thread,
        turn,
        attempt.dispatched_at().max(fact.commit_fence / 1000),
    );
    let cursor = DesktopCursor::parse(&attempt.action().expected.cursor);
    let history = cursor
        .as_ref()
        .and_then(|cursor| exec::single_successor(home, cut, cursor.ordinal));
    if attempt.successor().is_none()
        && (history == Some(exec::Successor::Conflict)
            || matches!(&history, Some(exec::Successor::Only(next)) if next != turn))
    {
        let _ = exec::supersede(ledger, attempt, now);
        return 0;
    }
    if let Some(start) = start.filter(|start| start.started_at <= now) {
        if no_orca(reader, thread, turn)
            && exec::thread_location(home, thread).as_ref()
                == Some(&(cut.target.workspace.clone(), cut.target.epoch.clone()))
        {
            let input = if attempt.successor() == Some(turn) {
                Some(true)
            } else if history == Some(exec::Successor::Only(turn.to_owned()))
                && credential_facts(store.auth_path()).is_some_and(|a| {
                    a.digest == fact.target_auth_sha && a.mtime_ms() == fact.commit_fence
                })
                && exec::exact_writers(home, thread, turn, start.started_at, now).is_some_and(
                    |writers| {
                        owner(&writers, start.started_at, |pid, timestamp| {
                            windows::bridge_writer(
                                pid,
                                timestamp,
                                fact.commit_fence,
                                attempt.runtime_generation(),
                            )
                        })
                    },
                )
            {
                cursor.and_then(|cursor| {
                    if exec::competing_submission(home, cut, turn, attempt.dispatched_at(), now)? {
                        return Some(false);
                    }
                    if exec::single_successor(home, cut, cursor.ordinal) != history {
                        return None;
                    }
                    cursor.input(Path::new(&cut.target.epoch), turn)
                })
            } else {
                None
            };
            if let Some(current) = confirm_desktop_start(ledger, attempt, now, turn, &start, input) {
                return if current.state() == State::Started {
                    now.saturating_add(60)
                } else {
                    0
                };
            }
        }
    }
    if now >= until && attempt.state() == State::AwaitingStart {
        let _ = exec::change(ledger, attempt, now, Attempt::reconcile);
    }
    if attempt.state() == State::Started {
        now.saturating_add(60)
    } else if attempt.state() == State::AwaitingStart && now < until {
        until.saturating_add(30)
    } else {
        0
    }
}
#[cfg(not(windows))]
pub(crate) fn poll(_: &Store, _: &OrcaRead, _: &Json, _: &AtomicBool) -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn only_bot_may_switch_when_desktop_is_confirmed_absent() {
        use crate::ports::{FakeProcess, UnavailableProcess};
        let bot = Json::object([("orca_proof", "live_system_v1".into())]);
        let absent = FakeProcess::new(false);
        let home = Path::new("missing-test-home");
        assert!(switch_idle(home, 1, &absent, &bot));
        assert!(!switch_idle(home, 1, &UnavailableProcess, &bot));
        assert!(!switch_idle(home, 1, &absent, &Json::Null));
        assert!(!switch_idle(home, 1, &FakeProcess::new(true), &bot));
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "read-only probe of the running desktop on an authorized host"]
    fn inspect_running_desktop() {
        use crate::ports::{Clock, NativeProcess, SystemClock};
        let store = Store::new(
            std::env::var("NX_INSPECT_ROOT").unwrap(),
            PathBuf::from(std::env::var("USERPROFILE").unwrap()).join(".codex"),
        )
        .unwrap();
        let auth = credential_facts(store.auth_path()).unwrap();
        let rows = capture_for_switch(
            true,
            &store,
            &NativeProcess,
            SystemClock.now_unix(),
            &auth.digest,
        );
        let running = rows
            .iter()
            .filter(|r| r.str_at("failure_kind") == Some(INTERRUPTED))
            .count();
        println!("running={running} quota={}", rows.len() - running);
        assert!(running > 0);
        if let Ok(id) = std::env::var("NX_INSPECT_ATTACHED") {
            let home = store.codex_home();
            let parent = attached_parent(home, &id).expect("attached user chat required");
            let (turn, status, _, _, _) = latest(home, &id).unwrap();
            let mut row = Json::object([("desktop_parent", Json::from(parent.as_str()))]);
            assert!(same_target(home, &id, &row));
            assert!(!same_target(home, &parent, &row));
            row.set("desktop_parent", Json::from(id.as_str()));
            assert!(!same_target(home, &id, &row));
            if status == "inProgress" && active(&id, &turn) {
                assert!(rows.iter().any(|r| r.str_at("thread_id") == Some(&id)
                    && r.str_at("turn_id") == Some(&turn)
                    && r.str_at("desktop_parent") == Some(&parent)));
                println!("active attached submission verified");
            }
            println!("attached identity verified");
        }
    }

    struct Reply(Option<Json>);
    impl Bridge for Reply {
        fn request(&mut self, _: &str, _: Json) -> Option<Json> {
            let value = self.0.take()?;
            Some(Json::object([
                ("success", Json::Bool(true)),
                (
                    "contentItems",
                    Json::Array(vec![Json::object([
                        ("type", Json::from("inputText")),
                        ("text", Json::from(value.to_compact().unwrap())),
                    ])]),
                ),
            ]))
        }
    }
    #[test]
    fn only_the_original_turn_interrupted_during_shutdown_is_eligible() {
        let row = Json::object([
            ("failure_kind", Json::from(INTERRUPTED)),
            ("started_at", Json::Int(1)),
            ("completed_at", Json::Int(0)),
            ("stop_at", Json::Int(10)),
            ("commit_fence", Json::Int(11000)),
            ("turn_id", Json::from("old")),
        ]);
        for (id, state, end, accept) in [
            ("old", "inProgress", 0, true),
            ("old", "completed", 10, false),
            ("old", "interrupted", 9, false),
            ("old", "interrupted", 10, true),
            ("old", "interrupted", 42, false),
            ("new", "inProgress", 0, false),
        ] {
            assert_eq!(
                eligible(&row, &(id.to_owned(), state.to_owned(), 1, end, false)),
                accept
            );
        }
    }

    #[test]
    fn restart_needs_an_active_turn_before_and_inactive_same_turn_after() {
        for (state, status, before, after) in [
            ("active", "inProgress", true, false),
            ("notLoaded", "inProgress", false, true),
            ("idle", "interrupted", false, true),
            ("idle", "completed", false, false),
            ("idle", "failed", false, false),
            ("active", "interrupted", false, false),
        ] {
            let doc=Json::parse(r#"{"thread":{"id":"target","kind":"codex","status":{"type":"STATE"}},"turns":[{"id":"original","status":"STATUS"}]}"#.replace("STATE",state).replace("STATUS",status).as_str()).unwrap();
            assert_eq!(
                verify_state(
                    &mut Reply(Some(doc.clone())),
                    "target",
                    "target",
                    "original",
                    Check::Running
                ),
                before
            );
            assert_eq!(
                verify_state(
                    &mut Reply(Some(doc.clone())),
                    "source",
                    "target",
                    "original",
                    Check::Restart
                ),
                after
            );
            assert!(!verify_state(
                &mut Reply(Some(doc)),
                "source",
                "target",
                "new",
                Check::Restart
            ));
        }
    }

    #[test]
    fn desktop_read_requires_exact_idle_failed_turn() {
        let verify = |pipe: &mut dyn Bridge, source: &str, id: &str, turn: &str| {
            verify_state(pipe, source, id, turn, Check::Quota)
        };
        let doc=Json::parse(r#"{"thread":{"id":"target","kind":"codex","status":{"type":"idle"}},"turns":[{"id":"failed","status":"failed"}]}"#).unwrap();
        assert!(verify(
            &mut Reply(Some(doc.clone())),
            "source",
            "target",
            "failed"
        ));
        assert!(!verify(
            &mut Reply(Some(doc.clone())),
            "source",
            "target",
            "older"
        ));
        assert!(!verify(
            &mut Reply(Some(doc.clone())),
            "source",
            "other",
            "failed"
        ));
        let mut active = doc;
        active
            .get_mut("thread")
            .unwrap()
            .set("status", Json::object([("type", Json::from("active"))]));
        assert!(!verify(
            &mut Reply(Some(active)),
            "source",
            "target",
            "failed"
        ));
    }
    #[test]
    fn lost_or_wrong_ack_is_not_success() {
        let new = "cccccccc-1111-2222-3333-444444444444";
        for (target, turn, ok) in [
            ("other", new, false),
            ("target", "old", false),
            ("target", new, true),
        ] {
            let mut reply = Reply(Some(Json::object([
                ("threadId", Json::from(target)),
                ("turnId", Json::from(turn)),
            ])));
            assert_eq!(
                send(&mut reply, "source", "target", "old", "continue", "request").is_some(),
                ok
            );
        }
        assert!(send(
            &mut Reply(None),
            "source",
            "target",
            "old",
            "continue",
            "request"
        )
        .is_none());
        assert_eq!(uncertain().bool_at("unresolved"), Some(true));
    }

    #[test]
    fn desktop_fixture_sends_once_and_persists_the_operation_across_restart() {
        use crate::continuation_exec::tests::Fixture;
        for lost in [false, true] {
            let fixture = Fixture::new(Host::ChatGptDesktop);
            let mut ledger = fixture.open();
            let reserved = fixture.reserve(&mut ledger).unwrap();
            let target = &reserved.action().cut.target.provider_thread;
            let next = "cccccccc-1111-2222-3333-444444444444";
            let mut bridge = Reply(
                (!lost)
                    .then(|| Json::object([("threadId", target.into()), ("turnId", next.into())])),
            );
            let receipt = dispatch_reserved(
                &mut ledger,
                &reserved,
                &mut bridge,
                "source",
                "continue",
                12,
            )
            .unwrap();
            assert_eq!(
                receipt.state(),
                if lost {
                    State::Reconciling
                } else {
                    State::AwaitingStart
                }
            );
            let mut restarted = fixture.open();
            assert!(fixture.reserve(&mut restarted).is_none());
            assert!(dispatch_reserved(
                &mut restarted,
                &reserved,
                &mut Reply(None),
                "source",
                "continue",
                13
            )
            .is_none());
            let saved = restarted.attempt(&fixture.cut).unwrap().clone();
            let start = exec::StartedTurn {
                started_at: 13,
                ordinal: 2,
                finished: None,
            };
            assert!(
                exec::confirm(&mut restarted, &saved, 13, "human-turn", &start)
                    .unwrap()
                    .is_none()
            );
            let observed =
                confirm_desktop_start(&mut restarted, &saved, 13, next, &start, Some(true));
            assert_eq!(
                observed.map(|a| a.state()),
                (!lost).then_some(State::Started)
            );
        }
    }

    #[test]
    fn desktop_manual_input_racing_bridge_ack_never_confirms_start() {
        use crate::continuation_exec::tests::Fixture;
        let next = "cccccccc-1111-2222-3333-444444444444";
        let human = "dddddddd-1111-2222-3333-444444444444";
        let start_line = |turn: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"task_started","turn_id":"{turn}"}}}}"#
            ) + "\n"
        };
        let input_line = |turn: &str, message: &str| {
            format!(
                r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{message}"}}],"internal_chat_message_metadata_passthrough":{{"turn_id":"{turn}","content_item_kinds":["user.text"]}}}}}}"#
            ) + "\n"
        };
        let expected_sha = message_sha("continue");
        let cursor = DesktopCursor {
            ordinal: 1,
            offset: 1,
            message_sha: &expected_sha,
        };
        let automatic = start_line(next) + &input_line(next, "continue");
        for (rollout, expected) in [
            (
                start_line(human) + &input_line(human, "manual") + &automatic,
                State::Superseded,
            ),
            (
                start_line(next) + &input_line(next, "manual") + &input_line(next, "continue"),
                State::Superseded,
            ),
            (start_line(next), State::AwaitingStart),
            (automatic, State::Started),
        ] {
            let fixture = Fixture::new(Host::ChatGptDesktop);
            let mut ledger = fixture.open();
            let reserved = fixture.reserve(&mut ledger).unwrap();
            let target = &reserved.action().cut.target.provider_thread;
            let mut bridge = Reply(Some(Json::object([
                ("threadId", target.into()),
                ("turnId", next.into()),
            ])));
            let receipt = dispatch_reserved(
                &mut ledger,
                &reserved,
                &mut bridge,
                "source",
                "continue",
                12,
            )
            .unwrap();
            let start = exec::StartedTurn {
                started_at: 13,
                ordinal: 2,
                finished: None,
            };
            let input = cursor.exclusive_input(rollout.as_bytes(), next);
            let observed = confirm_desktop_start(&mut ledger, &receipt, 13, next, &start, input);
            assert_eq!(observed.as_ref().unwrap_or(&receipt).state(), expected);
            assert_eq!(
                observed.as_ref().and_then(Attempt::successor),
                (expected == State::Started).then_some(next)
            );
            assert!(fixture.reserve(&mut fixture.open()).is_none());
        }
    }
    #[test]
    fn only_one_verified_process_can_own_the_turn() {
        let id = "pid:26044:083e292d-8cde-48b7-a6f0-9dfee24b851c".to_string();
        let proof = |pid, start| pid == 26044 && start == 100;
        assert!(owner(std::slice::from_ref(&id), 100, proof));
        assert!(!owner(&[], 100, proof));
        assert!(!owner(&[id.clone(), id.clone()], 100, proof));
        assert!(!owner(&[id], 99, proof));
        assert!(!owner(&["pid:26044:bad".into()], 100, proof));
    }
    #[test]
    fn rescue_only_unclaimed_missing_binding() {
        let mut old = Json::object([
            ("state", Json::from("blocked")),
            ("reason", Json::from("orca_no_binding")),
            ("turn_id", Json::from("t")),
        ]);
        let row = old.clone();
        assert!(replaceable(&old, &row));
        for key in [
            "hidden",
            "paused",
            "unresolved",
            "claim",
            "receipt",
            "request_id",
        ] {
            old.set(key, Json::Bool(true));
            assert!(!replaceable(&old, &row));
            old.remove(key);
        }
        old.set("reason", Json::from("orca_dispatch_unknown"));
        assert!(!replaceable(&old, &row));
    }
}
