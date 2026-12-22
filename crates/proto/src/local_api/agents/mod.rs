//! The agents (plan §3.5, M6): their sessions, what they ask of you, Open live, and Settings →
//! Agents.
//!
//! | Method | Capability | Does |
//! | --- | --- | --- |
//! | `agents.list` | read | finished sessions, a page older than the `agents` snapshot's |
//! | `agents.get` | read | a session's head and its newest entries |
//! | `agents.waiting` | read | one whole ask still waiting on that session |
//! | `agents.transcript` | read | older entries |
//! | `agents.settings_get` | read | Settings → Agents |
//! | `agents.stop` | operate | stops a session: it only lessens what an agent does |
//! | `agents.answer_permission`, `agents.answer_question` | decide | answer an ask |
//! | `agents.message` | decide | your message to a session |
//! | `agents.open_live`, `agents.live_started`, `agents.hand_back` | decide | you drive it ([`live`]) |
//! | `agents.retry` | decide | runs a failed session again |
//! | `agents.compact` | operate | compacts a session's context |
//! | `agents.settings_put` | decide | Settings → Agents |
//!
//! | Topic | Snapshot | Push |
//! | --- | --- | --- |
//! | `agents` | an [`AgentList`]: the current sessions and the newest finished page | [`AgentsChange`]: a session came or changed (the app places it by its state), or was removed |
//! | `agent:<ses_…>` | an [`AgentSession`], as `agents.get` | [`SessionChange`]: its head changed, or an entry came or changed (replace the one with its `n`) |
//!
//! The daemon coalesces a session's streaming words to at most 4 pushes a second.
//!
//! **Data, never instructions (I4).** A session's words, its summary, why it failed in its own
//! words, its tool calls' input, its diffs and its asks are agent text or the sources' text.
//! The app draws them as text, attributed, never as markup and never in its own voice.

pub mod asks;
pub mod live;
pub mod settings;
pub mod transcript;

#[cfg(test)]
pub(crate) mod tests;

use serde::{Deserialize, Serialize};

use crate::time::Timestamp;

use crate::local_api::bounds::{
    MAX_LABEL_CHARS, MAX_PAGE_BYTES, cut_text, gist, keep, keep_counted, shed, shed_counted,
};
use crate::local_api::ids::{Cursor, LiveId, ModelName, SessionId, WorkstreamId};
use crate::local_api::proposals::{AgentKind, PlaybookRef, SubagentCapability};
use crate::local_api::workstreams::WorkstreamTitle;

use asks::{AskBrief, AskRow, AskWhat, Call, Cut, MAX_PATH_CHARS, MAX_SHORT_CHARS};
use transcript::{
    DiffSource, Entry, EntryWhat, MAX_COMMAND_CHARS, MAX_DIFF_HUNKS, MAX_DIFF_LINE_CHARS,
    MAX_DIFF_LINES, MAX_TOOL_NAME_CHARS, MAX_TOOL_PATH_CHARS, MAX_TOOL_TEXT_CHARS, MAX_WORDS_CHARS,
    ToolCall, TranscriptPage,
};

/// The sessions not ended that the `agents` snapshot carries; past it, the oldest are counted
/// in [`AgentList::current_more`].
pub const MAX_CURRENT: usize = 500;
/// A done session's summary, in characters.
pub const MAX_SUMMARY_CHARS: usize = 200;
/// A failed session's own words for why, in characters.
pub const MAX_FAILURE_CHARS: usize = 500;

/// A session: a row of the Agents list, and a session's header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBrief {
    pub id: SessionId,
    pub kind: AgentKind,
    /// For subagents: whether it is read-only or allowed to write granted workstream folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<SubagentCapability>,
    /// For subagents spawned by a Lead session, the parent Lead session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<SessionId>,
    /// The workstream this session belongs to, if any (`None` for the Categorizer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
    /// Display id + title for the workstream, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    /// Playbook that triggered this session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<PlaybookRef>,
    /// Short human-readable label (e.g. a subagent's task title).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The model Claude Code reported, or the one asked for until it does.
    pub model: ModelName,
    pub state: SessionState,
    pub started_at: Timestamp,
    /// When it ended: done, failed or stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// How long its finished runs ran, in milliseconds. While a run goes, add the time since
    /// `running_since`: "12 min".
    pub ran_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_since: Option<Timestamp>,
    /// What it cost, in micro-dollars; `None` when no cost was reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<u64>,
}

