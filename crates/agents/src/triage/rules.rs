//! Triage's rules (plan §3.4): what SPEC's own fields settle, with no call.
//!
//! In order, the first that applies wins:
//! 0. history: it occurred before its scope was first declared (or, with no scope, before
//!    its bridge was added). A bridge's backfill is stored and searchable, never triaged,
//!    so a bridge added later doesn't wake a week of old messages. A late event that
//!    occurred after that line is triaged: a catch-up is what you'd want to hear about;
//! 1. a tombstone (`deleted`): skipped, the daemon handles it (SPEC §10.3);
//! 2. your own message or action (`actor.is_me`): skipped, it closes loops (SPEC §10.1);
//! 3. you replied in its subject after it (`answered`): Update, not needing you;
//! 4. `change.review_requested`, "the user was asked to review": Review, the reviewer;
//! 5. `alert.fired` or `query.threshold_breached`, unless `severity` is low or info:
//!    Incident, the investigator;
//! 6. `alert.resolved`: Update, not needing you;
//! 7. everything else goes to the call. A DM, a mention or an assignment goes with a
//!    floor: the model may not hide it.
//!
//! No rule rules anything noise.

use armageddon_proto::events::Severity;
use armageddon_proto::vocab::StandardEventKind as K;
use serde::{Deserialize, Serialize};

use super::{Floor, Kind, Playbook, Rule, Skip, TriageEvent, Verdict, Why};

/// What the rules make of one event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruled {
    /// Not triage's: the daemon's own handling applies.
    Skip(Skip),
    /// Settled by a rule.
    Decided(Verdict),
    /// For the call, with the floor its verdict may not go below.
    Ask(Option<Floor>),
}

fn decided(rule: Rule, kind: Kind, needs_you: bool, playbook: Option<Playbook>) -> Ruled {
    Ruled::Decided(Verdict {
        kind,
        needs_you,
        playbook,
        why: Why::Rule { rule },
    })
}

pub fn rule(te: &TriageEvent) -> Ruled {
    let e = &te.event;
    if te.history {
        return Ruled::Skip(Skip::History);
    }
    if e.deleted {
        return Ruled::Skip(Skip::Tombstone);
    }
    if e.actor.as_ref().is_some_and(|a| a.is_me) {
        return Ruled::Skip(Skip::Mine);
    }
    if te.answered {
        return decided(Rule::Answered, Kind::Update, false, None);
    }
    match e.kind.standard() {
        Some(K::ChangeReviewRequested) => decided(
            Rule::ReviewRequested,
            Kind::Review,
            true,
            Some(Playbook::Review),
        ),
        Some(K::AlertFired | K::QueryThresholdBreached) if serious(te) => decided(
            Rule::Alert,
            Kind::Incident,
            true,
            Some(Playbook::Investigate),
        ),
        Some(K::AlertResolved) => decided(Rule::AlertResolved, Kind::Update, false, None),
        _ => Ruled::Ask(floor(te)),
    }
}

/// Not low or info. A severity that doesn't read as SPEC's counts as serious.
fn serious(te: &TriageEvent) -> bool {
    !matches!(
        te.event.fields.operations().map(|o| o.severity),
        Ok(Some(Severity::Low | Severity::Info))
    )
}

fn floor(te: &TriageEvent) -> Option<Floor> {
    let e = &te.event;
    match e.kind.standard() {
        Some(K::MessageDm) => Some(Floor::DirectMessage),
        Some(K::MessageMention | K::TicketMentioned) => Some(Floor::Mention),
        Some(K::TicketAssigned) => Some(Floor::Assigned),
        _ if e.mentions_me => Some(Floor::Mention),
        _ => None,
    }
}
