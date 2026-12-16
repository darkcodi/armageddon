//! Proposals: what the Inbox asks you to decide (plan §3.4, M4).
//!
//! A proposal is an **action** for a bridge to perform once you approve it, or a **suggestion**
//! the daemon runs itself and that sends nothing ("Start a workstream for PAY-57?").
//!
//! - Rows carry a [`ProposalBrief`]: the facts a row and a card's title are worded from. Its
//!   payload is a [`gist`], cut to fit a row. A brief never approves anything.
//! - [`proposals.get`](GetProposal) answers the whole [`Proposal`]: the payload exactly as it
//!   would be sent, its preconditions and [`PayloadHash`], the [`Packet`], the preview's
//!   [`Context`] and the revisions.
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
//! **Retries.** No method sends a key twice: trying again after `failed`, `expired` or a `No` to
//! *Did it post?* is a new approval with a new key (I2).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::actions::{Preconditions, Receipt};
use crate::error::{ErrorDetail, Problem};
use crate::events::{Actor, Location};
use crate::ids::{BridgeId, IdempotencyKey, Link, Name, OpaqueId, Ref};
use crate::jcs::{JcsError, PayloadHash};
use crate::requests::{ChangeDiffResult, ObjectResult};
use crate::serde_util::{is_default, or_default};
use crate::time::Timestamp;
use crate::vocab::{ActionKind, EventKind, PreconditionName};

use super::events::FoundEvent;
use super::ids::{Cursor, ProposalId, RuleId, WatchId, WorkstreamId};
use super::workstreams::{WorkstreamState, WorkstreamTitle};

/// A packet's `why_now`, in characters: the agents' own bound for it.
pub const MAX_WHY_NOW_CHARS: usize = 200;
/// A packet's `summary`, `risk`, each alternative and each claim, in characters.
pub const MAX_PACKET_TEXT_CHARS: usize = 2_000;
/// A source's `label` and `note`, a chart's title and a mark's label, in characters.
pub const MAX_LABEL_CHARS: usize = 200;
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
/// A whole [`Proposal`] as JSON: the daemon drops the oldest context events first to keep it
/// within this, and sets [`Context::cut`].
pub const MAX_PROPOSAL_BYTES: usize = 12 * 1024 * 1024;
/// The newest revisions a proposal carries; older ones are counted in `revisions_more`.
pub const MAX_REVISIONS_SHOWN: usize = 20;
/// A gist's strings, in characters, before "…".
pub const GIST_STRING_CHARS: usize = 200;
/// A gist's lists and objects, in entries.
pub const GIST_ENTRIES: usize = 20;
/// A gist's depth: a list or object deeper than this is empty.
pub const GIST_DEPTH: usize = 4;
/// A page unless asked for another number, and the most a page gives.
pub const PAGE: u32 = 50;
pub const MAX_PAGE: u32 = 200;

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
    /// The payload, cut to fit a row ([`gist`]).
    pub gist: Value,
    /// Something of the payload was cut.
    #[serde(default, skip_serializing_if = "is_default")]
    pub gist_cut: bool,
}

/// What a suggestion would do. `{"suggestion": "workstream.start", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "suggestion")]
pub enum Suggestion {
    /// "Start a workstream for PAY-57?"
    #[serde(rename = "workstream.start")]
    WorkstreamStart {
        /// The source's words: "PAY-57 Refund webhook retries".
        title: String,
        /// Agent or source text: "Retry failed refund webhooks with backoff…".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(
            default,
            deserialize_with = "or_default",
            skip_serializing_if = "Vec::is_empty"
        )]
        links: Vec<Ref>,
        state: WorkstreamState,
    },
    /// "Finish setting up Confluence": the bridge needs settings. Accepting opens them.
    #[serde(rename = "bridge.setup")]
    BridgeSetup { bridge: BridgeId },
    /// "Stop showing naming-only findings?" Accepting records the rule; rules apply from M9.
    #[serde(rename = "rule.add")]
    RuleAdd {
        /// Agent text: the kind of finding it would hide.
        name: String,
        /// How many like it you dismissed, and since when.
        dismissed: u32,
        since: Timestamp,
    },
}

