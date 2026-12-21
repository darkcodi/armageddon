//! The socket through the real host, with fake admission clients and model streams.
use super::*;
use armageddon_agents::{AgentEvent, PermissionAnswer};
use armageddon_proto::local_api::agents::asks::AskRow;

fn conflict(error: &Value, row: &Value, disposition: &str) {
    assert_eq!(error["code"], "conflict", "{error}");
    let at = row["state"]["at"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    let time = at
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%H:%M")
        .to_string();
    let words = error["message"].as_str().unwrap();
    assert!(
        words.contains(&time) && words.contains(disposition),
        "{words}"
    );
}

async fn race(h: &Harness, method: &str, params: Value) -> Value {
    let mut a = h.app().await;
    let mut b = h.app().await;
    let (a, b) = tokio::join!(a.call(method, params.clone()), b.call(method, params));
    let (ok, err) = if a.get("result").is_some() {
        (a, b)
    } else {
        (b, a)
    };
    let row = &ok["result"];
    assert_eq!(row["state"]["state"], "answered", "{ok} {err}");
    conflict(&err["error"], row, "answered");
    row.clone()
}

#[tokio::test]
async fn permission_in_the_inbox_and_session_is_answered_once_and_the_rule_survives() {
    let mut h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&fake.url)).await.0,
        200
    );
    let p=app.ok("dev.propose",json!({
        "key":"first","workstream":{"target":"new","title":"Release"},"bridge":"b1",
        "kind":"test.echo","payload":{"text":"echo"},
        "packet":{"why_now":"test","provenance":{"by":"dev"},"prepared_at":jiff::Timestamp::now().to_string()}
    })).await;
    let proposal = app.ok("proposals.get", json!({"id":p["proposal"]})).await;
    let ws: armageddon_proto::local_api::WorkstreamId =
        serde_json::from_value(proposal["brief"]["workstream"]["id"].clone()).unwrap();
    let repo = h.root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    app.ok(
        "workstreams.set_folders",
        json!({"id": ws, "folders": [repo.to_string_lossy()]}),
    )
    .await;
    drop(app);
    queue_in_cap(
        &h,
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        Some(ws),
    )
    .await;
    let gate = Gate::new();
    let bash = || Step::Ask {
        tool_name: "Bash".into(),
        input: json!({"command":"cargo test -p x"}),
    };
    let (launcher, record) = resume(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(gate.clone()), bash(), bash(), Step::Hang]],
        }],
    )
    .await;
    let session = launcher.launched()[0].0.session.clone();
    let mut inbox = h.app().await;
    let mut transcript = h.app().await;
    let mut notices = h.app().await;
    let mut form = notices.ok("attention.get", json!({})).await;
    form["outside_hours"] = json!("as_usual");
    notices.ok("attention.set", json!({"attention":form})).await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;
    notices
        .ok("subscribe", json!({"topic":"notifications"}))
        .await;
    transcript
        .ok("subscribe", json!({"topic":format!("agent:{session}")}))
        .await;
    gate.open();
    let arrived = inbox
        .push_where("permission", |p| p["data"]["change"] == "ask")
        .await;
    let ask = &arrived["data"]["ask"];
    assert_eq!(ask["session"], json!(session));
    assert_eq!(ask["what"]["always_allow"]["rule"], "bash");
    let notice = notices.push().await;
    assert_eq!(notice["data"]["ask"], *ask);
    assert_eq!(notice["data"]["what"], "asked");
    let head = transcript
        .push_where("session waiting", |p| {
            p["data"]["session"]["state"]["state"] == "needs_you"
        })
        .await;
    assert_eq!(head["data"]["session"]["state"]["ask"]["id"], ask["id"]);
    let mut app = h.app().await;
    let lookup = json!({"session":session,"ask":ask["id"]});
    assert_eq!(app.ok("agents.waiting", lookup.clone()).await, *ask);
    let session_view = app.ok("agents.get", json!({"session":session})).await;
    assert!(
        !session_view["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["what"]["entry"] == "ask")
    );
    let view = app.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(view["snapshot"]["asks"], json!([ask]));
    let args = json!({"ask":ask["id"],"choice":{"choice":"always_allow"}});
    let answered = race(&h, "agents.answer_permission", args).await;
    let missing = app.err("agents.waiting", lookup).await;
    assert_eq!(missing["code"], "not_found");
    assert!(!missing.to_string().contains("always_allow"));
    let gone = inbox
        .push_where("permission removed", |p| {
            p["data"]["change"] == "ask_removed"
        })
        .await;
    assert_eq!(gone["data"]["ask"], answered);
    let changed = transcript
        .push_where("permission answered", |p| {
            p["data"]["entry"]["what"]["ask"]["id"] == ask["id"]
        })
        .await;
    assert_eq!(changed["data"]["entry"]["what"]["ask"], answered);
    assert_eq!(changed["data"]["entry"]["at"], ask["asked_at"]);
    let saved = app.ok("agents.get", json!({"session":session})).await;
    assert!(
        saved["entries"]
            .as_array()
            .unwrap()
            .contains(&changed["data"]["entry"])
    );
    until("second call allowed by rule", async || {
        record
            .actions()
            .iter()
            .filter(|a| matches!(a, HostAction::Answered(_, PermissionAnswer::AllowOnce)))
            .count()
            == 2
    })
    .await;
    assert!(app.ok("subscribe", json!({"topic":"inbox"})).await["snapshot"]["asks"].is_null());
    assert!(fake.action_calls().is_empty());
    drop(launcher);
    h.stop().await;
}

