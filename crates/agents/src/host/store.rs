//! What the host keeps, through [`HostStore`], which the daemon implements on its store.
//!
//! The host's memory holds only processes, channels and waits (I5): every state the app shows
//! is written here first, and a restart rebuilds the rest from it ([`super::restart`]). Each
//! write is a change the daemon publishes (`agents`, `agent:<id>`).

use super::{AskAdapter, AssistantFinish, AssistantPending, AssistantPreview, Submitted};
use armageddon_proto::local_api::agents::assistant::Ask;
use std::path::PathBuf;

use armageddon_proto::Event;
use armageddon_proto::hello::Account;
use armageddon_proto::ids::{BridgeId, EventId, Ref};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{
    Answer, AskBrief, AskRow, AskState, AskWhat, Question,
};
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
use armageddon_proto::local_api::ids::{AskId, PlaybookId, RuleId, WorkstreamId};
use armageddon_proto::local_api::playbooks::Playbook;
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
use armageddon_proto::time::Timestamp;

use serde::{Deserialize, Serialize};

use crate::mcp::{Proposes, RunRef};
use crate::model::{Role, SessionId};
use crate::prompt::{Guidance, Nonce};
use crate::runtime::BoxFuture;
use armageddon_proto::vocab::RequestKind;

/// A session: `ses_` and a ULID, made by the store. Claude Code's own id for the
/// conversation is [`SessionRecord::claude`].
pub use armageddon_proto::local_api::ids::SessionId as HostSessionId;

/// How a session's turn ends when it went well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ends {
    /// A playbook's run: done once its turn ends.
    Done,
    /// A conversation: it waits for your next message.
    Idle,
}

/// What a session is started with. Every run of it is made from this again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSetup {
    pub role: Role,
    /// Its folder, which the daemon made.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The role's system prompt.
    pub prompt: Option<String>,
    /// Each run's most, in US dollars; `None` when the person set no budget.
    pub budget_usd: Option<f64>,
    /// The workstream, from the daemon's own record: never from the model. `None`: a loose
    /// session, whose proposals are filed loose.
    pub workstream: Option<WorkstreamId>,
    /// The first turn: the playbook's message, or yours.
    pub first: Turn,
    pub ends: Ends,
    /// What its runs may propose ([`crate::mcp::RunRecord::proposes`]).
    pub proposes: Proposes,
    /// A drafter's thread: one drafter per thread ([`HostStore::drafter_of`]).
    pub thread: Option<ThreadKey>,
    /// A playbook's nonce, kept so a later message's data block has the same markers as the
    /// first's, which the instructions name.
    pub nonce: Option<Nonce>,
}

/// A thread: its bridge and its subject.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ThreadKey {
    pub bridge: BridgeId,
    pub subject: Ref,
}

/// A message to send as a run's turn.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    #[serde(with = "stored_text")]
    pub text: String,
    pub kind: TurnKind,
}

/// A turn may itself contain JSON. Escaping a 4 MiB string of backslashes a second time
/// would fill core's 8 MiB before we wrote the rest of the record. Only the stored copy is
/// base64. The runtime and transcript see the original text.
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
    /// Reserved for the panel marker and private queued packet. Never sent directly.
    Panel,
    /// Dedicated automatic review, never an ordinary session turn.
    Review,
    /// A deterministic incident check, never an ordinary session turn.
    Incident,
    /// A dedicated local fix of a failed pipeline, never an ordinary session turn.
    Coder,
    /// The first turn a playbook wrote.
    First,
    /// Your message.
    You,
    /// Retry's line, when the failed run's last turn had ended.
    Retry,
    /// Retry's line, when the failed run was cut mid-turn.
    GoOn,
    /// The restart rule's line, for a run the daemon's restart cut mid-turn.
    Restarted,
    /// The daemon's own line: an answer the session waited for was lost in a restart.
    Lost,
    /// A drafter's thread has new events: our words and a data block, never yours.
    More,
    /// The person's answer to the session's question: our words and their answer.
    Answer,
    /// A `bridge_request`'s answer: our words and a data block.
    Bridge,
    /// The person's press on the session's pin: our words and a data block.
    Pin,
    /// The daemon's own line: what the session waited on was withdrawn as its run failed.
    /// Retry's line, or your message, comes first.
    Withdrawn,
}

