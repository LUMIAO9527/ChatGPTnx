//! Read-only entry point for the unified continuation watcher. The existing
//! desktop and Orca schedulers retain their admission paths.
use crate::{
    desktop_resume::{database, text},
    orca_read::{OrcaRead, OrcaReadError},
    resume_dispatch::{command_supports, execute_cli, valid_thread_id, OrcaCliRunner},
    sqlite_ro::{SqlRow, SqlValue, SqliteRead},
};
use nx_continuation::{
    machine::{
        self, Admission, Assessment, Capabilities, ChannelCapability, Cut, Evidence, Host,
        Ineligible, Observation, PreparedAction, ReadAdapter, Request, Revision, Snapshot,
        Strategy, Target, TurnCondition,
    },
    ownership::classify_ownership,
    Ownership,
};
use nx_vault::json::Json;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Account readiness is supplied by the caller's committed switch review.
#[derive(Default)]
pub struct Context<'a> {
    pub now: i64,
    pub switch_operation: Option<&'a str>,
    pub account_route: &'a str,
    pub configuration: u64,
    pub cancelled: bool,
    pub desktop_caller: Option<&'a str>,
    pub switch_commit_ms: Option<i64>,
}

pub struct Watcher<'a> {
    pub codex_home: &'a Path,
    pub sqlite: &'a dyn SqliteRead,
    pub orca: &'a OrcaRead,
    pub orca_cli: Option<&'a dyn OrcaCliRunner>,
    pub codex_cli: Option<&'a Path>,
    pub process_owner: &'a dyn Fn(u32, i64) -> Option<ProcessOwner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOwner {
    Desktop { birth: i64 },
    Cli { birth: i64, image: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrcaReceiptSurface {
    pub wait_command: bool,
    pub retry_request_option: bool,
    pub journal_columns: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub thread: String,
    pub turn: String,
    pub role: Option<String>,
    pub snapshot: Option<Snapshot>,
    pub assessment: Assessment,
    pub capabilities: Option<Capabilities>,
    pub orca_receipt_surface: Option<OrcaReceiptSurface>,
}

impl Watcher<'_> {
    /// Discover recent failures across all workspaces and Orca placements.
    /// An unavailable source cannot authorize another source to claim its turn.
    pub fn scan(&self, since: i64, context: &Context<'_>) -> Vec<Detection> {
        let mut cuts = BTreeSet::new();
        if let Some(history) = database(self.codex_home, "thread_history_") {
            if let Ok(rows) = self.sqlite.query(
                &history,
                "SELECT t.thread_id, t.turn_id FROM thread_turns t
                 WHERE t.status='failed' AND t.completed_at>=?1 AND t.completed_at<=?2
                   AND NOT EXISTS (SELECT 1 FROM thread_turns n WHERE n.thread_id=t.thread_id
                     AND n.rollout_ordinal>t.rollout_ordinal)",
                &[SqlValue::Integer(since), SqlValue::Integer(context.now)],
            ) {
                cuts.extend(rows.iter().filter_map(|r| {
                    Some((r.str("thread_id")?.to_owned(), r.str("turn_id")?.to_owned()))
                }));
            }
        }
        cuts.extend(
            self.orca
                .shadow_submissions_since(since.saturating_mul(1000))
                .unwrap_or_default(),
        );
        cuts.into_iter()
            .filter(|(thread, turn)| valid_thread_id(thread) && valid_thread_id(turn))
            .map(|(thread, turn)| self.inspect(&thread, &turn, context))
            .filter(|d| {
                d.snapshot
                    .as_ref()
                    .is_none_or(|s| s.condition != TurnCondition::Completed)
            })
            .collect()
    }

    pub fn inspect(&self, thread: &str, turn: &str, context: &Context<'_>) -> Detection {
        let facts = self.observe_cut(thread, turn, context);
        let mut detection = Detection {
            thread: thread.into(),
            turn: turn.into(),
            role: None,
            snapshot: None,
            capabilities: None,
            orca_receipt_surface: None,
            assessment: blocked(Ineligible::IdentityUnknown),
        };
        match facts {
            Ok((snapshot, role)) => {
                let (capabilities, surface) = self.probe_cut(&snapshot, context);
                let reader = Review {
                    watcher: self,
                    thread,
                    turn,
                    context,
                    capabilities: &capabilities,
                };
                let assessment = machine::shadow(
                    &reader,
                    &snapshot.cut.target,
                    None,
                    context.now,
                    Strategy::SendMessage,
                );
                if assessment == Err(Ineligible::StaleTarget) {
                    detection.assessment = blocked(Ineligible::StaleTarget);
                    return detection;
                }
                detection.assessment = assessment.unwrap_or_else(blocked);
                detection.snapshot = Some(snapshot);
                detection.role = role;
                detection.capabilities = Some(capabilities);
                detection.orca_receipt_surface = surface;
            }
            Err(Ineligible::CompetingWriter) => {
                detection.assessment.state = machine::State::Waiting;
                detection.assessment.reason = Some(Ineligible::CompetingWriter);
            }
            Err(reason) => detection.assessment = blocked(reason),
        }
        detection
    }

    fn observe_cut(
        &self,
        thread: &str,
        turn: &str,
        context: &Context<'_>,
    ) -> Result<(Snapshot, Option<String>), Ineligible> {
        if !valid_thread_id(thread) || !valid_thread_id(turn) {
            return Err(Ineligible::IdentityUnknown);
        }
        match self.orca.shadow_submission_seen(thread, turn) {
            Ok(true) => return self.orca_cut(thread, turn, context),
            Ok(false) => (),
            Err(_) => return Err(Ineligible::IdentityUnknown),
        }
        let missing = Ineligible::IdentityUnknown;
        let latest = self.latest_turn(thread).ok_or(missing)?;
        let start = latest.int("started_at").ok_or(missing)?;
        let end = latest.int("completed_at").unwrap_or(context.now);
        let current_turn = latest.str("turn_id").ok_or(missing)?;
        if current_turn != turn {
            return Err(Ineligible::StaleTarget);
        }
        let condition = condition(&latest);
        let logs = database(self.codex_home, "logs_").ok_or(missing)?;
        let writers = self
            .sqlite
            .query(
                &logs,
                "SELECT DISTINCT process_uuid FROM logs WHERE thread_id=?1 AND ts BETWEEN ?2 AND ?3
             AND target='codex_core::session::turn' AND instr(feedback_log_body,?4)>0 LIMIT 2",
                &[
                    text(thread),
                    SqlValue::Integer(start),
                    SqlValue::Integer(end),
                    text(&format!("submission.id=\"{turn}\"")),
                ],
            )
            .map_err(|_| missing)?;
        let writer = match writers.as_slice() {
            [writer] => writer,
            [] => return Err(missing),
            _ => return Err(Ineligible::CompetingWriter),
        };
        let (pid, token) = writer
            .str("process_uuid")
            .and_then(|v| v.strip_prefix("pid:"))
            .and_then(|v| v.split_once(':'))
            .ok_or(missing)?;
        if !valid_thread_id(token) {
            return Err(missing);
        }
        let pid = pid
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 0)
            .ok_or(missing)?;
        let (host, birth) = match (self.process_owner)(pid, start).ok_or(missing)? {
            ProcessOwner::Desktop { birth } => (Host::ChatGptDesktop, birth),
            ProcessOwner::Cli { birth, image } => {
                if self.codex_cli.is_some_and(|requested| {
                    !requested.is_absolute()
                        || std::fs::canonicalize(requested).ok().as_ref() != Some(&image)
                }) {
                    return Err(missing);
                }
                (Host::CodexCli, birth)
            }
        };
        if birth <= 0 || birth >= start.saturating_mul(1000) {
            return Err(missing);
        }
        let (workspace, epoch) = self.codex_location(thread, host).ok_or(missing)?;
        let target = Target {
            host,
            execution_host: "local".into(),
            profile: normalized_absolute(self.codex_home).ok_or(missing)?,
            session: thread.into(),
            epoch,
            provider_thread: thread.into(),
            workspace,
        };
        Ok((
            snapshot(
                Cut {
                    target,
                    old_turn: turn.into(),
                    host_item: None,
                },
                Facts {
                    cursor: latest.int("rollout_ordinal").ok_or(missing)?.to_string(),
                    generation: format!("{pid}:{birth}:{token}"),
                    ownership: Ownership::Nx,
                    condition,
                    competing_writer: false,
                    cancelled: false,
                },
                context,
            ),
            None,
        ))
    }

    fn latest_turn(&self, thread: &str) -> Option<SqlRow> {
        let history = database(self.codex_home, "thread_history_")?;
        let mut rows = self.sqlite.query(&history,
            "SELECT turn_id,status,started_at,completed_at,error_json,root_turn_id,rollout_ordinal
             FROM thread_turns WHERE thread_id=?1 ORDER BY rollout_ordinal DESC LIMIT 2",
            &[text(thread)],
        ).ok()?.into_iter();
        let row = rows.next()?;
        let ordinal = row.int("rollout_ordinal")?;
        let turn = row.str("turn_id")?;
        if rows
            .next()
            .is_some_and(|next| next.int("rollout_ordinal") == Some(ordinal))
            || row.str("root_turn_id").is_some_and(|root| root != turn)
        {
            return None;
        }
        Some(row)
    }

    fn codex_location(&self, thread: &str, host: Host) -> Option<(String, String)> {
        let state = database(self.codex_home, "state_")?;
        let rows = self.sqlite.query(&state,
            "SELECT cwd,rollout_path,attached_thread_parent_id FROM threads WHERE id=?1
             AND archived=0 AND agent_role IS NULL AND agent_nickname IS NULL AND thread_source='user'",
            &[text(thread)],
        ).ok()?;
        let [row] = rows.as_slice() else {
            return None;
        };
        if let Some(parent) = row.str("attached_thread_parent_id") {
            if host != Host::ChatGptDesktop || parent == thread || !valid_thread_id(parent) {
                return None;
            }
            let parents = self.sqlite.query(&state,
                "SELECT cwd FROM threads WHERE id=?1 AND archived=0 AND thread_source='user'
                 AND attached_thread_parent_id IS NULL AND agent_role IS NULL AND agent_nickname IS NULL",
                &[text(parent)],
            ).ok()?;
            if parents.len() != 1 || parents[0].str("cwd") != row.str("cwd") {
                return None;
            }
        }
        Some((
            normalized_absolute(Path::new(row.str("cwd")?))?,
            normalized_absolute(Path::new(row.str("rollout_path")?))?,
        ))
    }

    fn orca_cut(
        &self,
        thread: &str,
        turn: &str,
        context: &Context<'_>,
    ) -> Result<(Snapshot, Option<String>), Ineligible> {
        let missing = Ineligible::IdentityUnknown;
        let profile = self.orca.read_profile_state().map_err(|_| missing)?;
        let (binding, record) =
            self.orca
                .shadow_binding(thread, turn)
                .map_err(|error| match error {
                    OrcaReadError::NotFound(_) => Ineligible::StaleTarget,
                    _ => missing,
                })?;
        if self.orca.active_profile_id().ok().as_deref() != Some(&profile.profile_id) {
            return Err(Ineligible::StaleTarget);
        }
        let location = record.get("location").ok_or(missing)?;
        let workspace = location
            .str_at("worktreeId")
            .filter(|id| !id.is_empty())
            .or_else(|| location.str_at("workspaceId").filter(|id| !id.is_empty()))
            .map(str::to_owned)
            .or_else(|| self.latest_workspace(thread))
            .ok_or(missing)?;
        let root = self.orca.root().map_err(|_| missing)?;
        let root = root.canonicalize().ok().unwrap_or(root);
        // Python stored the native spelling of the resolved root.
        let profile_key = normalized_absolute(&root).ok_or(missing)?;
        let execution_host = location
            .str_at("executionHostId")
            .filter(|host| !host.is_empty())
            .ok_or(missing)?;
        let execution_host = location
            .str_at("wslDistro")
            .filter(|distro| !distro.is_empty())
            .map_or_else(
                || execution_host.into(),
                |distro| format!("{execution_host}/wsl/{distro}"),
            );
        let target = Target {
            host: Host::Orca,
            execution_host,
            profile: format!("{profile_key}/{}", profile.profile_id),
            session: binding.session_id.clone(),
            epoch: binding.epoch.clone(),
            provider_thread: thread.into(),
            workspace,
        };
        let quota = self
            .orca
            .usage_limit_cut(
                &binding.session_id,
                &binding.epoch,
                thread,
                turn,
                Some(binding.fence),
            )
            .ok();
        let history = self.latest_turn(thread);
        let condition = if !binding.latest_submission
            || history
                .as_ref()
                .is_some_and(|row| row.str("turn_id") != Some(turn))
        {
            TurnCondition::NewInput
        } else if binding.asleep {
            TurnCondition::Sleeping
        } else if quota.is_some() {
            TurnCondition::UsageLimit
        } else {
            history.as_ref().map_or(TurnCondition::Unknown, condition)
        };
        let mut ownership = classify_ownership(Some("orca"), Some(&binding.role)).ownership;
        if profile.self_managed() || binding.native_continue_pending {
            if ownership == Ownership::Nx {
                ownership = Ownership::OrcaNative;
            }
        }
        if quota.is_none() && condition == TurnCondition::UsageLimit {
            ownership = Ownership::Unknown;
        }
        let cancelled = quota.as_ref().is_some_and(|cut| {
            binding.cancelled_turn.as_deref() == Some(cut.turn_item_id.as_str())
        });
        let host_item = quota.map(|q| (q.turn_item_id, q.owner_fence));
        Ok((
            snapshot(
                Cut {
                    target,
                    old_turn: turn.into(),
                    host_item,
                },
                Facts {
                    cursor: binding.ordinal.to_string(),
                    generation: binding
                        .runtime_fence
                        .filter(|f| *f > 0)
                        .map_or_else(String::new, |f| f.to_string()),
                    ownership,
                    condition,
                    cancelled,
                    competing_writer: binding.unreconciled != Some(false)
                        || binding.provider_change_pending
                        || binding.owner_start_ms.is_some()
                        || binding.claim_status.as_deref() != Some("idle"),
                },
                context,
            ),
            Some(binding.role),
        ))
    }

    fn latest_workspace(&self, thread: &str) -> Option<String> {
        let state = database(self.codex_home, "state_")?;
        let rows = self
            .sqlite
            .query(
                &state,
                "SELECT cwd FROM threads WHERE id=?1",
                &[text(thread)],
            )
            .ok()?;
        let [row] = rows.as_slice() else {
            return None;
        };
        normalized_absolute(Path::new(row.str("cwd")?))
    }

    fn probe_cut(
        &self,
        snapshot: &Snapshot,
        context: &Context<'_>,
    ) -> (Capabilities, Option<OrcaReceiptSurface>) {
        let mut surface = None;
        let send_message = match snapshot.cut.target.host {
            Host::ChatGptDesktop => crate::desktop_resume::shadow_probe(
                context.switch_commit_ms.unwrap_or_default(),
                context.desktop_caller,
                &snapshot.cut,
            ),
            // A verified live owner proves reachability only. Shadow detection
            // does not launch executables or establish a resume/receipt contract.
            Host::CodexCli => ChannelCapability {
                reachable: true,
                ..Default::default()
            },
            Host::Orca => self
                .orca_cli
                .map_or_else(ChannelCapability::default, |runner| {
                    let (capability, advertised) = orca_capability(
                        runner,
                        &snapshot.cut.target,
                        self.orca.shadow_receipt_columns_present(),
                    );
                    surface = Some(advertised);
                    capability
                }),
        };
        (
            Capabilities {
                target: snapshot.cut.target.clone(),
                instance: snapshot.instance.clone(),
                owner_generation: snapshot.revision.owner_generation.clone(),
                account_route: snapshot.account_route.clone(),
                inspected_at: context.now,
                valid_until: context.now.saturating_add(1),
                send_message,
                invoke_continue: ChannelCapability::default(),
            },
            surface,
        )
    }
}

