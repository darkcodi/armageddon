//! The dedicated Ask conversation over the private socket. A scripted runtime records
//! model turns independently of the ordinary tool launcher's calls.
use super::*;
use armageddon_agents::governor::Outcome;
use armageddon_proto::local_api::MAX_LINE;
use armageddon_proto::local_api::agents::assistant::AskReceipt;
use common::api::{Client, SECOND};

const ASK: &str = "agents.ask";
const LOOKUP: &str = "agents.assistant";
const DETAILS: &str = "agents.ask_details";

fn ask(key: &str, session: Option<&HostSessionId>, text: &str) -> Value {
    let mut p = json!({"key":key, "turn":{
        "turn":"question", "text":text, "selection":{"selection":"none"}
    }});
    if let Some(id) = session {
        p["expected_session"] = json!(id);
    }
    p
}

async fn receipt(app: &mut Client, request: &Value) -> AskReceipt {
    let r: AskReceipt = serde_json::from_value(app.ok(ASK, request.clone()).await).unwrap();
    assert_eq!(
        json!(r.entry.what),
        json!({"entry":"you","text":request["turn"]["text"]})
    );
    r
}

#[tokio::test]
async fn lookup_is_passive_and_ask_requires_decide_even_without_a_host() {
    let mut h = Harness::start(Options::default()).await;
    let request = ask("first", None, "What is pending?");
    let mut app = h.app().await;
    assert_eq!(app.ok(LOOKUP, json!({})).await, json!({}));
    assert_eq!(app.err(ASK, request.clone()).await["code"], "unavailable");
    assert_eq!(app.ok(LOOKUP, json!({})).await, json!({}));
    drop(app);
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    assert_eq!(cli.ok(LOOKUP, json!({})).await, json!({}));
    for params in [json!({}), request] {
        let e = cli.err(ASK, params).await;
        assert_eq!(e["code"], "forbidden");
        assert_eq!(e["capability"], "decide");
    }
    assert_eq!(
        cli.ok("agents.list", json!({})).await,
        json!({"sessions":[]})
    );
    h.stop().await;
}

#[tokio::test]
async fn lost_receipt_replays_the_exact_entry_and_stop_allows_only_an_explicit_follow_up() {
    let mut h = Harness::prepare(Options::default());
    let gate = Gate::new();
    let first = Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone()), Step::Hang]],
    };
    let (launcher, record) = start_injected(&mut h, vec![first, working()]).await;
    let request = ask("first", None, "  What is pending? 🧭\n");
    disconnect_after_dispatch(&h, ASK, request.clone()).await;
    until("the accepted question", async || !turns(&record).is_empty()).await;

    let mut app = h.app().await;
    let id = app.ok(LOOKUP, json!({})).await;
    let page = app.ok("agents.get", id.clone()).await;
    let original = receipt(&mut app, &request).await;
    assert_eq!(id, json!({"session":original.session}));
    assert_eq!(page["entries"], json!([original.entry]));
    let next = ask("second", Some(&original.session), "And next?");
    for conflict in [
        ask("first", None, "Changed"),
        ask("first", Some(&original.session), "  What is pending? 🧭\n"),
        ask("second", None, "And next?"),
        next.clone(),
    ] {
        assert_eq!(app.err(ASK, conflict).await["code"], "conflict");
    }
    let message = json!({"session":original.session,"text":"And next?"});
    assert_eq!(app.err("agents.message", message).await["code"], "conflict");
    assert_eq!(
        app.err("agents.open_live", id.clone()).await["code"],
        "conflict"
    );
    assert_eq!(turns(&record).len(), 1);
    gate.open();
    let stopped = app.ok("agents.stop", id.clone()).await;
    assert_eq!(stopped["state"]["state"], "stopped");
    assert_eq!(
        app.err("agents.retry", id.clone()).await["code"],
        "conflict"
    );
    let follow_up = receipt(&mut app, &next).await;
    assert_eq!(follow_up.session, original.session);
    assert!(follow_up.entry.n > original.entry.n);
    until("explicit follow-up", async || turns(&record).len() >= 2).await;
    app.ok("agents.stop", id.clone()).await;
    drop(app);
    h.restart().await;
    assert_eq!(turns(&record).len(), 2);
    assert!(launcher.launched().is_empty());

    // Offline replay must precede both the expected-session check and host lookup.
    let mut app = h.app().await;
    assert_eq!(app.ok(LOOKUP, json!({})).await, id);
    assert_eq!(receipt(&mut app, &request).await, original);
    assert_eq!(receipt(&mut app, &next).await, follow_up);
    let details =
        json!({"session":original.session,"entries":[original.entry.n,follow_up.entry.n]});
    let rows = app.ok(DETAILS, details).await;
    let rows = rows["details"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for entry in [original.entry, follow_up.entry] {
        assert!(
            rows.contains(
                &json!({"detail":"question","n":entry.n,"selection":{"selection":"none"}})
            )
        );
    }
    h.stop().await;
}

