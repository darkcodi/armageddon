use super::super::results::{self, DANA, RECEIPT, THREAD};
use super::*;
use crate::effects::{Effect, Executed};
use crate::store::{CommitmentClaim, CommitmentPick};
use armageddon_proto::{
    IdempotencyKey,
    local_api::{
        WorkstreamId,
        workstreams::{
            AddCommitment, Commitment, GetWorkstream, SetWorkstreamState, WorkstreamState,
        },
    },
};
use jiff::tz::TimeZone;

fn claim(s: &mut Store) -> CommitmentClaim {
    assert!(triage(s));
    let b = batch(&page(s).rows).unwrap();
    reserve(s, "run");
    s.claim_commitments(&b, "run", &settings(s), t("11:35"), batch)
        .unwrap()
}
fn pick(c: &CommitmentClaim, n: usize) -> CommitmentPick {
    CommitmentPick {
        event: c.batch.members[n].0.clone(),
        revision: 1,
        quote: WORDS.to_owned(),
        date: "by Wednesday".into(),
        local_day: "2026-12-15".parse().unwrap(),
        due: "2026-12-16".parse().unwrap(),
    }
}
fn finish(s: &mut Store, c: &CommitmentClaim) -> Executed {
    s.finish_commitments(c, &[pick(c, 0)], &TimeZone::UTC, t("11:36"))
        .unwrap()
}
fn list(s: &Store, id: &WorkstreamId) -> Vec<Commitment> {
    s.workstream(&GetWorkstream { id: id.clone() })
        .unwrap()
        .commitments
}

#[test]
fn exact_settlement_rejects_forgery_and_rolls_back_the_last_member() {
    let mut s = ready();
    report(&mut s, vec![sent(1), sent(2)]);
    let c = claim(&mut s);
    let now = t("11:36");
    let utc = TimeZone::UTC;
    assert!(s.finish_commitments(&c, &[pick(&c, 0)], &utc, now).is_err());
    charge(&mut s, "run", false);
    for fault in [
        "digest",
        "members",
        "revision",
        "quote",
        "date",
        "due",
        "day",
        "twice",
        "registration",
        "settings",
    ] {
        let mut bad = c.clone();
        let mut p = pick(&c, 1);
        match fault {
            "digest" => bad.batch.digest = [1; 32],
            "members" => bad.batch.members.reverse(),
            "registration" => bad.batch.registration = [1; 16],
            "settings" => bad.settings.at_once += 1,
            "revision" => p.revision = 2,
            "quote" => p.quote = "I'll merge by Wednesday.".into(),
            "date" => p.date = "Wednesday".into(),
            "due" => p.due = p.local_day,
            "day" => p.local_day = p.due,
            _ => p = pick(&c, 0),
        }
        assert!(
            s.finish_commitments(&bad, &[pick(&c, 0), p], &utc, now)
                .is_err(),
            "{fault}"
        );
        assert_eq!(count(&s, "commitments"), 0);
    }
    let other = TimeZone::fixed(jiff::tz::offset(-12));
    assert!(
        s.finish_commitments(&c, &[pick(&c, 0)], &other, now)
            .is_err()
    );
    s.connection().execute_batch("CREATE TEMP TRIGGER fail BEFORE INSERT ON commitments WHEN EXISTS(SELECT 1 FROM commitments) BEGIN SELECT RAISE(ABORT,'last'); END;").unwrap();
    assert!(
        s.finish_commitments(&c, &[pick(&c, 0), pick(&c, 1)], &utc, now)
            .is_err()
    );
    assert_eq!(count(&s, "commitments"), 0);
    s.connection().execute_batch("DROP TRIGGER fail").unwrap();
    let out = finish(&mut s, &c);
    assert_eq!(out.workstreams.len(), 1);
    assert_eq!(count(&s, "commitments"), 1);
    assert!(out.effects.is_empty());
    assert!(s.finish_commitments(&c, &[pick(&c, 1)], &utc, now).is_err());
    assert!(s.commitment_work(None, 25).unwrap().is_none());
    assert_eq!(s.interrupt_commitments(25).unwrap(), 0);
}

