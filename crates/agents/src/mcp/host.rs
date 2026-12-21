//! What the daemon implements for the MCP server: its own record of a run, and one method
//! per tool.
//!
//! # The contract
//!
//! - **The run's record is the daemon's.** [`ToolHost::run`] is read for every list and
//!   every call. The agent kind, capability, turn source, whether the run is live, and its
//!   workstream come from it, never from `armctl mcp` or the model.
//! - **Deterministic playbook enforcement for `spawn_subagent`.** When `turn_source` is
//!   [`TurnSource::EventDriven`], `spawn_subagent` requires a `playbook_id` naming an enabled
//!   playbook whose [`PlaybookAutonomy`] permits the requested [`SubagentCapability`].
//!   Otherwise the MCP server refuses the call and directs the Lead to call `propose_subagent`.
//! - **Every tool is safe to repeat.** Each writing tool receives a [`CallKey`]: SHA-256 over
//!   the run, the tool and JCS of its arguments.
//! - **No tool approves** (I1). Proposal tools create proposals that the person approves.
//! - **What others wrote is data** (I4).

use std::path::PathBuf;

use armageddon_proto::local_api::ids::{PlaybookId, WorkstreamId};
use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, ProposeAddFolder,
    ProposeArchiveWorkstream, ProposeGitPush, ProposePlaybook, ProposePromise, ProposeSubagent,
    ProposeUnlinkEvents, SpawnSubagent, WithdrawProposal, WorkstreamGet, WorkstreamNote,
};
use crate::model::{AgentKind, McpTool, SubagentCapability};
use crate::runtime::BoxFuture;

/// Whether the active turn originated from an external event / system trigger or from the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSource {
    #[default]
    EventDriven,
    UserDriven,
}

/// Playbook permission snapshot returned by the daemon for deterministic `spawn_subagent` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybookPermission {
    pub enabled: bool,
    pub autonomy: PlaybookAutonomy,
}

impl PlaybookPermission {
    /// Returns whether this playbook permits autonomously spawning a subagent with `capability`.
    pub fn permits(self, capability: SubagentCapability) -> bool {
        if !self.enabled {
            return false;
        }
        match self.autonomy {
            PlaybookAutonomy::ProposeOnly => false,
            PlaybookAutonomy::AutonomousReadSubagents => capability == SubagentCapability::ReadOnly,
            PlaybookAutonomy::AutonomousWriteSubagents => true,
        }
    }
}

/// Refusal message when `spawn_subagent` is called on an `EventDriven` turn without `playbook_id`.
pub const SPAWN_PLAYBOOK_REQUIRED: &str = "On event-driven turns, spawn_subagent requires playbook_id citing an enabled playbook \
     whose autonomy permits the requested capability. Call propose_subagent instead so the \
     person can approve it.";

/// Refusal message when the cited playbook is missing, disabled, or lacks sufficient autonomy.
pub const SPAWN_PLAYBOOK_NOT_PERMITTED: &str = "The cited playbook is disabled, unknown, or its autonomy does not permit spawning this \
     subagent capability automatically. Call propose_subagent instead so the person can approve it.";

/// The run a connection serves, as the daemon names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunRef(pub String);

/// The daemon's record of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub kind: AgentKind,
    pub capability: SubagentCapability,
    /// Whether the active turn was triggered by events/system or directly by the user.
    pub turn_source: TurnSource,
    /// Still running: an ended run serves nothing.
    pub live: bool,
    /// Granted local write folders (for `WriteFolders` subagents).
    pub write_dirs: Vec<PathBuf>,
    /// What its `propose_action` may propose.
    pub proposes: Proposes,
    /// Its workstream, from the daemon's record: where its proposals are filed, whatever the
    /// model wrote.
    pub workstream: Option<WorkstreamId>,
}

/// What a run may propose. In v0.3.0 all proposals go through playbook attribution and origin;
/// legacy `Proposes::Reply` has been removed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "proposes")]
pub enum Proposes {
    #[default]
    Any,
}

impl Proposes {
    pub fn allows(&self, _kind: AgentKind, _a: &ProposeAction) -> Result<(), &'static str> {
        Ok(())
    }
}

/// A call's identity for repeats: SHA-256 over the run, the tool and JCS of its arguments.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct CallKey(String);

impl CallKey {
    pub fn of(run: &RunRef, tool: McpTool, arguments: &Value) -> Option<Self> {
        Self::of_named(run, tool.name(), arguments)
    }

    pub fn of_named(run: &RunRef, tool_name: &str, arguments: &Value) -> Option<Self> {
        let canonical = armageddon_proto::jcs::to_string(arguments).ok()?;
        let mut h = Sha256::new();
        for part in [run.0.as_bytes(), tool_name.as_bytes(), canonical.as_bytes()] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part);
        }
        let digest = h.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            hex.push_str(&format!("{b:02x}"));
        }
        Some(Self(hex))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A value from what other people wrote, or that carries it: only ever shown inside a data
/// block.
#[derive(Debug, Clone, PartialEq)]
pub struct Data(Value);

impl Data {
    pub fn new<T: Serialize + ?Sized>(value: &T) -> Result<Self, serde_json::Error> {
        serde_json::to_value(value).map(Self)
    }

    pub fn value(&self) -> &Value {
        &self.0
    }
}

impl From<Value> for Data {
    fn from(v: Value) -> Self {
        Self(v)
    }
}

