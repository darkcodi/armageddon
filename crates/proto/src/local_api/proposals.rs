//! Proposals: what the Inbox asks you to decide (plan §3.4, M4).
//!
//! A proposal is an **action** for a bridge to perform once you approve it, or a **suggestion**
//! the daemon runs itself and that sends nothing ("Start a workstream for PAY-57?").
//!
//! - Rows carry a [`ProposalBrief`]: the facts a row and a card's title are worded from. Its
//!   payload is a [`gist`](super::bounds::gist), cut to fit a row. A brief never approves
//!   anything.
//! - [`proposals.get`](GetProposal) answers the whole [`Proposal`]: the payload exactly as it
//!   would be sent, its preconditions and [`PayloadHash`], the [`Packet`], the preview's
//!   [`Context`] and the revisions. [`Proposal::fit`](super::bounds) brings it within
//!   [`MAX_PROPOSAL_BYTES`](super::bounds::MAX_PROPOSAL_BYTES).
//!
//! **Approving binds what is on screen.** Each revision carries its preconditions, fixed when the
//! revision is made from what it was based on, and only those the bridge declares for the kind:
//! `not_replied_since` is the answered message's time, `change_head_sha` the head seen,
//! `ticket_status` the status seen, `exists` is `true`. The app hashes the kind, the payload it
//! shows and those preconditions with [`PayloadHash::of`], and sends `{revision, payload_hash}`;
//! it never sends preconditions. The daemon refuses with `conflict` if either differs from the
//! current revision. An edit keeps its base revision's preconditions, so an edit that changes the
//! payload's target fails closed at the bridge (`precondition_failed`, then
//! [`ProposalState::NotSent`]), never against the wrong object.
//!
//! The daemon checks [`check_preview_fields`] when making a revision and before approving a
//! stored one. An unknown standard field is `invalid_params` under `payload` (in a group,
//! `items[i].payload`). A countdown for such an old revision returns to pending when due.
//!
//! **Nothing approves a suggestion into a send.** `approve`, `edit_and_approve` and
//! `approve_group` on a suggestion are `invalid_params` at `id` (`items[i].id` in a group), and
//! so is `suggestions.accept` on an action.
//!
//! **Retries.** No method sends a key twice: trying again after `failed`, `expired` or a `No` to
//! *Did it post?* is a new approval with a new key (I2).

use std::collections::HashSet;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::actions::{Preconditions, Receipt};
use crate::error::{ErrorDetail, Problem};
use crate::events::{Actor, Location};
use crate::ids::{BridgeId, EventId, IdempotencyKey, Link, Ref};
use crate::jcs::{JcsError, PayloadHash};
use crate::limits::MAX_CALL_BODY_BYTES;
use crate::requests::{ChangeDiffResult, ObjectResult};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;
use crate::vocab::{ActionKind, EventKind, PreconditionName};

use super::attention::BreakThrough;
use super::autonomy::AutonomyRevision;
use super::bounds::{MAX_LABEL_CHARS, json_len, too_long};
use super::events::FoundEvent;
use super::ids::{
    Cursor, ModelName, PlaybookId, ProposalId, RuleId, SessionId, WatchId, WorkstreamId,
};
use super::playbooks::PlaybookAutonomy;
use super::rules::{FindingCategory, NewRule};
use super::workstreams::WorkstreamTitle;

mod preview;
mod push;
pub use preview::check_preview_fields;
pub use push::*;

/// A packet's `why_now`, in characters: the agents' own bound for it. At least one.
pub const MAX_WHY_NOW_CHARS: usize = 200;
/// A packet's `summary`, `risk`, each alternative and each claim, in characters.
pub const MAX_PACKET_TEXT_CHARS: usize = 2_000;
pub const MAX_SOURCES: usize = 20;
pub const MAX_CLAIMS: usize = 20;
pub const MAX_ALTERNATIVES: usize = 5;
/// Events in a proposal's context: the thread, the message reacted to.
pub const MAX_CONTEXT_EVENTS: usize = 30;
/// Objects in a proposal's context: the ticket, the MR.
pub const MAX_CONTEXT_OBJECTS: usize = 5;
pub const MAX_CHARTS: usize = 4;
pub const MAX_CHART_POINTS: usize = 2_000;
pub const MAX_CHART_MARKS: usize = 20;
/// The newest revisions a proposal carries; older ones are counted in `revisions_more`.
pub const MAX_REVISIONS_SHOWN: usize = 20;
/// A proposal's payload as compact JSON: it must fit the body the daemon sends the bridge.
pub const MAX_PAYLOAD_BYTES: usize = MAX_CALL_BODY_BYTES - 64 * 1024;
/// A reject's reason, in characters: the person's.
pub const MAX_REASON_CHARS: usize = 500;
/// Feedback, in characters: the person's.
pub const MAX_FEEDBACK_CHARS: usize = 2_000;
/// The most proposals in one `approve_group` or `approve_workstream` call.
pub const MAX_GROUP: usize = 50;
/// The event kinds one watch waits for.
pub const MAX_WATCH_KINDS: usize = 20;
/// A page unless asked for another number, and the most a page gives.
pub const PAGE: u32 = 50;
pub const MAX_PAGE: u32 = 200;

/// Playbook attribution carried on proposals, sessions, and activity items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookRef {
    pub id: PlaybookId,
    pub name: String,
}

/// Where a proposal originated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOrigin {
    Playbook,
    Proactive,
    UserChat,
    #[default]
    System,
}

/// The page size asked for, within 1 to [`MAX_PAGE`]; [`PAGE`] when `None`.
pub fn page_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(PAGE).clamp(1, MAX_PAGE)
}

/// What a row shows of a proposal, and what a card's title is worded from.
///
/// Titles are the app's words over these facts: "Reply to Dana" is the kind and `about`; "Post in
/// #checkout-oncall" is `place`; "Move PAY-42 to In Review" is `place` and the gist's
/// `to_status`; "Comment on src/client.rs:118" is the gist's `position`; an unknown kind is the
/// bridge's own action label from its hello.
///
/// [`ProposalBrief::fit`](super::bounds) cuts its texts to their bounds, so a brief is at most
/// [`MAX_BRIEF_BYTES`](super::bounds::MAX_BRIEF_BYTES).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposalBrief {
    pub id: ProposalId,
    /// The workstream it belongs to; `None` for a loose one (a reaction, a suggestion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    pub created_at: Timestamp,
    pub what: What,
    /// Whom it answers or acts on: Dana for a reply, Priya for a reaction, the assignee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<Actor>,
    /// Where it lands: a channel, a ticket, an MR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Location>,
    /// Why it is here, as facts: the row's quiet line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    /// The packet's `why_now`: agent text, shown as such where no [`Cause`] says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_now: Option<String>,
    pub state: ProposalState,
    /// It waits for you: amber (I6). [`ProposalState::needs_you`] says which states do.
    #[serde(default, skip_serializing_if = "is_default")]
    pub needs_you: bool,
    /// The break-through rule it matches, if any: shown during focus, "Broke through focus".
    /// Set whether focus is on or not ([`FocusOn`](super::attention::FocusOn)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breaks_through: Option<BreakThrough>,
    /// The playbook that triggered this proposal, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<PlaybookRef>,
    /// Where this proposal came from.
    #[serde(default, skip_serializing_if = "is_default")]
    pub origin: ProposalOrigin,
}

