//! Stored events: list, search, open an exact cited revision, or manually relink across
//! workstreams.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::events::Event;
use crate::ids::{BridgeId, EventId, ScopeId};
use crate::serde_util::is_default;
use crate::time::Timestamp;
use crate::vocab::EventKind;

use super::ids::{Cursor, WorkstreamId, WorkstreamProposalId};
use super::proposals::{done, too_many};
use super::workstreams::WorkstreamTitle;

/// Maximum workstreams one event may be manually linked to at once.
pub const MAX_RELINK_WORKSTREAMS: usize = 20;

/// `events.get` returns the current event without its raw payload. A different
/// revision gives `conflict`. Deleted and absent events give `not_found`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetEvent {
    pub bridge: BridgeId,
    pub id: EventId,
    pub revision: u32,
}

impl GetEvent {
    pub fn check(&self) -> Result<(), Problem> {
        if self.revision == 0 {
            return Err(Problem::new("revision", "Event revisions start at 1."));
        }
        Ok(())
    }
}

/// How many events a search gives unless asked for another number.
pub const SEARCH_LIMIT: u32 = 50;
/// The most a search gives.
pub const MAX_SEARCH_LIMIT: u32 = 1000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchEvents {
    /// What the person typed. Every word must match.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<EventKind>,
    /// Events that occurred at or after this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    /// Events that occurred before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub include_deleted: bool,
    /// At most [`MAX_SEARCH_LIMIT`]; [`SEARCH_LIMIT`] when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl SearchEvents {
    /// The number of events to give: `limit` within 1 to [`MAX_SEARCH_LIMIT`].
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT)
    }
}

/// Newest first, by `occurred_at`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub events: Vec<FoundEvent>,
    /// More matched: the limit, or the 16 MiB line, stopped this answer.
    pub more: bool,
}

/// An event as the daemon holds it: its latest revision, and when it came.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoundEvent {
    pub bridge: BridgeId,
    pub event: Event,
    /// The bridge's `observed_at`, or else when it first arrived (SPEC §10.1).
    pub observed_at: Timestamp,
    /// When it first arrived.
    pub received_at: Timestamp,
    /// When its current revision arrived.
    pub revised_at: Timestamp,
    /// 1, then one more for each update.
    pub revision: u32,
    /// It arrived after a `complete` report covering it (SPEC §10.4).
    #[serde(default, skip_serializing_if = "is_default")]
    pub late: bool,
}

/// Categorization state of an event shown in the Events tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EventCatStatus {
    Pending,
    Linked {
        workstreams: Vec<WorkstreamTitle>,
    },
    Proposed {
        proposal_id: WorkstreamProposalId,
        title: String,
    },
    Discarded,
}

/// Filter value for `events.list`'s `status` parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatusFilter {
    Pending,
    Linked,
    Proposed,
    Discarded,
}

/// One row of the Events tab, pairing the stored event with its categorization status.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventRow {
    pub event: FoundEvent,
    pub status: EventCatStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// `events.list`: newest first, with optional filters for bridge, workstream, status, and text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListEvents {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<EventStatusFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](super::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `events.list`'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventListPage {
    pub items: Vec<EventRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `events.relink`: replace the manual/categorized workstream links for one event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelinkEvent {
    pub bridge: BridgeId,
    pub event_id: EventId,
    #[serde(default)]
    pub workstream_ids: Vec<WorkstreamId>,
}

impl RelinkEvent {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        too_many(
            &mut problems,
            "workstream_ids",
            self.workstream_ids.len(),
            MAX_RELINK_WORKSTREAMS,
        );
        let mut seen = BTreeSet::new();
        for (i, id) in self.workstream_ids.iter().enumerate() {
            if !seen.insert(id.as_str()) {
                problems.push(Problem::new(
                    format!("workstream_ids[{i}]"),
                    "duplicate workstream id",
                ));
            }
        }
        done(problems)
    }
}
