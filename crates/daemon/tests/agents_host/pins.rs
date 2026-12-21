//! An Investigator's pins (M9-pins-tool): `pin_set` through the daemon's tools on the real
//! store, and the person's presses told to the pin's own session once, across a restart.
use std::time::Duration;

use super::*;
use armageddon_agents::AgentEvent;
use armageddon_agents::mcp::catalogue::PinSet;
use armageddon_agents::mcp::result::{DATA_NOTE, PERSON_NOTE};
use armageddon_proto::local_api::pins::PressPin;
use common::api::Client;

/// A daemon with a bridge and two events, its agents started on `scripts`.
async fn fixture(scripts: Vec<Script>) -> (Harness, Arc<FakeLauncher>, Record) {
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
    push(&h, &[common::event(1), common::event(2)]).await;
    drop(app);
    let (launcher, record) = start_injected(&mut h, scripts).await;
    (h, launcher, record)
}

/// A workstream Lead for event `n`, woken via a user message so its run is under way.
async fn investigate(app: &mut Client, n: u32) -> Value {
    let ws = app
        .ok(
            "workstreams.create",
            json!({
                "key": format!("pin-ws-{n}"),
                "title": format!("Pin WS {n}"),
                "priority": "normal",
                "links": [],
                "folders": []
            }),
        )
        .await;
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();
    app.ok(
        "agents.message",
        json!({"session": lead_id, "text": format!("Work on event {n}")}),
    )
    .await;
    app.ok("agents.get", json!({"session": lead_id})).await["head"].clone()
}

/// "Deploy pay/api?": a choice, a row of buttons, a checklist and a field.
fn deploy(title: &str) -> Value {
    json!({"key": "deploy", "title": title, "blocks": [
        {"block": "choice", "id": "go", "question": "Deploy now?", "choices": ["Yes", "Later"]},
        {"block": "buttons", "id": "plan", "buttons": [
            {"id": "changes", "label": "Ask for changes"},
            {"id": "approve", "label": "Approve", "primary": true}]},
        {"block": "checklist", "id": "todo", "items": [{"id": "notes", "text": "Release notes"}]},
        {"block": "input", "id": "note", "placeholder": "Note", "button": "Send"}]})
}

async fn pin_set(run: &LaunchFor, args: &Value) -> Result<Value, ToolError> {
    let key = CallKey::of(&run.run, McpTool::PinSet, args).unwrap();
    let set: PinSet = serde_json::from_value(args.clone()).unwrap();
    run.tools.pin_set(&run.run, key, set).await.map(|done| {
        assert_eq!(done.words, DoneWords::Pinned);
        done.data.value().clone()
    })
}

fn refused(r: Result<Value, ToolError>) -> Value {
    match r {
        Err(ToolError::Refused(words)) => words.value().clone(),
        other => panic!("not refused: {other:?}"),
    }
}

/// The problem a refusal names: its field and its words.
fn invalid(r: Result<Value, ToolError>) -> (String, String) {
    match r {
        Err(ToolError::Invalid(e)) => {
            let e = e.value();
            assert_eq!(e["code"], "invalid_params", "{e}");
            (
                e["path"].as_str().unwrap_or_default().to_owned(),
                e["message"].as_str().unwrap().to_owned(),
            )
        }
        other => panic!("not invalid: {other:?}"),
    }
}

async fn pins(app: &mut Client) -> Vec<Value> {
    app.ok("pins.list", json!({})).await["pins"]
        .as_array()
        .unwrap()
        .clone()
}

async fn kept(h: &Harness, session: &HostSessionId) -> usize {
    let id = session.clone();
    h.daemon()
        .store()
        .call(move |s| s.presses_for(&id))
        .await
        .unwrap()
        .len()
}

/// The turns sent that hold `words`.
fn told(record: &Record, words: &str) -> usize {
    turns(record).iter().filter(|t| t.contains(words)).count()
}

