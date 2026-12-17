//! A real daemon, SQLite and v1 pushes. Both model drivers and the bridge
//! are fakes. No Claude discovery, API credentials or external requests.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing
)]

mod common;

use armageddon_agents::McpTool;
use armageddon_agents::fake::{FakeInference, FakeRuntime, HostAction, Script, Step};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
use armageddon_agents::host::memory::FakeLauncher;
use armageddon_agents::mcp::{CallKey, DoneWords, ToolError};
use armageddond::agents::{Config, Drivers};
use armageddond::daemon::Daemon;
use common::api::{Harness, Options, until, url};
use common::fake::Fake;
use serde_json::{Value, json};
use std::sync::Arc;

async fn cursor(h: &Harness) -> Option<i64> {
    h.daemon()
        .store()
        .call(|s| s.intake_cursor())
        .await
        .unwrap()
}

async fn push(h: &Harness, events: &[Value]) {
    let (status, result) = h.push("b1", "/v1/events", &json!({"events":events})).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["accepted"], events.len(), "{result}");
}

fn question(n: u32) -> Value {
    let mut e = common::event(n);
    e["occurred_at"] = json!(jiff::Timestamp::now().to_string());
    e["text"] = json!(format!("Can we ship version {n}?"));
    e["actor"] = json!({"id":"dana","name":"Dana"});
    e
}

