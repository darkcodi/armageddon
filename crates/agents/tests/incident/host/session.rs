//! Simulate the durable incident rows separately from the host JSON.
use super::*;
use armageddon_agents::host::{BridgeWait, TurnKind};
use armageddon_proto::{StandardRequestKind, local_api::agents::asks::QuestionAnswer};

fn crash(w: &Writer, keep_claim: bool) -> Arc<Writer> {
    let mut next = Writer::new("ask");
    let copy = Arc::get_mut(&mut next).unwrap();
    copy.memory = w.memory.copy();
    if keep_claim {
        let old = w.rows.lock().unwrap();
        let rows = copy.rows.get_mut().unwrap();
        rows.claim = old.claim.clone();
        rows.run = old.run.clone();
    }
    next
}

#[tokio::test]
async fn a_marker_and_a_durable_owner_must_agree_even_after_completion() {
    let w = Writer::new("bare");
    let (host, id) = w.ready().await;
    w.ended(&host).await;
    let mut record = w.memory.session(id.clone()).await.unwrap().unwrap();
    let unbound = MemoryStore::default();
    let initial = w.rows.lock().unwrap().claim.as_ref().unwrap().record();
    assert!(unbound.save(initial, w.now()).await.is_err());
    assert!(unbound.sessions().is_empty());
    unbound.seed(record.clone());
    assert!(unbound.session(id.clone()).await.is_err());
    for kind in [TurnKind::First, TurnKind::Review, TurnKind::Panel] {
        record.setup.first.kind = kind;
        w.memory.seed(record.clone());
        assert!(w.memory.session(id.clone()).await.is_err());
        assert!(host.start_incident(w.key()).await.is_err());
        assert!(host.message(&id, "another turn").await.is_err());
        assert_eq!(w.memory.record(&id).unwrap(), record);
    }
    assert!(w.memory.entries(&id).is_empty());
    assert_eq!(w.launches.load(SeqCst), 0);
}

#[tokio::test]
async fn a_missing_pending_claim_cannot_fall_through_to_generic_interruption() {
    let w = Writer::new("ask");
    let (host, id) = w.ready().await;
    until(|| !w.memory.asks().is_empty()).await;
    let waiting = w.memory.record(&id).unwrap();
    for kind in [TurnKind::Incident, TurnKind::First] {
        let copy = crash(&w, false);
        let mut r = waiting.clone();
        r.setup.first.kind = kind;
        copy.memory.seed(r.clone());
        assert!(copy.open().await.is_err());
        assert_eq!(copy.memory.record(&id).unwrap(), r);
        assert!(copy.memory.asks()[0].needs_you);
        assert!(copy.memory.runs()[0].ended_at.is_none());
        assert!(copy.memory.entries(&id).is_empty());
        assert_eq!(copy.launches.load(SeqCst), 0);
    }
    host.stop(&id).await.unwrap();
}

#[tokio::test]
async fn restart_withdraws_only_the_bound_search_permission_once() {
    let w = Writer::new("ask");
    let (host, id) = w.ready().await;
    until(|| !w.memory.asks().is_empty()).await;
    let row = w.memory.asks().pop().unwrap();
    for mode in [
        "wrong-id",
        "wrong-query",
        "wrong-bridge",
        "wrong-tool",
        "wrong-kind",
        "hidden-wait",
    ] {
        let copy = crash(&w, true);
        let mut r = copy.memory.record(&id).unwrap();
        let SessionState::NeedsYou { ask } = &mut r.state else {
            panic!()
        };
        let AskWhat::Permission(p) = &mut ask.what else {
            panic!()
        };
        let Call::Bridge {
            bridge,
            kind,
            params,
            ..
        } = &mut p.call
        else {
            panic!()
        };
        match mode {
            "wrong-id" => ask.id = "ask_00000000000000000000000009".try_into().unwrap(),
            "wrong-query" => params.push(' '),
            "wrong-bridge" => *bridge = "another".try_into().unwrap(),
            "wrong-tool" => p.tool.text = "Bash".into(),
            "wrong-kind" => *kind = StandardRequestKind::Object.into(),
            _ => r.state = SessionState::Working { doing: None },
        }
        copy.memory.seed(r);
        assert!(copy.open().await.is_err(), "{mode}");
        assert!(copy.memory.asks()[0].needs_you);
        assert!(copy.memory.runs()[0].ended_at.is_none());
        assert!(copy.rows.lock().unwrap().finished.is_empty());
        assert_eq!(copy.launches.load(SeqCst), 0);
    }
    let copy = crash(&w, true);
    host.stop(&id).await.unwrap();
    for _ in 0..2 {
        let (host, _) = copy.open().await.unwrap();
        assert!(
            host.answer_permission(&row.id, PermissionChoice::AllowOnce, copy.now())
                .await
                .is_err()
        );
        assert!(host.retry(&id).await.is_err());
        assert!(host.open_live(&id).await.is_err());
        assert_eq!(
            copy.memory
                .session(id.clone())
                .await
                .unwrap()
                .unwrap()
                .state,
            SessionState::Failed {
                why: Failure::Interrupted,
                retry: false
            }
        );
        assert!(matches!(
            copy.memory.asks()[0].state,
            AskState::Withdrawn { .. }
        ));
        let entries = copy.memory.entries(&id);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].at, row.asked_at);
        assert!(
            matches!(&entries[0].what,EntryWhat::Ask { ask } if ask.as_ref()==&copy.memory.asks()[0])
        );
        host.close().await;
    }
    assert_eq!(copy.rows.lock().unwrap().finished, ["interrupted"]);
    assert!(copy.rows.lock().unwrap().reserved.is_empty());
    assert_eq!(copy.launches.load(SeqCst), 0);
}

