//! Activity: what was done or decided, by whom, and where it stands now (plan §4 M4).
//!
//! Each item carries its current state, which changes after it happened ("Reply posted · answered
//! by Marco", "Splunk is stale · Still stale", then "Recovered"): the `activity` topic pushes the
//! item again when it does.

use serde::{Deserialize, Serialize};

use crate::events::Actor;
use crate::ids::{BridgeId, ScopeId};
use crate::serde_util::is_default;
use crate::time::Timestamp;

use super::events::FoundEvent;
use super::ids::{ActivityId, Cursor};
use super::proposals::{ProposalBrief, RuleTitle};
use super::workstreams::WorkstreamTitle;

/// One item of Activity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityItem {
    pub id: ActivityId,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    pub item: Happened,
}

/// What happened. `{"type": "action", ...}`. M6 adds agents' runs.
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
    /// An event worth a line: "Checkout p95 alert fired", "pay/api!120 pipeline failed".
    /// Without `raw`.
    Event { event: FoundEvent },
    /// A source fell behind, and whether it recovered: "GitLab was rate-limited · 35 min ·
    /// Recovered".
    Source {
        bridge: BridgeId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<ScopeId>,
        lag: Lag,
        from: Timestamp,
        /// When it ended; `None`: still behind. [`unwatched`](Happened::Source::unwatched) says
        /// how.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
        /// It ended because its source stopped being watched, not because it recovered: its
        /// bridge turned off or removed, or its scope no longer declared by the bridge's hello.
        #[serde(default, skip_serializing_if = "is_default")]
        unwatched: bool,
    },
    /// A rule hid proposals, held sends for you, or brought back those it hid: "Rule applied:
    /// 2 findings hidden". One per re-evaluation, and one per agent run for what it hid as it
    /// arrived ([`rules`](super::rules)). Under the Rules filter.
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

/// Why a source is behind (DESIGN, Source health): degraded, a scope stale or failing, or a
/// failed state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lag {
    Degraded,
    Stale,
    Failing,
    Failed,
}

/// `activity.list`: newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListActivity {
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

/// "all, sent as you, agents, bridges, rules".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityFilter {
    #[default]
    All,
    AsYou,
    Agents,
    Bridges,
    Rules,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub items: Vec<ActivityItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}
