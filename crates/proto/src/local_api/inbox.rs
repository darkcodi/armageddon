//! The Inbox and the notifications, as the `inbox` and `notifications` topics carry them.
//!
//! - `inbox`: the rows that want something of you or are on their way, the needs-you count (the
//!   sidebar's amber, I6), the filter menu's counts, the sources that are behind (I3) and what is
//!   watched. The app groups rows by workstream and puts suggestions last.
//! - `notifications`: one push per toast or system banner. Notices are moments, not state, so
//!   the snapshot is empty.

use serde::{Deserialize, Serialize};

use crate::ids::{BridgeId, ScopeId};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;

use super::activity::Lag;
use super::proposals::ProposalBrief;

/// The most rows the snapshot carries; past it, the oldest are counted in [`Inbox::more`].
pub const MAX_INBOX_ROWS: usize = 1_000;

/// The `inbox` snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Inbox {
    /// Pending, stale, unknown, failed, not sent and expired proposals, pending suggestions, and
    /// those counting down or sending, newest first, at most [`MAX_INBOX_ROWS`] and within
    /// [`MAX_INBOX_BYTES`](super::bounds::MAX_INBOX_BYTES) ([`Inbox::fit`]).
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub rows: Vec<ProposalBrief>,
    /// The oldest rows, left out to keep within those bounds.
    #[serde(default, skip_serializing_if = "is_default")]
    pub more: u32,
    #[serde(flatten)]
    pub summary: Summary,
}

/// What the Inbox says besides its rows: pushed whole whenever any of it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Every proposal that needs you, rows left out included: the sidebar's amber count.
    pub needs_you: u32,
    pub counts: Counts,
    /// Each source that is behind, and why: "GitLab is rate-limited and Splunk is 25 min stale".
    /// At most [`MAX_BEHIND`](super::bounds::MAX_BEHIND).
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub behind: Vec<Behind>,
    pub watching: Watching,
}

/// The filter menu: "Deferred 2", "Hidden by rules 3", "Decided 14".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub deferred: u32,
    pub hidden: u32,
    /// Decided since midnight on the machine's clock.
    pub decided_today: u32,
}

/// A source behind (DESIGN, Source health). The app words it: degraded with the bridge's own
/// message, stale with `complete_until` ("25 min stale").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Behind {
    pub bridge: BridgeId,
    pub lag: Lag,
    /// The scope stale or failing; `None` for the bridge as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    /// The scope's last complete scan, when stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_until: Option<Timestamp>,
    pub since: Timestamp,
}

/// "Watching 5 sources · checked 2 min ago".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watching {
    /// Bridges enabled.
    pub bridges: u32,
    /// The latest complete scan of any scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<Timestamp>,
}

/// A push on `inbox`. `{"change": "row", "row": {...}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum InboxChange {
    /// A row came, or changed: replace the one held.
    Row { row: Box<ProposalBrief> },
    /// A row left the Inbox, in its final state: decided, deferred or hidden. The card shown
    /// keeps it ("Sent at 11:24").
    Removed { row: Box<ProposalBrief> },
    /// The needs-you count, the counts, what is behind or what is watched changed.
    Summary { summary: Summary },
}

/// A push on `notifications`: a toast while the app is in front, a system banner otherwise. The
/// app decides whether to show it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub at: Timestamp,
    pub what: NoticeKind,
    /// The proposal as it is now: "Reply posted in #team-payments" is worded from it.
    pub proposal: ProposalBrief,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Sent,
    Failed,
    /// *Did it post?*
    Unknown,
    /// A countdown began: "Sends in 0:30 unless you cancel".
    CountdownStarted,
    /// A new proposal needs you.
    Arrived,
}
