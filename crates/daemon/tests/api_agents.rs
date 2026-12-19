//! The local agents API on an isolated daemon. The library starts without a model.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_agents::host::{Ends, SessionRecord, SessionSetup, Turn, TurnKind};
use armageddon_agents::mcp::Proposes;
use armageddon_proto::local_api::SessionId;
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::agents::{Held, SessionState};
use common::api::{Harness, Options};
use common::golden;
use serde_json::{Value, json};

fn session(n: u32) -> SessionRecord {
    let at = jiff::Timestamp::now().into();
    SessionRecord {
        id: SessionId::try_from(format!("ses_01JFQ{n:021}").as_str()).unwrap(),
        claude: armageddon_agents::SessionId::random(),
        setup: SessionSetup {
            role: armageddon_agents::Role::Assistant,
            cwd: "/unused".into(),
            model: None,
            prompt: None,
            budget_usd: None,
            workstream: None,
            first: Turn::of("start", TurnKind::First),
            ends: Ends::Idle,
            proposes: Proposes::Any,
            thread: None,
            nonce: None,
        },
        model: "fake".into(),
        claude_started: false,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        bridge_waits: vec![],
        question: None,
        open_tools: vec![],
        given_through: None,
        pressed_through: None,
        pending_guides: Vec::new(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        },
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
    }
}

fn params(method: &str) -> Value {
    golden::load(&format!("methods/{method}.json"))["request"]["params"].clone()
}

#[tokio::test]
async fn read_pages_and_errors_without_a_host() {
    let h = Harness::start(Options::default()).await;
    let mut c = h.client("armctl").await;
    assert_eq!(c.ok("agents.list", json!({})).await, json!({"sessions":[]}));
    let id = h
        .daemon()
        .store()
        .call(|s| {
            let mut r = armageddond::agents::to_core(&session(1)).unwrap();
            let at = r.started_at;
            s.save_session(&r, at).unwrap();
            for n in 1..=55 {
                s.append_entry(
                    &r.id,
                    at,
                    &EntryWhat::Words {
                        text: n.to_string(),
                    },
                )
                .unwrap();
            }
            r.state = SessionState::Stopped;
            r.ended_at = Some(at);
            s.save_session(&r, at).unwrap();
            Ok(r.id)
        })
        .await
        .unwrap();
    let page = c.ok("agents.list", json!({})).await;
    let view = c.ok("agents.get", json!({"session":id})).await;
    assert_eq!(page["sessions"][0], view["head"]);
    assert_eq!(view["head"]["id"], id.as_str());
    assert_eq!(view["entries"][0]["n"], 55);
    assert_eq!(view["entries"].as_array().unwrap().len(), 50);
    let older = c
        .ok(
            "agents.transcript",
            json!({"session":id,"before":view["next"]}),
        )
        .await;
    assert_eq!(older["entries"][0]["n"], 5);
    assert_eq!(older["entries"][4]["n"], 1);
    for method in ["agents.list", "agents.transcript"] {
        let error = c.err(method, json!({"session":id,"before":"bad"})).await;
        assert_eq!(error["code"], "invalid_params");
        assert_eq!(error["path"], "before");
    }
    for method in ["agents.get", "agents.transcript"] {
        assert_eq!(
            c.err(method, json!({"session":session(2).id})).await["code"],
            "not_found"
        );
    }
    h.stop_now().await;
}

#[tokio::test]
async fn settings_survive_without_a_host_and_reject_stale_revisions() {
    let mut h = Harness::start(Options::default()).await;
    let mut c = h.app().await;
    let mut settings = c.ok("agents.settings_get", json!({})).await;
    settings["total"]["at_once"] = json!(7);
    let put = json!({"settings":settings});
    let saved = c.ok("agents.settings_put", put.clone()).await;
    assert_eq!(saved["total"]["at_once"], 7);
    assert_eq!(saved["revision"], 1);
    assert_eq!(c.err("agents.settings_put", put).await["code"], "conflict");
    let mut bad = json!({"settings":saved});
    bad["settings"]["total"]["at_once"] = json!(0);
    let err = c.err("agents.settings_put", bad).await;
    assert_eq!(err["code"], "invalid_params");
    assert_eq!(err["path"], "settings.total.at_once");
    h.restart().await;
    assert_eq!(
        h.app().await.ok("agents.settings_get", json!({})).await,
        saved
    );
    h.stop_now().await;
}

#[tokio::test]
async fn commands_require_a_host_and_only_the_app_can_answer_or_start() {
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let decide = [
        "agents.answer_permission",
        "agents.answer_question",
        "agents.message",
        "agents.retry",
        "agents.open_live",
        "agents.live_started",
        "agents.hand_back",
        "agents.investigate",
    ];
    for method in decide.into_iter().chain(["agents.stop"]) {
        let error = app.err(method, params(method)).await;
        assert_eq!(error["code"], "unavailable", "{method}");
        assert!(!error["message"].as_str().unwrap().is_empty());
    }
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    for method in decide.into_iter().chain(["agents.settings_put"]) {
        let error = cli.err(method, params(method)).await;
        assert_eq!(error["code"], "forbidden", "{method}");
        assert_eq!(error["capability"], "decide");
    }
    assert_eq!(
        cli.err("agents.stop", params("agents.stop")).await["code"],
        "unavailable"
    );
    cli.ok("agents.settings_get", json!({})).await;
    assert_eq!(
        cli.err("agents.waiting", params("agents.waiting")).await["code"],
        "not_found"
    );
    h.stop_now().await;
}

