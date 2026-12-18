//! Recheck goes through a real drafter session, ingest, and stale handling.
//! The only stand-in is the model's two strings.
use super::autonomy::set;
use super::results::{DANA, THREAD, message, push};
use super::stale::dana;
use super::*;
use crate::store::{MayPropose, RecheckReply, RunOutcome, SessionRecord};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{AgentRole, Provenance, SaveDraft};

fn words() -> RecheckReply {
    RecheckReply {
        text: "I'll check the updated ticket.".into(),
        why_now: "Dana edited her question.".into(),
    }
}

fn scope() -> MayPropose {
    MayPropose::Reply {
        bridge: bridge("slack"),
        r#in: DANA.parse().unwrap(),
    }
}

fn working(
    store: &mut Store,
    params: &DevPropose,
    role: AgentRole,
    proposes: MayPropose,
    thread: Option<&str>,
) -> (SessionRecord, ProposalId) {
    let s = agent::session(store, "11:10", role, thread, proposes, None);
    store.start_run(&s.id, "draft", t("11:10").into()).unwrap();
    let (card, _) = store
        .propose_as_agent(&s.id, params, &Accept, t("11:18"))
        .unwrap();
    (s, card.proposal)
}

fn done(store: &mut Store, mut s: SessionRecord) {
    let now = t("11:19").into();
    s.state = SessionState::Done { summary: None };
    s.running_since = None;
    s.ended_at = Some(now);
    store
        .end_run(&s.id, RunOutcome::Rested, now, Some(&s))
        .unwrap();
}

fn card(store: &mut Store) -> ProposalId {
    let mut params = dev(&previews()[0], "once");
    params.payload["broadcast"] = false.into();
    params.payload["text_format"] = "plain".into();
    let (s, id) = working(
        store,
        &params,
        AgentRole::Drafter,
        scope(),
        Some(&format!("slack\n{THREAD}")),
    );
    done(store, s);
    id
}

fn edit(store: &mut Store) {
    let mut e = dana("What about the new issue?");
    e["raw"] = json!({"internal":"not part of the prompt"});
    push(store, "slack", vec![e], t("11:30"));
}

fn stale_card() -> (Store, ProposalId) {
    let mut store = world();
    let id = card(&mut store);
    edit(&mut store);
    assert!(matches!(
        get(&store, &id).brief.state,
        ProposalState::Stale { .. }
    ));
    (store, id)
}

