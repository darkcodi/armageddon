//! The dedicated Ask conversation over the private socket. A scripted runtime records
//! model turns independently of the ordinary tool launcher's calls.
#[path = "assistant/driver.rs"]
mod driver;
use super::*;
use armageddon_agents::governor::Outcome;
use armageddon_proto::local_api::MAX_LINE;
use armageddon_proto::local_api::agents::assistant::AskReceipt;
use common::api::{Client, SECOND};
use driver::start_panel;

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
    let mut runs = start_panel(&mut h).await;
    let request = ask("first", None, "  What is pending? 🧭\n");
    disconnect_after_dispatch(&h, ASK, request.clone()).await;
    let first = runs.next().await;
    assert!(!first.resumed);
    assert_eq!(first.data["question"], request["turn"]["text"]);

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
    runs.check(1);
    let stopped = app.ok("agents.stop", id.clone()).await;
    assert_eq!(stopped["state"]["state"], "stopped");
    assert_eq!(
        app.err("agents.retry", id.clone()).await["code"],
        "conflict"
    );
    let follow_up = receipt(&mut app, &next).await;
    assert_eq!(follow_up.session, original.session);
    assert!(follow_up.entry.n > original.entry.n);
    let second = runs.next().await;
    assert_eq!(second.session, first.session);
    assert!(second.resumed);
    app.ok("agents.stop", id.clone()).await;
    drop(app);
    h.restart().await;
    runs.check(2);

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
    let (runs, gov) = driver::governed(h).await;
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
    runs.check(0);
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
    let mut runs = start_panel(&mut h).await;
    let input = runs.next().await;
    assert!(!input.resumed);
    assert_eq!(input.data["question"], request["turn"]["text"]);
    let mut app = h.app().await;
    assert_eq!(receipt(&mut app, &request).await, accepted);
    app.ok("agents.stop", json!({"session":accepted.session}))
        .await;
    h.stop().await;
    runs.check(1);
}

#[tokio::test]
async fn queued_panel_with_an_open_run_is_interrupted_and_never_resent() {
    let mut h = Harness::prepare(Options::default());
    let request = ask("ambiguous", None, "What is pending?");
    let accepted = queued_panel(&mut h, &request).await;
    open_while_queued(&h, &accepted.session).await;
    for _ in 0..2 {
        let runs = start_panel(&mut h).await;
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
        runs.check(0);
    }
}

async fn words(sub: &mut Client) -> Value {
    let push = sub
        .push_where("plain Ask words", |p| {
            p["data"]["entry"]["what"]["entry"] == "words"
        })
        .await;
    push["data"]["entry"].clone()
}