/// An action, or a suggestion. `{"type": "action", ...}` or `{"type": "suggestion", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum What {
    /// For a bridge to perform once approved.
    Action(ActionBrief),
    /// The daemon runs it itself; nothing leaves this machine. It has no bridge, payload,
    /// preconditions, hash or revisions, so nothing can approve it into a send: it is accepted
    /// with `suggestions.accept` and declined with `proposals.dismiss`.
    Suggestion(Suggestion),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionBrief {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    /// The current revision: 1, then one more for each edit.
    pub revision: u32,
    /// The payload, cut to fit a row ([`gist`](super::bounds::gist)).
    pub gist: Value,
    /// Something of the payload was cut.
    #[serde(default, skip_serializing_if = "is_default")]
    pub gist_cut: bool,
}

/// Maximum events proposed for unlinking in one `workstream.unlink_events` suggestion.
pub const MAX_UNLINK_EVENTS: usize = 20;

/// One event proposed for unlinking from a workstream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkEvent {
    pub bridge: BridgeId,
    pub event_id: EventId,
    /// Daemon-derived human summary of the event, bounded to [`MAX_LABEL_CHARS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// When the event occurred, populated from the stored event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<Timestamp>,
}

/// What a suggestion would do. `{"suggestion": "subagent.launch", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "suggestion")]
pub enum Suggestion {
    /// Propose launching a subagent inside the workstream.
    #[serde(rename = "subagent.launch")]
    SubagentLaunch {
        title: String,
        task: String,
        capability: SubagentCapability,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelName>,
        why: String,
    },
    /// Propose granting a local write folder to the workstream.
    #[serde(rename = "workstream.add_folder")]
    WorkstreamAddFolder { path: String, reason: String },
    /// Propose archiving the workstream once its work is complete.
    #[serde(rename = "workstream.archive")]
    WorkstreamArchive { reason: String },
    /// Propose unlinking unrelated events from the workstream.
    #[serde(rename = "workstream.unlink_events")]
    WorkstreamUnlinkEvents {
        events: Vec<UnlinkEvent>,
        reason: String,
    },
    /// Propose creating a new plain-English playbook.
    #[serde(rename = "playbook.create")]
    PlaybookCreate {
        name: String,
        prompt: String,
        autonomy: PlaybookAutonomy,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelName>,
        reason: String,
    },
    /// Propose updating an existing plain-English playbook.
    #[serde(rename = "playbook.update")]
    PlaybookUpdate {
        playbook_id: PlaybookId,
        name: String,
        prompt: String,
        autonomy: PlaybookAutonomy,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelName>,
        reason: String,
    },
    /// Propose adding a promise (commitment) to the workstream.
    #[serde(rename = "promise.add")]
    PromiseAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<Actor>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<Date>,
    },
    /// "Finish setting up Confluence": the bridge needs settings. Accepting opens them.
    #[serde(rename = "bridge.setup")]
    BridgeSetup { bridge: BridgeId },
    /// "Hide findings like these?" Accepting records exactly `rule` ([`rules`](super::rules)).
    #[serde(rename = "rule.add")]
    RuleAdd {
        /// Agent text: the kind of finding it would hide.
        name: String,
        /// How many like it you dismissed, and since when.
        dismissed: u32,
        since: Timestamp,
        /// What accepting adds. The daemon always sets it; a card without it can't be accepted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<NewRule>,
    },
}

/// Why a proposal is here, as facts the app words. `{"cause": "asked", ...}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub enum Cause {
    /// "Dana waiting 2 h".
    Asked { by: Actor, at: Timestamp },
    /// "Sam waiting 26 h".
    ReviewRequested { by: Actor, at: Timestamp },
    /// "Alert firing for 22 min".
    AlertFiring { since: Timestamp },
    /// "Assigned to you by Dana".
    Assigned { by: Actor, at: Timestamp },
    /// "You dismissed 5 this week".
    DismissedOften { count: u32, since: Timestamp },
    /// The bridge's own needs message, from `bridges`.
    NeedsSettings { bridge: BridgeId },
}

/// A whole proposal: `proposals.get`'s answer. `action` is set for an action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub brief: ProposalBrief,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionDetail>,
}

impl Proposal {
    /// The hash of the current revision, as the app computes it before approving.
    pub fn payload_hash(&self) -> Option<Result<PayloadHash, JcsError>> {
        let What::Action(brief) = &self.brief.what else {
            return None;
        };
        let detail = self.action.as_ref()?;
        Some(PayloadHash::of(
            brief.kind.as_str(),
            &detail.payload,
            detail.preconditions.as_map(),
        ))
    }
}

/// One precondition rendered on an approval card, naming the bridge that evaluates it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreconditionDisplay {
    /// The bridge that evaluates this precondition (may differ from the action's bridge for
    /// cross-bridge preconditions).
    pub bridge: BridgeId,
    pub name: PreconditionName,
    pub about: String,
    pub value: Value,
    #[serde(default, skip_serializing_if = "is_default")]
    pub is_default: bool,
}

/// The current revision of an action, and what it rests on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionDetail {
    /// This action no longer belongs to the registered sender. The outcome and
    /// evidence still stand. Never attribute it to an account found by bridge id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_change: Option<super::wire::BridgeChange>,
    /// Exactly what would be sent: at most [`MAX_PAYLOAD_BYTES`].
    pub payload: Value,
    /// Fixed with the revision; see the module doc.
    #[serde(default)]
    pub preconditions: Preconditions,
    /// Human-readable precondition summaries, including cross-bridge checks.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub precondition_displays: Vec<PreconditionDisplay>,
    /// Event/subject refs that, when updated in the event stream, mark this proposal stale.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub depends_on: Vec<Ref>,
    /// [`PayloadHash::of`] the kind, `payload` and `preconditions`.
    pub payload_hash: PayloadHash,
    /// An edit you left without approving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
    pub packet: Packet,
    pub context: Context,
    /// Newest first, the current one first of all; at most [`MAX_REVISIONS_SHOWN`], fewer when
    /// the proposal was cut to fit.
    pub revisions: Vec<RevisionEntry>,
    /// Older revisions not listed.
    #[serde(default, skip_serializing_if = "is_default")]
    pub revisions_more: u32,
}