#[test]
fn failure_interruption_and_a_decline_never_make_a_commitment() {
    for how in ["failed", "interrupted", "declined", "abandoned"] {
        let mut s = ready();
        report(&mut s, vec![sent(1)]);
        let c = claim(&mut s);
        charge(&mut s, "run", how == "failed");
        match how {
            "interrupted" => assert_eq!(s.interrupt_commitments(25).unwrap(), 1),
            "declined" => assert_eq!(
                s.finish_commitments(&c, &[], &TimeZone::UTC, t("11:36"))
                    .unwrap(),
                Executed::default()
            ),
            "abandoned" => s.abandon_commitments("run").unwrap(),
            _ => {}
        }
        assert!(
            s.finish_commitments(&c, &[pick(&c, 0)], &TimeZone::UTC, t("11:36"))
                .is_err()
        );
        assert_eq!(count(&s, "commitments"), 0);
        s.abandon_commitments("run").unwrap();
        assert!(s.commitment_work(None, 25).unwrap().is_none());
    }
}

#[test]
fn withdrawal_is_per_message_and_never_touches_a_manual_twin() {
    for field in ["text", "deleted", "sender", "scope", "actor"] {
        let mut s = ready();
        report(&mut s, vec![sent(1), sent(2)]);
        let c = claim(&mut s);
        let mut changed = sent(1);
        changed["text"] = json!("I won't.");
        report(&mut s, vec![changed]);
        charge(&mut s, "run", false);
        let out = s
            .finish_commitments(&c, &[pick(&c, 0), pick(&c, 1)], &TimeZone::UTC, t("11:36"))
            .unwrap();
        let id = &out.workstreams[0];
        let posted = list(&s, id);
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].text, WORDS);
        assert_eq!(posted[0].due, Some(pick(&c, 0).due));
        assert!(posted[0].to.is_none());
        let manual = s
            .add_commitment(
                &AddCommitment {
                    workstream: id.clone(),
                    text: WORDS.into(),
                    due: posted[0].due,
                    to: None,
                },
                t("11:36"),
            )
            .unwrap();
        let out = if field == "sender" {
            s.set_hello(
                &bridge("slack"),
                &hello("slack", world_kinds("slack")),
                t("11:36"),
            )
            .unwrap()
        } else {
            let mut lost = sent(2);
            match field {
                "deleted" => lost["deleted"] = json!(true),
                "text" => lost["text"] = json!("no"),
                "scope" => lost["scope"] = json!("elsewhere"),
                _ => lost["actor"]["id"] = json!("new"),
            }
            push(&mut s, "slack", vec![lost], t("11:36"))
        };
        assert_eq!(out.workstreams, vec![id.clone()], "{field}");
        assert_eq!(list(&s, id), vec![manual]);
    }
}

fn reply_source(s: &mut Store, text: &str) -> (WorkstreamId, IdempotencyKey, u32) {
    slack(s);
    let mut target = results::message(DANA, "11:20", &[], "DANA", "Taking this?");
    target["scope"] = json!("c");
    report(s, vec![target]);
    let ws = new_ws(s, "PAY", &[THREAD], t("11:20"));
    let mut data = dev(&previews()[0], "reply");
    data.workstream = Target::Existing { id: ws.clone() };
    data.payload["text"] = json!(text);
    let id = s
        .propose(&data, &Author::Dev, &Accept, t("11:22"))
        .unwrap()
        .0
        .proposal;
    let approved = s.approve(&approve_params(s, &id), t("11:24")).unwrap();
    let Some(Effect::Post { key, call, .. }) = approved.effects.first() else {
        panic!("missing approval")
    };
    s.begin_intake().unwrap();
    (ws, key.clone(), *call)
}

fn posted() -> Value {
    let mut e = sent(1);
    e["id"] = json!(RECEIPT);
    e["subject"] = json!(THREAD);
    e
}