/// Why a proposal is here, as facts the app words. `{"cause": "asked", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

/// The current revision of an action, and what it rests on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionDetail {
    /// Exactly what would be sent.
    pub payload: Value,
    /// Fixed with the revision; see the module doc.
    #[serde(default)]
    pub preconditions: Preconditions,
    /// [`PayloadHash::of`] the kind, `payload` and `preconditions`.
    pub payload_hash: PayloadHash,
    /// An edit you left without approving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
    pub packet: Packet,
    pub context: Context,
    /// Newest first, the current one included; at most [`MAX_REVISIONS_SHOWN`].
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

/// Who wrote something: a revision, a note. `{"by": "agent", "role": "drafter"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Author {
    You,
    Agent {
        role: AgentRole,
    },
    Playbook {
        name: Name,
    },
    /// `dev.propose`.
    Dev,
}

/// The roles of plan §3.5, as the agents name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Triage,
    Summarize,
    Drafter,
    Assistant,
    Investigator,
    Reviewer,
    Coder,
}

/// What *Details* holds (plan §4 M4): defined once, and what the agents' `propose_action` takes.
/// Every text is agent or playbook text, which the app shows as such and never as its own words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Packet {
    /// At most [`MAX_WHY_NOW_CHARS`].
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub verified: bool,
}

/// Who prepared a proposal. `{"by": "agent", "role": "reviewer", "session": "…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Provenance {
    /// A deterministic playbook, by name.
    Playbook { name: Name },
    /// An agent's session: *View session*.
    Agent { role: AgentRole, session: OpaqueId },
    /// `dev.propose`, standing in for an agent until M6.
    Dev,
}

impl Packet {
    /// Each text and list within its bound, as `invalid_params` problems at `packet.…`: what the
    /// daemon's `dev.propose` and the agents' `propose_action` both refuse, in the same words.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        let mut text = |path: String, value: &str, most: usize| {
            if value.chars().count() > most {
                problems.push(Problem::new(path, format!("at most {most} characters")));
            }
        };
        text("packet.why_now".into(), &self.why_now, MAX_WHY_NOW_CHARS);
        if let Some(summary) = &self.summary {
            text("packet.summary".into(), summary, MAX_PACKET_TEXT_CHARS);
        }
        if let Some(risk) = &self.risk {
            text("packet.risk".into(), risk, MAX_PACKET_TEXT_CHARS);
        }
        for (i, source) in self.sources.iter().enumerate() {
            text(
                format!("packet.sources[{i}].label"),
                &source.label,
                MAX_LABEL_CHARS,
            );
            if let Some(note) = &source.note {
                text(format!("packet.sources[{i}].note"), note, MAX_LABEL_CHARS);
            }
        }
        for (i, claim) in self.checked.iter().enumerate() {
            text(
                format!("packet.checked[{i}].text"),
                &claim.text,
                MAX_PACKET_TEXT_CHARS,
            );
        }
        for (i, alternative) in self.alternatives.iter().enumerate() {
            text(
                format!("packet.alternatives[{i}]"),
                alternative,
                MAX_PACKET_TEXT_CHARS,
            );
        }
        let mut count = |path: &str, n: usize, most: usize| {
            if n > most {
                problems.push(Problem::new(path, format!("at most {most} items")));
            }
        };
        count("packet.sources", self.sources.len(), MAX_SOURCES);
        count("packet.checked", self.checked.len(), MAX_CLAIMS);
        count(
            "packet.alternatives",
            self.alternatives.len(),
            MAX_ALTERNATIVES,
        );
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

