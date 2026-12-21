//! Workstreams: what you're working on, each with its decisions, what it waits on, what you
//! promised, notes and a timeline (plan §4 M4).
//!
//! A workstream's column is yours ([`WorkstreamState`]); whether it needs you is the daemon's
//! ([`WorkstreamHead::needs_you`], I6). The board's *Needs you* column is every workstream with
//! `needs_you > 0`, whatever its column.
//!
//! [`Workstream::fit`](super::bounds) brings a workstream's page within
//! [`MAX_WORKSTREAM_BYTES`](super::bounds::MAX_WORKSTREAM_BYTES).

use std::collections::BTreeSet;

use jiff::civil::Date;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::Problem;
use crate::events::{Actor, Fields};
use crate::ids::{BridgeId, EventId, Link, OpaqueId, Ref, ascii_grammar};
use crate::local_action::folder_path_problem;
use crate::macros::checked_string;
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;
use crate::vocab::RequestKind;

use super::bounds::{MAX_GOAL_CHARS, MAX_LABEL_CHARS, too_long};
use super::events::FoundEvent;
use super::ids::{CommitmentId, Cursor, NoteId, SessionId, WorkstreamId, WorkstreamProposalId};
use super::proposals::{
    AgentKind, Author, Cause, ProposalBrief, Watch, WatchFor, check_actor, done, too_many,
};

/// A workstream's links shown at the top of its page.
pub const MAX_LINKS: usize = 20;
/// Maximum local write folders attached to a workstream.
pub const MAX_WORKSTREAM_FOLDERS: usize = 20;
/// Maximum events carried inline on a workstream proposal card.
pub const MAX_PROPOSAL_EVENTS: usize = 20;
/// Maximum length of a workstream proposal's `why` explanation, in characters.
pub const MAX_PROPOSAL_WHY_CHARS: usize = 500;
/// The newest events since you last looked that a workstream carries.
pub const MAX_SINCE_LOOKED: usize = 20;
/// The newest notes a workstream carries.
pub const MAX_NOTES: usize = 50;
/// The newest timeline items a workstream carries; the rest are pages of `workstreams.timeline`.
pub const MAX_TIMELINE_SHOWN: usize = 10;
/// The decisions a workstream carries, oldest first; the rest are counted.
pub const MAX_DECISIONS: usize = 100;
/// The watches a workstream carries; the rest are counted.
pub const MAX_WAITING_ON: usize = 50;
/// The commitments a workstream carries; the rest are counted.
pub const MAX_COMMITMENTS: usize = 50;
/// The workstreams `workstreams.list` and the `workstreams` topic carry; the rest are counted.
pub const MAX_WORKSTREAMS: usize = 1_000;
/// A note's text, in characters: the person's, or an agent's.
pub const MAX_NOTE_CHARS: usize = 4_000;
/// A commitment's text, in characters: the person's.
pub const MAX_COMMITMENT_CHARS: usize = 500;

/// Deserializes an omitted field as `None`, an explicit `null` as `Some(None)`, and a value as
/// `Some(Some(value))`.
pub(crate) fn some_option<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// The column you put it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkstreamState {
    Next,
    Doing,
    Waiting,
    Done,
    Archived,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    #[default]
    Normal,
    Low,
}

/// A workstream by id and title: what a row names it by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamTitle {
    pub id: WorkstreamId,
    /// Yours, or the source's words: "PAY-42 Refund rounding". At most [`MAX_LABEL_CHARS`]:
    /// a source's is cut to it.
    pub title: String,
}

/// What the sidebar and the board show of a workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamHead {
    pub id: WorkstreamId,
    /// As [`WorkstreamTitle::title`].
    pub title: String,
    pub state: WorkstreamState,
    /// Its decisions that need you; above 0, it shows amber.
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you: u32,
    #[serde(default)]
    pub priority: Priority,
    pub updated_at: Timestamp,
    /// The card's second line: one fact about where it is now ([`Line`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<Line>,
    /// Its agent now, for the card's foot: "Lead working".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentNow>,
    /// The persistent Lead session owning this workstream, if created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_session: Option<SessionId>,
    /// Local folders granted to write-capable subagents in this workstream.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub folders: Vec<String>,
    /// Unfinished promises with a due date today or overdue.
    #[serde(default, skip_serializing_if = "is_default")]
    pub promises_due: u32,
    /// Number of per-workstream tool or MCP overrides differing from global defaults.
    #[serde(default, skip_serializing_if = "is_default")]
    pub tool_overrides_count: u32,
}

