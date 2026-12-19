//! What the daemon implements for the MCP server: its own record of a run, and one method
//! per tool.
//!
//! # The contract
//!
//! - **The run's record is the daemon's.** [`ToolHost::run`] is read for every list and
//!   every call. The role, the worktree, whether the run is live and what it may propose
//!   come from it, never from `armctl mcp` or the model. A run that has ended serves
//!   nothing.
//! - **What a run may propose is the daemon's too** ([`Proposes`]): a playbook's run
//!   proposes only the action it was started for, and the server refuses any other before
//!   the host hears of it. The model writes the text, never where it goes.
//! - **Every tool is safe to repeat.** A SIGTERM mid-call, then a resume, repeats the call
//!   (S3). Each tool that writes is handed a [`CallKey`]: SHA-256 over the run, the tool and
//!   the canonical form (JCS) of its arguments.
//!   - `propose_action`, `workstream_note`, `pin_set` and `ask_user`: at most one effect per
//!     key, and a repeat MUST answer as the first call did.
//!   - `ask_user` repeated after the person answered MUST return the answer at once
//!     ([`DoneWords::AnswerCame`]), or the model waits for a message that never comes.
//!   - `bridge_request` is a read: one request in flight per key. A repeat while it is
//!     pending answers "sent" with the same request. Once it has been answered, the same
//!     arguments make a new request, since the answer may have changed.
//!   - After a resume the model doesn't always repeat a call byte for byte. A second
//!     proposal from the same session, of the same kind and for the same target, while the
//!     first is pending, is a **revision** of it: one card with the newer payload, never a
//!     second card, since two cards could both be approved. A session, not a run: a resumed
//!     session is a new run, and its proposal still revises the card. (The daemon builds
//!     this with M4's proposals.)
//! - **No tool approves** (I1). `propose_action` makes a proposal that a person approves in
//!   the app; nothing a host returns may say otherwise.
//! - **What others wrote is data** (I4). A host returns [`Data`], which the server only ever
//!   writes inside a data block, and fixed sentences of ours ([`DoneWords`]). No method
//!   returns text the model would read bare.
//! - **A call the server stops** at its time bound, or that the client cancels, is reported
//!   with [`ToolHost::dropped`]. A call that returns was finished.

use std::path::PathBuf;

use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::vocab::StandardActionKind;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WithdrawProposal,
    WorkstreamGet, WorkstreamNote,
};
use crate::model::{McpTool, Role};
use crate::runtime::BoxFuture;

/// The run a connection serves, as the daemon names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunRef(pub String);

/// The daemon's record of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub role: Role,
    /// Still running: an ended run serves nothing.
    pub live: bool,
    /// The coder's and the reviewer's worktree.
    pub worktree: Option<PathBuf>,
    /// What its `propose_action` may propose. Required, so no record leaves it out.
    pub proposes: Proposes,
    /// Its workstream, from the daemon's record: where its proposals are filed, whatever the
    /// model wrote. `None`: a loose run, filed loose.
    pub workstream: Option<WorkstreamId>,
}

/// What a run may propose.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "proposes")]
pub enum Proposes {
    /// Any action its role may propose: a session the person started.
    Any,
    /// Only a `message.reply` on this bridge to this message, not broadcast to the channel:
    /// the drafter's run, which a playbook started for that message. A drafter's run with any
    /// other is refused every proposal.
    Reply { bridge: BridgeId, r#in: EventId },
}

/// What the model is told when a proposal is outside what its run may propose.
pub const ONLY_THIS_REPLY: &str =
    "This run may only propose a reply in the thread it was started for.";

/// What the model is told when its reply's payload holds a key a reply doesn't take.
pub const REPLY_KEYS_ONLY: &str =
    "A reply's payload may hold only in, text, text_format and broadcast (false).";

/// The keys a [`Proposes::Reply`] run's payload may hold: `message.reply`'s (SPEC §15.2).
/// A key a later bridge might honour, and the card never shows, can't ride along.
pub const REPLY_KEYS: [&str; 4] = ["in", "text", "text_format", "broadcast"];

impl Proposes {
    /// Whether `role`'s run may make this proposal: `Ok`, or the words for the model.
    pub fn allows(&self, role: Role, a: &ProposeAction) -> Result<(), &'static str> {
        match self {
            Self::Any if role != Role::Drafter => Ok(()),
            Self::Any => Err(ONLY_THIS_REPLY),
            Self::Reply { bridge, r#in } => {
                let to = a.payload.get("in").and_then(Value::as_str);
                let broadcast = a.payload.get("broadcast");
                let ok = &a.bridge == bridge
                    && a.kind.as_str() == StandardActionKind::MessageReply.as_str()
                    && to == Some(r#in.as_str())
                    && broadcast.is_none_or(|b| b == &Value::Bool(false));
                if !ok {
                    Err(ONLY_THIS_REPLY)
                } else if a.payload.keys().any(|k| !REPLY_KEYS.contains(&k.as_str())) {
                    Err(REPLY_KEYS_ONLY)
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// A call's identity for repeats: SHA-256 over the run, the tool and JCS of its arguments,
/// in hex. `_meta` is not part of it: Claude Code's tool-use id changes on a repeat.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct CallKey(String);

impl CallKey {
    /// `None` when the arguments have no canonical form (a number JCS can't write).
    pub fn of(run: &RunRef, tool: McpTool, arguments: &Value) -> Option<Self> {
        Self::of_named(run, tool.name(), arguments)
    }

    /// Key for any MCP tool by its wire name (core or dynamic).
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
}

impl DoneWords {
    /// The note over its data: the person's answer is theirs to act on, the rest is data.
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
        }
    }
}

/// A writing tool's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub words: DoneWords,
    /// Its ids, and anything else the model may need: shown as data.
    pub data: Data,
}

/// Why a call failed, as the model is told.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolError {
    /// What was asked for doesn't exist (or this run may not see it).
    NotFound(Data),
    /// The arguments are well formed but wrong: a payload that fails its schema, a kind
    /// the bridge doesn't declare.
    Invalid(Data),
    /// Armageddon won't do this for this run.
    Refused(Data),
    /// The daemon couldn't do it now.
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

/// What the daemon implements. See the module's docs for the contract.
pub trait ToolHost: Send + Sync {
    /// The daemon's record of the run; `None` for a run it doesn't know.
    fn run(&self, run: &RunRef) -> BoxFuture<'_, Option<RunRecord>>;

    /// `{events: [{ref, kind, occurred_at, subject, title, author, url, excerpt}], more}`.
    fn events_search(&self, run: &RunRef, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>>;
    /// `{events: [the whole event, without raw], missing: [refs]}`.
    fn events_get(&self, run: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>>;
    /// `{workstream: {id, title, status, subjects, events, notes, pins, proposals}}`.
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

    /// A call that was stopped (its time bound) or cancelled by the client, and so may not
    /// have finished.
    fn dropped(&self, run: &RunRef, tool: McpTool, key: Option<CallKey>);

    /// Dynamic bridge tools synthesized from connected bridges' `Hello` declarations.
    fn dynamic_tools(&self) -> Vec<super::dynamic::DynamicToolSpec> {
        Vec::new()
    }
}