#[tokio::test]
async fn one_streamed_entry_republishes_on_commit_and_follow_up_uses_only_its_selection() {
    let mut h = Harness::prepare(Options::default());
    let mut runs = start_panel(&mut h).await;
    let mut app = h.app().await;
    let head = app
        .ok(
            "workstreams.create",
            json!({"key":"ship","title":"Delivery","goal":"Test the package"}),
        )
        .await;
    let selection = json!({"selection":"workstream","id":head["id"]});
    let mut request = ask("selected", None, "Check armb_privateExample");
    request["turn"]["selection"] = selection.clone();
    let original = receipt(&mut app, &request).await;
    let input = runs.next().await;
    assert_eq!(input.data["selection"]["kind"], "workstream");
    assert_eq!(
        input.data["evidence"]["selection"][0]["goal"],
        "Test the package"
    );
    assert!(!input.data.to_string().contains("armb_privateExample"));
    let source = input.data["selection"]["source"].clone();
    assert!(source.is_string());
    assert_eq!(source, input.data["evidence"]["selection"][0]["source"]);
    let mut watch = h.app().await;
    let topic = format!("agent:{}", original.session);
    let snapshot = watch.ok("subscribe", json!({"topic":topic})).await;
    assert_eq!(snapshot["snapshot"]["entries"], json!([original.entry]));
    input.preview("First 🧭").await;
    let first = words(&mut watch).await;
    let n = first["n"].as_u64().unwrap();
    assert_eq!(first["what"]["text"], "First 🧭");
    let details = json!({"session":original.session, "entries":[original.entry.n,n]});
    let q = json!({"detail":"question","n":original.entry.n,"selection":selection});
    assert_eq!(
        app.ok(DETAILS, details.clone()).await["details"],
        json!([q])
    );
    input.preview("More").await;
    let second = words(&mut watch).await;
    assert_eq!(second["n"], n);
    assert_eq!(second["at"], first["at"]);
    assert_eq!(second["what"]["text"], "First 🧭\n\nMore");
    // Final text can equal the last preview. Its replacement signals metadata availability.
    input
        .answer(
            &[json!({"text":"First 🧭"}), json!({"text":"More"})],
            &[source],
        )
        .await;
    assert_eq!(words(&mut watch).await, second);
    let answer = json!({"detail":"answer","n":n,"question_n":original.entry.n,"citations":[
        {"citation":"workstream","id":head["id"]}
    ]});
    let rows = app.ok(DETAILS, details.clone()).await;
    assert_eq!(rows["details"], json!([q, answer]));
    assert_eq!(receipt(&mut app, &request).await, original);
    assert_eq!(
        app.err(ASK, ask("selected", None, "Check armb_privateExample"))
            .await["code"],
        "conflict"
    );
    let next = ask("follow", Some(&original.session), "What else?");
    let follow = receipt(&mut app, &next).await;
    assert_eq!(follow.entry.n, n + 1);
    let next_input = runs.next().await;
    assert!(next_input.resumed);
    assert_eq!(next_input.session, input.session);
    assert_eq!(next_input.data["selection"], json!({"kind":"none"}));
    assert_eq!(next_input.data["evidence"]["selection"], json!([]));
    assert_ne!(next_input.data["turn"], input.data["turn"]);
    // A citation from the preceding turn is never a valid navigation target.
    next_input
        .answer(
            &[json!({"text":"Stale"})],
            &[input.data["selection"]["source"].clone()],
        )
        .await;
    until("rejection of old source", async || {
        matches!(
            stored(&h, &original.session).await.state,
            SessionState::Failed { retry: false, .. }
        )
    })
    .await;
    assert_eq!(app.ok(DETAILS, details).await, rows);
    let page = app
        .ok("agents.get", json!({"session":original.session}))
        .await;
    assert_eq!(
        page["entries"],
        json!([follow.entry, second, original.entry])
    );
    drop((watch, app));
    h.stop().await;
    runs.check(2);
}

#[tokio::test]
async fn recovery_preserves_partial_words_and_rejects_late_previews_even_on_a_new_run() {
    use armageddon_agents::host::{AssistantPreview, StoreError};
    use armageddon_agents::mcp::RunRef;

    let mut h = Harness::prepare(Options::default());
    let request = ask("cut", None, "What is pending?");
    let q = queued_panel(&mut h, &request).await;
    open_while_queued(&h, &q.session).await;
    let preview = |question_n, run: &str, words_n| AssistantPreview {
        session: q.session.clone(),
        question_n,
        run: RunRef(run.into()),
        words_n,
        at: jiff::Timestamp::now().into(),
        text: "Unfinished".into(),
    };
    let store = CoreStore::new(h.daemon().store().clone());
    let mut working = stored(&h, &q.session).await;
    working.state = SessionState::Working { doing: None };
    working.running_since = Some(jiff::Timestamp::now().into());
    working.queued_turn = None;
    working.claude_started = true;
    store
        .save(working, jiff::Timestamp::now().into())
        .await
        .unwrap();
    for stale in [
        preview(q.entry.n + 1, OPEN_RUN, None),
        preview(q.entry.n, "wrong", None),
    ] {
        assert!(matches!(
            store.preview_assistant(stale).await,
            Err(StoreError::Conflict(_))
        ));
    }
    let n = store
        .preview_assistant(preview(q.entry.n, OPEN_RUN, None))
        .await
        .unwrap();
    let p = store.pending_assistant().await.unwrap().unwrap();
    assert!(!p.unstarted);
    assert_eq!(p.words_n, Some(n));
    assert_eq!(p.run.unwrap().0, OPEN_RUN);
    for stale in [None, Some(n + 1)] {
        assert!(matches!(
            store
                .preview_assistant(preview(q.entry.n, OPEN_RUN, stale))
                .await,
            Err(StoreError::Conflict(_))
        ));
    }
    drop(store);
    let id = json!({"session":q.session});
    let original = h.app().await.ok("agents.get", id.clone()).await;
    let mut runs = start_panel(&mut h).await;
    let mut app = h.app().await;
    let page = app.ok("agents.get", id.clone()).await;
    assert_eq!(
        page["head"]["state"],
        json!({"state":"failed","why":{"failure":"interrupted"}})
    );
    assert_eq!(page["entries"], original["entries"]);
    assert_eq!(
        page["entries"][0]["what"],
        json!({"entry":"words","text":"Unfinished"})
    );
    let details = json!({"session":q.session,"entries":[n]});
    assert_eq!(app.ok(DETAILS, details.clone()).await, id);
    assert_eq!(receipt(&mut app, &request).await, q);
    runs.check(0);
    let next = receipt(&mut app, &ask("new", Some(&q.session), "Now?")).await;
    let input = runs.next().await;
    assert!(input.resumed);
    let store = CoreStore::new(h.daemon().store().clone());
    let current = store.pending_assistant().await.unwrap().unwrap();
    let run = current.run.unwrap();
    for stale in [
        preview(q.entry.n, OPEN_RUN, Some(n)),
        preview(next.entry.n, OPEN_RUN, None),
        preview(q.entry.n, &run.0, None),
        preview(next.entry.n, &run.0, Some(n)),
    ] {
        assert!(matches!(
            store.preview_assistant(stale).await,
            Err(StoreError::Conflict(_))
        ));
    }
    drop(store);
    input.preview("New partial").await;
    until("new preview", async || {
        app.ok("agents.get", id.clone()).await["entries"][0]["n"] == next.entry.n + 1
    })
    .await;
    app.ok("agents.stop", id.clone()).await;
    let stopped = app.ok("agents.get", id.clone()).await;
    assert_eq!(stopped["entries"][2], original["entries"][0]);
    assert_eq!(stopped["entries"][0]["what"]["text"], "New partial");
    assert_eq!(
        app.ok(
            DETAILS,
            json!({"session":q.session,"entries":[n,next.entry.n+1]})
        )
        .await,
        id
    );
    h.stop().await;
    runs.check(1);
}

