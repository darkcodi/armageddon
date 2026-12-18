//! The `inbox`, `workstreams` and `notifications` topics (plan §3.3): after each change, a
//! subscriber's snapshot and the pushes after it are a fresh snapshot of the same `seq`; the
//! summary is pushed only when it changes; notices come once each, in order, the carry's ones
//! even when the change came and went while the topics task was held; `lagged` past capacity;
//! and midnight turns `decided_today`.
//!
//! Each daemon is in-process with `--dev`, and one URL bridge `b1` played by a fake.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

#[path = "api_topics_m4/board.rs"]
mod board;
mod common;
#[path = "api_topics_m4/counts.rs"]
mod counts;
#[path = "api_topics_m4/undo.rs"]
mod undo;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddond::api::topics::Hold;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
use common::topics::{Model, Sub, fresh};
use serde_json::{Value, json};
use tokio::sync::watch;

/// A daemon with `--dev` and the other options as given, and `b1`, having said hello with
/// test.echo, message.send and message.reply.
async fn setup(options: Options) -> (Harness, Client, Fake) {
    let h = Harness::start(Options {
        dev: true,
        ..options
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    for (kind, label) in [("message.send", "Send"), ("message.reply", "Reply")] {
        hello["action_kinds"].as_array_mut().unwrap().push(
            json!({"kind": kind, "label": label, "payload_schema": null, "preconditions": []}),
        );
    }
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    (h, app, fake)
}

/// `dev.propose`'s params: test.echo, or message.send when `send`, in a new workstream titled
/// `title` or in none, prepared at `at`.
fn params(key: &str, send: bool, title: Option<&str>, at: jiff::Timestamp) -> Value {
    let workstream = match title {
        Some(title) => json!({"target": "new", "title": title}),
        None => json!({"target": "none"}),
    };
    let (kind, payload) = match send {
        true => (
            "message.send",
            json!({"to": "slack:channel:C0123", "text": format!("send {key}")}),
        ),
        false => ("test.echo", json!({"text": format!("echo {key}")})),
    };
    json!({
        "key": key, "workstream": workstream, "bridge": "b1", "kind": kind, "payload": payload,
        "packet": {"why_now": "a test", "provenance": {"by": "dev"}, "prepared_at": at.to_string()}
    })
}

async fn propose(app: &mut Client, key: &str) -> String {
    propose_with(app, params(key, false, None, jiff::Timestamp::now())).await
}

async fn propose_with(app: &mut Client, params: Value) -> String {
    let proposed = app.ok("dev.propose", params).await;
    proposed["proposal"].as_str().unwrap().to_owned()
}

/// What `proposals.approve` takes for `id` now.
async fn approval(app: &mut Client, id: &str) -> Value {
    let proposal: armageddon_proto::local_api::proposals::Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id": id})).await).unwrap();
    let armageddon_proto::local_api::proposals::What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let hash = proposal.payload_hash().unwrap().unwrap();
    json!({"id": id, "revision": brief.revision, "payload_hash": hash})
}

async fn state(app: &mut Client, id: &str) -> String {
    let proposal = app.ok("proposals.get", json!({"id": id})).await;
    proposal["brief"]["state"]["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn until_state(app: &mut Client, id: &str, want: &str) {
    until(&format!("{id} {want}"), async || {
        state(app, id).await == want
    })
    .await;
}

fn succeeded() -> ActionAnswer {
    ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": null
        }}),
    )
}

fn error(status: u16, code: &str) -> ActionAnswer {
    ActionAnswer::Json(
        status,
        json!({"error": {"code": code, "message": "the bridge's words"}}),
    )
}

/// The bridges a summary has behind as failed at runtime: those with no scope.
fn failed(summary: &Value) -> Vec<String> {
    summary
        .get("behind")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| b["lag"] == "failed" && b.get("scope").is_none())
        .map(|b| b["bridge"].as_str().unwrap().to_owned())
        .collect()
}

fn changes(pushes: &[Value]) -> Vec<String> {
    pushes
        .iter()
        .map(|p| p["data"]["change"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_inbox_change_is_pushed_and_a_snapshot_with_its_pushes_is_a_fresh_one() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let a = &mut app;
    let mut sub = Sub::new(&h, "inbox").await;
    assert!(sub.model.items.is_empty());

    let p1 = propose_with(a, params("k1", false, None, clock.now())).await;
    let pushes = sub.check(&h, "a proposal").await;
    assert_eq!(changes(&pushes), ["row", "summary"]);
    let p2 = propose_with(a, params("k2", false, None, clock.now())).await;
    sub.check(&h, "a second").await;
    let later = clock.now() + jiff::SignedDuration::from_hours(1);
    a.ok(
        "proposals.defer",
        json!({"id": p1, "until": {"on": "time", "at": later.to_string()}}),
    )
    .await;
    let pushes = sub.check(&h, "defer").await;
    assert_eq!(changes(&pushes), ["removed", "summary"]);
    assert_eq!(pushes[0]["data"]["row"]["state"]["state"], "deferred");
    clock.advance(Duration::from_secs(2 * 3600));
    until_state(a, &p1, "pending").await;
    let pushes = sub.check(&h, "a deferral's time").await;
    assert!(changes(&pushes).contains(&"row".to_owned()), "{pushes:?}");
    a.ok("proposals.reject", json!({"id": p2})).await;
    sub.check(&h, "reject").await;
    let p3 = propose_with(a, params("k3", false, None, clock.now())).await;
    a.ok("proposals.dismiss", json!({"id": p3})).await;
    sub.check(&h, "dismiss").await;
    let p4 = propose_with(a, params("k4", false, None, clock.now())).await;
    a.ok(
        "proposals.defer",
        json!({"id": p4, "until": {"on": "time", "at": (clock.now() + jiff::SignedDuration::from_hours(1)).to_string()}}),
    )
    .await;
    a.ok("proposals.restore", json!({"id": p4})).await;
    sub.check(&h, "restore").await;
    assert!(sub.model.items.contains_key(&p4));
    // An approval: sending, then sent, which leaves the Inbox with its final brief.
    fake.answer_post(succeeded());
    let approve = approval(a, &p1).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &p1, "sent").await;
    let pushes = sub.check(&h, "an approval").await;
    let removed = pushes
        .iter()
        .find(|p| p["data"]["change"] == "removed")
        .unwrap();
    assert_eq!(removed["data"]["row"]["id"], p1.as_str());
    assert_eq!(removed["data"]["row"]["state"]["state"], "sent");
    assert_eq!(sub.model.rest["counts"]["decided_today"], 3);

    // A bridge failing at runtime is behind, and then isn't.
    let (status, _) = h
        .push(
            "b1",
            "/v1/status",
            &json!({"state": "error", "message": "down"}),
        )
        .await;
    assert_eq!(status, 204);
    // Pushed by the task on the mark itself, before anyone asks.
    let push = sub.next().await;
    assert_eq!(push["data"]["change"], "summary", "{push}");
    let pushes = sub.check(&h, "b1 failing").await;
    assert!(pushes.is_empty(), "{pushes:?}");
    assert_eq!(failed(&sub.model.rest), ["b1"], "{:?}", sub.model.rest);
    let (status, _) = h.push("b1", "/v1/status", &json!({"state": "ok"})).await;
    assert_eq!(status, 204);
    sub.check(&h, "b1 ok").await;
    assert!(failed(&sub.model.rest).is_empty(), "{:?}", sub.model.rest);

    // A scope failing, by coverage, is behind.
    let at = clock.now();
    let scans: Vec<Value> = (0..3)
        .map(|i| {
            json!({"scan_id": format!("s-{i}"), "scope": "dms",
                   "window": {"from": (at - jiff::SignedDuration::from_secs(60)).to_string(),
                              "to": at.to_string()},
                   "status": "failed", "events": 0,
                   "error": {"code": "rate_limited", "message": "Slow down"},
                   "started_at": at.to_string(), "finished_at": at.to_string()})
        })
        .collect();
    let (status, body) = h.push("b1", "/v1/scans", &json!({"scans": scans})).await;
    assert_eq!(status, 200, "{body}");
    sub.check(&h, "a scope failing").await;
    let behind = sub.model.rest["behind"].as_array().unwrap();
    assert!(
        behind
            .iter()
            .any(|b| b["scope"] == "dms" && b["lag"] == "failing"),
        "{behind:?}"
    );
}

#[tokio::test]
async fn carried_commitment_refreshes_only_its_workstream_even_with_an_equal_head() {
    let h = Harness::start(Options {
        timer: Arc::new(ManualTimer::new(jiff::Timestamp::now())),
        ..Default::default()
    })
    .await;
    let mut app = h.app().await;
    let first = app
        .ok("workstreams.create", json!({"key":"one","title":"First"}))
        .await;
    app.ok("workstreams.create", json!({"key":"two","title":"Second"}))
        .await;
    let mut sub = Sub::new(&h, "workstreams").await;
    assert_eq!(sub.model.items.len(), 2);
    let id = serde_json::from_value(first["id"].clone()).unwrap();
    let executor = h.daemon().executor().clone();
    h.daemon()
        .store()
        .call(move |_| {
            let effect = armageddon_core::effects::Executed {
                workstreams: vec![id],
                ..Default::default()
            };
            executor.carry(effect.clone());
            executor.carry(effect);
            Ok(())
        })
        .await
        .unwrap();
    let push = tokio::time::timeout(Duration::from_secs(3), sub.c.push())
        .await
        .unwrap();
    assert_eq!(push["data"], json!({"change":"changed","workstream":first}));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sub.c.push())
            .await
            .is_err()
    );
    h.stop_now().await;
}

