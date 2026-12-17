//! Dana's fresh mention from fixtures/scenarios/slack.toml. Only the model
//! differs between the ordinary scripted test and the explicit live check.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::claude::{ClaudeInference, ClaudeRuntime};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
use armageddon_agents::probe::{self, ProbeConfig};
use armageddond::agents::{Config, Drivers, test_launcher};
use armageddond::timer::SystemTimer;
use serde_json::{Value, json};

use crate::harness::{E2e, Played, armctl};

const MESSAGE: &str = "slack:msg:C0123:1734259200.000100";
const THREAD: &str = "slack:msg:C0123:1734259000.000050";
const TEXT: &str = "@zzz can you look at PAY-42 before the release?";

type Env = Vec<(OsString, OsString)>;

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

#[tokio::test(flavor = "multi_thread")]
async fn dana_scripted() {
    let mut e = E2e::prepare(Arc::new(SystemTimer));
    let script = e.path("script.json");
    let log = e.path("log");
    let config = e.path("config");
    fs::create_dir(&config).unwrap();
    let mut env = environment(&e, config);
    env.push(("FAKE_CLAUDE_SCRIPT".into(), script.clone().into()));
    env.push(("FAKE_CLAUDE_LOG".into(), log.clone().into()));
    let draft = json!({"bridge":"slack","kind":"message.reply",
        "payload":{"in":MESSAGE,"text":"I'll take a look."},"why_now":"Dana asked.",
        "sources":[{"bridge":"slack","id":MESSAGE}]});
    let script_json = json!({
        "inference":[{"emit":{"type":"result","subtype":"success","is_error":false,
            "total_cost_usd":0.001,"structured_output":{"verdicts":[
                {"event":"e1","kind":"ask","needs_you":true,"playbook":"reply","why_now":"Dana asked."}
            ]}}}],
        "on_start":[{"emit":{"type":"system","subtype":"init","session_id":"$SESSION",
            "tools":["mcp__armageddon__propose_action"],"model":"claude-haiku",
            "mcp_servers":[{"name":"armageddon","status":"connected"}]}}],
        "turns":[[{"propose":draft},{"emit":{"type":"result","subtype":"success",
            "is_error":false,"total_cost_usd":0.001,"session_id":"$SESSION","result":"Drafted."}}]]
    });
    fs::write(script, script_json.to_string()).unwrap();
    let program = PathBuf::from(env!("CARGO_BIN_EXE_armctl-fake-claude"));
    let reply = check(&mut e, program, env, Duration::from_secs(45)).await;
    assert_eq!(reply["action"]["payload"], draft["payload"]);
    assert!(
        fs::read_to_string(log.join("stdin.txt"))
            .unwrap()
            .contains(TEXT)
    );
    assert!(
        fs::read_to_string(log.join("stdin.jsonl"))
            .unwrap()
            .contains(MESSAGE)
    );
    let settings = PathBuf::from(fs::read_to_string(log.join("checked")).unwrap());
    assert!(!settings.parent().unwrap().exists());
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
    check(&mut e, program, env, Duration::from_secs(240)).await;
}

async fn check(e: &mut E2e, program: PathBuf, env: Env, timeout: Duration) -> Value {
    let launcher = test_launcher(e.path("m"), armctl().into(), e.socket());
    e.boot_with_agents(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(
            ClaudeRuntime::new(&program, env.clone()),
            gov.clone(),
        )),
        inference: Arc::new(GovernedInference::new(
            ClaudeInference::new(program, env),
            gov,
        )),
        launcher,
    })))
    .await;
    let mut api = e.api().await;
    let bridge = Played::start();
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
    let event = json!({"id":MESSAGE,"kind":"message.mention","scope":"mentions","subject":THREAD,
        "occurred_at":jiff::Timestamp::now().to_string(),"mentions_me":true,
        "text":TEXT,"actor":{"id":"dana","name":"Dana"}});
    let mut inbox = e.api().await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;
    let (status, body) = e
        .push(token, "/v1/events", &json!({"events":[event]}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], 1);
    let draft = tokio::time::timeout(timeout, async {
        loop {
            let sessions = api.ok("agents.list", json!({})).await;
            let state = &sessions["sessions"][0]["state"]["state"];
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
                if state == "done" {
                    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
                    break Some(api.ok("proposals.get", json!({"id":row["id"]})).await);
                }
            }
            let _ = inbox.push(Duration::from_secs(1)).await;
        }
    })
    .await;
    drop((inbox, api));
    e.stop().await;
    let proposal = draft
        .expect("no pending draft before deadline")
        .expect("drafter failed");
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
    assert!(
        !bridge
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.starts_with("POST /v1/actions"))
    );
    let db = rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    for table in ["approvals", "actions", "action_calls"] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    proposal
}