/// An edit kept as a draft: leaving without approving keeps it (DESIGN, Behaviour).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub base_revision: u32,
    pub payload: Value,
    pub saved_at: Timestamp,
}

/// One revision: "version 2 stays in the history under Details".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RevisionEntry {
    pub revision: u32,
    pub payload: Value,
    #[serde(default)]
    pub preconditions: Preconditions,
    pub payload_hash: PayloadHash,
    pub by: Author,
    pub at: Timestamp,
}

/// Who wrote something: a revision, a note. `{"by": "lead", "session": "ses_…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Author {
    You,
    Lead {
        session: SessionId,
    },
    Subagent {
        session: SessionId,
        label: String,
    },
    Categorizer,
    /// `dev.propose`.
    Dev,
}

/// The three primitive agent kinds in Armageddon v0.3.0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Categorizer,
    Lead,
    Subagent,
}

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [AgentKind::Categorizer, AgentKind::Lead, AgentKind::Subagent];

    /// Its name on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Categorizer => "categorizer",
            Self::Lead => "lead",
            Self::Subagent => "subagent",
        }
    }
}

/// What a subagent is allowed to modify.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentCapability {
    ReadOnly,
    WriteFolders,
}

impl SubagentCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WriteFolders => "write_folders",
        }
    }
}

/// What *Details* holds (plan §4 M4): defined once, and what the agents' `propose_action` takes.
/// Every text is agent or playbook text, which the app shows as such and never as its own words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Packet {
    /// 1 to [`MAX_WHY_NOW_CHARS`] characters.
    pub why_now: String,
    /// Shown only when the preview doesn't already say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub sources: Vec<Source>,
    /// What was and wasn't checked. "Details · 1 claim not checked" counts the unverified.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub checked: Vec<Claim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub alternatives: Vec<String>,
    pub provenance: Provenance,
    /// "Drafted by Drafter 6 min ago".
    pub prepared_at: Timestamp,
    /// What kind of finding it is, for a review finding: what a `hide` rule matches and what
    /// dismissals are counted by ([`rules`](super::rules)). When in doubt, correctness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<FindingCategory>,
}

/// One source a proposal rests on: "PAY-42 Refund rounding · In Progress".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<Ref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Timestamp>,
    /// At most [`MAX_LINK_BYTES`](super::bounds::MAX_LINK_BYTES).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub verified: bool,
}

/// Who prepared a proposal. `{"by": "agent", "kind": "lead", "session": "…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Provenance {
    /// A playbook-attributed run.
    Playbook { id: PlaybookId, name: String },
    /// A lead or subagent session: *View session*.
    Agent { kind: AgentKind, session: SessionId },
    /// `dev.propose`.
    Dev,
}

impl Packet {
    /// Each text and list within its bound, as `invalid_params` problems at `packet.…`: what the
    /// daemon's `dev.propose` and the agents' `propose_action` both refuse, in the same words.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.why_now.is_empty() {
            problems.push(Problem::new("packet.why_now", "at least 1 character"));
        }
        too_long(
            &mut problems,
            "packet.why_now",
            &self.why_now,
            MAX_WHY_NOW_CHARS,
        );
        if let Some(summary) = &self.summary {
            too_long(
                &mut problems,
                "packet.summary",
                summary,
                MAX_PACKET_TEXT_CHARS,
            );
        }
        if let Some(risk) = &self.risk {
            too_long(&mut problems, "packet.risk", risk, MAX_PACKET_TEXT_CHARS);
        }
        for (i, source) in self.sources.iter().enumerate() {
            let at = format!("packet.sources[{i}]");
            too_long(
                &mut problems,
                &format!("{at}.label"),
                &source.label,
                MAX_LABEL_CHARS,
            );
            if let Some(note) = &source.note {
                too_long(&mut problems, &format!("{at}.note"), note, MAX_LABEL_CHARS);
            }
            if let Some(url) = &source.url {
                link_too_long(&mut problems, &format!("{at}.url"), url);
            }
        }
        for (i, claim) in self.checked.iter().enumerate() {
            let at = format!("packet.checked[{i}].text");
            too_long(&mut problems, &at, &claim.text, MAX_PACKET_TEXT_CHARS);
        }
        for (i, alternative) in self.alternatives.iter().enumerate() {
            let at = format!("packet.alternatives[{i}]");
            too_long(&mut problems, &at, alternative, MAX_PACKET_TEXT_CHARS);
        }
        too_many(
            &mut problems,
            "packet.sources",
            self.sources.len(),
            MAX_SOURCES,
        );
        too_many(
            &mut problems,
            "packet.checked",
            self.checked.len(),
            MAX_CLAIMS,
        );
        too_many(
            &mut problems,
            "packet.alternatives",
            self.alternatives.len(),
            MAX_ALTERNATIVES,
        );
        if let Some(problem) = self.finding.as_ref().and_then(FindingCategory::problem) {
            problems.push(Problem::new("packet.finding", problem));
        }
        done(problems)
    }
}

/// The material of a card's preview, embedded so the app needs nothing else to draw it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// The thread answered, the message reacted to: oldest first, without `raw`.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub events: Vec<FoundEvent>,
    /// Tickets and MRs as last read: their §15.1 standard fields give the status, the head, the
    /// pipeline and the approvals.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub objects: Vec<ContextObject>,
    /// For a change, only the files the proposal touches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ContextDiff>,
    /// For `git.push`, the whole commit against its base, from the commit objects. Never cut:
    /// a push without it isn't approvable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<PushDiff>,
    /// Evidence, drawn under the preview and never sent: `message.send` carries text only.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub charts: Vec<Chart>,
    /// Something was left out to keep the proposal within
    /// [`MAX_PROPOSAL_BYTES`](super::bounds::MAX_PROPOSAL_BYTES).
    #[serde(default, skip_serializing_if = "is_default")]
    pub cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextObject {
    pub bridge: BridgeId,
    pub fetched_at: Timestamp,
    pub object: ObjectResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextDiff {
    pub bridge: BridgeId,
    pub fetched_at: Timestamp,
    pub diff: ChangeDiffResult,
}

/// A series to draw: "checkout p95 · Splunk · last 2 h".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chart {
    pub bridge: BridgeId,
    /// Source or agent text.
    pub title: String,
    pub from: Timestamp,
    pub to: Timestamp,
    /// "ms": the source's, cut to [`MAX_UNIT_CHARS`](super::bounds::MAX_UNIT_CHARS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub points: Vec<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<Number>,
    /// Moments to mark: "v2.31.0" at the deploy.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub marks: Vec<Mark>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub at: Timestamp,
    pub value: Number,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub at: Timestamp,
    pub label: String,
}

