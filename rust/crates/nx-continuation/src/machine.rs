//! Shared continuation contract. Host adapters supply facts; this module decides
//! what they permit and whether any successor is attributable to NX.
use crate::{store::ClaimKey, Ownership};
use nx_vault::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    ChatGptDesktop,
    CodexCli,
    Orca,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: Host,
    pub execution_host: String,
    pub profile: String,
    pub session: String,
    pub epoch: String,
    pub provider_thread: String,
    pub workspace: String,
}

impl Target {
    pub fn is_bound(&self) -> bool {
        [
            &self.execution_host,
            &self.profile,
            &self.session,
            &self.epoch,
            &self.provider_thread,
            &self.workspace,
        ]
        .into_iter()
        .all(|value| !value.trim().is_empty())
    }

    pub(crate) fn session_key(&self) -> ClaimKey {
        ClaimKey(vec![
            format!("{:?}", self.host),
            self.execution_host.clone(),
            self.profile.clone(),
            self.session.clone(),
            self.epoch.clone(),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub target: Target,
    pub old_turn: String,
    /// An authoritative host failure item and its owner/dispatch fence.
    pub host_item: Option<(String, i64)>,
}

impl Cut {
    pub fn key(&self) -> ClaimKey {
        if let Some((item, _)) = &self.host_item {
            if self.target.host == Host::Orca && self.target.execution_host == "local" {
                // Preserve the existing Orca journal-cut namespace. The fence
                // guards the attempt, but a new owner does not create a new cut.
                return ClaimKey(vec![
                    self.target.profile.clone(),
                    self.target.session.clone(),
                    self.target.epoch.clone(),
                    item.clone(),
                ]);
            }
            let mut key = self.target.session_key().0;
            key.insert(0, "nx-cut-v1".into());
            key.push(item.clone());
            ClaimKey(key)
        } else {
            ClaimKey::pair(&self.target.provider_thread, &self.old_turn)
        }
    }

    pub fn is_bound(&self) -> bool {
        self.target.is_bound()
            && !self.old_turn.trim().is_empty()
            && self
                .host_item
                .as_ref()
                .is_none_or(|(item, fence)| !item.is_empty() && *fence > 0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    SendMessage,
    InvokeContinue,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChannelCapability {
    pub command: bool,
    pub parameters: bool,
    pub reachable: bool,
    pub attributable_confirmation: bool,
    pub preserves_context: bool,
    pub conditional_write: bool,
    pub idempotent: bool,
    pub lookup_original: bool,
    pub may_resume_same_turn: bool,
}

impl ChannelCapability {
    pub fn eligible(self) -> bool {
        self.command
            && self.parameters
            && self.reachable
            && self.attributable_confirmation
            && self.preserves_context
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub target: Target,
    pub instance: String,
    pub owner_generation: String,
    pub account_route: String,
    pub inspected_at: i64,
    pub valid_until: i64,
    pub send_message: ChannelCapability,
    pub invoke_continue: ChannelCapability,
}

impl Capabilities {
    pub fn channel(&self, strategy: Strategy) -> ChannelCapability {
        match strategy {
            Strategy::SendMessage => self.send_message,
            Strategy::InvokeContinue => self.invoke_continue,
        }
    }

    fn matches(&self, snapshot: &Snapshot, now: i64) -> bool {
        self.target == snapshot.cut.target
            && !self.instance.is_empty()
            && self.instance == snapshot.instance
            && !self.owner_generation.is_empty()
            && self.owner_generation == snapshot.revision.owner_generation
            && !self.account_route.is_empty()
            && self.account_route == snapshot.account_route
            && (self.inspected_at..self.valid_until).contains(&now)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnCondition {
    UsageLimit,
    SwitchInterrupted,
    UserStopped,
    AwaitingApproval,
    Completed,
    Active,
    Sleeping,
    NewInput,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub cursor: String,
    pub owner_generation: String,
    pub switch_operation: Option<String>,
    pub configuration: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub cut: Cut,
    pub revision: Revision,
    pub instance: String,
    pub account_route: String,
    pub ownership: Ownership,
    pub condition: TurnCondition,
    pub competing_writer: bool,
    pub account_ready: bool,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedAction {
    pub cut: Cut,
    pub expected: Revision,
    pub strategy: Strategy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ineligible {
    IdentityUnknown,
    StaleTarget,
    IneligibleTurn,
    AccountPending,
    HostPending,
    CompetingWriter,
    HostOwnsContinuation,
    CapabilityUnavailable,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub operation: String,
    pub request: String,
    pub attempt: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    NotInvoked,
    RejectedBeforeAdmission,
    /// Authoritative host lookup confirmed that this exact original call was never admitted.
    ConfirmedNotAdmitted {
        operation: String,
        request: String,
    },
    Accepted {
        request: String,
        operation: String,
        queued: bool,
    },
    Unknown {
        lookup_key: Option<String>,
    },
}

impl Admission {
    fn confirms_not_admitted(&self, original: &Request) -> bool {
        matches!(self, Self::ConfirmedNotAdmitted { operation, request }
            if !operation.is_empty() && !request.is_empty()
                && operation == &original.operation && request == &original.request)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSource {
    NxExclusive,
    User,
    HostNative,
    SharedTurn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    Started { turn: String },
    Finished { turn: String, failed: bool },
    SameTurnResumed { generation: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub cut: Cut,
    pub cursor: String,
    pub source: EvidenceSource,
    pub nx_operation: String,
    pub request: String,
    pub host_operation: String,
    pub account_route: String,
    pub runtime_generation: String,
    pub event: HostEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub snapshot: Snapshot,
    pub events: Vec<Evidence>,
}

/// Detection, preflight and confirmation must be safe to repeat in shadow mode.
pub trait ReadAdapter {
    fn probe(&self, target: &Target) -> Capabilities;
    fn observe(&self, target: &Target, cursor: Option<&str>) -> Result<Observation, Ineligible>;
    fn prepare(
        &self,
        snapshot: &Snapshot,
        strategy: Strategy,
    ) -> Result<PreparedAction, Ineligible>;
    fn confirm(
        &self,
        target: &Target,
        request: &Request,
        admission: &Admission,
        cursor: Option<&str>,
    ) -> Vec<Evidence>;
}

pub trait WriteAdapter: ReadAdapter {
    fn send_message(&self, action: &PreparedAction, request: &Request, prompt: &str) -> Admission;
    fn invoke_continue(&self, action: &PreparedAction, request: &Request) -> Admission;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Detected,
    Waiting,
    Delegated,
    Ready,
    Reserved,
    Dispatching,
    AwaitingStart,
    Reconciling,
    Started,
    Finished,
    TurnFailed,
    Superseded,
    Cancelled,
    Blocked,
    SameTurnResumed,
}

impl State {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        [
            Self::Detected,
            Self::Waiting,
            Self::Delegated,
            Self::Ready,
            Self::Reserved,
            Self::Dispatching,
            Self::AwaitingStart,
            Self::Reconciling,
            Self::Started,
            Self::Finished,
            Self::TurnFailed,
            Self::Superseded,
            Self::Cancelled,
            Self::Blocked,
            Self::SameTurnResumed,
        ]
        .into_iter()
        .find(|state| state.name() == value)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Detected => "Detected",
            Self::Waiting => "Waiting",
            Self::Delegated => "Delegated",
            Self::Ready => "Ready",
            Self::Reserved => "Reserved",
            Self::Dispatching => "Dispatching",
            Self::AwaitingStart => "AwaitingStart",
            Self::Reconciling => "Reconciling",
            Self::Started => "Started",
            Self::Finished => "Finished",
            Self::TurnFailed => "TurnFailed",
            Self::Superseded => "Superseded",
            Self::Cancelled => "Cancelled",
            Self::Blocked => "Blocked",
            Self::SameTurnResumed => "SameTurnResumed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub state: State,
    pub reason: Option<Ineligible>,
    pub prepared: Option<PreparedAction>,
}

impl Snapshot {
    pub fn assess(&self) -> Assessment {
        let (state, reason) = if self.cancelled
            || self.condition == TurnCondition::UserStopped
            || self.ownership == Ownership::TerminatedDispatch
        {
            (State::Cancelled, Ineligible::Cancelled)
        } else if self.condition == TurnCondition::NewInput {
            (State::Superseded, Ineligible::StaleTarget)
        } else if !self.cut.is_bound()
            || self.ownership == Ownership::Unknown
            || self.revision.cursor.is_empty()
            || self.revision.owner_generation.is_empty()
        {
            (State::Blocked, Ineligible::IdentityUnknown)
        } else if self.ownership == Ownership::OrcaNative {
            (State::Delegated, Ineligible::HostOwnsContinuation)
        } else if self.competing_writer {
            (State::Waiting, Ineligible::CompetingWriter)
        } else if matches!(
            self.condition,
            TurnCondition::Sleeping | TurnCondition::Active | TurnCondition::AwaitingApproval
        ) {
            (State::Waiting, Ineligible::HostPending)
        } else if !matches!(
            self.condition,
            TurnCondition::UsageLimit | TurnCondition::SwitchInterrupted
        ) {
            (State::Blocked, Ineligible::IneligibleTurn)
        } else if !self.account_ready
            || self
                .revision
                .switch_operation
                .as_deref()
                .is_none_or(str::is_empty)
        {
            (State::Waiting, Ineligible::AccountPending)
        } else {
            return Assessment {
                state: State::Detected,
                reason: None,
                prepared: None,
            };
        };
        Assessment {
            state,
            reason: Some(reason),
            prepared: None,
        }
    }
}

/// Shadow evaluation accepts only the read contract. The reserved/write path is
/// intentionally separate from a diagnostic caller's capabilities.
pub fn shadow(
    adapter: &dyn ReadAdapter,
    target: &Target,
    cursor: Option<&str>,
    now: i64,
    preferred: Strategy,
) -> Result<Assessment, Ineligible> {
    let observed = adapter.observe(target, cursor)?;
    let snapshot = observed.snapshot;
    if &snapshot.cut.target != target {
        return Err(Ineligible::StaleTarget);
    }
    let assessment = snapshot.assess();
    if assessment.state != State::Detected {
        return Ok(assessment);
    }
    let caps = adapter.probe(target);
    let mut reason = Ineligible::CapabilityUnavailable;
    if caps.matches(&snapshot, now) {
        let other = match preferred {
            Strategy::SendMessage => Strategy::InvokeContinue,
            Strategy::InvokeContinue => Strategy::SendMessage,
        };
        for strategy in [preferred, other] {
            let cap = caps.channel(strategy);
            // Without a conditional endpoint the adapter must establish that
            // it owns the only possible writer during prepare.
            if !cap.eligible() {
                continue;
            }
            match adapter.prepare(&snapshot, strategy) {
                Ok(prepared)
                    if prepared.cut == snapshot.cut
                        && prepared.expected == snapshot.revision
                        && prepared.strategy == strategy =>
                {
                    return Ok(Assessment {
                        state: State::Ready,
                        reason: None,
                        prepared: Some(prepared),
                    })
                }
                Ok(_) | Err(Ineligible::StaleTarget) => return Err(Ineligible::StaleTarget),
                Err(Ineligible::CapabilityUnavailable) => continue,
                Err(error) => {
                    reason = error;
                    break;
                }
            }
        }
    }
    Ok(Assessment {
        state: State::Blocked,
        reason: Some(reason),
        prepared: None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub(crate) action: PreparedAction,
    pub(crate) request: Request,
    pub(crate) account_route: String,
    pub(crate) runtime_generation: String,
    pub(crate) state: State,
    pub(crate) revision: u64,
    pub(crate) admission: Option<Admission>,
    pub(crate) successor: Option<String>,
    pub(crate) resumed_generation: Option<String>,
    pub(crate) evidence_cursor: Option<String>,
    pub(crate) host_request: Option<String>,
    pub(crate) dispatched_at: Option<i64>,
    pub(crate) updated_at: i64,
}

impl Attempt {
    pub fn state(&self) -> State {
        self.state
    }
    pub fn review_state(&self) -> State {
        if self.state == State::Dispatching {
            State::Reconciling
        } else {
            self.state
        }
    }
    pub fn request(&self) -> &Request {
        &self.request
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn successor(&self) -> Option<&str> {
        self.successor.as_deref()
    }
    pub fn resumed_generation(&self) -> Option<&str> {
        self.resumed_generation.as_deref()
    }
    pub fn admission(&self) -> Option<&Admission> {
        self.admission.as_ref()
    }
    pub fn action(&self) -> &PreparedAction {
        &self.action
    }
    pub fn updated_at(&self) -> i64 {
        self.updated_at
    }
    pub fn host_request(&self) -> Option<&str> {
        self.host_request.as_deref()
    }
    pub fn account_route(&self) -> &str {
        &self.account_route
    }
    pub fn runtime_generation(&self) -> &str {
        &self.runtime_generation
    }
    pub fn dispatched_at(&self) -> i64 {
        self.dispatched_at.unwrap_or(self.updated_at)
    }

    pub(crate) fn holds_session(&self) -> bool {
        matches!(
            self.state,
            State::Ready
                | State::Reserved
                | State::Dispatching
                | State::AwaitingStart
                | State::Reconciling
                | State::Started
                | State::SameTurnResumed
        )
    }

    pub fn begin(&mut self) -> bool {
        if self.state != State::Reserved {
            return false;
        }
        self.move_to(State::Dispatching);
        true
    }

    pub fn stop_before_dispatch(&mut self, state: State) -> bool {
        if !matches!(self.state, State::Reserved | State::Ready)
            || !matches!(state, State::Cancelled | State::Superseded | State::Blocked)
        {
            return false;
        }
        self.move_to(state);
        true
    }

    pub fn record_admission(&mut self, admission: Admission) -> bool {
        self.record_host_admission(admission, None)
    }

    pub fn record_host_admission(
        &mut self,
        admission: Admission,
        host_request: Option<String>,
    ) -> bool {
        if !matches!(self.state, State::Dispatching | State::Reconciling) {
            return false;
        }
        if matches!(self.admission, Some(Admission::Accepted { .. })) {
            return false;
        }
        let next = match &admission {
            Admission::NotInvoked | Admission::RejectedBeforeAdmission
                if self.state == State::Dispatching =>
            {
                State::Ready
            }
            proof if proof.confirms_not_admitted(&self.request) => State::Ready,
            Admission::Accepted {
                request, operation, ..
            } if request == &self.request.request && !operation.is_empty() => State::AwaitingStart,
            Admission::Unknown { .. } => State::Reconciling,
            _ => return false,
        };
        self.host_request = host_request.or_else(|| self.host_request.clone());
        self.admission = Some(admission);
        self.move_to(next);
        true
    }

    pub fn reserve_fallback(&mut self, action: PreparedAction, request: String) -> bool {
        if self.state != State::Ready
            || action.cut != self.action.cut
            || action.expected != self.action.expected
            || action.strategy == self.action.strategy
            || request.is_empty()
            || request == self.request.request
            || self.request.attempt != 1
        {
            return false;
        }
        self.action = action;
        self.request.attempt += 1;
        self.request.request = request;
        self.admission = None;
        self.host_request = None;
        self.move_to(State::Reserved);
        true
    }

    pub fn reconcile(&mut self) -> bool {
        if !matches!(self.state, State::Dispatching | State::AwaitingStart) {
            return false;
        }
        self.move_to(State::Reconciling);
        true
    }

    /// A host disposition is valid only for the accepted operation. The
    /// canonical cut stays occupied even when the input joined another turn
    /// or the user withdrew the queued message.
    pub fn close_admitted(&mut self, host_operation: &str, disposition: State) -> bool {
        if !matches!(self.state, State::AwaitingStart | State::Reconciling)
            || !matches!(disposition, State::Superseded | State::Cancelled)
            || !matches!(&self.admission, Some(Admission::Accepted { operation, .. })
                if operation == host_operation)
        {
            return false;
        }
        self.move_to(disposition);
        true
    }

    pub fn confirm(&mut self, evidence: &Evidence) -> bool {
        let Some(Admission::Accepted { operation, .. }) = &self.admission else {
            return false;
        };
        if evidence.cut != self.action.cut
            || evidence.source != EvidenceSource::NxExclusive
            || evidence.cursor.is_empty()
            || evidence.nx_operation != self.request.operation
            || evidence.request != self.request.request
            || &evidence.host_operation != operation
            || evidence.account_route != self.account_route
            || evidence.runtime_generation != self.runtime_generation
        {
            return false;
        }
        let next = match (&evidence.event, self.state) {
            (HostEvent::Started { turn }, State::AwaitingStart | State::Reconciling)
                if !turn.is_empty() && turn != &self.action.cut.old_turn =>
            {
                self.successor = Some(turn.clone());
                State::Started
            }
            (
                HostEvent::SameTurnResumed { generation },
                State::AwaitingStart | State::Reconciling,
            ) if self.action.strategy == Strategy::InvokeContinue && !generation.is_empty() => {
                self.resumed_generation = Some(generation.clone());
                State::SameTurnResumed
            }
            (HostEvent::Finished { turn, failed }, State::Started)
                if self.successor.as_ref() == Some(turn) =>
            {
                if *failed {
                    State::TurnFailed
                } else {
                    State::Finished
                }
            }
            (HostEvent::Finished { turn, failed }, State::SameTurnResumed)
                if turn == &self.action.cut.old_turn =>
            {
                if *failed {
                    State::TurnFailed
                } else {
                    State::Finished
                }
            }
            _ => return false,
        };
        self.evidence_cursor = Some(evidence.cursor.clone());
        self.move_to(next);
        true
    }

    fn move_to(&mut self, next: State) {
        self.state = next;
        self.revision += 1;
    }

    /// Preserve the original request when an older writer released uncertainty
    /// without evidence. Later revisions on the unproven fallback are still
    /// counted so that a new lookup of the original request can be recorded.
    pub(crate) fn replay_reconciliation(&mut self, previous: &Self) {
        let same_call = self.request == previous.request && self.action == previous.action;
        let accepted = matches!(previous.admission, Some(Admission::Accepted { .. }));
        let bound_rejection = self
            .admission
            .as_ref()
            .is_some_and(|proof| proof.confirms_not_admitted(&previous.request));
        let allowed = match previous.state {
            State::Reconciling => {
                same_call
                    && match self.state {
                        State::Reconciling => !accepted || self.admission == previous.admission,
                        State::Ready => !accepted && bound_rejection,
                        State::AwaitingStart => {
                            !accepted
                                && matches!(&self.admission,
                    Some(Admission::Accepted { request, operation, .. })
                        if request == &previous.request.request && !operation.is_empty())
                        }
                        State::Started
                        | State::SameTurnResumed
                        | State::Superseded
                        | State::Cancelled => accepted && self.admission == previous.admission,
                        _ => false,
                    }
            }
            State::Dispatching
                if self.state == State::Ready
                    && matches!(self.admission, Some(Admission::ConfirmedNotAdmitted { .. })) =>
            {
                same_call && bound_rejection
            }
            _ => true,
        };
        if !allowed {
            let revision = self.revision;
            self.clone_from(previous);
            self.state = State::Reconciling;
            self.revision = revision;
        }
    }

    pub(crate) fn document(&self) -> Json {
        let cut = &self.action.cut;
        let target = &cut.target;
        let admission = match &self.admission {
            None => Json::Null,
            Some(Admission::NotInvoked) => Json::object([("status", Json::from("not_invoked"))]),
            Some(Admission::RejectedBeforeAdmission) => {
                Json::object([("status", Json::from("rejected"))])
            }
            Some(Admission::ConfirmedNotAdmitted { operation, request }) => Json::object([
                ("status", Json::from("confirmed_not_admitted")),
                ("operation", Json::from(operation)),
                ("request", Json::from(request)),
            ]),
            Some(Admission::Unknown { lookup_key }) => Json::object([
                ("status", Json::from("unknown")),
                ("lookup", optional_text(lookup_key)),
            ]),
            Some(Admission::Accepted {
                request,
                operation,
                queued,
            }) => Json::object([
                ("status", Json::from("accepted")),
                ("request", Json::from(request)),
                ("operation", Json::from(operation)),
                ("queued", Json::Bool(*queued)),
            ]),
        };
        Json::object([
            ("state", Json::from(self.state.name())),
            ("revision", Json::Int(self.revision as i64)),
            (
                "host",
                Json::from(match target.host {
                    Host::ChatGptDesktop => "desktop",
                    Host::CodexCli => "cli",
                    Host::Orca => "orca",
                }),
            ),
            ("execution_host", Json::from(&target.execution_host)),
            ("profile", Json::from(&target.profile)),
            ("session", Json::from(&target.session)),
            ("epoch", Json::from(&target.epoch)),
            ("workspace", Json::from(&target.workspace)),
            ("thread", Json::from(&target.provider_thread)),
            ("old_turn", Json::from(&cut.old_turn)),
            (
                "item",
                cut.host_item
                    .as_ref()
                    .map_or(Json::Null, |(item, _)| Json::from(item)),
            ),
            (
                "fence",
                cut.host_item
                    .as_ref()
                    .map_or(Json::Null, |(_, fence)| Json::Int(*fence)),
            ),
            (
                "strategy",
                Json::from(match self.action.strategy {
                    Strategy::SendMessage => "send",
                    Strategy::InvokeContinue => "continue",
                }),
            ),
            ("cursor", Json::from(&self.action.expected.cursor)),
            (
                "old_owner",
                Json::from(&self.action.expected.owner_generation),
            ),
            (
                "switch",
                optional_text(&self.action.expected.switch_operation),
            ),
            (
                "configuration",
                Json::from(self.action.expected.configuration.to_string()),
            ),
            ("operation", Json::from(&self.request.operation)),
            ("request", Json::from(&self.request.request)),
            ("attempt", Json::Int(self.request.attempt.into())),
            ("admission", admission),
            ("successor", optional_text(&self.successor)),
            (
                "resumed_generation",
                optional_text(&self.resumed_generation),
            ),
            ("evidence_cursor", optional_text(&self.evidence_cursor)),
            ("host_request", optional_text(&self.host_request)),
            (
                "dispatched_at",
                self.dispatched_at.map_or(Json::Null, Json::Int),
            ),
            ("account_route", Json::from(&self.account_route)),
            ("runtime", Json::from(&self.runtime_generation)),
            ("updated_at", Json::Int(self.updated_at)),
        ])
    }

    pub(crate) fn from_document(value: &Json) -> Option<Self> {
        let string = |field| value.str_at(field).map(str::to_owned);
        let cut = Cut {
            target: Target {
                host: match value.str_at("host")? {
                    "desktop" => Host::ChatGptDesktop,
                    "cli" => Host::CodexCli,
                    "orca" => Host::Orca,
                    _ => return None,
                },
                execution_host: string("execution_host")?,
                profile: string("profile")?,
                session: string("session")?,
                epoch: string("epoch")?,
                provider_thread: string("thread")?,
                workspace: string("workspace")?,
            },
            old_turn: string("old_turn")?,
            host_item: match (value.get("item")?, value.get("fence")?) {
                (Json::Null, Json::Null) => None,
                (Json::Str(item), Json::Int(fence)) => Some((item.clone(), *fence)),
                _ => return None,
            },
        };
        if !cut.is_bound() {
            return None;
        }
        let doc = value.get("admission")?;
        let admission = if doc.is_null() {
            None
        } else {
            Some(match doc.str_at("status")? {
                "not_invoked" => Admission::NotInvoked,
                "rejected" => Admission::RejectedBeforeAdmission,
                "confirmed_not_admitted" => Admission::ConfirmedNotAdmitted {
                    operation: doc.str_at("operation").unwrap_or_default().into(),
                    request: doc.str_at("request").unwrap_or_default().into(),
                },
                "unknown" => Admission::Unknown {
                    lookup_key: doc.str_at("lookup").map(str::to_owned),
                },
                "accepted" => Admission::Accepted {
                    request: doc.str_at("request")?.into(),
                    operation: doc.str_at("operation")?.into(),
                    queued: doc.bool_at("queued")?,
                },
                _ => return None,
            })
        };
        Some(Self {
            action: PreparedAction {
                cut,
                expected: Revision {
                    cursor: string("cursor")?,
                    owner_generation: string("old_owner")?,
                    switch_operation: string("switch"),
                    configuration: value.str_at("configuration")?.parse().ok()?,
                },
                strategy: match value.str_at("strategy")? {
                    "send" => Strategy::SendMessage,
                    "continue" => Strategy::InvokeContinue,
                    _ => return None,
                },
            },
            request: Request {
                operation: string("operation")?,
                request: string("request")?,
                attempt: value.int_at("attempt")?.try_into().ok()?,
            },
            state: State::parse(value.str_at("state")?)?,
            revision: value.int_at("revision")?.try_into().ok()?,
            admission,
            successor: string("successor"),
            resumed_generation: string("resumed_generation"),
            evidence_cursor: string("evidence_cursor"),
            host_request: string("host_request"),
            dispatched_at: value.int_at("dispatched_at"),
            account_route: string("account_route")?,
            runtime_generation: string("runtime")?,
            updated_at: value.int_at("updated_at")?,
        })
    }
}

fn optional_text(value: &Option<String>) -> Json {
    value.as_ref().map_or(Json::Null, Json::from)
}
