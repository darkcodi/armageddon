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
