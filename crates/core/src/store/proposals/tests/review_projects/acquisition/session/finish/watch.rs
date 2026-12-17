use super::*;
use crate::effects::{Ended, GetAnswer, PostAnswer};
use crate::store::proposals::tests::results::outcome;
use armageddon_proto::local_api::{
    WorkstreamId,
    proposals::AnswerUnknown,
    workstreams::{GetWorkstream, SetWorkstreamState, WorkstreamState},
};
use armageddon_proto::{ActionReply, ActionStatus, IdempotencyKey, Timestamp};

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

#[test]
fn review_watch_requires_the_original_source_and_excludes_the_declared_account() {
    let mut s = world();
    let mut h = support();
    h["account"] = json!({"id":"account"});
    declare(&mut s, h.clone());
    add(&mut s);
    s.begin_intake().unwrap();
    let (a, _, keys) = posted(&mut s);
    let ws = a.claim.workstream.unwrap();
    let mut other = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == bridge("gitlab"))
        .unwrap();
    other.id = bridge("other");
    s.insert_bridge(&other).unwrap();
    s.set_hello(&other.id, &serde_json::from_value(h).unwrap(), t("11:38"))
        .unwrap();
    let own = |name| {
        let mut e = comment(name, "11:38");
        e["actor"]["id"] = json!("account");
        e
    };
    arrive(&mut s, own("self"));
    push(&mut s, "other", vec![comment("other", "11:38")], t("11:38"));
    assert!(confirmed(&mut s, &keys[0]).watches.is_empty());
    let page = s.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert_eq!(page.waiting_on.len(), 1);
    let watch = page.waiting_on[0].watch.clone();
    assert_eq!(watch.subject.as_str(), MR);
    assert!(watch.by.is_none());
    assert_eq!(watch.kinds.len(), 1);
    assert_eq!(watch.kinds[0].as_str(), "change.commented");

    // Ordinary watches still accept any bridge and exact refs.
    let (ordinary, _) = s
        .add_watch(
            &armageddon_proto::local_api::workstreams::AddWatch {
                id: ws.clone(),
                watch,
            },
            t("11:39"),
        )
        .unwrap();
    let out = push(&mut s, "other", vec![comment("also", "11:40")], t("11:40"));
    assert_eq!(out.watches.len(), 1);
    assert_eq!(out.watches[0].watch, ordinary.id);
    assert!(arrive(&mut s, own("again")).watches.is_empty());
    let mut missing = comment("missing", "11:40");
    missing.as_object_mut().unwrap().remove("actor");
    assert!(arrive(&mut s, missing).watches.is_empty());
    assert_eq!(waiting(&s, &ws), 1);
    assert_eq!(arrive(&mut s, comment("human", "11:40")).watches.len(), 1);
}

#[test]
fn review_watch_withdraws_on_sender_change_or_removal_and_never_attaches_to_a_replacement() {
    for replace in [false, true] {
        for pending in [true, false] {
            let mut s = connected();
            let (a, _, keys) = posted(&mut s);
            let ws = a.claim.workstream.unwrap();
            if !pending {
                confirmed(&mut s, &keys[0]);
            }
            let b = bridge("gitlab");
            let marks = if replace {
                let old = s
                    .bridges()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.id == b)
                    .unwrap();
                let out = s.forget_bridge(&b, t("11:39")).unwrap();
                s.insert_bridge(&old).unwrap();
                out
            } else {
                let mut h = support();
                h["account"] = json!({"id":"replacement"});
                s.set_hello(&b, &serde_json::from_value(h).unwrap(), t("11:39"))
                    .unwrap()
            };
            declare(&mut s, support());
            assert_eq!(count(&s, "review_posts"), 0);
            assert_eq!(waiting(&s, &ws), 0);
            if !pending {
                assert!(marks.workstreams.contains(&ws))
            }
            confirmed(&mut s, &keys[1]);
            assert_eq!(count(&s, "watches"), i64::from(!pending));
            assert!(arrive(&mut s, comment("late", "11:40")).watches.is_empty());
        }
    }
}