/// Every run is sent a turn: Claude Code, started or resumed headless, runs one only for a
/// message on its input (S3's resume sends one). These lines are the daemon's, shown in the
/// transcript as a `resumed` entry, never as your words.
///
/// Retry's line, when the failed run's last turn had ended: the model is asked to try again.
pub const TRY_AGAIN: &str = "Try again.";

/// Retry's line, when the failed run was cut mid-turn (stopped, or its process ended).
pub const GO_ON: &str = "You were stopped partway through. Go on where you left off.";

/// The restart rule's line, for a run the daemon's restart cut mid-turn.
pub const RESTARTED: &str = "Armageddon restarted while you were working, so a call you had \
                             made may not have finished. Go on where you left off.";

/// What a session is told when a `bridge_request` answer it waited for was lost in a
/// restart and couldn't be asked again.
pub const ANSWER_LOST: &str = "The answer to your last bridge request was lost when Armageddon \
                               restarted. Ask again if you still need it.";

/// The answer's turn: the person answered the session's question.
pub const QUESTION_ANSWERED: &str = "The person answered your question.";

/// A `bridge_request`'s answer, as the session's turn.
pub const BRIDGE_ANSWERED: &str = "The answer to your bridge request came.";

/// A `bridge_request` answer too large to keep.
pub const ANSWER_TOO_LARGE: &str = "The answer to your bridge request was too large to keep. \
                                    Ask for less if you still need it.";

/// A second `ask_user` while one waits.
pub const ONE_QUESTION: &str = "You have a question waiting for the person. Ask one at a \
                                time: end your turn, and its answer will come.";

/// A `bridge_request` past [`MAX_BRIDGE_WAITS`].
pub const TOO_MANY_REQUESTS: &str = "Eight bridge requests already wait for answers. End your \
                                     turn, or wait for them, before asking another.";

/// Retry's, or your message's, line after a run failed with a question waiting.
pub const QUESTION_WITHDRAWN: &str = "Your question to the person was withdrawn when the run \
                                      failed, unanswered. Ask it again if you still need the \
                                      answer.";

/// …and with `bridge_request` answers waited for.
pub const ANSWERS_WITHDRAWN: &str = "The answers to your bridge requests won't come: the run \
                                     failed while they were waited for. Ask again if you \
                                     still need them.";

/// The most `bridge_request`s a session waits on at once.
pub const MAX_BRIDGE_WAITS: usize = 8;

/// Space for a fallback line, its request block and the two newlines before it.
/// A bridge id is at most 40 bytes and a request kind 128, both ASCII.
pub(super) const NOTICE_BYTES: usize = 1024;

/// The most of one `bridge_request` answer kept in a held turn, as JSON, in bytes.
pub const MAX_HELD_ANSWER_BYTES: usize = 512 * 1024;

/// Core's host JSON limit. The daemon checks the two agree at compile time.
pub const MAX_HOST_BYTES: usize = 8 * 1024 * 1024;

/// A bridge answer given at rest, as JSON: SPEC's most for a request's result (§18). Past it,
/// [`ANSWER_TOO_LARGE`].
pub const MAX_BRIDGE_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// The turn that carries one, escaped and framed: past it, [`ANSWER_TOO_LARGE`] too. Well
/// within the record's bound in the daemon's store (core's 8 MiB).
pub const MAX_BRIDGE_TURN_BYTES: usize = MAX_BRIDGE_ANSWER_BYTES + 64 * 1024;

/// The most a session's held turn ([`SessionRecord::queued_turn`]) grows to, in bytes: well
/// under the store's bound on the host's record.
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

    /// `next` after this one, in one turn: a turn waiting is never replaced. It keeps this
    /// one's kind.
    pub fn join(self, next: Turn) -> Turn {
        Turn {
            text: format!("{}\n\n{}", self.text, next.text),
            kind: self.kind,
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
}

/// The question a session waits on: a copy of what its ask's row holds, written with the
/// state that names it and cleared in the write that ends it. A record names one only while
/// NeedsYou (the store's write path makes sure: [`SessionRecord::sealed`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingQuestion {
    pub id: AskId,
    /// Its ask's key: the same `ask_user` call again is this question.
    pub key: String,
    pub question: Question,
    pub asked_at: Timestamp,
}

impl WaitingQuestion {
    /// Check the whole question the ask kept, even if the session brief shows less or
    /// currently names a permission. The caller checks the id, session and waiting state.
    pub fn matches(&self, key: &str, what: &AskWhat, asked_at: Timestamp) -> bool {
        self.key == key
            && self.asked_at == asked_at
            && matches!(what, AskWhat::Question(q) if q == &self.question)
    }

