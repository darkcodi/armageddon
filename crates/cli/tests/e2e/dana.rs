//! Dana's fresh mention from fixtures/scenarios/slack.toml through the v0.3.0 flow:
//! Categorizer → Workstream Proposal → Approve → Lead → Propose Action → Approve → Execute.
//! Only the model and the Slack server are scripted; the real `armctl mcp` relay and hook run.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::claude::{ClaudeInference, ClaudeRuntime};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime, Governor};
use armageddon_agents::probe::{self, ProbeConfig};
use armageddon_proto::local_api::proposals::Proposal;
use armageddond::agents::{Config, Drivers, test_launcher};
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

use crate::harness::{Api, E2e, Played, armctl};
use crate::m4::{get, key_of};
use crate::relay::Relay;

mod permission;

const MESSAGE: &str = "slack:msg:C0123:1734259200.000100";
const THREAD: &str = "slack:msg:C0123:1734259000.000050";
const TEXT: &str = "@zzz can you look at PAY-42 before the release?";
const RECEIPT: &str = "slack:msg:C0123:1734260714.000300";

type Env = Vec<(OsString, OsString)>;

fn mention() -> Value {
    json!({"id":MESSAGE,"kind":"message.mention","scope":"mentions","subject":THREAD,
        "occurred_at":jiff::Timestamp::now().to_string(),"mentions_me":true,
        "text":TEXT,"actor":{"id":"dana","name":"Dana"}})
}

fn environment(e: &E2e, config: PathBuf) -> Env {
    let home = e.path("home");
    let tmp = e.path("tmp");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&tmp).unwrap();
    vec![
        ("HOME".into(), home.into()),
        ("TMPDIR".into(), tmp.into()),
        (
            "PATH".into(),
            "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin".into(),
        ),
        ("CLAUDE_CONFIG_DIR".into(), config.into()),
    ]
}

fn scripted(e: &E2e, steps: &Value) -> (PathBuf, Env) {
    let script = e.path("script.json");
    fs::write(&script, steps.to_string()).unwrap();
    let config = e.path("config");
    fs::create_dir(&config).unwrap();
    let mut env = environment(e, config);
    env.push(("FAKE_CLAUDE_SCRIPT".into(), script.into()));
    env.push(("FAKE_CLAUDE_LOG".into(), e.path("log").into()));
    (PathBuf::from(env!("CARGO_BIN_EXE_armctl-fake-claude")), env)
}

fn recorded_bridge() -> (Played, Relay) {
    let mut bridge = Played::start();
    let port = reqwest::Url::parse(&bridge.url).unwrap().port().unwrap();
    let calls = Relay::start(port);
    bridge.url = format!("http://127.0.0.1:{}", calls.port);
    (bridge, calls)
}