#[test]
fn review_watch_a_deleted_candidate_or_the_receipt_cannot_be_the_answer() {
    for deletion in [false, true] {
        let mut s = connected();
        let (a, r, keys) = posted(&mut s);
        let mut e = comment("posted", "11:38");
        push(&mut s, "gitlab", vec![e.clone()], t("11:38"));
        if deletion {
            e["deleted"] = json!(true);
            push(&mut s, "gitlab", vec![e], t("11:38"));
        }
        let mut done = outcome(&keys[0], ActionStatus::Succeeded, t("11:37"));
        done.receipt.as_mut().unwrap().r#ref = Some(
            if deletion {
                "gitlab:note:else"
            } else {
                "gitlab:note:posted"
            }
            .parse()
            .unwrap(),
        );
        let Effect::Post { call, .. } = &r.executed.effects[0] else {
            panic!("expected post")
        };
        let out = s
            .post_answered(
                &keys[0],
                *call,
                PostAnswer::Reply(ActionReply::Final {
                    outcome: Box::new(done),
                }),
                t("11:39"),
            )
            .unwrap();
        assert!(out.watches.is_empty());
        assert_eq!(waiting(&s, &a.claim.workstream.unwrap()), 1);
        assert_eq!(arrive(&mut s, comment("genuine", "11:40")).watches.len(), 1);
    }
}

#[test]
fn review_watch_bounds_candidates_and_commits_an_immediate_end_together_with_success() {
    let mut s = connected();
    let (_, cards, keys) = posted(&mut s);
    let b = bridge("gitlab");
    let failure = outcome(&keys[0], ActionStatus::Failed, t("11:37"));
    s.outcome_pushed(&b, failure, t("11:38")).unwrap();
    assert_eq!(count(&s, "review_posts"), 1);
    let arrivals = (0..100)
        .map(|n| comment(&format!("fresh{n}"), "11:38"))
        .collect();
    push(&mut s, "gitlab", arrivals, t("11:38"));
    assert_eq!(count(&s, "review_posts"), 1);
    let mut done = outcome(&keys[1], ActionStatus::Succeeded, t("11:37"));
    done.receipt = None;
    s.connection()
        .execute_batch(
            "CREATE TRIGGER fail_watch BEFORE UPDATE OF ended ON watches
         BEGIN SELECT RAISE(ABORT,'inject'); END;",
        )
        .unwrap();
    assert!(s.outcome_pushed(&b, done, t("11:39")).is_err());
    assert_eq!(count(&s, "watches"), 0);
    assert_eq!(count(&s, "review_posts"), 1);
    assert!(matches!(
        get(&s, &cards.proposals[1]).brief.state,
        ProposalState::Sending { .. }
    ));
    s.connection()
        .execute_batch("DROP TRIGGER fail_watch")
        .unwrap();
    let out = confirmed(&mut s, &keys[1]);
    assert!(
        matches!(&out.watches[0].ended,Ended::Fired{event,..} if event.as_str()=="gitlab:note:fresh99")
    );
    assert_eq!(count(&s, "review_posts"), 0);
}

#[test]
fn review_watch_uses_the_approved_revision_even_if_the_original_was_inline() {
    let mut s = connected();
    let a = started(&mut s, &["new"], 0);
    charged(&mut s);
    let out = a.finish(&mut s).unwrap();
    let id = &out.proposals[0];
    let edit = json!({"change":MR,"text":"No position"});
    let done = s
        .edit_and_approve(&edit_params(&s, id, edit), &Accept, t("11:37"))
        .unwrap();
    let Effect::Post { key, .. } = &done.effects[0] else {
        panic!("no POST")
    };
    confirmed(&mut s, key);
    assert_eq!(count(&s, "watches"), 0);
}

#[test]
fn review_watch_only_a_new_arrival_counts_and_a_pending_candidate_survives_restart() {
    for fresh in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending");
        let mut s = Store::open(&path).unwrap();
        populate(&mut s);
        setup(&mut s);
        let mut prior = comment("prior", "11:37");
        report(&mut s, vec![prior.clone()]);
        let (a, _, keys) = posted(&mut s);
        arrive(&mut s, prior.clone());
        prior["text"] = json!("Changed since the review");
        arrive(&mut s, prior);
        if fresh {
            arrive(&mut s, comment("fresh", "11:37"));
        }
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let out = confirmed(&mut s, &keys[1]);
        assert_eq!(out.watches.len(), usize::from(fresh));
        assert_eq!(
            waiting(&s, &a.claim.workstream.unwrap()),
            usize::from(!fresh)
        );
    }
}

#[test]
fn review_watch_rechecks_subject_and_source_time_after_metadata_only_updates() {
    for moved in [true, false] {
        let mut s = connected();
        let (a, _, keys) = posted(&mut s);
        let mut e = comment("corrected", "11:38");
        arrive(&mut s, e.clone());
        if moved {
            e["subject"] = json!("gitlab:mr:pay/api!119");
            e["refs"] = json!([MR]);
        } else {
            e["occurred_at"] = json!("2026-12-15T11:36:00Z");
        }
        arrive(&mut s, e);
        assert!(confirmed(&mut s, &keys[0]).watches.is_empty());
        assert_eq!(waiting(&s, &a.claim.workstream.unwrap()), 1);
    }
}