impl Context {
    /// Each list and agent text within its bound, as problems at `context.…`, as
    /// [`Packet::check`].
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        check_context(
            &mut problems,
            self.events.len(),
            &self.objects,
            &self.charts,
        );
        if let Some(push) = &self.push
            && let Err(found) = push.check()
        {
            problems.extend(
                found
                    .into_iter()
                    .map(|p| Problem::new(format!("context.push.{}", p.path), p.message)),
            );
        }
        done(problems)
    }
}

/// [`Context::check`]'s rules, shared with `dev.propose`'s context, which names its events by id.
pub(crate) fn check_context(
    problems: &mut Vec<Problem>,
    events: usize,
    objects: &[ContextObject],
    charts: &[Chart],
) {
    too_many(problems, "context.events", events, MAX_CONTEXT_EVENTS);
    too_many(
        problems,
        "context.objects",
        objects.len(),
        MAX_CONTEXT_OBJECTS,
    );
    too_many(problems, "context.charts", charts.len(), MAX_CHARTS);
    for (i, chart) in charts.iter().enumerate() {
        let at = format!("context.charts[{i}]");
        too_long(
            problems,
            &format!("{at}.title"),
            &chart.title,
            MAX_LABEL_CHARS,
        );
        too_many(
            problems,
            &format!("{at}.points"),
            chart.points.len(),
            MAX_CHART_POINTS,
        );
        too_many(
            problems,
            &format!("{at}.marks"),
            chart.marks.len(),
            MAX_CHART_MARKS,
        );
        for (j, mark) in chart.marks.iter().enumerate() {
            let at = format!("{at}.marks[{j}].label");
            too_long(problems, &at, &mark.label, MAX_LABEL_CHARS);
        }
    }
}

pub(crate) fn too_many(problems: &mut Vec<Problem>, path: &str, n: usize, most: usize) {
    if n > most {
        problems.push(Problem::new(path, format!("at most {most} items")));
    }
}

fn link_too_long(problems: &mut Vec<Problem>, path: &str, url: &Link) {
    let most = super::bounds::MAX_LINK_BYTES;
    if url.as_ref().len() > most {
        problems.push(Problem::new(path, format!("at most {most} bytes")));
    }
}

/// A payload within [`MAX_PAYLOAD_BYTES`], or the problem at `path`.
pub(crate) fn payload_too_large(problems: &mut Vec<Problem>, path: &str, payload: &Value) {
    if json_len(payload) > MAX_PAYLOAD_BYTES {
        problems.push(Problem::new(
            path,
            format!("at most {MAX_PAYLOAD_BYTES} bytes as compact JSON"),
        ));
    }
}

pub(crate) fn done(problems: Vec<Problem>) -> Result<(), Vec<Problem>> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// Where a proposal is. `{"state": "sent", ...}`.
///
/// A bridge's `rejected` outcome becomes [`NotSent`](Self::NotSent) when a precondition failed,
/// and [`Failed`](Self::Failed) otherwise (plan §3.4). [`Rejected`](Self::Rejected) is yours.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProposalState {
    /// Waiting for you. A draft, if any, sits on the proposal.
    Pending,
    /// Sending at `sends_at` unless you cancel: a kind at *Countdown*, approved by you or by
    /// policy. Its approval's `deadline` is `sends_at` plus 15 minutes, so a countdown of any
    /// length can begin before it.
    CountingDown {
        approval: Approval,
        sends_at: Timestamp,
    },
    /// With the executor (SPEC §12.6).
    Sending {
        approval: Approval,
        step: SendStep,
    },
    Sent {
        approval: Approval,
        at: Timestamp,
        /// The bridge's; `None` when you answered *Did it post?* with Yes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<Receipt>,
        confirmed: ConfirmedBy,
    },
    /// It didn't happen: the bridge said so, or you answered *Did it post?* with No.
    Failed {
        approval: Approval,
        at: Timestamp,
        /// The bridge's, cut as [`ProposalBrief::fit`](super::bounds) says; `None` when you
        /// answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorDetail>,
        confirmed: ConfirmedBy,
    },
    /// Conditions changed, so nothing was sent: "you replied in this thread at 10:04".
    NotSent {
        approval: Approval,
        at: Timestamp,
        precondition: PreconditionName,
        /// What the precondition found: the bridge's `found` (SPEC §12.4), or what the daemon
        /// read itself. A status, a head, a reply's time or who replied; never the bridge's
        /// message. Cut to [`MAX_LABEL_CHARS`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<String>,
        by: CheckedBy,
        /// When the world changed, where known: your reply's time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changed_at: Option<Timestamp>,
    },
    /// The bridge couldn't tell: *Did it post?*
    Unknown {
        approval: Approval,
        since: Timestamp,
        /// What git said when a local `git.push` lost its answer, cleaned and cut to
        /// [`MAX_LABEL_CHARS`]; `None` for bridge actions or a push lost without words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The deadline passed before it began.
    Expired {
        approval: Approval,
        at: Timestamp,
    },
    /// What it rests on changed after it was prepared: re-check before approving.
    Stale {
        since: Timestamp,
        changed: Ref,
    },
    Deferred {
        until: Defer,
    },
    /// By a rule of yours.
    Hidden {
        rule: RuleTitle,
    },
    /// You said no.
    Rejected {
        at: Timestamp,
        /// Your words, at most [`MAX_REASON_CHARS`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Dismissed {
        at: Timestamp,
    },
    /// A suggestion you accepted.
    Accepted {
        at: Timestamp,
        /// The workstream it started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workstream: Option<WorkstreamId>,
    },
    /// A proposal whose facts went away before you decided: a suggestion whose bridge no longer
    /// needs settings or whose ticket was linked another way, or an action whose bridge was
    /// removed or changed senders. Neither decided nor sent, it leaves the Inbox and is in
    /// no filter.
    Withdrawn {
        at: Timestamp,
        /// Older actions were withdrawn only on removal. Suggestions leave this absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge_change: Option<super::wire::BridgeChange>,
    },
}

/// A state's name on the wire, as `conflict` gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateName {
    Pending,
    CountingDown,
    Sending,
    Sent,
    Failed,
    NotSent,
    Unknown,
    Expired,
    Stale,
    Deferred,
    Hidden,
    Rejected,
    Dismissed,
    Accepted,
    Withdrawn,
}

impl ProposalState {
    /// It waits for your decision or answer: amber (I6). A countdown or a send in flight
    /// doesn't; anything decided, deferred or hidden doesn't.
    pub fn needs_you(&self) -> bool {
        match self {
            Self::Pending
            | Self::Failed { .. }
            | Self::NotSent { .. }
            | Self::Unknown { .. }
            | Self::Expired { .. }
            | Self::Stale { .. } => true,
            Self::CountingDown { .. }
            | Self::Sending { .. }
            | Self::Sent { .. }
            | Self::Deferred { .. }
            | Self::Hidden { .. }
            | Self::Rejected { .. }
            | Self::Dismissed { .. }
            | Self::Accepted { .. }
            | Self::Withdrawn { .. } => false,
        }
    }