/// "Release notes" ticked in the store alone, at `version`: kept, and nothing wakes the
/// deliverer.
async fn tick(h: &Harness, pin: &armageddon_proto::local_api::PinId, version: u32) {
    let p = PressPin {
        pin: pin.clone(),
        version,
        block: "todo".try_into().unwrap(),
        press: serde_json::from_value(json!({"press": "tick", "item": "notes", "done": true}))
            .unwrap(),
    };
    h.daemon()
        .store()
        .call(move |s| Ok(s.press_pin(&p, jiff::Timestamp::now())))
        .await
        .unwrap()
        .unwrap();
}

/// Session `n`, a stand-in investigator at work: it holds pins, nothing runs it.
fn raw_session(h: &Harness, n: u32) -> armageddon_proto::local_api::SessionId {
    let id =
        armageddon_proto::local_api::SessionId::try_from(format!("ses_{n:026}").as_str()).unwrap();
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .execute(
            "INSERT INTO agent_sessions (id, kind, capability, cwd, claude_session_id, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, 'subagent', 'read_only', '', ?1, '', '{\"state\":\"working\"}', 'working', 0,
               0, '{}')",
            [id.as_str()],
        )
        .unwrap();
    id
}

#[tokio::test]
async fn pin_set_sets_the_runs_own_pin_once_a_key_and_each_refusal_names_its_field() {
    let call = Step::Emit(AgentEvent::ToolCall {
        id: "toolu_1".into(),
        name: McpTool::PinSet.rule(),
        input: deploy("Deploy pay/api?"),
    });
    let (mut h, launcher, record) = fixture(vec![Script {
        on_start: vec![],
        turns: vec![vec![call, Step::Hang]],
    }])
    .await;
    let mut app = h.app().await;
    let head = investigate(&mut app, 1).await;
    until("the first turn", async || !turns(&record).is_empty()).await;
    let run = launcher.launched().remove(0).0;

    let done = pin_set(&run, &deploy("Deploy pay/api?")).await.unwrap();
    assert_eq!(done["version"], 1, "{done}");
    let shown = pins(&mut app).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["id"], done["pin"]);
    assert_eq!(
        shown[0]["by"],
        json!({"by": "agent", "kind": "lead",
        "session": head["id"]})
    );
    assert_eq!(shown[0]["waits_on_you"], true);
    // The same call is the same pin, set once; another is its next version.
    assert_eq!(
        pin_set(&run, &deploy("Deploy pay/api?")).await.unwrap(),
        done
    );
    assert_eq!(pins(&mut app).await[0]["version"], 1);
    let again = pin_set(&run, &deploy("Deploy pay/api now?")).await.unwrap();
    assert_eq!(
        (&again["pin"], &again["version"]),
        (&done["pin"], &json!(2))
    );

    // A pin past its bounds: core's problems, each at its field.
    let mut long = deploy("t");
    long["title"] = json!("t".repeat(81));
    assert_eq!(invalid(pin_set(&run, &long).await).0, "title");
    let cell = json!({"text": "c".repeat(200)});
    let table = json!({"block": "table", "columns": vec![json!({"label": "C"}); 6],
        "rows": vec![Value::Array(vec![cell; 6]); 50]});
    let mut big = deploy("Big");
    big["blocks"] = json!([table.clone(), table]);
    let (at, words) = invalid(pin_set(&run, &big).await);
    assert_eq!(at, "blocks");
    assert!(words.contains("bytes in all; at most 65536"), "{words}");
    let mut elsewhere = deploy("Elsewhere");
    elsewhere["workstream"] = json!("ws_01JFP0000000000000000000ZZ");
    assert_eq!(
        invalid(pin_set(&run, &elsewhere).await),
        ("workstream".into(), "No such workstream.".into())
    );
    // A 5th pin of the session, and a pin the person unpinned.
    for key in ["b", "c", "d"] {
        let mut pin = deploy("More");
        pin["key"] = json!(key);
        pin_set(&run, &pin).await.unwrap();
    }
    let mut fifth = deploy("Fifth");
    fifth["key"] = json!("e");
    let (at, words) = invalid(pin_set(&run, &fifth).await);
    assert_eq!(at, "key");
    assert!(words.contains("already shows 4 pins"), "{words}");
    app.ok("pins.unpin", json!({"pin": done["pin"]})).await;
    let (at, words) = invalid(pin_set(&run, &deploy("Back again")).await);
    assert_eq!(at, "key");
    assert!(words.contains("unpinned"), "{words}");

    // The page is full: 28 agents' pins at work, none resting to make room. Its own pin set
    // again takes no more.
    for n in 1..=7 {
        let other = raw_session(&h, n);
        let keys: &[&str] = if n == 7 {
            &["a"]
        } else {
            &["a", "b", "c", "d"]
        };
        for key in keys {
            let mut pin = deploy("Elsewhere");
            pin["key"] = json!(key);
            let set = serde_json::from_value(pin).unwrap();
            h.daemon()
                .executor()
                .set_pin(other.clone(), set)
                .await
                .unwrap();
        }
    }
    assert_eq!(pins(&mut app).await.len(), 28);
    let mut full = deploy("Too many");
    full["key"] = json!("f");
    assert_eq!(
        refused(pin_set(&run, &full).await),
        json!("The Pins page is full: the person can unpin one.")
    );
    let mut b = deploy("Changed");
    b["key"] = json!("b");
    assert_eq!(pin_set(&run, &b).await.unwrap()["version"], 2);

    // The transcript names the call.
    let view = app.ok("agents.get", json!({"session": head["id"]})).await;
    let calls: Vec<_> = view["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["what"]["call"]["tool"] == "pin_set")
        .collect();
    assert_eq!(calls.len(), 1, "{view}");

    // A session that has ended sets no pin: its run is closed, as every tool finds.
    app.ok("agents.stop", json!({"session": head["id"]})).await;
    until("stopped", async || {
        stored(&h, &run.session).await.ended_at.is_some()
    })
    .await;
    let mut late = deploy("Late");
    late["key"] = json!("late");
    assert!(matches!(
        pin_set(&run, &late).await,
        Err(ToolError::Unavailable)
    ));
    drop((app, launcher));
    h.stop().await;
}