struct Facts {
    cursor: String,
    generation: String,
    ownership: Ownership,
    condition: TurnCondition,
    competing_writer: bool,
    cancelled: bool,
}

fn snapshot(cut: Cut, facts: Facts, context: &Context<'_>) -> Snapshot {
    Snapshot {
        instance: format!("{}:{}", cut.target.profile, facts.generation),
        cut,
        account_route: context.account_route.into(),
        ownership: facts.ownership,
        condition: facts.condition,
        competing_writer: facts.competing_writer,
        account_ready: context.switch_operation.is_some() && !context.account_route.is_empty(),
        cancelled: facts.cancelled || context.cancelled,
        revision: Revision {
            cursor: facts.cursor,
            owner_generation: facts.generation,
            switch_operation: context.switch_operation.map(str::to_owned),
            configuration: context.configuration,
        },
    }
}

fn condition(row: &SqlRow) -> TurnCondition {
    match row.str("status") {
        Some("failed")
            if row
                .str("error_json")
                .and_then(|e| Json::parse(e).ok())
                .is_some_and(|e| e.str_at("codexErrorInfo") == Some("usageLimitExceeded")) =>
        {
            TurnCondition::UsageLimit
        }
        Some("completed") => TurnCondition::Completed,
        Some("aborted" | "cancelled" | "interrupted") => TurnCondition::UserStopped,
        Some("awaitingApproval" | "awaitingInput") => TurnCondition::AwaitingApproval,
        Some("inProgress") => TurnCondition::Active,
        _ => TurnCondition::Unknown,
    }
}

