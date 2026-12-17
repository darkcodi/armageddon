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
    push(&h, &[q.clone(), own, old, alert]).await;
    until("the burst's triage and the first turn", async || {
        cursor(&h).await == Some(5)
            && record
                .actions()
                .iter()
                .any(|a| matches!(a, HostAction::Sent(_)))
    })
    .await;
    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.prompt.contains("version 2?"));
    for n in [1, 3, 4, 5] {
        assert!(!calls[0].0.prompt.contains(&format!("version {n}?")));
    }
    let runs = launcher.launched();
    assert_eq!(runs.len(), 1);
    let run = &runs[0].0;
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
