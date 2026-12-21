//! Workstream-scoped activity: what was done or decided, by whom, and where it stands now.
//!
//! Each item belongs to a specific `workstream_id` and carries its current state, which changes
//! after it happened ("Reply posted · answered by Marco", subagent progress). The `activity`
//! topic pushes the item again when it does.

use serde::{Deserialize, Serialize};

use crate::events::Actor;
use crate::serde_util::is_default;
use crate::time::Timestamp;

use super::agents::SessionState;
use super::events::FoundEvent;
use super::ids::{ActivityId, Cursor, SessionId, WorkstreamId};
use super::proposals::{PlaybookRef, ProposalBrief, RuleTitle};
use super::workstreams::WorkstreamTitle;

/// One item of Activity, scoped to a workstream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityItem {
    pub id: ActivityId,
    pub at: Timestamp,
    pub workstream_id: WorkstreamId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    pub item: Happened,
}

/// What happened inside a workstream. `{"type": "action", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Happened {
    /// A proposal approved and sent, or that failed: "Reply posted in #team-payments". Who
    /// approved is the state's approval.
    Action {
        proposal: ProposalBrief,
        /// The first reply after it: "answered by Marco".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answered: Option<Answered>,
    },
    /// Something you decided not to send: "You dismissed 'Rename amt to amount'". The
    /// proposal's state says which.
    Disposition { proposal: ProposalBrief },
    /// An event linked to the workstream, without `raw`.
    Event { event: FoundEvent },
    /// A subagent spawned or changing state inside the workstream.
    Subagent {
        session: SessionId,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playbook: Option<PlaybookRef>,
        state: SessionState,
    },
    /// A change to the workstream itself (folders, state, priority, promises, title).
    WorkstreamChange { summary: String },
    /// A rule hid proposals, held sends for you, or brought back those it hid.
    Rule {
        rule: RuleTitle,
        #[serde(default, skip_serializing_if = "is_default")]
        hidden: u32,
        /// Brought back when the rule was turned off, removed or undone.
        #[serde(default, skip_serializing_if = "is_default")]
        shown: u32,
        /// Countdowns an `ask` rule sent back to wait for you.
        #[serde(default, skip_serializing_if = "is_default")]
        held: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub by: Actor,
    pub at: Timestamp,
}

/// `activity.list`: newest first, scoped to one workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListActivity {
    pub workstream_id: WorkstreamId,
    #[serde(default, skip_serializing_if = "is_default")]
    pub filter: ActivityFilter,
    /// Archived items too.
    #[serde(default, skip_serializing_if = "is_default")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](super::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// "all, sent as you, agents, rules".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityFilter {
    #[default]
    All,
    AsYou,
    Agents,
    Rules,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub items: Vec<ActivityItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}
