//! Search stored events or open the exact revision named by a citation.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::events::Event;
use crate::ids::{BridgeId, EventId, ScopeId};
use crate::serde_util::is_default;
use crate::time::Timestamp;
use crate::vocab::EventKind;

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