/// A board card's second line, as facts the app words: never an agent's own text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
pub enum Line {
    /// "Lead asks to run a search".
    Asks { kind: AgentKind, of: AskOf },
    /// "Dana is waiting on your reply", "Sam asked 26 h ago".
    Decision { cause: Cause },
    /// "On Priya's reply since yesterday": the watch, and when it was set.
    WaitingOn { watch: WatchFor, since: Timestamp },
    /// "Assigned by Dana · 20 min ago".
    Started { cause: Cause },
    #[serde(other)]
    Other,
}

/// What an agent asks for, without its words, its command or its params.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum AskOf {
    /// A question (`ask_user`).
    Question,
    /// A shell command.
    Command,
    /// An Edit or a Write.
    File,
    /// A bridge request: "to run a search" is the kind.
    Request { bridge: BridgeId, kind: RequestKind },
    /// Any other tool.
    Tool,
    #[serde(other)]
    Other,
}

/// The workstream's agent now: of its sessions not ended, the first that needs you, then one
/// working, then the newest. Its state as the session has it; the app words it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNow {
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub state: AgentState,
}

/// An open session's state ([`SessionState`](super::agents::SessionState)), without its details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Queued,
    Working,
    NeedsYou,
    Idle,
    Live,
    #[serde(other)]
    Other,
}

/// "12 done this week": workstreams moved to done since `since`, archived afterwards included,
/// Monday 00:00 in the machine's zone as it is then. One archived straight from doing was never
/// done and isn't counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneCount {
    pub count: u32,
    pub since: Timestamp,
}

/// A workstream's page: `workstreams.get`'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workstream {
    pub head: WorkstreamHead,
    /// The person's goal, up to [`MAX_GOAL_CHARS`] characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// What it is about: "PAY-42 In Progress", "pay/api!123 passed · 1 of 2 approvals". At most
    /// [`MAX_LINKS`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub links: Vec<Linked>,
    /// Its proposals that aren't decided, oldest first, at most [`MAX_DECISIONS`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub decisions: Vec<ProposalBrief>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub decisions_more: u32,
    /// When you last looked, for display only. Never use this as a read cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looked_at: Option<Timestamp>,
    /// Linked events still unread, newest arrivals first, at most [`MAX_SINCE_LOOKED`],
    /// without `raw`. Mark only the rows displayed, using [`MarkShown`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub since_looked: Vec<FoundEvent>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub since_looked_more: u32,
    /// What it waits on: "Sam's second approval · you'll hear when it lands". At most
    /// [`MAX_WAITING_ON`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub waiting_on: Vec<Watch>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub waiting_on_more: u32,
    /// What you promised: "Dana: !123 merged by Wed 16 Dec". At most [`MAX_COMMITMENTS`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub commitments: Vec<Commitment>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub commitments_more: u32,
    /// Newest first, at most [`MAX_NOTES`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub notes_more: u32,
    /// Newest first, at most [`MAX_TIMELINE_SHOWN`], events without `raw`; *Show all* pages
    /// `workstreams.timeline`.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub timeline: Vec<TimelineItem>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub timeline_more: bool,
    /// Local folders granted to write-capable subagents in this workstream.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub folders: Vec<String>,
    /// The persistent Lead session owning this workstream, if created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_session: Option<SessionId>,
}

/// A thing a workstream is about, as last seen. Explicit selections retain
/// the selected bridge and label when that source is gone. URL and fields
/// are available only from the same live source. Older unqualified links
/// continue to show the last undeleted subject across bridges.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    #[serde(rename = "ref")]
    pub r#ref: Ref,
    pub bridge: BridgeId,
    /// The source's words: "PAY-42", "pay/api!123", "#team-payments thread". Cut to
    /// [`MAX_LABEL_CHARS`].
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
    /// Only the §15.1 standard keys whose values aren't lists
    /// ([`LINK_FIELDS`](super::bounds::LINK_FIELDS)): a ticket's status, a change's approvals,
    /// a pipeline's status.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    pub fields: Fields,
}

/// Something you promised, in your words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    pub id: CommitmentId,
    /// To whom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Actor>,
    /// At most [`MAX_COMMITMENT_CHARS`].
    pub text: String,
    /// A day: "by Wed 16 Dec". The daemon and the app share the machine's calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Date>,
    /// When the promise was marked done; `None` while still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// A note: yours, or an agent's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    /// At most [`MAX_NOTE_CHARS`].
    pub text: String,
    pub by: Author,
    pub at: Timestamp,
}

