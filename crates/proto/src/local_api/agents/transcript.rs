//! A session's transcript, in entries: the agent's words, its tool calls, the diffs it read or
//! made, your messages, event batches, compaction markers, created proposals, spawned subagents,
//! and what it asked of you with how you answered.
//!
//! **Data, never instructions (I4).** The agent's words, a tool call's input, a diff's lines
//! and every count came from the session or from the sources it read: agent text, or the
//! sources' own. The app draws each as text, never as markup and never in its own voice.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Problem;
use crate::ids::BridgeId;
use crate::serde_util::is_default;
use crate::time::Timestamp;
use crate::vocab::{ActionKind, RequestKind, StandardRequestKind};

use crate::local_api::bounds::too_long;
use crate::local_api::events::FoundEvent;
use crate::local_api::ids::{Cursor, ProposalId, SessionId};
use crate::local_api::proposals::{ProposalBrief, SubagentCapability, done};
use crate::local_api::workstreams::not_empty;

use super::asks::AskRow;

/// The agent's words in one entry, in characters: the daemon splits longer words into
/// entries, in order.
pub const MAX_WORDS_CHARS: usize = 20_000;
/// Your message to a session, in characters.
pub const MAX_MESSAGE_CHARS: usize = 20_000;
/// A command in a tool row, in characters, "…" included.
pub const MAX_COMMAND_CHARS: usize = 2_000;
/// A path or a pattern in a tool row or a diff, in characters, "…" included.
pub const MAX_TOOL_PATH_CHARS: usize = 500;
/// A note's text or a search's query in a tool row, in characters, "…" included.
pub const MAX_TOOL_TEXT_CHARS: usize = 500;
/// An `other` tool's name, in characters, "…" included.
pub const MAX_TOOL_NAME_CHARS: usize = 200;
/// A diff's hunks, its lines in all, and each line in characters.
pub const MAX_DIFF_HUNKS: usize = 100;
pub const MAX_DIFF_LINES: usize = 1_000;
pub const MAX_DIFF_LINE_CHARS: usize = 500;
/// The entries a session's topic snapshot and `agents.get` carry: the newest.
pub const SESSION_ENTRIES: u32 = 50;

/// One entry, numbered from 1 within its session. A push of an entry whose `n` is held
/// replaces it: words as they stream, or a tool row once its call ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub n: u64,
    /// When it began: the first words, a call's start, an ask's `asked_at`. Kept when the
    /// entry is replaced.
    pub at: Timestamp,
    pub what: EntryWhat,
}

/// `{"entry": "words", "text": "..."}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum EntryWhat {
    /// The agent's words: agent text, at most [`MAX_WORDS_CHARS`] characters.
    Words {
        text: String,
    },
    /// A tool call. `outcome` and `took_ms` come once it ends.
    Tool {
        call: ToolCall,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        took_ms: Option<u64>,
    },
    Diff(Diff),
    /// Your message, as you wrote it.
    You {
        text: String,
    },
    /// A permission request or question once answered, withdrawn or expired.
    Ask {
        ask: Box<AskRow>,
    },
    /// The session ran again from here: `at` is when its run resumed.
    Resumed {
        why: ResumedWhy,
    },
    /// A batch of events delivered to the Lead agent.
    EventBatch {
        events: Vec<FoundEvent>,
    },
    /// The session's context was compacted.
    Compacted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// A proposal created during this session.
    ProposalCreated {
        proposal: Box<ProposalBrief>,
    },
    /// A subagent spawned from this session.
    SubagentSpawned {
        session: SessionId,
        label: String,
    },
}

/// Why a session's run resumed. `{"entry": "resumed", "why": "retry"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumedWhy {
    /// You pressed Retry. The line the daemon sends the agent is never shown as your words.
    Retry,
    /// The daemon restarted under a run cut mid-turn: a call made again after this is a
    /// repeat.
    Restart,
}