#[tokio::test]
async fn only_stop_or_the_exact_permission_can_reach_the_active_incident() {
    let w = Writer::new("ask");
    let (host, id) = w.ready().await;
    until(|| !w.memory.asks().is_empty()).await;
    let row = w.memory.asks().pop().unwrap();
    let before = w.memory.session(id.clone()).await.unwrap().unwrap();
    let live = "live_00000000000000000000000001".try_into().unwrap();
    assert!(host.live_started(&id, &live, 2, 2).await.is_err());
    assert!(host.hand_back(&id, &live).await.is_err());
    assert!(host.open_live(&id).await.is_err());
    assert!(host.retry(&id).await.is_err());
    assert!(host.more(&id, Turn::more("more"), 2).await.is_err());
    assert!(
        host.answer_question(&row.id, QuestionAnswer::Choice { index: 0 }, w.now())
            .await
            .is_err()
    );
    let wait = BridgeWait {
        request: REQUEST.try_into().unwrap(),
        key: "other".into(),
        bridge: "splunk".try_into().unwrap(),
        kind: StandardRequestKind::Search.into(),
    };
    assert!(
        host.bridge_answered(&id, wait, json!({}).into())
            .await
            .is_err()
    );
    assert_eq!(w.memory.record(&id).unwrap(), before);
    assert_eq!(w.memory.asks(), std::slice::from_ref(&row));
    assert!(w.rows.lock().unwrap().reserved.is_empty());
    host.answer_permission(&row.id, PermissionChoice::AllowOnce, w.now())
        .await
        .unwrap();
    assert!(matches!(w.ended(&host).await, SessionState::Done { .. }));
    assert_eq!(w.rows.lock().unwrap().dispatches, 1);
}

#[tokio::test]
async fn a_bound_record_cannot_acquire_a_model_turn_or_generic_state() {
    let w = Writer::new("bare");
    let (host, id) = w.ready().await;
    w.ended(&host).await;
    let good = w.memory.session(id.clone()).await.unwrap().unwrap();
    assert!(good.is_incident());
    for fault in [
        "role",
        "workstream",
        "input",
        "process",
        "queued",
        "live",
        "retry",
        "idle",
    ] {
        let mut record = good.clone();
        match fault {
            "role" => record.setup.role = Role::Reviewer,
            "workstream" => record.setup.workstream = None,
            "input" => record.setup.first.text = "Private input".into(),
            "process" => record.claude_started = true,
            "queued" => record.queued_turn = Some(Turn::more("Private input")),
            "live" => {
                record.state = SessionState::Live {
                    since: w.now(),
                    live: "live_00000000000000000000000001".try_into().unwrap(),
                };
                record.ended_at = None;
            }
            "retry" => {
                record.state = SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: true,
                }
            }
            _ => {
                record.state = SessionState::Idle;
                record.ended_at = None;
            }
        }
        let e = record.check_incident_marker(true).unwrap_err();
        assert!(!e.to_string().contains("Private input"));
        w.memory.seed(record);
        assert!(w.memory.session(id.clone()).await.is_err(), "{fault}");
    }
    assert_eq!(w.launches.load(SeqCst), 0);
}
