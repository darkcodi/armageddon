//! A search for the person's work in stored events, and the drafts that it leaves to review.
//! Drafts are only that: until the person confirms them, no workstream, link, guideline or Lead
//! turn comes of them, and the events stay as they are.
use crate::domain::{Event, Id, LeadSession, Proposal, State, Status, Task, Time};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod edit;
#[cfg(test)]
pub(crate) mod tests;
pub use edit::{By, REQUEST, TALK, same_text, title};

/// One run, with its drafts, the talk about them and what can be undone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Discovery {
    pub id: Id,
    /// Goes up with every change to the drafts, whoever makes it. An edit names the one that it
    /// was made for. Talk alone doesn't move it.
    pub revision: u64,
    pub at: Time,
    pub purpose: Purpose,
    /// What to look for, in the person's words. Empty for all of their work.
    pub request: String,
    /// Another agent wrote the request for them, in a chat. So it is no word of theirs.
    pub by_agent: bool,
    /// The connections that it looks at. Empty for all.
    pub sources: Vec<Id>,
    /// The period that it looks at, for this run only.
    pub from: Time,
    pub to: Time,
    /// The last workspace sequence that it looks at, so that its events stay the same ones.
    pub through: Id,
    /// Events that lookups have brought for this review, sorted. They belong to it whatever their
    /// time is, and however late they came.
    pub extra: Vec<Id>,
    pub stage: Stage,
    /// What the search has found so far. Real numbers only.
    pub found: Found,
    /// What it couldn't look at: gaps in an import, a limit, a refused lookup.
    pub missing: Vec<String>,
    pub drafts: Vec<Draft>,
    pub rules: Vec<Rule>,
    pub talk: Vec<Remark>,
    pub undo: Vec<Edit>,
    /// The texts of guidelines that the person dismissed. They aren't offered again here.
    pub declined: Vec<String>,
    /// References that were followed already in the stored events, in the bridges' own form, and
    /// lookups that a service was asked for, such as `thread connection-3 slack:msg:C1:17…`. Only
    /// those since the present search or request began.
    pub explored: Vec<String>,
    /// What the searches here have found, for the Sorting Hat to make drafts of.
    pub candidates: Vec<Candidate>,
    /// The workspace sequence and the time when the present search or request began. The limits for
    /// lookups count from there.
    pub began: (Id, Time),
    /// Turns that failed, were stopped or were cut off by a restart. `RetryReview` repeats them.
    /// The person can also ask for something else and leave them behind.
    pub unfinished: Vec<Id>,
    pub session: Option<LeadSession>,
    /// What came of it, once confirmed.
    pub done: Option<Totals>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    /// All of the person's work in the period.
    #[default]
    Work,
    /// What belongs to one thing they described, maybe for a workstream that exists. A chat
    /// shows it as a card: that of the workstream, or else of the Sorting Hat.
    Related(Option<Id>),
}

/// How far the search is. It is `Searching` from the start of a new search until its drafts are
/// there, also while it waits for lookups. When the person then asks for changes, it stays
/// `Ready`, and [`State::review_busy`] tells whether the Sorting Hat is at work on them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    #[default]
    Searching,
    Ready,
    /// The last search or request ended early, and why. Drafts that it left are still good, and
    /// `RetryReview` goes on from there.
    Failed(String),
    Confirmed,
    /// Closed without saving anything.
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    /// How many events were looked at.
    pub events: usize,
    pub changes: usize,
    pub messages: usize,
    pub tickets: usize,
    pub alerts: usize,
    /// The events are read, and the agent now connects them.
    pub connecting: bool,
}

/// A workstream to be, or additions to one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub id: Id,
    /// The revision of the review that last changed this draft, so it never comes back.
    pub revision: u64,
    pub title: String,
    pub goal: Goal,
    pub selected: bool,
    pub activity: Activity,
    /// What the estimate rests on, such as an open review.
    pub why: String,
    /// What this is about and where it stands, for the person.
    pub summary: String,
    /// The timeline, decisions, attempts, state and open questions, for the Lead.
    pub briefing: String,
    pub evidence: Vec<Evidence>,
    /// The events of its suggestion that it has listed at some time. What was taken out of the
    /// draft since doesn't come back when the suggestion changes.
    pub offered: Vec<Id>,
    /// The last edit changed it.
    pub fresh: bool,
}

/// Where the events of a draft go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Goal {
    #[default]
    New,
    Stream(Id),
    /// An open suggestion of the Sorting Hat, at this revision. It becomes the workstream.
    Proposal(Id, u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Activity {
    Ongoing,
    #[default]
    Uncertain,
    Inactive,
    Completed,
}

/// Why an event belongs to a draft.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Evidence {
    pub event: Id,
    /// The event as it was then. Another one is looked at again before anything is linked.
    pub revision: u64,
    pub reason: String,
    /// A direct link, a shared ticket or the same thread. Anything else is only possible, and
    /// starts out left out.
    pub sure: bool,
    pub included: bool,
    /// The workstreams that have it now.
    pub links: Vec<Id>,
    /// The person has agreed to take it out of those.
    pub moves: bool,
    /// The service has deleted it, or its bridge was removed. When that happens during a review
    /// it is left out, until the person takes it in again. A deleted one stays out.
    pub gone: bool,
}

/// A guideline for the Sorting Hat that a correction suggests.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub id: Id,
    pub revision: u64,
    pub name: String,
    pub text: String,
    pub example: String,
    /// The saved guideline that it changes, at this revision.
    pub guideline: Option<(Id, u64)>,
    /// How it read before: the saved guideline, or this draft before its last change.
    pub before: String,
    /// What it contradicts, for the person to settle.
    pub conflict: String,
    pub selected: bool,
    pub fresh: bool,
}