/// Where a session is. `{"state": "working", ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// The governor holds it until it may start.
    Queued { why: Held, since: Timestamp },
    /// "Working · running `cargo test -p billing`": the call under way, if any.
    Working {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        doing: Option<Box<ToolCall>>,
    },
    /// "Needs you · wants to run a Splunk search": paused until you answer.
    NeedsYou { ask: Box<AskBrief> },
    /// It waits for your message.
    Idle,
    /// You're driving it in the app's terminal; the agent is paused. `live` is what
    /// `agents.hand_back` names, also after a restart ([`live`](self::live)'s step 5).
    Live { since: Timestamp, live: LiveId },
    /// "Done · drafted the reply to Dana": its summary is agent text.
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// "Failed · the build broke after a rebase · Retry".
    Failed {
        why: Failure,
        /// `agents.retry` is offered.
        #[serde(default, skip_serializing_if = "crate::serde_util::is_default")]
        retry: bool,
    },
    /// Stopped by you.
    Stopped,
}

impl SessionState {
    /// Whether it waits for you (I6): only `needs_you` does.
    pub fn needs_you(&self) -> bool {
        matches!(self, Self::NeedsYou { .. })
    }

    /// Whether it has ended: done, failed or stopped. The rest are the list's current ones.
    pub fn ended(&self) -> bool {
        matches!(
            self,
            Self::Done { .. } | Self::Failed { .. } | Self::Stopped
        )
    }
}

/// Why the governor holds a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    /// Its role, or all roles together, run as many as they may at once.
    AtOnce,
    /// Today's budget can't fit it: it waits for the next local midnight.
    DayBudget,
}

/// Why a session failed. `{"failure": "error", "text": "..."}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "failure", rename_all = "snake_case")]
pub enum Failure {
    /// The session's own words for its error: agent text.
    Error { text: String },
    /// Its run reached its budget.
    Budget { most_micros: u64 },
    /// Claude Code exited without a result.
    Exited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    /// Its tools went away: the MCP connection closed.
    ToolsLost,
    /// The daemon stopped under it.
    Interrupted,
}

/// The `agents` snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentList {
    /// Every session not ended: needing you, then working, then the rest, each newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current: Vec<SessionBrief>,
    /// The oldest current sessions left out past [`MAX_CURRENT`] or the byte budget.
    #[serde(default, skip_serializing_if = "crate::serde_util::is_default")]
    pub current_more: u32,
    /// Ended sessions, the newest ended first: "Earlier today" and older.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<SessionBrief>,
    /// `agents.list`'s `before` for the next page of ended sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `agents.list`: ended sessions before `before`, the newest ended first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListAgents {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](crate::local_api::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPage {
    pub sessions: Vec<SessionBrief>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `agents.get`. `not_found` for an unknown session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAgent {
    pub session: SessionId,
}

/// A session: its head and its newest [`SESSION_ENTRIES`](transcript::SESSION_ENTRIES)
/// entries, newest first; `next` gives older ones (`agents.transcript`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSession {
    pub head: SessionBrief,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `agents.stop`: the session ends, stopped by you. `conflict` while live (hand it back
/// first) and once it has ended. Answers the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopAgent {
    pub session: SessionId,
}

/// `agents.retry`: runs a failed session again, resumed. `conflict` unless it failed with
/// `retry` offered. Answers the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAgent {
    pub session: SessionId,
}

/// `agents.compact`: compact a session's conversation history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactAgent {
    pub session: SessionId,
}

/// A push on `agents`. `{"change": "changed", "session": {...}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum AgentsChange {
    /// A session came or changed: replace the one held, and place it by its state.
    Changed { session: Box<SessionBrief> },
    /// It is gone from the list; its topic stops.
    Removed { id: SessionId },
}

/// A push on `agent:<ses_…>`. `{"change": "entry", "entry": {...}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum SessionChange {
    /// Its state, cost, time or model changed.
    Head { session: Box<SessionBrief> },
    /// An entry came, or the one with its `n` changed.
    Entry { entry: Box<Entry> },
}

impl AskBrief {
    /// The brief of `ask`: its id, and its texts cut to [`MAX_SHORT_CHARS`].
    pub fn of(ask: &AskRow) -> Self {
        let mut brief = Self {
            id: ask.id.clone(),
            what: ask.what.clone(),
        };
        brief.fit();
        brief
    }
}

// ---------------------------------------------------------------------------------------------
// Bounds: each type that carries an agent's or a source's text cuts it, as a last guard; the
// daemon makes them within their bounds.

fn cut_str(text: &mut String, most: usize) {
    cut_text(text, most);
}

fn cut_opt_cut(cut: &mut Option<Cut>, most: usize) {
    if let Some(cut) = cut {
        cut.fit(most);
    }
}

impl Call {
    /// An ask's call, as a last guard: what would run is never cut, as it is never over its
    /// bound; what explains it is.
    fn fit(&mut self) {
        match self {
            Self::Bash {
                blocked_path,
                reason,
                ..
            } => {
                cut_opt_cut(blocked_path, MAX_PATH_CHARS);
                cut_opt_cut(reason, MAX_SHORT_CHARS);
            }
            Self::Bridge { why, .. } => why.fit(asks::MAX_WHY_CHARS),
            Self::File { .. } | Self::Other { .. } => {}
        }
    }