async fn question(run: &LaunchFor) {
    let args = json!({"question":"Which total?","choices":[{"title":"Rounded"},{"title":"Exact"}]});
    let key = CallKey::of(&run.run, McpTool::AskUser, &args).unwrap();
    run.tools
        .ask_user(&run.run, key, serde_json::from_value(args).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn question_index_is_checked_and_only_one_answer_reaches_the_model() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, AgentKind::Lead).await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    question(&launcher.launched()[0].0).await;
    let ask = waiting(&h).await;
    let mut app = h.app().await;
    let args = |index| json!({"ask":ask,"answer":{"answer":"choice","index":index}});
    let invalid = app.err("agents.answer_question", args(2)).await;
    assert_eq!(invalid["code"], "invalid_params", "{invalid}");
    assert_eq!(invalid["path"], "answer.index");
    let answered = race(&h, "agents.answer_question", args(1)).await;
    assert_eq!(answered["id"], json!(ask));
    until("answer to the model", async || turns(&record).len() >= 2).await;
    assert_eq!(turns(&record).len(), 2);
    assert!(turns(&record)[1].contains("Exact"));
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn simultaneous_messages_return_their_own_entries_and_stop_withdraws_a_question() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, AgentKind::Lead).await;
    let (launcher, _) = resume(&mut h, vec![working()]).await;
    let run = launcher.launched().remove(0).0;
    let mut app = h.app().await;
    let args = |text: &str| json!({"session":run.session,"text":text});
    let a = app.send("agents.message", args("first")).await;
    let b = app.send("agents.message", args("second")).await;
    let mut entries = vec![];
    for _ in 0..2 {
        let line = app.line().await.unwrap();
        let expected = if line["id"] == a {
            "first"
        } else {
            assert_eq!(line["id"], b);
            "second"
        };
        assert_eq!(
            line["result"]["what"],
            json!({"entry":"you","text":expected}),
            "{line}"
        );
        entries.push(line["result"].clone());
    }
    assert_ne!(entries[0]["n"], entries[1]["n"]);
    let id = json!({"session":run.session});
    let saved = app.ok("agents.get", id.clone()).await;
    for e in entries {
        assert!(saved["entries"].as_array().unwrap().contains(&e));
    }
    question(&run).await;
    let ask = waiting(&h).await;
    assert_eq!(
        app.err("agents.message", args("third")).await["code"],
        "conflict"
    );
    let stopped = app.ok("agents.stop", id.clone()).await;
    assert_eq!(stopped["state"]["state"], "stopped");
    assert_eq!(app.err("agents.stop", id).await["code"], "conflict");
    let err = app
        .err(
            "agents.answer_question",
            json!({"ask":ask,"answer":{"answer":"choice","index":0}}),
        )
        .await;
    let row: AskRow = CoreStore::new(h.daemon().store().clone())
        .ask_row(ask)
        .await
        .unwrap()
        .unwrap();
    conflict(&err, &json!(row), "withdrawn");
    drop((launcher, run));
    h.stop().await;
}