/// Each press reaches the pin's own session as the person speaking about the agent's pin, once:
/// in the run under way as its next message, and to a session at rest as the turn it runs again
/// with. Only after the session took it is it deleted, and another session is told nothing.
#[tokio::test]
async fn a_press_is_told_once_to_the_pins_own_session_and_deleted_after() {
    let hang = || Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    };
    let gate = Gate::default();
    let rests = Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone())]],
    };
    let (mut h, launcher, record) = fixture(vec![hang(), hang(), rests, hang()]).await;
    let mut app = h.app().await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["subagent"]["at_once"] = json!(3);
    app.ok("agents.settings_put", json!({"settings": settings}))
        .await;
    let a = investigate(&mut app, 1).await;
    until("a's run", async || launcher.launched().len() == 1).await;
    let b = investigate(&mut app, 2).await;
    until("b's run", async || launcher.launched().len() == 2).await;
    let runs = launcher.launched();
    let (run, other) = (runs[0].0.clone(), runs[1].0.clone());
    assert_eq!(
        (json!(run.session), json!(other.session)),
        (a["id"].clone(), b["id"].clone())
    );
    let done = pin_set(&run, &deploy("Deploy pay/api?")).await.unwrap();
    let pin = done["pin"].as_str().unwrap().to_owned();
    let press = async |app: &mut Client, pin: &str, version: u32, block: &str, press: Value| {
        app.ok(
            "pins.press",
            json!({"pin": pin, "version": version, "block": block,
            "press": press}),
        )
        .await;
    };

    // At work: the run's next message, each kind in the person's words.
    let chose = "The person chose \"Later\" for \"Deploy now?\" on your pin \"Deploy pay/api?\".";
    press(
        &mut app,
        &pin,
        1,
        "go",
        json!({"press": "choose", "index": 1}),
    )
    .await;
    until("the choice told", async || told(&record, chose) == 1).await;
    until("the choice deleted", async || {
        kept(&h, &run.session).await == 0
    })
    .await;
    let turn = turns(&record)
        .into_iter()
        .find(|t| t.contains(chose))
        .unwrap();
    let nonce = stored(&h, &run.session)
        .await
        .setup
        .nonce
        .unwrap()
        .to_string();
    assert!(turn.contains(&nonce) && turn.contains(DATA_NOTE), "{turn}");
    assert!(
        turn.contains(r#""press":"choose""#) && turn.contains(r#""index":1"#),
        "{turn}"
    );
    let wrote = "The person wrote on your pin \"Deploy pay/api?\":";
    for (version, block, what, words) in [
        (
            2,
            "plan",
            json!({"press": "button", "id": "approve"}),
            "The person pressed \"Approve\" on your pin \"Deploy pay/api?\".",
        ),
        (
            3,
            "todo",
            json!({"press": "tick", "item": "notes", "done": true}),
            "The person ticked \"Release notes\" on your pin \"Deploy pay/api?\".",
        ),
        (
            4,
            "todo",
            json!({"press": "tick", "item": "notes", "done": false}),
            "The person unticked \"Release notes\" on your pin \"Deploy pay/api?\".",
        ),
        (
            5,
            "note",
            json!({"press": "input", "text": "Hold until Thursday"}),
            wrote,
        ),
    ] {
        press(&mut app, &pin, version, block, what).await;
        until(words, async || told(&record, words) == 1).await;
    }
    let turn = turns(&record)
        .into_iter()
        .find(|t| t.contains(wrote))
        .unwrap();
    assert!(
        turn.contains(PERSON_NOTE) && turn.contains("Hold until Thursday"),
        "{turn}"
    );
    until("all deleted", async || kept(&h, &run.session).await == 0).await;
    assert_eq!(stored(&h, &other.session).await.pressed_through, None);
    assert_eq!(told(&record, chose), 1);

    // At rest: it runs again, resumed, with the press as its turn.
    let c = investigate(&mut app, 3).await;
    until("c's run", async || launcher.launched().len() == 3).await;
    let rested = launcher.launched()[2].0.clone();
    assert_eq!(json!(rested.session), c["id"]);
    let theirs = pin_set(&rested, &deploy("Rested")).await.unwrap();
    let theirs = theirs["pin"].as_str().unwrap().to_owned();
    gate.open();
    until("c at rest", async || {
        stored(&h, &rested.session).await.state == SessionState::Idle
    })
    .await;
    press(
        &mut app,
        &theirs,
        1,
        "plan",
        json!({"press": "button", "id": "changes"}),
    )
    .await;
    let asked = "The person pressed \"Ask for changes\" on your pin \"Rested\".";
    until("run again with it", async || told(&record, asked) == 1).await;
    until("deleted", async || kept(&h, &rested.session).await == 0).await;
    let again = launcher.launched();
    assert_eq!(again.len(), 4);
    assert_eq!(again[3].0.session, rested.session);
    // Nothing to the others.
    assert_eq!(stored(&h, &other.session).await.pressed_through, None);
    assert_eq!(told(&record, "on your pin"), 6, "{:?}", turns(&record));
    drop((app, launcher));
    h.stop().await;
}