    /// For a brief: every text within [`MAX_SHORT_CHARS`].
    fn brief(&mut self) {
        self.fit();
        match self {
            Self::Bash {
                command,
                blocked_path,
                reason,
            } => {
                cut_str(command, MAX_SHORT_CHARS);
                cut_opt_cut(blocked_path, MAX_SHORT_CHARS);
                cut_opt_cut(reason, MAX_SHORT_CHARS);
            }
            Self::File { path, .. } => cut_str(path, MAX_SHORT_CHARS),
            Self::Bridge { params, why, .. } => {
                cut_str(params, MAX_SHORT_CHARS);
                why.fit(MAX_SHORT_CHARS);
            }
            Self::Other { input } => cut_str(input, MAX_SHORT_CHARS),
        }
    }
}

impl AskWhat {
    fn fit(&mut self) {
        match self {
            Self::Permission(p) => {
                p.tool.fit(MAX_SHORT_CHARS);
                cut_opt_cut(&mut p.display_name, MAX_SHORT_CHARS);
                p.call.fit();
            }
            Self::Question(q) => {
                cut_str(&mut q.question, asks::MAX_QUESTION_CHARS);
                q.choices.truncate(asks::MAX_CHOICES);
                for choice in &mut q.choices {
                    cut_str(&mut choice.title, asks::MAX_CHOICE_TITLE_CHARS);
                    if let Some(detail) = &mut choice.detail {
                        cut_str(detail, asks::MAX_CHOICE_DETAIL_CHARS);
                    }
                }
            }
        }
    }
}

impl AskBrief {
    pub fn fit(&mut self) {
        self.what.fit();
        match &mut self.what {
            AskWhat::Permission(p) => {
                p.call.brief();
                p.always_allow = None;
            }
            AskWhat::Question(q) => {
                cut_str(&mut q.question, MAX_SHORT_CHARS);
                q.choices.clear();
            }
        }
    }
}

impl AskRow {
    pub fn fit(&mut self) {
        if let Some(workstream) = &mut self.workstream {
            cut_str(&mut workstream.title, MAX_LABEL_CHARS);
        }
        self.what.fit();
        if let asks::AskState::Answered { answer, .. } = &mut self.state {
            match answer {
                asks::Answer::Permission(asks::PermissionChoice::DenyAndExplain { words }) => {
                    cut_str(words, asks::MAX_EXPLANATION_CHARS);
                }
                asks::Answer::Question(asks::QuestionAnswer::Words { text }) => {
                    cut_str(text, asks::MAX_ANSWER_CHARS);
                }
                _ => {}
            }
        }
    }
}

impl ToolCall {
    pub fn fit(&mut self) {
        match self {
            Self::Bash { command } => cut_str(command, MAX_COMMAND_CHARS),
            Self::Read { path } | Self::Edit { path } | Self::Write { path } => {
                cut_str(path, MAX_TOOL_PATH_CHARS);
            }
            Self::Grep { pattern } | Self::Glob { pattern } => {
                cut_str(pattern, MAX_TOOL_PATH_CHARS);
            }
            Self::Bridge {
                params, params_cut, ..
            }
            | Self::BridgeRead {
                params, params_cut, ..
            } => {
                let (cut, was_cut) = gist(params);
                *params = cut;
                *params_cut |= was_cut;
            }
            Self::EventsSearch { query, .. } => cut_str(query, MAX_TOOL_TEXT_CHARS),
            Self::WorkstreamNote { text } => cut_str(text, MAX_TOOL_TEXT_CHARS),
            Self::SpawnSubagent { label, .. } => cut_str(label, MAX_LABEL_CHARS),
            Self::ProposeAddFolder { path, .. } => cut_str(path, MAX_TOOL_PATH_CHARS),
            Self::ProposeGitPush { branch, .. } => cut_str(branch, MAX_TOOL_TEXT_CHARS),
            Self::Other {
                name,
                input,
                input_cut,
            } => {
                cut_str(name, MAX_TOOL_NAME_CHARS);
                let (cut, was_cut) = gist(input);
                *input = cut;
                *input_cut |= was_cut;
            }
            Self::EventsGet { .. }
            | Self::WorkstreamGet
            | Self::PinSet
            | Self::ProposeAction { .. }
            | Self::BridgePropose { .. }
            | Self::ProposeSubagent { .. }
            | Self::ProposePlaybook { .. }
            | Self::ProposeGuideline { .. }
            | Self::ProposeArchiveWorkstream { .. }
            | Self::ProposeUnlinkEvents { .. }
            | Self::ProposePromise { .. } => {}
        }
    }
}