#[tokio::test(flavor = "multi_thread")]
async fn dana_scripted() {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let log = e.path("log");
    let draft = json!({"bridge":"slack","kind":"message.reply",
        "payload":{"in":MESSAGE,"text":"I'll take a look."},"why_now":"Dana asked.",
        "sources":[{"bridge":"slack","id":MESSAGE}]});
    let script_json = json!({
        "inference":[{"emit":{"type":"result","subtype":"success","is_error":false,
            "total_cost_usd":0.001,"structured_output":{"verdicts":[
                {
                    "event":"e1",
                    "action":"propose_workstream",
                    "workstream_ids":[],
                    "proposal_key":"new_1",
                    "proposal_title":"PAY-42 mention from Dana",
                    "proposal_goal":"Reply to Dana about PAY-42",
                    "proposal_priority":"high",
                    "proposal_folders":[],
                    "why":"Dana asked."
                }
            ]}}}],
        "on_start":[{"emit":{"type":"system","subtype":"init","session_id":"$SESSION",
            "tools":["mcp__armageddon__propose_action"],"model":"claude-haiku",
            "mcp_servers":[{"name":"armageddon","status":"connected"}]}}],
        "turns":[[{"propose":draft},{"emit":{"type":"result","subtype":"success",
            "is_error":false,"total_cost_usd":0.001,"session_id":"$SESSION","result":"Drafted."}}]]
    });
    let (program, env) = scripted(&e, &script_json);
    let (bridge, calls) = recorded_bridge();
    let (reply, ws_id) = check(&mut e, &bridge, program, env, Duration::from_secs(45)).await;
    assert_eq!(reply["action"]["payload"], draft["payload"]);
    assert!(
        fs::read_to_string(log.join("stdin.txt"))
            .unwrap()
            .contains(TEXT)
    );
    let lead_stdin = fs::read_to_string(log.join("stdin.jsonl")).unwrap();
    assert!(lead_stdin.contains(MESSAGE), "{lead_stdin}");
    assert!(lead_stdin.contains("<<<DATA "), "{lead_stdin}");
    let settings = PathBuf::from(fs::read_to_string(log.join("checked")).unwrap());
    assert!(!settings.parent().unwrap().exists());

    // No new intake or model on either restart. The app peer alone decides.
    e.boot().await;
    let mut app = e.api().await;
    // Event is linked to the approved workstream.
    let ev_list = app.ok("events.list", json!({"workstream_id": ws_id})).await;
    assert_eq!(ev_list["items"].as_array().unwrap().len(), 1);
    let id = reply["brief"]["id"].as_str().unwrap();
    let approved = review(&mut app, &e, &bridge, &calls, &reply).await;
    let key = key_of(&approved);
    e.until("activity", "Slack accepted the POST", async |api| {
        let detail = get(api, id).await;
        (detail["brief"]["state"]["step"] == "accepted").then_some(())
    })
    .await;

    let posts = calls.of("POST", "/v1/actions");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/v1/actions");
    let post = posts[0].json();
    assert_eq!(post["idempotency_key"], key);
    assert_eq!(post["kind"], "message.reply");
    assert_eq!(post["payload"], draft["payload"]);
    assert_eq!(post["preconditions"], reply["action"]["preconditions"]);
    assert_eq!(post["deadline"], approved["state"]["approval"]["deadline"]);

    // Played answers 202. Push the matching receipt as that bridge.
    let outcome = json!({
        "type": "action", "status": "succeeded", "idempotency_key": key,
        "at": jiff::Timestamp::now().to_string(), "receipt": {"ref": RECEIPT}
    });
    let (status, body) = e
        .push(
            &e.token("slack"),
            "/v1/outcomes",
            &json!({"outcomes":[outcome]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], 1);
    let sent = activity(&mut app, &ws_id, &approved).await;
    drop(app);
    e.restart().await;
    let mut app = e.api().await;
    // Replaying the original approval cannot reserve a second key.
    let replay = app.call("proposals.approve", approval(&reply)).await;
    assert_eq!(replay["error"]["code"], "conflict", "{replay}");
    assert_eq!(activity(&mut app, &ws_id, &approved).await, sent);
    assert_eq!(
        get(&mut app, id).await["action"]["payload"],
        draft["payload"]
    );
    drop(app);
    e.stop().await;
    assert_eq!(calls.of("POST", "/v1/actions").len(), 1);
    assert_eq!(action_posts(&bridge), 1);
    assert_eq!(
        crate::reply::answers(&e, &key),
        [("post".into(), Some("accepted".into()))]
    );
}

/// Recompute the hash over exactly what the app reviewed, including preconditions.
fn approval(detail: &Value) -> Value {
    let proposal: Proposal = serde_json::from_value(detail.clone()).unwrap();
    json!({
        "id": proposal.brief.id,
        "revision": detail["brief"]["what"]["revision"],
        "payload_hash": proposal.payload_hash().unwrap().unwrap()
    })
}

async fn review(app: &mut Api, e: &E2e, bridge: &Played, calls: &Relay, reply: &Value) -> Value {
    let id = reply["brief"]["id"].as_str().unwrap();
    let reviewed = get(app, id).await;
    assert_eq!(reviewed, *reply);
    assert_eq!(reviewed["brief"]["state"]["state"], "pending");
    assert_eq!(reviewed["brief"]["about"]["name"], "Dana");
    assert_eq!(reviewed["brief"]["why_now"], "Dana asked.");
    let params = approval(&reviewed);
    assert_eq!(params["payload_hash"], reviewed["action"]["payload_hash"]);

    // A well-formed hash of different text, for this same id and revision.
    let mut different = reviewed.clone();
    different["action"]["payload"]["text"] = json!("Different words.");
    let refused = app.call("proposals.approve", approval(&different)).await;
    assert_eq!(refused["error"]["code"], "conflict", "{refused}");
    assert_eq!(get(app, id).await, reviewed);
    assert!(calls.of("POST", "/v1/actions").is_empty());
    nothing_sent(e, bridge);

    let approved = app.ok("proposals.approve", params).await;
    assert_eq!(approved["id"], id);
    assert_eq!(approved["what"], reviewed["brief"]["what"]);
    assert_eq!(approved["state"]["approval"]["by"], "you");
    assert_eq!(
        approved["state"]["approval"]["revision"],
        reviewed["brief"]["what"]["revision"]
    );
    approved
}

async fn activity(app: &mut Api, ws_id: &str, approved: &Value) -> Value {
    let page = app
        .ok(
            "activity.list",
            json!({"workstream_id": ws_id, "limit": 50}),
        )
        .await;
    let mut actions = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["item"]["type"] == "action");
    let row = actions.next().expect("sent reply in Activity");
    assert!(actions.next().is_none());
    let proposal = &row["item"]["proposal"];
    assert_eq!(proposal["id"], approved["id"]);
    assert_eq!(proposal["what"], approved["what"]);
    let state = &proposal["state"];
    assert_eq!(state["state"], "sent");
    assert_eq!(state["approval"], approved["state"]["approval"]);
    assert_eq!(state["confirmed"], "bridge");
    assert_eq!(state["receipt"]["ref"], RECEIPT);
    row.clone()
}