#[tokio::test]
async fn walkthroughs_use_the_selected_revision_without_drafts_tools_or_invented_citations() {
    let mut h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let bridge = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &bridge.url))
        .await;
    let mut hello = common::hello(&bridge.url);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind":"change.comment","label":"Comment","payload_schema":null,"preconditions":[]}),
    );
    assert_eq!(h.push("b1", "/v1/hello", &hello).await.0, 200);
    let mut cards = vec![];
    for (kind, payload) in [
        ("test.echo", json!({"text":"A note"})),
        (
            "change.comment",
            json!({"change":"gitlab:mr:api!1","text":"A review"}),
        ),
    ] {
        let card = app
            .ok(
                "dev.propose",
                json!({
                    "key":kind,"workstream":{"target":"none"},"bridge":"b1","kind":kind,
                    "payload":payload,"packet":{"why_now":"Please review","provenance":{"by":"dev"},
                    "prepared_at":jiff::Timestamp::now().to_string()}
                }),
            )
            .await;
        let proposal = card["proposal"].clone();
        let mut draft = payload;
        draft["text"] = json!("private draft");
        app.ok(
            "proposals.save_draft",
            json!({"id":proposal,"base_revision":1,"payload":draft}),
        )
        .await;
        cards.push(proposal);
    }
    drop(app);
    let mut runs = start_panel(&mut h).await;
    let mut app = h.app().await;
    let mut previous = None;
    for (index, proposal) in cards.into_iter().enumerate() {
        let kinds: &[&str] = if index == 0 {
            &["summary", "reason"]
        } else {
            &[
                "mr_changes",
                "before_and_after",
                "problem",
                "discovery",
                "why_post",
            ]
        };
        let mut request = ask(&format!("walk-{index}"), previous.as_ref(), "");
        request["turn"] = json!({"turn":"walkthrough","proposal":proposal,"revision":2});
        assert_eq!(app.err(ASK, request.clone()).await["code"], "conflict");
        request["turn"]["revision"] = json!(1);
        let r: AskReceipt = serde_json::from_value(app.ok(ASK, request.clone()).await).unwrap();
        assert_eq!(
            json!(r.entry.what),
            json!({"entry":"you","text":"Walk me through"})
        );
        let input = runs.next().await;
        assert!(!input.data.to_string().contains("private draft"));
        assert_eq!(input.data["selection"]["kind"], "proposal");
        assert_eq!(input.data["evidence"]["selection"][0]["revision"], 1);
        let lines = kinds
            .iter()
            .map(|step| json!({"step":step,"text":"🦀界"}))
            .collect::<Vec<_>>();
        input.answer(&lines, &[]).await;
        until("walkthrough completion", async || {
            stored(&h, &r.session).await.state == SessionState::Idle
        })
        .await;
        let n = r.entry.n;
        let details = app
            .ok(DETAILS, json!({"session":r.session,"entries":[n,n+1]}))
            .await;
        assert_eq!(
            details["details"][0],
            json!({"detail":"walkthrough","n":n,"proposal":proposal,"revision":1})
        );
        let steps = kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| json!({"kind":kind,"start":i*4,"end":i*4+2}))
            .collect::<Vec<_>>();
        assert_eq!(
            details["details"][1],
            json!({"detail":"answer","n":n+1,"question_n":n,"steps":steps})
        );
        assert_eq!(app.ok(ASK, request).await, json!(r));
        previous = Some(r.session);
    }
    h.stop().await;
    runs.check(2);
    assert!(bridge.requests().is_empty() && bridge.action_calls().is_empty());
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    for table in ["requests", "actions", "action_calls", "agent_asks"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    let count: i64 = db
        .query_row("SELECT count(*) FROM proposals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn simultaneous_first_submissions_share_a_receipt_and_no_generic_tool_or_terminal() {
    use armageddon_agents::AgentEvent;
    let mut h = Harness::prepare(Options::default());
    let mut runs = start_panel(&mut h).await;
    let mut a = h.app().await;
    let mut b = h.app().await;
    let request = ask("race", None, "Any news?");
    let (first, second) = tokio::join!(receipt(&mut a, &request), receipt(&mut b, &request));
    assert_eq!(first, second);
    let input = runs.next().await;
    let id = json!({"session":first.session});
    let mut offer = json!({"session":first.session,"live":"live_01JFQ0000000000000000LIVE1"});
    assert_eq!(
        a.err("agents.hand_back", offer.clone()).await["code"],
        "conflict"
    );
    offer["pid"] = json!(std::process::id());
    assert_eq!(
        a.err("agents.live_started", offer).await["code"],
        "conflict"
    );
    input
        .emit(AgentEvent::ToolCall {
            id: "unexpected".into(),
            name: "workstream_note".into(),
            input: json!({"text":"must not appear"}),
        })
        .await;
    until("failed closed on tool event", async || {
        matches!(
            stored(&h, &first.session).await.state,
            SessionState::Failed { retry: false, .. }
        )
    })
    .await;
    let page = a.ok("agents.get", id.clone()).await;
    assert_eq!(page["entries"], json!([first.entry]));
    assert!(!page.to_string().contains("must not appear"));
    assert_eq!(a.err("agents.retry", id.clone()).await["code"], "conflict");
    drop((a, b));
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    runs.check(1);
    let mut cli = h.client("armctl").await;
    assert_eq!(cli.ok(LOOKUP, json!({})).await, id);
    let metadata = cli
        .ok(
            DETAILS,
            json!({"session":first.session,"entries":[first.entry.n]}),
        )
        .await;
    assert_eq!(metadata["details"][0]["detail"], "question");
    assert_eq!(cli.err(ASK, request).await["code"], "forbidden");
    h.stop().await;
}

#[tokio::test]
async fn undo_and_defer_survive_disconnect_without_an_assistant_turn_or_action() {
    let mut h = Harness::prepare(Options::default());
    let runs = start_panel(&mut h).await;
    let bridge = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &bridge.url))
        .await;
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&bridge.url))
            .await
            .0,
        200
    );
    push(&h, &[common::assigned(1), common::assigned(2)]).await;
    let mut inbox = common::topics::Sub::new(&h, "inbox").await;
    assert_eq!(inbox.model.items.len(), 2);
    let review = app
        .ok("proposals.preview_defer_suggestions", json!({}))
        .await;
    let apply = json!({"key":"lost","revision":review["revision"],"until":review["until"]});
    let lookup = "proposals.suggestion_deferral";
    disconnect_after_dispatch(&h, "proposals.defer_suggestions", apply).await;
    let mut active = Value::Null;
    until("lost defer receipt", async || {
        active = app.ok(lookup, json!({"key":"lost"})).await["receipt"].clone();
        active["status"] == "active"
    })
    .await;
    assert_eq!(active["items"], review["items"]);
    inbox.check(&h, "disconnected defer").await;
    assert!(inbox.model.items.is_empty());
    let id = json!({"id":active["id"]});
    disconnect_after_dispatch(&h, "proposals.undo_defer", id.clone()).await;
    until("lost Undo receipt", async || {
        app.ok(lookup, id.clone()).await["receipt"]["status"] == "undone"
    })
    .await;
    inbox.check(&h, "disconnected Undo").await;
    assert_eq!(inbox.model.items.len(), 2);
    assert_eq!(app.ok(LOOKUP, json!({})).await, json!({}));
    assert_eq!(
        app.ok("agents.list", json!({})).await,
        json!({"sessions":[]})
    );
    h.stop().await;
    runs.check(0);
    assert!(bridge.requests().is_empty() && bridge.action_calls().is_empty());
}
