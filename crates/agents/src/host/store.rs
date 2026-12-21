//! What the host keeps, through [`HostStore`], which the daemon implements on its store.
//!
//! The host's memory holds only processes, channels and waits (I5): every state the app shows
//! is written here first, and a restart rebuilds the rest from it ([`super::restart`]).

use std::path::PathBuf;

use armageddon_proto::Event;
use armageddon_proto::ids::{BridgeId, EventId, Ref};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{
    Answer, AskBrief, AskRow, AskState, AskWhat, Question,
};
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
use armageddon_proto::local_api::ids::{AskId, PlaybookId, WorkstreamId, WorkstreamProposalId};
use armageddon_proto::local_api::tools::ToolPolicy;
use armageddon_proto::time::Timestamp;
use armageddon_proto::vocab::RequestKind;
use serde::{Deserialize, Serialize};

use crate::categorizer::{ActiveWorkstream, CategorizedEvent, PendingProposal};
use crate::mcp::{Proposes, RunRef, TurnSource};
use crate::model::{AgentKind, SessionId, SubagentCapability};
use crate::prompt::Nonce;
use crate::runtime::BoxFuture;

/// A session: `ses_` and a ULID, made by the store. Claude Code's own id for the
/// conversation is [`SessionRecord::claude`].
pub use armageddon_proto::local_api::ids::SessionId as HostSessionId;

/// How a session's turn ends when it went well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ends {
    /// A bounded subagent run: done once its turn ends.
    Done,
    /// A persistent Lead conversation: it waits for the next wake or user message.
    Idle,
}

/// Live mutable configuration fetched on every wake (`Task::once` and `Task::terminal`).
/// `cwd` is intentionally NOT here — it stays constant (a daemon-owned empty dir) across wakes.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSessionConfig {
    pub write_dirs: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub model: Option<String>,
    pub budget_usd: Option<f64>,
    pub sandbox_dir: Option<PathBuf>,
    pub tool_policy: ToolPolicy,
    pub active_mcps: Vec<String>,
}

/// What a session is started with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSetup {
    pub kind: AgentKind,
    #[serde(default = "default_read_only")]
    pub capability: SubagentCapability,
    /// Constant daemon-owned empty directory (never a user write folder).
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_dirs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_read: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_dir: Option<PathBuf>,
    pub model: Option<String>,
    /// Static constitution passed via `--append-system-prompt`.
    pub prompt: Option<String>,
    /// Each run's most, in US dollars; `None` when no budget is set.
    pub budget_usd: Option<f64>,
    /// The workstream this session belongs to, from the daemon's own record.
    pub workstream: Option<WorkstreamId>,
    /// Parent Lead session for spawned subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<HostSessionId>,
    /// Optional human-readable label (e.g. a subagent's task title).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Playbook that triggered this subagent, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook_id: Option<PlaybookId>,
    /// The first turn.
    pub first: Turn,
    pub ends: Ends,
    /// What its runs may propose.
    pub proposes: Proposes,
    /// Optional nonce kept for continuity.
    pub nonce: Option<Nonce>,
    /// Effective tool and MCP policy resolved for this session.
    #[serde(default, skip_serializing_if = "ToolPolicy::is_empty")]
    pub tool_policy: ToolPolicy,
    /// Enabled external MCP server names verified present in `~/.claude.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_mcps: Vec<String>,
}

const fn default_read_only() -> SubagentCapability {
    SubagentCapability::ReadOnly
}

/// A message to send as a run's turn.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    #[serde(with = "stored_text")]
    pub text: String,
    pub kind: TurnKind,
}

mod stored_text {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(text: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(text))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let text = String::deserialize(d)?;
        let bytes = STANDARD.decode(text).map_err(D::Error::custom)?;
        String::from_utf8(bytes).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    /// The first turn of a session.
    First,
    /// Your message.
    You,
    /// Explicit `/compact` command.
    Compact,
    /// Retry's line, when the failed run's last turn had ended.
    Retry,
    /// Retry's line, when the failed run was cut mid-turn.
    GoOn,
    /// The restart rule's line, for a run cut mid-turn by restart.
    Restarted,
    /// An answer the session waited for was lost in a restart.
    Lost,
    /// Additional events delivered to the session.
    More,
    /// The person's answer to the session's question.
    Answer,
    /// A bridge read request's answer.
    Bridge,
    /// The person's press on one of the session's pins.
    Pin,
    /// What the session waited on was withdrawn as its run failed.
    Withdrawn,
}

