//! A key the bridge acknowledged (SPEC §9.5): a `404` within its 7 days means the bridge lost
//! its store, never that the action didn't arrive. It is never sent again and never expires.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::recent::CheckAction;
use armageddon_proto::{ActionReply, ErrorCode, ErrorDetail};

use super::*;
use crate::effects::{GetAnswer, PostAnswer};
use crate::store::proposals::tests::bridge;

#[track_caller]
fn lost_store(out: &Executed) {
    assert!(!calls_out(out), "never sent again: {out:?}");
    assert!(
        out.effects.iter().any(
            |e| matches!(e, Effect::Anomaly { what, .. } if what.contains("then answered 404"))
        ),
        "an anomaly: {out:?}"
    );
}

fn check(store: &mut Store, key: &IdempotencyKey, now: jiff::Timestamp) -> u32 {
    let check = CheckAction {
        bridge: bridge("slack"),
        idempotency_key: key.clone(),
    };
    get_call(&store.check_action(&check, now).unwrap())
}

fn posts(store: &Store, key: &IdempotencyKey) -> usize {
    calls(store, key)
        .iter()
        .filter(|(c, _, _)| c == "post")
        .count()
}

/// R1: `202`, the daemon restarts, and its Get hears 404 before the deadline.
#[test]
fn accepted_then_a_404_at_resume_is_unknown() {
    let (mut store, id, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let out = store.resume(t("11:25")).unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, t("11:25"))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert!(matches!(card(&store, &id), ProposalState::Unknown { .. }));
    assert_eq!(posts(&store, &key), 1);
}

/// R3: `202`, the Get after the deadline hears `pending` (unknown), then a Check's 404.
#[test]
fn accepted_unknown_then_a_checks_404_never_expires() {
    let (mut store, id, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let out = store.wake(t("11:54")).unwrap();
    store
        .get_answered(
            &key,
            get_call(&out),
            GetAnswer::Reply(ActionReply::Pending),
            t("11:54"),
        )
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Unknown);
    let get = check(&mut store, &key, t("12:30"));
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("12:30"))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert!(matches!(card(&store, &id), ProposalState::Unknown { .. }));
}

/// A Post answered `pending`, then the loop's Get hears 404 before the deadline: no Post.
#[test]
fn pending_then_a_404_is_never_sent_again() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Pending),
            at("11:24", 1),
        )
        .unwrap();
    // The Get the loop makes: after a restart.
    let out = store.resume(at("11:24", 5)).unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, at("11:24", 6))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert_eq!(posts(&store, &key), 1);
}

