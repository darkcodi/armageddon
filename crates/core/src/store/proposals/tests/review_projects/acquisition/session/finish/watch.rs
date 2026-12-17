use super::*;
use crate::effects::Ended;
use crate::store::proposals::tests::results::outcome;
use armageddon_proto::{ActionStatus, IdempotencyKey};

fn posted(s: &mut Store) -> (Attempt, ReviewFinished, Vec<IdempotencyKey>) {
    let a = started(s, &["old", "new"], 0);
    charged(s);
    level(s, Level::Auto);
    let out = a.finish(s).unwrap();
    let keys = out
        .executed
        .effects
        .iter()
        .map(|effect| {
            let Effect::Post { key, .. } = effect else {
                panic!("expected POST")
            };
            key.clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(keys.len(), 2);
    assert_eq!(count(s, "watches"), 0);
    (a, out, keys)
}
fn confirmed(s: &mut Store, key: &IdempotencyKey) -> Executed {
    let mut success = outcome(key, ActionStatus::Succeeded, t("11:37"));
    success.receipt = None;
    s.outcome_pushed(&bridge("gitlab"), success, t("11:39"))
        .unwrap()
        .1
}
fn comment(id: &str, at: &str) -> Value {
    let mut e = event(id, at);
    e["kind"] = json!("change.commented");
    e
}
fn arrive(s: &mut Store, e: Value) -> Executed {
    push(s, "gitlab", vec![e], t("11:40"))
}
#[test]
fn review_watch_begins_once_on_the_first_success_and_only_another_human_on_this_change_fires_it() {
    let mut s = connected();
    let (a, _, keys) = posted(&mut s);
    let out = confirmed(&mut s, &keys[1]);
    assert_eq!(count(&s, "watches"), 1);
    assert_eq!(out.workstreams, [a.claim.workstream.unwrap()]);
    assert!(matches!(out.effects.as_slice(), [Effect::WakeAt { .. }]));
    let mut other = comment("passing", "11:40");
    other["subject"] = json!("gitlab:mr:pay/api!119");
    other["refs"] = json!([MR]);
    assert!(arrive(&mut s, other).watches.is_empty());
    for field in ["is_me", "is_bot"] {
        let mut e = comment(field, "11:40");
        e["actor"][field] = json!(true);
        assert!(arrive(&mut s, e).watches.is_empty());
    }
    assert!(arrive(&mut s, comment("old", "11:36")).watches.is_empty());
    let fired = arrive(&mut s, comment("new", "11:40"));
    assert_eq!(fired.watches.len(), 1);
    assert!(confirmed(&mut s, &keys[1]).watches.is_empty());
    assert!(confirmed(&mut s, &keys[0]).watches.is_empty());
    assert_eq!(count(&s, "watches"), 1);
    assert!(arrive(&mut s, comment("again", "11:40")).watches.is_empty());
}

#[test]
fn review_watch_catches_the_latest_during_call_comment_on_a_tie() {
    let mut s = connected();
    report(&mut s, vec![comment("before", "11:37")]);
    let (_, _, keys) = posted(&mut s);
    for id in ["before", "one", "two"] {
        assert!(
            push(&mut s, "gitlab", vec![comment(id, "11:37")], t("11:37"))
                .watches
                .is_empty()
        );
    }
    assert_eq!(count(&s, "watches"), 0);
    let out = confirmed(&mut s, &keys[0]);
    assert_eq!(out.watches.len(), 1);
    assert!(
        matches!(&out.watches[0].ended,Ended::Fired {event,..} if event.as_str()=="gitlab:note:two")
    );
    assert!(out.effects.is_empty());
}

use crate::effects::{GetAnswer, PostAnswer};
use armageddon_proto::local_api::{
    WorkstreamId,
    proposals::AnswerUnknown,
    workstreams::{GetWorkstream, SetWorkstreamState, WorkstreamState},
};
use armageddon_proto::{ActionReply, Timestamp};

fn waiting(s: &Store, ws: &WorkstreamId) -> usize {
    s.workstream(&GetWorkstream { id: ws.clone() })
        .unwrap()
        .waiting_on
        .len()
}

#[test]
fn review_watch_v34_keeps_old_success_quiet_and_accepts_a_first_success_after_restart() {
    for prior in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review");
        let mut s = Store::open(&path).unwrap();
        populate(&mut s);
        setup(&mut s);
        let (a, _, keys) = posted(&mut s);
        let ws = a.claim.workstream.unwrap();
        if prior {
            // V34 did not track the call or arm a watch.
            s.connection()
                .execute("DELETE FROM review_posts", [])
                .unwrap();
            confirmed(&mut s, &keys[0]);
        }
        s.connection()
            .execute_batch(wire_migration::UNDO_V35)
            .unwrap();
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(waiting(&s, &ws), 0);
        let out = confirmed(&mut s, &keys[1]);
        assert_eq!(out.effects.len(), usize::from(!prior));
        assert_eq!(count(&s, "review_posts"), 0);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(waiting(&s, &ws), usize::from(!prior));
        assert_eq!(
            arrive(&mut s, comment("new", "11:40")).watches.len(),
            usize::from(!prior)
        );
    }
}

#[test]
fn review_watch_manual_resolution_is_never_the_bridge_final() {
    for yes in [false, true] {
        let mut s = connected();
        let (_, reviews, keys) = posted(&mut s);
        let key = &keys[0];
        s.outcome_pushed(
            &bridge("gitlab"),
            outcome(key, ActionStatus::Unknown, t("11:37")),
            t("11:38"),
        )
        .unwrap();
        s.answer_unknown(
            &AnswerUnknown {
                id: reviews.proposals[0].clone(),
                posted: yes,
            },
            t("11:38"),
        )
        .unwrap();
        assert_eq!(count(&s, "watches"), 0);
        assert!(arrive(&mut s, comment("new", "11:38")).watches.is_empty());
        assert_eq!(confirmed(&mut s, key).watches.len(), 1);
        assert_eq!(count(&s, "watches"), 1);
    }
}

#[test]
fn review_watch_an_edit_keeps_the_inline_target_but_only_the_delivered_call_counts() {
    for retry in ["404", "not_delivered", "get"] {
        let mut s = connected();
        let a = started(&mut s, &["new"], 0);
        charged(&mut s);
        let out = a.finish(&mut s).unwrap();
        let id = &out.proposals[0];
        let mut edit = get(&s, id).action.unwrap().payload;
        edit["text"] = json!("Edited line");
        let approved = s
            .edit_and_approve(&edit_params(&s, id, edit), &Accept, t("11:37"))
            .unwrap();
        let Effect::Post { key, call, .. } = &approved.effects[0] else {
            panic!("missing post")
        };
        assert!(arrive(&mut s, comment("first", "11:37")).watches.is_empty());
        if retry == "not_delivered" {
            s.post_answered(
                key,
                *call,
                PostAnswer::NotDelivered("refused".into()),
                t("11:37"),
            )
            .unwrap();
            assert_eq!(count(&s, "review_posts"), 0);
            assert!(matches!(
                s.wake(t("11:38")).unwrap().effects.as_slice(),
                [Effect::Post { .. }]
            ));
        } else {
            let read = s
                .post_answered(key, *call, PostAnswer::NoAnswer("reset".into()), t("11:37"))
                .unwrap();
            let Effect::Get { call, .. } = &read.effects[0] else {
                panic!("missing get")
            };
            if retry == "get" {
                let answer = outcome(key, ActionStatus::Succeeded, t("11:37"));
                let ended = s
                    .get_answered(
                        key,
                        *call,
                        GetAnswer::Reply(ActionReply::Final {
                            outcome: Box::new(answer),
                        }),
                        t("11:38"),
                    )
                    .unwrap();
                assert_eq!(ended.watches.len(), 1);
                continue;
            }
            let out = s
                .get_answered(key, *call, GetAnswer::NotFound, t("11:37"))
                .unwrap();
            assert!(matches!(out.effects.as_slice(), [Effect::Post { .. }]));
        }
        assert!(confirmed(&mut s, key).watches.is_empty());
        assert_eq!(waiting(&s, &a.claim.workstream.unwrap()), 1);
    }
}

#[test]
fn review_watch_a_closed_workstream_cannot_start_or_keep_a_wait() {
    for state in [WorkstreamState::Done, WorkstreamState::Archived] {
        for close_first in [false, true] {
            let mut s = connected();
            let (a, _, keys) = posted(&mut s);
            let id = a.claim.workstream.unwrap();
            if !close_first {
                confirmed(&mut s, &keys[0]);
                assert_eq!(waiting(&s, &id), 1);
            }
            s.set_workstream_state(
                &SetWorkstreamState {
                    id: id.clone(),
                    state,
                },
                t("11:39"),
            )
            .unwrap();
            if close_first {
                assert!(confirmed(&mut s, &keys[0]).effects.is_empty())
            }
            assert_eq!(waiting(&s, &id), 0);
            s.set_workstream_state(
                &SetWorkstreamState {
                    id: id.clone(),
                    state: WorkstreamState::Next,
                },
                t("11:39"),
            )
            .unwrap();
            assert!(confirmed(&mut s, &keys[1]).effects.is_empty());
            assert_eq!(waiting(&s, &id), 0);
        }
    }
}

#[test]
fn review_watch_expires_once_without_waking_a_proposal() {
    let mut s = connected();
    let (a, _, keys) = posted(&mut s);
    let expiry = t("11:39").checked_add(crate::store::WATCH_LIFE).unwrap();
    let out = confirmed(&mut s, &keys[0]);
    assert_eq!(
        out.effects,
        [Effect::WakeAt {
            at: Timestamp::from(expiry)
        }]
    );
    confirmed(&mut s, &keys[1]);
    assert_eq!(s.next_wake().unwrap(), Some(expiry.into()));
    assert!(
        push(&mut s, "gitlab", vec![comment("late", "11:39")], expiry)
            .watches
            .is_empty()
    );
    let expired = s.wake(expiry).unwrap();
    assert_eq!(expired.watches.len(), 1);
    assert_eq!(expired.watches[0].ended, Ended::Expired);
    assert_eq!(expired.workstreams, [a.claim.workstream.unwrap()]);
    assert!(expired.returned.is_empty());
    assert!(s.wake(expiry).unwrap().watches.is_empty());
}
