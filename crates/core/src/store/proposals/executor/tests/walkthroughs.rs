//! SPEC §21.3 and §21.4, step by step.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::proposals::{ConfirmedBy, SendStep};
use armageddon_proto::{ActionReply, ActionStatus};

use super::*;
use crate::effects::{GetAnswer, PostAnswer, Pushed};
use crate::store::proposals::tests::bridge;

/// §21.3: the Post is taken (`202`), the outcome is pushed with its receipt, and the receipt's
/// ref is stored where your own event will find it.
#[test]
fn the_person_approves_the_reply() {
    let (mut store, id, key, call) = one();
    assert!(matches!(
        card(&store, &id),
        ProposalState::Sending {
            step: SendStep::Sent,
            ..
        }
    ));
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    assert!(!calls_out(&out));
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::WakeAt { at, .. } if at.as_jiff() == t("11:54"))),
        "asks 15 minutes after the 11:39 deadline: {out:?}"
    );
    assert_eq!(state(&store, &key), ActionState::Accepted);

    let done = outcome(&key, ActionStatus::Succeeded, at("11:24", 3));
    let (pushed, out) = store
        .outcome_pushed(&bridge("slack"), done.clone(), at("11:24", 4))
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    assert_eq!(out.changed.len(), 1);
    let ProposalState::Sent {
        receipt, confirmed, ..
    } = card(&store, &id)
    else {
        panic!("unexpected {:?}", card(&store, &id))
    };
    assert_eq!(confirmed, ConfirmedBy::Bridge);
    assert_eq!(receipt, done.receipt);
    let found: String = store
        .connection()
        .query_row(
            "SELECT idempotency_key FROM actions
             WHERE bridge_id = 'slack' AND receipt_ref = 'slack:msg:C0123:1734260714.000300'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(found, key.as_str());
    let plan: String = store
        .connection()
        .query_row(
            "EXPLAIN QUERY PLAN SELECT idempotency_key FROM actions
             WHERE bridge_id = 'slack' AND receipt_ref = 'x'",
            [],
            |row| row.get(3),
        )
        .unwrap();
    assert!(plan.contains("actions_by_receipt"), "{plan}");

    // At least once: the same outcome again changes nothing.
    let (pushed, out) = store
        .outcome_pushed(&bridge("slack"), done, at("11:25", 0))
        .unwrap();
    assert_eq!(pushed, Pushed::Duplicate);
    assert_eq!(out, Executed::default());
    assert_eq!(store.next_wake().unwrap(), None);
}

/// §21.4: the connection drops mid-Post; the executor asks. `404`: the same key and the same
/// bytes again.
#[test]
fn the_connection_drops_and_the_bridge_never_got_it() {
    let (mut store, _, key, call) = one();
    let first = body(&store, &key);
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("reset".into()),
            at("11:24", 1),
        )
        .unwrap();
    let get = get_call(&out);
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, at("11:24", 2))
        .unwrap();
    let (again, bytes) = post(&out);
    assert!(again > get);
    assert_eq!(bytes, first, "the same bytes");
    assert_eq!(
        calls(&store, &key),
        [
            ("post".into(), "send".into(), Some("no_answer".into())),
            ("get".into(), "retry".into(), Some("not_found".into())),
            ("post".into(), "retry".into(), None),
        ]
    );
}

/// §21.4: `pending`, the executor waits for the push.
#[test]
fn the_connection_drops_and_the_bridge_has_it() {
    let (mut store, _, key, call) = one();
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("timeout".into()),
            at("11:24", 10),
        )
        .unwrap();
    let get = get_call(&out);
    let out = store
        .get_answered(
            &key,
            get,
            GetAnswer::Reply(ActionReply::Pending),
            at("11:24", 11),
        )
        .unwrap();
    assert!(!calls_out(&out));
    assert_eq!(state(&store, &key), ActionState::Accepted);
    assert_eq!(
        store.next_wake().unwrap().map(|w| w.as_jiff()),
        Some(t("11:54"))
    );
}

/// §21.4: `final`, the executor records the outcome it gets.
#[test]
fn the_connection_drops_and_the_bridge_finished() {
    let (mut store, id, key, call) = one();
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("5xx".into()),
            at("11:24", 1),
        )
        .unwrap();
    let get = get_call(&out);
    let done = outcome(&key, ActionStatus::Succeeded, at("11:24", 1));
    let out = store
        .get_answered(
            &key,
            get,
            GetAnswer::Reply(final_reply(done)),
            at("11:24", 2),
        )
        .unwrap();
    assert!(!calls_out(&out));
    assert_eq!(state(&store, &key), ActionState::Succeeded);
    assert!(matches!(card(&store, &id), ProposalState::Sent { .. }));
}