/// The material of a card's preview, embedded so the app needs nothing else to draw it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// The thread answered, the message reacted to: oldest first.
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
    /// Evidence, drawn under the preview and never sent: `message.send` carries text only.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub charts: Vec<Chart>,
    /// Older events were left out to keep the proposal within [`MAX_PROPOSAL_BYTES`].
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
    /// "ms".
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
    /// Each list within its bound, as problems at `context.…`, as [`Packet::check`].
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        let mut count = |path: String, n: usize, most: usize| {
            if n > most {
                problems.push(Problem::new(path, format!("at most {most} items")));
            }
        };
        count(
            "context.events".into(),
            self.events.len(),
            MAX_CONTEXT_EVENTS,
        );
        count(
            "context.objects".into(),
            self.objects.len(),
            MAX_CONTEXT_OBJECTS,
        );
        count("context.charts".into(), self.charts.len(), MAX_CHARTS);
        for (i, chart) in self.charts.iter().enumerate() {
            count(
                format!("context.charts[{i}].points"),
                chart.points.len(),
                MAX_CHART_POINTS,
            );
            count(
                format!("context.charts[{i}].marks"),
                chart.marks.len(),
                MAX_CHART_MARKS,
            );
        }
        for (i, chart) in self.charts.iter().enumerate() {
            let long = |text: &str| text.chars().count() > MAX_LABEL_CHARS;
            if long(&chart.title) {
                problems.push(Problem::new(
                    format!("context.charts[{i}].title"),
                    format!("at most {MAX_LABEL_CHARS} characters"),
                ));
            }
            for (j, mark) in chart.marks.iter().enumerate() {
                if long(&mark.label) {
                    problems.push(Problem::new(
                        format!("context.charts[{i}].marks[{j}].label"),
                        format!("at most {MAX_LABEL_CHARS} characters"),
                    ));
                }
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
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
    /// A policy approval, sending at `sends_at` unless you cancel.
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
        /// The bridge's; `None` when you answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorDetail>,
        confirmed: ConfirmedBy,
    },
    /// Conditions changed, so nothing was sent: "you replied in this thread at 10:04".
    NotSent {
        approval: Approval,
        at: Timestamp,
        precondition: PreconditionName,
        /// What was found instead, as the bridge or the daemon saw it: a status, a head.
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
        /// Your words, if any.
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
            | Self::Accepted { .. } => false,
        }
    }

    /// Its name on the wire, as `conflict` gives it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::CountingDown { .. } => "counting_down",
            Self::Sending { .. } => "sending",
            Self::Sent { .. } => "sent",
            Self::Failed { .. } => "failed",
            Self::NotSent { .. } => "not_sent",
            Self::Unknown { .. } => "unknown",
            Self::Expired { .. } => "expired",
            Self::Stale { .. } => "stale",
            Self::Deferred { .. } => "deferred",
            Self::Hidden { .. } => "hidden",
            Self::Rejected { .. } => "rejected",
            Self::Dismissed { .. } => "dismissed",
            Self::Accepted { .. } => "accepted",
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
    /// The latest moment it may begin: approval plus 15 minutes.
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

/// Who settled an outcome: the bridge, or you answering *Did it post?*
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmedBy {
    Bridge,
    You,
}

/// Who found a precondition broken: the bridge (`precondition_failed`), or the daemon from
/// what it already knew, before sending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckedBy {
    Bridge,
    Daemon,
}

/// Until when a proposal waits: `{"at": "…"}` or `{"watch": {...}}` ("Until Dana replies").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Defer {
    At(Timestamp),
    Watch(WatchFor),
}

/// The next event on `subject`, of one of `kinds` (any when empty), by `by` (anyone when
/// `None`): a reply in a thread, a pipeline's result, an approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

/// A watch that stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    pub id: WatchId,
    pub watch: WatchFor,
    pub created_at: Timestamp,
}

/// A rule, by name: your words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleTitle {
    pub id: RuleId,
    pub name: String,
}

