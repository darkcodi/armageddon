//! A real daemon, SQLite and v1 pushes. Both model drivers and the bridge
//! are fakes. No Claude discovery, API credentials or external requests.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing
)]

#[path = "agents_host/api.rs"]
mod api;
#[path = "agents_host/assistant.rs"]
mod assistant;
mod common;
#[path = "agents_host/investigate.rs"]
mod investigate;
#[path = "agents_host/live.rs"]
mod live;
#[path = "agents_host/pins.rs"]
mod pins;
#[path = "agents_host/recheck.rs"]
mod recheck;
#[path = "agents_host/rules.rs"]
mod rules;

use armageddon_agents::McpTool;
use armageddon_agents::fake::{FakeInference, FakeRuntime, HostAction, Script, Step};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime, Governor};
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

async fn fast_triage(app: &mut common::api::Client) {
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["triage_timing"] = json!({
        "debounce_seconds": 1,
        "cooldown_seconds": 0,
        "fast_lane_cooldown_seconds": 0,
    });
    app.ok("agents.settings_put", json!({"settings": settings}))
        .await;
}

#[tokio::test]
async fn the_first_burst_makes_one_pending_reply_to_the_question_and_sends_nothing() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    fast_triage(&mut app).await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["event_kinds"] = json!(["message.dm", "alert.fired"]);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind":"message.reply","label":"Reply","payload_schema":null,"preconditions":[]}),
    );
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    let pb = app
        .ok(
            "playbooks.create",
            json!({
                "name": "Reply drafting",
                "enabled": true,
                "when": "Someone asks a direct question.",
                "do_instructions": "Draft a concise reply.",
                "model": "sonnet"
            }),
        )
        .await;
    let pb_id = pb["id"].as_str().unwrap().to_owned();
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
        {"event":"e1","playbook":pb_id,"workstream_action":"none","workstream_id":null,"workstream_title":null,"workstream_state":null,"needs_you":true,"why":"Dana asked."},
        {"event":"e2","playbook":null,"workstream_action":"none","workstream_id":null,"workstream_title":null,"workstream_state":null,"needs_you":false,"why":"Own message."},
        {"event":"e3","playbook":null,"workstream_action":"none","workstream_id":null,"workstream_title":null,"workstream_state":null,"needs_you":false,"why":"No alert playbook."}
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
    for n in [1, 4] {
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
        ("/bridge", json!("b2")),
        ("/sources/0/id", question(9)["id"].clone()),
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
    queue_in(h, role, None).await;
}

async fn queue_in(
    h: &Harness,
    role: Role,
    workstream: Option<armageddon_proto::local_api::WorkstreamId>,
) {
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
                    workstream,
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
                pressed_through: None,
                pending_guides: Vec::new(),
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
    let (launcher, record) = start_injected(h, scripts).await;
    until("the resumed session's first turn", async || {
        !turns(&record).is_empty()
    })
    .await;
    (launcher, record)
}

async fn start_injected(h: &mut Harness, scripts: Vec<Script>) -> (Arc<FakeLauncher>, Record) {
    start_with_limit(h, scripts, armageddon_proto::local_api::MAX_LINE).await
}

async fn start_with_limit(
    h: &mut Harness,
    scripts: Vec<Script>,
    max_line: usize,
) -> (Arc<FakeLauncher>, Record) {
    let runtime = FakeRuntime::new(scripts);
    let record = runtime.record();
    let (launcher, _) = start_with_driver(h, runtime, FakeInference::default(), max_line).await;
    (launcher, record)
}

