//! An explicit investigation through the stdio permission protocol and the
//! actual armctl MCP child. Only the model and the Slack server are scripted.

use super::*;
use crate::harness::{DEADLINE, register_url_at};

const TOOL: &str = "mcp__armageddon__bridge_request";
const FIRST: &str = "slack:msg:C0123:1734260714.000401";
const LAST: &str = "slack:msg:C0123:1734260714.000402";

fn search(query: &str) -> Value {
    json!({
        "bridge":"slack", "kind":"search", "why":"Check the release.",
        "params":{"query":query, "scope":"mentions", "limit":5}
    })
}

fn step(id: &str, expect: &str, input: &Value) -> Value {
    json!({"search":{"id":id, "expect":expect, "input":input}})
}

async fn push(e: &E2e, path: &str, body: &Value) {
    let (status, answer) = e.push(&e.token("slack"), path, body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["accepted"], 1, "{answer}");
}

fn requests(calls: &Relay) -> Vec<Value> {
    calls
        .of("POST", "/v1/requests")
        .iter()
        .map(|s| s.json())
        .filter(|r| r["kind"] == "search")
        .collect()
}

// Also catch a request already queued in the writer before the HTTP call.
fn only_default(e: &E2e, calls: &Relay) {
    let n: i64 = read_db(e)
        .query_row(
            "SELECT count(*) FROM requests WHERE kind='search'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(requests(calls).len(), 1);
}

// The fake asks explicitly. Check the real launch also routes this tool
// through the host so changing the bridge setting can take effect.
fn check_permission_mode(e: &E2e) {
    let args: Vec<String> =
        serde_json::from_slice(&fs::read(e.path("log/argv.json")).unwrap()).unwrap();
    let value = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
    assert_eq!(value("--permission-prompt-tool"), "stdio");
    assert_eq!(value("--tools"), "");
    let settings: Value = serde_json::from_slice(&fs::read(value("--settings")).unwrap()).unwrap();
    let allow = settings["permissions"]["allow"].as_array().unwrap();
    assert!(
        allow
            .iter()
            .all(|rule| rule != TOOL && !rule.as_str().unwrap().contains('*'))
    );
}

async fn dispatched(e: &E2e, session: &str, calls: &Relay, n: usize, input: &Value) -> Value {
    let posts = e
        .until(
            &format!("agent:{session}"),
            "search dispatched",
            async |api| {
                let view = api.ok("agents.get", json!({"session":session})).await;
                let state = &view["head"]["state"]["state"];
                assert_ne!(state, "failed", "{view}");
                assert_ne!(state, "needs_you", "unexpected permission");
                let posts = requests(calls);
                (posts.len() >= n).then_some(posts)
            },
        )
        .await;
    assert_eq!(posts.len(), n);
    let request = &posts[n - 1];
    assert_eq!(request["params"], input["params"]);
    assert!(request["request_id"].is_string());
    request["request_id"].clone()
}

async fn complete(e: &E2e, request: &Value, id: &str) {
    // The Investigator gets only the matching ref. This prior post of ours
    // cannot start another triage call.
    let event = json!({
        "id":id, "request_id":request, "kind":"message.dm", "scope":"dms",
        "subject":THREAD, "occurred_at":jiff::Timestamp::now().to_string(),
        "text":"private search body", "actor":{"id":"me","name":"Me","is_me":true}
    });
    push(e, "/v1/events", &json!({"events":[event]})).await;
    let outcome = json!({"outcomes":[{
        "type":"request","request_id":request, "status":"completed", "events":1,
        "at":jiff::Timestamp::now().to_string()
    }]});
    push(e, "/v1/outcomes", &outcome).await;
    push(e, "/v1/outcomes", &outcome).await;
}

async fn waiting(e: &E2e, inbox: &mut Api, session: &str, input: &Value) -> Value {
    let ask = tokio::time::timeout(DEADLINE, async {
        loop {
            let p = inbox.push(DEADLINE).await.expect("Inbox push");
            if p["data"]["change"] == "ask" {
                break p["data"]["ask"].clone();
            }
        }
    })
    .await
    .expect("search in Inbox");
    assert_eq!(ask["session"], session);
    assert_eq!(ask["role"], "investigator");
    assert_eq!(ask["state"]["state"], "waiting");
    let what = &ask["what"];
    assert_eq!(what["ask"], "permission");
    assert_eq!(what["tool"]["text"], TOOL);
    let call = &what["call"];
    assert_eq!(call["call"], "bridge");
    assert_eq!(call["bridge"], input["bridge"]);
    assert_eq!(call["kind"], "search");
    assert_eq!(call["why"]["text"], input["why"]);
    let params: Value = serde_json::from_str(call["params"].as_str().unwrap()).unwrap();
    assert_eq!(params, input["params"]);

    let mut app = e.api().await;
    let view = app.ok("agents.get", json!({"session":session})).await;
    let state = &view["head"]["state"];
    assert_eq!(state["state"], "needs_you");
    assert_eq!(state["ask"]["id"], ask["id"]);
    assert_eq!(state["ask"]["what"], *what);
    let lookup = json!({"session":session,"ask":ask["id"]});
    assert_eq!(app.ok("agents.waiting", lookup).await, ask);
    let snapshot = app.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(snapshot["snapshot"]["asks"], json!([ask]));
    ask["id"].clone()
}

fn check_stdin(e: &E2e) {
    let log = fs::read_to_string(e.path("log/stdin.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let decisions: Vec<_> = lines
        .iter()
        .filter(|v| v["type"] == "control_response")
        .map(|v| {
            let r = &v["response"];
            (
                r["request_id"].as_str().unwrap(),
                r["response"]["behavior"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        decisions,
        [("default", "allow"), ("refused", "deny"), ("once", "allow")]
    );
    let turns: Vec<_> = lines
        .iter()
        .filter(|v| v["type"] == "user")
        .map(|v| v["message"]["content"].as_str().unwrap())
        .collect();
    assert_eq!(turns.len(), 3);
    assert!(turns[0].contains(TEXT));
    let begin = turns[0]
        .lines()
        .find(|s| s.starts_with("<<<DATA "))
        .unwrap();
    for (turn, id) in [(turns[1], FIRST), (turns[2], LAST)] {
        let mut data = turn.lines().skip_while(|l| *l != begin);
        assert_eq!(data.next(), Some(begin));
        let payload: Value = serde_json::from_str(data.next().unwrap()).unwrap();
        assert_eq!(
            payload,
            json!({
                "request":{"bridge":"slack","kind":"search"},
                "answer":{"events":[{"bridge":"slack","id":id}],"more":false}
            })
        );
        assert_eq!(log.matches(id).count(), 1);
    }
    assert!(!log.contains("private search body"));
}

#[tokio::test(flavor = "multi_thread")]
async fn investigator_search_is_preallowed_then_held_for_the_app() {
    let mut e = E2e::start().await;
    let (bridge, calls) = recorded_bridge();
    let mut app = e.api().await;
    let token = register_url_at(&mut app, "slack", calls.port).await;
    let mut hello = bridge.hello();
    hello["request_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"search"}));
    assert_eq!(e.push(&token, "/v1/hello", &hello).await.0, 200);
    // Seed the archive before intake starts. Only agents.investigate opens a session.
    push(&e, "/v1/events", &json!({"events":[mention()]})).await;
    drop(app);
    e.stop().await;

    let default = search("PAY-42");
    let refused = search("PAY-42 refused");
    let once = search("PAY-42 release");
    // Finish each turn once the next one is in hand. The host closes stdin
    // after the last outstanding turn, so all three use the same process.
    let done = json!({"emit":{"type":"result","subtype":"success","is_error":false,
        "session_id":"$SESSION","total_cost_usd":0.001,"result":"Checked."}});
    let script = json!({
        "on_start":[{"emit":{"type":"system","subtype":"init","session_id":"$SESSION",
            "tools":[TOOL],"model":"claude-haiku",
            "mcp_servers":[{"name":"armageddon","status":"connected"}]}}],
        "turns":[
            [step("default","allow",&default)],
            [done,step("refused","deny",&refused),step("once","allow",&once)],
            [done,done]
        ]
    });
    let (program, env) = scripted(&e, &script);
    boot(&mut e, program, env).await;
    let mut app = e.api().await;
    let mut inbox = e.api().await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;
    let head = app
        .ok(
            "agents.investigate",
            json!({"on":{"on":"event","bridge":"slack","id":MESSAGE}}),
        )
        .await;
    assert_eq!(head["role"], "investigator");
    let session = head["id"].as_str().unwrap();
    let first = dispatched(&e, session, &calls, 1, &default).await;
    check_permission_mode(&e);
    let pid = fs::read_to_string(e.path("log/pid")).unwrap();
    let autonomy = app.ok("autonomy.get", json!({})).await;
    app.ok(
        "autonomy.apply",
        json!({
            "revision": autonomy["revision"],
            "change": {"op": "set_request", "bridge": "slack", "kind": "search", "level": "ask"}
        }),
    )
    .await;
    complete(&e, &first, FIRST).await;

    let denied = waiting(&e, &mut inbox, session, &refused).await;
    only_default(&e, &calls);
    app.ok(
        "agents.answer_permission",
        json!({"ask":denied,"choice":{"choice":"deny"}}),
    )
    .await;
    let allowed = waiting(&e, &mut inbox, session, &once).await;
    assert_ne!(denied, allowed);
    only_default(&e, &calls);
    app.ok(
        "agents.answer_permission",
        json!({"ask":allowed,"choice":{"choice":"allow_once"}}),
    )
    .await;
    let second = dispatched(&e, session, &calls, 2, &once).await;
    assert_ne!(first, second);
    complete(&e, &second, LAST).await;
    let view = e
        .until(
            &format!("agent:{session}"),
            "Investigator rested",
            async |api| {
                let view = api.ok("agents.get", json!({"session":session})).await;
                let state = &view["head"]["state"]["state"];
                assert_ne!(state, "failed", "{view}");
                (state == "idle").then_some(view)
            },
        )
        .await;
    assert_eq!(view["head"]["id"], session);
    let agents = app.ok("subscribe", json!({"topic":"agents"})).await;
    assert_eq!(agents["snapshot"]["current"], json!([view["head"]]));
    assert!(agents["snapshot"]["earlier"].is_null());
    drop((app, inbox));
    e.stop().await;
    assert_eq!(fs::read_to_string(e.path("log/pid")).unwrap(), pid);
    assert_eq!(requests(&calls).len(), 2);
    check_stdin(&e);
    nothing_sent(&e, &bridge);
}