/// Kept and untold when the daemon stops, a press is told once after the restart; one the
/// session took before the restart is only deleted; and untold presses for a session that ends
/// on restart are deleted at once (never told) while another session's press is still told.
#[tokio::test]
async fn a_restart_tells_what_wasnt_told_once_and_nothing_twice() {
    let (mut h, launcher, record) = fixture(vec![Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }])
    .await;
    let mut app = h.app().await;
    let a = investigate(&mut app, 1).await;
    until("the first turn", async || !turns(&record).is_empty()).await;
    let run = launcher.launched().remove(0).0;
    assert_eq!(json!(run.session), a["id"]);
    let done = pin_set(&run, &deploy("Deploy pay/api?")).await.unwrap();
    let pin: armageddon_proto::local_api::PinId =
        serde_json::from_value(done["pin"].clone()).unwrap();
    // Two presses kept before restart: the first already taken (`pressed_through`) and only
    // deleted; the second untold and told once after the restart.
    tick(&h, &pin, 1).await;
    tick(&h, &pin, 2).await;
    let kept_two = h
        .daemon()
        .store()
        .call({
            let id = run.session.clone();
            move |s| s.presses_for(&id)
        })
        .await
        .unwrap();
    assert_eq!(kept_two.len(), 2);
    let ticked = "The person ticked \"Release notes\" on your pin \"Deploy pay/api?\".";
    assert_eq!(told(&record, ticked), 0);
    drop((app, launcher));
    h.stop().await;
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET host = json_set(host, '$.pressed_through', ?2)
             WHERE id = ?1",
            rusqlite::params![run.session.as_str(), kept_two[0].seq],
        )
        .unwrap();

    // After the restart, the already-taken press is only deleted and the second is told once.
    let (launcher, record) = start_injected(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![Step::Hang]],
        }],
    )
    .await;
    until("told once after the restart", async || {
        told(&record, ticked) == 1
    })
    .await;
    until("deleted", async || kept(&h, &run.session).await == 0).await;
    let given = stored(&h, &run.session).await.pressed_through.unwrap();
    assert_eq!(given, kept_two[1].seq);

    // One untold as the second restart ends the session (failed as interrupted): its untold
    // press is deleted on session end (never kept, never told) and its pin rests, while another
    // session's press is still told.
    tick(&h, &pin, 3).await;
    assert_eq!(kept(&h, &run.session).await, 1);
    drop(launcher);
    let (launcher, record) = start_injected(
        &mut h,
        vec![Script {
            on_start: vec![],
            turns: vec![vec![Step::Hang]],
        }],
    )
    .await;
    let ended = stored(&h, &run.session).await;
    assert!(
        matches!(ended.state, SessionState::Failed { .. }),
        "{:?}",
        ended.state
    );
    assert_eq!(
        kept(&h, &run.session).await,
        0,
        "untold presses deleted when restart ended the session"
    );
    let mut app = h.app().await;
    let shown = pins(&mut app).await;
    assert_eq!(shown[0]["resting"], true);
    assert!(shown[0].get("waits_on_you").is_none());
    let b = investigate(&mut app, 2).await;
    until("b's run", async || launcher.launched().len() == 1).await;
    let other = launcher.launched().remove(0).0;
    let theirs = pin_set(&other, &deploy("Theirs")).await.unwrap();
    app.ok(
        "pins.press",
        json!({"pin": theirs["pin"], "version": 1, "block": "plan",
        "press": {"press": "button", "id": "approve"}}),
    )
    .await;
    until("b's press told", async || {
        told(
            &record,
            "The person pressed \"Approve\" on your pin \"Theirs\".",
        ) == 1
    })
    .await;
    until("b's deleted", async || kept(&h, &other.session).await == 0).await;
    assert_eq!(
        told(&record, "on your pin \"Deploy pay/api?\""),
        0,
        "{:?}",
        turns(&record)
    );
    assert_eq!(json!(other.session), b["id"]);
    drop((app, launcher));
    h.stop().await;
}

