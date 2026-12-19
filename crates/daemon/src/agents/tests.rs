//! The adapters on the daemon's store thread. The shared host suite is in tests/agents_asks.rs.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::fake::ManualWall;
use armageddon_agents::governor::{Charge, Entry, Governor, Ledger, Limits, Reservation, RunId};
use armageddon_agents::host::{
    Ends, HostStore, IntakeStore, SessionRecord, SessionSetup, StoreError, ThreadKey, TriageWrite,
    Turn, TurnKind,
};
use armageddon_agents::mcp::Proposes;
use armageddon_agents::prompt::Nonce;
use armageddon_agents::{Budget, Role, SessionId};
use armageddon_core::store::{AgentsError, MayPropose, Store, StoreError as CoreError};
use armageddon_proto::local_api::agents::asks::AskState;
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::{BridgeId, Timestamp};
use jiff::tz::TimeZone;

use super::{CoreLedger, CoreStore, errors, from_core, to_core};
use crate::store::{StoreCallError, StoreThread};

fn at() -> Timestamp {
    "2026-12-16T12:00:00Z".parse().unwrap()
}

#[test]
fn refusals_keep_their_kind_and_detail() {
    use AgentsError as A;
    use StoreError as E;
    let current = armageddon_core::ids::session_id(at().into()).unwrap();
    let state = AskState::Withdrawn { at: at() };
    let db = CoreError::TooNew {
        found: 42,
        known: 41,
    };
    let why = db.to_string();
    for (given, want) in [
        (A::NotFound("run"), E::NotFound("run")),
        (
            A::DrafterBusy {
                current: current.clone(),
            },
            E::DrafterBusy { current },
        ),
        (
            A::AskEnded {
                state: state.clone(),
            },
            E::AskEnded { state },
        ),
        (A::Conflict("busy".into()), E::Conflict("busy".into())),
        (
            A::Invalid {
                path: "model",
                message: "empty".into(),
            },
            E::Invalid("model: empty".into()),
        ),
        (A::Store(db), E::Failed(why)),
    ] {
        assert_eq!(errors::agents(given), want);
    }
    for e in [StoreCallError::Closed, StoreCallError::Panicked] {
        let want = E::Failed(e.to_string());
        assert_eq!(errors::call(e), want);
    }
}

#[tokio::test]
async fn a_drafters_record_round_trips_and_core_owns_the_state_and_times() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle.clone());
    let key = ThreadKey {
        bridge: BridgeId::try_from("slack").unwrap(),
        subject: "slack:msg:C1:1".try_into().unwrap(),
    };
    let event: armageddon_proto::ids::EventId = "slack:msg:C1:1".try_into().unwrap();
    let first = Turn::of("start here", TurnKind::First);
    let mut r = SessionRecord {
        id: store.new_id().unwrap(),
        claude: SessionId::random(),
        setup: SessionSetup {
            role: Role::Drafter,
            cwd: "/data/runs/a".into(),
            model: None,
            prompt: Some("draft a reply".into()),
            budget_usd: Some(0.5),
            workstream: None,
            first: first.clone(),
            ends: Ends::Done,
            proposes: Proposes::Reply {
                bridge: key.bridge.clone(),
                r#in: event.clone(),
            },
            thread: Some(key.clone()),
            nonce: Some(Nonce::fixed([0xab; 16])),
        },
        model: "haiku".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at(),
        },
        started_at: at(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: false,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: Some(first),
        bridge_waits: vec![],
        question: None,
        open_tools: vec![],
        given_through: Some(37),
        pressed_through: None,
        pending_guides: Vec::new(),
    };
    store.save(r.clone(), at()).await.unwrap();
    assert_eq!(
        store.drafter_of(key.clone()).await.unwrap(),
        Some(r.id.clone())
    );
    assert_eq!(store.open_sessions().await.unwrap(), [r.clone()]);
    let id = r.id.clone();
    let mut saved = handle
        .call(move |s| s.agent_session_record(&id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.record.thread.as_deref(),
        Some("slack\nslack:msg:C1:1")
    );
    assert_eq!(
        saved.record.proposes,
        MayPropose::Reply {
            bridge: key.bridge,
            r#in: event
        }
    );
    // An inconsistent host JSON cannot broaden a drafter's authority on restart.
    let reject = |bad: SessionRecord| {
        let mut changed = saved.clone();
        changed.record.host = serde_json::to_string(&bad).unwrap();
        let err = from_core(changed).unwrap_err().to_string();
        for secret in [
            bad.id.as_str(),
            bad.claude.as_str(),
            "private",
            "slack:msg:C1:1",
        ] {
            assert!(!err.contains(secret));
        }
    };
    let mut bad = r.clone();
    bad.setup.proposes = Proposes::Any;
    reject(bad);
    let mut bad = r.clone();
    bad.setup.role = Role::Assistant;
    reject(bad);
    let mut bad = r.clone();
    bad.setup.cwd = "/private".into();
    reject(bad);
    let mut bad = r.clone();
    bad.setup.workstream = Some("ws_00000000000000000000000009".try_into().unwrap());
    reject(bad);
    let mut bad = r.clone();
    bad.setup.thread = None;
    reject(bad);
    let mut bad = r.clone();
    bad.claude = SessionId::random();
    reject(bad);
    let mut bad = r.clone();
    bad.id = store.new_id().unwrap();
    reject(bad);
    let mut malformed = saved.clone();
    malformed.record.host = malformed.record.host.replace("\"drafter\"", "\"private\"");
    let error = from_core(malformed).unwrap_err().to_string();
    assert!(!error.contains("private"));
    saved.record.state = SessionState::Stopped;
    saved.record.ended_at = Some(at());
    saved.record.ran_ms = 123;
    saved.record.cost_micros = Some(456);
    r.state = SessionState::Stopped;
    r.ended_at = Some(at());
    r.ran_ms = 123;
    r.cost_micros = Some(456);
    assert_eq!(from_core(saved).unwrap(), r);
    r.model.clear();
    assert!(matches!(to_core(&r), Err(StoreError::Invalid(_))));
    drop((handle, store));
    thread.join();
}

