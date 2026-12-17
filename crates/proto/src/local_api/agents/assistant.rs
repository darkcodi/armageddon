//! The Ask panel (M7). A single persistent assistant uses the usual session
//! snapshot, numbered transcript, streaming replacements and Stop. Only
//! `agents.ask` submits a turn, including follow-ups. Generic Message and
//! Open live must refuse this role when the assistant is enabled.
//!
//! Resolve context and verify citations against local facts. The request
//! supplies neither evidence nor tool permissions. No turn approves anything.
//! The transcript owns the person's and assistant's words. These details
//! attach to exact entries and never turn free text into a navigation target.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _, ser::Error as _};

use super::transcript::{Entry, EntryWhat, MAX_MESSAGE_CHARS, MAX_WORDS_CHARS, SESSION_ENTRIES};
use crate::error::Problem;
use crate::local_api::bounds::{MAX_PAGE_BYTES, json_len, too_long};
use crate::local_api::proposals::done;
use crate::local_api::workstreams::not_empty;
use crate::local_api::{ProposalId, SessionId, WorkstreamId};
use crate::{BridgeId, EventId, OpaqueId};

pub const MAX_QUESTION_CHARS: usize = MAX_MESSAGE_CHARS;
pub const MAX_ASK_ENTRIES: usize = SESSION_ENTRIES as usize;
pub const MAX_CITATIONS: usize = 20;
pub const MAX_STEPS: usize = 5;
pub const MAX_STEP_CHARS: usize = 2_000;
pub const MAX_ASK_DETAILS_BYTES: usize = MAX_PAGE_BYTES;

/// `agents.assistant` (Read). Looking up the assistant never starts it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAssistant {}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assistant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// `agents.ask` (Decide). Match the key against the exact typed request
/// *before* checking the current session or sources. An identical replay
/// returns the original receipt, even for the first turn after creation.
/// Changed input under a used key conflicts. For a fresh key, atomically
/// check the expected session and selection, persist the turn and receipt
/// and only then drive the assistant. A stale identity or revision conflicts.
/// A lost reply is never an invitation to submit again under a new key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub key: OpaqueId,
    /// Absent means the person saw no assistant yet. Never a wildcard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_session: Option<SessionId>,
    pub turn: AskTurn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "turn", rename_all = "snake_case")]
pub enum AskTurn {
    Question {
        text: String,
        selection: AskSelection,
    },
    Walkthrough {
        proposal: ProposalId,
        revision: u32,
    },
}

/// Each question names its selection, including an explicit `none`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "selection", rename_all = "snake_case")]
pub enum AskSelection {
    None,
    Workstream { id: WorkstreamId },
    Proposal { id: ProposalId, revision: u32 },
}

impl Ask {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        not_empty(&mut problems, "key", self.key.as_str());
        match &self.turn {
            AskTurn::Question { text, selection } => {
                not_empty(&mut problems, "turn.text", text);
                too_long(&mut problems, "turn.text", text, MAX_QUESTION_CHARS);
                if matches!(selection, AskSelection::Proposal { revision: 0, .. }) {
                    problems.push(Problem::new("turn.selection.revision", "starts at 1"));
                }
            }
            AskTurn::Walkthrough { revision: 0, .. } => {
                problems.push(Problem::new("turn.revision", "starts at 1"))
            }
            AskTurn::Walkthrough { .. } => {}
        }
        done(problems)
    }
}

/// The exact stored You entry, including its original number and timestamp.
/// Never synthesize this from the newest entry or the current session head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskReceipt {
    pub session: SessionId,
    #[serde(deserialize_with = "you_entry", serialize_with = "write_entry")]
    pub entry: Entry,
}

fn check_entry(entry: &Entry) -> Result<(), &'static str> {
    if let EntryWhat::You { text } = &entry.what
        && entry.n > 0
        && !text.trim().is_empty()
        && text.chars().nth(MAX_MESSAGE_CHARS).is_none()
    {
        return Ok(());
    }
    Err("expected a numbered You entry")
}