    /// What a NeedsYou state names of it.
    pub fn brief(&self) -> AskBrief {
        AskBrief {
            id: self.id.clone(),
            what: AskWhat::Question(self.question.clone()),
        }
    }
}

/// A `bridge_request` the session asked and waits on while Idle: the daemon delivers its
/// answer as the session's next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeWait {
    /// Allocated before sending. A later call may reuse the key after resolution.
    pub request: armageddon_proto::RequestId,
    pub key: String,
    pub bridge: BridgeId,
    pub kind: RequestKind,
}

/// A session as the store keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: HostSessionId,
    /// Claude Code's id for the conversation: every run of the session resumes it.
    pub claude: SessionId,
    pub setup: SessionSetup,
    /// The model, as the run reported it; until then the one asked for.
    pub model: String,
    pub state: SessionState,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    /// How long its finished runs ran.
    pub ran_ms: u64,
    /// When the run under way started.
    pub running_since: Option<Timestamp>,
    /// What it cost, in micro-dollars, as its last run reported (the session's total).
    pub cost_micros: Option<u64>,
    /// Whether Claude Code's session exists: the next run resumes it, else starts it.
    pub claude_started: bool,
    /// The last run ended inside a turn: Retry asks it to go on.
    pub cut_mid_turn: bool,
    /// The run was resumed after a restart; a second restart inside it fails it.
    pub resumed_after_restart: bool,
    /// While Queued: the turn its run will send (written with the state, so a restart keeps
    /// it), kept until a run sends it. A run is never started without one.
    pub queued_turn: Option<Turn>,
    /// The `bridge_request`s it waits on, at most [`MAX_BRIDGE_WAITS`]: each answer runs it
    /// again, or joins its next turn.
    pub bridge_waits: Vec<BridgeWait>,
    /// The question it waits on: only while NeedsYou.
    pub question: Option<WaitingQuestion>,
    /// The tool rows still open, written with the state at each call and result: a restart
    /// closes them as cut.
    pub open_tools: Vec<OpenTool>,
    /// A drafter's: the last event seq it was given. An event at or below it is never
    /// given again, whatever a re-triage after a restart says.
    pub given_through: Option<i64>,
    /// The last press on its pins it was given, by the store's seq: a press at or below it is
    /// never given again, however often a restart tells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressed_through: Option<i64>,
    /// Enabled `guide` rules given to a drafter's first turn, not yet counted in `applied`:
    /// taken and counted atomically when the session's first run launches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_guides: Vec<RuleId>,
}

impl SessionRecord {
    pub fn is_panel(&self) -> bool {
        self.setup.first.kind == TurnKind::Panel
    }

    /// The private marker only: the Coder store alone writes it, with its job.
    pub fn is_coder(&self) -> bool {
        self.setup.first.kind == TurnKind::Coder
    }

    /// The private marker only. The writer determines ownership separately.
    pub fn is_incident(&self) -> bool {
        self.setup.first.kind == TurnKind::Incident
    }

    /// Compare the decoded host record with the durable incident binding
    /// for this id from the same transaction, including on ended sessions.
    pub fn check_incident_marker(&self, bound: bool) -> Result<(), StoreError> {
        if self.is_incident() != bound
            || self
                .queued_turn
                .as_ref()
                .is_some_and(|t| t.kind == TurnKind::Incident)
        {
            return Err(StoreError::Conflict("Inconsistent incident session".into()));
        }
        Ok(())
    }

    /// The record as the store takes it: a record off NeedsYou names no question, since that
    /// move withdraws it.
    pub fn sealed(mut self) -> Self {
        if !matches!(self.state, SessionState::NeedsYou { .. }) {
            self.question = None;
        }
        self
    }

    /// Keep a fallback line for every wait, even when the next events or answer would
    /// otherwise fill the held turn exactly.
    pub fn holds(&self, turn: &Turn) -> bool {
        self.room_to_hold(turn.text.len())
    }

    pub(super) fn room_to_hold(&self, bytes: usize) -> bool {
        let held = self.queued_turn.as_ref().map_or(0, |t| t.text.len() + 2);
        held + bytes + self.bridge_waits.len() * NOTICE_BYTES <= MAX_QUEUED_TURN_BYTES
    }
}