async fn start_with_driver(
    h: &mut Harness,
    runtime: impl armageddon_agents::AgentRuntime + 'static,
    inference: FakeInference,
    max_line: usize,
) -> (Arc<FakeLauncher>, Governor) {
    h.stop().await;
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let launch = launcher.clone();
    let mut config = h.config();
    config.tuning.dev = false;
    config.tuning.limits.max_line = max_line;
    let (tx, rx) = tokio::sync::oneshot::channel();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| {
        let _ = tx.send(gov.clone());
        Drivers {
            runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
            inference: Arc::new(inference),
            launcher: launch,
        }
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    (launcher, rx.await.unwrap())
}

async fn disconnect_after_dispatch(h: &Harness, method: &str, params: Value) {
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
    app.send(method, params).await;
    // A parse refusal is synchronous on this connection. The previous
    // command was dispatched, but can't have passed its first read.
    assert_eq!(app.err(method, json!({})).await["code"], "invalid_params");
    drop(app);
    release.send(()).unwrap();
    held.await.unwrap().unwrap().unwrap();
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
    use armageddon_proto::local_api::{
        agents::asks::AskState,
        autonomy::{ApplyAutonomy, AutonomyChange, RequestLevel},
    };
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["request_kinds"] = json!([{"kind": "test.ping"}, {"kind": "object"}]);
    assert_eq!(h.push("b1", "/v1/hello", &hello).await.0, 200);
    drop(app);
    queue(&h, Role::Investigator).await;
    let gate = Gate::new();
    let ask = || Step::Ask {
        tool_name: McpTool::BridgeRequest.rule(),
        input: json!({"bridge":"b1","kind":"object","params":{"ref":"slack:msg:C1:1"},"why":"Check availability."}),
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
            let revision = s.autonomy().unwrap().revision.unwrap();
            s.apply_autonomy(
                &ApplyAutonomy {
                    revision,
                    change: AutonomyChange::SetRequest {
                        bridge: "b1".parse().unwrap(),
                        kind: "object".parse().unwrap(),
                        level: RequestLevel::Ask,
                    },
                },
                jiff::Timestamp::now(),
            )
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

use armageddon_agents::fake::{Gate, Record};
use armageddon_agents::host::{HostSessionId, LaunchFor};
use armageddond::timer::ManualTimer;

const OBJECT: &str = "slack:msg:D1:1.0";
async fn bridge_fixture() -> (Harness, Fake, Arc<ManualTimer>) {
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = Harness::start(Options {
        timer: timer.clone(),
        ..Options::default()
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"object"},{"kind":"search"}]);
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    push(&h, &[question(1)]).await;
    queue(&h, Role::Investigator).await;
    (h, fake, timer)
}

async fn request(run: &LaunchFor, kind: &str, params: Value) -> Value {
    let args = json!({"bridge":"b1","kind":kind,"params":params,"why":"Check the release"});
    let key = CallKey::of(&run.run, McpTool::BridgeRequest, &args).unwrap();
    let done = run
        .tools
        .bridge_request(&run.run, key, serde_json::from_value(args).unwrap())
        .await
        .unwrap();
    assert_eq!(done.words, DoneWords::RequestSent);
    let id = done.data.value()["request_id"].clone();
    assert!(id.is_string());
    id
}

async fn object(run: &LaunchFor) -> Value {
    request(run, "object", json!({"ref":OBJECT})).await
}

async fn outcome(h: &Harness, id: &Value, result: Value) {
    let (status,body)=h.push("b1","/v1/outcomes",&json!({"outcomes":[{
        "type":"request","request_id":id,"status":"completed","at":jiff::Timestamp::now().to_string(),
        "events":1,"result":result
    }]})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], 1, "{body}");
}

fn turns(record: &Record) -> Vec<String> {
    record
        .actions()
        .into_iter()
        .filter_map(|a| {
            if let HostAction::Sent(text) = a {
                Some(text)
            } else {
                None
            }
        })
        .collect()
}

async fn stored(h: &Harness, id: &HostSessionId) -> SessionRecord {
    CoreStore::new(h.daemon().store().clone())
        .session(id.clone())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn concurrent_reads_share_a_request_then_the_same_key_can_read_again() {
    let (mut h, fake, _) = bridge_fixture().await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    let runs = launcher.launched();
    let run = &runs[0].0;
    let other = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b2", "B2", &other.url))
        .await;
    assert_eq!(
        h.push("b2", "/v1/hello", &common::hello(&other.url))
            .await
            .0,
        200
    );
    let (status, body) = h
        .push("b2", "/v1/events", &json!({"events":[question(1)]}))
        .await;
    assert_eq!(status, 200, "{body}");
    drop(app);
    let (a, b) = tokio::join!(object(run), object(run));
    assert_eq!(a, b);
    until("one bridge request", async || !fake.requests().is_empty()).await;
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&fake.requests()[0]).unwrap()["request_id"],
        a
    );
    outcome(&h, &a, json!({"ref":OBJECT,"text":"first answer"})).await;
    until("the first answer", async || turns(&record).len() >= 2).await;
    assert!(turns(&record)[1].contains("first answer"));
    // Event ids and object refs share a spelling. Event reads are
    // recorded, but neither these nor a different bridge can hide the object.
    let read = run
        .tools
        .events_get(
            &run.run,
            serde_json::from_value(json!({
                "events":[{"bridge":"b1","id":OBJECT}]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read.value()["events"][0]["id"], OBJECT);
    let found = run
        .tools
        .events_search(
            &run.run,
            serde_json::from_value(json!({
                "query":"ship","bridge":"b2"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(found.value()["events"][0]["ref"]["id"], OBJECT);
    let session = run.session.clone();
    h.daemon()
        .store()
        .call(move |s| {
            let row = s
                .event_rowid(&"b2".parse().unwrap(), &OBJECT.parse().unwrap())?
                .unwrap();
            assert_eq!(
                s.fetched(&session, OBJECT).unwrap(),
                Ok(armageddon_core::store::Fetched::Event(row))
            );
            Ok(())
        })
        .await
        .unwrap();
    let propose = async |name: &str, bridge: &str| {
        let args = json!({"bridge":bridge,"kind":"test.echo","payload":{"text":"echo"},
            "why_now":"Checked the release.","sources":[{"bridge":bridge,"id":question(1)["id"]}],
            "objects":[name]});
        let key = CallKey::of(&run.run, McpTool::ProposeAction, &args).unwrap();
        run.tools
            .propose_action(&run.run, key, serde_json::from_value(args).unwrap())
            .await
    };
    assert!(matches!(
        propose("slack:msg:C1:13", "b1").await,
        Err(ToolError::Invalid(_))
    ));
    assert_eq!(
        propose(OBJECT, "b1").await.unwrap().words,
        DoneWords::ProposalSaved
    );
    assert!(matches!(
        propose(OBJECT, "b2").await,
        Err(ToolError::Refused(_))
    ));
    let second = object(run).await;
    assert_ne!(second, a);
    until("a new call for the same key", async || {
        fake.requests().len() >= 2
    })
    .await;
    assert_eq!(
        stored(&h, &run.session).await.bridge_waits[0]
            .request
            .as_str(),
        second.as_str().unwrap()
    );
    outcome(&h, &second, json!({"ref":OBJECT,"text":"second answer"})).await;
    until("the second answer", async || turns(&record).len() >= 3).await;
    assert!(turns(&record)[2].contains("second answer"));
    assert_eq!(fake.requests().len(), 2);
    assert!(fake.action_calls().is_empty());
    drop(runs);
    drop(launcher);
    h.stop().await;
}

async fn idle_wait(h: &mut Harness, fake: &Fake) -> (HostSessionId, Value) {
    let g = Gate::default();
    let (launcher, _) = resume(
        h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g.clone())]],
        }],
    )
    .await;
    let runs = launcher.launched();
    let run = &runs[0].0;
    let id = object(run).await;
    until("bridge accepted", async || !fake.requests().is_empty()).await;
    g.open();
    until("idle with one saved wait", async || {
        let rec = stored(h, &run.session).await;
        rec.state == SessionState::Idle && rec.bridge_waits.len() == 1
    })
    .await;
    (run.session.clone(), id)
}

#[tokio::test]
async fn a_completed_request_while_agents_were_off_resumes_once_with_its_result() {
    let (mut h, fake, _) = bridge_fixture().await;
    let (session, id) = idle_wait(&mut h, &fake).await;
    h.restart().await;
    outcome(&h, &id, json!({"ref":OBJECT,"text":"across restart"})).await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    assert!(turns(&record)[0].contains("across restart"));
    assert_eq!(launcher.launched().len(), 1);
    assert_eq!(fake.requests().len(), 1);
    assert!(stored(&h, &session).await.bridge_waits.is_empty());
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn expired_then_late_success_still_resumes_with_expiry() {
    let (mut h, fake, timer) = bridge_fixture().await;
    let (_, id) = idle_wait(&mut h, &fake).await;
    h.restart().await;
    timer.advance(std::time::Duration::from_secs(601));
    until("the request expires", async || {
        let key = serde_json::from_value(id.clone()).unwrap();
        h.daemon()
            .store()
            .call(move |s| s.request(&key))
            .await
            .unwrap()
            .unwrap()
            .state
            == armageddon_core::store::RequestState::Expired
    })
    .await;
    outcome(&h, &id, json!({"ref":OBJECT,"text":"too late"})).await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    let words = &turns(&record)[0];
    assert!(words.contains("expired") && !words.contains("too late"));
    assert_eq!(fake.requests().len(), 1);
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn final_invalid_result_refusal_and_expiry_each_resolve_once() {
    let (mut h, fake, timer) = bridge_fixture().await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    let runs = launcher.launched();
    let run = &runs[0].0;
    *fake.state.final_outcome.lock().unwrap() = Some(json!({
        "status":"completed","at":jiff::Timestamp::now().to_string(),"result":{"ref":"invalid secret"}
    }));
    object(run).await;
    until("invalid final", async || turns(&record).len() >= 2).await;
    assert!(turns(&record)[1].contains("Invalid bridge result"));
    assert!(!turns(&record)[1].contains("invalid secret"));
    *fake.state.final_outcome.lock().unwrap() = None;
    fake.state
        .refuse_requests
        .store(true, std::sync::atomic::Ordering::SeqCst);
    object(run).await;
    until("refusal", async || turns(&record).len() >= 3).await;
    assert!(turns(&record)[2].contains("not this one"));
    fake.state
        .refuse_requests
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let id = object(run).await;
    until("request on wire", async || fake.requests().len() >= 3).await;
    timer.advance(std::time::Duration::from_secs(601));
    until("the deadline", async || turns(&record).len() >= 4).await;
    assert!(turns(&record)[3].contains("expired"));
    outcome(&h, &id, json!({"ref":OBJECT,"text":"too late"})).await;
    assert_eq!(turns(&record).len(), 4);
    assert!(stored(&h, &run.session).await.bridge_waits.is_empty());
    drop(runs);
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn an_idle_pending_wait_survives_restart_without_resending() {
    let (mut h, fake, _) = bridge_fixture().await;
    let (session, id) = idle_wait(&mut h, &fake).await;
    let (launcher, record) = start_injected(&mut h, vec![working()]).await;
    let before = stored(&h, &session).await;
    assert_eq!(before.state, SessionState::Idle);
    assert_eq!(
        before.bridge_waits[0].request.as_str(),
        id.as_str().unwrap()
    );
    assert!(launcher.launched().is_empty());
    outcome(&h, &id, json!({"ref":OBJECT,"text":"after restart"})).await;
    until("saved wait answered", async || !turns(&record).is_empty()).await;
    assert!(turns(&record)[0].contains("after restart"));
    assert_eq!(launcher.launched().len(), 1);
    assert_eq!(fake.requests().len(), 1);
    assert!(stored(&h, &session).await.bridge_waits.is_empty());
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn search_returns_only_the_matching_event_refs() {
    let (mut h, fake, _) = bridge_fixture().await;
    let (launcher, record) = resume(&mut h, vec![working()]).await;
    let runs = launcher.launched();
    let run = &runs[0].0;
    let id = request(run, "search", json!({"query":"ship"})).await;
    until("a search on the bridge", async || {
        !fake.requests().is_empty()
    })
    .await;
    let batch: Vec<_> = (2..=102)
        .map(|n| {
            let mut result = common::event(n);
            result["request_id"] = id.clone();
            result
        })
        .collect();
    for part in batch.chunks(50) {
        push(&h, part).await;
    }
    outcome(&h, &id, Value::Null).await;
    until("search references", async || turns(&record).len() >= 2).await;
    let answer = &turns(&record)[1];
    assert!(
        answer.contains("slack:msg:D1:2.0") && answer.contains("b1"),
        "{answer}"
    );
    assert!(!answer.contains("message 2") && !answer.contains("slack:msg:D1:1.0"));
    assert_eq!(answer.matches("slack:msg:D1:").count(), 100);
    assert!(!answer.contains("slack:msg:D1:102.0"));
    assert!(answer.contains("\"more\":true"));
    drop(runs);
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn mcp_tools_mask_bridge_tokens_in_events_and_workstreams() {
    let token = armageddon_core::token::Token::generate().unwrap();
    let secret = token.expose().to_owned();
    let body_slice = secret
        .strip_prefix("armb_")
        .unwrap()
        .get(..12)
        .unwrap()
        .to_owned();

    let (mut h, _fake, _) = bridge_fixture().await;
    let mut app = h.app().await;
    let ws = app
        .ok(
            "workstreams.create",
            json!({"key": "ws-mask-1", "title": format!("Secret ws {secret}")}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.ok(
        "workstreams.note",
        json!({"id": ws, "text": format!("Note carrying {secret} here")}),
    )
    .await;
    drop(app);

    let mut ev = common::event(7);
    ev["title"] = json!(format!("Title {secret}"));
    // Put one token early and another straddling the 300-char excerpt boundary.
    let padded = format!("alpha {secret} {} {secret} omega", "z".repeat(240));
    ev["text"] = json!(padded);
    ev["actor"] = json!({
        "id": "u1",
        "name": format!("actor_{secret}"),
        "display_name": format!("Display {secret}")
    });
    ev["fields"] = json!({"note": format!("field {secret}")});
    push(&h, &[ev.clone()]).await;

    let (launcher, _record) = resume(&mut h, vec![working()]).await;
    let runs = launcher.launched();
    let run = &runs[0].0;

    let search = run
        .tools
        .events_search(
            &run.run,
            serde_json::from_value(json!({"query": "alpha"})).unwrap(),
        )
        .await
        .unwrap();
    let search_json = search.value().to_string();
    assert!(search_json.contains("armb_[redacted]"), "{search_json}");
    assert!(!search_json.contains(&secret), "{search_json}");
    assert!(!search_json.contains(&body_slice), "{search_json}");

    let get = run
        .tools
        .events_get(
            &run.run,
            serde_json::from_value(json!({"events": [{"bridge": "b1", "id": ev["id"]}]})).unwrap(),
        )
        .await
        .unwrap();
    let get_json = get.value().to_string();
    assert!(get_json.contains("armb_[redacted]"), "{get_json}");
    assert!(!get_json.contains(&secret), "{get_json}");
    assert!(!get_json.contains(&body_slice), "{get_json}");

    let ws_page = run
        .tools
        .workstream_get(
            &run.run,
            armageddon_agents::mcp::catalogue::WorkstreamGet { workstream: ws },
        )
        .await
        .unwrap();
    let ws_json = ws_page.value().to_string();
    assert!(ws_json.contains("armb_[redacted]"), "{ws_json}");
    assert!(!ws_json.contains(&secret), "{ws_json}");
    assert!(!ws_json.contains(&body_slice), "{ws_json}");

    drop(runs);
    drop(launcher);
    h.stop().await;
}

#[tokio::test]
async fn dynamic_mcp_tools_synthesized_from_live_hellos_and_follow_request_autonomy() {
    use armageddon_agents::PermissionAnswer;

    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["request_kinds"] = json!([
        {"kind": "test.ping"},
        {"kind": "search", "label": "Search", "description": "Search items"},
        {"kind": "x.export", "label": "Export", "description": "Export sensitive archive", "sensitive": true},
        {"kind": "object", "label": "Read an item", "description": "Fetch item"}
    ]);
    hello["action_kinds"] = json!([
        {"kind": "test.echo", "label": "Echo", "payload_schema": null, "preconditions": []},
        {
            "kind": "message.reply",
            "label": "Reply",
            "description": "Reply to a message",
            "payload_schema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
            "preconditions": []
        }
    ]);
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");

    // Default for all requests (including sensitive) is Always allow (`auto`).
    let autonomy = app.ok("autonomy.get", json!({})).await;
    assert_eq!(
        autonomy["requests"],
        json!([
            {"bridge": "b1", "kind": "search", "level": "auto"},
            {"bridge": "b1", "kind": "x.export", "level": "auto"},
            {"bridge": "b1", "kind": "object", "level": "auto"}
        ])
    );
    // Set `x.export` to Ask and `object` to Never; leave `search` at default Always allow.
    let rev = autonomy["revision"].as_str().unwrap().to_owned();
    let after_ask = app
        .ok(
            "autonomy.apply",
            json!({
                "revision": rev,
                "change": {"op": "set_request", "bridge": "b1", "kind": "x.export", "level": "ask"}
            }),
        )
        .await;
    let rev = after_ask["revision"].as_str().unwrap().to_owned();
    app.ok(
        "autonomy.apply",
        json!({
            "revision": rev,
            "change": {"op": "set_request", "bridge": "b1", "kind": "object", "level": "never"}
        }),
    )
    .await;
    drop(app);

    queue(&h, Role::Investigator).await;
    let (launcher, record) = resume(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![
                // Always allow dynamic read: pre-allowed automatically.
                Step::Ask {
                    tool_name: "mcp__armageddon__bridge_read__b1__search".into(),
                    input: json!({"params": {"query": "latency"}, "why": "Check recent errors"}),
                },
                // Never dynamic read: denied automatically without asking.
                Step::Ask {
                    tool_name: "mcp__armageddon__bridge_read__b1__object".into(),
                    input: json!({"params": {"ref": "b1:item:1"}, "why": "Read item"}),
                },
                // Ask dynamic read: surfaces a waiting ask.
                Step::Ask {
                    tool_name: "mcp__armageddon__bridge_read__b1__x_export".into(),
                    input: json!({"params": {}, "why": "Need archive export"}),
                },
            ]],
        }],
    )
    .await;

    let runs = launcher.launched();
    assert_eq!(runs.len(), 1);
    let tools = runs[0].0.tools.dynamic_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.mcp_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "bridge_read__b1__search",
            "bridge_read__b1__x_export",
            "bridge_read__b1__object",
            "bridge_propose__b1__message_reply",
        ]
    );
    assert!(!tools[0].sensitive);
    assert!(tools[1].sensitive);
    assert!(!tools[2].sensitive);
    assert!(!tools[3].sensitive);

    // Search was auto-allowed, object was denied automatically, and x.export is waiting for approval.
    until("search allowed and object denied", async || {
        let acts = record.actions();
        acts.iter()
            .any(|a| matches!(a, HostAction::Answered(_, PermissionAnswer::AllowOnce)))
            && acts
                .iter()
                .any(|a| matches!(a, HostAction::Answered(_, PermissionAnswer::Deny { .. })))
    })
    .await;
    let ask_id = waiting(&h).await;
    let core = CoreStore::new(h.daemon().store().clone());
    let row = core.ask_row(ask_id).await.unwrap().unwrap();
    assert!(row.needs_you);

    drop((runs, launcher));
    h.stop().await;
}