/// A tool call, by tool, from its input. `{"tool": "bash", "command": "cargo test -p billing"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum ToolCall {
    Bash {
        command: String,
    },
    Read {
        path: String,
    },
    Grep {
        pattern: String,
    },
    Glob {
        pattern: String,
    },
    Edit {
        path: String,
    },
    Write {
        path: String,
    },
    /// `bridge_request` (legacy/generic): params cut to fit a row.
    Bridge {
        bridge: BridgeId,
        kind: RequestKind,
        params: Value,
        #[serde(default, skip_serializing_if = "is_default")]
        params_cut: bool,
    },
    /// `bridge_read`: explicit read request to a bridge.
    BridgeRead {
        bridge: BridgeId,
        kind: RequestKind,
        params: Value,
        #[serde(default, skip_serializing_if = "is_default")]
        params_cut: bool,
    },
    /// `bridge_propose`: propose an outbound bridge action.
    BridgePropose {
        bridge: BridgeId,
        kind: ActionKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `spawn_subagent`: launch an autonomous subagent (read-only or write-folders).
    SpawnSubagent {
        label: String,
        capability: SubagentCapability,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
    },
    /// `propose_subagent`: suggest launching a subagent for the person to approve.
    ProposeSubagent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_playbook`: suggest creating or updating a playbook.
    ProposePlaybook {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_guideline`: suggest creating or updating a guideline.
    ProposeGuideline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_add_folder`: suggest granting a local write folder to the workstream.
    ProposeAddFolder {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_archive_workstream`: suggest archiving the workstream once its work is complete.
    ProposeArchiveWorkstream {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_unlink_events`: suggest unlinking unrelated events from the workstream.
    ProposeUnlinkEvents {
        #[serde(default, skip_serializing_if = "is_default")]
        count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_promise`: suggest adding a promise to the workstream.
    ProposePromise {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `propose_git_push`: propose pushing a reviewed commit from a granted folder.
    ProposeGitPush {
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// `events_search`.
    EventsSearch {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge: Option<BridgeId>,
    },
    /// `events_get`: how many it asked for.
    EventsGet {
        count: u32,
    },
    WorkstreamGet,
    WorkstreamNote {
        text: String,
    },
    PinSet,
    /// `propose_action`: the proposal it made, once made.
    ProposeAction {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<ProposalId>,
    },
    /// Any other tool: its name and its input, cut as a gist.
    Other {
        name: String,
        input: Value,
        #[serde(default, skip_serializing_if = "is_default")]
        input_cut: bool,
    },
}

/// The glyph a tool row has (DESIGN: `search`, `git-compare`, `file-text`, `terminal`): the
/// app's, from the call, never sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolGlyph {
    Search,
    Compare,
    Read,
    Run,
    Edit,
    Other,
}

impl ToolCall {
    pub fn glyph(&self) -> ToolGlyph {
        match self {
            Self::Bash { .. } | Self::SpawnSubagent { .. } => ToolGlyph::Run,
            Self::Read { .. } | Self::EventsGet { .. } | Self::WorkstreamGet => ToolGlyph::Read,
            Self::Grep { .. } | Self::Glob { .. } | Self::EventsSearch { .. } => ToolGlyph::Search,
            Self::Edit { .. } | Self::Write { .. } => ToolGlyph::Edit,
            Self::Bridge { kind, .. } | Self::BridgeRead { kind, .. } => match kind.standard() {
                Some(StandardRequestKind::Search) => ToolGlyph::Search,
                Some(StandardRequestKind::ChangeDiff) => ToolGlyph::Compare,
                Some(StandardRequestKind::Object | StandardRequestKind::Thread) => ToolGlyph::Read,
                _ => ToolGlyph::Other,
            },
            Self::BridgePropose { .. }
            | Self::ProposeSubagent { .. }
            | Self::ProposePlaybook { .. }
            | Self::ProposeGuideline { .. }
            | Self::ProposeAddFolder { .. }
            | Self::ProposeArchiveWorkstream { .. }
            | Self::ProposeUnlinkEvents { .. }
            | Self::ProposePromise { .. }
            | Self::ProposeGitPush { .. }
            | Self::WorkstreamNote { .. }
            | Self::PinSet
            | Self::ProposeAction { .. }
            | Self::Other { .. } => ToolGlyph::Other,
        }
    }
}

/// How a call ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub status: OutcomeStatus,
    /// What it found, from Armageddon's own tools' answers: "1,204 events", "3 files".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// Bash's exit status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    #[default]
    Ok,
    Error,
    /// Not allowed: by you, by the daemon, or by the subagent's folder fence.
    Denied,
    /// The run ended before the call did: stopped, failed, or the daemon restarted.
    Cut,
}

/// A diff the agent read or made: a path, where it comes from, and hunks with their line
/// numbers. Its lines are the source's or the agent's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    pub path: String,
    pub source: DiffSource,
    pub hunks: Vec<Hunk>,
    /// Some hunks or lines were left out to keep within the bounds.
    #[serde(default, skip_serializing_if = "is_default")]
    pub cut: bool,
}

/// `{"source": "change", "label": "pay/api!121"}` or `{"source": "worktree"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum DiffSource {
    /// A change's diff from a bridge: its label is the source's.
    Change { label: String },
    /// The subagent's own edit in a granted folder, not committed.
    Worktree,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub lines: Vec<DiffLine>,
}

/// A context line has both numbers, a removed line `old` alone, an added line `new` alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<u32>,
    pub text: String,
}

/// `agents.transcript`: entries before `before`, newest first. `not_found` for an unknown
/// session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetTranscript {
    pub session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](crate::local_api::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A page of entries, newest first; `next` gives the ones before.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TranscriptPage {
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `agents.message`: your message to a session, 1 to [`MAX_MESSAGE_CHARS`] characters,
/// answered with its entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessage {
    pub session: SessionId,
    pub text: String,
}

impl SendMessage {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        not_empty(&mut problems, "text", &self.text);
        too_long(&mut problems, "text", &self.text, MAX_MESSAGE_CHARS);
        done(problems)
    }
}