fn normalized_absolute(path: &Path) -> Option<String> {
    use std::path::Component;
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    let clean: std::path::PathBuf = path.components().collect();
    let value = clean.to_str()?;
    if cfg!(windows) {
        Some(
            value
                .strip_prefix(r"\\?\")
                .unwrap_or(value)
                .replace('/', "\\")
                .to_lowercase(),
        )
    } else {
        Some(value.into())
    }
}

fn blocked(reason: Ineligible) -> Assessment {
    Assessment {
        state: if reason == Ineligible::StaleTarget {
            machine::State::Superseded
        } else {
            machine::State::Blocked
        },
        reason: Some(reason),
        prepared: None,
    }
}

fn orca_capability(
    runner: &dyn OrcaCliRunner,
    target: &Target,
    journal_columns: bool,
) -> (ChannelCapability, OrcaReceiptSurface) {
    let catalog = execute_cli(runner, &["agent-context"]).ok();
    let commands = catalog
        .as_ref()
        .and_then(|c| c.get("commands"))
        .and_then(Json::as_array)
        .unwrap_or_default();
    let command = commands
        .iter()
        .any(|entry| entry.str_at("command") == Some("agent send"));
    let parameters = command_supports(commands, "agent send", &["json"], &["id", "text"]);
    let retry_request_option =
        command_supports(commands, "agent send", &["retry-request"], &["id"]);
    let wait = command_supports(commands, "agent wait", &["json"], &["request-id"]);
    let reachable = target.execution_host == "local"
        && command_supports(commands, "agent show", &["json"], &["id"])
        && execute_cli(runner, &["agent", "show", &format!("orca_session_id:{}", target.session)])
            .is_ok_and(|show| {
                show.str_at("orcaSessionId") == Some(target.session.as_str())
                    && show.str_at("kind") == Some("chat")
                    && matches!(show.get("places").and_then(Json::as_array), Some([place])
                        if place.str_at("orcaSessionId") == Some(target.session.as_str())
                            && place.str_at("hostId") == Some(target.execution_host.as_str())
                            && place.str_at("kind") == Some("chat")
                            && place.str_at("agent") == Some("codex")
                            && matches!(place.str_at("state"), Some("done" | "working" | "waiting")))
            });
    (
        ChannelCapability {
            command,
            parameters,
            reachable,
            preserves_context: reachable,
            // The command catalog and journal column names carry no proof of
            // request-to-operation-to-successor binding for this host instance.
            ..Default::default()
        },
        OrcaReceiptSurface {
            wait_command: wait,
            retry_request_option,
            journal_columns,
        },
    )
}

struct Review<'a> {
    watcher: &'a Watcher<'a>,
    thread: &'a str,
    turn: &'a str,
    context: &'a Context<'a>,
    capabilities: &'a Capabilities,
}