/// A tool call under way: its transcript row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTool {
    pub n: u64,
    pub call: ToolCall,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("the agents' store: {0}")]
    Failed(String),
    /// The write would make a second current drafter for a thread: `current` is the one.
    #[error("the thread already has a drafter")]
    DrafterBusy { current: HostSessionId },
    /// The ask no longer waits: `state` says how it ended, and when.
    #[error("the ask no longer waits")]
    AskEnded { state: AskState },
    /// The call doesn't fit where the session or the ask is.
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("no such {0}")]
    NotFound(&'static str),
}

/// The role as the local API names it.
pub fn agent_role(r: Role) -> AgentRole {
    match r {
        Role::Triage => AgentRole::Triage,
        Role::Summarize => AgentRole::Summarize,
        Role::Drafter => AgentRole::Drafter,
        Role::Assistant => AgentRole::Assistant,
        Role::Investigator => AgentRole::Investigator,
        Role::Reviewer => AgentRole::Reviewer,
        Role::Coder => AgentRole::Coder,
    }
}

/// The host's key for an ask within its session, in bytes.
pub const MAX_ASK_KEY_BYTES: usize = 256;
/// A rule, as the host's JSON, in bytes.
pub const MAX_RULE_BYTES: usize = 64 * 1024;

/// An ask as the host makes it: core's `NewAsk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAsk {
    pub id: AskId,
    pub session: HostSessionId,
    /// The host's key for it (a prompt's request id): the same key again answers the first
    /// ask, unchanged.
    pub key: String,
    /// Shown whole: what proto's fit would cut is refused.
    pub what: AskWhat,
    /// The rule "Always allow in this workstream" would make, as JSON: set exactly when `what`
    /// offers it, and only for a session in a workstream.
    pub rule: Option<String>,
    pub asked_at: Timestamp,
    /// One of the person's rules allowed it at once: kept answered, never waiting.
    pub by_rule: bool,
}

/// The asks that came into the Inbox and those that left it, in their final state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskChanges {
    pub asked: Vec<AskRow>,
    pub removed: Vec<AskRow>,
}

impl AskChanges {
    pub fn is_empty(&self) -> bool {
        self.asked.is_empty() && self.removed.is_empty()
    }

    pub fn extend(&mut self, other: AskChanges) {
        self.asked.extend(other.asked);
        self.removed.extend(other.removed);
    }
}

/// What a call on an ask did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskSaved {
    /// The ask as it is now.
    pub ask: AskRow,
    /// Every ask that came or left: this one, and those withdrawn as its session moved.
    pub changes: AskChanges,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Its turn ended well: idle or done, or needing you for a question.
    Rested,
    Failed,
    Stopped,
    /// Opened live: the person drives it now.
    Parked,
    /// The daemon stopped under it.
    Interrupted,
}

/// What the daemon's start found under way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// The runs ended, interrupted.
    pub runs: usize,
    /// Their permission requests, withdrawn. Questions wait on.
    pub asks: AskChanges,
}