fn live_paths(get: impl Fn(&str) -> Option<OsString>) -> Option<(PathBuf, PathBuf)> {
    if get("CI").is_some() || get("ARMAGEDDON_LIVE_DANA").as_deref()? != "1" {
        return None;
    }
    let program = PathBuf::from(get("ARMAGEDDON_DANA_CLAUDE")?);
    let config = PathBuf::from(get("ARMAGEDDON_DANA_CONFIG_DIR")?);
    (program.is_absolute() && config.is_absolute()).then_some((program, config))
}

#[test]
fn live_requires_all_three_explicit_inputs_outside_ci() {
    let mut values = std::collections::HashMap::from([
        ("ARMAGEDDON_LIVE_DANA", "1"),
        ("ARMAGEDDON_DANA_CLAUDE", "/test/claude"),
        ("ARMAGEDDON_DANA_CONFIG_DIR", "/test/profile"),
    ]);
    assert!(live_paths(|k| values.get(k).map(OsString::from)).is_some());
    for key in values.keys() {
        assert!(live_paths(|k| values.get(k).filter(|_| k != *key).map(OsString::from)).is_none());
    }
    values.insert("CI", "");
    assert!(live_paths(|k| values.get(k).map(OsString::from)).is_none());
    values.remove("CI");
    for key in [
        "ARMAGEDDON_DANA_CLAUDE",
        "ARMAGEDDON_DANA_CONFIG_DIR",
        "ARMAGEDDON_LIVE_DANA",
    ] {
        let saved = values.insert(key, "relative").unwrap();
        assert!(live_paths(|k| values.get(k).map(OsString::from)).is_none());
        values.insert(key, saved);
    }
}

/// Operator only, using an independent test sign-in. No discovery, no
/// inherited environment, no live bridge. The probe and model calls cost money.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires explicit opt-in, a dedicated Claude profile and a passing probe"]
async fn dana_live() {
    let (program, config) = live_paths(|k| std::env::var_os(k))
        .expect("requires opt-in and absolute test paths outside CI");
    assert!(program.is_file() && config.is_dir());
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let env = environment(&e, config);
    let mut cfg = ProbeConfig::new(
        program.clone(),
        env.clone(),
        e.path("probe"),
        vec![armctl().into(), "doctor".into(), "probe-stub".into()],
    );
    cfg.socket_root = e.path("tmp");
    assert!(
        probe::run(cfg).await.is_ok_and(|r| r.passed()),
        "full probe required"
    );
    check(
        &mut e,
        &Played::start(),
        program,
        env,
        Duration::from_secs(240),
    )
    .await;
}

async fn boot(e: &mut E2e, program: PathBuf, env: Env) {
    e.boot_with_agents(Config::Injected(drivers(e, program, env)))
        .await;
}

fn drivers(e: &E2e, program: PathBuf, env: Env) -> Box<dyn FnOnce(Governor) -> Drivers + Send> {
    let launcher = test_launcher(e.path("m"), armctl().into(), e.socket());
    Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(
            ClaudeRuntime::new(&program, env.clone()),
            gov.clone(),
        )),
        inference: Arc::new(GovernedInference::new(
            ClaudeInference::new(program, env),
            gov,
        )),
        launcher,
    })
}