/// A drag from a Board read before the card changed is refused whole: the
/// card stays where it is and nothing is pushed. One as read moves it.
#[tokio::test]
async fn a_stale_drag_is_a_conflict_that_writes_nothing() {
    let start = jiff::Timestamp::from_nanosecond(1_797_000_000_123_456_789).unwrap();
    let clock = Arc::new(ManualTimer::new(start));
    let h = Harness::start(Options {
        timer: clock.clone(),
        ..Default::default()
    })
    .await;
    let mut app = h.app().await;
    let seen = app
        .ok("workstreams.create", json!({"key":"one","title":"First"}))
        .await;
    assert_eq!(seen["state"], "next");
    let mut sub = Sub::new(&h, "workstreams").await;
    clock.set(start + jiff::SignedDuration::from_secs(60));
    let get = json!({"id": seen["id"]});
    let page = app.ok("workstreams.get", get.clone()).await;
    let drag = |from: &str| json!({"id": seen["id"], "from": from, "to": "doing", "updated_at": seen["updated_at"]});
    let error = app.err("workstreams.move", drag("waiting")).await;
    assert_eq!(error["code"], "conflict", "{error}");
    let since = seen["updated_at"].as_str().unwrap();
    assert_eq!(
        error["message"],
        format!("the workstream changed since {since}")
    );
    assert_eq!(app.ok("workstreams.get", get.clone()).await, page);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), sub.c.push())
            .await
            .is_err(),
        "a refused move pushed"
    );
    let moved = app.ok("workstreams.move", drag("next")).await;
    assert_eq!(moved["state"], "doing");
    assert_eq!(moved["updated_at"], json!(clock.now().to_string()));
    let push = tokio::time::timeout(Duration::from_secs(3), sub.c.push())
        .await
        .unwrap();
    assert_eq!(push["data"], json!({"change":"changed","workstream":moved}));
    // The same drag again is from a column the card has left.
    let error = app.err("workstreams.move", drag("next")).await;
    assert_eq!(error["code"], "conflict", "{error}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_workstream_change_is_pushed_and_one_done_leaves_the_list() {
    let (h, mut app, fake) = setup(Options::default()).await;
    let a = &mut app;
    let mut sub = Sub::new(&h, "workstreams").await;
    let p1 = propose_with(
        a,
        params("k1", false, Some("PAY-42"), jiff::Timestamp::now()),
    )
    .await;
    let pushes = sub.check(&h, "a proposal in a new workstream").await;
    assert_eq!(changes(&pushes), ["changed"]);
    let ws = pushes[0]["data"]["workstream"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    a.ok("workstreams.note", json!({"id": ws, "text": "Ask Marco"}))
        .await;
    sub.check(&h, "a note").await;
    a.ok(
        "workstreams.watch",
        json!({"id": ws, "watch": {"subject": "slack:msg:D1:1.0", "kinds": []}}),
    )
    .await;
    sub.check(&h, "a watch").await;
    a.ok("workstreams.set_state", json!({"id": ws, "state": "doing"}))
        .await;
    let pushes = sub.check(&h, "set_state").await;
    assert_eq!(changes(&pushes), ["changed"]);
    assert_eq!(pushes[0]["data"]["workstream"]["state"], "doing");
    fake.answer_post(succeeded());
    let approve = approval(a, &p1).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &p1, "sent").await;
    let pushes = sub.check(&h, "an approval").await;
    assert!(!pushes.is_empty(), "its needs_you went");
    let waiting = async |a: &mut Client| {
        // Left out when empty.
        a.ok("workstreams.get", json!({"id": ws})).await["waiting_on"]
            .as_array()
            .map_or(0, Vec::len)
    };
    assert_eq!(waiting(a).await, 1);
    // The watched message comes, newer than the watch: the watch ends, and its workstream is
    // pushed.
    let mut message = common::event(1);
    message["occurred_at"] = json!(jiff::Timestamp::now().to_string());
    let (status, body) = h
        .push("b1", "/v1/events", &json!({"events": [message]}))
        .await;
    assert_eq!(status, 200, "{body}");
    let push = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("the watch ending pushes its workstream");
    assert_eq!(
        (
            push["data"]["change"].as_str(),
            push["data"]["workstream"]["id"].as_str()
        ),
        (Some("changed"), Some(ws.as_str())),
        "{push}"
    );
    assert_eq!(waiting(a).await, 0, "the watch ended");
    sub.check(&h, "a watch ending").await;
    a.ok("workstreams.set_state", json!({"id": ws, "state": "done"}))
        .await;
    let pushes = sub.check(&h, "done").await;
    // It leaves the list and counts as done this week.
    assert_eq!(changes(&pushes), ["done", "removed"]);
    assert!(sub.model.items.is_empty());
    assert_eq!(sub.model.rest["done"]["count"], 1);
}

/// Delivery regardless of the machine's local hour.
async fn notices_at_any_hour(app: &mut Client) {
    let mut form = app.ok("attention.get", json!({})).await;
    form["outside_hours"] = json!("as_usual");
    app.ok("attention.set", json!({"attention":form})).await;
}

/// The notices up to the first that `last` matches.
async fn notices_until(c: &mut Client, last: impl Fn(&Value) -> bool) -> Vec<(String, String)> {
    let mut notices = Vec::new();
    loop {
        let push = c
            .push_where("a notice", |p| p["topic"] == "notifications")
            .await;
        let data = &push["data"];
        if data["what"] != "arrived" {
            assert_eq!(data["show"], "in_app");
        }
        let notice = (
            data["what"].as_str().unwrap().to_owned(),
            data["proposal"]["id"].as_str().unwrap().to_owned(),
        );
        notices.push(notice);
        if last(data) {
            return notices;
        }
    }
}

fn of(notices: &[(String, String)], id: &str) -> Vec<String> {
    notices
        .iter()
        .filter(|(_, p)| p == id)
        .map(|(what, _)| what.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_notice_comes_once_and_none_for_what_was_there_at_start() {
    let (mut h, mut app, fake) = setup(Options::default()).await;
    notices_at_any_hour(&mut app).await;
    propose(&mut app, "k0").await;
    // Started again: k0 was there at start, which isn't news.
    h.restart().await;
    let mut app = h.app().await;
    let a = &mut app;
    let mut sub = h.client("armctl").await;
    let subscribed = sub.ok("subscribe", json!({"topic": "notifications"})).await;
    assert_eq!(subscribed["snapshot"], json!([]));
    assert_eq!(subscribed["seq"], 0, "nothing at the baseline");

    let p1 = propose(a, "k1").await;
    let p2 = propose(a, "k2").await;
    let p3 = propose(a, "k3").await;
    // Back in the Inbox after a deferral, it isn't new.
    let later = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
    a.ok(
        "proposals.defer",
        json!({"id": p1, "until": {"on": "time", "at": later}}),
    )
    .await;
    // Read apart, so the deferral and the restore aren't one change.
    fresh(&h, "inbox").await;
    a.ok("proposals.restore", json!({"id": p1})).await;
    fresh(&h, "inbox").await;
    // Proposed at Ask, approved at Countdown: the approval starts its countdown.
    let pa = propose_with(a, params("ka", true, None, jiff::Timestamp::now())).await;
    a.apply_autonomy(
        json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "countdown", "seconds": 600}),
    )
    .await;
    let pc = propose_with(a, params("kc", true, None, jiff::Timestamp::now())).await;
    until_state(a, &pc, "counting_down").await;
    a.ok("proposals.cancel_countdown", json!({"id": pc})).await;
    let approve = approval(a, &pa).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &pa, "counting_down").await;
    a.ok("proposals.cancel_countdown", json!({"id": pa})).await;
    // One at Auto doesn't need you: seen sending, it isn't `arrived`.
    a.apply_autonomy(
        json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "auto", "confirmed": true}),
    )
    .await;
    fake.answer_post(ActionAnswer::Held(Box::new(succeeded())));
    let pu = propose_with(a, params("ku", true, None, jiff::Timestamp::now())).await;
    let (_, inbox) = fresh(&h, "inbox").await;
    assert_eq!(inbox.items[&pu]["state"]["state"], "sending");
    fake.release_actions();
    until_state(a, &pu, "sent").await;
    fake.answer_post(succeeded());
    let approve = approval(a, &p1).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &p1, "sent").await;
    fake.answer_post(error(422, "invalid_payload"));
    let approve = approval(a, &p2).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &p2, "failed").await;
    fake.answer_post(error(409, "conflict"));
    let approve = approval(a, &p3).await;
    a.ok("proposals.approve", approve).await;
    until_state(a, &p3, "unknown").await;
    let notices = notices_until(&mut sub, |n| n["what"] == "unknown").await;
    assert_eq!(of(&notices, &p1), ["arrived", "sent"], "{notices:?}");
    assert_eq!(of(&notices, &p2), ["arrived", "failed"], "{notices:?}");
    assert_eq!(of(&notices, &p3), ["arrived", "unknown"], "{notices:?}");
    assert_eq!(of(&notices, &pc), ["countdown_started"], "{notices:?}");
    assert_eq!(
        of(&notices, &pa),
        ["arrived", "countdown_started"],
        "{notices:?}"
    );
    assert_eq!(of(&notices, &pu), ["sent"], "{notices:?}");
    assert_eq!(notices.len(), 10, "{notices:?}");
}