/// The daemon's store, for the host. Each call is one write or one read; none waits on
/// anything but the store.
pub trait HostStore: Send + Sync {
    fn submit_assistant(
        &self,
        _request: Ask,
        _adapter: AskAdapter,
        _at: Timestamp,
    ) -> BoxFuture<'_, Result<Submitted, StoreError>> {
        Box::pin(async { Err(StoreError::Failed("Ask is unavailable".into())) })
    }

    fn finish_assistant(&self, _finish: AssistantFinish) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Err(StoreError::Failed("Ask is unavailable".into())) })
    }

    fn preview_assistant(
        &self,
        _preview: AssistantPreview,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async { Err(StoreError::Failed("Ask is unavailable".into())) })
    }

    /// The durable panel identity, including at rest.
    fn assistant(&self) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn pending_assistant(&self) -> BoxFuture<'_, Result<Option<AssistantPending>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    /// A new session's id (`ses_` and a ULID): the daemon makes its ids.
    fn new_id(&self) -> Result<HostSessionId, StoreError>;
    /// Verify [SessionRecord::check_incident_marker] against ownership in
    /// the same read. A missing marker must never turn a job into a chat.
    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>>;
    /// Writes an ordinary record. A generic save must never create or
    /// replace an incident binding. Check the marker on permission writes
    /// against the exact open incident run in that transaction.
    /// A new session's first write makes it. A NeedsYou state names
    /// a waiting ask of its own session; moving off NeedsYou withdraws every waiting ask of
    /// it, at `at`. Answers the asks it withdrew.
    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>>;
    /// As [`Self::save`], and in the same write increments `applied` once for each distinct
    /// `guide` rule in `guides` given to this newly launched draft run.
    fn save_with_guides(
        &self,
        record: SessionRecord,
        guides: Vec<RuleId>,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>>;
    /// Adds an entry to the session's transcript; answers its `n`.
    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>>;
    /// Replaces entry `n` (a tool row getting its outcome).
    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>>;
    /// Open sessions for generic restart. Reject any remaining incident
    /// binding or marker after dedicated recovery.
    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>>;
    /// The thread's current drafter:
    /// - a session with this thread that hasn't ended (Done, Failed and Stopped have);
    /// - or a Done one whose proposal still waits in the Inbox: the agents screen shows it
    ///   Done with its card pending, and a new message revises that card.
    ///
    /// A save that would make a second one is refused, [`StoreError::DrafterBusy`].
    fn drafter_of(
        &self,
        thread: ThreadKey,
    ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>>;

    // ---- runs: each process that ran a session, by its [`RunRef`] ----

    /// A run of `session` starts; answers its `n`. `Conflict` while another runs.
    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>>;
    /// The run under way ends, at `at`, and its waiting permission requests are withdrawn:
    /// its process is gone. A question waits on. `next`, the session's next record, is
    /// written in the same write, after them; without it, ending the run is `Conflict` when
    /// it withdraws the ask the session needs you for.
    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>>;
    /// After dedicated recovery, fail before writing if any incident is
    /// outstanding. Every ordinary run under way ends, interrupted, and its waiting
    /// permission requests are withdrawn. The one call that may leave a session needing you
    /// for an ended ask: the restart rule moves it next.
    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>>;

    // ---- asks (I6): each ends once, and the first end recorded wins ----

    /// A new ask's id: `ask_` and a ULID.
    fn new_ask_id(&self) -> Result<AskId, StoreError>;
    /// The session asks `a` in its open run, and moves to `next` in the same write. A waiting
    /// ask needs a session that needs you: `next`, or the session already. One by a rule is
    /// kept answered. The same key again answers the first ask and writes nothing.
    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    /// The person answers `id` at `at`, and its session moves to `next` in the same write.
    /// "Always allow" makes its rule in it too. [`StoreError::AskEnded`] once it no longer
    /// waits.
    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    /// Claude Code withdrew `id`. Changes nothing once it no longer waits. The ask its
    /// session needs you for ends only with the session's `next` record.
    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    /// The driver's bound passed with no answer: as a withdrawal, for a permission request
    /// only. Changes nothing once it no longer waits: the row says how it ended.
    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>>;
    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>>;
    /// The rules the person made for `role`'s sessions in `workstream`, oldest first, as
    /// the host's JSON.
    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>>;
}

/// A stored event, with what the intake needs to know of it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub bridge: BridgeId,
    pub event: Event,
    /// The event's revision in the store (1-based).
    pub revision: u32,
    /// The workstream it was matched to.
    pub workstream: Option<EventWorkstream>,
    /// You replied in its subject after it (SPEC §10.1).
    pub answered: bool,
    /// It occurred before its scope was first declared (or, with no scope, before its
    /// bridge was added): never triaged.
    pub history: bool,
    /// Echo of an action Armageddon itself sent: skipped to prevent feedback loops.
    pub sent_by_armageddon: bool,
}

/// Whether a playbook is permitted to start another Stage-2 run right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetVerdict {
    Allowed,
    Blocked { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventWorkstream {
    pub id: WorkstreamId,
    pub title: String,
}

/// One per-event triage decision persisted alongside a [`TriageWrite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDecision {
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub event_revision: u32,
    pub outcome: TriageOutcome,
    pub playbook: Option<String>,
    pub workstream: WorkstreamDecision,
    pub needs_you: bool,
    pub reason: String,
    pub runs: Vec<HostSessionId>,
}

/// One burst's triage, kept with the cursor in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct TriageWrite {
    pub at: Timestamp,
    /// The last seq the intake read for it. The cursor moves here even when the rules
    /// settled every event: a batch they drop whole is never read again.
    pub through: i64,
    /// The seqs triaged (in the burst); may be empty.
    pub events: Vec<i64>,
    /// The [`crate::triage::TriageRecord`] as JSON, which the store keeps and never reads.
    pub record: String,
    /// Structured per-event decisions (both skipped and triaged) for the audit log.
    pub decisions: Vec<RecordedDecision>,
}