#[test]
fn receipt_before_during_or_after_inference_marks_the_exact_workstream_once() {
    for timing in ["before", "during", "after"] {
        let mut s = world();
        let (ws, key, call) = reply_source(&mut s, WORDS);
        if timing == "before" {
            results::succeed(&mut s, &key, call);
        }
        report(&mut s, vec![posted()]);
        let c = claim(&mut s);
        if timing == "during" {
            results::succeed(&mut s, &key, call);
        }
        charge(&mut s, "run", false);
        let out = finish(&mut s, &c);
        assert_eq!(out.workstreams, vec![ws.clone()]);
        if timing == "after" {
            assert!(list(&s, &ws)[0].to.is_none());
            let head = s
                .workstream(&GetWorkstream { id: ws.clone() })
                .unwrap()
                .head;
            let out = results::succeed(&mut s, &key, call);
            assert!(out.workstreams.contains(&ws));
            assert_eq!(
                head,
                s.workstream(&GetWorkstream { id: ws.clone() })
                    .unwrap()
                    .head
            );
        }
        let items = list(&s, &ws);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].to.as_ref().map(|a| a.id.as_str()),
            Some("DANA"),
            "{timing}"
        );
        assert_eq!(count(&s, "agent_ledger"), 1);
        assert!(s.commitment_work(None, 25).unwrap().is_none());
        let mut target = results::message(DANA, "11:20", &[], "other", "Taking this?");
        target["scope"] = json!("c");
        let out = push(&mut s, "slack", vec![target], t("11:36"));
        assert!(out.workstreams.contains(&ws));
        assert!(list(&s, &ws)[0].to.is_none());
    }
}

#[test]
fn nearby_actions_or_an_untrusted_recipient_never_attribute_a_promise() {
    for mismatch in [
        "text",
        "passing_ref",
        "actor",
        "bot",
        "subject",
        "unconfirmed",
    ] {
        let mut s = world();
        let (ws, key, call) = reply_source(
            &mut s,
            if mismatch == "text" {
                "Other words"
            } else {
                WORDS
            },
        );
        let mut e = posted();
        if mismatch == "passing_ref" {
            e["id"] = json!("slack:msg:different:1");
            e["refs"] = json!([RECEIPT]);
        }
        if matches!(mismatch, "actor" | "bot" | "subject") {
            let mut target = results::message(DANA, "11:20", &[], "DANA", "Taking this?");
            target["scope"] = json!("c");
            match mismatch {
                "actor" => target["actor"]["id"] = json!("not-dana"),
                "bot" => target["actor"]["is_bot"] = json!(true),
                _ => target["subject"] = json!("slack:msg:different:2"),
            }
            report(&mut s, vec![target]);
        }
        if mismatch != "unconfirmed" {
            results::succeed(&mut s, &key, call);
        }
        report(&mut s, vec![e]);
        let c = claim(&mut s);
        charge(&mut s, "run", false);
        finish(&mut s, &c);
        assert!(list(&s, &ws)[0].to.is_none(), "{mismatch}");
        assert_eq!(count(&s, "commitment_runs"), 0);
    }
}

#[test]
fn abandoned_before_settlement_blocks_reuse_until_the_charge_takes_over() {
    let mut s = ready();
    report(&mut s, vec![sent(1)]);
    let c = claim(&mut s);
    s.abandon_commitments(&c.run).unwrap();
    assert_eq!(count(&s, "commitment_runs"), 1);
    report(&mut s, vec![sent(2)]);
    assert!(triage(&mut s));
    let b = batch(&page(&s).rows).unwrap();
    assert!(
        s.claim_commitments(&b, &c.run, &c.settings, t("11:35"), batch)
            .is_err()
    );
    charge(&mut s, &c.run, true);
    assert_eq!(count(&s, "commitment_runs"), 0);
    assert!(
        s.claim_commitments(&b, &c.run, &c.settings, t("11:35"), batch)
            .is_err()
    );
}

