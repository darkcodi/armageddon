//! One dedicated panel. Replay and startup use only private SQLite stores.
use super::*;
use crate::store::proposals::tests::{Accept, dev, previews, world};
use crate::store::tests::blank;
use crate::store::{
    AssistantFinish, AssistantInput, AssistantOutcome, AssistantPreview, AssistantSubmit,
    RunOutcome,
};
use armageddon_proto::local_api::agents::assistant::*;
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::proposals::Author;
use sha2::{Digest, Sha256};

fn ask(key: &str, session: Option<&SessionId>) -> Ask {
    Ask {
        key: key.try_into().unwrap(),
        expected_session: session.cloned(),
        turn: AskTurn::Question {
            text: "What am I blocking? 🦀".into(),
            selection: AskSelection::None,
        },
    }
}

fn queue(input: AssistantInput) -> Result<(SessionRecord, Vec<AskCitation>), AgentsError> {
    let mut r = input
        .previous
        .map_or_else(|| record(1, AgentRole::Assistant, "11:20"), |s| s.record);
    r.id = input.session;
    r = moved(&r, Name::Queued, "11:20");
    r.host = r#"{"queued_turn":"private-packet"}"#.to_owned();
    Ok((r, input.evidence.citations().to_vec()))
}

fn submit(store: &mut Store, request: &Ask) -> (AskReceipt, Vec<AskCitation>) {
    let AssistantSubmit::Accepted {
        receipt,
        launch,
        saved,
    } = store.submit_assistant(request, t("11:20"), queue).unwrap()
    else {
        panic!()
    };
    assert_eq!(receipt.session, saved.brief.id);
    assert!(saved.asks.is_empty());
    (receipt, launch)
}

fn preview(q: &AskReceipt, run: &str) -> AssistantPreview {
    AssistantPreview {
        session: q.session.clone(),
        question_n: q.entry.n,
        run: run.into(),
        words_n: None,
        at: t("11:21"),
        text: "partial".into(),
    }
}

fn start(store: &mut Store, q: &AskReceipt, run: &str) {
    store.start_run(&q.session, run, t("11:20")).unwrap();
    let mut r = store
        .agent_session_record(&q.session)
        .unwrap()
        .unwrap()
        .record;
    go(store, &mut r, Name::Working, "11:20").unwrap();
}

fn finish(store: &Store, name: Name, outcome: AssistantOutcome) -> AssistantFinish {
    let p = store.pending_assistant().unwrap().unwrap();
    let mut record = moved(&p.session.record, name, "11:23");
    record.host = "{}".into();
    AssistantFinish {
        session: record.id.clone(),
        question_n: p.question_n,
        run: p.run,
        words_n: p.words_n,
        record,
        at: t("11:23"),
        outcome,
    }
}

fn answer(citations: Vec<AskCitation>, steps: Vec<WalkthroughStep>) -> AssistantOutcome {
    AssistantOutcome::Answer {
        text: "🦀草abc".into(),
        citations,
        steps,
    }
}

fn details(store: &Store, q: &AskReceipt) -> Vec<AskDetail> {
    store
        .ask_details(&GetAskDetails {
            session: q.session.clone(),
            entries: vec![q.entry.n, q.entry.n + 1],
        })
        .unwrap()
        .details
}