#[tokio::test]
async fn a_session_has_its_own_snapshot_and_the_list_tracks_its_state() {
    let (h, store) = seeded(Options::default(), 0).await;
    let mut app = h.app().await;
    let list = app.ok("subscribe", json!({"topic":"agents"})).await;
    assert_eq!(list["snapshot"], json!({}));
    let mut r = session(1);
    let id = r.id.clone();
    let topic = format!("agent:{id}");
    store.save(r.clone(), r.started_at).await.unwrap();
    let pushed = app.push().await;
    assert_eq!(pushed["data"]["session"]["id"], id.as_str());
    let view = app.ok("subscribe", json!({"topic":topic})).await;
    assert_eq!(view["snapshot"]["head"], pushed["data"]["session"]);
    r.state = SessionState::Stopped;
    r.ended_at = Some(r.started_at);
    // Drop the waiter immediately after enqueue. The committed job must still mark.
    let at = r.started_at;
    let mut save = store.save(r, at);
    tokio::select! { biased;
        result = &mut save => {result.unwrap();}
        () = std::future::ready(()) => {}
    }
    drop(save);
    drop(store);
    let (mut head, mut row) = (Value::Null, Value::Null);
    for _ in 0..2 {
        let push = app.push().await;
        if push["topic"] == "agents" {
            row = push["data"]["session"].clone();
        } else {
            assert_eq!(push["topic"], topic);
            head = push["data"]["session"].clone();
        }
    }
    assert_eq!(row["state"]["state"], "stopped");
    assert_eq!(head, row);
    let fresh = app.ok("subscribe", json!({"topic":"agents"})).await;
    assert_eq!(fresh["snapshot"], json!({"earlier":[row]}));
    h.stop_now().await;
}

use armageddon_agents::host::{HostStore, NewAsk, RunOutcome};
use armageddon_agents::mcp::RunRef;
use armageddond::{agents::CoreStore, api::topics::Hold};
use std::time::Duration;
use tokio::sync::watch;

async fn seeded(options: Options, count: u32) -> (Harness, CoreStore) {
    let h = Harness::start(options).await;
    let store = CoreStore::with_changes(
        h.daemon().store().clone(),
        h.daemon().registry().links().changes().clone(),
    );
    for n in 1..=count {
        let r = session(n);
        let at = r.started_at;
        store.save(r, at).await.unwrap();
    }
    (h, store)
}

fn words(n: u32) -> EntryWhat {
    EntryWhat::Words {
        text: n.to_string(),
    }
}

#[tokio::test]
async fn joining_mid_stream_gets_the_rest_including_replacements_beyond_the_snapshot() {
    let (h, store) = seeded(Options::default(), 2).await;
    let mut app = h.app().await;
    let mut late = h.app().await;
    let r = session(1);
    let id = r.id;
    let topic = json!({"topic":format!("agent:{id}")});
    app.ok("subscribe", topic.clone()).await;
    store
        .append(session(2).id, r.started_at, words(0))
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    store
        .append(id.clone(), r.started_at, words(1))
        .await
        .unwrap();
    let first = app.push().await;
    assert_eq!(first["data"]["entry"]["what"]["text"], "1");
    store
        .append(id.clone(), r.started_at, words(2))
        .await
        .unwrap();
    let join = late.ok("subscribe", topic.clone()).await;
    let seen = join["seq"].as_u64().unwrap();
    assert_eq!(join["snapshot"]["entries"][0]["n"], seen);
    for n in 3..=80 {
        store
            .append(id.clone(), r.started_at, words(n))
            .await
            .unwrap();
    }
    for n in 2..=80 {
        let push = app.push().await;
        if n == 2 {
            assert!(start.elapsed() >= Duration::from_millis(250));
        }
        assert_eq!(push["data"]["entry"]["n"], n);
        assert_eq!(push["seq"], n);
        if n > seen {
            assert_eq!(late.push().await, push);
        }
    }
    for n in 81..=90 {
        store.update(id.clone(), 1, words(n)).await.unwrap();
    }
    let mut count = 0;
    for _ in 0..10 {
        count += 1;
        let push = app.push().await;
        assert_eq!(push["data"]["entry"]["n"], 1);
        assert_eq!(late.push().await, push);
        if push["data"]["entry"]["what"]["text"] == "90" {
            break;
        }
    }
    assert!(count < 10);
    let saved = app.ok("agents.get", json!({"session":id})).await;
    assert_eq!(saved["entries"].as_array().unwrap().len(), 50);
    assert_eq!(app.ok("subscribe", topic).await["snapshot"], saved);
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn session_slots_are_released_on_unsubscribe_and_disconnect() {
    let (h, store) = seeded(Options::default(), 18).await;
    let mut app = h.app().await;
    let mut other = h.app().await;
    let topic = |n| json!({"topic": format!("agent:{}",session(n).id)});
    for n in 1..=16 {
        app.ok("subscribe", topic(n)).await;
    }
    assert_eq!(
        other.err("subscribe", topic(17)).await["code"],
        "unavailable"
    );
    app.ok("unsubscribe", topic(1)).await;
    other.ok("subscribe", topic(17)).await;
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = other.call("subscribe", topic(18)).await;
            if result.get("result").is_some() {
                break;
            }
            assert_eq!(result["error"]["code"], "unavailable");
        }
    })
    .await
    .unwrap();
    drop(store);
    h.stop_now().await;
}

async fn held() -> (
    Harness,
    CoreStore,
    watch::Sender<bool>,
    watch::Receiver<usize>,
) {
    let (hold, held) = watch::channel(false);
    let (tx, waiting) = watch::channel(0);
    let (h, store) = seeded(
        Options {
            topics_hold: Some(Hold {
                held,
                waiting: tx.into(),
            }),
            ..Options::default()
        },
        1,
    )
    .await;
    (h, store, hold, waiting)
}