    pub fn name(&self) -> StateName {
        match self {
            Self::Pending => StateName::Pending,
            Self::CountingDown { .. } => StateName::CountingDown,
            Self::Sending { .. } => StateName::Sending,
            Self::Sent { .. } => StateName::Sent,
            Self::Failed { .. } => StateName::Failed,
            Self::NotSent { .. } => StateName::NotSent,
            Self::Unknown { .. } => StateName::Unknown,
            Self::Expired { .. } => StateName::Expired,
            Self::Stale { .. } => StateName::Stale,
            Self::Deferred { .. } => StateName::Deferred,
            Self::Hidden { .. } => StateName::Hidden,
            Self::Rejected { .. } => StateName::Rejected,
            Self::Dismissed { .. } => StateName::Dismissed,
            Self::Accepted { .. } => StateName::Accepted,
            Self::Withdrawn { .. } => StateName::Withdrawn,
        }
    }
}

/// An approval: the revision it covers, its key and its deadline, and who gave it (I1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub by: Approver,
    pub at: Timestamp,
    pub revision: u32,
    pub idempotency_key: IdempotencyKey,
    /// The latest moment it may begin: 15 minutes after `at`, or for a countdown 15 minutes
    /// after its `sends_at`.
    pub deadline: Timestamp,
}

/// Who approved: you, or a level you set in Autonomy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approver {
    You,
    /// A countdown that ran out.
    Countdown,
    Auto,
}

/// How far the executor got (SPEC §12.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendStep {
    /// The key is reserved; nothing sent yet.
    Reserved,
    Sent,
    /// The bridge answered `202`.
    Accepted,
}

/// Who settled an outcome: the bridge, you answering *Did it post?*, or for `git.push` the
/// remote's ref read after the push. A value this build doesn't know is kept as it came; the app
/// words it as the bridge.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmedBy {
    Bridge,
    You,
    Remote,
    #[serde(untagged)]
    Other(String),
}

/// Who found a precondition broken: the bridge (`precondition_failed`), or the daemon from
/// what it already knew, before sending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckedBy {
    Bridge,
    Daemon,
}

/// Until when a proposal waits: `{"on": "time", "at": "…"}`, or the next event a [`WatchFor`]
/// matches, `{"on": "event", "subject": …, "kinds": […], "by": …}` ("Until Dana replies").
/// Tagged inside, so a key it doesn't know is ignored (SPEC §1.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Defer {
    Time { at: Timestamp },
    Event(WatchFor),
}

/// The next event on `subject`, of one of `kinds` (any when empty, at most
/// [`MAX_WATCH_KINDS`]), by `by` (anyone when `None`): a reply in a thread, a pipeline's
/// result, an approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchFor {
    pub subject: Ref,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub kinds: Vec<EventKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

impl WatchFor {
    /// Its kinds within [`MAX_WATCH_KINDS`], and its actor's names within
    /// [`MAX_LABEL_CHARS`], as problems under `path`.
    pub(crate) fn check_at(&self, problems: &mut Vec<Problem>, path: &str) {
        too_many(
            problems,
            &format!("{path}.kinds"),
            self.kinds.len(),
            MAX_WATCH_KINDS,
        );
        if let Some(by) = &self.by {
            check_actor(problems, &format!("{path}.by"), by);
        }
    }
}

/// An actor the app passes back: its names within [`MAX_LABEL_CHARS`].
pub(crate) fn check_actor(problems: &mut Vec<Problem>, path: &str, actor: &Actor) {
    too_long(
        problems,
        &format!("{path}.name"),
        &actor.name,
        MAX_LABEL_CHARS,
    );
    if let Some(display) = &actor.display_name {
        too_long(
            problems,
            &format!("{path}.display_name"),
            display,
            MAX_LABEL_CHARS,
        );
    }
}

/// A watch that stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    pub id: WatchId,
    pub watch: WatchFor,
    pub created_at: Timestamp,
}

/// A rule, by name: your words, or a suggested rule's once you accepted it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleTitle {
    pub id: RuleId,
    pub name: String,
}

// ---------------------------------------------------------------------------------------------
// The calls.

/// `proposals.get`. `not_found` for an unknown id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetProposal {
    pub id: ProposalId,
}

/// `proposals.list`: the Inbox's other views, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListProposals {
    pub filter: ProposalFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// The filter menu: "Needs you", "Deferred", "Hidden by rules", "Decided".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalFilter {
    NeedsYou,
    Deferred,
    Hidden,
    Decided,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposalPage {
    pub rows: Vec<ProposalBrief>,
    /// Where the next page starts; `None` at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `proposals.approve`: approve the current revision, exactly as shown.
///
/// - `revision` and `payload_hash` must be the current revision's, or it is `conflict`, naming
///   the current revision and state. The daemon makes the key and the deadline.
/// - **From `pending`**, as DESIGN's *Approve* does: for a kind at *Countdown* in its scope, it
///   starts a countdown, `by: you`, that sends at `sends_at` unless cancelled; at any other
///   level it sends at once. (A kind at *Never* has no proposals.)
/// - **In `counting_down`** it sends at once, and the approval becomes yours (`by: you`), so
///   Activity says "approved by you". The daemon may keep the key made when the countdown began,
///   since nothing has gone out.
/// - **From `failed` or `expired`**, or after a `No` to *Did it post?* (which is `failed`), it
///   is a new approval with a new key, as from `pending`.
/// - In any other state it is `conflict` with the current state. On a suggestion it is
///   `invalid_params` at `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approve {
    pub id: ProposalId,
    pub revision: u32,
    pub payload_hash: PayloadHash,
}

/// `proposals.edit_and_approve`: make revision n+1 from your edit and approve it, in one step.
///
/// - `payload_hash` is [`PayloadHash::of`] the kind, `payload` and `base_revision`'s
///   preconditions, which the new revision keeps.
/// - It takes `pending`, `counting_down` (the countdown stops), `failed` and `expired`, and
///   approves the new revision as [`Approve`] does from `pending`. Any other state, or a
///   `base_revision` that isn't the current one, is `conflict`.
/// - A payload that breaks SPEC §15.2 or the bridge's schema is `invalid_params` at
///   `payload.…`; over [`MAX_PAYLOAD_BYTES`], at `payload` ([`EditAndApprove::check`]). On a
///   suggestion it is `invalid_params` at `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditAndApprove {
    pub id: ProposalId,
    pub base_revision: u32,
    pub payload: Value,
    pub payload_hash: PayloadHash,
}

