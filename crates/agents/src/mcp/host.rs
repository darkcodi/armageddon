//! What the daemon implements for the MCP server: its own record of a run, and one method
//! per tool.
//!
//! # The contract
//!
//! - **The run's record is the daemon's.** [`ToolHost::run`] is read for every list and
//!   every call. The agent kind, capability, turn source, whether the run is live, and its
//!   workstream come from it, never from `armctl mcp` or the model.
//! - **Every tool is safe to repeat.** Each writing tool receives a [`CallKey`]: SHA-256 over
//!   the run, the tool and JCS of its arguments.
//! - **No tool approves** (I1). Proposal tools create proposals that the person approves.
//! - **What others wrote is data** (I4).

use std::path::PathBuf;

use armageddon_proto::local_api::ids::WorkstreamId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, FindRelated, FindRelatedEvents,
    MergeWorkstreamProposals, PinSet, ProposeAction, ProposeAddFolder, ProposeArchiveWorkstream,
    ProposeGitPush, ProposeGuideline, ProposePromise, ProposeRenameWorkstream, ProposeRouting,
    ProposeSubagent, ProposeUnlinkEvents, ProposeWorkstreamGroup, ReviewEdit, ReviewGet,
    SpawnSubagent, UpdateWorkstreamProposal, WithdrawProposal, WithdrawQuestion,
    WithdrawWorkstreamProposal, WorkstreamGet, WorkstreamNote,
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

/// What a run may propose.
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
    ActionSending,
    ActionCountdown,
    ProposalOutdated,
    ProposalRevised,
    ProposalWithdrawn,
    Asked,
    AnswerCame,
    QuestionWithdrawn,
    RequestSent,
    SubagentSpawned,
    SubagentProposed,
    FolderProposed,
    GuidelineProposed,
    PromiseProposed,
    GitPushProposed,
    WorkstreamArchiveProposed,
    WorkstreamRenameProposed,
    WorkstreamGroupProposed,
    WorkstreamUnlinkEventsProposed,
    RoutingProposed,
    WorkstreamProposalUpdated,
    WorkstreamProposalsMerged,
    SearchStarted,
    ReviewEdited,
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
            Self::ActionSending => {
                "The person allows this kind of action without review, so it is on its way. \
                 Whether it works isn't known yet. Don't say it was done."
            }
            Self::ActionCountdown => {
                "The person allows this kind of action without review after a countdown, which \
                 has started. They may still stop it. Nothing has been sent yet. Don't say it \
                 was done."
            }
            Self::ProposalOutdated => {
                "Something that this builds on changed during your turn, so the proposal is \
                 already outdated. Nothing has been sent. A later turn reviews it with the \
                 current data; end your turn unless you have other work."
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
            Self::QuestionWithdrawn => "The question no longer waits for the person.",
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
            Self::GuidelineProposed => {
                "Guideline suggestion saved for the person to review. Nothing changed yet."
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
            Self::WorkstreamRenameProposed => {
                "Rename suggestion saved for the person to review. The workstream keeps its name \
                 until they approve it."
            }
            Self::WorkstreamGroupProposed => {
                "Group suggestion saved for the person to review. The workstream stays where it is \
                 until they approve it."
            }
            Self::WorkstreamUnlinkEventsProposed => {
                "Event unlink suggestion saved for the person to review. Nothing was unlinked yet."
            }
            Self::RoutingProposed => {
                "Routing suggestion saved for the person to review. Nothing was routed yet."
            }
            Self::WorkstreamProposalUpdated => {
                "Workstream proposal updated for the person to review. Nothing was created yet."
            }
            Self::WorkstreamProposalsMerged => {
                "Workstream proposals merged for the person to review. Nothing was created yet."
            }
            Self::SearchStarted => {
                "The search has started. Its result will show up as a card in this chat, for the \
                 person to review. Nothing was created or linked. Tell them that, and end your \
                 turn unless you have other work."
            }
            Self::ReviewEdited => {
                "The drafts have changed, and the person sees them. Nothing was created or linked: \
                 that is up to their confirmation."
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
    fn withdraw_question(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: WithdrawQuestion,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "withdraw_question is not supported by this host."
            ))))
        })
    }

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
    fn propose_guideline(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeGuideline,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_guideline is not supported by this host."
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
    fn propose_rename_workstream(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeRenameWorkstream,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_rename_workstream is not supported by this host."
            ))))
        })
    }
    fn propose_workstream_group(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeWorkstreamGroup,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_workstream_group is not supported by this host."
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
    fn propose_routing(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ProposeRouting,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "propose_routing is not supported by this host."
            ))))
        })
    }
    fn update_workstream_proposal(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: UpdateWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "update_workstream_proposal is not supported by this host."
            ))))
        })
    }
    fn withdraw_workstream_proposal(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: WithdrawWorkstreamProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "withdraw_workstream_proposal is not supported by this host."
            ))))
        })
    }
    fn merge_workstream_proposals(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: MergeWorkstreamProposals,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "merge_workstream_proposals is not supported by this host."
            ))))
        })
    }
    fn find_related_events(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: FindRelatedEvents,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "find_related_events is not supported by this host."
            ))))
        })
    }
    fn find_related(&self, _run: &RunRef, _a: FindRelated) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "find_related is not supported by this host."
            ))))
        })
    }
    fn review_get(&self, _run: &RunRef, _a: ReviewGet) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "review_get is not supported by this host."
            ))))
        })
    }
    fn review_edit(
        &self,
        _run: &RunRef,
        _key: CallKey,
        _a: ReviewEdit,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            Err(ToolError::Refused(Data::from(serde_json::json!(
                "review_edit is not supported by this host."
            ))))
        })
    }

    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>);

    /// Dynamic bridge tools synthesized from connected bridges' `Hello` declarations.
    fn dynamic_tools(&self) -> Vec<super::dynamic::DynamicToolSpec> {
        Vec::new()
    }
}