#[tokio::test]
async fn the_intake_reads_new_events_and_moves_the_cursor_with_the_triage() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle.clone());
    let start = store.begin_intake().await.unwrap();
    handle
        .call(|s| {
            let item = serde_json::from_value(serde_json::json!({
                "id":"slack:msg:C1:1", "kind":"message.channel", "occurred_at":at(),
                "scope":"c", "subject":"slack:msg:C1:1", "text":"hello"
            }))
            .unwrap();
            s.ingest_events(&BridgeId::try_from("slack").unwrap(), &[item], at().into())?;
            Ok(())
        })
        .await
        .unwrap();
    let events = store.events_after(start, 1).await.unwrap();
    assert_eq!(events.len(), 1);
    let (seq, e) = &events[0];
    assert!(*seq > start);
    assert_eq!(e.bridge.as_str(), "slack");
    assert_eq!(e.event.id.as_str(), "slack:msg:C1:1");
    assert!(!e.history && !e.answered);
    let write = TriageWrite {
        at: at(),
        through: *seq,
        events: vec![*seq],
        record: "{}".into(),
        decisions: vec![],
    };
    store.record_triage(write.clone()).await.unwrap();
    assert_eq!(store.begin_intake().await.unwrap(), *seq);
    assert!(matches!(
        store.record_triage(write).await,
        Err(StoreError::Conflict(_))
    ));
    drop((handle, store));
    thread.join();
}