#[test]
fn v27_migration_never_adopts_an_assistant_or_interrupts_the_panel_as_a_generic_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("panel.db");
    let mut store = Store::open(&path).unwrap();
    let old = record(9, AgentRole::Assistant, "10:00");
    store.save_session(&old, t("10:00")).unwrap();
    store.start_run(&old.id, "ordinary", t("10:01")).unwrap();
    store
        .connection()
        .execute_batch(crate::store::proposals::tests::wire_migration::UNDO_V28)
        .unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    assert_eq!(store.assistant().unwrap().session, None);
    assert_eq!(
        store.agent_session_record(&old.id).unwrap().unwrap().record,
        old
    );
    let request = ask("fresh", None);
    let (q, _) = submit(&mut store, &request);
    assert_ne!(old.id, q.session);
    let digest: [u8; 32] = Sha256::digest(serde_json::to_vec(&request).unwrap()).into();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    let pending = store.pending_assistant().unwrap().unwrap();
    assert!(pending.unstarted);
    assert!(pending.session.record.host.contains("private-packet"));
    assert!(!format!("{:?}", pending.session).contains("private-packet"));
    assert_eq!(pending.request_digest, digest);
    assert!(pending.run.is_none());
    assert_eq!(pending.question_n, 1);
    store.start_run(&q.session, "admitted", t("11:20")).unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    let pending = store.pending_assistant().unwrap().unwrap();
    assert!(!pending.unstarted);
    assert!(matches!(
        pending.session.record.state,
        SessionState::Queued { .. }
    ));
    assert_eq!(pending.run.as_deref(), Some("admitted"));
    assert_eq!(store.interrupt_runs().unwrap().runs, 1);
    assert!(store.run_of("admitted").unwrap().unwrap().open);
    assert!(!store.run_of("ordinary").unwrap().unwrap().open);
    let open = store.open_agent_sessions().unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].record.id, old.id);
    let exit = finish(&store, Name::Failed, AssistantOutcome::Interrupted);
    assert!(store.finish_assistant(&exit).unwrap().words.is_none());
    assert!(store.pending_assistant().unwrap().is_none());
    assert!(!store.run_of("admitted").unwrap().unwrap().open);
    assert_eq!(store.ask_receipt(&request).unwrap(), Some(q.clone()));
    assert_eq!(
        submit(&mut store, &ask("continue", Some(&q.session)))
            .0
            .entry
            .n,
        2
    );
}