async fn check(
    e: &mut E2e,
    bridge: &Played,
    program: PathBuf,
    env: Env,
    timeout: Duration,
) -> (Value, String) {
    boot(e, program, env).await;
    let mut api = e.api().await;
    api.ok(
        "bridges.register",
        json!({"id":"slack","name":"Slack",
        "mode":{"mode":"url","base_url":bridge.url}}),
    )
    .await;
    let token = api.ok("bridges.token", json!({"id":"slack"})).await;
    let token = token["token"].as_str().unwrap();
    let mut hello = bridge.hello();
    hello["action_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"message.reply","label":"Reply","preconditions":[]}));
    let (status, body) = e.push(token, "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        api.ok("autonomy.get", json!({})).await["kinds"],
        json!([{"bridge":"slack","kind":"message.reply","level":"ask"}])
    );
    let mut settings = api.ok("agents.settings_get", json!({})).await;
    settings["categorizer"]["timing"] = json!({
        "debounce_seconds": 1,
        "cooldown_seconds": 0,
        "fast_lane_cooldown_seconds": null
    });
    api.ok("agents.settings_put", json!({"settings": settings}))
        .await;
    // General guideline exists in v0.3.0; Categorizer never sees it.
    let gl = api
        .ok(
            "guidelines.create",
            json!({
                "scope": "general",
                "name": "Reply to questions",
                "text": "Draft a concise reply proposal.",
                "enabled": true
            }),
        )
        .await;
    assert!(gl["id"].as_str().unwrap().starts_with("gl_"));

    let mut home = e.api().await;
    home.ok("subscribe", json!({"topic":"home"})).await;
    let mut inbox = e.api().await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;

    let (status, body) = e
        .push(token, "/v1/events", &json!({"events":[mention()]}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], 1);

    // 1. Wait for Categorizer to propose a workstream (no Lead launched yet).
    let wsp_id = tokio::time::timeout(timeout, async {
        loop {
            let props = api.ok("workstream_proposals.list", json!({})).await;
            let list = props["proposals"].as_array().unwrap();
            if let Some(p) = list.first() {
                assert_eq!(list.len(), 1);
                break p["id"].as_str().unwrap().to_owned();
            }
            let _ = home.push(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("no workstream proposal before deadline");
    assert!(
        api.ok("agents.list", json!({})).await["sessions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "Lead must not launch before workstream proposal is approved"
    );

    // 2. Approve the workstream proposal -> binds Lead session & wakes it with Dana's event.
    let approved_ws = api
        .ok("workstream_proposals.approve", json!({"id": wsp_id}))
        .await;
    let ws_id = approved_ws["id"].as_str().unwrap().to_owned();
    let lead_id = approved_ws["lead_session"]
        .as_str()
        .expect("lead_session bound on approve")
        .to_owned();

    // 3. Wait for Lead to propose the reply and return to idle.
    let draft = tokio::time::timeout(timeout, async {
        loop {
            let lead = api.ok("agents.get", json!({"session": lead_id})).await;
            let state = &lead["head"]["state"]["state"];
            if state == "failed" {
                break None;
            }
            let page = api
                .ok("proposals.list", json!({"filter":"needs_you"}))
                .await;
            let rows = page["rows"].as_array().unwrap();
            if let Some(row) = rows.first() {
                assert_eq!(rows.len(), 1);
                assert_eq!(row["state"]["state"], "pending");
                assert_eq!(row["what"]["kind"], "message.reply");
                assert_eq!(row["what"]["bridge"], "slack");
                if state == "idle" || state == "done" {
                    break Some(api.ok("proposals.get", json!({"id":row["id"]})).await);
                }
            }
            let _ = inbox.push(Duration::from_secs(1)).await;
        }
    })
    .await;
    drop((home, inbox, api));
    e.stop().await;
    let proposal = draft
        .expect("no pending draft before deadline")
        .expect("lead failed");
    let action = &proposal["action"];
    assert_eq!(action["payload"]["in"], MESSAGE);
    assert!(
        action["payload"]["text"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    );
    assert!(
        action["packet"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["bridge"] == "slack" && s["ref"] == THREAD)
    );
    assert!(
        action["context"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|found| found["bridge"] == "slack" && found["event"]["id"] == MESSAGE)
    );
    nothing_sent(e, bridge);
    (proposal, ws_id)
}

fn action_posts(bridge: &Played) -> usize {
    bridge
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.starts_with("POST /v1/actions"))
        .count()
}

fn read_db(e: &E2e) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn nothing_sent(e: &E2e, bridge: &Played) {
    assert_eq!(action_posts(bridge), 0);
    let db = read_db(e);
    for table in ["approvals", "actions", "action_calls"] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}