#[tokio::test]
async fn triage_decisions_persist_revision_and_mark_inbox() {
    use armageddon_agents::host::RecordedDecision;
    use armageddon_proto::local_api::triage::{
        GetEventTriage, ListTriageEvents, TriageOutcome, WorkstreamDecision,
    };

    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let changes = Arc::new(crate::changes::Changes::new());
    let store = CoreStore::with_changes(handle.clone(), changes.clone());
    let start = store.begin_intake().await.unwrap();
    let bridge = BridgeId::try_from("slack").unwrap();
    let event_id: armageddon_proto::EventId = "slack:msg:C1:42".parse().unwrap();

    handle
        .call({
            let bridge = bridge.clone();
            move |s| {
                let item = serde_json::from_value(serde_json::json!({
                    "id": "slack:msg:C1:42",
                    "kind": "message.channel",
                    "occurred_at": at(),
                    "scope": "c",
                    "subject": "slack:msg:C1:42",
                    "title": "Direct question",
                    "text": "Can you check this?"
                }))
                .unwrap();
                s.ingest_events(&bridge, &[item], at().into())?;
                Ok(())
            }
        })
        .await
        .unwrap();

    let events = store.events_after(start, 10).await.unwrap();
    assert_eq!(events.len(), 1);
    let (seq1, e1) = &events[0];
    assert_eq!(e1.revision, 1);

    // Clear any initial dirty marks before recording triage.
    let _ = changes.take();

    store
        .record_triage(TriageWrite {
            at: at(),
            through: *seq1,
            events: vec![*seq1],
            record: "{}".into(),
            decisions: vec![RecordedDecision {
                bridge: bridge.clone(),
                event_id: event_id.clone(),
                event_revision: e1.revision,
                outcome: TriageOutcome::Decided,
                playbook: None,
                workstream: WorkstreamDecision::None,
                needs_you: true,
                reason: "Needs direct attention".into(),
                runs: Vec::new(),
            }],
        })
        .await
        .unwrap();

    // Recording a triage decision marks proposals dirty so Topic::Inbox refreshes.
    assert!(changes.take().proposals);

    let (detail, list, inbox) = handle
        .call({
            let bridge = bridge.clone();
            let event_id = event_id.clone();
            move |s| {
                let detail = s.event_triage(&GetEventTriage {
                    bridge: bridge.clone(),
                    id: event_id,
                })?;
                let list = s.list_triage_events(&ListTriageEvents {
                    bridge: Some(bridge),
                    needs_you_only: true,
                    ..ListTriageEvents::default()
                })?;
                let inbox = s.inbox_in(at().into(), &TimeZone::UTC)?;
                Ok((detail, list, inbox))
            }
        })
        .await
        .unwrap();

    assert_eq!(detail.decisions.len(), 1);
    assert_eq!(detail.decisions[0].event_revision, 1);
    assert!(detail.decisions[0].needs_you);
    assert_eq!(list.items.len(), 1);
    assert_eq!(inbox.events.len(), 1);
    assert_eq!(inbox.events[0].event_id, event_id);
    assert_eq!(inbox.summary.needs_you, 1);

    // Editing the event bumps its revision to 2, which events_after propagates.
    handle
        .call({
            let bridge = bridge.clone();
            move |s| {
                let item = serde_json::from_value(serde_json::json!({
                    "id": "slack:msg:C1:42",
                    "kind": "message.channel",
                    "occurred_at": at(),
                    "scope": "c",
                    "subject": "slack:msg:C1:42",
                    "title": "Direct question",
                    "text": "Actually never mind, sorted it out."
                }))
                .unwrap();
                s.ingest_events(&bridge, &[item], at().into())?;
                Ok(())
            }
        })
        .await
        .unwrap();

    let revised = store.events_after(*seq1, 10).await.unwrap();
    assert_eq!(revised.len(), 1);
    let (seq2, e2) = &revised[0];
    assert_eq!(e2.revision, 2);

    // Superseding with needs_you: false also marks proposals dirty so Inbox drops it.
    let _ = changes.take();
    store
        .record_triage(TriageWrite {
            at: at(),
            through: *seq2,
            events: vec![*seq2],
            record: "{}".into(),
            decisions: vec![RecordedDecision {
                bridge: bridge.clone(),
                event_id: event_id.clone(),
                event_revision: e2.revision,
                outcome: TriageOutcome::Decided,
                playbook: None,
                workstream: WorkstreamDecision::None,
                needs_you: false,
                reason: "Resolved by sender".into(),
                runs: Vec::new(),
            }],
        })
        .await
        .unwrap();
    assert!(changes.take().proposals);

    let inbox_after = handle
        .call(|s| s.inbox_in(at().into(), &TimeZone::UTC))
        .await
        .unwrap();
    assert!(inbox_after.events.is_empty());
    assert_eq!(inbox_after.summary.needs_you, 0);

    drop((handle, store));
    thread.join();
}