#[test]
fn v28_migration_keeps_the_panel_and_run_independent_of_suggestion_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v28.db");
    let mut store = Store::open(&path).unwrap();
    // Seed with today's writer before removing the automatic review tables
    // it checks. Compare the resulting V28 rows across the actual upgrade.
    let request = ask("independent", None);
    let (q, _) = submit(&mut store, &request);
    start(&mut store, &q, "in-progress");
    let words = store
        .preview_assistant(&preview(&q, "in-progress"))
        .unwrap();
    store
        .connection()
        .execute_batch(crate::store::proposals::tests::wire_migration::UNDO_V29)
        .unwrap();
    assert_eq!(store.schema_version().unwrap(), 28);
    let pending = store.pending_assistant().unwrap().unwrap();
    let before = details(&store, &q);
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let after = store.pending_assistant().unwrap().unwrap();
    assert_eq!(pending.session, after.session);
    assert_eq!(pending.request_digest, after.request_digest);
    assert_eq!(after.run.as_deref(), Some("in-progress"));
    assert_eq!(after.words_n, Some(words.n));
    assert_eq!(details(&store, &q), before);
    assert_eq!(store.ask_receipt(&request).unwrap(), Some(q));
    assert_eq!(
        store
            .connection()
            .query_row("SELECT count(*) FROM suggestion_deferrals", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn replay_precedes_host_selection_and_session_checks_even_after_trim() {
    let mut store = blank();
    let request = ask("only", None);
    assert_eq!(store.ask_receipt(&request).unwrap(), None);
    let (q, _) = submit(&mut store, &request);
    let next = ask("next", Some(&q.session));
    assert!(matches!(
        store.submit_assistant(&next, t("11:20"), queue),
        Err(AgentsError::Conflict(_))
    ));
    assert!(matches!(
        store.ask_receipt(&ask("only", Some(&q.session))),
        Err(AgentsError::Conflict(_))
    ));
    let mut changed = request.clone();
    if let AskTurn::Question { text, .. } = &mut changed.turn {
        text.push(' ');
    }
    assert!(matches!(
        store.submit_assistant(&changed, t("11:21"), queue),
        Err(AgentsError::Conflict(_))
    ));
    let stop = finish(&store, Name::Stopped, AssistantOutcome::Stopped);
    store.finish_assistant(&stop).unwrap();
    assert!(matches!(
        store.submit_assistant(&ask("fresh", None), t("11:21"), queue),
        Err(AgentsError::Conflict(_))
    ));
    // Precisely at the retention boundary. Advance the counter instead of making 20,000 calls.
    store
        .connection()
        .execute(
            "UPDATE agent_sessions SET entries_n=?1",
            [crate::store::MAX_ENTRIES as i64],
        )
        .unwrap();
    let (second, _) = submit(&mut store, &next);
    assert_eq!(second.entry.n, crate::store::MAX_ENTRIES + 1);
    assert!(details(&store, &q).is_empty());
    let before = store.connection().total_changes();
    assert_eq!(store.ask_receipt(&request).unwrap(), Some(q.clone()));
    let replay = store
        .submit_assistant::<()>(&request, t("11:50"), |_| panic!("replay prepared"))
        .unwrap();
    assert!(matches!(replay,AssistantSubmit::Replay(stored) if stored==q));
    assert_eq!(store.connection().total_changes(), before);
    assert_eq!(
        store.pending_assistant().unwrap().unwrap().question_n,
        second.entry.n
    );
}

#[test]
fn only_one_first_key_wins_and_replays_never_launch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    for shared in [false, true] {
        let path = path.with_extension(if shared { "same" } else { "different" });
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut writers = Vec::new();
        for key in ["one", if shared { "one" } else { "two" }] {
            let mut store = Store::open(&path).unwrap();
            let gate = gate.clone();
            writers.push(std::thread::spawn(move || {
                gate.wait();
                match store.submit_assistant(&ask(key, None), t("11:20"), queue) {
                    Ok(AssistantSubmit::Accepted { .. }) => "accepted",
                    Ok(AssistantSubmit::Replay(_)) => "replayed",
                    Err(AgentsError::Conflict(_)) => "conflict",
                    _ => panic!(),
                }
            }));
        }
        let mut results: Vec<_> = writers.into_iter().map(|h| h.join().unwrap()).collect();
        results.sort();
        assert_eq!(
            results,
            ["accepted", if shared { "replayed" } else { "conflict" }]
        );
    }
}

#[test]
fn previews_require_exact_run_question_and_entry_including_first_append() {
    let mut store = blank();
    let (q, _) = submit(&mut store, &ask("first", None));
    start(&mut store, &q, "a");
    let mut p = preview(&q, "wrong");
    assert!(store.preview_assistant(&p).is_err());
    p.run = "a".into();
    p.question_n = 2;
    assert!(store.preview_assistant(&p).is_err());
    p.question_n = 1;
    let e = store.preview_assistant(&p).unwrap();
    assert_eq!(e.n, 2);
    assert!(store.preview_assistant(&p).is_err());
    p.words_n = Some(1);
    assert!(store.preview_assistant(&p).is_err());
    p.words_n = Some(2);
    p.at = t("11:22");
    p.text = "🦀草abc".into();
    let last = store.preview_assistant(&p).unwrap();
    assert_eq!(last.at, e.at);
    assert_eq!(details(&store, &q).len(), 1);
    let mut f = finish(&store, Name::Idle, answer(vec![], vec![]));
    f.words_n = None;
    assert!(store.finish_assistant(&f).is_err());
    f.words_n = Some(2);
    f.run = Some("previous".into());
    assert!(store.finish_assistant(&f).is_err());
    f.run = Some("a".into());
    let done = store.finish_assistant(&f).unwrap();
    assert_eq!(done.words, Some(last));
    assert_eq!(details(&store, &q).len(), 2);
    assert!(store.finish_assistant(&f).is_err());
    assert!(store.preview_assistant(&p).is_err());
    assert!(store.open_agent_sessions().unwrap().is_empty());
    let (second, _) = submit(&mut store, &ask("next", Some(&q.session)));
    start(&mut store, &second, "b");
    assert!(store.finish_assistant(&f).is_err());
    assert!(store.preview_assistant(&preview(&q, "a")).is_err());
    let mut wrong = finish(&store, Name::Idle, answer(vec![], vec![]));
    wrong.question_n = 1;
    assert!(store.finish_assistant(&wrong).is_err());
    let done = finish(&store, Name::Idle, answer(vec![], vec![]));
    assert_eq!(store.finish_assistant(&done).unwrap().words.unwrap().n, 4);
}

#[test]
fn no_generic_write_or_agent_key_replay_can_bypass_the_panel() {
    let mut store = world();
    let mut ordinary = record(2, AgentRole::Assistant, "11:00");
    store.save_session(&ordinary, t("11:00")).unwrap();
    go(&mut store, &mut ordinary, Name::Working, "11:12").unwrap();
    let params = dev(&previews()[0], "proposal-key");
    store
        .propose_as_agent(&ordinary.id, &params, &Accept, j("11:18"))
        .unwrap();
    let (q, _) = submit(&mut store, &ask("panel", None));
    start(&mut store, &q, "run");
    let panel = store
        .agent_session_record(&q.session)
        .unwrap()
        .unwrap()
        .record;
    let before = store.connection().total_changes();
    for key in ["proposal-key", "new-key"] {
        assert!(
            store
                .propose_as_agent(&q.session, &dev(&previews()[0], key), &Accept, j("11:21"))
                .is_err()
        );
    }
    let request = crate::store::NewRequest {
        id: crate::ids::request_id(j("11:21")).unwrap(),
        bridge: "jira".parse().unwrap(),
        kind: "object".parse().unwrap(),
        params: Default::default(),
        deadline: t("11:31"),
    };
    assert!(matches!(
        store.new_agent_request(&request, &q.session, &"a".repeat(64), j("11:21")),
        Err(AgentsError::Conflict(_))
    ));
    let fetched = crate::store::Fetched::Event(1);
    assert!(matches!(
        store.record_fetched("run", "jira:issue:PAY-42", &fetched, t("11:21")),
        Err(AgentsError::Conflict(_))
    ));
    let words = EntryWhat::Words {
        text: "private-packet".into(),
    };
    assert!(store.append_entry(&q.session, t("11:22"), &words).is_err());
    assert!(store.replace_entry(&q.session, 1, &words).is_err());
    assert!(
        store
            .end_run(&q.session, RunOutcome::Rested, t("11:22"), None)
            .is_err()
    );
    for name in [
        Name::Idle,
        Name::Live,
        Name::Queued,
        Name::Stopped,
        Name::Done,
    ] {
        assert!(
            store
                .save_session(&moved(&panel, name, "11:22"), t("11:22"))
                .is_err()
        );
    }
    let a = new_ask(&panel, 1, question(), "11:22");
    assert!(store.ask(&a, Some(&needing(&panel, &a))).is_err());
    assert_eq!(store.connection().total_changes(), before);
    let snapshot = store.agent_session(&q.session).unwrap().unwrap();
    assert!(!json!(snapshot).to_string().contains("private-packet"));
    assert_eq!(snapshot.entries, vec![q.entry]);
}

fn steps(kinds: &[StepKind]) -> Vec<WalkthroughStep> {
    kinds
        .iter()
        .enumerate()
        .map(|(i, k)| WalkthroughStep {
            kind: *k,
            start: i,
            end: i + 1,
        })
        .collect()
}

#[test]
fn the_review_or_simple_walkthrough_is_bound_at_acceptance_and_spans_count_scalars() {
    for (i, expected, wrong) in [
        (2, StepKind::REVIEW.as_slice(), StepKind::SIMPLE.as_slice()),
        (0, &StepKind::SIMPLE[1..], StepKind::REVIEW.as_slice()),
    ] {
        let mut store = world();
        let proposal = store
            .propose(
                &dev(&previews()[i], "card"),
                &Author::Dev,
                &Accept,
                j("11:18"),
            )
            .unwrap()
            .0
            .proposal;
        let request = Ask {
            turn: AskTurn::Walkthrough {
                proposal: proposal.clone(),
                revision: 1,
            },
            ..ask("steps", None)
        };
        let stale = Ask {
            turn: AskTurn::Walkthrough {
                proposal: proposal.clone(),
                revision: 2,
            },
            ..ask("stale", None)
        };
        assert!(matches!(
            store.submit_assistant::<()>(&stale, t("11:20"), |_| panic!()),
            Err(AgentsError::Conflict(_))
        ));
        let (q, _) = submit(&mut store, &request);
        assert_eq!(
            q.entry.what,
            EntryWhat::You {
                text: "Walk me through".into()
            }
        );
        assert_eq!(
            details(&store, &q),
            [AskDetail::Walkthrough {
                n: 1,
                proposal: proposal.clone(),
                revision: 1
            }]
        );
        start(&mut store, &q, "walk");
        let mut bad_end = steps(expected);
        bad_end.last_mut().unwrap().end = 6;
        let mut overlap = steps(expected);
        overlap[1].start = 0;
        for spans in [
            vec![],
            steps(wrong),
            bad_end,
            overlap,
            steps(&[StepKind::Evidence, StepKind::Summary]),
        ] {
            let f = finish(&store, Name::Idle, answer(vec![], spans));
            assert!(store.finish_assistant(&f).is_err());
            assert!(
                store
                    .pending_assistant()
                    .unwrap()
                    .unwrap()
                    .words_n
                    .is_none()
            );
            assert_eq!(
                store
                    .agent_session(&q.session)
                    .unwrap()
                    .unwrap()
                    .entries
                    .len(),
                1
            );
        }
        // Selection already cites the proposal. An answer need not duplicate it.
        let f = finish(&store, Name::Idle, answer(vec![], steps(expected)));
        let entry = store.finish_assistant(&f).unwrap().words.unwrap();
        let page = store
            .ask_details(&GetAskDetails {
                session: q.session.clone(),
                entries: vec![2],
            })
            .unwrap();
        assert_eq!(
            page.details,
            [AskDetail::Answer {
                n: 2,
                question_n: 1,
                citations: vec![],
                steps: steps(expected)
            }]
        );
        assert!(page.details[0].matches_entry(&entry));
        assert_eq!(store.ask_receipt(&request).unwrap(), Some(q));
    }
}

#[test]
fn answers_can_only_link_the_exact_evidence_accepted_for_that_turn() {
    let mut store = world();
    let proposal = store
        .propose(
            &dev(&previews()[0], "reply"),
            &Author::Dev,
            &Accept,
            j("11:18"),
        )
        .unwrap()
        .0
        .proposal;
    let request = Ask {
        turn: AskTurn::Question {
            text: "why?".into(),
            selection: AskSelection::Proposal {
                id: proposal.clone(),
                revision: 1,
            },
        },
        ..ask("first", None)
    };
    let (q, allowed) = submit(&mut store, &request);
    start(&mut store, &q, "answer");
    assert!(
        allowed
            .iter()
            .any(|c| matches!(c, AskCitation::Event { .. }))
    );
    let event = allowed
        .iter()
        .find(|c| matches!(c, AskCitation::Event { .. }))
        .unwrap()
        .clone();
    let mut edited = event.clone();
    if let AskCitation::Event { revision, .. } = &mut edited {
        *revision += 1;
    }
    let mut foreign = event.clone();
    if let AskCitation::Event { bridge, .. } = &mut foreign {
        *bridge = "other".parse().unwrap();
    }
    store
        .forget_bridge(&"slack".parse().unwrap(), j("11:21"))
        .unwrap();
    assert_eq!(store.ask_receipt(&request).unwrap(), Some(q.clone()));
    for invalid in [
        answer(vec![event.clone(), event.clone()], vec![]),
        answer(vec![foreign], vec![]),
        answer(vec![edited], vec![]),
        answer(
            vec![AskCitation::Proposal {
                id: proposal,
                revision: 2,
            }],
            vec![],
        ),
        answer(vec![], steps(&StepKind::SIMPLE)),
        AssistantOutcome::Answer {
            text: "  ".into(),
            citations: vec![],
            steps: vec![],
        },
    ] {
        let f = finish(&store, Name::Idle, invalid);
        assert!(matches!(
            store.finish_assistant(&f),
            Err(AgentsError::Invalid { .. })
        ));
    }
    let f = finish(&store, Name::Idle, answer(allowed.clone(), vec![]));
    store.finish_assistant(&f).unwrap();
    assert_eq!(
        details(&store, &q)[1],
        AskDetail::Answer {
            n: 2,
            question_n: 1,
            citations: allowed,
            steps: vec![]
        }
    );
    let (second, _) = submit(&mut store, &ask("second", Some(&q.session)));
    start(&mut store, &second, "two");
    let f = finish(&store, Name::Idle, answer(vec![event], vec![]));
    assert!(store.finish_assistant(&f).is_err());
    let wrong = GetAskDetails {
        session: sid(5),
        entries: vec![1],
    };
    assert!(matches!(
        store.ask_details(&wrong),
        Err(AgentsError::NotFound(_))
    ));
    assert!(
        store
            .ask_details(&GetAskDetails {
                session: q.session,
                entries: vec![1, 1]
            })
            .is_err()
    );
}

#[test]
fn a_failed_last_write_rolls_back_the_whole_accept_preview_or_finish() {
    let mut store = blank();
    let request = ask("once", None);
    let bad = store.submit_assistant(&request, t("11:20"), |input| {
        let (mut r, launch) = queue(input)?;
        r.role = AgentRole::Coder;
        Ok((r, launch))
    });
    assert!(bad.is_err());
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_pending BEFORE INSERT ON assistant_pending
        BEGIN SELECT RAISE(ABORT,'full'); END;",
        )
        .unwrap();
    assert!(store.submit_assistant(&request, t("11:20"), queue).is_err());
    assert!(store.assistant().unwrap().session.is_none());
    assert!(store.ask_receipt(&request).unwrap().is_none());
    assert!(store.open_agent_sessions().unwrap().is_empty());
    store
        .connection()
        .execute_batch("DROP TRIGGER no_pending")
        .unwrap();
    let (q, _) = submit(&mut store, &request);
    start(&mut store, &q, "run");
    let p = preview(&q, "run");
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_words BEFORE UPDATE OF words_n ON assistant_pending
        BEGIN SELECT RAISE(ABORT,'full'); END;",
        )
        .unwrap();
    assert!(store.preview_assistant(&p).is_err());
    assert!(
        store
            .pending_assistant()
            .unwrap()
            .unwrap()
            .words_n
            .is_none()
    );
    store
        .connection()
        .execute_batch("DROP TRIGGER no_words")
        .unwrap();
    let first = store.preview_assistant(&p).unwrap();
    assert_eq!(first.n, 2);
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_end BEFORE DELETE ON assistant_pending
        BEGIN SELECT RAISE(ABORT,'full'); END;",
        )
        .unwrap();
    let f = finish(&store, Name::Idle, answer(vec![], vec![]));
    assert!(store.finish_assistant(&f).is_err());
    assert_eq!(store.pending_assistant().unwrap().unwrap().words_n, Some(2));
    assert_eq!(
        store.agent_session(&q.session).unwrap().unwrap().entries[0],
        first
    );
    assert!(store.run_of("run").unwrap().unwrap().open);
    assert_eq!(details(&store, &q).len(), 1);
    store
        .connection()
        .execute_batch("DROP TRIGGER no_end")
        .unwrap();
    assert_eq!(store.finish_assistant(&f).unwrap().words.unwrap().n, 2);
}