/// One line of the talk about the drafts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Remark {
    pub at: Time,
    /// Whether the person wrote it. The Sorting Hat wrote the others.
    pub mine: bool,
    pub text: String,
}

/// What an edit has changed, as it was before.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Edit {
    /// All drafts that there were, in their order.
    pub order: Vec<Id>,
    /// Those of them that it changed or took away.
    pub drafts: Vec<Draft>,
    pub rules: Vec<Rule>,
}

/// What a confirmation has saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub created: usize,
    /// Existing workstreams that got more events.
    pub extended: usize,
    pub guidelines: usize,
    pub linked: usize,
}

/// One change to the drafts. The person's controls and the Sorting Hat make the same ones, and
/// all that come together are undone together.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Select {
        draft: Id,
        on: bool,
    },
    Rename {
        draft: Id,
        title: String,
    },
    Remove {
        draft: Id,
    },
    /// Take an event into its draft, or leave it out.
    Include {
        draft: Id,
        event: Id,
        on: bool,
    },
    /// Agree to take an event out of the workstreams that have it.
    AllowMove {
        draft: Id,
        event: Id,
        on: bool,
    },
    /// Where a draft's events go.
    Aim {
        draft: Id,
        goal: Goal,
    },
    /// Put events of other drafts, or new ones, into this draft.
    Add {
        draft: Id,
        events: Vec<Reason>,
    },
    /// Take events out of a draft for good.
    Drop {
        draft: Id,
        events: Vec<Id>,
    },
    Create {
        draft: Box<Draft>,
        events: Vec<Reason>,
    },
    /// Say more about a draft: its state, summary or briefing. None leaves a part as it is.
    Describe {
        draft: Id,
        activity: Option<(Activity, String)>,
        summary: Option<String>,
        briefing: Option<String>,
    },
    Merge {
        into: Id,
        from: Vec<Id>,
        title: Option<String>,
    },
    /// Move some of a draft's events into new ones. What isn't named stays.
    Split {
        draft: Id,
        parts: Vec<Part>,
    },
    SelectRule {
        rule: Id,
        on: bool,
    },
    /// Suggest a guideline, or change one that was suggested (`id`).
    Suggest {
        rule: Box<Rule>,
    },
    DropRule {
        rule: Id,
    },
}

/// Events that a search has found to belong together.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// Its number in this review.
    pub id: Id,
    pub events: Vec<Reason>,
}

/// An event with why it belongs somewhere.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reason {
    pub event: Id,
    pub why: String,
    pub sure: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub title: String,
    pub events: Vec<Reason>,
}

impl Discovery {
    /// Whether an event is one of those that this run looks at.
    pub fn covers(&self, e: &Event) -> bool {
        self.extra.binary_search(&e.id).is_ok()
            || e.id <= self.through
                && self.looks_at(e.connection)
                && self.from <= e.data.at
                && e.data.at < self.to
    }
    /// Whether a connection is one of those that the person has chosen.
    pub fn looks_at(&self, connection: Id) -> bool {
        self.sources.is_empty() || self.sources.contains(&connection)
    }
    pub fn open(&self) -> bool {
        !matches!(self.stage, Stage::Confirmed | Stage::Closed)
    }
    pub fn draft(&self, id: Id) -> Option<&Draft> {
        self.drafts.iter().find(|d| d.id == id)
    }
}

impl State {
    /// The turn that works on a review now, or is about to. Its status says what it does.
    pub fn review_turn(&self, id: Id) -> Option<&Task> {
        let ended = |t: &Task| {
            matches!(
                t.status.as_str(),
                "Completed" | "Failed" | "Stopped" | "Interrupted"
            )
        };
        let mut tasks = self.tasks.iter();
        tasks.find(|t| t.review == Some(id) && !ended(t))
    }
    /// Whether the Sorting Hat is at work on a review: a turn runs or waits for its start, or a
    /// lookup isn't answered yet. That is what shows progress, whatever the stage is.
    pub fn review_busy(&self, id: Id) -> bool {
        self.review_turn(id).is_some() || !self.review_lookups(id).is_empty()
    }
    /// The lookups for a review that wait for the person, oldest first. They are ordinary cards,
    /// also on the Proposals page, and `Command::Decide` answers them.
    pub fn review_reads(&self, id: Id) -> Vec<&Proposal> {
        let mut open = self.review_lookups(id);
        open.retain(|p| p.status == Status::Pending);
        open
    }
    /// The lookups for a review that aren't answered yet. Nobody waits for those of a turn that
    /// was stopped.
    pub(crate) fn review_lookups(&self, id: Id) -> Vec<&Proposal> {
        let turns = self.tasks.iter().rev();
        let turns = turns.filter(|t| t.review == Some(id) && t.status != "Stopped");
        let turns: BTreeSet<Id> = turns.map(|t| t.id).collect();
        if turns.is_empty() {
            return vec![];
        }
        let open = self.proposals.iter().filter(|p| {
            matches!(p.change, crate::domain::Change::Read(_))
                && matches!(p.status, Status::Pending | Status::Sending)
                && p.requester.is_some_and(|t| turns.contains(&t))
        });
        open.collect()
    }
    /// The review that a lookup is for.
    pub fn review_of(&self, p: &Proposal) -> Option<Id> {
        let turn = self.tasks.iter().find(|t| Some(t.id) == p.requester)?;
        turn.review
    }
}
