//! A second registration under the same id knows nothing about the first one's actions.

use armageddon_proto::local_api::recent::CheckAction;

use super::*;
use crate::effects::{GetAnswer, PostAnswer};
use crate::store::proposals::tests::bridge;

/// Reuse the id and even the registration time. No decision depends on the clock.
fn readd(store: &mut Store, when: &str) {
    let slack = bridge("slack");
    let registration = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == slack)
        .unwrap();
    store.forget_bridge(&slack, t(when)).unwrap();
    store.insert_bridge(&registration).unwrap();
}

/// The first Post was still in flight at removal. Only afterwards do we learn it
/// never connected, so the action was kept and awaits a retry.
fn waiting_to_send() -> (Store, IdempotencyKey) {
    let (mut store, _, key, call) = one();
    readd(&mut store, "11:25");
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("down".into()),
            t("11:26"),
        )
        .unwrap();
    (store, key)
}

fn never_connected(road: impl FnOnce(&mut Store, jiff::Timestamp) -> Executed) {
    let (mut store, key) = waiting_to_send();
    let out = road(&mut store, t("11:27"));
    assert!(!calls_out(&out), "{out:?}");
    assert_eq!(calls(&store, &key).len(), 1);
    assert!(!calls_out(&store.wake(t("11:39")).unwrap()));
    assert_eq!(state(&store, &key), ActionState::Expired);
}

#[test]
fn hello_does_not_retry_a_post_that_never_connected() {
    never_connected(|s, now| s.bridge_hello(&bridge("slack"), now).unwrap());
}

#[test]
fn resume_does_not_retry_a_post_that_never_connected() {
    never_connected(|s, now| s.resume(now).unwrap());
}

#[test]
fn wake_does_not_retry_a_post_that_never_connected() {
    never_connected(|s, now| s.wake(now).unwrap());
}

#[test]
fn no_get_after_a_post_that_lost_its_answer_during_removal() {
    let (mut store, _, key, call) = one();
    readd(&mut store, "11:25");
    let out = store
        .post_answered(&key, call, PostAnswer::NoAnswer("lost".into()), t("11:26"))
        .unwrap();
    assert!(!calls_out(&out));
    assert_eq!(calls(&store, &key).len(), 1);
}

#[test]
fn no_retry_after_a_404_from_the_old_bridge_arrives_late() {
    let (mut store, _, key, call) = one();
    let get = get_call(
        &store
            .post_answered(&key, call, PostAnswer::NoAnswer("lost".into()), t("11:24"))
            .unwrap(),
    );
    readd(&mut store, "11:25");
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("11:26"))
        .unwrap();
    assert!(!calls_out(&out));
    assert_eq!(calls(&store, &key).len(), 2);
}

#[test]
fn resume_never_asks_the_new_bridge_about_a_post_left_open() {
    let (mut store, _, key, _) = one();
    readd(&mut store, "11:25");
    assert!(!calls_out(&store.resume(t("11:26")).unwrap()));
    assert_eq!(calls(&store, &key).len(), 1);
    assert!(!calls_out(&store.wake(t("11:34")).unwrap()));
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

#[test]
fn a_get_on_backoff_runs_out_its_window_without_calling() {
    let (mut store, _, key, call) = one();
    let get = get_call(
        &store
            .post_answered(&key, call, PostAnswer::NoAnswer("lost".into()), t("11:24"))
            .unwrap(),
    );
    store
        .get_answered(&key, get, GetAnswer::NoAnswer("lost".into()), t("11:24"))
        .unwrap();
    readd(&mut store, "11:25");
    for minute in ["11:26", "11:33", "11:34"] {
        assert_eq!(state(&store, &key), ActionState::Sent);
        assert!(!calls_out(&store.wake(t(minute)).unwrap()));
    }
    assert_eq!(calls(&store, &key).len(), 2);
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

#[test]
fn no_deadline_get_for_an_accepted_post() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            t("11:24"),
        )
        .unwrap();
    readd(&mut store, "11:25");
    assert!(!calls_out(&store.wake(t("11:54")).unwrap()));
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert_eq!(calls(&store, &key).len(), 1);
}

fn unknown() -> (Store, IdempotencyKey) {
    let (mut store, _, key, call) = one();
    let get = get_call(
        &store
            .post_answered(&key, call, PostAnswer::NoAnswer("lost".into()), t("11:24"))
            .unwrap(),
    );
    store
        .get_answered(&key, get, GetAnswer::NoAnswer("lost".into()), t("11:35"))
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Unknown);
    readd(&mut store, "11:36");
    (store, key)
}

#[test]
fn hello_does_not_ask_about_an_unknown() {
    let (mut store, _) = unknown();
    assert!(!calls_out(
        &store.bridge_hello(&bridge("slack"), t("11:40")).unwrap()
    ));
}

#[test]
fn check_does_not_ask_about_an_unknown() {
    let (mut store, key) = unknown();
    let params = CheckAction {
        bridge: bridge("slack"),
        idempotency_key: key,
    };
    assert!(!calls_out(
        &store.check_action(&params, t("11:40")).unwrap()
    ));
}

#[test]
fn a_queued_outcome_with_the_old_key_can_still_settle_the_question() {
    let (mut store, key) = unknown();
    let now = t("11:40");
    let old = outcome(&key, ActionStatus::Succeeded, t("11:25"));
    let (pushed, out) = store.outcome_pushed(&bridge("slack"), old, now).unwrap();
    assert_eq!(pushed, crate::effects::Pushed::Recorded);
    assert_eq!(state(&store, &key), ActionState::Succeeded);
    assert!(!calls_out(&out));
}

#[test]
fn losing_an_answer_during_removal_never_starts_a_get() {
    let (mut store, _, key, call) = one();
    store.mark_bridge_removing(&bridge("slack")).unwrap();
    let out = store
        .post_answered(&key, call, PostAnswer::NoAnswer("lost".into()), t("11:26"))
        .unwrap();
    assert!(!calls_out(&out));
    assert_eq!(calls(&store, &key).len(), 1);
}