impl EditAndApprove {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        payload_too_large(&mut problems, "payload", &self.payload);
        done(problems)
    }
}

/// `proposals.approve_group`: approve each, as [`Approve`], all or nothing. If any differs,
/// none is approved, and `conflict` lists each that did. `items` holds 1 to [`MAX_GROUP`]
/// distinct proposals ([`ApproveGroup::check`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveGroup {
    pub items: Vec<Approve>,
}

impl ApproveGroup {
    /// `invalid_params` at `items`: empty, over [`MAX_GROUP`], or naming a proposal twice.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.items.is_empty() {
            problems.push(Problem::new("items", "at least 1 item"));
        }
        too_many(&mut problems, "items", self.items.len(), MAX_GROUP);
        check_distinct(&self.items, &mut problems);
        done(problems)
    }
}

fn check_distinct(items: &[Approve], problems: &mut Vec<Problem>) {
    let mut seen = HashSet::new();
    if !items.iter().all(|item| seen.insert(item.id.as_ref())) {
        problems.push(Problem::new("items", "each proposal at most once"));
    }
}

/// Approve exactly the Inbox workstream the person reviewed, all or nothing.
///
/// The caller reads the displayed accounts and labels between two `autonomy.get`
/// snapshots with the same revision. Send that revision and one [`Approve`] per
/// reviewed action. An absent token or `unknown_method` disables this operation.
/// Never fall back to [`ApproveGroup`] or a series of single approvals.
///
/// Before reserving anything, the writer checks in one transaction that the
/// authority revision still matches, the workstream's **entire** current Inbox
/// membership equals the supplied ids, and all are pending actions. A draft or
/// a waiting ask prevents approval. Check each revision, payload hash, preview
/// and current bridge declarations as for a single approval. A change since
/// review is `conflict` and leaves the whole group untouched. On success the
/// actions follow the pending path of [`Approve`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveWorkstream {
    pub workstream: WorkstreamId,
    pub revision: AutonomyRevision,
    pub items: Vec<Approve>,
}

impl ApproveWorkstream {
    /// Only the request shape. Membership and authority require the writer.
    /// `invalid_params` at `items` unless 2 to [`MAX_GROUP`] distinct proposals.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.items.len() < 2 {
            problems.push(Problem::new("items", "at least 2 items"));
        }
        too_many(&mut problems, "items", self.items.len(), MAX_GROUP);
        if problems.is_empty() {
            check_distinct(&self.items, &mut problems);
        }
        done(problems)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupApproved {
    pub rows: Vec<ProposalBrief>,
}

/// `proposals.answer_unknown`: your answer to *Did it post?* Yes is `sent`, No is `failed`,
/// each `confirmed: you`. If the daemon learned the outcome first (`bridges.check_action`, or
/// SPEC §21.4's polling), it is `conflict` with the state it learned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerUnknown {
    pub id: ProposalId,
    pub posted: bool,
}

/// `proposals.defer`: until a time the app computes in your time zone, or until a watch fires.
/// When the time comes or the watch fires or expires, the current revision returns with
/// its latest outcome as in [`RestoreProposal`]. Returning never approves or sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeferProposal {
    pub id: ProposalId,
    pub until: Defer,
}

impl DeferProposal {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Defer::Event(watch) = &self.until {
            watch.check_at(&mut problems, "until");
        }
        done(problems)
    }
}

/// `proposals.reject`: you said no; `reason` is yours, at most [`MAX_REASON_CHARS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectProposal {
    pub id: ProposalId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl RejectProposal {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(reason) = &self.reason {
            too_long(&mut problems, "reason", reason, MAX_REASON_CHARS);
        }
        done(problems)
    }
}

/// `proposals.dismiss`: an action you won't act on, or a suggestion's *Not now*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissProposal {
    pub id: ProposalId,
}

/// `proposals.restore` (*Restore*, *Show anyway*) brings back a deferred, hidden,
/// dismissed or rejected proposal. An action keeps the latest attempt's outcome on
/// the current revision, even if its target has since changed. With no attempt on
/// that revision, a changed target means `stale`, otherwise `pending`. A suggestion
/// returns to `pending`. Restore never approves or sends. An action on a missing or
/// removing bridge, or an attempt tied to an old registration, gives `conflict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreProposal {
    pub id: ProposalId,
}

/// `proposals.feedback`: *Don't bring me things like this*, and *Feedback…* in your words, at
/// most [`MAX_FEEDBACK_CHARS`]. `not_like_this` counts toward a suggested rule ([`rules`](super::rules)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendFeedback {
    pub id: ProposalId,
    #[serde(default, skip_serializing_if = "is_default")]
    pub not_like_this: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl SendFeedback {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(text) = &self.text {
            too_long(&mut problems, "text", text, MAX_FEEDBACK_CHARS);
        }
        done(problems)
    }
}

/// `proposals.cancel_countdown`: back to pending. A countdown that ran out first is `conflict`
/// with state `sending`: a cancel can lose that race.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelCountdown {
    pub id: ProposalId,
}

/// `proposals.save_draft`: keep an edit without approving it; `payload: null` discards it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveDraft {
    pub id: ProposalId,
    pub base_revision: u32,
    #[serde(default)]
    pub payload: Option<Value>,
}

impl SaveDraft {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(payload) = &self.payload {
            payload_too_large(&mut problems, "payload", payload);
        }
        done(problems)
    }
}