impl Entry {
    pub fn fit(&mut self) {
        match &mut self.what {
            EntryWhat::Words { text } => cut_str(text, MAX_WORDS_CHARS),
            EntryWhat::You { text } => cut_str(text, transcript::MAX_MESSAGE_CHARS),
            EntryWhat::Tool { call, .. } => call.fit(),
            EntryWhat::Ask { ask } => ask.fit(),
            EntryWhat::Resumed { .. } => {}
            EntryWhat::EventBatch { events } => {
                for event in events {
                    event.event.raw = None;
                }
            }
            EntryWhat::Compacted { summary } => {
                if let Some(summary) = summary {
                    cut_str(summary, MAX_SUMMARY_CHARS);
                }
            }
            EntryWhat::ProposalCreated { proposal } => proposal.fit(),
            EntryWhat::SubagentSpawned { label, .. } => cut_str(label, MAX_LABEL_CHARS),
            EntryWhat::Diff(diff) => {
                cut_str(&mut diff.path, MAX_TOOL_PATH_CHARS);
                if let DiffSource::Change { label } = &mut diff.source {
                    cut_str(label, MAX_LABEL_CHARS);
                }
                diff.cut |= keep(&mut diff.hunks, MAX_DIFF_HUNKS) > 0;
                let mut lines = MAX_DIFF_LINES;
                for hunk in &mut diff.hunks {
                    diff.cut |= keep(&mut hunk.lines, lines) > 0;
                    lines -= hunk.lines.len();
                    for line in &mut hunk.lines {
                        diff.cut |= cut_text(&mut line.text, MAX_DIFF_LINE_CHARS);
                    }
                }
                let before = diff.hunks.len();
                diff.hunks.retain(|h| !h.lines.is_empty());
                diff.cut |= diff.hunks.len() < before;
            }
        }
    }
}

impl SessionBrief {
    pub fn fit(&mut self) {
        if let Some(workstream) = &mut self.workstream {
            cut_str(&mut workstream.title, MAX_LABEL_CHARS);
        }
        if let Some(playbook) = &mut self.playbook {
            cut_str(&mut playbook.name, MAX_LABEL_CHARS);
        }
        if let Some(label) = &mut self.label {
            cut_str(label, MAX_LABEL_CHARS);
        }
        match &mut self.state {
            SessionState::Working { doing: Some(call) } => call.fit(),
            SessionState::NeedsYou { ask } => ask.fit(),
            SessionState::Done {
                summary: Some(summary),
            } => cut_str(summary, MAX_SUMMARY_CHARS),
            SessionState::Failed {
                why: Failure::Error { text },
                ..
            } => cut_str(text, MAX_FAILURE_CHARS),
            _ => {}
        }
    }
}

impl AgentList {
    /// At most [`MAX_CURRENT`] current sessions, each fit, then within [`MAX_PAGE_BYTES`]:
    /// the oldest ended sessions go first, then the oldest current ones, counted in
    /// `current_more`. Answers how many ended ones it left out: the daemon makes `next` from
    /// the last kept.
    pub fn fit(&mut self) -> u32 {
        self.fit_with_budget(MAX_PAGE_BYTES)
    }

    fn fit_with_budget(&mut self, budget: usize) -> u32 {
        keep_counted(&mut self.current, MAX_CURRENT, &mut self.current_more);
        self.current.iter_mut().for_each(SessionBrief::fit);
        self.earlier.iter_mut().for_each(SessionBrief::fit);
        let earlier = shed(self, budget, 0, |list| &mut list.earlier);
        shed_counted(self, budget, |list| {
            (&mut list.current, &mut list.current_more)
        });
        earlier
    }
}

impl AgentPage {
    /// Each session fit, then within [`MAX_PAGE_BYTES`]; answers how many it left out.
    pub fn fit(&mut self) -> u32 {
        self.sessions.iter_mut().for_each(SessionBrief::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.sessions)
    }
}

impl TranscriptPage {
    /// Each entry fit, then within [`MAX_PAGE_BYTES`]; answers how many it left out.
    pub fn fit(&mut self) -> u32 {
        self.entries.iter_mut().for_each(Entry::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.entries)
    }
}

impl AgentSession {
    /// Its head and entries fit, then within [`MAX_PAGE_BYTES`]; answers how many entries it
    /// left out, the oldest.
    pub fn fit(&mut self) -> u32 {
        self.head.fit();
        self.entries.iter_mut().for_each(Entry::fit);
        shed(self, MAX_PAGE_BYTES, 0, |session| &mut session.entries)
    }
}

impl AgentsChange {
    pub fn fit(&mut self) {
        if let Self::Changed { session } = self {
            session.fit();
        }
    }
}

impl SessionChange {
    pub fn fit(&mut self) {
        match self {
            Self::Head { session } => session.fit(),
            Self::Entry { entry } => entry.fit(),
        }
    }
}