/// The payload cut to fit a row: strings after [`GIST_STRING_CHARS`] characters (ending in "…"),
/// lists and objects after [`GIST_ENTRIES`] entries, and lists and objects deeper than
/// [`GIST_DEPTH`] left empty. Every value keeps its type, so a reader of a list never meets a
/// stray marker. Answers the gist and whether anything was cut.
pub fn gist(payload: &Value) -> (Value, bool) {
    fn cut(value: &Value, depth: usize, was_cut: &mut bool) -> Value {
        match value {
            Value::String(text) if text.chars().nth(GIST_STRING_CHARS).is_some() => {
                *was_cut = true;
                let head: String = text.chars().take(GIST_STRING_CHARS).collect();
                Value::String(format!("{head}…"))
            }
            Value::Array(items) => {
                if depth >= GIST_DEPTH {
                    *was_cut |= !items.is_empty();
                    return Value::Array(Vec::new());
                }
                *was_cut |= items.len() > GIST_ENTRIES;
                Value::Array(
                    items
                        .iter()
                        .take(GIST_ENTRIES)
                        .map(|item| cut(item, depth + 1, was_cut))
                        .collect(),
                )
            }
            Value::Object(fields) => {
                if depth >= GIST_DEPTH {
                    *was_cut |= !fields.is_empty();
                    return Value::Object(Map::new());
                }
                *was_cut |= fields.len() > GIST_ENTRIES;
                Value::Object(
                    fields
                        .iter()
                        .take(GIST_ENTRIES)
                        .map(|(key, item)| (key.clone(), cut(item, depth + 1, was_cut)))
                        .collect(),
                )
            }
            _ => value.clone(),
        }
    }
    let mut was_cut = false;
    let gist = cut(payload, 0, &mut was_cut);
    (gist, was_cut)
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
    pub workstream: Option<WorkstreamId>,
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
///   the current revision and state. The daemon makes the key and the deadline (now plus
///   15 minutes) and sends it, or hands it to a countdown it is already in.
/// - In `counting_down` it sends at once, and the approval becomes yours (`by: you`), so
///   Activity says "approved by you". The daemon may keep the key made when the countdown began,
///   since nothing has gone out.
/// - From `failed`, `expired`, or a `No` to *Did it post?*, it is a new approval with a new key.
/// - In any other state it is `conflict` with the current state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approve {
    pub id: ProposalId,
    pub revision: u32,
    pub payload_hash: PayloadHash,
}

/// `proposals.edit_and_approve`: make revision n+1 from your edit and approve it, in one step.
/// `payload_hash` is [`PayloadHash::of`] the kind, `payload` and `base_revision`'s
/// preconditions, which the new revision keeps. A payload that breaks SPEC §15.2 or the
/// bridge's schema is `invalid_params` at `payload.…`; a `base_revision` that isn't the current
/// one is `conflict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditAndApprove {
    pub id: ProposalId,
    pub base_revision: u32,
    pub payload: Value,
    pub payload_hash: PayloadHash,
}

/// `proposals.approve_group`: approve each, as [`Approve`], all or nothing. If any differs,
/// none is approved, and `conflict` lists each that did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveGroup {
    pub items: Vec<Approve>,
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeferProposal {
    pub id: ProposalId,
    pub until: Defer,
}

/// `proposals.reject`: you said no; `reason` is yours.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectProposal {
    pub id: ProposalId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `proposals.dismiss`: an action you won't act on, or a suggestion's *Not now*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissProposal {
    pub id: ProposalId,
}

/// `proposals.restore`: deferred, hidden, dismissed or rejected back to pending (*Restore*,
/// *Show anyway*).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreProposal {
    pub id: ProposalId,
}

/// `proposals.feedback`: *Don't bring me things like this*, and *Feedback…* in your words.
/// M9 turns it into rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendFeedback {
    pub id: ProposalId,
    #[serde(default, skip_serializing_if = "is_default")]
    pub not_like_this: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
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

/// `proposals.recheck`: a stale proposal is looked at again. If what it rests on moved, the
/// answer is a new revision on the new basis, pending, for you to approve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recheck {
    pub id: ProposalId,
}

