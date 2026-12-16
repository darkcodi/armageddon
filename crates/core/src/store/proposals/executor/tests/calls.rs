//! The edges of the loop: a bridge that never connects, one that never answers, 404s that
//! prove nothing, a 409, your answer and the bridge's after it, and the most calls one action
//! can make.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::proposals::{AnswerUnknown, ConfirmedBy};
use armageddon_proto::{ActionReply, ActionStatus, ErrorCode, ErrorDetail};

use super::*;
use crate::effects::{GetAnswer, PostAnswer, Pushed};
use crate::store::proposals::tests::bridge;

/// Drives `store` with `answer` deciding each call's answer, from `out` at `now` until `until`.
fn drive(
    store: &mut Store,
    out: Executed,
    now: jiff::Timestamp,
    until: jiff::Timestamp,
    mut answer: impl FnMut(&Effect, jiff::Timestamp) -> Option<Result<PostAnswer, GetAnswer>>,
) -> jiff::Timestamp {
    let mut queue: Vec<Effect> = out.effects;
    let mut now = now;
    loop {
        if let Some(effect) = queue.pop() {
            let reply = answer(&effect, now);
            let more = match (&effect, reply) {
                (Effect::Post { key, call, .. }, Some(Ok(a))) => {
                    store.post_answered(key, *call, a, now).unwrap()
                }
                (Effect::Get { key, call, .. }, Some(Err(a))) => {
                    store.get_answered(key, *call, a, now).unwrap()
                }
                _ => Executed::default(),
            };
            queue.extend(
                more.effects
                    .into_iter()
                    .filter(|e| matches!(e, Effect::Post { .. } | Effect::Get { .. })),
            );
            continue;
        }
        match store.next_wake().unwrap() {
            Some(at) if at.as_jiff() <= until => {
                now = now.max(at.as_jiff());
                queue.extend(store.wake(now).unwrap().effects);
            }
            _ => return now,
        }
    }
}

fn first_post(store: &Store, key: &IdempotencyKey, call: u32) -> Executed {
    Executed {
        effects: vec![Effect::Post {
            bridge: bridge("slack"),
            key: key.clone(),
            body: body(store, key),
            call,
        }],
        ..Executed::default()
    }
}

#[test]
fn a_bridge_down_throughout_never_makes_it_unknown() {
    let (mut store, id, key, call) = one();
    let out = first_post(&store, &key, call);
    let mut posts = 0;
    drive(&mut store, out, t("11:24"), t("13:00"), |e, _| match e {
        Effect::Post { .. } => {
            posts += 1;
            Some(Ok(PostAnswer::NotDelivered("refused".into())))
        }
        _ => Some(Err(GetAnswer::NoAnswer("down".into()))),
    });
    assert_eq!(state(&store, &key), ActionState::Expired);
    assert!(matches!(card(&store, &id), ProposalState::Expired { .. }));
    assert!(posts > 5, "tried again until the deadline: {posts}");
    let all = calls(&store, &key);
    assert!(
        all.iter()
            .all(|(c, _, a)| c == "post" && a.as_deref() == Some("not_delivered")),
        "{all:?}"
    );
}

/// The bridge comes back mid-way: its hello sends at once, and the action goes.
#[test]
fn a_hello_sends_what_waited_for_the_bridge() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::NotDelivered("refused".into()),
            at("11:24", 1),
        )
        .unwrap();
    let out = store
        .bridge_hello(&bridge("slack"), at("11:24", 1))
        .unwrap();
    let (again, bytes) = post(&out);
    assert_eq!(bytes, body(&store, &key));
    store
        .post_answered(
            &key,
            again,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 2),
        )
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Accepted);
}

/// The bridge never answers a connected Post: the executor asks within the 10 minutes, then the
/// action is unknown at once (§17.2), and the card asks *Did it post?*
#[test]
fn no_answer_for_ten_minutes_is_unknown() {
    let (mut store, id, key, call) = one();
    let out = first_post(&store, &key, call);
    let end = drive(&mut store, out, t("11:24"), t("13:00"), |e, _| match e {
        Effect::Post { .. } => Some(Ok(PostAnswer::NoAnswer("reset".into()))),
        _ => Some(Err(GetAnswer::NoAnswer("timeout".into()))),
    });
    assert!(end <= t("11:35"), "unknown when the window closes: {end}");
    assert_eq!(state(&store, &key), ActionState::Unknown);
    assert!(matches!(card(&store, &id), ProposalState::Unknown { .. }));
    let posts = calls(&store, &key)
        .iter()
        .filter(|(c, _, _)| c == "post")
        .count();
    assert_eq!(
        posts, 1,
        "a Post with no answer is never sent again blindly"
    );
}