fn write_entry<S: Serializer>(entry: &Entry, s: S) -> Result<S::Ok, S::Error> {
    check_entry(entry).map_err(S::Error::custom)?;
    entry.serialize(s)
}

fn you_entry<'de, D: Deserializer<'de>>(d: D) -> Result<Entry, D::Error> {
    let entry = Entry::deserialize(d).map_err(|_| D::Error::custom("invalid assistant receipt"))?;
    check_entry(&entry).map_err(D::Error::custom)?;
    Ok(entry)
}

/// `agents.ask_details` (Read). Request only the entries on the page in view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAskDetails {
    pub session: SessionId,
    pub entries: Vec<u64>,
}

impl GetAskDetails {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        if !(1..=MAX_ASK_ENTRIES).contains(&self.entries.len()) {
            return Err(vec![Problem::new(
                "entries",
                format!("1 to {MAX_ASK_ENTRIES} entries"),
            )]);
        }
        let mut problems = Vec::new();
        for (i, n) in self.entries.iter().enumerate() {
            if *n == 0 {
                problems.push(Problem::new(format!("entries[{i}]"), "starts at 1"));
            } else if self.entries[..i].contains(n) {
                problems.push(Problem::new(format!("entries[{i}]"), "duplicate entry"));
            }
        }
        done(problems)
    }
}

/// One detail at most per requested number. Entries without metadata,
/// including unfinished words, have no row. Fetch again on completion or
/// after a fresh snapshot. Discard a reply from a superseded session/page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskDetails {
    pub session: SessionId,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_details",
        serialize_with = "write_details"
    )]
    pub details: Vec<AskDetail>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "detail", rename_all = "snake_case")]
pub enum AskDetail {
    /// You entry with the question as written.
    Question { n: u64, selection: AskSelection },
    /// You entry for the deliberate Walk me through action.
    Walkthrough {
        n: u64,
        proposal: ProposalId,
        revision: u32,
    },
    /// Final Words entry. The originating You entry may be on an older page.
    Answer {
        n: u64,
        question_n: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        citations: Vec<AskCitation>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        steps: Vec<WalkthroughStep>,
    },
}

/// A verified local target. Recheck identity and revision when opening it.
/// A missing target stays unavailable. Never substitute a row by its label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "citation", rename_all = "snake_case")]
pub enum AskCitation {
    Proposal {
        id: ProposalId,
        revision: u32,
    },
    Workstream {
        id: WorkstreamId,
    },
    Event {
        bridge: BridgeId,
        id: EventId,
        revision: u32,
    },
}

/// Half-open Unicode scalar offsets into the answer's final Words entry.
/// The app supplies the heading from the kind. Check against the actual
/// entry before display, never slice a UTF-8 string at these offsets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughStep {
    pub kind: StepKind,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    MrChanges,
    BeforeAndAfter,
    Problem,
    Discovery,
    WhyPost,
    Summary,
    Evidence,
    Reason,
}

impl StepKind {
    /// A review comment uses all five steps in BRIEF §7.1.3 order.
    pub const REVIEW: [Self; MAX_STEPS] = [
        Self::MrChanges,
        Self::BeforeAndAfter,
        Self::Problem,
        Self::Discovery,
        Self::WhyPost,
    ];
    /// Other kinds use an ordered subset.
    pub const SIMPLE: [Self; 3] = [Self::Summary, Self::Evidence, Self::Reason];
}

impl AskDetail {
    pub fn n(&self) -> u64 {
        match self {
            Self::Question { n, .. } | Self::Walkthrough { n, .. } | Self::Answer { n, .. } => *n,
        }
    }

    /// Validate metadata against the exact stored entry before attaching it.
    pub fn matches_entry(&self, entry: &Entry) -> bool {
        if entry.n != self.n() || !self.valid() {
            return false;
        }
        match (self, &entry.what) {
            (Self::Question { .. } | Self::Walkthrough { .. }, EntryWhat::You { .. }) => true,
            (Self::Answer { steps, .. }, EntryWhat::Words { text }) => steps
                .last()
                .is_none_or(|last| last.end <= text.chars().count()),
            _ => false,
        }
    }