impl ReadAdapter for Review<'_> {
    fn probe(&self, _: &Target) -> Capabilities {
        self.capabilities.clone()
    }

    fn observe(&self, target: &Target, _: Option<&str>) -> Result<Observation, Ineligible> {
        let (snapshot, _) = self
            .watcher
            .observe_cut(self.thread, self.turn, self.context)?;
        if &snapshot.cut.target != target {
            return Err(Ineligible::StaleTarget);
        }
        Ok(Observation {
            snapshot,
            events: Vec::new(),
        })
    }

    fn prepare(
        &self,
        snapshot: &Snapshot,
        strategy: Strategy,
    ) -> Result<PreparedAction, Ineligible> {
        let current = self.observe(&snapshot.cut.target, None)?.snapshot;
        if current != *snapshot {
            return Err(Ineligible::StaleTarget);
        }
        if !self.capabilities.channel(strategy).conditional_write {
            return Err(Ineligible::CompetingWriter);
        }
        Ok(PreparedAction {
            cut: snapshot.cut.clone(),
            expected: snapshot.revision.clone(),
            strategy,
        })
    }

    fn confirm(&self, _: &Target, _: &Request, _: &Admission, _: Option<&str>) -> Vec<Evidence> {
        // Existing executor confirmations stay on their existing paths.
        Vec::new()
    }
}
