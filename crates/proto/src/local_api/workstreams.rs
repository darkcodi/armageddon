//! Workstreams: what you're working on, each with its decisions, what it waits on, what you
//! promised, notes and a timeline (plan §4 M4).
//!
//! A workstream's column is yours ([`WorkstreamState`]); whether it needs you is the daemon's
//! ([`WorkstreamHead::needs_you`], I6). The board's *Needs you* column is every workstream with
//! `needs_you > 0`, whatever its column.

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::events::{Actor, Fields};
use crate::ids::{BridgeId, Link, Ref};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;

use super::events::FoundEvent;
use super::ids::{CommitmentId, Cursor, NoteId, WorkstreamId};
use super::proposals::{Author, ProposalBrief, Watch, WatchFor};

/// A workstream's links shown at the top of its page.
pub const MAX_LINKS: usize = 20;
/// The newest events since you last looked that a workstream carries.
pub const MAX_SINCE_LOOKED: usize = 20;
/// The newest notes a workstream carries.
pub const MAX_NOTES: usize = 50;
/// The newest timeline items a workstream carries; the rest are pages of `workstreams.timeline`.
pub const MAX_TIMELINE_SHOWN: usize = 10;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    High,
    Normal,
    Low,
}

/// A workstream by id and title: what a row names it by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamTitle {
    pub id: WorkstreamId,
    /// Yours, or the source's words: "PAY-42 Refund rounding".
    pub title: String,
}

/// What the sidebar and the board show of a workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamHead {
    pub id: WorkstreamId,
    pub title: String,
    pub state: WorkstreamState,
    /// Its decisions that need you; above 0, it shows amber.
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    pub updated_at: Timestamp,
}

/// A workstream's page: `workstreams.get`'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workstream {
    pub head: WorkstreamHead,
    /// What it is about: "PAY-42 In Progress", "pay/api!123 passed · 1 of 2 approvals".
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub links: Vec<Linked>,
    /// Its proposals that aren't decided, oldest first.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub decisions: Vec<ProposalBrief>,
    /// When you last looked; `None`: never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looked_at: Option<Timestamp>,
    /// Events since then, newest first, at most [`MAX_SINCE_LOOKED`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub since_looked: Vec<FoundEvent>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub since_looked_more: u32,
    /// What it waits on: "Sam's second approval · you'll hear when it lands".
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub waiting_on: Vec<Watch>,
    /// What you promised: "Dana: !123 merged by Wed 16 Dec".
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub commitments: Vec<Commitment>,
    /// Newest first, at most [`MAX_NOTES`].
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub notes_more: u32,
    /// Newest first, at most [`MAX_TIMELINE_SHOWN`]; *Show all* pages `workstreams.timeline`.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub timeline: Vec<TimelineItem>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub timeline_more: bool,
}

/// A thing a workstream is about, as last seen: its §15.1 standard fields give a ticket's
/// status, a change's approvals and pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    #[serde(rename = "ref")]
    pub r#ref: Ref,
    pub bridge: BridgeId,
    /// The source's words: "PAY-42", "pay/api!123", "#team-payments thread".
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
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
    pub text: String,
    /// A day: "by Wed 16 Dec". The daemon and the app share the machine's calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Date>,
    pub created_at: Timestamp,
}

/// A note: yours, or an agent's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub text: String,
    pub by: Author,
    pub at: Timestamp,
}

/// One line of a workstream's timeline. `{"item": "event", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum TimelineItem {
    /// Something that happened outside: "Dana in #team-payments".
    Event { event: FoundEvent },
    /// A proposal decided or sent: "You moved PAY-42 to In Progress · as you".
    Action { proposal: ProposalBrief },
    /// Bot messages and other noise left out: "4 bot messages hidden".
    Hidden { count: u32, at: Timestamp },
}

/// `workstreams.list`: every workstream, `done` and `archived` only when asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkstreams {
    #[serde(default, skip_serializing_if = "is_default")]
    pub include_done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstreamList {
    pub workstreams: Vec<WorkstreamHead>,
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

/// `workstreams.note`: a note in your words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddNote {
    pub id: WorkstreamId,
    pub text: String,
}

/// `workstreams.watch`: wait for something; it shows under *Waiting on* until it happens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AddWatch {
    pub id: WorkstreamId,
    pub watch: WatchFor,
}

/// `workstreams.mark_looked`: *Since you last looked* starts again from now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkLooked {
    pub id: WorkstreamId,
}

/// `workstreams.set_state`: the ⋯ menu's *Mark done* and *Archive*, and a move between columns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetWorkstreamState {
    pub id: WorkstreamId,
    pub state: WorkstreamState,
}

/// `commitments.add`: something you promised, entered by hand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddCommitment {
    pub workstream: WorkstreamId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Actor>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Date>,
}