/// The test's end of a hold on the topics task: whether it holds, and how many asks wait.
struct Holding {
    hold: watch::Sender<bool>,
    waiting: watch::Receiver<usize>,
}

impl Holding {
    fn send_replace(&self, held: bool) {
        self.hold.send_replace(held);
    }

    /// Until `n` asks wait for the held task.
    async fn waiting(&mut self, n: usize) {
        tokio::time::timeout(Duration::from_secs(20), self.waiting.wait_for(|w| *w >= n))
            .await
            .expect("asks waiting within 20 s")
            .unwrap();
    }
}

/// A daemon whose topics task the test holds.
async fn held() -> (Harness, Client, Fake, Holding) {
    held_with(Options::default()).await
}

async fn held_with(options: Options) -> (Harness, Client, Fake, Holding) {
    let (hold, held) = watch::channel(false);
    let (waiting_tx, waiting) = watch::channel(0);
    let (h, app, fake) = setup(Options {
        topics_hold: Some(Hold {
            held,
            waiting: Arc::new(waiting_tx),
        }),
        ..options
    })
    .await;
    (h, app, fake, Holding { hold, waiting })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_sent_while_the_task_is_held_gives_one_sent() {
    let (h, mut app, fake, hold) = held().await;
    notices_at_any_hour(&mut app).await;
    let a = &mut app;
    let mut sub = h.client("armctl").await;
    sub.ok("subscribe", json!({"topic": "notifications"})).await;
    a.apply_autonomy(
        json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "auto", "confirmed": true}),
    )
    .await;
    hold.send_replace(true);
    fake.answer_post(succeeded());
    let auto = propose_with(a, params("auto", true, None, jiff::Timestamp::now())).await;
    until_state(a, &auto, "sent").await;
    hold.send_replace(false);
    let sentinel = propose(a, "sentinel").await;
    let notices = notices_until(&mut sub, |n| n["proposal"]["id"] == sentinel.as_str()).await;
    assert_eq!(
        notices,
        [
            ("sent".to_owned(), auto.clone()),
            ("arrived".to_owned(), sentinel.clone())
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_countdown_that_sends_while_the_task_is_held_gives_countdown_started_then_sent() {
    let (h, mut app, fake, hold) = held().await;
    notices_at_any_hour(&mut app).await;
    let a = &mut app;
    let mut sub = h.client("armctl").await;
    sub.ok("subscribe", json!({"topic": "notifications"})).await;
    a.apply_autonomy(
        json!({"op": "set", "bridge": "b1", "kind": "message.send", "level": "countdown", "seconds": 1}),
    )
    .await;
    hold.send_replace(true);
    fake.answer_post(succeeded());
    let pc = propose_with(a, params("kc", true, None, jiff::Timestamp::now())).await;
    until_state(a, &pc, "sent").await;
    hold.send_replace(false);
    let sentinel = propose(a, "sentinel").await;
    let notices = notices_until(&mut sub, |n| n["proposal"]["id"] == sentinel.as_str()).await;
    assert_eq!(
        notices,
        [
            ("countdown_started".to_owned(), pc.clone()),
            ("sent".to_owned(), pc.clone()),
            ("arrived".to_owned(), sentinel.clone())
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_made_between_a_change_and_its_push_has_it_once() {
    let (h, mut app, _fake, mut hold) = held().await;
    let a = &mut app;
    let mut before = Sub::new(&h, "inbox").await;
    hold.send_replace(true);
    let p1 = propose(a, "k1").await;
    // The subscribe waits for the task, which takes the change first.
    let socket = h.socket.clone();
    let between = tokio::spawn(async move {
        let mut c = Client::connect(&socket).await;
        c.hello("armctl").await;
        let subscribed = c.ok("subscribe", json!({"topic": "inbox"})).await;
        (c, subscribed)
    });
    // Its subscribe waits for the held task, which takes the change first once let go.
    hold.waiting(1).await;
    hold.send_replace(false);
    let (c, subscribed) = between.await.unwrap();
    let mut between = Sub {
        topic: "inbox",
        c,
        seq: subscribed["seq"].as_u64().unwrap(),
        model: Model::of("inbox", &subscribed["snapshot"]),
    };
    assert!(between.model.items.contains_key(&p1), "{subscribed}");
    let p2 = propose(a, "k2").await;
    before.check(&h, "the change and another").await;
    let pushes = between.check(&h, "another").await;
    let rows: Vec<&Value> = pushes
        .iter()
        .filter(|p| p["data"]["change"] == "row")
        .map(|p| &p["data"]["row"]["id"])
        .collect();
    assert_eq!(rows, [&json!(p2)], "{pushes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_summary_is_pushed_only_when_it_changes() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let a = &mut app;
    let mut p = params("k1", false, Some("PAY-42"), jiff::Timestamp::now());
    p["workstream"]["links"] = json!(["slack:msg:D1:1.0"]);
    propose_with(a, p).await;
    assert_eq!(
        h.push("b1", "/v1/events", &common::events(1..2)).await.0,
        200
    );
    let mut sub = Sub::new(&h, "inbox").await;
    let mut board = Sub::new(&h, "workstreams").await;
    let ws = a.ok("workstreams.list", json!({})).await["workstreams"][0]["id"].clone();
    // Mark seen changes the detail alone, even if the caller loses the answer.
    let page = a.ok("workstreams.get", json!({"id": ws})).await;
    let row = &page["since_looked"][0];
    assert_eq!(row["revision"], 1);
    let mut gone = h.app().await;
    gone.send(
        "workstreams.mark_shown",
        json!({"id":ws, "shown":[{
            "bridge":row["bridge"], "id":row["event"]["id"], "revision":row["revision"]
        }]}),
    )
    .await;
    drop(gone);
    until("marked despite disconnect", async || {
        a.ok("workstreams.get", json!({"id": ws})).await["since_looked"].is_null()
    })
    .await;
    let pushes = board.check(&h, "unchanged head").await;
    assert!(pushes.is_empty(), "{pushes:?}");
    let pushes = sub.check(&h, "unchanged inbox").await;
    assert!(pushes.is_empty(), "{pushes:?}");
    propose(a, "k2").await;
    let pushes = sub.check(&h, "a proposal").await;
    assert_eq!(changes(&pushes), ["row", "summary"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_burst_of_2000_changes_the_pushes_bring_a_subscriber_to_a_fresh_snapshot() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let mut ids = Vec::new();
    for i in 0..200 {
        ids.push(propose(&mut app, &format!("k{i}")).await);
    }
    let mut sub = Sub::new(&h, "inbox").await;
    let later = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
    let burst = tokio::spawn(async move {
        for i in 0..1800 {
            let id = &ids[i % ids.len()];
            if (i / ids.len()) % 2 == 0 {
                app.ok(
                    "proposals.defer",
                    json!({"id": id, "until": {"on": "time", "at": later}}),
                )
                .await;
            } else {
                app.ok("proposals.restore", json!({"id": id})).await;
            }
        }
        app
    });
    // Read while the burst goes, so the subscriber never falls behind, up to a last row.
    let reader = tokio::spawn(async move {
        let mut read = 0;
        loop {
            let push = sub.c.push().await;
            assert_eq!(push["seq"].as_u64().unwrap(), sub.seq + 1, "{push}");
            sub.seq += 1;
            sub.model.apply(&push);
            read += 1;
            if push["data"]["row"]["what"]["gist"]["text"] == "echo sentinel" {
                return (sub, read);
            }
        }
    });
    let mut app = burst.await.unwrap();
    propose(&mut app, "sentinel").await;
    let (mut sub, read) = reader.await.unwrap();
    assert!(read > 1, "{read}");
    sub.check(&h, "the burst").await;
}

// One runtime thread keeps the forwarder from reading halfway through a batch.
// The publisher sends every row and the summary synchronously in one poll.
// api_topics also tests a slow socket against the full connection queue.
#[tokio::test]
async fn an_inbox_subscriber_past_capacity_is_told_lagged() {
    const CAPACITY: usize = 8;
    let (h, mut app, _fake, hold) = held_with(Options {
        topic_capacity: CAPACITY,
        timer: Arc::new(ManualTimer::new(jiff::Timestamp::now())),
        ..Options::default()
    })
    .await;
    let mut slow = Sub::new(&h, "inbox").await;

    // Seven rows and the changed summary fit exactly.
    hold.send_replace(true);
    for i in 1..CAPACITY {
        propose(&mut app, &format!("first-{i}")).await;
    }
    hold.send_replace(false);
    let pushes = slow.check(&h, "exactly at capacity").await;
    assert_eq!(pushes.len(), CAPACITY);

    // One extra row loses the subscription. The client can recover all rows.
    hold.send_replace(true);
    for i in 0..CAPACITY {
        propose(&mut app, &format!("second-{i}")).await;
    }
    hold.send_replace(false);
    let line = slow.c.push().await;
    assert_eq!(line["topic"], "lagged", "{line}");
    assert_eq!(line["data"]["topic"], "inbox", "{line}");
    assert_eq!(line["data"]["missed"], CAPACITY + 1, "{line}");
    let again = slow.c.ok("subscribe", json!({"topic": "inbox"})).await;
    assert_eq!(
        again["seq"],
        slow.seq + u64::try_from(CAPACITY + 1).unwrap()
    );
    assert_eq!(
        Model::of("inbox", &again["snapshot"]).items.len(),
        CAPACITY * 2 - 1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn midnight_turns_decided_today() {
    let tz = jiff::tz::TimeZone::system();
    let now = jiff::Timestamp::now().to_zoned_datetime(tz);
    let before_midnight = now.tomorrow().unwrap().start_of_day().unwrap().timestamp()
        - jiff::SignedDuration::from_secs(60);
    let clock = Arc::new(ManualTimer::new(before_midnight));
    let (h, mut app, _fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let p1 = propose_with(&mut app, params("k1", false, None, clock.now())).await;
    let mut sub = Sub::new(&h, "inbox").await;
    app.ok("proposals.reject", json!({"id": p1})).await;
    sub.check(&h, "a rejection").await;
    assert_eq!(sub.model.rest["counts"]["decided_today"], 1);
    clock.advance(Duration::from_secs(120));
    let push = sub
        .c
        .push_where("the day's turn", |p| p["data"]["change"] == "summary")
        .await;
    assert_eq!(
        push["data"]["summary"]["counts"]["decided_today"], 0,
        "{push}"
    );
}

/// The recompute's cost with the Inbox full: 1,000 rows, each read again on every mark. Run by
/// hand (`--ignored --nocapture`); it prints the read's and the diff's times.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn the_recompute_with_1000_rows_costs() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    for i in 0..1000 {
        propose(&mut app, &format!("k{i}")).await;
    }
    let store = h.daemon().store().clone();
    let changes = Arc::new(armageddond::changes::Changes::new());
    let mut live = armageddond::api::live::Live::default();
    let mut reads = Vec::new();
    let mut diffs = Vec::new();
    for _ in 0..21 {
        let shown = live.shown();
        let changes = changes.clone();
        let started = std::time::Instant::now();
        let read = store
            .call(move |s| {
                Ok(armageddond::api::live::read(
                    s,
                    &changes,
                    jiff::Timestamp::now(),
                    &shown,
                    true,
                    true,
                    false,
                ))
            })
            .await
            .unwrap();
        reads.push(started.elapsed());
        let (inbox, _) = read.inbox.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(inbox.rows.len(), 1000);
        let started = std::time::Instant::now();
        let pushes = live.take(read);
        diffs.push(started.elapsed());
        assert!(pushes.inbox.is_empty());
    }
    reads.sort();
    diffs.sort();
    println!(
        "1000 rows: read median {:?} (min {:?}, max {:?}); diff median {:?} (max {:?})",
        reads[10], reads[0], reads[20], diffs[10], diffs[20]
    );
}

/// What Activity costs the topics task with 1,000 items: the newest page a subscribe reads, and
/// the items of one proposal marked. By hand (`--ignored --nocapture`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn activity_with_1000_items_costs() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let mut last = String::new();
    for i in 0..1000 {
        last = propose(&mut app, &format!("k{i}")).await;
        app.ok("proposals.dismiss", json!({"id": last})).await;
    }
    let oldest = app.ok("activity.list", json!({"limit": 200})).await["items"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(oldest, 200);
    let store = h.daemon().store().clone();
    let first = {
        let mut c = h.client("armctl").await;
        let mut before = Value::Null;
        let mut id = Value::Null;
        loop {
            let page = c
                .ok("activity.list", json!({"limit": 200, "before": before}))
                .await;
            if let Some(item) = page["items"].as_array().unwrap().last() {
                id = item["item"]["proposal"]["id"].clone();
            }
            match &page["next"] {
                Value::Null => break,
                next => before = next.clone(),
            }
        }
        id.as_str().unwrap().to_owned()
    };
    for (what, proposal, page) in [
        ("the page", None, true),
        ("the newest proposal", Some(last.clone()), false),
        ("the oldest proposal", Some(first), false),
    ] {
        let mut times = Vec::new();
        for _ in 0..21 {
            let changes = Arc::new(armageddond::changes::Changes::new());
            if let Some(p) = &proposal {
                changes.activity_of(p.as_str().try_into().unwrap());
            }
            let started = std::time::Instant::now();
            let read = store
                .call(move |s| {
                    Ok(armageddond::api::live::read(
                        s,
                        &changes,
                        jiff::Timestamp::now(),
                        &[],
                        false,
                        false,
                        page,
                    ))
                })
                .await
                .unwrap();
            times.push(started.elapsed());
            assert_eq!(
                read.activity
                    .as_ref()
                    .map_or(0, |a| a.as_ref().unwrap().len()),
                usize::from(proposal.is_some())
            );
        }
        times.sort();
        println!(
            "1000 items, {what}: median {:?} (min {:?}, max {:?})",
            times[10], times[0], times[20]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_whose_target_is_edited_is_pushed_stale() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let (status, body) = h.push("b1", "/v1/events", &common::events(1..2)).await;
    assert_eq!(status, 200, "{body}");
    let target = common::event(1);
    let mut reply = params("k1", false, None, jiff::Timestamp::now());
    reply["kind"] = json!("message.reply");
    reply["payload"] = json!({"in": target["id"], "text": "on it"});
    let p1 = propose_with(&mut app, reply).await;
    let mut sub = Sub::new(&h, "inbox").await;
    assert_eq!(sub.model.items[&p1]["state"]["state"], "pending");
    // The target, edited: ingest's own carry marks the Inbox, and the row is pushed stale.
    let mut edited = target.clone();
    edited["text"] = json!("message 1, edited");
    let (status, body) = h
        .push("b1", "/v1/events", &json!({"events": [edited]}))
        .await;
    assert_eq!(status, 200, "{body}");
    let push = sub.next().await;
    assert_eq!(push["data"]["change"], "row", "{push}");
    assert_eq!(push["data"]["row"]["state"]["state"], "stale", "{push}");
    sub.check(&h, "the edit").await;
}

// A store that can't be read ----------------------------------------------------------------

/// Runs `sql` with `params` on the daemon's store, its check constraints off: one row
/// changed.
fn store_sql(h: &Harness, sql: &str, params: &[&str]) {
    let conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    conn.execute_batch("PRAGMA ignore_check_constraints = ON")
        .unwrap();
    let changed = conn
        .execute(sql, rusqlite::params_from_iter(params))
        .unwrap();
    assert_eq!(changed, 1, "{sql}");
}

const BAD_PROPOSAL: &str = r#"UPDATE proposals SET state = '{"state":"nonsense"}' WHERE id = ?1"#;
const BAD_WORKSTREAM: &str = "UPDATE workstreams SET state = 'nonsense' WHERE id = ?1";

/// Held by each test that makes the store unreadable, so the daemon's log (one for the whole
/// binary) has no other daemon's failures while it counts its own.
static BREAKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The lines logged so far, by every daemon of this binary, that start a failure of `topic`.
fn failures(topic: &str) -> usize {
    let start = format!("{topic} couldn't be read; its subscribers are told to start again");
    common::api::log().matches(start.as_str()).count()
}

/// A column of the row `id`, as stored.
fn stored(h: &Harness, table: &str, column: &str, id: &str) -> String {
    let conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    conn.query_row(
        &format!("SELECT {column} FROM {table} WHERE id = ?1"),
        [id],
        |row| row.get(0),
    )
    .unwrap()
}

/// A subscribe to `topic` refused with `internal` and exactly `message`: the daemon's words,
/// nothing of the store's.
async fn refused(h: &Harness, topic: &str, message: &str) {
    let mut c = h.client("armctl").await;
    let e = c.err("subscribe", json!({"topic": topic})).await;
    assert_eq!(
        (e["code"].as_str(), e["message"].as_str()),
        (Some("internal"), Some(message)),
        "{e}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inbox_that_cant_be_read_is_refused_never_shown_empty() {
    let _breaking = BREAKING.lock().await;
    let (mut h, mut app, _fake) = setup(Options::default()).await;
    let p1 = propose(&mut app, "k1").await;
    drop(app);
    h.stop().await;
    let good = stored(&h, "proposals", "state", &p1);
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    h.restart().await;
    // The read at start failed; each subscribe reads again, and fails again.
    refused(&h, "inbox", "the Inbox couldn't be read").await;
    refused(&h, "inbox", "the Inbox couldn't be read").await;
    // The topics that read nothing of it still answer.
    Sub::new(&h, "workstreams").await;

    // Put right, with nothing marked: the next subscribe reads again, and has the row.
    store_sql(
        &h,
        "UPDATE proposals SET state = ?2 WHERE id = ?1",
        &[&p1, &good],
    );
    let sub = Sub::new(&h, "inbox").await;
    assert_eq!(sub.model.items[&p1]["state"]["state"], "pending");

    // A later read that fails drops the state it held: refused, never the old rows.
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    let mut app = h.app().await;
    propose(&mut app, "k2").await;
    refused(&h, "inbox", "the Inbox couldn't be read").await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn workstreams_that_cant_be_read_are_refused_never_shown_empty() {
    let _breaking = BREAKING.lock().await;
    let (mut h, mut app, _fake) = setup(Options::default()).await;
    propose_with(
        &mut app,
        params("k1", false, Some("w1"), jiff::Timestamp::now()),
    )
    .await;
    let ws = app.ok("workstreams.list", json!({})).await["workstreams"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(app);
    h.stop().await;
    let good = stored(&h, "workstreams", "state", &ws);
    store_sql(&h, BAD_WORKSTREAM, &[&ws]);
    h.restart().await;
    refused(&h, "workstreams", "the workstreams couldn't be read").await;
    refused(&h, "workstreams", "the workstreams couldn't be read").await;

    // Put right, with nothing marked: the next subscribe reads again, and has the row.
    store_sql(
        &h,
        "UPDATE workstreams SET state = ?2 WHERE id = ?1",
        &[&ws, &good],
    );
    let sub = Sub::new(&h, "workstreams").await;
    assert_eq!(sub.model.items[&ws]["title"], "w1");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suggestion_made_at_ingest_is_pushed_and_arrives() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    notices_at_any_hour(&mut app).await;
    let mut sub = Sub::new(&h, "inbox").await;
    let mut notices = h.client("armctl").await;
    notices
        .ok("subscribe", json!({"topic": "notifications"}))
        .await;
    // A ticket assigned to you (no assignee: SPEC §15.1's "assigned to the user"): core's
    // playbook suggests a workstream for it, in ingest's own job.
    let mut assigned = common::event(1);
    assigned["kind"] = json!("ticket.assigned");
    assigned["subject"] = json!("jira:ticket:PAY-57");
    let (status, body) = h
        .push("b1", "/v1/events", &json!({"events": [assigned]}))
        .await;
    assert_eq!(status, 200, "{body}");
    let push = sub.next().await;
    assert_eq!(push["data"]["change"], "row", "{push}");
    assert_eq!(push["data"]["row"]["state"]["state"], "pending", "{push}");
    let id = push["data"]["row"]["id"].as_str().unwrap().to_owned();
    let notice = notices.push().await;
    assert_eq!(
        (
            notice["data"]["what"].as_str(),
            notice["data"]["proposal"]["id"].as_str()
        ),
        (Some("arrived"), Some(id.as_str())),
        "{notice}"
    );
    sub.check(&h, "the suggestion").await;
}

// Activity -------------------------------------------------------------------------------------

/// b1's answer to a reply's Post: succeeded, the reply posted as `receipt`.
fn posted(receipt: &str) -> ActionAnswer {
    ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": {"ref": receipt}, "error": null
        }}),
    )
}

/// An event in D1's thread `slack:msg:D1:1.0`, by `who` (you when `me`).
fn in_thread(id: &str, at: &str, who: &str, me: bool) -> Value {
    json!({"events": [{
        "id": id, "kind": "message.dm", "occurred_at": at, "scope": "dms",
        "subject": "slack:msg:D1:1.0", "text": format!("{who} says"),
        "actor": {"id": format!("U-{who}"), "name": who, "is_me": me}
    }]})
}

/// A reply to D1's message 1, approved: b1 posts it as `slack:msg:D1:1.1`, answering as
/// `answer` says. Its id.
async fn reply_approved(
    h: &Harness,
    app: &mut Client,
    fake: &Fake,
    answer: ActionAnswer,
) -> String {
    let (status, body) = h.push("b1", "/v1/events", &common::events(1..2)).await;
    assert_eq!(status, 200, "{body}");
    fake.answer_post(answer);
    let mut reply = params("k1", false, None, jiff::Timestamp::now());
    reply["kind"] = json!("message.reply");
    reply["payload"] = json!({"in": "slack:msg:D1:1.0", "text": "on it"});
    let p1 = propose_with(app, reply).await;
    let approve = approval(app, &p1).await;
    app.ok("proposals.approve", approve).await;
    p1
}

/// The same, posted at once: sent.
async fn replied(h: &Harness, app: &mut Client, fake: &Fake) -> String {
    let p1 = reply_approved(h, app, fake, posted("slack:msg:D1:1.1")).await;
    until_state(app, &p1, "sent").await;
    p1
}

/// The state of the action item `id` in `items`.
fn item_state<'a>(items: &'a BTreeMap<String, Value>, id: &str) -> &'a str {
    items[id]["item"]["proposal"]["state"]["state"]
        .as_str()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn activity_after_each_step_is_its_snapshot_and_its_pushes() {
    let (h, mut app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    assert!(sub.model.items.is_empty());

    // An approve: the action's item, sending while b1 holds the Post.
    let held = ActionAnswer::Held(Box::new(posted("slack:msg:D1:1.1")));
    let p1 = reply_approved(&h, &mut app, &fake, held).await;
    sub.check(&h, "the approve").await;
    let item = sub.model.items.values().next().unwrap().clone();
    assert_eq!(
        (
            item["item"]["type"].as_str(),
            item["item"]["proposal"]["id"].as_str()
        ),
        (Some("action"), Some(p1.as_str())),
        "{item}"
    );
    let id = item["id"].as_str().unwrap().to_owned();
    assert_eq!(item_state(&sub.model.items, &id), "sending");

    // Posted: the same item again, sent.
    fake.release_actions();
    until_state(&mut app, &p1, "sent").await;
    let pushes = sub.check(&h, "the post").await;
    assert!(
        pushes.iter().any(|p| p["data"]["id"] == id.as_str()),
        "{pushes:?}"
    );
    assert_eq!(item_state(&sub.model.items, &id), "sent");

    // The reply b1 posted, ingested as your own event: its result. Then Marco answers it.
    let (status, body) = h
        .push(
            "b1",
            "/v1/events",
            &in_thread("slack:msg:D1:1.1", "2026-12-15T10:06:00Z", "me", true),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    sub.check(&h, "your reply").await;
    let (status, body) = h
        .push(
            "b1",
            "/v1/events",
            &in_thread("slack:msg:D1:1.2", "2026-12-15T10:07:00Z", "Marco", false),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let pushes = sub.check(&h, "Marco's answer").await;
    assert!(
        pushes.iter().any(|p| p["data"]["id"] == id.as_str()
            && p["data"]["item"]["answered"]["by"]["name"] == "Marco"),
        "{pushes:?}"
    );

    // A dismissal and a reject: an item each, the newest first.
    let p2 = propose(&mut app, "k2").await;
    app.ok("proposals.dismiss", json!({"id": p2})).await;
    sub.check(&h, "the dismissal").await;
    let p3 = propose(&mut app, "k3").await;
    app.ok("proposals.reject", json!({"id": p3})).await;
    sub.check(&h, "the reject").await;
    let (_, fresh) = fresh_page(&h).await;
    assert_eq!(
        fresh
            .iter()
            .map(|i| i["item"]["proposal"]["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [p3.as_str(), p2.as_str(), p1.as_str()],
        "newest first"
    );
    assert_eq!(fresh[0]["item"]["type"], "disposition");
    assert_eq!(fresh[1]["item"]["type"], "disposition");
    h.stop_now().await;
}

/// A fresh `activity` snapshot's `seq` and items, in its order.
async fn fresh_page(h: &Harness) -> (u64, Vec<Value>) {
    let mut c = h.client("armctl").await;
    let subscribed = c.ok("subscribe", json!({"topic": "activity"})).await;
    (
        subscribed["seq"].as_u64().unwrap(),
        subscribed["snapshot"]["items"].as_array().unwrap().clone(),
    )
}

// A bridge's settings ----------------------------------------------------------------------------

/// b1 says its state is `state`, on both roads: its health answers say it too, before it is
/// pushed. A health answer that said otherwise after the push would be the bridge's latest
/// word, and a health round lands every 200 ms.
async fn says(h: &Harness, fake: &Fake, state: &str) {
    let said = json!({"state": state, "message": format!("b1 is {state}")});
    fake.set_health(said.clone());
    let (status, body) = h.push("b1", "/v1/status", &said).await;
    assert_eq!(status, 204, "{body}");
}

/// The next push that is a row's change (`row` or `removed`), the summaries before it read.
async fn next_row(sub: &mut Sub) -> Value {
    loop {
        let push = sub.next().await;
        if push["data"]["change"] != "summary" {
            return push;
        }
    }
}

/// The rows of a fresh Inbox that suggest finishing b1's setup.
async fn setup_cards(h: &Harness) -> Vec<Value> {
    let (_, model) = fresh(h, "inbox").await;
    model
        .items
        .into_values()
        .filter(|r| r["what"]["suggestion"] == "bridge.setup" && r["what"]["bridge"] == "b1")
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_needing_its_settings_has_its_card_until_it_doesnt() {
    let (h, mut app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "inbox").await;
    let mut activity = Sub::new(&h, "activity").await;

    // Entering needs_settings: its card.
    says(&h, &fake, "needs_settings").await;
    let push = next_row(&mut sub).await;
    let row = &push["data"]["row"];
    assert_eq!(
        (
            push["data"]["change"].as_str(),
            row["what"]["suggestion"].as_str(),
            row["what"]["bridge"].as_str(),
            row["state"]["state"].as_str(),
        ),
        (
            Some("row"),
            Some("bridge.setup"),
            Some("b1"),
            Some("pending")
        ),
        "{push}"
    );
    let first = row["id"].as_str().unwrap().to_owned();
    sub.check(&h, "needs_settings").await;

    // Leaving it: withdrawn, gone from the Inbox.
    says(&h, &fake, "ok").await;
    let push = next_row(&mut sub).await;
    assert_eq!(
        (
            push["data"]["change"].as_str(),
            push["data"]["row"]["id"].as_str(),
            push["data"]["row"]["state"]["state"].as_str(),
        ),
        (Some("removed"), Some(first.as_str()), Some("withdrawn")),
        "{push}"
    );
    sub.check(&h, "ok again").await;

    // Needing them again: a card again, accepted.
    says(&h, &fake, "needs_settings").await;
    let push = next_row(&mut sub).await;
    let second = push["data"]["row"]["id"].as_str().unwrap().to_owned();
    assert_ne!(second, first);
    // Only the app accepts: api_activity.rs refuses armctl, with the app elsewhere.
    let accepted = app.ok("suggestions.accept", json!({"id": second})).await;
    assert_eq!(accepted["state"]["state"], "accepted", "{accepted}");
    let push = next_row(&mut sub).await;
    assert_eq!(
        (
            push["data"]["change"].as_str(),
            push["data"]["row"]["state"]["state"].as_str(),
        ),
        (Some("removed"), Some("accepted")),
        "{push}"
    );
    sub.check(&h, "accepted").await;
    // Its acceptance is in Activity, and pushed.
    activity.check(&h, "accepted").await;
    let accepted: Vec<&Value> = activity
        .model
        .items
        .values()
        .filter(|i| i["item"]["proposal"]["id"] == second.as_str())
        .collect();
    assert_eq!(accepted.len(), 1, "{:?}", activity.model.items);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn at_start_each_bridge_s_settled_status_is_told_again() {
    let (mut h, _app, fake) = setup(Options::default()).await;
    says(&h, &fake, "needs_settings").await;
    until("b1's card", async || setup_cards(&h).await.len() == 1).await;
    let card = setup_cards(&h).await[0]["id"].clone();

    // Started again still needing them: the same card, no second.
    h.restart().await;
    settled(&h, "needs_settings").await;
    let cards = setup_cards(&h).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["id"], card);

    // Started again not needing them any more: once b1's health says so, the card is
    // withdrawn. The stored hello alone leaves it starting.
    fake.set_health(json!({"state": "ok"}));
    h.restart().await;
    until("the card withdrawn", async || {
        setup_cards(&h).await.is_empty()
    })
    .await;
    h.stop_now().await;
}

/// Waits for b1's status to read `state`. The task tells core at the end of the same turn, so
/// the next ask's snapshot holds what that changed.
async fn settled(h: &Harness, state: &str) {
    let mut c = h.client("armctl").await;
    until(&format!("b1 {state}"), async || {
        c.ok("bridges.get", json!({"id": "b1"})).await["status"]["state"] == state
    })
    .await;
}

/// The pushes on `activity` until one is the item `id` and `done` holds of it.
async fn until_pushed(c: &mut Client, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    loop {
        let push = c.push().await;
        assert_eq!(push["topic"], "activity", "{push}");
        if push["data"]["id"] == id && done(&push["data"]) {
            return push["data"].clone();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_older_than_the_page_is_pushed_when_it_changes() {
    let (h, mut app, fake) = setup(Options::default()).await;
    // Two actions: one sent, one whose post b1 answered 409, so its outcome isn't known.
    let sent = replied(&h, &mut app, &fake).await;
    fake.answer_post(ActionAnswer::Json(
        409,
        json!({"error": {"code": "conflict", "message": "the bridge's words"}}),
    ));
    let unsure = propose(&mut app, "k9").await;
    let approve = approval(&mut app, &unsure).await;
    app.ok("proposals.approve", approve).await;
    until_state(&mut app, &unsure, "unknown").await;
    // A page of dismissals after them: both are older than the snapshot's page.
    for n in 0..armageddon_proto::local_api::proposals::PAGE {
        let p = propose(&mut app, &format!("d{n}")).await;
        app.ok("proposals.dismiss", json!({"id": p})).await;
    }
    let all = app.ok("activity.list", json!({"limit": 200})).await["items"]
        .as_array()
        .unwrap()
        .clone();
    let of = |proposal: &str| {
        all.iter()
            .find(|i| i["item"]["proposal"]["id"] == proposal)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (sent_item, unsure_item) = (of(&sent), of(&unsure));
    let mut c = h.client("armctl").await;
    let snapshot = c.ok("subscribe", json!({"topic": "activity"})).await["snapshot"].clone();
    let shown: Vec<&Value> = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| &i["id"])
        .collect();
    assert!(!shown.contains(&&json!(sent_item)) && !shown.contains(&&json!(unsure_item)));

    // An answer to the old reply: core names its item.
    for (id, at, who, me) in [
        ("slack:msg:D1:1.1", "2026-12-15T10:06:00Z", "me", true),
        ("slack:msg:D1:1.2", "2026-12-15T10:07:00Z", "Marco", false),
    ] {
        let (status, body) = h
            .push("b1", "/v1/events", &in_thread(id, at, who, me))
            .await;
        assert_eq!(status, 200, "{body}");
    }
    until_pushed(&mut c, &sent_item, |i| {
        i["item"]["answered"]["by"]["name"] == "Marco"
    })
    .await;

    // The old unknown action checked, and b1 says it succeeded: its proposal moved.
    fake.answer_get(ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": null
        }}),
    ));
    let key = app.ok("proposals.get", json!({"id": unsure})).await["brief"]["state"]["approval"]
        ["idempotency_key"]
        .clone();
    app.ok(
        "bridges.check_action",
        json!({"bridge": "b1", "idempotency_key": key}),
    )
    .await;
    until_pushed(&mut c, &unsure_item, |i| {
        i["item"]["proposal"]["state"]["state"] == "sent"
    })
    .await;
    h.stop_now().await;
}

/// The next line on `sub`'s connection is `lagged` on `activity`.
async fn lagged(sub: &mut Sub) {
    let line = sub.c.push().await;
    assert_eq!(
        (line["topic"].as_str(), line["data"]["topic"].as_str()),
        (Some("lagged"), Some(sub.topic)),
        "{line}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn archiving_a_workstream_tells_each_activity_subscriber_to_start_again() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let p1 = propose_with(
        &mut app,
        params("k1", false, Some("PAY-42"), jiff::Timestamp::now()),
    )
    .await;
    app.ok("proposals.dismiss", json!({"id": p1})).await;
    let ws = app.ok("workstreams.list", json!({})).await["workstreams"][0]["id"].clone();
    for (state, shown) in [("archived", 0), ("next", 1)] {
        let mut sub = Sub::new(&h, "activity").await;
        assert_eq!(sub.model.items.len(), 1 - shown, "before {state}");
        app.ok("workstreams.set_state", json!({"id": ws, "state": state}))
            .await;
        lagged(&mut sub).await;
        // Subscribed again, as the protocol says: what a fresh snapshot holds.
        let again = Sub::new(&h, "activity").await;
        let (_, fresh) = fresh(&h, "activity").await;
        assert_eq!(again.model, fresh, "after {state}");
        assert_eq!(fresh.items.len(), shown, "after {state}");
    }
    // A state that neither enters nor leaves Archived tells nothing.
    let mut sub = Sub::new(&h, "activity").await;
    app.ok("workstreams.set_state", json!({"id": ws, "state": "doing"}))
        .await;
    let p2 = propose(&mut app, "k2").await;
    app.ok("proposals.dismiss", json!({"id": p2})).await;
    let push = sub.next().await;
    assert_eq!(push["data"]["item"]["proposal"]["id"], p2, "{push}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_activity_subscriber_made_between_a_change_and_its_push_has_it_once() {
    let (h, mut app, _fake, mut hold) = held().await;
    let mut before = Sub::new(&h, "activity").await;
    hold.send_replace(true);
    let p1 = propose(&mut app, "k1").await;
    app.ok("proposals.dismiss", json!({"id": p1})).await;
    let socket = h.socket.clone();
    let between = tokio::spawn(async move {
        let mut c = Client::connect(&socket).await;
        c.hello("armctl").await;
        let subscribed = c.ok("subscribe", json!({"topic": "activity"})).await;
        (c, subscribed)
    });
    // Its subscribe waits for the held task, which drains the change first once let go.
    hold.waiting(1).await;
    hold.send_replace(false);
    let (c, subscribed) = between.await.unwrap();
    let mut between = Sub {
        topic: "activity",
        c,
        seq: subscribed["seq"].as_u64().unwrap(),
        model: Model::of("activity", &subscribed["snapshot"]),
    };
    assert_eq!(between.model.items.len(), 1, "{subscribed}");
    let p2 = propose(&mut app, "k2").await;
    app.ok("proposals.dismiss", json!({"id": p2})).await;
    before.check(&h, "the change and another").await;
    let pushes = between.check(&h, "another").await;
    let pushed: Vec<&Value> = pushes
        .iter()
        .map(|p| &p["data"]["item"]["proposal"]["id"])
        .collect();
    assert_eq!(pushed, [&json!(p2)], "{pushes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_one_drain_are_pushed_oldest_first() {
    let (h, mut app, _fake, hold) = held().await;
    let mut sub = Sub::new(&h, "activity").await;
    hold.send_replace(true);
    let mut dismissed = Vec::new();
    for key in ["k1", "k2", "k3"] {
        let p = propose(&mut app, key).await;
        app.ok("proposals.dismiss", json!({"id": p})).await;
        dismissed.push(json!(p));
    }
    // Let go, the task drains the three in one read.
    hold.send_replace(false);
    let pushes = sub.check(&h, "three dismissals").await;
    let pushed: Vec<&Value> = pushes
        .iter()
        .map(|p| &p["data"]["item"]["proposal"]["id"])
        .collect();
    assert_eq!(pushed, dismissed.iter().collect::<Vec<_>>(), "{pushes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inbox_whose_read_fails_tells_its_subscribers_to_start_again() {
    let _breaking = BREAKING.lock().await;
    common::api::log();
    let (h, mut app, _fake) = setup(Options::default()).await;
    let p1 = propose(&mut app, "k1").await;
    let mut sub = Sub::new(&h, "inbox").await;
    let before = failures("the Inbox");

    // p1 unreadable, and a change: the read fails, and the subscriber is told to start again.
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    let p2 = propose(&mut app, "k2").await;
    lagged(&mut sub).await;
    // It comes back, and is refused while the row is unreadable.
    refused(&h, "inbox", "the Inbox couldn't be read").await;
    // More changes while it stays unreadable: refused still, and nothing more logged. Each
    // subscribe is answered after the task has read the changes before it.
    let p3 = propose(&mut app, "k3").await;
    app.ok("proposals.dismiss", json!({"id": p2})).await;
    refused(&h, "inbox", "the Inbox couldn't be read").await;
    assert_eq!(failures("the Inbox"), before + 1, "one line per failure");

    // Put right: a subscribe has the rows as they are now.
    let good = r#"UPDATE proposals SET state = '{"state":"pending"}' WHERE id = ?1"#;
    store_sql(&h, good, &[&p1]);
    let sub = Sub::new(&h, "inbox").await;
    let (_, fresh) = fresh(&h, "inbox").await;
    assert_eq!(sub.model, fresh);
    let mut shown: Vec<&String> = sub.model.items.keys().collect();
    shown.sort();
    let mut want = vec![&p1, &p3];
    want.sort();
    assert_eq!(shown, want);
    assert!(common::api::log().contains("the Inbox reads again"));
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn workstreams_whose_read_fails_tell_their_subscribers_to_start_again() {
    let _breaking = BREAKING.lock().await;
    common::api::log();
    let (h, mut app, _fake) = setup(Options::default()).await;
    propose_with(
        &mut app,
        params("k1", false, Some("w1"), jiff::Timestamp::now()),
    )
    .await;
    let ws = app.ok("workstreams.list", json!({})).await["workstreams"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut sub = Sub::new(&h, "workstreams").await;
    let before = failures("the workstreams");
    let good = stored(&h, "workstreams", "state", &ws);

    store_sql(&h, BAD_WORKSTREAM, &[&ws]);
    propose_with(
        &mut app,
        params("k2", false, Some("w2"), jiff::Timestamp::now()),
    )
    .await;
    lagged(&mut sub).await;
    refused(&h, "workstreams", "the workstreams couldn't be read").await;
    propose_with(
        &mut app,
        params("k3", false, Some("w3"), jiff::Timestamp::now()),
    )
    .await;
    refused(&h, "workstreams", "the workstreams couldn't be read").await;
    assert_eq!(
        failures("the workstreams"),
        before + 1,
        "one line per failure"
    );

    store_sql(
        &h,
        "UPDATE workstreams SET state = ?2 WHERE id = ?1",
        &[&ws, &good],
    );
    let sub = Sub::new(&h, "workstreams").await;
    let (_, fresh) = fresh(&h, "workstreams").await;
    assert_eq!(sub.model, fresh);
    assert_eq!(sub.model.items.len(), 3, "{:?}", sub.model.items);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn activity_whose_read_fails_tells_its_subscribers_to_start_again() {
    let _breaking = BREAKING.lock().await;
    common::api::log();
    let (h, mut app, _fake, hold) = held().await;
    let mut sub = Sub::new(&h, "activity").await;
    let before = failures("Activity");

    // Dismissed while the task is held, then made unreadable before it drains: the drain's
    // read of it fails, and nothing of it is pushed.
    hold.send_replace(true);
    let p1 = propose(&mut app, "k1").await;
    app.ok("proposals.dismiss", json!({"id": p1})).await;
    let good = stored(&h, "proposals", "state", &p1);
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    hold.send_replace(false);
    lagged(&mut sub).await;
    // A subscribe reads the page, which holds that item: refused, and nothing more logged.
    refused(&h, "activity", "Activity couldn't be read").await;
    refused(&h, "activity", "Activity couldn't be read").await;
    assert_eq!(failures("Activity"), before + 1, "one line per failure");

    store_sql(
        &h,
        "UPDATE proposals SET state = ?2 WHERE id = ?1",
        &[&p1, &good],
    );
    let sub = Sub::new(&h, "activity").await;
    let (_, fresh) = fresh(&h, "activity").await;
    assert_eq!(sub.model, fresh);
    assert_eq!(sub.model.items.len(), 1);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn activity_reads_again_only_once_an_old_unreadable_item_reads() {
    let _breaking = BREAKING.lock().await;
    let start = common::api::log().len();
    let (h, mut app, _fake) = setup(Options::default()).await;
    let p1 = propose(&mut app, "k1").await;
    app.ok("proposals.dismiss", json!({"id": p1})).await;
    let mut sub = Sub::new(&h, "activity").await;
    let good = stored(&h, "proposals", "state", &p1);
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    let since = || common::api::log().get(start..).unwrap().to_owned();
    // Rounds of a refused subscribe, then a new item, whose drain reads (it is new): one
    // failure, never said to end, while the old item can't be read.
    for n in 2..=4 {
        refused(&h, "activity", "Activity couldn't be read").await;
        let p = propose(&mut app, &format!("k{n}")).await;
        app.ok("proposals.dismiss", json!({"id": p})).await;
    }
    refused(&h, "activity", "Activity couldn't be read").await;
    lagged(&mut sub).await;
    let failed = "Activity couldn't be read; its subscribers are told to start again";
    assert_eq!(since().matches(failed).count(), 1, "{}", since());
    assert!(!since().contains("Activity reads again"), "{}", since());

    // Mended: the next subscribe has the page, and Activity reads again, said once.
    store_sql(
        &h,
        "UPDATE proposals SET state = ?2 WHERE id = ?1",
        &[&p1, &good],
    );
    let again = Sub::new(&h, "activity").await;
    assert_eq!(again.model.items.len(), 4, "{:?}", again.model.items);
    Sub::new(&h, "activity").await;
    assert_eq!(since().matches("Activity reads again").count(), 1);
    assert_eq!(since().matches(failed).count(), 1);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscribe_that_cant_read_activity_tells_the_others_to_start_again() {
    let _breaking = BREAKING.lock().await;
    common::api::log();
    let (h, mut app, _fake) = setup(Options::default()).await;
    let p1 = propose(&mut app, "k1").await;
    app.ok("proposals.dismiss", json!({"id": p1})).await;
    let mut sub = Sub::new(&h, "activity").await;
    assert_eq!(sub.model.items.len(), 1);
    let before = failures("Activity");
    // Unreadable with nothing changed: the next subscribe's page fails, and Activity is lost
    // for the subscriber before it too.
    let good = stored(&h, "proposals", "state", &p1);
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    refused(&h, "activity", "Activity couldn't be read").await;
    lagged(&mut sub).await;
    refused(&h, "activity", "Activity couldn't be read").await;
    assert_eq!(failures("Activity"), before + 1, "one line per failure");
    store_sql(
        &h,
        "UPDATE proposals SET state = ?2 WHERE id = ?1",
        &[&p1, &good],
    );
    let again = Sub::new(&h, "activity").await;
    assert_eq!(again.model.items.len(), 1);
    assert!(common::api::log().contains("Activity reads again"));
    h.stop_now().await;
}

#[tokio::test]
async fn focus_leaves_countdown_and_sending_reachable_and_does_not_send() {
    let (h, mut app, fake) = setup(Options::default()).await;
    app.apply_autonomy(
        json!({"op": "set", "bridge":"b1","kind":"message.send","level":"countdown","seconds":600}),
    )
    .await;
    app.ok("focus.start", json!({})).await;
    let id = propose_with(
        &mut app,
        params("counting", true, None, jiff::Timestamp::now()),
    )
    .await;
    until_state(&mut app, &id, "counting_down").await;
    let mut sub = Sub::new(&h, "inbox").await;
    assert_eq!(sub.model.items[&id]["state"]["state"], "counting_down");
    assert!(sub.model.rest["focus"].get("held").is_none());
    app.ok("proposals.cancel_countdown", json!({"id":id})).await;
    sub.check(&h, "cancel").await;
    assert_eq!(sub.model.items[&id]["state"]["state"], "pending");
    assert_eq!(sub.model.rest["focus"]["held"], 1);
    assert!(fake.action_calls().is_empty());

    // Explicitly approve a second action. Changing Focus while the bridge
    // is sending must leave the action visible and dispatch nothing else.
    fake.answer_post(ActionAnswer::Held(Box::new(succeeded())));
    let second = propose(&mut app, "second").await;
    let approve = approval(&mut app, &second).await;
    app.ok("proposals.approve", approve).await;
    fake.action_calls_reach(1).await;
    app.ok("focus.start", json!({"minutes":5})).await;
    sub.check(&h, "sending").await;
    assert_eq!(sub.model.items[&second]["state"]["state"], "sending");
    assert_eq!(sub.model.rest["focus"]["held"], 1);
    fake.release_actions();
    until_state(&mut app, &second, "sent").await;
    assert_eq!(fake.action_calls().len(), 1);
    h.stop_now().await;
}

/// A read can win the select against an expired timer, especially after resume.
#[tokio::test]
async fn a_bridge_read_observes_stale_scopes_even_before_the_timer_branch_runs() {
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, _fake, mut hold) = held_with(Options {
        timer: timer.clone(),
        ..Options::default()
    })
    .await;
    let before = app.ok("bridges.get", json!({"id": "b1"})).await;
    assert_eq!(before["coverage"]["stale"], 0, "{before}");
    let mut reader = h.app().await;
    hold.send_replace(true);
    // Wake the publisher and ensure it has entered the hold.
    propose(&mut app, "wake").await;
    let first = app.send("bridges.list", json!({})).await;
    hold.waiting(1).await;

    // Both 5-minute scopes have now exhausted their grace. Queue the read
    // before letting the publisher return to its select.
    timer.advance(Duration::from_secs(901));
    let id = reader.send("bridges.get", json!({"id": "b1"})).await;
    hold.waiting(2).await;
    hold.send_replace(false);
    let after = reader.reply(id).await;
    assert_eq!(after["result"]["coverage"]["stale"], 2, "{after}");
    let list = app.reply(first).await;
    assert_eq!(
        list["result"]["bridges"][0]["coverage"]["stale"], 2,
        "{list}"
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn create_after_disconnect_publishes_the_head_and_only_the_matching_withdrawal_once() {
    let (h, mut app, fake) = setup(Options::default()).await;
    let assigned = |n| {
        let mut event = common::event(n);
        event["kind"] = json!("ticket.assigned");
        event["subject"] = json!(format!("slack:ticket:PAY-{n}"));
        event["subject_title"] = json!(format!("PAY-{n} work"));
        event
    };
    let batch = json!({"events":[assigned(57),assigned(58)]});
    assert_eq!(h.push("b1", "/v1/events", &batch).await.0, 200);
    let link = app.select_link("PAY-57").await;
    let params = json!({"key":"lost-answer","title":"My ticket","links":[link]});
    let mut inbox = Sub::new(&h, "inbox").await;
    let mut board = Sub::new(&h, "workstreams").await;
    let mut activity = Sub::new(&h, "activity").await;
    assert!(board.model.items.is_empty());
    let mut expected = inbox.model.items.clone();
    assert_eq!(expected.len(), 2);
    let id = expected
        .iter()
        .find(|(_, r)| r["what"]["title"] == "PAY-57 work")
        .unwrap()
        .0
        .clone();
    expected.remove(&id);

    // Keep the writer occupied through disconnect. A second hello is answered
    // inline, proving the connection dispatched the preceding call.
    let mut gone = h.app().await;
    let (release, gate) = common::hold_writer(h.daemon().store().clone()).await;
    gone.send("workstreams.create", params.clone()).await;
    assert!(gone.hello("app").await.get("result").is_some());
    drop(gone);
    release.send(()).unwrap();
    gate.await.unwrap();

    let pushed = board.next().await;
    let head = &pushed["data"]["workstream"];
    assert_eq!(head["title"], "My ticket");
    assert_eq!(inbox.next().await["data"]["row"]["id"], id);
    inbox.check(&h, "withdrawal").await;
    assert_eq!(inbox.model.items, expected);
    let withdrawn = app.ok("proposals.get", json!({"id":id})).await;
    assert_eq!(withdrawn["brief"]["state"]["state"], "withdrawn");
    assert_eq!(
        app.ok("workstreams.get", json!({"id":head["id"]})).await["head"],
        *head
    );
    assert!(board.check(&h, "created once").await.is_empty());
    assert!(activity.check(&h, "local create").await.is_empty());

    let mut cli = h.client("armctl").await;
    assert_eq!(cli.ok("workstreams.create", params.clone()).await, *head);
    let mut different = params;
    different["title"] = json!("Different");
    assert_eq!(
        cli.err("workstreams.create", different).await["code"],
        "conflict"
    );
    for sub in [&mut inbox, &mut board, &mut activity] {
        assert!(sub.check(&h, "replay and conflict").await.is_empty());
    }
    assert!(fake.action_calls().is_empty() && fake.requests().is_empty());
    h.stop_now().await;
}