async fn freeze(h: &Harness, hold: &watch::Sender<bool>, waiting: &mut watch::Receiver<usize>) {
    let mut probe = h.app().await;
    hold.send_replace(true);
    h.daemon().registry().links().changes().workstreams();
    // The first request can itself wake the publisher before it sees the hold.
    for _ in 0..2 {
        probe.send("subscribe", json!({"topic":"bridges"})).await;
    }
    tokio::time::timeout(Duration::from_secs(5), waiting.wait_for(|w| *w > 0))
        .await
        .unwrap()
        .unwrap();
}

fn permission(store: &CoreStore, r: &SessionRecord, key: &str) -> (NewAsk, SessionRecord) {
    let what = json!({
        "ask":"permission",
        "tool":{"text":"Bash","chars":4},
        "call":{"call":"bash","command":"cargo test"}
    });
    let a = NewAsk {
        id: store.new_ask_id().unwrap(),
        session: r.id.clone(),
        key: key.into(),
        what: serde_json::from_value(what).unwrap(),
        asked_at: r.started_at,
        rule: None,
        by_rule: false,
    };
    let mut next = r.clone();
    next.state = SessionState::NeedsYou {
        ask: Box::new(armageddon_proto::local_api::agents::asks::AskBrief {
            id: a.id.clone(),
            what: a.what.clone(),
        }),
    };
    (a, next)
}