#[tokio::test]
async fn the_first_burst_makes_one_pending_reply_to_the_question_and_sends_nothing() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["event_kinds"] = json!(["message.dm", "alert.fired"]);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind":"message.reply","label":"Reply","payload_schema":null,"preconditions":[]}),
    );
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    push(&h, &[question(1)]).await;
    assert_eq!(
        cursor(&h).await,
        None,
        "disabled launches leave intake alone"
    );
    drop(app);
    h.stop().await;

    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let model = FakeInference::new([FakeInference::value(json!({"verdicts":[
        {"event":"e1","kind":"ask","needs_you":true,"playbook":"reply","why_now":"Dana asked."}
    ]}))]);
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }]);
    let record = runtime.record();
    let mut config = h.config();
    let (infer, launch) = (model.clone(), launcher.clone());
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
        inference: Arc::new(GovernedInference::new(infer, gov)),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    assert_eq!(cursor(&h).await, Some(1), "archive skipped before serving");
    let q = question(2);
    let mut own = question(3);
    own["actor"]["is_me"] = json!(true);
    let mut old = question(4);
    old["occurred_at"] = json!(jiff::Timestamp::UNIX_EPOCH.to_string());
    let mut alert = question(5);
    alert["kind"] = json!("alert.fired");
    let batch = [q.clone(), own, old, alert];
    push(&h, &batch).await;
    until("the burst's triage and the first turn", async || {
        cursor(&h).await == Some(5)
            && record
                .actions()
                .iter()
                .any(|a| matches!(a, HostAction::Sent(_)))
    })
    .await;
    let (status, result) = h.push("b1", "/v1/events", &json!({"events":batch})).await;
    assert_eq!(status, 200);
    assert_eq!(result["duplicates"], 4);
    assert!(
        h.daemon()
            .store()
            .call(|s| s.events_after(5, 1))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(cursor(&h).await, Some(5));
    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.prompt.contains("version 2?"));
    for n in [1, 3, 4, 5] {
        assert!(!calls[0].0.prompt.contains(&format!("version {n}?")));
    }
    let runs = launcher.launched();
    assert_eq!(runs.len(), 1);
    let run = &runs[0].0;
    let search = run
        .tools
        .events_search(
            &run.run,
            serde_json::from_value(json!({"query":"ship version 2"})).unwrap(),
        )
        .await
        .unwrap();
    let name = &search.value()["events"][0]["ref"];
    assert_eq!(name["id"], q["id"]);
    let read = run
        .tools
        .events_get(
            &run.run,
            serde_json::from_value(json!({"events":[name,{"bridge":"b1","id":"s:m:missing"}]}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read.value()["events"][0]["text"], q["text"]);
    assert!(read.value()["events"][0].get("raw").is_none());
    assert_eq!(read.value()["missing"][0]["id"], "s:m:missing");
    let session = run.session.clone();
    h.daemon()
        .store()
        .call(move |s| {
            let id = "slack:msg:D1:2.0".parse().unwrap();
            let row = s.event_rowid(&"b1".parse().unwrap(), &id)?.unwrap();
            assert_eq!(
                s.fetched(&session, id.as_str()).unwrap(),
                Ok(armageddon_core::store::Fetched::Event(row))
            );
            Ok(())
        })
        .await
        .unwrap();
    let draft = json!({"bridge":"b1","kind":"message.reply","payload":{"in":q["id"],"text":"Yes."},
        "why_now":"Dana asked.","sources":[{"bridge":"b1","id":q["id"]}],"workstream":"elsewhere"});
    let propose = async |args: Value| {
        let key = CallKey::of(&run.run, McpTool::ProposeAction, &args).unwrap();
        run.tools
            .propose_action(&run.run, key, serde_json::from_value(args).unwrap())
            .await
    };
    // Bypass the MCP server to exercise the daemon's own checks.
    for (at, v) in [
        ("/kind", json!("message.send")),
        ("/kind", json!("message.react")),
        ("/payload/in", question(3)["id"].clone()),
        ("/bridge", json!("b2")),
        ("/sources/0/id", question(9)["id"].clone()),
        ("/sources/0/id", question(1)["id"].clone()),
    ] {
        let mut bad = draft.clone();
        *bad.pointer_mut(at).unwrap() = v;
        assert!(
            matches!(
                propose(bad).await,
                Err(ToolError::Refused(_) | ToolError::Invalid(_))
            ),
            "{at}"
        );
    }
    for name in [json!("jira:issue:madeup"), q["id"].clone()] {
        let mut bad = draft.clone();
        bad["objects"] = json!([name]);
        assert!(matches!(propose(bad).await, Err(ToolError::Invalid(_))));
    }
    let mut broadcast = draft.clone();
    broadcast["payload"]["broadcast"] = json!(true);
    assert!(matches!(
        propose(broadcast).await,
        Err(ToolError::Refused(_))
    ));
    for _ in 0..2 {
        assert_eq!(
            propose(draft.clone()).await.unwrap().words,
            DoneWords::ProposalSaved
        );
    }

    let mut app = h.app().await;
    let levels = app.ok("autonomy.get", json!({})).await;
    assert_eq!(levels["kinds"][0]["level"], "ask");
    let page = app
        .ok("proposals.list", json!({"filter":"needs_you"}))
        .await;
    let rows = page["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["state"]["state"], "pending");
    assert_eq!(row["what"]["kind"], "message.reply");
    assert_eq!(row["what"]["bridge"], "b1");
    assert_eq!(row["what"]["revision"], 1);
    assert!(row["workstream"].is_null());
    let proposal = app.ok("proposals.get", json!({"id":row["id"]})).await;
    assert_eq!(proposal["action"]["payload"], draft["payload"]);
    let mut revision = draft.clone();
    revision["payload"]["text"] = json!("Tomorrow.");
    let revised = propose(revision.clone()).await.unwrap();
    assert_eq!(revised.words, DoneWords::ProposalRevised);
    assert_eq!(propose(revision).await.unwrap(), revised);
    assert_eq!(propose(draft).await.unwrap().data.value()["revision"], 1);
    let page = app
        .ok("proposals.list", json!({"filter":"needs_you"}))
        .await;
    assert_eq!(page["rows"].as_array().unwrap().len(), 1);
    assert_eq!(page["rows"][0]["what"]["revision"], 2);
    assert_eq!(model.requests().len(), 1);
    assert!(fake.action_calls().is_empty());
    let tools = Arc::downgrade(&run.tools);
    drop(runs);
    drop(launcher);
    drop(app);
    h.stop().await;
    assert!(record.actions().contains(&HostAction::Stopped));
    assert!(tools.upgrade().is_none());
    assert!(fake.action_calls().is_empty());
}

use armageddon_agents::host::{Ends, HostStore, SessionRecord, SessionSetup, Turn, TurnKind};
use armageddon_agents::mcp::Proposes;
use armageddon_agents::{Role, SessionId};
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddond::agents::CoreStore;

/// Queue a session as if the daemon exited before admission.
async fn queue(h: &Harness, role: Role) {
    let store = CoreStore::new(h.daemon().store().clone());
    let at = jiff::Timestamp::now().into();
    let first = Turn::of("start", TurnKind::First);
    store
        .save(
            SessionRecord {
                id: store.new_id().unwrap(),
                claude: SessionId::random(),
                setup: SessionSetup {
                    role,
                    cwd: h.data.join("agents"),
                    model: None,
                    prompt: None,
                    budget_usd: None,
                    workstream: None,
                    first: first.clone(),
                    ends: Ends::Idle,
                    proposes: Proposes::Any,
                    thread: None,
                    nonce: None,
                },
                model: "opus".into(),
                state: SessionState::Queued {
                    why: Held::AtOnce,
                    since: at,
                },
                started_at: at,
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
            },
            at,
        )
        .await
        .unwrap();
}

async fn resume(
    h: &mut Harness,
    scripts: Vec<Script>,
) -> (Arc<FakeLauncher>, armageddon_agents::fake::Record) {
    h.stop().await;
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let launch = launcher.clone();
    let runtime = FakeRuntime::new(scripts);
    let record = runtime.record();
    let mut config = h.config();
    config.tuning.dev = false;
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
        inference: Arc::new(FakeInference::new([])),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    until("the resumed session's first turn", async || {
        record
            .actions()
            .iter()
            .any(|a| matches!(a, HostAction::Sent(_)))
    })
    .await;
    (launcher, record)
}

fn working() -> Script {
    Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }
}

#[tokio::test]
async fn queued_cancelled_and_concurrent_notes_are_one_agent_note_beside_the_persons() {
    use armageddon_agents::mcp::catalogue::{WorkstreamGet, WorkstreamNote};
    use armageddon_proto::local_api::proposals::{AgentRole, Author};
    use armageddon_proto::local_api::workstreams::Workstream;
    use std::time::Duration;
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
    let ws = proposal["brief"]["workstream"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.ok("workstreams.note", json!({"id":ws,"text":"Mine"}))
        .await;
    drop(app);
    queue(&h, Role::Assistant).await;
    let (launcher, _) = resume(&mut h, vec![working()]).await;
    let runs = launcher.launched();
    let run = &runs[0].0;
    let note = |text: &str| {
        let args = WorkstreamNote {
            workstream: ws.clone(),
            text: text.into(),
        };
        let key = CallKey::of(&run.run, McpTool::WorkstreamNote, &json!(args)).unwrap();
        run.tools.workstream_note(&run.run, key, args)
    };
    let (release, gate) = std::sync::mpsc::channel();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let writer = h.daemon().store().clone();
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
    ready.await.unwrap();
    {
        let mut queued = note("Ship with care.");
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(queued.as_mut().poll(cx)))
                .await
                .is_pending()
        );
    }
    release.send(()).unwrap();
    held.await.unwrap();
    let (a, b) = tokio::join!(note("Ship with care."), note("Ship with care."));
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    let page = run
        .tools
        .workstream_get(
            &run.run,
            WorkstreamGet {
                workstream: ws.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.value()["workstream"]["title"], "Release");
    let mut app = h.app().await;
    let w: Workstream =
        serde_json::from_value(app.ok("workstreams.get", json!({"id":ws})).await).unwrap();
    assert_eq!(w.notes.len(), 2);
    assert_eq!(
        w.notes[0].by,
        Author::Agent {
            role: AgentRole::Assistant
        }
    );
    assert_eq!(w.notes[1].by, Author::You);
    assert_eq!(a.data.value()["note"], w.notes[0].id.as_str());
    for i in 1..armageddon_agents::host::tools::MAX_EFFECTS {
        note(&format!("n{i}")).await.unwrap();
    }
    assert!(matches!(note("over").await, Err(ToolError::Refused(_))));
    assert_eq!(note("Ship with care.").await.unwrap(), a);
    drop((runs, launcher, app));
    h.stop().await;
}

async fn waiting(h: &Harness) -> armageddon_proto::local_api::ids::AskId {
    let store = CoreStore::new(h.daemon().store().clone());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            for r in store.open_sessions().await.unwrap() {
                if let SessionState::NeedsYou { ask } = r.state {
                    return ask.id;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn investigator_reads_use_the_latest_settings_and_restart_with_a_new_prompt() {
    use armageddon_agents::{PermissionAnswer, fake::Gate};
    use armageddon_proto::local_api::agents::{asks::AskState, settings::PutAgentSettings};
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&fake.url)).await.0,
        200
    );
    drop(app);
    queue(&h, Role::Investigator).await;
    let gate = Gate::new();
    let ask = || Step::Ask {
        tool_name: McpTool::BridgeRequest.rule(),
        input: json!({"bridge":"b1","kind":"test.ping","params":{},"why":"Check availability."}),
    };
    let (launcher, record) = resume(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![ask(), Step::Gate(gate.clone()), ask()]],
        }],
    )
    .await;
    until("pre-approved read", async || {
        record
            .actions()
            .iter()
            .any(|a| matches!(a, HostAction::Answered(_, PermissionAnswer::AllowOnce)))
    })
    .await;
    h.daemon()
        .store()
        .call(|s| {
            let mut settings = s.agent_settings().unwrap();
            settings.investigator_ask.push("b1".parse().unwrap());
            s.put_agent_settings(&PutAgentSettings { settings })
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    gate.open();
    let before = waiting(&h).await;
    drop(launcher);
    let (launcher, record) = resume(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![ask()]],
        }],
    )
    .await;
    let after = waiting(&h).await;
    assert_ne!(before, after);
    assert!(
        record
            .actions()
            .iter()
            .any(|a| matches!(a, HostAction::Started { resumed: true, .. }))
    );
    let core = CoreStore::new(h.daemon().store().clone());
    assert!(matches!(
        core.ask_row(before).await.unwrap().unwrap().state,
        AskState::Withdrawn { .. }
    ));
    assert_eq!(
        core.ask_row(after).await.unwrap().unwrap().state,
        AskState::Waiting
    );
    drop((core, launcher));
    h.stop().await;
}