/// A 409, then a Check's 404 past the deadline: still unknown, never expired.
#[test]
fn a_409_then_a_late_404_stays_unknown() {
    let (mut store, _, key, call) = one();
    let error = ErrorDetail::new(ErrorCode::Conflict, "another body");
    store
        .post_answered(&key, call, PostAnswer::Conflict(error), at("11:24", 1))
        .unwrap();
    let get = check(&mut store, &key, t("12:00"));
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("12:00"))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// A Get's `pending` acknowledges the key too, and past the bridge's 7 days a 404 proves
/// nothing and is no anomaly.
#[test]
fn past_seven_days_a_404_is_no_anomaly() {
    let (mut store, _, key, call) = one();
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("reset".into()),
            at("11:24", 1),
        )
        .unwrap();
    store
        .get_answered(
            &key,
            get_call(&out),
            GetAnswer::Reply(ActionReply::Pending),
            at("11:24", 2),
        )
        .unwrap();
    let out = store.wake(t("11:54")).unwrap();
    store
        .get_answered(
            &key,
            get_call(&out),
            GetAnswer::Reply(ActionReply::Pending),
            t("11:54"),
        )
        .unwrap();
    let week = t("11:24")
        .checked_add(SignedDuration::from_hours(7 * 24))
        .unwrap()
        .checked_add(SignedDuration::from_mins(1))
        .unwrap();
    let get = check(&mut store, &key, week);
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, week)
        .unwrap();
    assert!(out.effects.is_empty(), "{out:?}");
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// F2: the 7 days count from the first Post that may have reached the bridge. P1 and P2 went
/// unanswered, then it is unknown; at first + 7 days + 1 minute (before last + 7 days) a
/// hello's 404 proves nothing.
#[test]
fn seven_days_count_from_the_first_post() {
    let (mut store, _, key, call) = one();
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("reset".into()),
            at("11:24", 1),
        )
        .unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, t("11:30"))
        .unwrap();
    let (p2, _) = post(&out);
    let out = store
        .post_answered(
            &key,
            p2,
            PostAnswer::NoAnswer("reset".into()),
            at("11:30", 1),
        )
        .unwrap();
    let mut out = store
        .get_answered(
            &key,
            get_call(&out),
            GetAnswer::NoAnswer("timeout".into()),
            at("11:30", 2),
        )
        .unwrap();
    // Asked again within the window, never answered: unknown when it closes.
    let mut now = at("11:30", 2);
    while state(&store, &key) != ActionState::Unknown {
        if !calls_out(&out) {
            now = store.next_wake().unwrap().unwrap().as_jiff();
            out = store.wake(now).unwrap();
            continue;
        }
        out = store
            .get_answered(
                &key,
                get_call(&out),
                GetAnswer::NoAnswer("timeout".into()),
                now,
            )
            .unwrap();
    }
    assert!(
        store
            .connection()
            .query_row(
                "SELECT acked_at IS NULL FROM actions WHERE idempotency_key = ?1",
                [key.as_str()],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
    );
    let then = t("11:25")
        .checked_add(SignedDuration::from_hours(7 * 24))
        .unwrap();
    let out = store.bridge_hello(&bridge("slack"), then).unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, then)
        .unwrap();
    assert!(out.effects.is_empty(), "{out:?}");
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// No Post ever connected, yet the bridge says `pending` to a Check: it holds the key. A restart
/// (which sends what never connected) doesn't send it.
#[test]
fn a_key_held_though_never_connected_is_not_sent_at_resume() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("refused".into()),
            at("11:24", 1),
        )
        .unwrap();
    let get = check(&mut store, &key, at("11:24", 2));
    store
        .get_answered(
            &key,
            get,
            GetAnswer::Reply(ActionReply::Pending),
            at("11:24", 3),
        )
        .unwrap();
    let out = store.resume(at("11:24", 4)).unwrap();
    assert!(
        !out.effects.iter().any(|e| matches!(e, Effect::Post { .. })),
        "{out:?}"
    );
    assert_eq!(posts(&store, &key), 1);
}

/// An outcome the bridge pushed acknowledges the key: a 404 after it is its lost store.
#[test]
fn a_pushed_outcome_acknowledges_the_key() {
    let (mut store, _, key, call) = one();
    let reset = PostAnswer::NoAnswer("reset".into());
    let out = store
        .post_answered(&key, call, reset, at("11:24", 1))
        .unwrap();
    let unknown = outcome(
        &key,
        armageddon_proto::ActionStatus::Unknown,
        at("11:24", 2),
    );
    store
        .outcome_pushed(&bridge("slack"), unknown, at("11:24", 2))
        .unwrap();
    // The loop's Get, in flight, ends unanswered.
    let timeout = GetAnswer::NoAnswer("timeout".into());
    store
        .get_answered(&key, get_call(&out), timeout, at("11:24", 3))
        .unwrap();
    let get = check(&mut store, &key, t("12:00"));
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("12:00"))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// A Check of an action the executor settled as never begun, answered `pending` or final: the
/// store call never fails, and the answer is taken as the action may take it.
fn checked_after(
    setup: super::table::Setup,
    answer: impl FnOnce(&IdempotencyKey, jiff::Timestamp) -> GetAnswer,
) -> (Store, IdempotencyKey, Executed) {
    let (mut store, _, key, now) = super::table::set_up(setup);
    let now = now.max(t("11:44"));
    let get = check(&mut store, &key, now);
    let answer = answer(&key, now);
    let out = store
        .get_answered(&key, get, answer, now)
        .expect("the store takes the answer");
    (store, key, out)
}

