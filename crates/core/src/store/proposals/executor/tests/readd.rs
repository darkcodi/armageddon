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

fn change_sender(store: &mut Store) {
    let mut h = store
        .hellos()
        .unwrap()
        .into_iter()
        .find(|s| s.bridge == bridge("slack"))
        .unwrap()
        .hello;
    h.account = Some(serde_json::from_str(r#"{"id":"replacement"}"#).unwrap());
    let out = store.set_hello(&bridge("slack"), &h, t("11:24")).unwrap();
    assert!(!calls_out(&out));
}

#[test]
fn only_the_current_calls_exact_permit_can_dispatch() {
    let (mut store, _, key, post) = one();
    let id = bridge("slack");
    let sql = format!("EXPLAIN QUERY PLAN {}", super::super::timers::CURRENT_CALL);
    let plans = store
        .connection()
        .prepare(&sql)
        .unwrap()
        .query_map(
            rusqlite::params![key.as_str(), id.as_str(), post, true],
            |r| r.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(plans.len(), 5);
    assert!(
        plans
            .iter()
            .any(|p| p.contains("fix_intake") && p.contains("proposal=?")),
        "{plans:?}"
    );
    assert!(
        plans
            .iter()
            .any(|p| p.contains("proposal_heads") && p.contains("n=?")),
        "{plans:?}"
    );
    assert!(
        plans.iter().all(|plan| plan.starts_with("SEARCH ")),
        "{plans:?}"
    );
    assert!(store.action_call_current(&id, &key, post, true).unwrap());
    assert!(
        !store
            .action_call_current(&bridge("jira"), &key, post, true)
            .unwrap()
    );
    assert!(
        !store
            .action_call_current(&id, &key, post + 1, true)
            .unwrap()
    );
    assert!(!store.action_call_current(&id, &key, post, false).unwrap());
    store.set_bridge_enabled(&id, false, t("11:24")).unwrap();
    assert!(!store.action_call_current(&id, &key, post, true).unwrap());
    store.set_bridge_enabled(&id, true, t("11:24")).unwrap();
    let get = get_call(
        &store
            .post_answered(&key, post, PostAnswer::NoAnswer("lost".into()), t("11:24"))
            .unwrap(),
    );
    assert!(!store.action_call_current(&id, &key, post, true).unwrap());
    assert!(!store.action_call_current(&id, &key, get, true).unwrap());
    assert!(store.action_call_current(&id, &key, get, false).unwrap());
    change_sender(&mut store);
    assert!(!store.action_call_current(&id, &key, get, false).unwrap());
    assert!(!calls_out(
        &store
            .get_answered(&key, get, GetAnswer::NotFound, t("11:25"))
            .unwrap()
    ));
    assert_eq!(calls(&store, &key).len(), 2);
}

#[test]
fn a_sender_change_blocks_delayed_posts_and_gets_but_keeps_resolution() {
    use armageddon_proto::local_api::proposals::AnswerUnknown;
    for answer in [
        PostAnswer::NotDelivered("offline".into()),
        PostAnswer::NoAnswer("lost".into()),
        PostAnswer::Reply(ActionReply::Accepted),
    ] {
        let (mut store, card_id, key, call) = one();
        let id = bridge("slack");
        let missed = matches!(answer, PostAnswer::NotDelivered(_));
        change_sender(&mut store);
        assert!(!store.action_call_current(&id, &key, call, true).unwrap());
        assert!(!calls_out(
            &store.post_answered(&key, call, answer, t("11:25")).unwrap()
        ));
        assert!(!calls_out(&store.resume(t("11:26")).unwrap()));
        assert!(!calls_out(&store.wake(t("11:54")).unwrap()));
        assert!(!calls_out(
            &store
                .check_action(
                    &CheckAction {
                        bridge: id.clone(),
                        idempotency_key: key.clone(),
                    },
                    t("11:55")
                )
                .unwrap()
        ));
        assert!(!calls_out(&store.bridge_hello(&id, t("11:56")).unwrap()));
        assert_eq!(calls(&store, &key).len(), 1);
        if missed {
            assert_eq!(state(&store, &key), ActionState::Expired);
        } else {
            assert_eq!(state(&store, &key), ActionState::Unknown);
            let (brief, out) = store
                .answer_unknown(
                    &AnswerUnknown {
                        id: card_id,
                        posted: false,
                    },
                    t("11:57"),
                )
                .unwrap();
            assert!(matches!(brief.state, ProposalState::Failed { .. }));
            assert!(!calls_out(&out));
            let late = outcome(&key, ActionStatus::Succeeded, t("11:25"));
            let (_, out) = store.outcome_pushed(&id, late, t("11:58")).unwrap();
            assert!(!calls_out(&out));
            assert_eq!(state(&store, &key), ActionState::Succeeded);
        }
    }
}

#[test]
fn a_current_sender_can_still_resume_check_and_reach_the_deadline() {
    let id = bridge("slack");
    let (mut store, _, key, post) = one();
    let resume = get_call(&store.resume(t("11:25")).unwrap());
    assert!(!store.action_call_current(&id, &key, post, true).unwrap());
    assert!(store.action_call_current(&id, &key, resume, false).unwrap());
    store
        .get_answered(
            &key,
            resume,
            GetAnswer::Reply(ActionReply::Pending),
            t("11:26"),
        )
        .unwrap();
    assert!(!store.action_call_current(&id, &key, resume, false).unwrap());
    let deadline = get_call(&store.wake(t("11:54")).unwrap());
    assert!(
        store
            .action_call_current(&id, &key, deadline, false)
            .unwrap()
    );
    store
        .get_answered(
            &key,
            deadline,
            GetAnswer::NoAnswer("lost".into()),
            t("11:54"),
        )
        .unwrap();
    let check = get_call(
        &store
            .check_action(
                &CheckAction {
                    bridge: id.clone(),
                    idempotency_key: key.clone(),
                },
                t("11:55"),
            )
            .unwrap(),
    );
    assert!(store.action_call_current(&id, &key, check, false).unwrap());
    store.mark_bridge_removing(&id).unwrap();
    assert!(!store.action_call_current(&id, &key, check, false).unwrap());
}