/// The most events [`IntakeStore::events_after`] answers.
pub const MAX_EVENTS_AFTER: usize = 500;

/// Facts that can change between collection and triage.
pub struct Current {
    pub seq: i64,
    pub answered: bool,
    pub history: bool,
    pub sent_by_armageddon: bool,
}

/// Enabled `guide` rules and non-removed memories for a new draft run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrafterGuidance {
    /// Matching enabled `guide` rules' ids, counted once when the draft run launches.
    pub guide_ids: Vec<RuleId>,
    /// The person's rules and memories for the prompt's guidance block.
    pub guidance: Guidance,
}

/// The daemon's stored events, for the intake. It mirrors core's store.
pub trait IntakeStore: Send + Sync {
    /// The cursor. With none yet, it is set to the newest event's seq (0 with none), so the
    /// first start triages nothing from before it; afterwards it is answered unchanged.
    fn begin_intake(&self) -> BoxFuture<'_, Result<i64, StoreError>>;
    /// The events after `cursor`, by seq: at most `limit` (≤ [`MAX_EVENTS_AFTER`]) and
    /// 8 MiB, and at least one when there is one. A seq is a revision's: each new revision of
    /// an event (an edit, a deletion) takes a new seq, higher than every seq before it, and an
    /// event is read with its latest content, at its latest seq.
    fn events_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(i64, StoredEvent)>, StoreError>>;
    /// Recheck the pending revisions in one writer job just before
    /// inference. A superseded revision is absent. A later reply can
    /// change the answered flag even if the event itself did not change.
    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>>;
    /// Keeps the triage and moves the cursor to `through`, in one transaction. Refused:
    /// `through` at or below the cursor, an event above `through` or at or below the
    /// cursor, or no cursor.
    fn record_triage(&self, write: TriageWrite) -> BoxFuture<'_, Result<(), StoreError>>;
    /// The thread as stored, any order.
    fn thread(
        &self,
        bridge: BridgeId,
        subject: Ref,
    ) -> BoxFuture<'_, Result<Vec<Event>, StoreError>>;
    /// The person's account on each bridge.
    fn me(&self) -> BoxFuture<'_, Result<Vec<(BridgeId, Account)>, StoreError>>;
    /// Enabled `guide` rules (matching `bridge` and `message.reply`) and non-removed memories
    /// for a new draft run.
    fn drafter_guidance(
        &self,
        bridge: BridgeId,
    ) -> BoxFuture<'_, Result<DrafterGuidance, StoreError>>;

    /// Enabled plain-English playbooks for Stage-1 triage and Stage-2 runs.
    fn enabled_playbooks(&self) -> BoxFuture<'_, Result<Vec<Playbook>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Open workstreams, in-flight runs, and pending proposals related to an event (§6).
    fn open_work(
        &self,
        _bridge: BridgeId,
        _subject: Ref,
        _refs: Vec<Ref>,
    ) -> BoxFuture<'_, Result<crate::triage::OpenWork, StoreError>> {
        Box::pin(async { Ok(crate::triage::OpenWork::default()) })
    }

    /// Applies Stage-1's cheap workstream operation and returns the resulting audit decision.
    fn apply_workstream_op(
        &self,
        _bridge: BridgeId,
        _event_id: EventId,
        _subject: Ref,
        _refs: Vec<Ref>,
        _op: crate::triage::WorkstreamOp,
    ) -> BoxFuture<'_, Result<WorkstreamDecision, StoreError>> {
        Box::pin(async { Ok(WorkstreamDecision::None) })
    }

    /// Checks per-playbook rate and open-per-subject limits before starting a Stage-2 run.
    fn check_playbook_budget(
        &self,
        _playbook_id: PlaybookId,
        _subject_key: String,
        _now: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetVerdict, StoreError>> {
        Box::pin(async { Ok(BudgetVerdict::Allowed) })
    }

    /// Records that a Stage-2 playbook run was started for budget accounting.
    fn record_playbook_run(
        &self,
        _session_id: HostSessionId,
        _playbook_id: PlaybookId,
        _subject_key: String,
        _now: Timestamp,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }

    /// Notifies the store when an Armageddon-sent action echo arrives so it can update or
    /// close its workstream without starting a new run.
    fn on_armageddon_sent(
        &self,
        _bridge: BridgeId,
        _event_id: EventId,
        _subject: Ref,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
}