const OPEN_RUN: &str = "private-queued-run";

/// Reproduce the gap between start_run committing and working being saved.
/// Only a store is running, so the record cannot change during this setup.
async fn open_while_queued(h: &Harness, id: &HostSessionId) {
    let store = CoreStore::new(h.daemon().store().clone());
    store
        .start_run(
            id.clone(),
            armageddon_agents::mcp::RunRef(OPEN_RUN.into()),
            jiff::Timestamp::now().into(),
        )
        .await
        .unwrap();
    let record = stored(h, id).await;
    assert!(matches!(record.state, SessionState::Queued { .. }));
    assert!(record.queued_turn.is_some());
    assert!(run_open(h, id).await);
}

async fn run_open(h: &Harness, id: &HostSessionId) -> bool {
    let run = h
        .daemon()
        .store()
        .call(|s| s.run_of(OPEN_RUN))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&run.session, id);
    run.open
}

#[tokio::test]
async fn ordinary_assistant_keeps_its_existing_queued_restart_rule() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, Role::Assistant).await;
    let store = CoreStore::new(h.daemon().store().clone());
    let id = store.open_sessions().await.unwrap().remove(0).id;
    drop(store);
    open_while_queued(&h, &id).await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    assert_eq!(turns(&record), ["start"]);
    assert_eq!(launcher.launched()[0].0.session, id);
    assert!(!run_open(&h, &id).await);
    drop(launcher);
    h.stop().await;
}

/// Hold admission until shutdown so the store contains a genuine queued panel turn.
/// Reopen without a host for inspection before testing either recovery path.
async fn queued_panel(h: &mut Harness, request: &Value) -> AskReceipt {
    let (launcher, record, gov) = start_with_governor(h, vec![], MAX_LINE).await;
    let role = Role::Assistant;
    assert_eq!(gov.status().roles[&role].at_once, 1);
    let permit = gov.permit(role, None).await.unwrap();
    let mut app = h.app().await;
    let accepted = receipt(&mut app, request).await;
    drop(app);
    until("waiting for the assistant slot", async || {
        gov.status().roles[&role].queued == 1
    })
    .await;
    let release = async {
        until("admission cancelled", async || {
            gov.status().roles[&role].queued == 0
        })
        .await;
        permit.finish(Outcome::NothingRan).await.unwrap();
        drop(gov);
    };
    tokio::time::timeout(20 * SECOND, async { tokio::join!(h.stop(), release) })
        .await
        .unwrap();
    assert!(record.actions().is_empty());
    assert!(launcher.launched().is_empty());
    h.restart().await;
    assert!(matches!(
        stored(h, &accepted.session).await.state,
        SessionState::Queued { .. }
    ));
    accepted
}

#[tokio::test]
async fn queued_panel_without_a_run_starts_once_on_recovery() {
    let mut h = Harness::prepare(Options::default());
    let request = ask("queued", None, "What is pending?");
    let accepted = queued_panel(&mut h, &request).await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    let mut app = h.app().await;
    assert_eq!(receipt(&mut app, &request).await, accepted);
    app.ok("agents.stop", json!({"session":accepted.session}))
        .await;
    h.stop().await;
    assert_eq!(turns(&record).len(), 1);
    assert!(launcher.launched().is_empty());
}

#[tokio::test]
async fn queued_panel_with_an_open_run_is_interrupted_and_never_resent() {
    let mut h = Harness::prepare(Options::default());
    let request = ask("ambiguous", None, "What is pending?");
    let accepted = queued_panel(&mut h, &request).await;
    open_while_queued(&h, &accepted.session).await;
    for _ in 0..2 {
        let (launcher, record) = start_injected(&mut h, vec![working()]).await;
        let mut app = h.app().await;
        let page = app
            .ok("agents.get", json!({"session":accepted.session}))
            .await;
        assert_eq!(
            page["head"]["state"],
            json!({"state":"failed","why":{"failure":"interrupted"}})
        );
        assert_eq!(page["entries"], json!([accepted.entry]));
        assert!(!run_open(&h, &accepted.session).await);
        assert_eq!(receipt(&mut app, &request).await, accepted);
        drop(app);
        h.stop().await;
        assert!(record.actions().is_empty());
        assert!(launcher.launched().is_empty());
    }
}