/// One line of a workstream's timeline. `{"item": "event", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum TimelineItem {
    /// Something that happened outside: "Dana in #team-payments". Without `raw`.
    Event { event: Box<FoundEvent> },
    /// A proposal decided or sent: "You moved PAY-42 to In Progress · as you".
    Action { proposal: Box<ProposalBrief> },
    /// Bot messages and other noise left out: "4 bot messages hidden".
    Hidden { count: u32, at: Timestamp },
}

checked_string! {
    /// Opaque evidence for one live subject in local search. Copy it with its bridge and ref.
    pub struct LinkRevision;
    check = |value| {
        fn allowed(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') }
        ascii_grammar(value, "link revision", allowed, allowed, 128)
    };
    schema = {"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"};
}

/// One explicit selection from a Refs hit. The bridge supplies the live chip.
/// Events on all bridges still join by exact canonical ref (SPEC §6.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamLink {
    pub bridge: BridgeId,
    #[serde(rename = "ref", deserialize_with = "selected_ref")]
    pub r#ref: Ref,
    pub revision: LinkRevision,
}

// A pasted URL in place of a canonical ref must not reach a diagnostic.
fn selected_ref<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Ref, D::Error> {
    Ref::deserialize(d).map_err(|_| serde::de::Error::custom("expected a canonical workstream ref"))
}

/// `workstreams.create` (Operate) starts a local workstream in Next and returns its head.
/// Use a fresh client key per submission. A retry with identical normalized input
/// returns the current head. Changed input for the same key or a stale selection
/// conflicts. No request is sent to any bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkstream {
    pub key: OpaqueId,
    /// One nonblank line up to [`MAX_LABEL_CHARS`] characters. Stored trimmed.
    pub title: String,
    /// Up to [`MAX_GOAL_CHARS`] characters. Trimmed, with blank meaning absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Normal if omitted.
    #[serde(default)]
    pub priority: Priority,
    /// Zero to [`MAX_WORKSTREAM_FOLDERS`] distinct absolute local paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// Zero to [`MAX_LINKS`] distinct refs, in display order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<WorkstreamLink>,
}

impl CreateWorkstream {
    /// Validate before normalizing. The writer checks source evidence atomically.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        not_empty(&mut problems, "key", self.key.as_str());
        check_title(&mut problems, "title", &self.title);
        if self.title.chars().any(crate::text::is_escaped) {
            problems.push(Problem::new("title", "use one line of plain text"));
        }
        if let Some(goal) = &self.goal {
            too_long(&mut problems, "goal", goal, MAX_GOAL_CHARS);
            if goal
                .chars()
                .any(|c| c != '\n' && crate::text::is_escaped(c))
            {
                problems.push(Problem::new("goal", "use plain text and line breaks"));
            }
        }
        check_folders(&mut problems, "folders", &self.folders);
        too_many(&mut problems, "links", self.links.len(), MAX_LINKS);
        if self.links.len() <= MAX_LINKS {
            for (i, link) in self.links.iter().enumerate() {
                if let Some(url) = link.r#ref.as_str().strip_prefix("url:")
                    && super::search::picker_url(url).is_none()
                {
                    problems.push(Problem::new(
                        format!("links[{i}].ref"),
                        "expected a web URL without credentials",
                    ));
                }
                if self.links[..i].iter().any(|l| l.r#ref == link.r#ref) {
                    problems.push(Problem::new(format!("links[{i}].ref"), "duplicate ref"));
                }
            }
        }
        done(problems)
    }
}

/// Validates a bounded list of unique, absolute local folder paths with no traversal or control
/// characters.
pub(crate) fn check_folders(problems: &mut Vec<Problem>, path: &str, folders: &[String]) {
    too_many(problems, path, folders.len(), MAX_WORKSTREAM_FOLDERS);
    let mut seen = BTreeSet::new();
    for (i, folder) in folders.iter().enumerate() {
        let at = format!("{path}[{i}]");
        if let Some(why) = folder_path_problem(folder) {
            problems.push(Problem::new(at, why));
        } else if !seen.insert(folder.as_str()) {
            problems.push(Problem::new(at, "duplicate folder path"));
        }
    }
}

/// `workstreams.update`: update a workstream's title, goal, state, or priority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateWorkstream {
    pub id: WorkstreamId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Omitted leaves unchanged, `null` clears, string sets.
    #[serde(
        default,
        deserialize_with = "some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub goal: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WorkstreamState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
}