pub const TRY_AGAIN: &str = "Try again.";
pub const GO_ON: &str = "You were stopped partway through. Go on where you left off.";
pub const RESTARTED: &str = "Armageddon restarted while you were working, so a call you had \
                             made may not have finished. Go on where you left off.";
pub const ANSWER_LOST: &str = "The answer to your last bridge request was lost when Armageddon \
                               restarted. Ask again if you still need it.";
pub const QUESTION_ANSWERED: &str = "The person answered your question.";
pub const BRIDGE_ANSWERED: &str = "The answer to your bridge request came.";
pub const ANSWER_TOO_LARGE: &str = "The answer to your bridge request was too large to keep. \
                                    Ask for less if you still need it.";
pub const ONE_QUESTION: &str = "You have a question waiting for the person. Ask one at a \
                                time: end your turn, and its answer will come.";
pub const TOO_MANY_REQUESTS: &str = "Eight bridge requests already wait for answers. End your \
                                     turn, or wait for them, before asking another.";
pub const QUESTION_WITHDRAWN: &str = "Your question to the person was withdrawn when the run \
                                      failed, unanswered. Ask it again if you still need the \
                                      answer.";
pub const ANSWERS_WITHDRAWN: &str = "The answers to your bridge requests won't come: the run \
                                     failed while they were waited for. Ask again if you \
                                     still need them.";
pub const COMPACT_CMD: &str = "/compact";

pub const MAX_BRIDGE_WAITS: usize = 8;
pub(super) const NOTICE_BYTES: usize = 1024;
pub const MAX_HELD_ANSWER_BYTES: usize = 512 * 1024;
pub const MAX_HOST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_BRIDGE_ANSWER_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_BRIDGE_TURN_BYTES: usize = MAX_BRIDGE_ANSWER_BYTES + 64 * 1024;
pub const MAX_QUEUED_TURN_BYTES: usize = 2 * 1024 * 1024;

impl std::fmt::Debug for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Turn")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Turn {
    pub fn you(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: TurnKind::You,
        }
    }

    pub fn compact() -> Self {
        Self {
            text: COMPACT_CMD.into(),
            kind: TurnKind::Compact,
        }
    }

    pub fn retry() -> Self {
        Self {
            text: TRY_AGAIN.into(),
            kind: TurnKind::Retry,
        }
    }

    pub fn go_on() -> Self {
        Self {
            text: GO_ON.into(),
            kind: TurnKind::GoOn,
        }
    }

    pub fn restarted() -> Self {
        Self {
            text: RESTARTED.into(),
            kind: TurnKind::Restarted,
        }
    }

    pub fn more(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: TurnKind::More,
        }
    }

    pub fn lost() -> Self {
        Self {
            text: ANSWER_LOST.into(),
            kind: TurnKind::Lost,
        }
    }

    pub fn of(text: impl Into<String>, kind: TurnKind) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }

    /// Joins `next` onto the end of `self`, separated by a blank line.
    pub fn join(self, next: Turn) -> Self {
        let mut text = self.text;
        text.push_str("\n\n");
        text.push_str(&next.text);
        Self {
            text,
            kind: self.kind,
        }
    }

    /// Determines whether this turn originated from the user (`UserDriven`) or from an
    /// event/system trigger (`EventDriven`). Used for deterministic `spawn_subagent` playbook
    /// enforcement.
    pub fn source(&self) -> TurnSource {
        match self.kind {
            TurnKind::You | TurnKind::Pin => TurnSource::UserDriven,
            TurnKind::First
            | TurnKind::Compact
            | TurnKind::Retry
            | TurnKind::GoOn
            | TurnKind::Restarted
            | TurnKind::Lost
            | TurnKind::More
            | TurnKind::Answer
            | TurnKind::Bridge
            | TurnKind::Withdrawn => TurnSource::EventDriven,
        }
    }
}

/// A `bridge_request` whose answer a session waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeWait {
    pub key: String,
    pub request: armageddon_proto::RequestId,
    pub bridge: BridgeId,
    pub kind: RequestKind,
}

/// The question a session waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingQuestion {
    pub id: AskId,
    pub key: String,
    pub question: Question,
    pub asked_at: Timestamp,
}

impl WaitingQuestion {
    pub fn brief(&self) -> AskBrief {
        AskBrief {
            id: self.id.clone(),
            what: AskWhat::Question(self.question.clone()),
        }
    }

    pub fn matches(&self, key: &str, what: &AskWhat, asked_at: Timestamp) -> bool {
        self.key == key
            && self.asked_at == asked_at
            && matches!(what, AskWhat::Question(q) if q == &self.question)
    }
}

