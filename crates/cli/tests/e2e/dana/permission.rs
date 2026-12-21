//! v0.3.0 Lead launch isolation check: when a workstream is created or relinked,
//! the persistent Lead launches with read-only built-in tools, `--setting-sources ""`,
//! `--permission-prompt-tool stdio`, and zero wildcard allow rules. Only the model
//! and the Slack server are scripted.

use super::*;
use crate::harness::{DEADLINE, register_url_at};

fn check_lead_launch_args(e: &E2e) {
    let args: Vec<String> =
        serde_json::from_slice(&fs::read(e.path("log/argv.json")).unwrap()).unwrap();
    let value = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
    assert_eq!(value("--permission-prompt-tool"), "stdio");
    assert_eq!(value("--tools"), "Read,Grep,Glob");
    assert_eq!(value("--setting-sources"), "");
    let settings: Value = serde_json::from_slice(&fs::read(value("--settings")).unwrap()).unwrap();
    let allow = settings["permissions"]["allow"].as_array().unwrap();
    assert!(
        allow.iter().all(|rule| {
            let s = rule.as_str().unwrap();
            !s.contains('*') && s.starts_with("mcp__armageddon__")
        }),
        "{allow:?}"
    );
    assert!(
        allow.iter().any(|r| r == "mcp__armageddon__propose_action"),
        "{allow:?}"
    );
    assert!(
        allow.iter().any(|r| r == "mcp__armageddon__spawn_subagent"),
        "{allow:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lead_launches_read_only_with_strict_settings_and_no_wildcards() {
    let mut e = E2e::start().await;
    let (bridge, calls) = recorded_bridge();
    let mut app = e.api().await;
    let token = register_url_at(&mut app, "slack", calls.port).await;
    let mut hello = bridge.hello();
    hello["action_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"message.reply","label":"Reply","preconditions":[]}));
    assert_eq!(e.push(&token, "/v1/hello", &hello).await.0, 200);
    assert_eq!(
        e.push(&token, "/v1/events", &json!({"events":[mention()]}))
            .await
            .0,
        200
    );
    drop(app);
    e.stop().await;

    let script = json!({
        "on_start":[{"emit":{"type":"system","subtype":"init","session_id":"$SESSION",
            "tools":["Read","Grep","Glob","mcp__armageddon__propose_action"],"model":"claude-haiku",
            "mcp_servers":[{"name":"armageddon","status":"connected"}]}}],
        "turns":[["hang"]]
    });
    let (program, env) = scripted(&e, &script);
    boot(&mut e, program, env).await;
    let mut app = e.api().await;

    // 0-event workstream create binds a sleeping Lead (no process launched).
    let ws = app
        .ok(
            "workstreams.create",
            json!({
                "key": "ws-perm-1",
                "title": "PAY-42 triage",
                "priority": "normal",
                "links": [],
                "folders": []
            }),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();
    assert!(!e.path("log/argv.json").exists(), "Lead must stay asleep");

    // Relink Dana's event to the workstream -> wakes Lead with strict read-only launch args.
    app.ok(
        "events.relink",
        json!({"bridge":"slack","event_id":MESSAGE,"workstream_ids":[ws_id]}),
    )
    .await;

    let view = tokio::time::timeout(DEADLINE, async {
        loop {
            let v = app.ok("agents.get", json!({"session":lead_id})).await;
            let state = &v["head"]["state"]["state"];
            assert_ne!(state, "failed", "{v}");
            if e.path("log/argv.json").exists() {
                break v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Lead did not launch");
    assert_eq!(view["head"]["kind"], "lead");
    assert_eq!(view["head"]["id"], lead_id);
    check_lead_launch_args(&e);
    let args: Vec<String> =
        serde_json::from_slice(&fs::read(e.path("log/argv.json")).unwrap()).unwrap();
    let settings = PathBuf::from(&args[args.iter().position(|a| a == "--settings").unwrap() + 1]);
    drop(app);
    e.stop().await;
    assert!(
        !settings.parent().unwrap().exists(),
        "temp settings dir cleaned up"
    );
    nothing_sent(&e, &bridge);
}