#[test]
fn closing_a_workstream_preserves_promises_already_recorded() {
    for state in [WorkstreamState::Done, WorkstreamState::Archived] {
        let mut s = ready();
        report(&mut s, vec![sent(1)]);
        let c = claim(&mut s);
        charge(&mut s, "run", false);
        let out = finish(&mut s, &c);
        let id = out.workstreams[0].clone();
        let before = list(&s, &id);
        assert_eq!(before.len(), 1);
        s.set_workstream_state(
            &SetWorkstreamState {
                id: id.clone(),
                state,
            },
            t("11:37"),
        )
        .unwrap();
        assert_eq!(list(&s, &id), before, "{state:?}");
        assert_eq!(count(&s, "commitment_marks"), 0);
        report(&mut s, vec![sent(2)]);
        assert!(!triage(&mut s));
        s.set_workstream_state(
            &SetWorkstreamState {
                id: id.clone(),
                state: WorkstreamState::Next,
            },
            t("11:38"),
        )
        .unwrap();
        assert_eq!(list(&s, &id), before);
        assert!(s.commitment_work(None, 25).unwrap().is_none());
        let mut edit = sent(1);
        edit["text"] = json!("I cannot take this.");
        let out = push(&mut s, "slack", vec![edit], t("11:38"));
        assert_eq!(out.workstreams, vec![id.clone()]);
        assert!(list(&s, &id).is_empty());
        assert_eq!(count(&s, "commitment_marks"), 0);
    }
}

#[test]
fn closing_cancels_unclaimed_and_in_flight_work_even_when_reopened_before_finish() {
    for state in [WorkstreamState::Done, WorkstreamState::Archived] {
        let mut s = ready();
        report(&mut s, vec![sent(1), sent(2)]);
        assert!(triage(&mut s));
        let rows = page(&s).rows;
        let id = rows[0].workstream.clone();
        let b = batch(&rows[..1]).unwrap();
        reserve(&mut s, "running");
        let c = s
            .claim_commitments(&b, "running", &settings(&s), t("11:35"), batch)
            .unwrap();
        report(&mut s, vec![sent(3)]);
        for state in [state, WorkstreamState::Doing] {
            s.set_workstream_state(
                &SetWorkstreamState {
                    id: id.clone(),
                    state,
                },
                t("11:35"),
            )
            .unwrap();
        }
        assert!(!triage(&mut s));
        assert!(s.commitment_work(None, 25).unwrap().is_none());
        charge(&mut s, "running", false);
        assert_eq!(finish(&mut s, &c), Executed::default());
        assert!(list(&s, &id).is_empty());
        assert_eq!(count(&s, "commitment_marks"), 0);
    }
}

#[test]
fn archived_history_keeps_manual_promises_and_still_loses_invalid_recipients_and_sources() {
    let mut s = world();
    let (ws, key, call) = reply_source(&mut s, WORDS);
    results::succeed(&mut s, &key, call);
    report(&mut s, vec![posted()]);
    let c = claim(&mut s);
    charge(&mut s, "run", false);
    finish(&mut s, &c);
    let manual = s
        .add_commitment(
            &AddCommitment {
                workstream: ws.clone(),
                text: WORDS.into(),
                to: None,
                due: None,
            },
            t("11:36"),
        )
        .unwrap();
    s.set_workstream_state(
        &SetWorkstreamState {
            id: ws.clone(),
            state: WorkstreamState::Archived,
        },
        t("11:36"),
    )
    .unwrap();
    assert!(list(&s, &ws).iter().any(|x| x.to.is_some()));
    let mut target = results::message(DANA, "11:20", &[], "other", "Taking this?");
    target["scope"] = json!("c");
    let out = push(&mut s, "slack", vec![target], t("11:36"));
    assert_eq!(out.workstreams, vec![ws.clone()]);
    let now = list(&s, &ws);
    assert_eq!(now.len(), 2);
    assert!(now.iter().all(|x| x.to.is_none()));
    assert_eq!(count(&s, "commitment_marks"), 0);
    let mut gone = posted();
    gone["deleted"] = json!(true);
    let out = push(&mut s, "slack", vec![gone], t("11:36"));
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert_eq!(list(&s, &ws), vec![manual]);
    assert_eq!(count(&s, "commitment_marks"), 0);
}