#[tokio::test]
async fn a_dropped_reservation_closes_at_zero_even_if_its_insert_is_still_queued() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let (thread, handle) = StoreThread::spawn(Store::open(&db).unwrap(), 8).unwrap();
    let ledger = Arc::new(CoreLedger::new(handle.clone()));
    let now = jiff::Timestamp::from(at());
    let wall = Arc::new(ManualWall::new(now, TimeZone::UTC));
    let gov = Governor::open(Limits::proposed(), ledger.clone(), wall.clone())
        .await
        .unwrap();

    // The writer cannot answer the reservation until the gate opens. Poll once with a free
    // governor slot and a free queue slot, then drop the permit future while it awaits the row.
    let (release, gate) = std::sync::mpsc::channel();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let held = tokio::spawn(async move {
        handle
            .call(move |_| {
                entered.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    tokio::time::timeout(Duration::from_secs(10), ready)
        .await
        .unwrap()
        .unwrap();
    tokio::select! {
        biased;
        _ = gov.permit(Role::Drafter, Some(Budget::usd(0.5).unwrap())) => panic!("writer held"),
        () = std::future::ready(()) => {}
    }
    assert_eq!(gov.status().total.running, 0);
    release.send(()).unwrap();
    held.await.unwrap();
    drop((gov, ledger));
    // The drop guard's charge owns the last handle. Join off the runtime so it can finish.
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap();

    let (thread, handle) = StoreThread::spawn(Store::open(&db).unwrap(), 8).unwrap();
    let ledger = Arc::new(CoreLedger::new(handle));
    let gov = Governor::open(Limits::proposed(), ledger.clone(), wall)
        .await
        .unwrap();
    let entries = ledger.since(now).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].reservation.most, Some(500_000));
    assert_eq!(
        entries[0].charge,
        Some(Charge {
            usd: 0,
            at: now,
            failed: false,
            session_total: None,
            estimated: false
        })
    );
    assert_eq!(gov.status().total.spent_usd, 0.0);

    let reservation = Reservation {
        id: RunId::random(),
        role: Role::Coder,
        most: None,
        at: now,
        session: Some("conversation".into()),
    };
    let charge = Charge {
        usd: 17,
        at: now,
        failed: true,
        session_total: Some(42),
        estimated: true,
    };
    ledger.reserve(reservation.clone()).await.unwrap();
    ledger.charge(reservation.id.clone(), charge).await.unwrap();
    assert_eq!(
        ledger.session_total("conversation".into()).await.unwrap(),
        Some(42)
    );
    assert!(ledger.since(now).await.unwrap().contains(&Entry {
        reservation,
        charge: Some(charge)
    }));
    drop((gov, ledger));
    thread.join();
}

#[test]
fn stored_turns_refuse_malformed_base64_and_non_utf8() {
    for text in ["!", "/w=="] {
        let turn = serde_json::json!({"text": text, "kind": "first"});
        assert!(serde_json::from_value::<Turn>(turn).is_err());
    }
}

#[test]
fn a_stored_nonce_is_exactly_sixteen_hex_pairs() {
    let nonce = Nonce::fixed([0xab; 16]);
    assert_eq!(serde_json::to_value(nonce).unwrap(), "ab".repeat(16));
    for malformed in ["+1".repeat(16), "ff".repeat(15), "é".repeat(16)] {
        assert!(serde_json::from_value::<Nonce>(malformed.into()).is_err());
    }
}

// Queue one store call behind a held writer, then lose the waiting task before the commit.
pub(super) async fn drop_waiter(handle: &crate::store::StoreHandle, call: impl Future) {
    let (release, gate) = std::sync::mpsc::channel();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let writer = handle.clone();
    let held = tokio::spawn(async move {
        writer
            .call(move |_| {
                entered.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    tokio::time::timeout(Duration::from_secs(10), ready)
        .await
        .unwrap()
        .unwrap();
    tokio::select! {
        biased;
        _ = call => panic!("writer still held"),
        () = std::future::ready(()) => {}
    }
    release.send(()).unwrap();
    held.await.unwrap();
    handle.call(|_| Ok(())).await.unwrap();
}

#[tokio::test]
async fn panel_publication_survives_dropped_waiters_and_is_silent_on_replay_and_rollback() {
    use crate::changes::{Changes, Dirty};
    use armageddon_agents::host::{
        AskAdapter, AssistantFinish, AssistantOutcome, AssistantPreview, Submitted,
    };
    use armageddon_agents::mcp::RunRef;
    use armageddon_core::token::mask_all;
    use armageddon_proto::local_api::agents::assistant::{Ask, AskSelection, AskTurn};
    use armageddon_proto::local_api::agents::transcript::EntryWhat;
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let changes = Arc::new(Changes::default());
    let store = CoreStore::with_changes(handle.clone(), changes.clone());
    let adapter = AskAdapter::new("/private/test".into(), mask_all);
    let request = Ask {
        key: "key".try_into().unwrap(),
        expected_session: None,
        turn: AskTurn::Question {
            text: "What's left?".into(),
            selection: AskSelection::None,
        },
    };
    // A session write reads the workstreams again too: a card's agent is its session's.
    let session_mark = Dirty {
        agents: true,
        workstreams: true,
        ..Default::default()
    };
    drop_waiter(
        &handle,
        store.submit_assistant(request.clone(), adapter.clone(), at()),
    )
    .await;
    assert_eq!(changes.take(), session_mark);
    let mut p = store.pending_assistant().await.unwrap().unwrap();
    let id = p.session.id.clone();
    changes.watch_session(&id);
    let committed_entry = || {
        let entries = changes.take_entries(&id).unwrap();
        assert!(!entries.lost);
        assert_eq!(entries.rows.len(), 1);
        let (entry, _) = entries.rows.into_values().next().unwrap();
        entry
    };
    let replay = store
        .submit_assistant(request.clone(), adapter.clone(), at())
        .await
        .unwrap();
    let Submitted::Replay(original) = replay else {
        panic!("replayed a launch")
    };
    assert_eq!(original.session, id);
    assert_eq!(original.entry.n, p.question_n);
    assert!(changes.take().is_empty() && !changes.entries_pending());

    let mut wrong = p.session.clone();
    wrong.setup.first.kind = TurnKind::First;
    assert!(store.save(wrong, at()).await.is_err());
    assert!(
        store
            .append(
                id.clone(),
                at(),
                EntryWhat::Words {
                    text: "generic".into()
                }
            )
            .await
            .is_err()
    );
    assert!(changes.take().is_empty() && !changes.entries_pending());
    let run = RunRef("panel-run".into());
    store
        .start_run(id.clone(), run.clone(), at())
        .await
        .unwrap();
    p.session.queued_turn = None;
    p.session.state = SessionState::Working { doing: None };
    p.session.running_since = Some(at());
    store.save(p.session.clone(), at()).await.unwrap();
    assert_eq!(changes.take(), session_mark);
    let preview = |question_n| AssistantPreview {
        session: id.clone(),
        question_n,
        run: run.clone(),
        words_n: None,
        at: at(),
        text: "Partial".into(),
    };
    assert!(
        store
            .preview_assistant(preview(p.question_n + 1))
            .await
            .is_err()
    );
    assert!(changes.take().is_empty() && !changes.entries_pending());
    drop_waiter(&handle, store.preview_assistant(preview(p.question_n))).await;
    let partial = committed_entry();
    assert_eq!(partial.n, p.question_n + 1);
    assert_eq!(
        partial.what,
        EntryWhat::Words {
            text: "Partial".into()
        }
    );
    assert!(changes.take().is_empty());

    // A non-running record cannot retain running_since. Core discovers this after
    // the provisional final Words and metadata writes, and must roll them back.
    p.session.state = SessionState::Idle;
    let mut finish = AssistantFinish {
        session: id.clone(),
        question_n: p.question_n,
        run: Some(run),
        words_n: Some(partial.n),
        record: p.session,
        at: at(),
        outcome: AssistantOutcome::Answer {
            text: "Done".into(),
            citations: vec![],
            steps: vec![],
        },
    };
    assert!(store.finish_assistant(finish.clone()).await.is_err());
    assert!(changes.take().is_empty() && !changes.entries_pending());
    assert_eq!(
        store.pending_assistant().await.unwrap().unwrap().words_n,
        Some(partial.n)
    );
    finish.record.running_since = None;
    drop_waiter(&handle, store.finish_assistant(finish.clone())).await;
    assert_eq!(changes.take(), session_mark);
    let done = committed_entry();
    assert_eq!(done.n, partial.n);
    assert_eq!(done.at, partial.at);
    assert_eq!(
        done.what,
        EntryWhat::Words {
            text: "Done".into()
        }
    );
    assert!(store.pending_assistant().await.unwrap().is_none());
    let next = Ask {
        key: "next".try_into().unwrap(),
        expected_session: Some(id.clone()),
        ..request
    };
    drop_waiter(&handle, store.submit_assistant(next, adapter, at())).await;
    assert_eq!(changes.take(), session_mark);
    let question = committed_entry();
    assert_eq!(question.n, done.n + 1);
    assert_eq!(question.what, original.entry.what);
    assert!(store.finish_assistant(finish).await.is_err());
    assert!(changes.take().is_empty() && !changes.entries_pending());
    drop((store, handle));
    thread.join();
}

fn review_candidate(store: &CoreStore) -> SessionRecord {
    use armageddon_agents::host::review::ReviewCandidate;
    use armageddon_proto::local_api::agents::settings::RoleSettings;

    ReviewCandidate {
        session: store.new_id().unwrap(),
        claude: SessionId::random(),
        settings: RoleSettings {
            role: armageddon_agents::host::agent_role(Role::Reviewer),
            model: "sonnet".try_into().unwrap(),
            at_once: 1,
            per_run_micros: None,
            per_day_micros: None,
        },
        at: at(),
    }
    .record(None)
}

#[tokio::test]
async fn an_ordinary_save_cannot_invent_an_automatic_review() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle);
    let record = review_candidate(&store);
    let result = store.save(record.clone(), at()).await;
    assert!(matches!(result, Err(StoreError::Conflict(_))));
    assert!(store.session(record.id).await.unwrap().is_none());
    drop(store);
    thread.join();
}

fn coder_marked(store: &CoreStore) -> SessionRecord {
    let mut record = review_candidate(store);
    record.setup.role = Role::Coder;
    record.setup.cwd = "coder".into();
    record.setup.first = Turn::of("", TurnKind::Coder);
    record
}

#[tokio::test]
async fn an_ordinary_save_cannot_reserve_a_coder() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle);
    let record = coder_marked(&store);
    let result = store.save(record.clone(), at()).await;
    assert_eq!(
        result.err(),
        Some(StoreError::Conflict("Reserved coder session.".into()))
    );
    assert!(store.session(record.id).await.unwrap().is_none());
    drop(store);
    thread.join();
}

/// Only claim_coder writes a Coder's record, with its job: a marked record without one is
/// neither loaded nor recovered.
#[tokio::test]
async fn a_marker_without_a_coder_job_cannot_be_loaded_or_recovered() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle.clone());
    let record = coder_marked(&store);
    let row = to_core(&record).unwrap();
    handle
        .call(move |s| Ok(s.save_session(&row, at())))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.session(record.id.clone()).await.err(),
        Some(StoreError::Conflict("Reserved coder session.".into()))
    );
    assert_eq!(
        store.open_sessions().await.err(),
        Some(StoreError::Conflict("Reserved coder session.".into()))
    );
    drop((store, handle));
    thread.join();
}

