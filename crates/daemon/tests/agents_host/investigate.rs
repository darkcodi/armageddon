//! A card selected on the private socket, through the host to the fake model.
use super::*;
use armageddon_agents::{AgentEvent, PermissionAnswer};
use armageddon_core::token::REDACTED;
use common::api::Client;

const METHOD: &str = "agents.investigate";

fn event(n: u32) -> Value {
    json!({"on":{"on":"event","bridge":"b1","id":common::event(n)["id"]}})
}

async fn register(h: &Harness, app: &mut Client, id: &str, fake: &Fake) {
    app.ok("bridges.register", url(id, id, &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"object"}]);
    assert_eq!(h.push(id, "/v1/hello", &hello).await.0, 200);
}

async fn fixture() -> (Harness, Fake) {
    let h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let fake = Fake::start().await;
    register(&h, &mut h.app().await, "b1", &fake).await;
    push(&h, &[common::event(1)]).await;
    (h, fake)
}

async fn card(app: &mut Client, events: &[Value]) -> Value {
    let created = app
        .ok(
            "dev.propose",
            json!({
                "key":"first","workstream":{"target":"new","title":"Release","links":[OBJECT]},
                "bridge":"b1","kind":"test.echo","payload":{"text":"unpublished payload"},
                "packet":{"why_now":"private explanation","provenance":{"by":"dev"},
                    "sources":[{"bridge":"b2","ref":"slack:msg:D1:999.0","label":"unverified"}],
                    "prepared_at":jiff::Timestamp::now().to_string()},
                "context":{"events":events}
            }),
        )
        .await;
    let id = &created["proposal"];
    app.ok(
        "proposals.save_draft",
        json!({"id":id,"base_revision":1,"payload":{"text":"unsaved wording"}}),
    )
    .await;
    json!({"on":{"on":"proposal","id":id}})
}