    fn valid(&self) -> bool {
        if self.n() == 0 {
            return false;
        }
        match self {
            Self::Question { selection, .. } => {
                !matches!(selection, AskSelection::Proposal { revision: 0, .. })
            }
            Self::Walkthrough { revision, .. } => *revision > 0,
            Self::Answer {
                n,
                question_n,
                citations,
                steps,
            } => {
                *question_n > 0
                    && question_n < n
                    && citations.len() <= MAX_CITATIONS
                    && citations.iter().enumerate().all(|(i, c)| {
                        !matches!(
                            c,
                            AskCitation::Proposal { revision: 0, .. }
                                | AskCitation::Event { revision: 0, .. }
                        ) && !citations[..i].contains(c)
                    })
                    && valid_steps(steps)
            }
        }
    }
}

fn valid_steps(steps: &[WalkthroughStep]) -> bool {
    if steps.len() > MAX_STEPS {
        return false;
    }
    let mut simple = StepKind::SIMPLE.into_iter();
    if !steps.iter().map(|s| s.kind).eq(StepKind::REVIEW)
        && !steps.iter().all(|s| simple.any(|kind| kind == s.kind))
    {
        return false;
    }
    let mut previous_end = 0;
    for step in steps {
        if step.start < previous_end
            || step.start >= step.end
            || step.end > MAX_WORDS_CHARS
            || step.end - step.start > MAX_STEP_CHARS
        {
            return false;
        }
        previous_end = step.end;
    }
    true
}

fn write_details<S: Serializer>(details: &[AskDetail], s: S) -> Result<S::Ok, S::Error> {
    check_details(details).map_err(S::Error::custom)?;
    details.serialize(s)
}

fn read_details<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AskDetail>, D::Error> {
    let details = Vec::<AskDetail>::deserialize(d)
        .map_err(|_| D::Error::custom("invalid assistant details"))?;
    check_details(&details).map_err(D::Error::custom)?;
    Ok(details)
}

fn check_details(details: &[AskDetail]) -> Result<(), &'static str> {
    if details.len() > MAX_ASK_ENTRIES {
        return Err("too many assistant details");
    }
    for (i, row) in details.iter().enumerate() {
        if !row.valid() || details[..i].iter().any(|other| other.n() == row.n()) {
            return Err("invalid or repeated assistant detail");
        }
        if let AskDetail::Answer {
            question_n, steps, ..
        } = row
        {
            for other in details {
                match other {
                    AskDetail::Answer {
                        n, question_n: q, ..
                    } if q == question_n && *n != row.n() => return Err("repeated answer"),
                    AskDetail::Answer { n, .. } if n == question_n => {
                        return Err("answer must follow a You entry");
                    }
                    AskDetail::Question { n, .. } if n == question_n && !steps.is_empty() => {
                        return Err("unexpected walkthrough steps");
                    }
                    AskDetail::Walkthrough { n, .. } if n == question_n && steps.is_empty() => {
                        return Err("missing walkthrough steps");
                    }
                    _ => {}
                }
            }
        }
    }
    // Reserve the envelope (one fixed-size session ID and the field names).
    if json_len(details) > MAX_ASK_DETAILS_BYTES - 128 {
        return Err("assistant details exceed the page budget");
    }
    Ok(())
}

impl AskDetails {
    /// Check the session and requested subset too. A question on another
    /// page need not be returned with its answer.
    pub fn check_for(&self, request: &GetAskDetails) -> Result<(), &'static str> {
        if self.session != request.session || request.check().is_err() {
            return Err("wrong assistant session or invalid request");
        }
        check_details(&self.details)?;
        if self
            .details
            .iter()
            .any(|row| !request.entries.contains(&row.n()))
        {
            return Err("unrequested assistant detail");
        }
        Ok(())
    }
}