fn pending(_: &IdempotencyKey, _: jiff::Timestamp) -> GetAnswer {
    GetAnswer::Reply(ActionReply::Pending)
}

fn finished(
    status: armageddon_proto::ActionStatus,
) -> impl Fn(&IdempotencyKey, jiff::Timestamp) -> GetAnswer {
    move |key, now| GetAnswer::Reply(final_reply(outcome(key, status, now)))
}

fn acked_at(store: &Store, key: &IdempotencyKey) -> Option<i64> {
    store
        .connection()
        .query_row(
            "SELECT acked_at FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

fn anomalies(out: &Executed) -> usize {
    out.effects
        .iter()
        .filter(|e| matches!(e, Effect::Anomaly { .. }))
        .count()
}

/// The lead's reproduction: 404 past the deadline (expired), then the bridge says `pending`.
/// It holds the key after all: it may still happen, so unknown, acknowledged, with an anomaly.
#[test]
fn expired_after_a_post_then_pending_is_unknown() {
    use super::table::Setup;
    let (store, key, out) = checked_after(Setup::ExpiredAfter, pending);
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert!(acked_at(&store, &key).is_some());
    assert_eq!(anomalies(&out), 1, "{out:?}");
    assert!(!calls_out(&out));
}

/// Expired after a Post, then `final: failed`: it agrees nothing happened; no acknowledgement.
#[test]
fn expired_after_a_post_then_failed_stays_expired() {
    use super::table::Setup;
    let (store, key, out) = checked_after(
        Setup::ExpiredAfter,
        finished(armageddon_proto::ActionStatus::Failed),
    );
    assert_eq!(state(&store, &key), ActionState::Expired);
    assert_eq!(acked_at(&store, &key), None);
    assert_eq!(anomalies(&out), 0, "{out:?}");
}

/// Expired after a Post, then `final: succeeded`: recorded, then acknowledged.
#[test]
fn expired_after_a_post_then_succeeded_is_recorded() {
    use super::table::Setup;
    let (store, key, out) = checked_after(
        Setup::ExpiredAfter,
        finished(armageddon_proto::ActionStatus::Succeeded),
    );
    assert_eq!(state(&store, &key), ActionState::Succeeded);
    assert!(acked_at(&store, &key).is_some());
    assert_eq!(anomalies(&out), 1, "{out:?}");
}

/// Never reached the bridge (never connected, or not sent), yet it claims the key: an anomaly,
/// and nothing changes.
#[test]
fn never_reached_then_the_bridge_claims_it_changes_nothing() {
    use super::table::Setup;
    for (setup, was) in [
        (Setup::ExpiredNever, ActionState::Expired),
        (Setup::NotSent, ActionState::NotSent),
    ] {
        for failed in [false, true] {
            let (store, key, out) = if failed {
                checked_after(setup, finished(armageddon_proto::ActionStatus::Failed))
            } else {
                checked_after(setup, pending)
            };
            assert_eq!(state(&store, &key), was, "{setup:?}");
            assert_eq!(acked_at(&store, &key), None, "{setup:?}");
            assert_eq!(anomalies(&out), 1, "{setup:?}: {out:?}");
        }
    }
}

/// A Post slow at the bridge, a later one refused with 422 past the deadline, then the slow one
/// taken and refused as queued past its deadline: the bridge's `pending` changes nothing, and
/// its `rejected` agrees with the 422.
#[test]
fn refused_then_held_by_a_slow_post_stays_rejected() {
    use super::table::Setup;
    let (mut store, key, out) = checked_after(Setup::Rejected, pending);
    assert_eq!(state(&store, &key), ActionState::Rejected);
    assert_eq!(acked_at(&store, &key), None);
    assert_eq!(anomalies(&out), 1, "{out:?}");
    let mut late = outcome(&key, armageddon_proto::ActionStatus::Rejected, t("11:45"));
    late.error = Some(ErrorDetail::new(
        ErrorCode::Expired,
        "queued past its deadline",
    ));
    let (pushed, out) = store
        .outcome_pushed(&bridge("slack"), late, t("11:45"))
        .unwrap();
    assert_eq!(pushed, crate::effects::Pushed::Duplicate);
    assert!(out.effects.is_empty(), "{out:?}");
    assert_eq!(state(&store, &key), ActionState::Rejected);
}

/// The Get after the deadline hears `pending` for an action the bridge never acknowledged
/// before (only 404s and no answers): that `pending` acknowledges it, so a later 404 keeps it
/// unknown.
#[test]
fn the_deadline_gets_pending_acknowledges_the_key() {
    let (mut store, _, key, call) = one();
    let reset = || PostAnswer::NoAnswer("reset".into());
    let out = store
        .post_answered(&key, call, reset(), at("11:24", 1))
        .unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, at("11:24", 2))
        .unwrap();
    let (p2, _) = post(&out);
    let mut out = store
        .post_answered(&key, p2, reset(), at("11:24", 3))
        .unwrap();
    // The bridge answered (a 404): when the window closes, the Get after the deadline decides.
    let mut now = at("11:24", 3);
    while store.next_wake().unwrap().map(|w| w.as_jiff()) != Some(t("11:54")) {
        if calls_out(&out) {
            let timeout = GetAnswer::NoAnswer("timeout".into());
            out = store
                .get_answered(&key, get_call(&out), timeout, now)
                .unwrap();
        } else {
            now = store.next_wake().unwrap().unwrap().as_jiff();
            out = store.wake(now).unwrap();
        }
    }
    assert_eq!(acked_at(&store, &key), None);
    let out = store.wake(t("11:54")).unwrap();
    let pending = GetAnswer::Reply(ActionReply::Pending);
    store
        .get_answered(&key, get_call(&out), pending, t("11:54"))
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert!(acked_at(&store, &key).is_some());
    let get = check(&mut store, &key, t("12:30"));
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("12:30"))
        .unwrap();
    lost_store(&out);
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// The bridge's own `rejected` acknowledges the key, however it comes first: a 404 after it
/// is the bridge's lost store, and a changed final answer is a conflict.
fn own_rejected_then(store: &mut Store, key: &IdempotencyKey) {
    assert_eq!(state(store, key), ActionState::Rejected);
    assert!(acked_at(store, key).is_some(), "acknowledged");
    let get = check(store, key, t("12:30"));
    let out = store
        .get_answered(key, get, GetAnswer::NotFound, t("12:30"))
        .unwrap();
    assert!(
        out.effects.iter().any(
            |e| matches!(e, Effect::Anomaly { what, .. } if what.contains("then answered 404"))
        ),
        "the 404 is flagged: {out:?}"
    );
    let changed = outcome(key, armageddon_proto::ActionStatus::Failed, at("12:31", 0));
    let (pushed, _) = store
        .outcome_pushed(&bridge("slack"), changed, t("12:31"))
        .unwrap();
    assert_eq!(pushed, crate::effects::Pushed::Conflict);
}

/// The lead's reproduction: a Post's 200 with the bridge's `rejected`.
#[test]
fn a_bridges_own_rejected_in_a_posts_answer_is_acknowledged() {
    let (mut store, _, key, call) = one();
    let o = outcome(
        &key,
        armageddon_proto::ActionStatus::Rejected,
        at("11:24", 1),
    );
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(final_reply(o)),
            at("11:24", 1),
        )
        .unwrap();
    own_rejected_then(&mut store, &key);
}