/// `suggestions.accept`: run a suggestion. A rule card adds exactly its rule
/// ([`rules`](super::rules)); a bridge's setup is accepted as seen; subagent launches, folder
/// additions, playbook creates/updates, and promises run inside the workstream. On an action it
/// is `invalid_params` at `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptSuggestion {
    pub id: ProposalId,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A newer daemon's confirmation keeps the whole proposal readable, as it came.
    #[test]
    fn an_unknown_confirmation_round_trips_without_failing_the_state() {
        let sent = |by: &str| {
            serde_json::json!({"state": "sent", "approval": {"by": "you", "at": "2026-12-15T11:24:00Z",
                "revision": 1, "idempotency_key": "act_01JFK000000000000000000001", "deadline": "2026-12-15T11:40:00Z"},
                "at": "2026-12-15T11:24:05Z", "confirmed": by})
        };
        for (by, want) in [
            ("bridge", ConfirmedBy::Bridge),
            ("you", ConfirmedBy::You),
            ("remote", ConfirmedBy::Remote),
            ("mirror", ConfirmedBy::Other("mirror".into())),
        ] {
            let state: ProposalState = serde_json::from_value(sent(by)).unwrap();
            let ProposalState::Sent { confirmed, .. } = &state else {
                panic!("{by}")
            };
            assert_eq!(confirmed, &want);
            assert_eq!(serde_json::to_value(&state).unwrap(), sent(by));
        }
    }

    fn again<T: Serialize + serde::de::DeserializeOwned>(value: Value) -> Value {
        let typed: T = serde_json::from_value(value.clone()).unwrap();
        serde_json::to_value(typed).unwrap()
    }

    /// The tags nest as the module says: a suggestion inside `what`, a level beside its owner,
    /// a deferral by time or by watch.
    #[test]
    fn the_wire_shapes_are_as_documented() {
        let suggestion = json!({"type": "suggestion", "suggestion": "subagent.launch",
            "title": "Investigate p95", "task": "Check latency logs", "capability": "read_only",
            "why": "Alert fired 20 min ago"});
        assert_eq!(again::<What>(suggestion.clone()), suggestion);
        let action = json!({"type": "action", "bridge": "slack", "kind": "message.reply",
            "revision": 2, "gist": {"text": "hi"}});
        assert_eq!(again::<What>(action.clone()), action);
        for until in [
            json!({"on": "time", "at": "2026-12-16T09:00:00Z"}),
            json!({"on": "event", "subject": "slack:msg:C0123:1734259200.000100",
                "kinds": ["message.thread_reply"]}),
        ] {
            assert_eq!(again::<Defer>(until.clone()), until);
            let mut unknown = until.clone();
            unknown["x_unknown"] = json!(1);
            assert_eq!(
                again::<Defer>(unknown),
                until,
                "a key it doesn't know is ignored"
            );
        }
        let apply = json!({"revision": "r1", "change": {"op": "set", "bridge": "slack",
            "kind": "message.react", "level": "countdown", "seconds": 30}});
        assert_eq!(
            again::<super::super::autonomy::ApplyAutonomy>(apply.clone()),
            apply
        );
        let pending = json!({"state": "pending"});
        assert_eq!(again::<ProposalState>(pending.clone()), pending);
    }

    fn packet() -> Packet {
        serde_json::from_value(json!({
            "why_now": "Dana asked 2 h ago, and the release is Thursday",
            "provenance": {"by": "agent", "kind": "lead", "session": "ses_01JFN0000000000000DRAFTER1"},
            "prepared_at": "2026-12-15T11:18:00Z"
        }))
        .unwrap()
    }

    fn paths(problems: &[Problem]) -> Vec<&str> {
        problems.iter().map(|p| p.path.as_str()).collect()
    }

    /// Agent text over its bound is a problem at its path, in the words both sides use.
    #[test]
    fn a_packet_over_its_bounds_is_refused_at_each_path() {
        assert_eq!(packet().check(), Ok(()));
        let mut over = packet();
        over.why_now = "x".repeat(MAX_WHY_NOW_CHARS + 1);
        over.sources = (0..=MAX_SOURCES)
            .map(|i| Source {
                r#ref: None,
                bridge: None,
                label: format!("s{i}"),
                note: None,
                at: None,
                url: None,
            })
            .collect();
        over.sources[3].url =
            Some(Link::try_from(format!("https://x/{}", "a".repeat(5000))).unwrap());
        over.alternatives = vec!["y".repeat(MAX_PACKET_TEXT_CHARS + 1)];
        let problems = over.check().unwrap_err();
        assert_eq!(
            paths(&problems),
            [
                "packet.why_now",
                "packet.sources[3].url",
                "packet.alternatives[0]",
                "packet.sources"
            ]
        );
        assert_eq!(problems[0].message, "at most 200 characters");
        let mut exact = packet();
        exact.why_now = "é".repeat(MAX_WHY_NOW_CHARS);
        assert_eq!(exact.check(), Ok(()), "characters, not bytes");
        let mut empty = packet();
        empty.why_now.clear();
        let problems = empty.check().unwrap_err();
        assert_eq!(paths(&problems), ["packet.why_now"]);
        assert_eq!(problems[0].message, "at least 1 character");
    }

    #[test]
    fn a_context_over_its_bounds_is_refused_at_each_path() {
        let point = Point {
            at: Timestamp::parse("2026-12-15T11:00:00Z").unwrap(),
            value: 1.into(),
        };
        let chart = Chart {
            bridge: BridgeId::try_from("splunk").unwrap(),
            title: "checkout p95".into(),
            from: point.at,
            to: point.at,
            unit: None,
            points: vec![point.clone(); MAX_CHART_POINTS],
            threshold: None,
            marks: Vec::new(),
        };
        let mut context = Context {
            charts: vec![chart.clone(); MAX_CHARTS],
            ..Context::default()
        };
        assert_eq!(context.check(), Ok(()));
        context.charts[1].points.push(point);
        context.charts.push(chart);
        let problems = context.check().unwrap_err();
        assert_eq!(
            paths(&problems),
            ["context.charts", "context.charts[1].points"]
        );
    }

    fn approve(id: &str) -> Approve {
        Approve {
            id: ProposalId::try_from(id).unwrap(),
            revision: 1,
            payload_hash: serde_json::from_value(json!("00".repeat(32))).unwrap(),
        }
    }

    #[test]
    fn a_group_is_one_to_fifty_distinct_proposals() {
        let a = "prop_01JFAX3K6Q0W8M9V2B7N4C5D1E";
        let b = "prop_01JFAX3K6Q0W8M9V2B7N4C5D1F";
        let group = |items: Vec<Approve>| ApproveGroup { items }.check();
        assert_eq!(group(vec![approve(a)]), Ok(()));
        assert_eq!(group(vec![approve(a), approve(b)]), Ok(()));
        let empty = group(Vec::new()).unwrap_err();
        assert_eq!(paths(&empty), ["items"]);
        let twice = group(vec![approve(a), approve(b), approve(a)]).unwrap_err();
        assert_eq!(twice[0].message, "each proposal at most once");
        let ids: Vec<Approve> = (0..=MAX_GROUP)
            .map(|i| approve(&format!("prop_01JFAX3K6Q0W8M9V2B7N4C{i:04}")))
            .collect();
        assert_eq!(group(ids[..MAX_GROUP].to_vec()), Ok(()));
        let over = group(ids).unwrap_err();
        assert_eq!(over[0].message, "at most 50 items");
    }

    #[test]
    fn a_workstream_needs_two_to_fifty_distinct_proposals() {
        let check = |items| {
            ApproveWorkstream {
                workstream: "ws_01JFW0000000000000000PAY42".parse().unwrap(),
                revision: "ar_test".parse().unwrap(),
                items,
            }
            .check()
        };
        let ids: Vec<_> = (0..MAX_GROUP)
            .map(|i| approve(&format!("prop_01JFAX3K6Q0W8M9V2B7N4C{i:04}")))
            .collect();
        assert_eq!(check(ids[..2].to_vec()), Ok(()));
        assert_eq!(check(ids.clone()), Ok(()));
        for items in [vec![], vec![ids[0].clone()]] {
            let errors = check(items).unwrap_err();
            assert_eq!(paths(&errors), ["items"]);
            assert_eq!(errors[0].message, "at least 2 items");
        }
        let mut repeated = ids[0].clone();
        repeated.revision += 1;
        let errors = check(vec![ids[0].clone(), repeated]).unwrap_err();
        assert_eq!(paths(&errors), ["items"]);
        assert_eq!(errors[0].message, "each proposal at most once");
        let errors = check(vec![ids[0].clone(); MAX_GROUP + 1]).unwrap_err();
        assert_eq!(paths(&errors), ["items"]);
        assert_eq!(errors[0].message, "at most 50 items");
    }

    /// The person's texts are refused over their bounds, at their paths.
    #[test]
    fn the_persons_texts_are_refused_over_their_bounds() {
        let id = ProposalId::try_from("prop_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
        let reject = |reason: String| {
            RejectProposal {
                id: id.clone(),
                reason: Some(reason),
            }
            .check()
        };
        assert_eq!(reject("é".repeat(MAX_REASON_CHARS)), Ok(()));
        assert_eq!(
            paths(&reject("x".repeat(MAX_REASON_CHARS + 1)).unwrap_err()),
            ["reason"]
        );
        let feedback = |text: String| {
            SendFeedback {
                id: id.clone(),
                not_like_this: false,
                text: Some(text),
            }
            .check()
        };
        assert_eq!(feedback("x".repeat(MAX_FEEDBACK_CHARS)), Ok(()));
        assert_eq!(
            paths(&feedback("x".repeat(MAX_FEEDBACK_CHARS + 1)).unwrap_err()),
            ["text"]
        );
        let defer = DeferProposal {
            id: id.clone(),
            until: Defer::Event(WatchFor {
                subject: Ref::try_from("slack:msg:C0123:1734259200.000100").unwrap(),
                kinds: vec![
                    EventKind::try_from("message.thread_reply").unwrap();
                    MAX_WATCH_KINDS + 1
                ],
                by: None,
            }),
        };
        assert_eq!(paths(&defer.check().unwrap_err()), ["until.kinds"]);
    }

    /// A payload the bridge's call body couldn't carry is refused at `payload`.
    #[test]
    fn a_payload_over_the_call_body_is_refused() {
        let id = ProposalId::try_from("prop_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
        let draft = |payload: Value| {
            SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(payload),
            }
            .check()
        };
        // `{"text":"…"}` is 11 bytes around the text.
        assert_eq!(
            draft(json!({"text": "x".repeat(MAX_PAYLOAD_BYTES - 11)})),
            Ok(())
        );
        let over = draft(json!({"text": "x".repeat(MAX_PAYLOAD_BYTES - 10)})).unwrap_err();
        assert_eq!(paths(&over), ["payload"]);
        let edit = EditAndApprove {
            id,
            base_revision: 1,
            payload: json!({"text": "x".repeat(MAX_PAYLOAD_BYTES)}),
            payload_hash: approve("prop_01JFAX3K6Q0W8M9V2B7N4C5D1E").payload_hash,
        };
        assert_eq!(paths(&edit.check().unwrap_err()), ["payload"]);
    }

    /// The states that need you are those that wait for your decision or answer (I6).
    #[test]
    fn needs_you_is_the_states_that_wait_for_you() {
        let approval = json!({"by": "you", "at": "2026-12-15T11:24:00Z", "revision": 1,
            "idempotency_key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E", "deadline": "2026-12-15T11:39:00Z"});
        let at = "2026-12-15T11:24:00Z";
        let cases = [
            (json!({"state": "pending"}), true),
            (
                json!({"state": "failed", "approval": approval, "at": at, "confirmed": "bridge"}),
                true,
            ),
            (
                json!({"state": "not_sent", "approval": approval, "at": at,
                "precondition": "not_replied_since", "by": "daemon"}),
                true,
            ),
            (
                json!({"state": "unknown", "approval": approval, "since": at}),
                true,
            ),
            (
                json!({"state": "expired", "approval": approval, "at": at}),
                true,
            ),
            (
                json!({"state": "stale", "since": at, "changed": "gitlab:mr:pay/api!118"}),
                true,
            ),
            (
                json!({"state": "counting_down", "approval": approval, "sends_at": at}),
                false,
            ),
            (
                json!({"state": "sending", "approval": approval, "step": "reserved"}),
                false,
            ),
            (
                json!({"state": "sent", "approval": approval, "at": at, "confirmed": "bridge"}),
                false,
            ),
            (
                json!({"state": "deferred", "until": {"on": "time", "at": at}}),
                false,
            ),
            (
                json!({"state": "hidden", "rule": {"id": "rule_01JFAX3K6Q0W8M9V2B7N4C5D1E",
                "name": "Naming-only review findings"}}),
                false,
            ),
            (json!({"state": "rejected", "at": at}), false),
            (json!({"state": "dismissed", "at": at}), false),
            (json!({"state": "accepted", "at": at}), false),
        ];
        for (value, needs_you) in cases {
            let state: ProposalState = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(state.needs_you(), needs_you, "{value}");
            assert_eq!(json!(state.name()), value["state"], "{value}");
            assert_eq!(serde_json::to_value(&state).unwrap(), value);
        }
        // Unknown with a reason round-trips it and keeps needs_you true.
        let with_reason = json!({
            "state": "unknown",
            "approval": approval,
            "since": at,
            "reason": "Permission denied (publickey)"
        });
        let state: ProposalState = serde_json::from_value(with_reason.clone()).unwrap();
        assert!(state.needs_you());
        assert_eq!(serde_json::to_value(&state).unwrap(), with_reason);
    }

    #[test]
    fn precondition_displays_round_trip() {
        let display = PreconditionDisplay {
            bridge: "slack".parse().unwrap(),
            name: "slack.thread_quiet_since".try_into().unwrap(),
            about: "No new replies in this thread since drafting.".into(),
            value: json!({"thread": "slack:msg:C0123:1", "since": "2026-12-15T10:00:00Z"}),
            is_default: true,
        };
        let wire = serde_json::to_value(&display).unwrap();
        assert_eq!(wire["is_default"], true);
        assert_eq!(
            serde_json::from_value::<PreconditionDisplay>(wire).unwrap(),
            display
        );

        let non_default = PreconditionDisplay {
            is_default: false,
            ..display
        };
        let nd_wire = serde_json::to_value(&non_default).unwrap();
        assert!(nd_wire.get("is_default").is_none());
        assert_eq!(
            serde_json::from_value::<PreconditionDisplay>(nd_wire).unwrap(),
            non_default
        );
    }
}