#[tokio::test]
async fn a_marker_without_a_review_binding_cannot_be_recovered() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle.clone());
    let record = review_candidate(&store);
    let row = to_core(&record).unwrap();
    handle
        .call(move |s| Ok(s.save_session(&row, at())))
        .await
        .unwrap()
        .unwrap();
    assert!(store.session(record.id).await.is_err());
    assert!(store.open_sessions().await.is_err());
    drop((handle, store));
    thread.join();
}

#[test]
fn production_and_the_scripted_review_host_both_consume_ready_requests() {
    use super::Config;

    assert!(Config::Production.review_sessions());
    assert!(
        Config::InjectedReview(Box::new(|_| panic!("unexpected driver start"))).review_sessions()
    );
    assert!(!Config::Injected(Box::new(|_| panic!("unexpected driver start"))).review_sessions());
}

#[test]
fn linked_moves_share_production_and_scripted_publication_only() {
    use super::Config;
    let make = |_| panic!("unexpected driver start");
    let review = Config::InjectedReview(Box::new(make));
    assert!(review.review_sessions());
    for config in [
        Config::Injected(Box::new(make)),
        Config::InjectedCommitments(Box::new(make)),
        review,
    ] {
        assert!(!config.fix_reads());
        assert!(!config.publish_moves());
    }
    let reads = Config::InjectedFixes(Box::new(make));
    assert!(reads.fix_reads());
    assert!(!reads.publish_moves());
    assert!(!reads.review_sessions());

    let moves = Config::InjectedMoves(Box::new(make));
    assert!(!moves.review_sessions());
    for config in [moves, Config::Production] {
        assert!(config.fix_reads());
        assert!(config.publish_moves());
    }
}

#[tokio::test]
async fn ordinary_writes_cannot_reserve_an_incident_or_queue_an_incident_turn() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let store = CoreStore::new(handle);
    for queued in [false, true] {
        let mut record = review_candidate(&store);
        record.setup.role = Role::Investigator;
        record.setup.first = Turn::of("", TurnKind::Incident);
        if queued {
            record.queued_turn = Some(record.setup.first.clone());
            record.setup.first = Turn::of("Inspect", TurnKind::First);
        }
        let result = store.save(record.clone(), at()).await;
        assert!(matches!(result, Err(StoreError::Conflict(_))));
        assert!(store.session(record.id).await.unwrap().is_none());
    }
    drop(store);
    thread.join();
}

mod incidents;