/// A tool row still open in the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTool {
    pub n: u64,
    pub call: ToolCall,
}

/// A session's record, as the store keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: HostSessionId,
    /// Claude Code's session id (`--session-id`, `--resume`).
    pub claude: SessionId,
    pub setup: SessionSetup,
    pub model: String,
    pub state: SessionState,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub ran_ms: u64,
    pub running_since: Option<Timestamp>,
    pub cost_micros: Option<u64>,
    /// True once Claude Code has started and persisted its session transcript.
    pub claude_started: bool,
    /// True when the last run ended without a `Result` (cut mid-turn).
    pub cut_mid_turn: bool,
    /// True once the restart rule has already resumed this run.
    pub resumed_after_restart: bool,
    /// The turn queued for the next run, if any.
    pub queued_turn: Option<Turn>,
    /// The turn source of the currently active or queued turn.
    #[serde(default)]
    pub turn_source: TurnSource,
    /// The `bridge_request` answers this session waits on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridge_waits: Vec<BridgeWait>,
    /// The question this session waits on, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<WaitingQuestion>,
    /// Tool rows opened by the running process that don't have an outcome yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_tools: Vec<OpenTool>,
    /// The highest event seq already given to this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given_through: Option<i64>,
    /// The highest pin press seq already delivered to this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressed_through: Option<i64>,
}

impl SessionRecord {
    /// Clears `question` when the session is not `NeedsYou` for a question, so stored state
    /// never contradicts `state`.
    pub fn sealed(mut self) -> Self {
        let keeps_question = match (&self.state, &self.question) {
            (SessionState::NeedsYou { ask }, Some(q)) => {
                ask.id == q.id && matches!(ask.what, AskWhat::Question(_))
            }
            _ => false,
        };
        if !keeps_question {
            // Leave question only if running under a permission prompt? Safe to keep when
            // running_since is Some and question exists; otherwise clear.
            if self.running_since.is_none() && !matches!(self.state, SessionState::NeedsYou { .. })
            {
                self.question = None;
            }
        }
        self
    }

    pub fn brief(&self) -> Option<AskBrief> {
        self.question.as_ref().map(|q| AskBrief {
            id: q.id.clone(),
            what: AskWhat::Question(q.question.clone()),
        })
    }

    pub fn holds(&self, more: &Turn) -> bool {
        self.room_to_hold(more.text.len())
    }

    pub fn room_to_hold(&self, extra: usize) -> bool {
        let held = self.queued_turn.as_ref().map_or(0, |t| t.text.len() + 2);
        held + extra + self.bridge_waits.len() * NOTICE_BYTES <= MAX_QUEUED_TURN_BYTES
    }

    /// Updates `cost_micros` monotonically so cumulative totals reported across runs or
    /// `/compact` never decrease.
    pub fn record_cost_micros(&mut self, reported: u64) {
        self.cost_micros = Some(self.cost_micros.map_or(reported, |prev| prev.max(reported)));
    }
}

/// How a run ended in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Rested,
    Parked,
    Failed,
    Stopped,
    Interrupted,
}

/// A new ask to keep in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAsk {
    pub id: AskId,
    pub session: HostSessionId,
    pub key: String,
    pub what: AskWhat,
    pub rule: Option<String>,
    pub asked_at: Timestamp,
    /// True when already answered by a rule at creation time.
    pub by_rule: bool,
}

/// What the store answered when saving an ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskSaved {
    pub ask: AskRow,
    pub changes: AskChanges,
}

/// The asks asked or withdrawn as a side effect of a state transition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskChanges {
    pub asked: Vec<AskRow>,
    pub removed: Vec<AskRow>,
}

impl AskChanges {
    pub fn is_empty(&self) -> bool {
        self.asked.is_empty() && self.removed.is_empty()
    }
}

/// What `interrupt_runs` ended on startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interrupted {
    pub runs: u32,
    pub asks: AskChanges,
}

pub const MAX_ASK_KEY_BYTES: usize = 512;
pub const MAX_RULE_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("the ask already ended")]
    AskEnded { state: AskState },
    #[error("{0}")]
    Failed(String),
}

/// What the daemon implements on its store for [`super::Host`].
pub trait HostStore: Send + Sync {
    fn new_id(&self) -> Result<HostSessionId, StoreError>;
    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>>;
    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>>;
    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>>;
    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>>;
    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>>;

