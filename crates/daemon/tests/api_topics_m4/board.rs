//! A board card's line and agent are pushed whenever they change: each writer of a source marks
//! the workstreams, the list is read again, and the head that differs goes. Each test waits for
//! the push that carries the new line or agent, never only for a push.

use super::*;
use armageddon_agents::Role;
use armageddon_agents::host::{
    Ends, HostStore, NewAsk, SessionRecord, SessionSetup, Turn, TurnKind,
};
use armageddon_agents::mcp::Proposes;
use armageddon_core::store::Store;
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::asks::{AskBrief, AskWhat};
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::topics::WorkstreamsChange;
use armageddon_proto::local_api::workstreams::{
    AgentNow, AgentState, AskOf, CreateWorkstream, Line, WorkstreamHead,
};
use armageddond::agents::CoreStore;
use armageddond::api::live::{self, Live};
use armageddond::changes::Changes;
use armageddond::store::{StoreHandle, StoreThread};

/// The next `changed` push of the workstream titled `title` (or of any, when `None`) for which
/// `done` holds; fails after ten seconds.
async fn until_head(sub: &mut Sub, title: &str, done: impl Fn(&Value) -> bool) -> Value {
    let wait = async {
        loop {
            let push = sub.next().await;
            let head = &push["data"]["workstream"];
            if push["data"]["change"] == "changed" && head["title"] == title && done(head) {
                return head.clone();
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .unwrap_or_else(|_| panic!("no push of {title}'s head as wanted: {:?}", sub.model))
}

fn line(head: &Value) -> Option<&str> {
    head["line"]["line"].as_str()
}

/// Dana's ask, the cause of PAY-42's reply.
fn dana_asked(at: jiff::Timestamp) -> Value {
    json!({"cause": "asked", "at": at.to_string(),
        "by": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"}})
}

/// A decision with a cause, rejected; a watch set, then fired by its event: each push carries
/// the line as it is now.
#[tokio::test(flavor = "multi_thread")]
async fn a_decision_and_a_watch_are_pushed_as_they_come_and_go() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "workstreams").await;
    let mut card = params("k1", false, Some("PAY-42"), jiff::Timestamp::now());
    card["cause"] = dana_asked(jiff::Timestamp::now());
    let p1 = propose_with(&mut app, card.clone()).await;
    let head = until_head(&mut sub, "PAY-42", |h| line(h) == Some("decision")).await;
    assert_eq!(head["line"]["cause"], card["cause"]);
    let ws = head["id"].as_str().unwrap().to_owned();

    app.ok("proposals.reject", json!({"id": p1})).await;
    until_head(&mut sub, "PAY-42", |h| h.get("line").is_none()).await;

    app.ok(
        "workstreams.watch",
        json!({"id": ws, "watch": {"subject": "slack:msg:D1:1.0", "kinds": []}}),
    )
    .await;
    let head = until_head(&mut sub, "PAY-42", |h| line(h) == Some("waiting_on")).await;
    assert_eq!(head["line"]["watch"]["subject"], "slack:msg:D1:1.0");

    // The watched message comes, newer than the watch.
    let mut message = common::event(1);
    message["occurred_at"] = json!(jiff::Timestamp::now().to_string());
    let (status, body) = h
        .push("b1", "/v1/events", &json!({"events": [message]}))
        .await;
    assert_eq!(status, 200, "{body}");
    until_head(&mut sub, "PAY-42", |h| h.get("line").is_none()).await;
    sub.check(&h, "the watch fired").await;
}

/// A watch that expires by time ends its line, from the executor's own wake.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_that_expires_is_pushed_gone() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, _fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut sub = Sub::new(&h, "workstreams").await;
    propose_with(&mut app, params("k1", false, Some("OPS-7"), clock.now())).await;
    let head = until_head(&mut sub, "OPS-7", |_| true).await;
    app.ok(
        "workstreams.watch",
        json!({"id": head["id"], "watch": {"subject": "slack:msg:D1:9.0", "kinds": []}}),
    )
    .await;
    until_head(&mut sub, "OPS-7", |h| line(h) == Some("waiting_on")).await;
    clock.advance(Duration::from_secs(15 * 24 * 3600));
    until_head(&mut sub, "OPS-7", |h| h.get("line").is_none()).await;
}

/// "Start a workstream for PAY-57?" accepted: the new card arrives with how it started.
#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_suggestion_arrives_with_how_it_started() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let mut inbox = Sub::new(&h, "inbox").await;
    let mut sub = Sub::new(&h, "workstreams").await;
    let mut assigned = common::event(1);
    assigned["kind"] = json!("ticket.assigned");
    assigned["subject"] = json!("jira:ticket:PAY-57");
    assigned["subject_title"] = json!("PAY-57 Refund webhook retries");
    assigned["actor"] = json!({"id": "557058:dana", "name": "dana", "display_name": "Dana Kim"});
    let (status, body) = h
        .push("b1", "/v1/events", &json!({"events": [assigned]}))
        .await;
    assert_eq!(status, 200, "{body}");
    let push = inbox.next().await;
    let id = push["data"]["row"]["id"].as_str().unwrap().to_owned();
    let cause = push["data"]["row"]["cause"].clone();
    assert_eq!(cause["cause"], "assigned", "{push}");
    app.ok("suggestions.accept", json!({"id": id})).await;
    let head = until_head(&mut sub, "PAY-57 Refund webhook retries", |h| {
        line(h) == Some("started")
    })
    .await;
    assert_eq!(head["line"]["cause"], cause);
}

// The agents' writers, through the daemon's own store adapter -------------------------------

fn at(hm: &str) -> Timestamp {
    format!("2026-12-15T{hm}:00Z").parse().unwrap()
}

/// What the topics task pushes on `workstreams` now: nothing unless something marked them.
async fn pushed(
    handle: &StoreHandle,
    changes: &Arc<Changes>,
    live: &mut Live,
) -> Vec<WorkstreamHead> {
    if !changes.take().workstreams {
        return vec![];
    }
    let c = changes.clone();
    let read = handle
        .call(move |s| {
            Ok(live::read(
                s,
                &c,
                "2026-12-15T12:00:00Z".parse().unwrap(),
                &[],
                false,
                true,
                false,
            ))
        })
        .await
        .unwrap();
    live.take(read)
        .workstreams
        .into_iter()
        .map(|change| match change {
            WorkstreamsChange::Changed { workstream } => workstream,
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A drafter of Dana's thread in `ws`, queued at 11:00.
fn drafter(id: armageddon_agents::host::HostSessionId, ws: &str) -> SessionRecord {
    let first = Turn::of("draft a reply", TurnKind::First);
    SessionRecord {
        id,
        claude: armageddon_agents::SessionId::random(),
        setup: SessionSetup {
            role: Role::Drafter,
            cwd: "/data/runs/a".into(),
            model: None,
            prompt: Some("draft a reply".into()),
            budget_usd: Some(0.5),
            workstream: Some(ws.parse().unwrap()),
            first: first.clone(),
            ends: Ends::Done,
            proposes: Proposes::Reply {
                bridge: "slack".try_into().unwrap(),
                r#in: "slack:msg:C1:1".try_into().unwrap(),
            },
            thread: Some(armageddon_agents::host::ThreadKey {
                bridge: "slack".try_into().unwrap(),
                subject: "slack:msg:C1:1".try_into().unwrap(),
            }),
            nonce: None,
        },
        model: "haiku".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at("11:00"),
        },
        started_at: at("11:00"),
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
        given_through: None,
        pressed_through: None,
        pending_guides: Vec::new(),
    }
}

/// A session saved as it moves (queued, working, needing you for an ask, working again, idle)
/// pushes its card's agent each time, and its ask the card's line while it waits.
#[tokio::test]
async fn a_sessions_states_and_its_ask_are_pushed_on_its_card() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let changes = Arc::new(Changes::new());
    let store = CoreStore::with_changes(handle.clone(), changes.clone());
    let mut live = Live::default();
    let ws = handle
        .call(|s| {
            let params = CreateWorkstream {
                key: "board".try_into().unwrap(),
                title: "PAY-42 Refund rounding".into(),
                goal: None,
                priority: Default::default(),
                links: vec![],
            };
            Ok(
                s.create_workstream(&params, "2026-12-15T10:00:00Z".parse().unwrap())
                    .unwrap()
                    .0
                    .id,
            )
        })
        .await
        .unwrap();
    // The first read holds the list; nothing is pushed for it.
    changes.workstreams();
    assert!(pushed(&handle, &changes, &mut live).await.is_empty());

    let agent = |heads: &[WorkstreamHead]| {
        assert_eq!(heads.len(), 1, "{heads:?}");
        (
            heads[0].line.clone(),
            heads[0].agent.as_ref().map(|a| a.state),
        )
    };
    let mut r = drafter(store.new_id().unwrap(), ws.as_str());
    store.save(r.clone(), at("11:00")).await.unwrap();
    assert_eq!(
        agent(&pushed(&handle, &changes, &mut live).await),
        (None, Some(AgentState::Queued))
    );

    r.state = SessionState::Working { doing: None };
    r.running_since = Some(at("11:01"));
    r.queued_turn = None;
    store.save(r.clone(), at("11:01")).await.unwrap();
    assert_eq!(
        agent(&pushed(&handle, &changes, &mut live).await),
        (None, Some(AgentState::Working))
    );

    store
        .start_run(
            r.id.clone(),
            armageddon_agents::mcp::RunRef("run-1".into()),
            at("11:01"),
        )
        .await
        .unwrap();
    let what: AskWhat = serde_json::from_value(json!({"ask": "question",
        "question": "Thursday or Friday?", "choices": [{"title": "Thursday"}, {"title": "Friday"}]}))
    .unwrap();
    let ask = NewAsk {
        id: store.new_ask_id().unwrap(),
        session: r.id.clone(),
        key: "toolu_1".into(),
        what: what.clone(),
        rule: None,
        asked_at: at("11:02"),
        by_rule: false,
    };
    r.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: ask.id.clone(),
            what,
        }),
    };
    store.ask(ask.clone(), Some(r.clone())).await.unwrap();
    let heads = pushed(&handle, &changes, &mut live).await;
    assert_eq!(
        agent(&heads),
        (
            Some(Line::Asks {
                role: armageddon_proto::local_api::proposals::AgentRole::Drafter,
                of: AskOf::Question
            }),
            Some(AgentState::NeedsYou)
        )
    );
    assert_eq!(heads[0].needs_you, 1);

    r.state = SessionState::Working { doing: None };
    store
        .answer_ask(
            ask.id.clone(),
            serde_json::from_value(json!({"answer": "choice", "index": 0})).unwrap(),
            at("11:03"),
            r.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        agent(&pushed(&handle, &changes, &mut live).await),
        (None, Some(AgentState::Working))
    );

    r.state = SessionState::Idle;
    r.running_since = None;
    store.save(r.clone(), at("11:04")).await.unwrap();
    let heads = pushed(&handle, &changes, &mut live).await;
    assert_eq!(
        heads[0].agent,
        Some(AgentNow {
            role: armageddon_proto::local_api::proposals::AgentRole::Drafter,
            state: AgentState::Idle
        })
    );
    drop((store, handle));
    thread.join();
}
