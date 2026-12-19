//! The Inbox and the notifications, as the `inbox` and `notifications` topics carry them.
//!
//! - `inbox`: the rows that want something of you or are on their way, the asks agents wait on
//!   you for, the needs-you count (the sidebar's amber, I6), the filter menu's counts, the
//!   sources that are behind (I3) and what is watched. The app groups rows and asks by
//!   workstream and puts suggestions last.
//! - `notifications`: one push per toast or system banner. Notices are moments, not state, so
//!   the snapshot is empty.

use serde::{Deserialize, Serialize};

use crate::ids::{BridgeId, ScopeId};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;

use super::activity::Lag;
use super::agents::asks::AskRow;
use super::attention::{FocusOn, Show};
use super::proposals::ProposalBrief;
use super::triage::NeedsYouEvent;

/// The most rows the snapshot carries; past it, the oldest are counted in [`Inbox::more`].
pub const MAX_INBOX_ROWS: usize = 1_000;
/// The most asks the snapshot carries; past it, the oldest are counted in
/// [`Inbox::asks_more`]. An ask pauses its session, so no more wait than sessions run at once
/// (at most [`MAX_TOTAL_AT_ONCE`](super::agents::settings::MAX_TOTAL_AT_ONCE)); the largest
/// hundred fit a line with room to spare.
pub const MAX_INBOX_ASKS: usize = 100;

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
    /// The agents' permission requests and questions waiting for you, newest first, at most
    /// [`MAX_INBOX_ASKS`]: each in its session's workstream, beside the rows.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub asks: Vec<AskRow>,
    /// The oldest asks, left out to keep within the bounds.
    #[serde(default, skip_serializing_if = "is_default")]
    pub asks_more: u32,
    /// Events flagged as needing you without a playbook, newest first, at most
    /// [`MAX_INBOX_EVENTS`](super::triage::MAX_INBOX_EVENTS).
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub events: Vec<NeedsYouEvent>,
    /// The oldest needs-you events, left out to keep within the bounds.
    #[serde(default, skip_serializing_if = "is_default")]
    pub events_more: u32,
    #[serde(flatten)]
    pub summary: Summary,
}

impl Inbox {
    /// Proposals' rows alone, with no asks or events.
    pub fn new(rows: Vec<ProposalBrief>, more: u32, summary: Summary) -> Self {
        Self {
            rows,
            more,
            asks: Vec::new(),
            asks_more: 0,
            events: Vec::new(),
            events_more: 0,
            summary,
        }
    }
}

/// What the Inbox says besides its rows: pushed whole whenever any of it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Every proposal that needs you and every ask waiting, those left out included: the
    /// sidebar's amber count.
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
    /// Focus, while it is on: "6 held until 15:56". Absent, it is off, and every row shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusOn>,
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
    /// A row left the Inbox. Either it is in its final state (decided, deferred or hidden), and
    /// the card shown keeps it ("Sent at 11:24"); or newer rows moved it past
    /// [`MAX_INBOX_ROWS`] while it still needs you, and it leaves the
    /// list with no card keeping it.
    Removed { row: Box<ProposalBrief> },
    /// The needs-you count, the counts, what is behind or what is watched changed.
    Summary { summary: Summary },
    /// An agent asks something of you: add it.
    Ask { ask: Box<AskRow> },
    /// An ask left the Inbox, in its final state: answered, withdrawn or expired.
    AskRemoved { ask: Box<AskRow> },
    /// A needs-you event came or changed: add or replace it.
    Event { event: Box<NeedsYouEvent> },
    /// A needs-you event left the Inbox: dismissed or superseded.
    EventRemoved { event: Box<NeedsYouEvent> },
}

/// A push on `notifications`: one notice, shown as its `show` says. The daemon decides that
/// from Attention's notifications per kind, working hours and focus, and pushes nothing for
/// what focus holds or what quiet hours keep quiet; the app follows it.
/// `{"at": ..., "what": "sent", "proposal": {...}}`, `{"at": ..., "what": "asked", "ask":
/// {...}}` or `{"at": ..., "what": "behind", "bridge": ...}`: `what` tells them apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Notice {
    About {
        at: Timestamp,
        what: NoticeKind,
        /// The proposal as it is now: "Reply posted in #team-payments" is worded from it.
        proposal: Box<ProposalBrief>,
        #[serde(default, skip_serializing_if = "is_default")]
        show: Show,
    },
    /// "Allow a Splunk search? · Investigator is paused until you answer".
    Asked {
        at: Timestamp,
        what: AskedKind,
        ask: Box<AskRow>,
        #[serde(default, skip_serializing_if = "is_default")]
        show: Show,
    },
    /// A bridge fell behind, or recovered: "Splunk is behind", "Splunk caught up".
    Health {
        at: Timestamp,
        what: HealthKind,
        bridge: BridgeId,
        /// The scope; `None` for the bridge as a whole.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<ScopeId>,
        /// How it is behind; for `recovered`, how it was.
        lag: Lag,
        #[serde(default, skip_serializing_if = "is_default")]
        show: Show,
    },
}

impl Notice {
    /// A notice about a proposal, shown as a banner.
    pub fn about(what: NoticeKind, at: Timestamp, proposal: ProposalBrief) -> Self {
        Self::About {
            at,
            what,
            proposal: Box::new(proposal),
            show: Show::Banner,
        }
    }

    /// A notice that an agent asks something of you, shown as a banner.
    pub fn asked(at: Timestamp, ask: AskRow) -> Self {
        Self::Asked {
            at,
            what: AskedKind::Asked,
            ask: Box::new(ask),
            show: Show::Banner,
        }
    }

    pub fn at(&self) -> Timestamp {
        match self {
            Self::About { at, .. } | Self::Asked { at, .. } | Self::Health { at, .. } => *at,
        }
    }

    /// How it is shown.
    pub fn show(&self) -> Show {
        match self {
            Self::About { show, .. } | Self::Asked { show, .. } | Self::Health { show, .. } => {
                *show
            }
        }
    }

    /// The same notice, shown as `to`.
    pub fn shown(mut self, to: Show) -> Self {
        match &mut self {
            Self::About { show, .. } | Self::Asked { show, .. } | Self::Health { show, .. } => {
                *show = to;
            }
        }
        self
    }
}

/// A bridge health notice's `what`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthKind {
    /// It is behind now (DESIGN, Source health).
    Behind,
    /// It caught up.
    Recovered,
}

/// An ask's notice's `what`: always `asked`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskedKind {
    Asked,
}

/// A proposal's notice's `what`.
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