    /// Rebuilds mutable session configuration (`write_dirs`, `deny_read`, `model`, `budget_usd`,
    /// `sandbox_dir`) live on each wake. `None` keeps `record.setup`'s values.
    fn live_session_config(
        &self,
        _id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<LiveSessionConfig>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>>;
    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>>;
    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>>;

    fn new_ask_id(&self) -> Result<AskId, StoreError>;
    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>>;
    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        kind: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>>;
}

/// Kind of deterministic fast-link rule cached for intake routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastLinkRuleKind {
    Subject,
    Template,
}

/// Active target resolved for a stored [`FastLinkRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FastLinkTarget {
    Workstreams(Vec<WorkstreamId>),
    Proposal(WorkstreamProposalId),
    Discard,
}

/// Target specified when upserting a fast-link rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FastLinkRuleTargetInput {
    Workstreams(Vec<WorkstreamId>),
    Proposal(WorkstreamProposalId),
    NewProposal { temp_key: String },
    Discard,
}

/// One active fast-link rule loaded from the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastLinkRule {
    pub rule_key: String,
    pub rule_kind: FastLinkRuleKind,
    pub bridge: BridgeId,
    pub event_kind: String,
    pub subject: String,
    pub meta_key: String,
    pub token_len: u32,
    pub template: String,
    pub target: FastLinkTarget,
}

/// One fast-link rule to upsert into the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertFastLinkRule {
    pub rule_key: String,
    pub rule_kind: FastLinkRuleKind,
    pub bridge: BridgeId,
    pub event_kind: String,
    pub subject: String,
    pub meta_key: String,
    pub token_len: u32,
    pub template: String,
    pub target: FastLinkRuleTargetInput,
    pub hits_delta: u64,
}

/// One batch of deterministic fast-link decisions written without invoking the Categorizer model.
#[derive(Debug, Clone, PartialEq)]
pub struct FastLinkWrite {
    pub at: Timestamp,
    pub through: Option<i64>,
    pub decisions: Vec<CategorizedEvent>,
    pub rules: Vec<UpsertFastLinkRule>,
}

/// A stored event, with what the intake needs to know of it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub bridge: BridgeId,
    pub event: Event,
    pub revision: u32,
    pub workstream: Option<EventWorkstream>,
    pub workstreams: Vec<WorkstreamId>,
    pub answered: bool,
    pub history: bool,
    pub sent_by_armageddon: bool,
    pub already_categorized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventWorkstream {
    pub id: WorkstreamId,
    pub title: String,
}

/// One Categorizer burst persisted with the intake cursor in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct CategorizeWrite {
    pub at: Timestamp,
    pub through: i64,
    pub events: Vec<i64>,
    pub decisions: Vec<CategorizedEvent>,
    pub fast_link_rules: Vec<UpsertFastLinkRule>,
    pub cost_usd: Option<f64>,
    pub model: Option<String>,
    pub version: Option<String>,
}

pub const MAX_EVENTS_AFTER: usize = 500;

pub struct Current {
    pub seq: i64,
    pub answered: bool,
    pub history: bool,
    pub sent_by_armageddon: bool,
}

/// The daemon's stored events and workstream context, for the Categorizer intake.
pub trait IntakeStore: Send + Sync {
    fn begin_intake(&self) -> BoxFuture<'_, Result<i64, StoreError>>;
    fn events_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(i64, StoredEvent)>, StoreError>>;
    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>>;
    fn active_workstreams(&self) -> BoxFuture<'_, Result<Vec<ActiveWorkstream>, StoreError>>;
    fn pending_proposals(&self) -> BoxFuture<'_, Result<Vec<PendingProposal>, StoreError>>;
    fn categorizer_notes(&self) -> BoxFuture<'_, Result<String, StoreError>> {
        Box::pin(async { Ok(String::new()) })
    }
    /// Active deterministic fast-link rules that may settle events before calling the model.
    fn active_fast_link_rules(
        &self,
        _at: Timestamp,
    ) -> BoxFuture<'_, Result<Vec<FastLinkRule>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Persists deterministic fast-link decisions and rule updates atomically.
    fn apply_fast_links(&self, _write: FastLinkWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    /// Persists the Categorizer batch and advances the cursor to `through`.
    fn record_categorize(&self, write: CategorizeWrite) -> BoxFuture<'_, Result<(), StoreError>>;
    /// Notifies the daemon of workstreams that gained newly linked events so it can schedule
    /// coalesced Lead wakes.
    fn notify_linked_workstreams(
        &self,
        _workstreams: Vec<WorkstreamId>,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn on_armageddon_sent(
        &self,
        _bridge: BridgeId,
        _event_id: EventId,
        _subject: Ref,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
}
