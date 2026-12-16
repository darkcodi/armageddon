//! What the host keeps, through [`HostStore`], which the daemon implements on its store.
//!
//! The host's memory holds only processes, channels and waits (I5): every state the app shows
//! is written here first, and a restart rebuilds the rest from it ([`super::restart`]). Each
//! write is a change the daemon publishes (`agents`, `agent:<id>`).

use std::path::PathBuf;

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
use armageddon_proto::time::Timestamp;

use crate::model::{Role, SessionId};

use crate::runtime::BoxFuture;
/// A session: `ses_` and a ULID, made by the store. Claude Code's own id for the
/// conversation is [`SessionRecord::claude`].
pub use armageddon_proto::local_api::ids::SessionId as HostSessionId;

/// How a session's turn ends when it went well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    /// A playbook's run: done once its turn ends.
    Done,
    /// A conversation: it waits for your next message.
    Idle,
}

/// What a session is started with. Every run of it is made from this again.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSetup {
    pub role: Role,
    /// Its folder, which the daemon made.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The role's system prompt.
    pub prompt: Option<String>,
    /// Each run's most, in US dollars; `None` when the person set no budget.
    pub budget_usd: Option<f64>,
    /// The workstream, from the daemon's own record: never from the model.
    pub workstream: Option<String>,
    /// The first turn: the playbook's message, or yours.
    pub first: Turn,
    pub ends: Ends,
}

/// A message to send as a run's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub text: String,
    pub kind: TurnKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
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

    pub fn lost() -> Self {
        Self {
            text: ANSWER_LOST.into(),
            kind: TurnKind::Lost,
        }
    }
}

/// A `bridge_request` the session asked and waits on while Idle: the daemon delivers its
/// answer as the session's next turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeWait {
    /// The request's key: asking again with it is never a second request.
    pub key: String,
}

/// A session as the store keeps it.
#[derive(Debug, Clone, PartialEq)]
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
    pub bridge_wait: Option<BridgeWait>,
    /// The tool rows still open, written with the state at each call and result: a restart
    /// closes them as cut.
    pub open_tools: Vec<OpenTool>,
}

/// A tool call under way: its transcript row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTool {
    pub n: u64,
    pub call: ToolCall,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the agents' store: {0}")]
pub struct StoreError(pub String);

/// The daemon's store, for the host. Each call is one write or one read; none waits on
/// anything but the store.
pub trait HostStore: Send + Sync {
    /// A new session's id (`ses_` and a ULID): the daemon makes its ids.
    fn new_id(&self) -> Result<HostSessionId, StoreError>;
    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>>;
    /// Writes the whole record: a new session's first write makes it.
    fn save(&self, record: SessionRecord) -> BoxFuture<'_, Result<(), StoreError>>;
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
    /// Every session that hasn't ended, for the restart.
    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>>;
}