#[tokio::test]
async fn armctl_can_read_the_ask_named_on_the_head_even_when_the_inbox_sheds_it() {
    let (h, store) = seeded(
        Options {
            app: Some("/nowhere/armageddon".into()),
            ..Options::default()
        },
        1,
    )
    .await;
    let mut cli = h.client("armctl").await;
    let mut r = store.session(session(1).id).await.unwrap().unwrap();
    let at = r.started_at;
    r.state = SessionState::Working { doing: None };
    store.save(r.clone(), at).await.unwrap();
    store
        .start_run(r.id.clone(), RunRef("first".into()), at)
        .await
        .unwrap();
    let (first, next) = permission(&store, &r, "first");
    let row = store.ask(first, Some(next)).await.unwrap().ask;
    for n in 0..100 {
        let (a, _) = permission(&store, &r, &n.to_string());
        store.ask(a, None).await.unwrap();
    }
    let inbox = cli.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(inbox["snapshot"]["asks_more"], 1);
    assert!(
        !inbox["snapshot"]["asks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == row.id.as_str())
    );
    let session = cli.ok("agents.get", json!({"session":r.id})).await;
    let id = &session["head"]["state"]["ask"]["id"];
    assert_eq!(*id, row.id.as_str());
    assert_eq!(
        cli.ok("agents.waiting", json!({"session":r.id,"ask":id}))
            .await,
        json!(row)
    );
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn a_short_permission_wait_only_pushes_its_final_row() {
    let (h, store, hold, mut waiting) = held().await;
    let mut app = h.app().await;
    let mut form = app.ok("attention.get", json!({})).await;
    form["outside_hours"] = json!("as_usual");
    app.ok("attention.set", json!({"attention":form})).await;
    for topic in ["inbox", "notifications"] {
        app.ok("subscribe", json!({"topic":topic})).await;
    }
    let mut r = store.session(session(1).id).await.unwrap().unwrap();
    r.state = SessionState::Working { doing: None };
    store.save(r.clone(), r.started_at).await.unwrap();
    let at = r.started_at;
    let ask = |key: &str| {
        let (a, next) = permission(&store, &r, key);
        store.ask(a, Some(next))
    };
    store
        .start_run(r.id.clone(), RunRef("first".into()), at)
        .await
        .unwrap();
    freeze(&h, &hold, &mut waiting).await;
    ask("one").await.unwrap();
    let ended = store
        .end_run(r.id.clone(), RunOutcome::Rested, at, Some(r.clone()))
        .await
        .unwrap();
    assert_eq!(ended.removed.len(), 1);
    hold.send_replace(false);
    let gone = app.push().await;
    assert_eq!(gone["data"]["change"], "ask_removed", "{gone}");
    assert_eq!(gone["data"]["ask"], json!(ended.removed.first().unwrap()));
    store
        .start_run(r.id.clone(), RunRef("second".into()), at)
        .await
        .unwrap();
    let saved = ask("two").await.unwrap();
    let read = json!({"session": r.id, "ask": saved.ask.id});
    assert_eq!(app.ok("agents.waiting", read).await, json!(saved.ask));
    for params in [
        json!({"session":session(2).id, "ask":saved.ask.id}),
        json!({"session":r.id, "ask":ended.removed.first().unwrap().id}),
        json!({"session":r.id, "ask":store.new_ask_id().unwrap()}),
    ] {
        let error = app.err("agents.waiting", params).await;
        assert_eq!(error["code"], "not_found");
        assert!(error.get("answer").is_none());
    }
    let mut seen = (false, false);
    for _ in 0..3 {
        let p = app.push().await;
        if p["topic"] == "notifications" {
            assert_eq!(p["data"]["what"], "asked");
            assert_eq!(p["data"]["show"], "banner_and_sound");
            seen.0 = true;
        } else if p["data"]["change"] == "ask" {
            seen.1 = true;
        } else {
            assert_eq!(p["data"]["change"], "summary");
            continue;
        }
        assert_eq!(p["data"]["ask"], json!(saved.ask));
        if seen == (true, true) {
            break;
        }
    }
    assert_eq!(seen, (true, true));
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn overflowing_a_session_feed_is_explicit_lag_and_the_next_snapshot_is_fresh() {
    let (h, store, hold, mut waiting) = held().await;
    let mut app = h.app().await;
    let r = session(1);
    let topic = json!({"topic":format!("agent:{}",r.id)});
    app.ok("subscribe", topic.clone()).await;
    freeze(&h, &hold, &mut waiting).await;
    for n in 1..=1025 {
        store
            .append(r.id.clone(), r.started_at, words(n))
            .await
            .unwrap();
    }
    hold.send_replace(false);
    let lagged = app.push().await;
    assert_eq!(lagged["topic"], "lagged", "{lagged}");
    assert_eq!(lagged["data"]["topic"], topic["topic"]);
    let view = app.ok("subscribe", topic).await;
    assert_eq!(view["snapshot"]["entries"][0]["n"], 1025);
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn a_new_earlier_page_boundary_requires_a_new_snapshot() {
    let (h, store) = seeded(Options::default(), 51).await;
    let mut app = h.app().await;
    let ended = async |n| {
        let mut r = store.session(session(n).id).await.unwrap().unwrap();
        let at = r.started_at;
        r.state = SessionState::Stopped;
        r.ended_at = Some(at);
        store.save(r, at).await.unwrap();
    };
    for n in 1..=50 {
        ended(n).await;
    }
    let topic = json!({"topic":"agents"});
    let before = app.ok("subscribe", topic.clone()).await;
    assert!(before["snapshot"]["next"].is_null());
    ended(51).await;
    let lag = app.push().await;
    assert_eq!(lag["topic"], "lagged");
    assert_eq!(lag["data"]["topic"], "agents");
    let after = app.ok("subscribe", topic).await;
    let earlier = app
        .ok("agents.list", json!({"before":after["snapshot"]["next"]}))
        .await;
    assert_eq!(earlier["sessions"][0]["id"], session(1).id.as_str());
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn focus_counts_held_asks_past_the_snapshot_limit_without_answering_any() {
    let (h, store) = seeded(Options::default(), 1).await;
    let mut app = h.app().await;
    let mut form = app.ok("attention.get", json!({})).await;
    form["outside_hours"] = json!("as_usual");
    app.ok("attention.set", json!({"attention":form})).await;
    app.ok("focus.start", json!({})).await;
    let topic = json!({"topic":"notifications"});
    let seq = app.ok("subscribe", topic.clone()).await["seq"].clone();
    let mut r = store.session(session(1).id).await.unwrap().unwrap();
    let at = r.started_at;
    r.state = SessionState::Working { doing: None };
    store.save(r.clone(), at).await.unwrap();
    store
        .start_run(r.id.clone(), RunRef("first".into()), at)
        .await
        .unwrap();
    for n in 0..101 {
        let (a, next) = permission(&store, &r, &n.to_string());
        store.ask(a, (n == 0).then_some(next)).await.unwrap();
    }
    let sub = app.ok("subscribe", json!({"topic":"inbox"})).await;
    let inbox = &sub["snapshot"];
    assert_eq!(inbox["asks_more"], 1);
    assert_eq!(inbox["needs_you"], 101);
    assert_eq!(inbox["focus"]["held"], 101);
    assert_eq!(app.ok("focus.start", json!({})).await["held"], 101);
    app.ok("focus.stop", json!({})).await;
    assert_eq!(app.ok("subscribe", topic).await["seq"], seq);
    let next = app.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(next["snapshot"]["asks"], inbox["asks"]);
    assert_eq!(next["snapshot"]["needs_you"], 101);
    drop(store);
    h.stop_now().await;
}

#[tokio::test]
async fn only_decide_sees_search_arguments_in_transcript_tools() {
    use armageddon_proto::local_api::agents::transcript::ToolCall;

    let params = json!({"query":"private_tool_query","scope":"saved:latency"});
    for decide in [true, false] {
        let (h, store) = seeded(
            Options {
                app: (!decide).then(|| "/nowhere/armageddon".into()),
                ..Options::default()
            },
            1,
        )
        .await;
        let r = store.session(session(1).id).await.unwrap().unwrap();
        let mut client = h.client("app").await;
        let topic = json!({"topic":format!("agent:{}", r.id)});
        client.ok("subscribe", topic.clone()).await;
        store
            .append(
                r.id.clone(),
                r.started_at,
                EntryWhat::Tool {
                    call: ToolCall::Bridge {
                        bridge: armageddon_proto::BridgeId::try_from("splunk").unwrap(),
                        kind: armageddon_proto::StandardRequestKind::Search.into(),
                        params: params.clone(),
                        params_cut: false,
                    },
                    outcome: None,
                    took_ms: None,
                },
            )
            .await
            .unwrap();
        let push = client.push().await;
        let expected = if decide {
            params.clone()
        } else {
            json!({"withheld":true})
        };
        let row = &push["data"]["entry"];
        assert_eq!(row["what"]["call"]["params"], expected);
        let snapshot = client.ok("subscribe", topic).await;
        assert_eq!(&snapshot["snapshot"]["entries"][0], row);
        for method in ["agents.get", "agents.transcript"] {
            let answer = client.ok(method, json!({"session":r.id})).await;
            assert_eq!(&answer["entries"][0], row);
        }
        drop(store);
        h.stop_now().await;
    }
}

#[tokio::test]
async fn only_decide_sees_search_arguments_in_permission_views() {
    const QUERY: &str = "fixture_private_query";
    for decide in [false, true] {
        let local = |hour, minute| {
            jiff::tz::TimeZone::system()
                .to_ambiguous_timestamp(jiff::civil::date(2026, 12, 15).at(hour, minute, 0, 0))
                .earlier()
                .unwrap()
        };
        let timer = std::sync::Arc::new(armageddond::timer::ManualTimer::new(local(8, 30)));
        let (h, store) = seeded(
            Options {
                timer: timer.clone(),
                app: (!decide).then(|| "/nowhere/armageddon".into()),
                ..Options::default()
            },
            0,
        )
        .await;
        h.daemon()
            .store()
            .call(move |s| s.finish_first_run(local(8, 30)))
            .await
            .unwrap();
        timer.set(local(10, 45));
        let mut r = session(1);
        r.started_at = local(10, 45).into();
        let at = r.started_at;
        r.state = SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        };
        store.save(r.clone(), at).await.unwrap();
        r.state = SessionState::Working { doing: None };
        store.save(r.clone(), at).await.unwrap();
        store
            .start_run(r.id.clone(), RunRef("first".into()), at)
            .await
            .unwrap();
        // The client name cannot stand in for the grant.
        let mut reader = h.client("app").await;
        reader
            .ok("subscribe", json!({"topic":"notifications"}))
            .await;
        let topics = [
            "inbox".to_owned(),
            "agents".to_owned(),
            format!("agent:{}", r.id),
        ];
        for topic in &topics {
            reader.ok("subscribe", json!({"topic":topic})).await;
        }
        let (mut a, mut next) = permission(&store, &r, "search");
        a.what = serde_json::from_value(json!({
            "ask":"permission", "tool":{"text":"mcp__armageddon__bridge_request","chars":31},
            "call":{"call":"bridge","bridge":"splunk","kind":"search",
                    "params":json!({"query":QUERY,"scope":"saved:latency","limit":50}).to_string(),
                    "why":{"text":"Check latency","chars":13}}
        }))
        .unwrap();
        next.state = SessionState::NeedsYou {
            ask: Box::new(armageddon_proto::local_api::agents::asks::AskBrief {
                id: a.id.clone(),
                what: a.what.clone(),
            }),
        };
        let row = store.ask(a, Some(next)).await.unwrap().ask;
        let check = |name: &str, v: &Value| {
            let text = v.to_string();
            assert!(
                text.contains(row.id.as_str()),
                "missing permission in {name}"
            );
            assert_eq!(text.contains(QUERY), decide, "query in {name}");
            assert_eq!(
                text.contains("withheld"),
                !decide,
                "withheld indication in {name}"
            );
        };
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..8 {
            let p = reader.push().await;
            if p.to_string().contains(row.id.as_str()) {
                check("push", &p);
                seen.insert(p["topic"].as_str().unwrap().to_owned());
                if seen.len() == topics.len() + 1 {
                    break;
                }
            }
        }
        assert_eq!(seen.len(), topics.len() + 1);
        for topic in &topics {
            check(topic, &reader.ok("subscribe", json!({"topic":topic})).await);
        }
        for (method, p) in [
            ("briefings.get", json!({"kind":"morning"})),
            ("agents.waiting", json!({"session":r.id,"ask":row.id})),
            ("agents.get", json!({"session":r.id})),
        ] {
            check(method, &reader.ok(method, p).await);
        }
        assert_eq!(
            store.session(r.id.clone()).await.unwrap().unwrap().state,
            SessionState::NeedsYou {
                ask: Box::new(armageddon_proto::local_api::agents::asks::AskBrief::of(
                    &row
                ))
            }
        );
        let mut ended = store
            .end_run(r.id.clone(), RunOutcome::Rested, at, Some(r.clone()))
            .await
            .unwrap();
        let removed = ended.removed.pop().unwrap();
        store
            .append(
                r.id.clone(),
                at,
                EntryWhat::Ask {
                    ask: Box::new(removed),
                },
            )
            .await
            .unwrap();
        let mut ended_views = std::collections::BTreeSet::new();
        for _ in 0..8 {
            let p = reader.push().await;
            if p.to_string().contains(row.id.as_str()) {
                check("closed permission push", &p);
                ended_views.insert(p["data"]["change"].as_str().unwrap().to_owned());
                if ended_views.len() == 2 {
                    break;
                }
            }
        }
        assert!(ended_views.contains("ask_removed") && ended_views.contains("entry"));
        for method in ["agents.get", "agents.transcript"] {
            check(method, &reader.ok(method, json!({"session":r.id})).await);
        }
        drop(store);
        h.stop_now().await;
    }
}

#[tokio::test]
async fn settings_put_updates_triage_timing_and_broadcasts_live_collector_timing() {
    use armageddon_agents::fake::{FakeInference, FakeRuntime};
    use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
    use armageddon_agents::host::memory::FakeLauncher;
    use armageddon_agents::triage::CollectorTiming;
    use armageddond::agents::{Config, Drivers};
    use armageddond::daemon::Daemon;
    use std::sync::Arc;
    use std::time::Duration;

    let mut h = Harness::prepare(Options::default());
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let model = FakeInference::new([]);
    let runtime = FakeRuntime::new([]);
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
        inference: Arc::new(GovernedInference::new(model, gov)),
        launcher,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());

    let mut timing_rx = h.daemon().triage_timing().expect("agent host running");
    assert_eq!(
        *timing_rx.borrow_and_update(),
        CollectorTiming {
            debounce: Duration::from_secs(20),
            cooldown: Duration::from_secs(300),
            fast_lane_cooldown: Some(Duration::from_secs(30)),
        }
    );

    let mut app = h.app().await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["triage_timing"] = json!({
        "debounce_seconds": 5,
        "cooldown_seconds": 60,
        "fast_lane_cooldown_seconds": 10
    });
    let saved = app
        .ok("agents.settings_put", json!({"settings": settings}))
        .await;
    assert_eq!(
        saved["triage_timing"],
        json!({
            "debounce_seconds": 5,
            "cooldown_seconds": 60,
            "fast_lane_cooldown_seconds": 10
        })
    );
    assert!(timing_rx.has_changed().unwrap());
    assert_eq!(
        *timing_rx.borrow_and_update(),
        CollectorTiming {
            debounce: Duration::from_secs(5),
            cooldown: Duration::from_secs(60),
            fast_lane_cooldown: Some(Duration::from_secs(10)),
        }
    );

    // Disable fast lane (`null`) and verify broadcast + persistence.
    let mut disable_fast = saved;
    disable_fast["triage_timing"]["fast_lane_cooldown_seconds"] = Value::Null;
    let saved2 = app
        .ok("agents.settings_put", json!({"settings": disable_fast}))
        .await;
    assert_eq!(
        saved2["triage_timing"]["fast_lane_cooldown_seconds"],
        Value::Null
    );
    assert!(timing_rx.has_changed().unwrap());
    assert_eq!(
        *timing_rx.borrow_and_update(),
        CollectorTiming {
            debounce: Duration::from_secs(5),
            cooldown: Duration::from_secs(60),
            fast_lane_cooldown: None,
        }
    );

    // Invalid debounce is rejected with invalid_params.
    let mut bad = saved2.clone();
    bad["triage_timing"]["debounce_seconds"] = json!(0);
    let err = app
        .err("agents.settings_put", json!({"settings": bad}))
        .await;
    assert_eq!(err["code"], "invalid_params");
    assert_eq!(err["path"], "settings.triage_timing.debounce_seconds");

    drop(app);
    h.restart().await;
    assert_eq!(
        h.app().await.ok("agents.settings_get", json!({})).await["triage_timing"],
        saved2["triage_timing"]
    );
    h.stop_now().await;
}

#[tokio::test]
async fn triage_api_methods_and_live_inbox_events() {
    use armageddon_agents::host::{IntakeStore, RecordedDecision, TriageWrite};
    use armageddon_proto::BridgeId;
    use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
    use armageddond::agents::CoreStore;

    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let mut reader = h.client("armctl").await;

    let snap = app.ok("subscribe", json!({"topic": "inbox"})).await;
    assert_eq!(snap["snapshot"]["needs_you"], 0);
    assert!(
        snap["snapshot"]
            .get("events")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    );

    let bridge = BridgeId::try_from("slack").unwrap();
    let at: armageddon_proto::Timestamp = "2026-12-15T11:20:00Z".parse().unwrap();
    let core = CoreStore::with_changes(
        h.daemon().store().clone(),
        h.daemon().registry().links().changes().clone(),
    );
    let start = core.begin_intake().await.unwrap();

    // Seed two events and a session linked to the first event.
    let ses = session(7);
    let ses_id = ses.id.clone();
    h.daemon()
        .store()
        .call({
            let bridge = bridge.clone();
            move |s| {
                let mut r = armageddond::agents::to_core(&ses).unwrap();
                s.save_session(&r, r.started_at).unwrap();
                r.state = SessionState::Stopped;
                r.ended_at = Some(r.started_at);
                s.save_session(&r, r.started_at).unwrap();
                let ev1 = serde_json::from_value(json!({
                    "id": "slack:msg:C1:1",
                    "kind": "message.dm",
                    "occurred_at": at,
                    "scope": "dms",
                    "subject": "slack:msg:C1:1",
                    "title": "Direct question",
                    "text": "Can you approve the release?"
                }))
                .unwrap();
                let ev2 = serde_json::from_value(json!({
                    "id": "slack:msg:C1:2",
                    "kind": "message.channel",
                    "occurred_at": at,
                    "scope": "general",
                    "subject": "slack:msg:C1:2",
                    "title": "Bot status",
                    "text": "Build green"
                }))
                .unwrap();
                s.ingest_events(&bridge, &[ev1, ev2], at.into()).unwrap();
                Ok(())
            }
        })
        .await
        .unwrap();

    let after = core.events_after(start, 10).await.unwrap();
    assert_eq!(after.len(), 2);
    let through = after[1].0;
    let seqs: Vec<i64> = after.iter().map(|(s, _)| *s).collect();
    core.record_triage(TriageWrite {
        at,
        through,
        events: seqs,
        record: "{}".into(),
        decisions: vec![
            RecordedDecision {
                bridge: bridge.clone(),
                event_id: "slack:msg:C1:1".parse().unwrap(),
                event_revision: after[0].1.revision,
                outcome: TriageOutcome::Decided,
                playbook: None,
                workstream: WorkstreamDecision::None,
                needs_you: true,
                reason: "Direct question needs your call".into(),
                runs: vec![ses_id.clone()],
            },
            RecordedDecision {
                bridge: bridge.clone(),
                event_id: "slack:msg:C1:2".parse().unwrap(),
                event_revision: after[1].1.revision,
                outcome: TriageOutcome::Skipped {
                    reason: "noise".into(),
                },
                playbook: None,
                workstream: WorkstreamDecision::None,
                needs_you: false,
                reason: "Automated status".into(),
                runs: Vec::new(),
            },
        ],
    })
    .await
    .unwrap();

    // Live Inbox pushes InboxChange::Event and InboxChange::Summary with needs_you == 1.
    let mut saw_event = false;
    let mut saw_summary_one = false;
    for _ in 0..4 {
        let p = app.push().await;
        assert_eq!(p["topic"], "inbox");
        match p["data"]["change"].as_str() {
            Some("event") => {
                assert_eq!(p["data"]["event"]["event_id"], "slack:msg:C1:1");
                assert_eq!(p["data"]["event"]["event_revision"], 1);
                saw_event = true;
            }
            Some("summary") if p["data"]["summary"]["needs_you"] == 1 => {
                saw_summary_one = true;
            }
            other => panic!("unexpected inbox push: {other:?} ({p})"),
        }
        if saw_event && saw_summary_one {
            break;
        }
    }
    assert!(saw_event && saw_summary_one);

    // events.triage returns event, decision history, and linked session brief.
    let detail = reader
        .ok(
            "events.triage",
            json!({"bridge": "slack", "id": "slack:msg:C1:1"}),
        )
        .await;
    assert_eq!(detail["event"]["event"]["id"], "slack:msg:C1:1");
    assert_eq!(detail["decisions"].as_array().unwrap().len(), 1);
    assert_eq!(detail["decisions"][0]["needs_you"], true);
    assert_eq!(detail["decisions"][0]["runs"], json!([ses_id.as_str()]));
    assert_eq!(detail["runs"].as_array().unwrap().len(), 1);
    assert_eq!(detail["runs"][0]["id"], ses_id.as_str());

    // triage.list returns all non-dismissed by default, and supports needs_you_only.
    let all = reader.ok("triage.list", json!({})).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let only_needs_you = reader
        .ok("triage.list", json!({"needs_you_only": true}))
        .await;
    assert_eq!(only_needs_you["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        only_needs_you["items"][0]["decision"]["event_id"],
        "slack:msg:C1:1"
    );

    // triage.dismiss_event requires Operate capability (app/armctl has Operate) and emits EventRemoved + Summary(0).
    let dismissed = app
        .ok(
            "triage.dismiss_event",
            json!({"bridge": "slack", "id": "slack:msg:C1:1"}),
        )
        .await;
    assert_eq!(dismissed, json!({}));

    let mut saw_removed = false;
    let mut saw_summary_zero = false;
    for _ in 0..4 {
        let p = app.push().await;
        assert_eq!(p["topic"], "inbox");
        match p["data"]["change"].as_str() {
            Some("event_removed") => {
                assert_eq!(p["data"]["event"]["event_id"], "slack:msg:C1:1");
                saw_removed = true;
            }
            Some("summary") if p["data"]["summary"]["needs_you"] == 0 => {
                saw_summary_zero = true;
            }
            other => panic!("unexpected inbox push after dismiss: {other:?} ({p})"),
        }
        if saw_removed && saw_summary_zero {
            break;
        }
    }
    assert!(saw_removed && saw_summary_zero);

    // Dismissed event is excluded by default and included with include_dismissed: true.
    let after_dismiss = reader
        .ok("triage.list", json!({"needs_you_only": true}))
        .await;
    assert!(after_dismiss["items"].as_array().unwrap().is_empty());
    let with_dismissed = reader
        .ok(
            "triage.list",
            json!({"needs_you_only": true, "include_dismissed": true}),
        )
        .await;
    assert_eq!(with_dismissed["items"].as_array().unwrap().len(), 1);
    assert_eq!(with_dismissed["items"][0]["decision"]["dismissed"], true);

    // Second dismiss is idempotent.
    assert_eq!(
        app.ok(
            "triage.dismiss_event",
            json!({"bridge": "slack", "id": "slack:msg:C1:1"}),
        )
        .await,
        json!({})
    );

    drop((app, reader, core));
    h.stop_now().await;
}

#[tokio::test]
async fn playbooks_crud_and_presets() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let mut reader = h.client("armctl").await;

    // Initially empty list + 5 built-in system-agnostic presets.
    let initial = reader.ok("playbooks.list", json!({})).await;
    assert!(initial["playbooks"].as_array().unwrap().is_empty());
    let presets = initial["presets"].as_array().unwrap();
    assert_eq!(presets.len(), 5);

    // Invalid playbook fields are rejected with invalid_params.
    let invalid = app
        .err(
            "playbooks.create",
            json!({
                "name": "   ",
                "when": "",
                "model": "sonnet"
            }),
        )
        .await;
    assert_eq!(invalid["code"], "invalid_params");

    // Create a playbook.
    let created = app
        .ok(
            "playbooks.create",
            json!({
                "name": "Reply helper",
                "enabled": true,
                "when": "A direct question asks for my input.",
                "do_instructions": "Draft a concise reply.",
                "model": "sonnet",
                "budget": {
                    "max_runs_per_hour": 5,
                    "max_open_per_subject": 2,
                    "per_run_micros": 250_000
                },
                "preset": "reply"
            }),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("pb_"));
    assert_eq!(created["name"], "Reply helper");
    assert_eq!(created["budget"]["max_runs_per_hour"], 5);

    // Duplicate name is rejected with conflict.
    let dup = app
        .err(
            "playbooks.create",
            json!({
                "name": "Reply helper",
                "when": "Another trigger",
                "model": "haiku"
            }),
        )
        .await;
    assert_eq!(dup["code"], "conflict");

    // Get and list return it.
    assert_eq!(reader.ok("playbooks.get", json!({"id": id})).await, created);
    let listed = reader.ok("playbooks.list", json!({})).await;
    assert_eq!(listed["playbooks"].as_array().unwrap().len(), 1);
    assert_eq!(listed["playbooks"][0]["id"], id);

    // Update it.
    let updated = app
        .ok(
            "playbooks.update",
            json!({
                "id": id,
                "name": "Reply helper v2",
                "enabled": false,
                "when": "Updated trigger criteria.",
                "do_instructions": "",
                "model": "haiku",
                "budget": {
                    "max_runs_per_hour": 10,
                    "max_open_per_subject": 1
                }
            }),
        )
        .await;
    assert_eq!(updated["name"], "Reply helper v2");
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated["model"], "haiku");
    assert_eq!(reader.ok("playbooks.get", json!({"id": id})).await, updated);

    // Delete it; subsequent get returns not_found.
    assert_eq!(
        app.ok("playbooks.delete", json!({"id": id})).await,
        json!({})
    );
    assert_eq!(
        reader.err("playbooks.get", json!({"id": id})).await["code"],
        "not_found"
    );

    drop((app, reader));
    h.stop_now().await;
}

#[tokio::test]
async fn triage_replay_dry_run_and_execute() {
    use armageddon_agents::fake::{FakeInference, FakeRuntime, Script, Step};
    use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
    use armageddon_agents::host::memory::FakeLauncher;
    use armageddon_agents::host::{IntakeStore, RecordedDecision, TriageWrite};
    use armageddon_proto::BridgeId;
    use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
    use armageddond::agents::{Config, CoreStore, Drivers};
    use armageddond::daemon::Daemon;
    use std::sync::Arc;

    // Seed playbook, event, and an old triage decision before starting the injected host.
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let pb = app
        .ok(
            "playbooks.create",
            json!({
                "name": "Direct questions",
                "enabled": true,
                "when": "Someone asks a direct question.",
                "do_instructions": "Draft a clear reply.",
                "model": "sonnet"
            }),
        )
        .await;
    let pb_id = pb["id"].as_str().unwrap().to_owned();

    let bridge = BridgeId::try_from("chat").unwrap();
    let ev_time: armageddon_proto::Timestamp = "2026-12-15T10:00:00Z".parse().unwrap();
    let core = CoreStore::new(h.daemon().store().clone());
    let start = core.begin_intake().await.unwrap();
    h.daemon()
        .store()
        .call({
            let bridge = bridge.clone();
            move |s| {
                let ev = serde_json::from_value(json!({
                    "id": "chat:msg:C1:1",
                    "kind": "message.dm",
                    "occurred_at": ev_time,
                    "scope": "dms",
                    "subject": "chat:msg:C1:1",
                    "title": "Release question",
                    "text": "Can we ship today?"
                }))
                .unwrap();
                s.ingest_events(&bridge, &[ev], ev_time.into()).unwrap();
                Ok(())
            }
        })
        .await
        .unwrap();
    let after = core.events_after(start, 10).await.unwrap();
    let seq = after[0].0;
    core.record_triage(TriageWrite {
        at: ev_time,
        through: seq,
        events: vec![seq],
        record: "{}".into(),
        decisions: vec![RecordedDecision {
            bridge: bridge.clone(),
            event_id: "chat:msg:C1:1".parse().unwrap(),
            event_revision: 1,
            outcome: TriageOutcome::Decided,
            playbook: None,
            workstream: WorkstreamDecision::None,
            needs_you: false,
            reason: "Old decision before playbook".into(),
            runs: Vec::new(),
        }],
    })
    .await
    .unwrap();
    drop((core, app));
    h.stop().await;

    let verdict = || {
        FakeInference::value(json!({
            "verdicts": [{
                "event": "e1",
                "playbook": pb_id,
                "workstream_action": "none",
                "workstream_id": null,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": true,
                "why": "Matches Direct questions playbook."
            }]
        }))
    };
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let model = FakeInference::new([verdict(), verdict(), verdict()]);
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }]);
    let mut config = h.config();
    let launch_clone = launcher.clone();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
        inference: Arc::new(GovernedInference::new(model, gov)),
        launcher: launch_clone,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());

    let mut app = h.app().await;

    // Invalid selection is rejected with invalid_params.
    let bad = app
        .err(
            "triage.replay",
            json!({
                "selection": {"kind": "events", "events": []},
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(bad["code"], "invalid_params");

    // Dry run with AtThatTime: side-by-side Old vs New comparison, zero runs launched.
    let dry_hist = app
        .ok(
            "triage.replay",
            json!({
                "selection": {
                    "kind": "events",
                    "events": [{"bridge": "chat", "id": "chat:msg:C1:1"}]
                },
                "context": "at_that_time",
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(dry_hist["dry_run"], true);
    assert!(
        dry_hist
            .get("executed_runs")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    );
    assert!(launcher.launched().is_empty());
    let items = dry_hist["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["changed"], true);
    assert!(!items[0]["old"]["needs_you"].as_bool().unwrap_or(false));
    assert_eq!(items[0]["new"]["needs_you"], true);
    assert_eq!(items[0]["new"]["playbook"], pb_id);

    // Dry run with Now context also launches zero runs.
    let dry_now = app
        .ok(
            "triage.replay",
            json!({
                "selection": {
                    "kind": "range",
                    "from": "2026-12-15T09:00:00Z",
                    "to": "2026-12-15T11:00:00Z",
                    "bridge": "chat"
                },
                "context": "now",
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(dry_now["items"].as_array().unwrap().len(), 1);
    assert!(launcher.launched().is_empty());

    // Run for real (`dry_run: false`): launches the playbook run and returns executed_runs.
    let live = app
        .ok(
            "triage.replay",
            json!({
                "selection": {
                    "kind": "events",
                    "events": [{"bridge": "chat", "id": "chat:msg:C1:1"}]
                },
                "context": "now",
                "dry_run": false
            }),
        )
        .await;
    assert_eq!(live["dry_run"], false);
    let runs = live["executed_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(live["items"][0]["new"]["runs"], json!(runs));
    common::api::until("replayed playbook run launched", async || {
        launcher.launched().len() == 1
    })
    .await;

    drop((app, launcher));
    h.stop_now().await;
}