impl UpdateWorkstream {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(title) = &self.title {
            check_title(&mut problems, "title", title);
            if title.chars().any(crate::text::is_escaped) {
                problems.push(Problem::new("title", "use one line of plain text"));
            }
        }
        if let Some(Some(goal)) = &self.goal {
            too_long(&mut problems, "goal", goal, MAX_GOAL_CHARS);
            if goal
                .chars()
                .any(|c| c != '\n' && crate::text::is_escaped(c))
            {
                problems.push(Problem::new("goal", "use plain text and line breaks"));
            }
        }
        done(problems)
    }
}

/// `workstreams.delete`: remove a workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteWorkstream {
    pub id: WorkstreamId,
}

/// `workstreams.set_folders`: replace the local write folders granted to a workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetWorkstreamFolders {
    pub id: WorkstreamId,
    pub folders: Vec<String>,
}

impl SetWorkstreamFolders {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        check_folders(&mut problems, "folders", &self.folders);
        done(problems)
    }
}

/// `workstreams.list`: every workstream, `done` and `archived` only when asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkstreams {
    #[serde(default, skip_serializing_if = "is_default")]
    pub include_done: bool,
}

/// `workstreams.list`'s answer and the `workstreams` topic's snapshot: the most recently
/// updated first, at most [`MAX_WORKSTREAMS`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamList {
    pub workstreams: Vec<WorkstreamHead>,
    /// Workstreams left out past [`MAX_WORKSTREAMS`].
    #[serde(default, skip_serializing_if = "is_default")]
    pub more: u32,
    /// The board's foot. Pushed again as [`WorkstreamsChange::Done`](super::topics::WorkstreamsChange::Done)
    /// when it changes, and when a week begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<DoneCount>,
}

/// `workstreams.get`. `not_found` for an unknown id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetWorkstream {
    pub id: WorkstreamId,
}

/// `workstreams.timeline`: older lines, newest first, by the full page's filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetTimeline {
    pub id: WorkstreamId,
    #[serde(default, skip_serializing_if = "is_default")]
    pub filter: TimelineFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](super::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// "All, Messages, As you, Agents, Pipelines".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineFilter {
    #[default]
    All,
    Messages,
    AsYou,
    Agents,
    Pipelines,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelinePage {
    pub items: Vec<TimelineItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `workstreams.note`: a note in your words, 1 to [`MAX_NOTE_CHARS`] characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddNote {
    pub id: WorkstreamId,
    pub text: String,
}

impl AddNote {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        not_empty(&mut problems, "text", &self.text);
        too_long(&mut problems, "text", &self.text, MAX_NOTE_CHARS);
        done(problems)
    }
}

/// `workstreams.watch`: wait for something; it shows under *Waiting on* until it happens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AddWatch {
    pub id: WorkstreamId,
    pub watch: WatchFor,
}

impl AddWatch {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        self.watch.check_at(&mut problems, "watch");
        done(problems)
    }
}

/// One displayed row of [`Workstream::since_looked`], copied from the same read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownEvent {
    pub bridge: BridgeId,
    pub id: EventId,
    pub revision: u32,
}

impl From<&FoundEvent> for ShownEvent {
    fn from(row: &FoundEvent) -> Self {
        Self {
            bridge: row.bridge.clone(),
            id: row.event.id.clone(),
            revision: row.revision,
        }
    }
}

/// `workstreams.mark_shown` acknowledges exactly these arrivals. An unlinked event or
/// changed revision is a conflict for the whole request. Repeating a mark is harmless.
/// Read the page again after marking, even if its workstream head hasn't changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkShown {
    pub id: WorkstreamId,
    pub shown: Vec<ShownEvent>,
}

impl MarkShown {
    /// One to [`MAX_SINCE_LOOKED`] distinct events. The writer checks the links and revisions.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.shown.is_empty() {
            problems.push(Problem::new("shown", "at least one event"));
        }
        too_many(&mut problems, "shown", self.shown.len(), MAX_SINCE_LOOKED);
        if problems.is_empty() {
            for (i, event) in self.shown.iter().enumerate() {
                if event.revision == 0 {
                    problems.push(Problem::new(format!("shown[{i}].revision"), "starts at 1"));
                }
                if self.shown[..i]
                    .iter()
                    .any(|e| e.bridge == event.bridge && e.id == event.id)
                {
                    problems.push(Problem::new(format!("shown[{i}]"), "duplicate event"));
                }
            }
        }
        done(problems)
    }
}