/// After 7 days a 404 proves nothing: the action is unknown, never expired.
#[test]
fn a_404_after_seven_days_is_unknown() {
    let (mut store, _, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let later = t("11:24")
        .checked_add(SignedDuration::from_hours(8 * 24))
        .unwrap();
    let out = store.resume(later).unwrap();
    store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, later)
        .unwrap();
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// A 409 on our own Post: unknown, an anomaly, and the key never sent again. The bridge's word
/// on a later Get settles it.
#[test]
fn a_409_is_unknown_and_never_sent_again() {
    let (mut store, id, key, call) = one();
    let error = ErrorDetail::new(ErrorCode::Conflict, "another body");
    let out = store
        .post_answered(&key, call, PostAnswer::Conflict(error), at("11:24", 1))
        .unwrap();
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::Anomaly { .. }))
    );
    assert!(!calls_out(&out));
    assert!(matches!(card(&store, &id), ProposalState::Unknown { .. }));
    let out = store.bridge_hello(&bridge("slack"), t("11:30")).unwrap();
    let get = get_call(&out);
    let out = store
        .get_answered(&key, get, GetAnswer::NotFound, t("11:30"))
        .unwrap();
    assert!(!calls_out(&out), "never sent again: {out:?}");
    assert_eq!(state(&store, &key), ActionState::Unknown);
}

/// You answer No and approve a retry; the bridge then says the first succeeded. Its word is
/// recorded for that action; the card follows the retry; both stand.
#[test]
fn the_bridge_settles_after_your_answer() {
    let (mut store, id, key, call) = one();
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Unknown, at("11:24", 2)),
            at("11:24", 2),
        )
        .unwrap();
    let (brief, _) = store
        .answer_unknown(
            &AnswerUnknown {
                id: id.clone(),
                posted: false,
            },
            t("11:26"),
        )
        .unwrap();
    assert!(matches!(
        brief.state,
        ProposalState::Failed {
            confirmed: ConfirmedBy::You,
            ..
        }
    ));
    let retry = store
        .approve(&approve_params(&store, &id), t("11:27"))
        .unwrap();
    let Some(Effect::Post { key: second, .. }) = retry.effects.first() else {
        panic!("{retry:?}")
    };
    assert_ne!(*second, key);
    let (pushed, out) = store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Succeeded, t("11:28")),
            t("11:28"),
        )
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    assert!(out.changed.is_empty(), "the card follows the retry");
    assert!(matches!(
        store.action_state(&key).unwrap(),
        Some(ProposalState::Sent {
            confirmed: ConfirmedBy::Bridge,
            ..
        })
    ));
    assert!(matches!(card(&store, &id), ProposalState::Sending { .. }));
}

/// Without a retry, the bridge's word after yours moves the card, `confirmed: bridge`.
#[test]
fn the_bridges_word_wins_over_yours() {
    let (mut store, id, key, call) = one();
    let error = ErrorDetail::new(ErrorCode::Conflict, "another body");
    store
        .post_answered(&key, call, PostAnswer::Conflict(error), at("11:24", 1))
        .unwrap();
    store
        .answer_unknown(
            &AnswerUnknown {
                id: id.clone(),
                posted: true,
            },
            t("11:26"),
        )
        .unwrap();
    let (pushed, out) = store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Failed, t("11:28")),
            t("11:28"),
        )
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    assert_eq!(out.changed.len(), 1);
    assert!(matches!(
        card(&store, &id),
        ProposalState::Failed {
            confirmed: ConfirmedBy::Bridge,
            ..
        }
    ));
}