#[test]
fn interrupt_stop_and_failure_keep_partial_words_but_never_complete_or_resume() {
    for (exit, name) in [
        (AssistantOutcome::Interrupted, Name::Failed),
        (AssistantOutcome::Failed, Name::Failed),
        (AssistantOutcome::Stopped, Name::Stopped),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stream.db");
        let mut store = Store::open(&path).unwrap();
        let request = ask("launch", None);
        let (q, _) = submit(&mut store, &request);
        start(&mut store, &q, "run");
        let entry = store.preview_assistant(&preview(&q, "run")).unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let pending = store.pending_assistant().unwrap().unwrap();
        assert!(!pending.unstarted);
        assert_eq!(pending.run.as_deref(), Some("run"));
        assert_eq!(pending.words_n, Some(entry.n));
        let f = finish(&store, name, exit);
        assert!(store.finish_assistant(&f).unwrap().words.is_none());
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.assistant().unwrap().session, Some(q.session.clone()));
        assert!(store.pending_assistant().unwrap().is_none());
        assert!(store.open_agent_sessions().unwrap().is_empty());
        assert_eq!(
            store.agent_session(&q.session).unwrap().unwrap().entries[0],
            entry
        );
        assert_eq!(details(&store, &q).len(), 1);
        assert!(matches!(
            store.submit_assistant(&request, t("11:25"), queue),
            Ok(AssistantSubmit::Replay(_))
        ));
        assert!(store.start_run(&q.session, "another", t("11:25")).is_err());
        assert!(store.run_of("another").unwrap().is_none());
    }
}