/// `workstreams.set_state`: the ⋯ menu's *Mark done* and *Archive*. A move between the board's
/// columns is [`MoveWorkstream`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetWorkstreamState {
    pub id: WorkstreamId,
    pub state: WorkstreamState,
}

/// `workstreams.move`: a drag from one of the board's columns to another, as the person saw it.
///
/// It moves only a workstream still in `from` whose head still has `updated_at`; any other
/// answers `conflict` and moves nothing, so a drop on a board that changed under it is never
/// applied to a newer head. `from` and `to` are each [`Next`](WorkstreamState::Next),
/// [`Doing`](WorkstreamState::Doing) or [`Waiting`](WorkstreamState::Waiting), and differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveWorkstream {
    pub id: WorkstreamId,
    pub from: WorkstreamState,
    pub to: WorkstreamState,
    /// The [`WorkstreamHead::updated_at`] the person moved.
    pub updated_at: Timestamp,
}

impl MoveWorkstream {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let column = |state| {
            matches!(
                state,
                WorkstreamState::Next | WorkstreamState::Doing | WorkstreamState::Waiting
            )
        };
        let mut problems = Vec::new();
        if !column(self.from) {
            problems.push(Problem::new("from", "next, doing or waiting"));
        }
        if !column(self.to) {
            problems.push(Problem::new("to", "next, doing or waiting"));
        } else if self.from == self.to {
            problems.push(Problem::new("to", "differs from from"));
        }
        done(problems)
    }
}

/// `commitments.add`: something you promised, entered by hand: 1 to [`MAX_COMMITMENT_CHARS`]
/// characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddCommitment {
    pub workstream: WorkstreamId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Actor>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Date>,
}

impl AddCommitment {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(to) = &self.to {
            check_actor(&mut problems, "to", to);
        }
        not_empty(&mut problems, "text", &self.text);
        too_long(&mut problems, "text", &self.text, MAX_COMMITMENT_CHARS);
        done(problems)
    }
}

/// `commitments.update`: edit a promise's recipient, text, due date, or done status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCommitment {
    pub id: CommitmentId,
    #[serde(
        default,
        deserialize_with = "some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub to: Option<Option<Actor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub due: Option<Option<Date>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
}

impl UpdateCommitment {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(Some(to)) = &self.to {
            check_actor(&mut problems, "to", to);
        }
        if let Some(text) = &self.text {
            not_empty(&mut problems, "text", text);
            too_long(&mut problems, "text", text, MAX_COMMITMENT_CHARS);
        }
        done(problems)
    }
}

/// `commitments.delete`: delete a promise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCommitment {
    pub id: CommitmentId,
}

/// A workstream proposed by the categorizer, shown on Home until approved, merged, or discarded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkstreamProposal {
    pub id: WorkstreamProposalId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub folders: Vec<String>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub events: Vec<FoundEvent>,
    pub event_count: u32,
    pub why: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// `workstream_proposals.list`'s answer and the `home` topic's snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkstreamProposalList {
    pub proposals: Vec<WorkstreamProposal>,
}

/// `workstream_proposals.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkstreamProposals {}

/// `workstream_proposals.approve`: accept a proposed workstream, optionally editing fields first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveWorkstreamProposal {
    pub id: WorkstreamProposalId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub goal: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<String>>,
}

impl ApproveWorkstreamProposal {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(title) = &self.title {
            check_title(&mut problems, "title", title);
            if title.chars().any(crate::text::is_escaped) {
                problems.push(Problem::new("title", "use one line of plain text"));
            }
        }
        if let Some(Some(goal)) = &self.goal {
            too_long(&mut problems, "goal", goal, MAX_GOAL_CHARS);
            if goal
                .chars()
                .any(|c| c != '\n' && crate::text::is_escaped(c))
            {
                problems.push(Problem::new("goal", "use plain text and line breaks"));
            }
        }
        if let Some(folders) = &self.folders {
            check_folders(&mut problems, "folders", folders);
        }
        done(problems)
    }
}

/// `workstream_proposals.merge`: fold a proposed workstream's events into an existing one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeWorkstreamProposal {
    pub id: WorkstreamProposalId,
    pub workstream_id: WorkstreamId,
}

/// `workstream_proposals.discard`: discard a proposed workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardWorkstreamProposal {
    pub id: WorkstreamProposalId,
}

pub(crate) fn not_empty(problems: &mut Vec<Problem>, path: &str, text: &str) {
    if text.trim().is_empty() {
        problems.push(Problem::new(path, "at least 1 character"));
    }
}