/// The most rows `action_calls` holds for one action, against bridges that answer as badly as
/// they can: refusing connections and saying hello at once after each (flapping), resetting
/// Posts, leaving Gets unanswered, answering `pending` then `404`, or `404` now and then to a key
/// it never acknowledged. The bound holds, and the action still ends.
#[test]
fn one_action_makes_a_bounded_number_of_calls() {
    let mut most = 0;
    for adversary in 0..5u32 {
        let (mut store, _, key, call) = one();
        let mut queue = first_post(&store, &key, call).effects;
        let mut now = t("11:24");
        let mut n = 0u32;
        for _ in 0..10_000 {
            let Some(effect) = queue.pop() else {
                match store.next_wake().unwrap() {
                    Some(at) => {
                        now = now.max(at.as_jiff());
                        queue.extend(store.wake(now).unwrap().effects);
                        continue;
                    }
                    None => break,
                }
            };
            n += 1;
            now = now.checked_add(SignedDuration::from_millis(100)).unwrap();
            let more = match effect {
                Effect::Post { key, call, .. } => {
                    let answer = match (adversary, n % 3) {
                        (0 | 2, _) | (3, 0) => PostAnswer::NotDelivered("refused".into()),
                        _ => PostAnswer::NoAnswer("reset".into()),
                    };
                    let flapping = matches!(answer, PostAnswer::NotDelivered(_));
                    let mut out = store.post_answered(&key, call, answer, now).unwrap();
                    if flapping {
                        out.effects
                            .extend(store.bridge_hello(&bridge("slack"), now).unwrap().effects);
                    }
                    out
                }
                Effect::Get { key, call, .. } => {
                    let answer = match (adversary, n % 3) {
                        (1 | 3, 0) => GetAnswer::Reply(ActionReply::Pending),
                        (1 | 3, 1) | (4, 0) => GetAnswer::NotFound,
                        _ => GetAnswer::NoAnswer("timeout".into()),
                    };
                    store.get_answered(&key, call, answer, now).unwrap()
                }
                _ => Executed::default(),
            };
            queue.extend(
                more.effects
                    .into_iter()
                    .filter(|e| matches!(e, Effect::Post { .. } | Effect::Get { .. })),
            );
        }
        let all = calls(&store, &key);
        let reached = all
            .iter()
            .filter(|(c, _, a)| c == "post" && a.as_deref() != Some("not_delivered"))
            .count();
        assert!(reached <= 5, "{adversary}: {reached} Posts reached");
        assert!(
            all.len() <= super::super::MAX_CALLS,
            "{adversary}: {} rows",
            all.len()
        );
        assert!(!state(&store, &key).open(), "{adversary}: it ends");
        let posts = all.iter().filter(|(c, _, _)| c == "post").count();
        if adversary == 4 {
            // Never acknowledged: 404s send again, up to five that may reach it.
            assert_eq!(reached, 5, "{adversary}");
        } else if adversary % 2 == 1 {
            // `pending` acknowledged the key: its 404 is the bridge's lost store, never a
            // reason to send again.
            assert_eq!(
                (posts, state(&store, &key)),
                (1, ActionState::Unknown),
                "{adversary}"
            );
        } else {
            assert_eq!(
                (reached, state(&store, &key)),
                (0, ActionState::Expired),
                "{adversary}"
            );
        }
        most = most.max(all.len());
        eprintln!(
            "adversary {adversary}: {} rows, {} Posts, {reached} reached, ends {:?}",
            all.len(),
            all.iter().filter(|(c, _, _)| c == "post").count(),
            state(&store, &key)
        );
    }
    eprintln!("the most rows for one action: {most}");
}

/// *Check* never sends the action again, whatever it hears: a 404 before the deadline on an
/// action still with the executor changes nothing.
#[test]
fn a_check_never_sends() {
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
            GetAnswer::NoAnswer("timeout".into()),
            at("11:24", 2),
        )
        .unwrap();
    let check = armageddon_proto::local_api::recent::CheckAction {
        bridge: bridge("slack"),
        idempotency_key: key.clone(),
    };
    let out = store.check_action(&check, at("11:24", 3)).unwrap();
    let out = store
        .get_answered(&key, get_call(&out), GetAnswer::NotFound, at("11:24", 4))
        .unwrap();
    assert!(!calls_out(&out), "{out:?}");
    assert_eq!(state(&store, &key), ActionState::Sent);
    assert!(store.next_wake().unwrap().is_some(), "its own loop goes on");
}