/// Failing a run pushes `resting: true, waits_on_you: false` live on the `pins` topic at the
/// same version and clears any untold presses; `agents.retry` pushes `resting: false,
/// waits_on_you: true` live and lets presses through again; `agents.stop` rests the pin live
/// again.
#[tokio::test]
async fn ending_and_retrying_a_session_pushes_resting_live_on_pins_topic() {
    use common::topics::Sub;

    let gate = Gate::default();
    let fail = Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone()), Step::Exit(1)]],
    };
    let hang = Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    };
    let (mut h, launcher, record) = fixture(vec![fail, hang]).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    let head = investigate(&mut app, 1).await;
    until("first turn", async || !turns(&record).is_empty()).await;
    let run = launcher.launched().remove(0).0;
    assert_eq!(json!(run.session), head["id"]);

    let done = pin_set(&run, &deploy("Deploy pay/api?")).await.unwrap();
    let pin_id: armageddon_proto::local_api::PinId =
        serde_json::from_value(done["pin"].clone()).unwrap();
    let set_push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("pin set push");
    assert_eq!(set_push["data"]["change"], "changed");
    assert_eq!(set_push["data"]["pin"]["id"], done["pin"]);
    assert_eq!(set_push["data"]["pin"]["version"], 1);
    assert_eq!(set_push["data"]["pin"]["waits_on_you"], true);
    assert!(set_push["data"]["pin"].get("resting").is_none());

    // Queue an untold press directly in the store (simulating an in-flight untold press).
    tick(&h, &pin_id, 1).await;
    assert_eq!(kept(&h, &run.session).await, 1);

    // Let the first run fail: `end_run` rests the pin live on `pins` at the same version (2)
    // and deletes the untold press in the same transaction.
    gate.open();
    let rest_push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("resting push on fail");
    assert_eq!(rest_push["data"]["change"], "changed", "{rest_push}");
    assert_eq!(rest_push["data"]["pin"]["id"], done["pin"]);
    assert_eq!(rest_push["data"]["pin"]["version"], 2);
    assert_eq!(rest_push["data"]["pin"]["resting"], true);
    assert!(rest_push["data"]["pin"].get("waits_on_you").is_none());
    assert!(sub.check(&h, "after fail").await.is_empty());
    assert_eq!(
        kept(&h, &run.session).await,
        0,
        "untold press cleared on fail"
    );

    // Pressing the resting pin is refused with `unavailable`.
    let refused_press = app
        .err(
            "pins.press",
            json!({"pin": done["pin"], "version": 2, "block": "go",
                "press": {"press": "choose", "index": 0}}),
        )
        .await;
    assert_eq!(refused_press["code"], "unavailable", "{refused_press}");
    assert!(
        sub.check(&h, "refused press while resting")
            .await
            .is_empty()
    );

    // Resume the failed session via Retry: the pin wakes back up live on `pins`.
    app.ok("agents.retry", json!({"session": head["id"]})).await;
    let wake_push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("wake push");
    assert_eq!(wake_push["data"]["change"], "changed", "{wake_push}");
    assert_eq!(wake_push["data"]["pin"]["id"], done["pin"]);
    assert_eq!(wake_push["data"]["pin"]["version"], 2);
    assert!(wake_push["data"]["pin"].get("resting").is_none());
    assert_eq!(wake_push["data"]["pin"]["waits_on_you"], true);
    assert!(sub.check(&h, "after retry").await.is_empty());

    // Now pressing works again and is delivered to the retried session.
    app.ok(
        "pins.press",
        json!({"pin": done["pin"], "version": 2, "block": "go",
            "press": {"press": "choose", "index": 0}}),
    )
    .await;
    let press_push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("press push");
    assert_eq!(press_push["data"]["pin"]["version"], 3);
    until("choice told after retry", async || {
        told(
            &record,
            "The person chose \"Yes\" for \"Deploy now?\" on your pin \"Deploy pay/api?\".",
        ) == 1
    })
    .await;
    until("delivered", async || kept(&h, &run.session).await == 0).await;

    // Stopping the running session rests the pin live on `pins` again at version 3.
    app.ok("agents.stop", json!({"session": head["id"]})).await;
    let stop_push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("resting push on stop");
    assert_eq!(stop_push["data"]["change"], "changed", "{stop_push}");
    assert_eq!(stop_push["data"]["pin"]["id"], done["pin"]);
    assert_eq!(stop_push["data"]["pin"]["version"], 3);
    assert_eq!(stop_push["data"]["pin"]["resting"], true);
    assert!(stop_push["data"]["pin"].get("waits_on_you").is_none());
    assert!(sub.check(&h, "after stop").await.is_empty());

    drop((app, launcher));
    h.stop().await;
}