/// `suggestions.accept`: run a suggestion. Starting a workstream answers with the workstream in
/// `accepted`; a rule is recorded and applies from M9; a bridge's setup is accepted as seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptSuggestion {
    pub id: ProposalId,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn again<T: Serialize + serde::de::DeserializeOwned>(value: Value) -> Value {
        let typed: T = serde_json::from_value(value.clone()).unwrap();
        serde_json::to_value(typed).unwrap()
    }

    /// The tags nest as the module says: a suggestion inside `what`, a level beside its owner,
    /// a deferral by time or by watch.
    #[test]
    fn the_wire_shapes_are_as_documented() {
        let suggestion = json!({"type": "suggestion", "suggestion": "workstream.start",
            "title": "PAY-57 Refund webhook retries", "links": ["jira:issue:PAY-57"], "state": "next"});
        assert_eq!(again::<What>(suggestion.clone()), suggestion);
        let action = json!({"type": "action", "bridge": "slack", "kind": "message.reply",
            "revision": 2, "gist": {"text": "hi"}});
        assert_eq!(again::<What>(action.clone()), action);
        for until in [
            json!({"at": "2026-12-16T09:00:00Z"}),
            json!({"watch": {"subject": "slack:msg:C0123:1734259200.000100",
                "kinds": ["message.thread_reply"]}}),
        ] {
            assert_eq!(again::<Defer>(until.clone()), until);
        }
        let set = json!({"bridge": "slack", "kind": "message.react", "level": "countdown",
            "seconds": 30});
        assert_eq!(
            again::<super::super::autonomy::SetAutonomy>(set.clone()),
            set
        );
        let pending = json!({"state": "pending"});
        assert_eq!(again::<ProposalState>(pending.clone()), pending);
    }

    #[test]
    fn a_gist_keeps_each_value_its_type_and_says_what_was_cut() {
        let small = json!({"in": "slack:msg:C0123:1", "text": "On it", "broadcast": false});
        assert_eq!(gist(&small), (small.clone(), false));

        let long = "x".repeat(GIST_STRING_CHARS + 1);
        let (cut, was) = gist(&json!({"text": long}));
        assert!(was);
        let text = cut["text"].as_str().unwrap();
        assert_eq!(text.chars().count(), GIST_STRING_CHARS + 1);
        assert!(text.ends_with('…'));
        let exact = "é".repeat(GIST_STRING_CHARS);
        assert_eq!(
            gist(&json!(exact)),
            (json!(exact), false),
            "200 characters, not bytes"
        );

        let many: Vec<u32> = (0..30).collect();
        let (cut, was) = gist(&json!({"ids": many}));
        assert!(was);
        assert_eq!(
            cut["ids"],
            json!((0..20).collect::<Vec<u32>>()),
            "no marker element"
        );

        let deep = json!({"a": {"b": {"c": {"d": {"e": 1}, "list": [1]}}}});
        let (cut, was) = gist(&deep);
        assert!(was);
        assert_eq!(cut, json!({"a": {"b": {"c": {"d": {}, "list": []}}}}));
    }

    /// A gist is bounded whatever the payload: a 1 MB payload gives a few kilobytes.
    #[test]
    fn a_gist_is_small_whatever_the_payload() {
        let wide: Map<String, Value> = (0..500)
            .map(|i| {
                (
                    format!("k{i:03}"),
                    Value::Array(vec![json!("x".repeat(2_000)); 500]),
                )
            })
            .collect();
        let (cut, was) = gist(&Value::Object(wide));
        assert!(was);
        assert!(serde_json::to_vec(&cut).unwrap().len() < 100_000);
    }

    fn packet() -> Packet {
        serde_json::from_value(json!({
            "why_now": "Dana asked 2 h ago, and the release is Thursday",
            "provenance": {"by": "agent", "role": "drafter", "session": "s1"},
            "prepared_at": "2026-12-15T11:18:00Z"
        }))
        .unwrap()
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
        over.alternatives = vec!["y".repeat(MAX_PACKET_TEXT_CHARS + 1)];
        let problems = over.check().unwrap_err();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            paths,
            ["packet.why_now", "packet.alternatives[0]", "packet.sources"]
        );
        assert_eq!(problems[0].message, "at most 200 characters");
        let mut exact = packet();
        exact.why_now = "é".repeat(MAX_WHY_NOW_CHARS);
        assert_eq!(exact.check(), Ok(()), "characters, not bytes");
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
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["context.charts", "context.charts[1].points"]);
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
            (json!({"state": "deferred", "until": {"at": at}}), false),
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
            assert_eq!(state.name(), value["state"], "{value}");
            assert_eq!(serde_json::to_value(&state).unwrap(), value);
        }
    }
}