/// What a writing tool did, in our words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoneWords {
    NoteAdded,
    Pinned,
    ProposalSaved,
    ProposalRevised,
    ProposalWithdrawn,
    Asked,
    AnswerCame,
    RequestSent,
    SubagentSpawned,
    SubagentProposed,
    FolderProposed,
    PlaybookProposed,
    PromiseProposed,
    GitPushProposed,
    WorkstreamArchiveProposed,
    WorkstreamUnlinkEventsProposed,
}

impl DoneWords {
    pub fn note(self) -> &'static str {
        match self {
            Self::AnswerCame => super::result::PERSON_NOTE,
            _ => super::result::DATA_NOTE,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::NoteAdded => "Note added to the workstream.",
            Self::Pinned => "Pinned.",
            Self::ProposalSaved => {
                "Proposal saved for the person to review. Nothing has been sent: they may \
                 approve, edit or dismiss it in Armageddon. Don't say it was done."
            }
            Self::ProposalRevised => {
                "Your earlier proposal for this was updated with these details, and still \
                 waits for the person. Nothing has been sent. Don't say it was done."
            }
            Self::ProposalWithdrawn => "Proposal withdrawn. Nothing was sent or executed.",
            Self::Asked => {
                "Asked. The answer will come later as a new message in this conversation; \
                 end your turn now."
            }
            Self::AnswerCame => "The person has already answered this question.",
            Self::RequestSent => {
                "Request sent. Its answer will come later as a new message in this \
                 conversation; end your turn unless you have other work."
            }
            Self::SubagentSpawned => {
                "Subagent queued to run. Its report will arrive later as a wake message."
            }
            Self::SubagentProposed => {
                "Subagent suggestion saved for the person to review. It has not started."
            }
            Self::FolderProposed => {
                "Folder access suggestion saved for the person to review. No access was granted."
            }
            Self::PlaybookProposed => {
                "Playbook suggestion saved for the person to review. Nothing changed yet."
            }
            Self::PromiseProposed => {
                "Promise suggestion saved for the person to review. It has not been added yet."
            }
            Self::GitPushProposed => {
                "Git push proposal saved for the person to review. Nothing has been pushed."
            }
            Self::WorkstreamArchiveProposed => {
                "Workstream archive suggestion saved for the person to review. Nothing was \
                 archived yet."
            }
            Self::WorkstreamUnlinkEventsProposed => {
                "Event unlink suggestion saved for the person to review. Nothing was unlinked yet."
            }
        }
    }
}

/// A writing tool's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub words: DoneWords,
    pub data: Data,
}

/// Why a call failed, as the model is told.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolError {
    NotFound(Data),
    Invalid(Data),
    Refused(Data),
    Unavailable,
}

impl ToolError {
    pub fn words(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "Not found.",
            Self::Invalid(_) => "Armageddon can't use these arguments. The problems:",
            Self::Refused(_) => "Armageddon refused this call.",
            Self::Unavailable => "Armageddon couldn't do this just now. Try again later.",
        }
    }

    pub fn data(&self) -> Option<&Data> {
        match self {
            Self::NotFound(d) | Self::Invalid(d) | Self::Refused(d) => Some(d),
            Self::Unavailable => None,
        }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

/// What the daemon implements for the MCP server.
pub trait ToolHost: Send + Sync {
    /// The daemon's record of the run; `None` for a run it doesn't know.
    fn run(&self, run: &RunRef) -> BoxFuture<'_, Option<RunRecord>>;

    /// Looks up a playbook's enabled flag and autonomy level for deterministic `spawn_subagent`
    /// enforcement on event-driven turns.
    fn playbook_permission(
        &self,
        _playbook_id: PlaybookId,
    ) -> BoxFuture<'_, Option<PlaybookPermission>> {
        Box::pin(async { None })
    }

    fn events_search(&self, run: &RunRef, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>>;
    fn events_get(&self, run: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>>;
    fn workstream_get(&self, run: &RunRef, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>>;

    fn workstream_note(
        &self,
        run: &RunRef,
        key: CallKey,
        a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn bridge_request(
        &self,
        run: &RunRef,
        key: CallKey,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn pin_set(&self, run: &RunRef, key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>>;
    fn propose_action(
        &self,
        run: &RunRef,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>>;
    fn withdraw_proposal(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: WithdrawProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "withdraw_proposal is not supported by this host."
            ))))
        })
    }
    fn ask_user(&self, run: &RunRef, key: CallKey, a: AskUser) -> BoxFuture<'_, ToolResult<Done>>;

    fn spawn_subagent(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: SpawnSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "spawn_subagent is not supported by this host."
            ))))
        })
    }
    fn propose_subagent(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeSubagent,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_subagent is not supported by this host."
            ))))
        })
    }
    fn propose_add_folder(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeAddFolder,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_add_folder is not supported by this host."
            ))))
        })
    }
    fn propose_playbook(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposePlaybook,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_playbook is not supported by this host."
            ))))
        })
    }
    fn propose_promise(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposePromise,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_promise is not supported by this host."
            ))))
        })
    }
    fn propose_git_push(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeGitPush,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_git_push is not supported by this host."
            ))))
        })
    }
    fn propose_archive_workstream(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeArchiveWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_archive_workstream is not supported by this host."
            ))))
        })
    }
    fn propose_unlink_events(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeUnlinkEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_unlink_events is not supported by this host."
            ))))
        })
    }

    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>);

    /// Dynamic bridge tools synthesized from connected bridges' `Hello` declarations.
    fn dynamic_tools(&self) -> Vec<super::dynamic::DynamicToolSpec> {
        Vec::new()
    }
}