#[tokio::test]
async fn investigate_both_cards_only_uses_current_bounded_evidence_and_the_selected_workstream() {
    let (mut h, fake) = fixture().await;
    let mut app = h.app().await;
    let other = Fake::start().await;
    register(&h, &mut app, "b2", &other).await;
    push(&h, &(2..=5).map(common::event).collect::<Vec<_>>()).await;
    let mut old = common::event(6);
    old["text"] = json!("previous registration");
    assert_eq!(
        h.push("b2", "/v1/events", &json!({"events":[old]})).await.1["accepted"],
        1
    );
    let ids: Vec<_> = [2, 3, 4, 1, 5, 6]
        .into_iter()
        .map(|n| common::event(n)["id"].clone())
        .collect();
    let proposal = card(&mut app, &ids).await;
    let original = app
        .ok("proposals.get", json!({"id":proposal["on"]["id"]}))
        .await;
    let ws = &original["brief"]["workstream"]["id"];
    assert!(ws.is_string());
    assert_eq!(
        original["action"]["context"]["events"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let mut edit = common::event(1);
    let token = h.token("b1");
    edit["text"] = json!(format!(
        "current body {} {} tail-marker",
        token.expose(),
        "x".repeat(4100)
    ));
    edit["raw"] = json!({"note":"private raw"});
    let mut deleted = common::event(5);
    deleted["deleted"] = json!(true);
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events":[edit,deleted]}))
            .await
            .1["updated"],
        2
    );
    app.ok("bridges.remove", json!({"id":"b2"})).await;
    register(&h, &mut app, "b2", &other).await;
    old["text"] = json!("replacement registration");
    assert_eq!(
        h.push("b2", "/v1/events", &json!({"events":[old]})).await.1["updated"],
        1
    );
    drop(app);

    let (launcher, record) = start_injected(&mut h, vec![working(), working()]).await;
    let mut app = h.app().await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    let role = settings["roles"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["role"] == "investigator")
        .unwrap();
    role["model"] = json!("investigation-model");
    role["per_run_micros"] = json!(250000);
    role["at_once"] = json!(1);
    app.ok("agents.settings_put", json!({"settings":settings}))
        .await;
    let mut selected = event(1);
    selected["on"]["text"] = json!("client invention");
    let first = app.ok(METHOD, selected).await;
    until("event investigation", async || !turns(&record).is_empty()).await;
    let second = app.ok(METHOD, proposal.clone()).await;
    assert_ne!(first["id"], second["id"]);
    assert_eq!(first["workstream"]["id"], *ws);
    assert_eq!(second["workstream"]["id"], *ws);
    assert_eq!(second["state"]["state"], "queued");
    assert_eq!(turns(&record).len(), 1);
    app.ok("agents.stop", json!({"session":first["id"]})).await;
    until(
        "proposal after the governor releases the slot",
        async || turns(&record).len() >= 2,
    )
    .await;
    let prompts = turns(&record);
    let runs = launcher.launched();
    assert_eq!(runs.len(), 2);
    let mut nonces = vec![];
    for (i, head) in [&first, &second].into_iter().enumerate() {
        let run = &runs[i].0;
        assert_eq!(json!(run.session), head["id"]);
        assert_eq!(run.role, Role::Investigator);
        assert_eq!(json!(run.workstream), *ws);
        assert_eq!(run.cwd, h.data.join("agents").canonicalize().unwrap());
        let nonce = stored(&h, &run.session)
            .await
            .setup
            .nonce
            .unwrap()
            .to_string();
        let prompt = &prompts[i];
        assert!(prompt.contains(&nonce));
        nonces.push(nonce);
        assert!(prompt.contains("current body") && prompt.contains(REDACTED));
        assert!(prompt.len() <= armageddon_proto::limits::MAX_TEXT_BYTES);
        for forbidden in [
            token.expose(),
            "private raw",
            "unpublished payload",
            "unsaved wording",
            "previous registration",
            "replacement registration",
            "private explanation",
            "tail-marker",
            "client invention",
            "slack:msg:D1:999.0",
            "message 1",
            "message 2",
            "message 5",
        ] {
            assert!(!prompt.contains(forbidden));
        }
    }
    assert_ne!(nonces[0], nonces[1]);
    assert!(prompts[1].find("message 3").unwrap() < prompts[1].find("message 4").unwrap());
    assert!(prompts[1].find("message 4").unwrap() < prompts[1].find("current body").unwrap());
    let specs: Vec<_> = record
        .actions()
        .into_iter()
        .filter_map(|a| match a {
            HostAction::Started { spec, .. } => Some(spec),
            _ => None,
        })
        .collect();
    assert_eq!(specs.len(), 2);
    for spec in specs {
        assert_eq!(spec.model.as_deref(), Some("investigation-model"));
        assert_eq!(spec.budget.unwrap().as_usd(), 0.25);
    }
    // The Investigator can propose. A repeated call files a single pending
    // card in the host's workstream and cannot send the action.
    let run = &runs[1].0;
    let sources = json!([{"bridge":"b1","id":OBJECT}]);
    run.tools
        .events_get(
            &run.run,
            serde_json::from_value(json!({"events":sources})).unwrap(),
        )
        .await
        .unwrap();
    let args = json!({"bridge":"b1","kind":"test.echo","payload":{"text":"suggested"},
        "why_now":"Checked the release.","sources":sources});
    for _ in 0..2 {
        let key = CallKey::of(&run.run, McpTool::ProposeAction, &args).unwrap();
        let result = run
            .tools
            .propose_action(&run.run, key, serde_json::from_value(args.clone()).unwrap())
            .await
            .unwrap();
        assert_eq!(result.words, DoneWords::ProposalSaved);
    }
    let page = app
        .ok(
            "proposals.list",
            json!({"filter":"needs_you","workstream":ws}),
        )
        .await;
    let added: Vec<_> = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"] != proposal["on"]["id"])
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["state"]["state"], "pending");
    assert_eq!(added[0]["workstream"]["id"], *ws);
    assert!(fake.action_calls().is_empty() && other.action_calls().is_empty());
    drop((app, runs, launcher));
    h.stop().await;
}