#[test]
fn a_bridges_own_rejected_in_a_gets_answer_is_acknowledged() {
    let (mut store, _, key, call) = one();
    let reset = PostAnswer::NoAnswer("reset".into());
    let out = store
        .post_answered(&key, call, reset, at("11:24", 1))
        .unwrap();
    let o = outcome(
        &key,
        armageddon_proto::ActionStatus::Rejected,
        at("11:24", 2),
    );
    store
        .get_answered(
            &key,
            get_call(&out),
            GetAnswer::Reply(final_reply(o)),
            at("11:24", 2),
        )
        .unwrap();
    own_rejected_then(&mut store, &key);
}

#[test]
fn a_bridges_own_rejected_pushed_is_acknowledged() {
    let (mut store, _, key, call) = one();
    let reset = PostAnswer::NoAnswer("reset".into());
    let out = store
        .post_answered(&key, call, reset, at("11:24", 1))
        .unwrap();
    let o = outcome(
        &key,
        armageddon_proto::ActionStatus::Rejected,
        at("11:24", 2),
    );
    store
        .outcome_pushed(&bridge("slack"), o, at("11:24", 2))
        .unwrap();
    // The loop's Get, in flight, ends unanswered.
    let timeout = GetAnswer::NoAnswer("timeout".into());
    store
        .get_answered(&key, get_call(&out), timeout, at("11:24", 3))
        .unwrap();
    own_rejected_then(&mut store, &key);
}