/// A workstream's title, as `dev.propose` makes one: 1 to [`MAX_LABEL_CHARS`] characters.
pub(crate) fn check_title(problems: &mut Vec<Problem>, path: &str, title: &str) {
    not_empty(problems, path, title);
    too_long(problems, path, title, MAX_LABEL_CHARS);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an older or newer daemon sends still reads: no line or agent left out, and a newer
    /// line, ask or agent state read as `Other`, drawn as nothing.
    #[test]
    fn a_head_reads_with_or_without_its_line_and_agent() {
        let head = |extra: serde_json::Value| -> WorkstreamHead {
            let mut v = serde_json::json!({"id": "ws_01JFAX3K6Q0W8M9V2B7N4C5D1E", "title": "t",
                "state": "doing", "updated_at": "2026-12-15T11:24:00Z"});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(v).unwrap()
        };
        let old = head(serde_json::json!({}));
        assert_eq!((&old.line, &old.agent), (&None, &None));
        let back = serde_json::to_value(&old).unwrap();
        assert!(back.get("line").is_none() && back.get("agent").is_none());
        let newer = head(
            serde_json::json!({"line": {"line": "deploying", "env": "prod"},
            "agent": {"kind": "subagent", "state": "sleeping"}}),
        );
        assert_eq!(newer.line, Some(Line::Other));
        assert_eq!(newer.agent.unwrap().state, AgentState::Other);
        let ask = head(
            serde_json::json!({"line": {"line": "asks", "kind": "subagent",
            "of": {"ask": "telepathy"}}}),
        );
        assert!(matches!(
            ask.line,
            Some(Line::Asks {
                of: AskOf::Other,
                ..
            })
        ));
        for state in ["queued", "working", "needs_you", "idle", "live"] {
            let h = head(serde_json::json!({"agent": {"kind": "lead", "state": state}}));
            assert_ne!(h.agent.unwrap().state, AgentState::Other, "{state}");
        }
        let list: WorkstreamList =
            serde_json::from_value(serde_json::json!({"workstreams": []})).unwrap();
        assert_eq!(list.done, None);
        assert!(serde_json::to_value(&list).unwrap().get("done").is_none());
    }

    fn id() -> WorkstreamId {
        WorkstreamId::try_from("ws_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap()
    }

    fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
        result.unwrap_err().into_iter().map(|p| p.path).collect()
    }

    #[test]
    fn a_move_is_between_two_different_columns_of_the_board() {
        use WorkstreamState::*;
        let check = |from, to| {
            MoveWorkstream {
                id: id(),
                from,
                to,
                updated_at: "2026-12-15T11:24:00Z".parse().unwrap(),
            }
            .check()
        };
        let columns = [Next, Doing, Waiting];
        for from in columns {
            for to in columns {
                if from == to {
                    assert_eq!(paths(check(from, to)), ["to"]);
                } else {
                    assert_eq!(check(from, to), Ok(()));
                }
            }
        }
        for other in [Done, Archived] {
            for column in columns {
                assert_eq!(paths(check(other, column)), ["from"]);
                assert_eq!(paths(check(column, other)), ["to"]);
            }
            assert_eq!(paths(check(other, other)), ["from", "to"]);
        }
        assert_eq!(paths(check(Done, Archived)), ["from", "to"]);
    }

    #[test]
    fn the_persons_notes_and_commitments_are_refused_over_their_bounds() {
        let note = |text: String| AddNote { id: id(), text }.check();
        assert_eq!(note("é".repeat(MAX_NOTE_CHARS)), Ok(()));
        assert_eq!(paths(note("x".repeat(MAX_NOTE_CHARS + 1))), ["text"]);
        assert_eq!(paths(note(" ".into())), ["text"]);
        let commitment = |text: String, name: String| {
            AddCommitment {
                workstream: id(),
                to: Some(Actor {
                    id: "U0DANA".try_into().unwrap(),
                    name,
                    display_name: None,
                    is_me: false,
                    is_bot: false,
                }),
                text,
                due: None,
            }
            .check()
        };
        assert_eq!(
            commitment("x".repeat(MAX_COMMITMENT_CHARS), "dana".into()),
            Ok(())
        );
        assert_eq!(
            paths(commitment(
                "x".repeat(MAX_COMMITMENT_CHARS + 1),
                "d".repeat(MAX_LABEL_CHARS + 1)
            )),
            ["to.name", "text"]
        );
    }
}
