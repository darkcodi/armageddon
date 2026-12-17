//! The briefings, morning and end of day (plan §4 M5): built from the counts and lists the
//! daemon holds, with no model, and shown as a sheet.
//!
//! **When one is due.** On a working day ([`WorkingHours::days`]) alone, from its time until
//! the next briefing's time or midnight, whichever comes first, if its switch is on and it
//! hasn't been seen. The app shows it the first time it is open while one is due. Saturday has
//! none, and Monday's morning covers the weekend. If a daylight saving jump moves both
//! enabled briefings to the same instant, only the end of day is due that day.
//!
//! **Since.**
//! - The morning's: the person's last `operate` or `decide` call from the app before the day
//!   began (local midnight), so "Since 18:10 yesterday", or on Monday "Since Friday 18:10".
//!   An agent's or `armctl`'s calls don't count. With none, the previous working day's end of
//!   working hours.
//! - The end of day's: that day's morning briefing's time when it was on ("Since 08:45"), or
//!   else the start of working hours.
//!
//! A briefing is built when it is asked for, so its counts are those of that moment; `at` is
//! its time.
//!
//! [`WorkingHours::days`]: super::attention::WorkingHours::days

use serde::{Deserialize, Serialize};

use crate::ids::{BridgeId, ScopeId};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;

use super::agents::asks::AskRow;
use super::events::FoundEvent;
use super::proposals::{AgentRole, ProposalBrief, Watch};
use super::workstreams::{Commitment, WorkstreamTitle};

/// The most rows of each of a briefing's lists; past it they are counted in `more`.
pub const MAX_BRIEFING_ROWS: usize = 100;

/// Which briefing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BriefingKind {
    /// "While you were away".
    Morning,
    /// "End of day".
    EndOfDay,
}

/// `briefings.get`: the briefing of `kind` that is due, or else the last one that was. Built
/// now. `not_found` when there has never been one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetBriefing {
    pub kind: BriefingKind,
}

/// `briefings.seen`: the briefing of `kind` at `at` was shown, and the person went on (*Start*,
/// *Close*). Saying it again, or of a briefing that isn't the one due, changes nothing, so a
/// sheet left open can't mark a newer briefing seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenBriefing {
    pub kind: BriefingKind,
    pub at: Timestamp,
}

/// The `briefings` topic's snapshot, and each push, whole: the briefing due, if one is. Pushed
/// when one comes due, when it is seen, and when Attention's settings change it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefingsDue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<DueBriefing>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DueBriefing {
    pub kind: BriefingKind,
    pub at: Timestamp,
}

/// A list and how many it left out: its figure is all of them, `rows.len() + more`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(serialize = "T: Serialize", deserialize = "T: Deserialize<'de>"))]
pub struct Listed<T> {
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub rows: Vec<T>,
    /// The number left out, capped at [`u32::MAX`].
    #[serde(default, skip_serializing_if = "is_default")]
    pub more: u32,
}

impl<T> Default for Listed<T> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            more: 0,
        }
    }
}

impl<T> Listed<T> {
    /// Every one, those left out included.
    pub fn total(&self) -> u64 {
        self.rows.len() as u64 + u64::from(self.more)
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.more == 0
    }
}

/// `briefings.get`'s answer. The morning's figures are `needs_you`, `new_events` and `gaps`;
/// the end of day's `done`, `waiting_on` and `promises`. A list a briefing doesn't have is
/// empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Briefing {
    pub kind: BriefingKind,
    /// Its time: "Tuesday 15 December · 08:45".
    pub at: Timestamp,
    /// "Since 18:10 yesterday": see the module's doc.
    pub since: Timestamp,
    /// The morning's: what needs you now, those held by focus too, newest first.
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub needs_you: Listed<NeedsYou>,
    /// The morning's: events that came since.
    #[serde(default, skip_serializing_if = "is_default")]
    pub new_events: u32,
    /// The morning's: what happened in your workstreams since, oldest first.
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub changed: Listed<Changed>,
    /// Your promises: the morning's those overdue, due today and due tomorrow; the end of
    /// day's those due tomorrow. Soonest first.
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub promises: Listed<Promise>,
    /// What you wait on others for, the longest waiting first.
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub waiting_on: Listed<Waiting>,
    /// The morning's: time a source wasn't covered since, oldest first.
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub gaps: Listed<Gap>,
    /// The end of day's: what was sent since, oldest first. The app shows four and "2 more".
    #[serde(default, skip_serializing_if = "Listed::is_empty")]
    pub done: Listed<ProposalBrief>,
}

/// A row of *Needs you*: "Reply to Dana about PAY-42 · she asked at 18:20" is a proposal's
/// [`Cause`](super::proposals::Cause). `{"type": "proposal", "proposal": {...}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NeedsYou {
    Proposal { proposal: Box<ProposalBrief> },
    Ask { ask: Box<AskRow> },
}

/// "Pipeline failed on pay/api!120 · Coder is on it · 02:14".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    pub workstream: WorkstreamTitle,
    /// Without `raw`.
    pub event: FoundEvent,
    /// An agent running in that workstream now: "Coder is on it".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentRole>,
}

/// "Dana: !123 merged by Wed 16 Dec · Tomorrow".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Promise {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    pub commitment: Commitment,
}

/// "Sam · second approval on pay/api!123 · Since 08:40": a watch of one of your workstreams
/// that waits on someone (its `by`), since it was made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    pub workstream: WorkstreamTitle,
    pub watch: Watch,
}

/// "Splunk missed 40 min overnight · 02:10 to 02:50": coverage's gap (SPEC §11.3) within the
/// briefing's time. Time a source wasn't watched by your choice (its bridge turned off, its
/// scope no longer declared: Activity's `unwatched`) is no gap: a bridge you turned off
/// overnight never reads "Slack missed 10 h".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub bridge: BridgeId,
    /// The scope; `None` for the bridge as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    pub from: Timestamp,
    pub to: Timestamp,
}
