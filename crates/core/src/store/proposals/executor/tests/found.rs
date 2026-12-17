//! What a bridge's `precondition_failed` found (SPEC §12.4): the error's `found`, as data,
//! shown on the card; never the error's words.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::proposals::CheckedBy;
use armageddon_proto::{ActionOutcome, ActionStatus};
use serde_json::{Value, json};

use super::*;
use crate::store::proposals::tests::{Accept, dev, previews};

/// Card `n` of the fixtures, approved and posted to its bridge, which then refuses it with
/// `error`. The card's state after: its precondition, what was found, and when it changed.
fn refused(n: usize, error: Value) -> (String, Option<String>, Option<jiff::Timestamp>) {
    let mut store = world();
    let id = bridge_refusal(&mut store, n, error);
    let ProposalState::NotSent {
        precondition,
        found,
        by,
        changed_at,
        ..
    } = card(&store, &id)
    else {
        panic!("not sent: {:?}", card(&store, &id))
    };
    assert_eq!(by, CheckedBy::Bridge);
    (
        precondition.as_str().to_owned(),
        found,
        changed_at.map(|c| c.as_jiff()),
    )
}

pub(super) fn bridge_refusal(store: &mut Store, n: usize, error: Value) -> ProposalId {
    let id = store
        .propose(
            &dev(&previews()[n], &format!("card{n}")),
            &armageddon_proto::local_api::proposals::Author::Dev,
            &Accept,
            t("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    let done = store
        .approve(&approve_params(store, &id), t("11:24"))
        .unwrap();
    let Some(Effect::Post { bridge, key, .. }) = done.effects.first().cloned() else {
        panic!("no Post: {:?}", done.effects)
    };
    let outcome: ActionOutcome = serde_json::from_value(json!({
        "idempotency_key": key.as_str(), "status": "rejected",
        "at": "2026-12-15T11:24:01Z", "error": error
    }))
    .unwrap();
    assert_eq!(outcome.status, ActionStatus::Rejected);
    store.outcome_pushed(&bridge, outcome, t("11:25")).unwrap();
    id
}

pub(super) fn ticket(found: Option<&str>) -> Value {
    let mut error = json!({
        "code": "precondition_failed", "message": "ticket_status: found In Progress",
        "field": "preconditions.ticket_status"
    });
    if let Some(found) = found {
        error["found"] = json!(found);
    }
    error
}

/// QA 02a7a2a/02: the card read "the ticket is ticket_status: found In Progress now". What
/// was found is the error's `found`, the status alone.
#[test]
fn a_bridges_found_is_what_the_card_shows() {
    let (precondition, found, changed_at) = refused(1, ticket(Some("In Progress")));
    assert_eq!(precondition, "ticket_status");
    assert_eq!(found.as_deref(), Some("In Progress"));
    assert_eq!(changed_at, None);
    // A status that reads as a time is a status: only a reply's time says when it changed.
    let (_, found, changed_at) = refused(1, ticket(Some("2026-12-15T10:04:00Z")));
    assert_eq!(found.as_deref(), Some("2026-12-15T10:04:00Z"));
    assert_eq!(changed_at, None);
}

/// Without `found`, nothing was said found: the card says only what changed, never the
/// error's words.
#[test]
fn without_found_nothing_is_said_found_never_the_message() {
    let (precondition, found, _) = refused(1, ticket(None));
    assert_eq!(precondition, "ticket_status");
    assert_eq!(found, None);
}

/// A `found` that is only what §8.1 refuses is nothing found, never "".
#[test]
fn a_found_of_only_refused_characters_is_nothing_found() {
    let (_, found, _) = refused(1, ticket(Some("\u{202e}\u{200b}\n")));
    assert_eq!(found, None);
}

/// For `not_replied_since`, the bridge's `found` is the reply's time: the card says when
/// you replied, as the daemon's own check does.
#[test]
fn a_reply_time_found_is_when_you_replied() {
    let error = |found: &str| {
        json!({
            "code": "precondition_failed", "message": "not_replied_since: found it",
            "field": "preconditions.not_replied_since", "found": found
        })
    };
    let (precondition, found, changed_at) = refused(0, error("2026-12-15T10:04:00Z"));
    assert_eq!(precondition, "not_replied_since");
    assert_eq!(found.as_deref(), Some("2026-12-15T10:04:00Z"));
    assert_eq!(changed_at, Some(t("10:04")));
    // Not a time: kept as found, with no time.
    let (_, found, changed_at) = refused(0, error("a reply by zzz"));
    assert_eq!(found.as_deref(), Some("a reply by zzz"));
    assert_eq!(changed_at, None);
}