#[tokio::test]
async fn retry_uses_the_saved_model_budget_and_limits_without_a_restart() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, AgentKind::Lead).await;
    h.stop().await;
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let launch = launcher.clone();
    let runtime = FakeRuntime::new([
        Script {
            on_start: vec![],
            turns: vec![vec![
                Step::Emit(AgentEvent::Text {
                    text: "half".into(),
                }),
                Step::Exit(1),
            ]],
        },
        working(),
    ]);
    let record = runtime.record();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| {
        let _ = tx.send(gov.clone());
        Drivers {
            runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
            inference: Arc::new(FakeInference::new([])),
            launcher: launch,
        }
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    let gov = rx.await.unwrap();
    until("first run", async || !launcher.launched().is_empty()).await;
    let id = launcher.launched()[0].0.session.clone();
    until("failed", async || {
        matches!(stored(&h, &id).await.state, SessionState::Failed { .. })
    })
    .await;
    let mut app = h.app().await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["total"]["at_once"] = json!(4);
    settings["lead"]["default_model"] = json!("test-model");
    settings["lead"]["per_run_micros"] = json!(250000);
    settings["subagent"]["at_once"] = json!(2);
    let put = json!({"settings":settings});
    app.ok("agents.settings_put", put.clone()).await;
    assert_eq!(gov.status().total.at_once, 4);
    assert_eq!(gov.status().roles[&AgentKind::Subagent].at_once, 2);
    settings["total"]["at_once"] = json!(1);
    assert_eq!(
        app.err("agents.settings_put", json!({"settings":settings}))
            .await["code"],
        "conflict"
    );
    assert_eq!(gov.status().total.at_once, 4);
    let retry = app.ok("agents.retry", json!({"session":id})).await;
    assert_eq!(retry["id"], json!(id));
    until("retry", async || turns(&record).len() >= 2).await;
    let spec = record
        .actions()
        .into_iter()
        .filter_map(|a| match a {
            HostAction::Started { spec, .. } => Some(spec),
            _ => None,
        })
        .nth(1)
        .unwrap();
    assert_eq!(spec.model.as_deref(), Some("test-model"));
    assert_eq!(spec.budget.unwrap().as_usd(), 0.25);
    drop((launcher, gov));
    h.stop().await;
}

#[tokio::test]
async fn a_restarted_host_recovers_the_question_before_accepting_an_answer() {
    let mut h = Harness::start(Options::default()).await;
    queue(&h, AgentKind::Lead).await;
    let (launcher, _) = resume(&mut h, vec![working()]).await;
    let session = launcher.launched()[0].0.session.clone();
    question(&launcher.launched()[0].0).await;
    let ask = waiting(&h).await;
    drop(launcher);
    let (launcher, record) = start_injected(&mut h, vec![working()]).await;
    let mut app = h.app().await;
    let view = app
        .ok("subscribe", json!({"topic":format!("agent:{session}")}))
        .await;
    assert_eq!(view["snapshot"]["head"]["state"]["ask"]["id"], json!(ask));
    let row = app
        .ok("agents.waiting", json!({"session":session,"ask":ask}))
        .await;
    let inbox = app.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(inbox["snapshot"]["asks"], json!([row]));
    assert!(launcher.launched().is_empty());
    let answered = app
        .ok(
            "agents.answer_question",
            json!({"ask":ask,"answer":{"answer":"words","text":"Exact"}}),
        )
        .await;
    let removed = app
        .push_where("recovered ask removed", |p| {
            p["data"]["change"] == "ask_removed"
        })
        .await;
    assert_eq!(removed["data"]["ask"], answered);
    until("resumed with answer", async || !turns(&record).is_empty()).await;
    assert_eq!(turns(&record).len(), 1);
    assert!(turns(&record)[0].contains("Exact"));
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn create_and_replay_with_a_local_selection_launch_nothing_and_send_nothing() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"object"},{"kind":"search"}]);
    assert_eq!(h.push("b1", "/v1/hello", &hello).await.0, 200);
    let mut event = super::question(1);
    event["subject_title"] = json!("Shipment");
    push(&h, &[event]).await;
    drop(app);
    h.stop().await;

    // Start with the event already archived, so normal triage doesn't call the model.
    let model = FakeInference::default();
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let runtime = FakeRuntime::new([]);
    let record = runtime.record();
    let (infer, launch) = (model.clone(), launcher.clone());
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
        inference: Arc::new(infer),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    assert_eq!(cursor(&h).await, Some(1));
    let mut app = h.app().await;
    let link = app.select_link("slack:msg:D1:1.0").await;
    let params = json!({"key":"shipping","title":"Schedule shipment","links":[link]});
    let head = app.ok("workstreams.create", params.clone()).await;
    let lead_id = head["lead_session"].as_str().unwrap().to_owned();
    let replayed = app.ok("workstreams.create", params).await;
    assert_eq!(replayed["id"], head["id"]);
    assert_eq!(replayed["lead_session"], head["lead_session"]);
    assert_eq!(
        app.ok("agents.get", json!({"session": lead_id})).await["head"]["state"]["state"],
        "idle"
    );
    assert_eq!(cursor(&h).await, Some(1));
    drop(app);
    h.stop().await;

    assert!(launcher.launched().is_empty());
    assert!(record.actions().is_empty());
    assert!(model.requests().is_empty());
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    let db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    let sessions: i64 = db
        .query_row("SELECT count(*) FROM agent_sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 1, "only the sleeping Lead session");
    for table in ["requests", "actions", "action_calls", "proposals"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}