#[test]
fn a_recheck_rebuilds_the_basis_preserving_the_session_history_and_saved_draft() {
    let mut store = world();
    let id = card(&mut store);
    assert_eq!(
        refused(store.prepare_recheck(&id)).code,
        ApiErrorCode::Conflict
    );
    let mine = json!({"in":DANA,"text":"My unfinished edit"});
    let prior = edit_params(&store, &id, mine.clone());
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(mine.clone()),
            },
            t("11:21"),
        )
        .unwrap();
    let first = get(&store, &id).action.unwrap();
    edit(&mut store);
    let kinds = json!([decl("message.reply", &["exists"]), decl("test.echo", &[])]);
    store
        .set_hello(&bridge("slack"), &hello("slack", kinds), t("11:30"))
        .unwrap();
    let before = dump(&store);
    let basis = store.prepare_recheck(&id).unwrap();
    assert_eq!(basis, store.prepare_recheck(&id).unwrap());
    assert_eq!(before, dump(&store));
    assert_eq!(basis.revision(), 1);
    assert_eq!(basis.proposes(), &scope());
    assert_eq!(basis.original(), &basis.session().id);
    assert_eq!(basis.target().as_str(), DANA);
    assert_eq!(basis.subject().as_str(), THREAD);
    assert_eq!(basis.bridge().as_str(), "slack");
    assert!(basis.events().iter().all(|f| f.event.raw.is_none()));
    let brief = store
        .finish_recheck(&basis, &words(), &Accept, t("11:30"))
        .unwrap();
    assert_eq!(brief.state, ProposalState::Pending);
    let got = get(&store, &id);
    assert_eq!(got.brief, brief);
    let hash = got.payload_hash().unwrap().unwrap();
    let a = got.action.unwrap();
    assert_eq!(a.payload_hash, hash);
    assert_ne!(a.payload_hash, first.payload_hash);
    assert_eq!(
        a.payload,
        json!({"in":DANA,"text":words().text,"text_format":"plain","broadcast":false})
    );
    assert_eq!(
        serde_json::to_value(&a.preconditions).unwrap(),
        json!({"exists":true})
    );
    assert_eq!(&a.revisions[1..], first.revisions);
    assert_eq!(a.revisions[0].revision, 2);
    let name: armageddon_proto::Name = "Drafter reply recheck".try_into().unwrap();
    assert_eq!(a.revisions[0].by, Author::Playbook { name: name.clone() });
    assert_eq!(a.packet.provenance, Provenance::Playbook { name });
    assert_eq!(a.packet.why_now, words().why_now);
    assert!(a.packet.checked.is_empty());
    assert_eq!(a.packet.sources.len(), 2);
    assert_eq!(a.context.events, basis.events());
    assert!(a.context.objects.is_empty());
    assert_eq!(a.context.events[1].revision, 2);
    assert_eq!(a.draft, first.draft);
    assert_eq!(
        refused(store.edit_and_approve(&prior, &Accept, t("11:31"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(
        refused(store.finish_recheck(&basis, &words(), &Accept, t("11:31"))).code,
        ApiErrorCode::Conflict
    );
    push(
        &mut store,
        "slack",
        vec![dana("Another change")],
        t("11:32"),
    );
    let next = store.prepare_recheck(&id).unwrap();
    assert_eq!(next.original(), basis.original());
    assert_eq!(next.revision(), 2);
    store
        .finish_recheck(&next, &words(), &Accept, t("11:32"))
        .unwrap();
    assert_eq!(count(&store, "revisions"), 3);
    assert_eq!(count(&store, "actions"), 0);
}

#[test]
fn neither_a_withdrawn_countdown_nor_auto_can_authorize_the_new_revision() {
    for level in [Level::Countdown { seconds: 60 }, Level::Auto] {
        let mut store = world();
        set(
            &mut store,
            "slack",
            "message.reply",
            None,
            Level::Countdown { seconds: 3600 },
        )
        .unwrap();
        let id = card(&mut store);
        assert!(matches!(
            get(&store, &id).brief.state,
            ProposalState::CountingDown { .. }
        ));
        edit(&mut store);
        set(&mut store, "slack", "message.reply", None, level).unwrap();
        let basis = store.prepare_recheck(&id).unwrap();
        let effects = |s: &Store| {
            ["actions", "approvals", "activity", "agent_runs", "watches"]
                .map(|table| count(s, table))
        };
        let before = effects(&store);
        let got = store
            .finish_recheck(&basis, &words(), &Accept, t("11:31"))
            .unwrap();
        assert_eq!(got.state, ProposalState::Pending);
        assert_eq!(effects(&store), before);
        assert_eq!(count(&store, "actions"), 0);
        assert!(store.resume(t("12:31")).unwrap().effects.is_empty());
    }
}

#[test]
fn fresh_evidence_keeps_the_target_and_all_citations_even_outside_the_last_thirty() {
    let (mut store, id) = stale_card();
    let messages = (0..35)
        .map(|i| message(&format!("slack:msg:m{i:02}"), "11:30", &[], "sam", "More"))
        .collect();
    push(&mut store, "slack", messages, t("11:30"));
    let b = store.prepare_recheck(&id).unwrap();
    assert_eq!(b.events().len(), 30);
    assert_eq!(b.events()[0].event.id.as_str(), THREAD);
    assert_eq!(b.events()[1].event.id.as_str(), DANA);
    assert_eq!(b.events()[2].event.id.as_str(), "slack:msg:m07");
    assert_eq!(b.events()[29].event.id.as_str(), "slack:msg:m34");
    store
        .finish_recheck(&b, &words(), &Accept, t("11:30"))
        .unwrap();
    let a = get(&store, &id).action.unwrap();
    assert_eq!(a.context.events, &b.events()[..2]);
    assert_eq!(a.packet.sources.len(), 2);
}

#[test]
fn the_same_clock_cannot_hide_an_edit_or_a_message_that_disappeared() {
    let (mut store, id) = stale_card();
    for change in 0..4 {
        let b = store.prepare_recheck(&id).unwrap();
        let event = match change {
            0 => dana("Changed twice"),
            1 => message("slack:msg:fresh", "11:30", &[], "sam", "More"),
            2 => message("slack:msg:fresh", "11:30", &[], "sam", "Edited"),
            _ => {
                json!({"id":"slack:msg:fresh","kind":"message.thread_reply","occurred_at":"2026-12-15T11:30:00Z","subject":THREAD,"deleted":true})
            }
        };
        push(&mut store, "slack", vec![event], t("11:30"));
        assert_ne!(b, store.prepare_recheck(&id).unwrap());
        let before = dump(&store);
        assert_eq!(
            refused(store.finish_recheck(&b, &words(), &Accept, t("11:30"))).code,
            ApiErrorCode::Conflict
        );
        assert_eq!(before, dump(&store));
    }
    let b = store.prepare_recheck(&id).unwrap();
    let transient = message("slack:msg:gone", "11:30", &[], "sam", "Gone");
    let gone = json!({"id":"slack:msg:gone","kind":"message.thread_reply","occurred_at":"2026-12-15T11:30:00Z","subject":THREAD,"deleted":true});
    push(&mut store, "slack", vec![transient, gone], t("11:30"));
    assert_eq!(b.events(), store.prepare_recheck(&id).unwrap().events());
    assert_eq!(
        refused(store.finish_recheck(&b, &words(), &Accept, t("11:30"))).code,
        ApiErrorCode::Conflict
    );
}

#[test]
fn validation_clock_rollback_and_a_late_sql_failure_write_nothing() {
    let (mut store, id) = stale_card();
    let b = store.prepare_recheck(&id).unwrap();
    let before = dump(&store);
    assert_invalid_at(
        store.finish_recheck(&b, &words(), &Refuse, t("11:30")),
        "payload.text",
    );
    let mut empty = words();
    empty.why_now.clear();
    assert_invalid_at(
        store.finish_recheck(&b, &empty, &Accept, t("11:30")),
        "packet.why_now",
    );
    assert_eq!(
        refused(store.finish_recheck(&b, &words(), &Accept, t("11:29"))).code,
        ApiErrorCode::Conflict
    );
    store.connection().execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE OF state ON proposals BEGIN SELECT raise(ABORT,'fail'); END;").unwrap();
    assert!(matches!(
        store.finish_recheck(&b, &words(), &Accept, t("11:30")),
        Err(CallError::Store(_))
    ));
    assert_eq!(dump(&store), before);
    assert_eq!(store.prepare_recheck(&id).unwrap(), b);
}

#[test]
fn only_the_original_done_reply_only_drafter_can_supply_a_recheck() {
    let mut store = world();
    let unknown = crate::ids::proposal_id(t("11:12")).unwrap();
    assert_eq!(
        refused(store.prepare_recheck(&unknown)).code,
        ApiErrorCode::NotFound
    );
    let dev_id = reply(&mut store, "dev");
    edit(&mut store);
    assert_eq!(
        refused(store.prepare_recheck(&dev_id)).code,
        ApiErrorCode::Conflict
    );
    let canonical = format!("slack\n{THREAD}");
    for case in [
        "wrong role",
        "any",
        "wrong target",
        "wrong thread",
        "broadcast",
        "unfinished",
    ] {
        let mut store = world();
        let mut params = dev(&previews()[0], "draft");
        let mut role = AgentRole::Drafter;
        let mut allowed = scope();
        let mut thread = Some(canonical.as_str());
        match case {
            "wrong role" => {
                role = AgentRole::Assistant;
                thread = None;
                allowed = MayPropose::Any;
            }
            "any" => allowed = MayPropose::Any,
            "wrong target" => {
                allowed = MayPropose::Reply {
                    bridge: bridge("slack"),
                    r#in: THREAD.parse().unwrap(),
                }
            }
            "wrong thread" => thread = Some("slack\nslack:msg:elsewhere"),
            "broadcast" => params.payload["broadcast"] = true.into(),
            _ => (),
        }
        let (s, id) = working(&mut store, &params, role, allowed, thread);
        if case != "unfinished" {
            done(&mut store, s);
        }
        edit(&mut store);
        assert_eq!(
            refused(store.prepare_recheck(&id)).code,
            ApiErrorCode::Conflict,
            "{case}"
        );
    }
}

#[test]
fn a_changed_audience_or_lost_citation_is_never_a_new_task() {
    for case in [
        "actor",
        "self",
        "location",
        "subject",
        "scope",
        "unsupported",
        "deleted",
        "lost",
        "detached",
        "account",
    ] {
        let (mut store, id) = stale_card();
        let b = store.prepare_recheck(&id).unwrap();
        // Metadata-only changes can arrive without a new change_seq.
        let mut event = dana("What about the new issue?");
        match case {
            "actor" => event["actor"]["id"] = "other".into(),
            "self" => event["actor"]["is_me"] = true.into(),
            "location" => event["location"]["ref"] = "slack:channel:other".into(),
            "subject" => event["subject"] = "slack:msg:other".into(),
            "scope" => event["scope"] = "other".into(),
            "unsupported" => event["kind"] = "ticket.updated".into(),
            "deleted" => event["deleted"] = true.into(),
            "lost" => {
                event = json!({"id":THREAD,"kind":"message.channel","occurred_at":"2026-12-15T09:12:00Z","subject":THREAD,"deleted":true})
            }
            "detached" => {
                store
                    .connection()
                    .execute("DELETE FROM attention_sources WHERE position=0", [])
                    .unwrap();
            }
            "account" => {
                let mut h = hello("slack", world_kinds("slack"));
                h.account = Some(serde_json::from_value(json!({"id":"U0DANA"})).unwrap());
                store.set_hello(&bridge("slack"), &h, t("11:30")).unwrap();
            }
            other => panic!("unknown case {other}"),
        }
        push(&mut store, "slack", vec![event], t("11:30"));
        assert_eq!(
            refused(store.prepare_recheck(&id)).code,
            ApiErrorCode::Conflict,
            "{case}"
        );
        assert_eq!(
            refused(store.finish_recheck(&b, &words(), &Accept, t("11:31"))).code,
            ApiErrorCode::Conflict
        );
        assert_eq!(count(&store, "revisions"), 1);
    }
}

#[test]
fn finish_compares_the_registration_and_session_and_enforces_never() {
    let slack = bridge("slack");
    for race in [
        "registration",
        "sender",
        "hello",
        "missing kind",
        "removing",
        "replacement",
        "resume",
        "never",
    ] {
        let (mut store, id) = stale_card();
        let b = store.prepare_recheck(&id).unwrap();
        match race {
            "registration" => {
                let mode = Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47901").unwrap());
                store.update_bridge(&slack, "slack", &mode).unwrap();
                assert_eq!(
                    refused(store.prepare_recheck(&id)).code,
                    ApiErrorCode::Conflict
                );
                store
                    .set_hello(&slack, &hello("slack", world_kinds("slack")), t("11:30"))
                    .unwrap();
                assert_ne!(b, store.prepare_recheck(&id).unwrap());
            }
            "sender" => {
                let mut h = hello("slack", world_kinds("slack"));
                h.account = Some(serde_json::from_value(json!({"id":"U0NEW"})).unwrap());
                store.set_hello(&slack, &h, t("11:30")).unwrap();
                assert!(matches!(
                    get(&store, &id).brief.state,
                    ProposalState::Withdrawn { .. }
                ));
                assert_eq!(
                    refused(store.prepare_recheck(&id)).code,
                    ApiErrorCode::Conflict
                );
            }
            "hello" => {
                let h = hello_with("slack", world_kinds("slack"), &[("c", "Renamed")]);
                store.set_hello(&slack, &h, t("11:30")).unwrap();
                assert_ne!(b, store.prepare_recheck(&id).unwrap());
            }
            "missing kind" => {
                store
                    .set_hello(&slack, &hello("slack", world_kinds("echo")), t("11:30"))
                    .unwrap();
            }
            "removing" => {
                store.mark_bridge_removing(&slack).unwrap();
            }
            "replacement" => {
                let old = store
                    .bridges()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.id == slack)
                    .unwrap();
                store.forget_bridge(&slack, t("11:30")).unwrap();
                store.insert_bridge(&old).unwrap();
                store
                    .set_hello(&slack, &hello("slack", world_kinds("slack")), t("11:30"))
                    .unwrap();
                edit(&mut store);
            }
            "resume" => {
                let s = store
                    .agent_session_record(b.original())
                    .unwrap()
                    .unwrap()
                    .record;
                let queued = agent::moved(
                    &s,
                    json!({"state":"queued","why":"at_once","since":t("11:30")}),
                    "11:30",
                );
                store.save_session(&queued, t("11:30").into()).unwrap();
                assert_eq!(
                    refused(store.prepare_recheck(&id)).code,
                    ApiErrorCode::Conflict
                );
                let working = agent::moved(&queued, json!({"state":"working"}), "11:30");
                store.save_session(&working, t("11:30").into()).unwrap();
                store.start_run(&s.id, "again", t("11:30").into()).unwrap();
                done(&mut store, working);
                assert_eq!(b.session(), store.prepare_recheck(&id).unwrap().session());
            }
            "never" => {
                set(&mut store, "slack", "message.reply", None, Level::Never).unwrap();
                assert_invalid_at(store.prepare_recheck(&id), "kind");
                assert_invalid_at(
                    store.finish_recheck(&b, &words(), &Accept, t("11:31")),
                    "kind",
                );
                continue;
            }
            other => panic!("unknown case {other}"),
        }
        let before = dump(&store);
        assert_eq!(
            refused(store.finish_recheck(&b, &words(), &Accept, t("11:31"))).code,
            ApiErrorCode::Conflict,
            "{race}"
        );
        assert_eq!(before, dump(&store));
    }
}

#[test]
fn order_a_recheck_covers_exactly_the_event_revision_it_read() {
    let (mut store, id) = stale_card();
    let basis = store.prepare_recheck(&id).unwrap();
    store
        .finish_recheck(&basis, &words(), &Accept, t("11:30"))
        .unwrap();
    let n: u32 = store
        .connection()
        .query_row(
            "SELECT event_revision FROM proposal_targets
        WHERE proposal_id=?1 AND n=2 AND target=?2",
            rusqlite::params![id.as_str(), DANA],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2);
    edit(&mut store);
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    push(
        &mut store,
        "slack",
        vec![dana("Edited at the same instant")],
        t("11:30"),
    );
    assert_eq!(
        get(&store, &id).brief.state,
        ProposalState::Stale {
            since: t("11:30").into(),
            changed: DANA.try_into().unwrap()
        }
    );
}

#[test]
fn finish_recheck_with_guides_counts_applied_atomically_and_rolls_back_on_refusal() {
    use armageddon_proto::local_api::rules::{AddRule, RulePart};

    let (mut store, id) = stale_card();
    let (rule, _) = store
        .add_rule(
            &AddRule {
                name: "Be brief on Slack".into(),
                does: RulePart::Guide {
                    bridge: Some("slack".try_into().unwrap()),
                    kind: None,
                },
                enabled: true,
            },
            t("10:00"),
        )
        .unwrap();
    let applied = |s: &Store| {
        s.rules_book()
            .unwrap()
            .rules
            .into_iter()
            .find(|r| r.id == rule.id)
            .unwrap()
            .applied
    };
    let basis = store.prepare_recheck(&id).unwrap();
    // Refused commit leaves applied untouched.
    assert!(
        store
            .finish_recheck_with_guides(
                &basis,
                &words(),
                std::slice::from_ref(&rule.id),
                &Refuse,
                t("11:30"),
            )
            .is_err()
    );
    assert_eq!(applied(&store), 0);

    // Successful commit increments applied once (deduplicated) in the same transaction.
    let brief = store
        .finish_recheck_with_guides(
            &basis,
            &words(),
            &[rule.id.clone(), rule.id.clone()],
            &Accept,
            t("11:30"),
        )
        .unwrap();
    assert_eq!(brief.state, ProposalState::Pending);
    assert_eq!(applied(&store), 1);
}