fn answers(record: &Record) -> Vec<PermissionAnswer> {
    record
        .actions()
        .into_iter()
        .filter_map(|a| match a {
            HostAction::Answered(_, answer) => Some(answer),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn investigate_reads_by_default_then_asks_and_delivers_answers_in_the_same_session() {
    let (mut h, fake) = fixture().await;
    let mut app = h.app().await;
    let proposal = card(&mut app, &[json!(OBJECT)]).await;
    drop(app);
    let gate = Gate::new();
    let ask = || Step::Ask {
        tool_name: McpTool::BridgeRequest.rule(),
        input: json!({"bridge":"b1","kind":"object","params":{"ref":OBJECT},"why":"Check the release"}),
    };
    let script = Script {
        on_start: vec![],
        turns: vec![vec![
            ask(),
            Step::Gate(gate.clone()),
            ask(),
            ask(),
            Step::Emit(AgentEvent::Text {
                text: "Checking the release.".into(),
            }),
            Step::Hang,
        ]],
    };
    let (launcher, record) = start_injected(&mut h, vec![script]).await;
    let mut app = h.app().await;
    let head = app.ok(METHOD, proposal).await;
    until("the default read", async || !answers(&record).is_empty()).await;
    assert_eq!(answers(&record), [PermissionAnswer::AllowOnce]);
    let run = launcher.launched().remove(0).0;
    assert_eq!(json!(run.session), head["id"]);
    // The scripted model only requests permission. Drive its tool endpoint
    // after each grant to exercise the daemon's actual HTTP request path.
    let first = object(&run).await;
    until("default request", async || !fake.requests().is_empty()).await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["investigator_ask"] = json!(["b1"]);
    app.ok("agents.settings_put", json!({"settings":settings}))
        .await;
    gate.open();
    let denied = waiting(&h).await;
    let wait = app
        .ok(
            "agents.waiting",
            json!({"session":run.session,"ask":denied}),
        )
        .await;
    assert_eq!(wait["workstream"]["id"], head["workstream"]["id"]);
    app.ok(
        "agents.answer_permission",
        json!({"ask":denied,"choice":{"choice":"deny"}}),
    )
    .await;
    let next = waiting(&h).await;
    assert_ne!(denied, next);
    assert!(matches!(
        answers(&record).as_slice(),
        [_, PermissionAnswer::Deny { .. }]
    ));
    assert_eq!(fake.requests().len(), 1);
    app.ok(
        "agents.answer_permission",
        json!({"ask":next,"choice":{"choice":"allow_once"}}),
    )
    .await;
    until("the second grant", async || answers(&record).len() == 3).await;
    assert_eq!(answers(&record)[2], PermissionAnswer::AllowOnce);
    outcome(&h, &first, json!({"ref":OBJECT,"text":"first result"})).await;
    until("first result", async || {
        turns(&record).iter().any(|t| t.contains("first result"))
    })
    .await;
    let second = object(&run).await;
    assert_ne!(first, second);
    until("explicitly allowed request", async || {
        fake.requests().len() >= 2
    })
    .await;
    outcome(&h, &second, json!({"ref":OBJECT,"text":"release ready"})).await;
    until("second result", async || {
        turns(&record).iter().any(|t| t.contains("release ready"))
    })
    .await;
    let nonce = stored(&h, &run.session)
        .await
        .setup
        .nonce
        .unwrap()
        .to_string();
    assert!(
        turns(&record)
            .iter()
            .any(|t| t.contains("release ready") && t.contains(&nonce))
    );
    let sent = app
        .ok(
            "agents.message",
            json!({"session":run.session,"text":"What changed?"}),
        )
        .await;
    until("follow-up", async || {
        turns(&record).iter().any(|t| t.contains("What changed?"))
    })
    .await;
    let view = app.ok("agents.get", json!({"session":run.session})).await;
    let entries = view["entries"].as_array().unwrap();
    assert!(entries.contains(&sent));
    assert!(
        entries
            .iter()
            .any(|e| e["what"]["text"] == "Checking the release.")
    );
    assert_eq!(launcher.launched().len(), 1);
    assert_eq!(fake.requests().len(), 2);
    assert!(fake.action_calls().is_empty());
    drop((app, launcher, run));
    h.stop().await;
}

#[tokio::test]
async fn investigate_refuses_missing_deleted_removed_and_orphaned_cards_and_checks_decide_first() {
    let (mut h, fake) = fixture().await;
    let mut app = h.app().await;
    let proposal = card(&mut app, &[json!(OBJECT)]).await;
    assert_eq!(app.err(METHOD, event(1)).await["code"], "unavailable");
    let mut gone = common::event(2);
    gone["deleted"] = json!(true);
    push(&h, &[gone]).await;
    drop(app);
    let (launcher, _) = start_injected(&mut h, vec![]).await;
    let mut app = h.app().await;
    let mut wrong = event(1);
    wrong["on"]["bridge"] = json!("b2");
    let missing = json!({"on":{"on":"proposal","id":"prop_01JFP0000000000000000000ZZ"}});
    for selector in [wrong, event(2), event(99), missing] {
        assert_eq!(app.err(METHOD, selector).await["code"], "not_found");
    }
    app.ok("bridges.remove", json!({"id":"b1"})).await;
    assert_eq!(app.err(METHOD, event(1)).await["code"], "not_found");
    register(&h, &mut app, "b1", &fake).await;
    assert_eq!(app.err(METHOD, event(1)).await["code"], "not_found");
    assert_eq!(app.err(METHOD, proposal).await["code"], "not_found");
    assert_eq!(
        app.ok("subscribe", json!({"topic":"agents"})).await["snapshot"],
        json!({})
    );
    assert!(launcher.launched().is_empty());
    drop((app, launcher));
    h.set_app(Some("/nowhere/armageddon".into()));
    let (launcher, _) = start_injected(&mut h, vec![]).await;
    let mut cli = h.client("armctl").await;
    for params in [json!({}), event(1)] {
        let err = cli.err(METHOD, params).await;
        assert_eq!(err["code"], "forbidden");
        assert_eq!(err["capability"], "decide");
    }
    assert!(launcher.launched().is_empty());
    drop((launcher, cli));
    h.stop().await;
}

#[tokio::test]
async fn investigate_disconnect_after_dispatch_does_not_strand_a_session() {
    let (mut h, _fake) = fixture().await;
    let (launcher, record) = start_injected(&mut h, vec![working()]).await;
    let mut app = h.app().await;
    let store = h.daemon().store().clone();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let held = tokio::spawn(async move {
        store
            .call(move |_| {
                let _ = entered.send(());
                Ok(gate.recv_timeout(std::time::Duration::from_secs(25)))
            })
            .await
    });
    ready.await.unwrap();
    app.send(METHOD, event(1)).await;
    // A parse refusal is synchronous on this connection. The previous
    // command was dispatched, but can't have passed its first read.
    assert_eq!(app.err(METHOD, json!({})).await["code"], "invalid_params");
    drop(app);
    release.send(()).unwrap();
    held.await.unwrap().unwrap().unwrap();
    until("driver after disconnect", async || {
        !turns(&record).is_empty()
    })
    .await;
    let mut app = h.app().await;
    let page = app.ok("subscribe", json!({"topic":"agents"})).await;
    assert_eq!(page["snapshot"]["current"].as_array().unwrap().len(), 1);
    assert_eq!(launcher.launched().len(), 1);
    assert_eq!(
        page["snapshot"]["current"][0]["id"],
        json!(launcher.launched()[0].0.session)
    );
    drop((app, launcher));
    h.stop().await;
}
