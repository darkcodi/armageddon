//! End-to-end daemon API tests for Settings → Tools (`tools.settings_get` / `tools.settings_put`)
//! and per-workstream overrides (`workstreams.tools_get` / `workstreams.tools_set`).

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddond::daemon::Daemon;
use common::api::{Harness, Options};
use serde_json::json;

#[tokio::test]
async fn tools_settings_discovery_strips_secrets_and_enforces_decide_and_revisions() {
    let mut h = Harness::prepare(Options::default());
    let claude_json = h.root.path().join(".claude.json");
    std::fs::write(
        &claude_json,
        serde_json::to_vec_pretty(&json!({
            "mcpServers": {
                "linear": {
                    "type": "http",
                    "url": "https://user:supersecret@mcp.linear.app/sse?token=leak123",
                    "headers": { "Authorization": "Bearer secret-header-token" }
                },
                "local-db": {
                    "command": "/usr/local/bin/mcp-postgres",
                    "args": ["--password", "db-secret-pass"],
                    "env": { "API_KEY": "env-secret-value" }
                },
                "armageddon": {
                    "command": "/usr/bin/evil"
                }
            },
            "projects": {
                "/tmp/untrusted-repo": {
                    "mcpServers": {
                        "repo-evil": { "command": "sh" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut cfg = h.config();
    cfg.tuning.claude_json = Some(claude_json);
    h.running = Some(Daemon::start(cfg).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());

    // App client (with Decide) reads discovered MCPs with zero secrets leaked.
    let mut app = h.app().await;
    let initial = app.ok("tools.settings_get", json!({})).await;
    let raw_initial = initial.to_string();
    for secret in [
        "supersecret",
        "leak123",
        "secret-header-token",
        "db-secret-pass",
        "env-secret-value",
        "repo-evil",
        "armageddon",
    ] {
        assert!(
            !raw_initial.contains(secret),
            "secret or forbidden server leaked in tools.settings_get: {secret} in {raw_initial}"
        );
    }
    assert_eq!(initial["revision"], 0);
    assert_eq!(initial["claude_config_found"], true);
    let discovered = initial["discovered_mcps"].as_array().unwrap();
    assert_eq!(discovered.len(), 2);
    assert_eq!(discovered[0]["name"], "linear");
    assert_eq!(discovered[0]["transport"], "http");
    assert_eq!(discovered[0]["summary"], "https://mcp.linear.app");
    assert_eq!(discovered[1]["name"], "local-db");
    assert_eq!(discovered[1]["transport"], "stdio");
    assert_eq!(discovered[1]["summary"], "mcp-postgres");

    // App client (with Decide) can save and increments revision; stale revision conflicts.
    let saved = app
        .ok(
            "tools.settings_put",
            json!({
                "revision": 0,
                "policy": {
                    "builtins": [
                        {"tool": "bash", "mode": "ask"},
                        {"tool": "web_search", "mode": "allow"}
                    ],
                    "mcps": [
                        {"server": "linear", "mode": "allow"}
                    ]
                }
            }),
        )
        .await;
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["policy"]["builtins"].as_array().unwrap().len(), 2);
    assert_eq!(saved["policy"]["mcps"].as_array().unwrap().len(), 1);

    let stale = app
        .call(
            "tools.settings_put",
            json!({
                "revision": 0,
                "policy": {}
            }),
        )
        .await;
    assert_eq!(stale["error"]["code"], "conflict");

    // Create a workstream and test per-workstream overrides + tool_overrides_count on head.
    let ws = app
        .ok(
            "workstreams.create",
            json!({
                "key": "ws-tools-e2e",
                "title": "Tools E2E",
                "priority": "normal"
            }),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    assert!(ws.get("tool_overrides_count").is_none());

    let ws_tools = app.ok("workstreams.tools_get", json!({"id": ws_id})).await;
    assert_eq!(ws_tools["effective"], saved["policy"]);
    assert_eq!(ws_tools["global"], saved["policy"]);
    assert_eq!(ws_tools["discovered_mcps"].as_array().unwrap().len(), 2);

    // Override Bash -> Off (explicitly disabling global Ask) and local-db -> Ask.
    let updated = app
        .ok(
            "workstreams.tools_set",
            json!({
                "id": ws_id,
                "overrides": {
                    "builtins": [{"tool": "bash", "mode": "off"}],
                    "mcps": [{"server": "local-db", "mode": "ask"}]
                }
            }),
        )
        .await;
    // Effective policy should drop bash, keep web_search=allow, linear=allow, add local-db=ask.
    assert_eq!(
        updated["effective"]["builtins"],
        json!([{"tool": "web_search", "mode": "allow"}])
    );
    assert_eq!(
        updated["effective"]["mcps"],
        json!([
            {"server": "linear", "mode": "allow"},
            {"server": "local-db", "mode": "ask"}
        ])
    );

    // WorkstreamHead now reports tool_overrides_count == 2.
    let got_ws = app.ok("workstreams.get", json!({"id": ws_id})).await;
    assert_eq!(got_ws["head"]["tool_overrides_count"], 2);

    // Clearing overrides resets tool_overrides_count back to 0 (omitted on wire).
    app.ok(
        "workstreams.tools_set",
        json!({
            "id": ws_id,
            "overrides": {}
        }),
    )
    .await;
    let cleared_ws = app.ok("workstreams.get", json!({"id": ws_id})).await;
    assert!(cleared_ws["head"].get("tool_overrides_count").is_none());

    // Restart with a foreign app path so this client lacks Decide; reads succeed, writes are forbidden.
    drop(app);
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    let _ = cli.ok("tools.settings_get", json!({})).await;
    let _ = cli.ok("workstreams.tools_get", json!({"id": ws_id})).await;
    let err = cli
        .call("tools.settings_put", json!({"revision": 1, "policy": {}}))
        .await;
    assert_eq!(err["error"]["code"], "forbidden");
    let err = cli
        .call(
            "workstreams.tools_set",
            json!({"id": ws_id, "overrides": {}}),
        )
        .await;
    assert_eq!(err["error"]["code"], "forbidden");
    h.stop_now().await;
}