/// A 422, then the bridge's own final `rejected` (the slow Post's): a duplicate, and the key
/// stays refused, never acknowledged.
#[test]
fn refused_then_a_final_rejected_stays_refused() {
    use super::table::Setup;
    let (store, key, out) = checked_after(
        Setup::Rejected,
        finished(armageddon_proto::ActionStatus::Rejected),
    );
    assert_eq!(state(&store, &key), ActionState::Rejected);
    assert_eq!(acked_at(&store, &key), None);
    assert_eq!(anomalies(&out), 0, "{out:?}");
}

/// A 422, then a final `succeeded` from the bridge: a conflict with an anomaly, and the key
/// stays refused (a conflict acknowledges nothing).
#[test]
fn refused_then_a_final_succeeded_stays_refused() {
    use super::table::Setup;
    let (store, key, out) = checked_after(
        Setup::Rejected,
        finished(armageddon_proto::ActionStatus::Succeeded),
    );
    assert_eq!(state(&store, &key), ActionState::Rejected);
    assert_eq!(acked_at(&store, &key), None);
    assert_eq!(anomalies(&out), 1, "{out:?}");
}

/// A final answer that isn't the key's own still says the bridge answered for the key: it goes
/// through what `pending` would do. Expired after a Post: unknown, two anomalies. Never
/// reached, or refused: two anomalies, nothing changes.
#[test]
fn an_invalid_final_is_taken_as_held() {
    use super::table::Setup;
    let other: IdempotencyKey = "act_01JFK000000000000000000099".try_into().unwrap();
    let invalid = |_: &IdempotencyKey, now| {
        GetAnswer::Reply(final_reply(outcome(
            &other,
            armageddon_proto::ActionStatus::Succeeded,
            now,
        )))
    };
    for (setup, after, acked) in [
        (Setup::ExpiredAfter, ActionState::Unknown, true),
        (Setup::ExpiredNever, ActionState::Expired, false),
        (Setup::NotSent, ActionState::NotSent, false),
        (Setup::Rejected, ActionState::Rejected, false),
    ] {
        let (store, key, out) = checked_after(setup, invalid);
        assert_eq!(state(&store, &key), after, "{setup:?}");
        assert_eq!(acked_at(&store, &key).is_some(), acked, "{setup:?}");
        assert_eq!(anomalies(&out), 2, "{setup:?}: {out:?}");
    }
}
