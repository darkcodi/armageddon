//! The `inbox`, `workstreams` and `notifications` topics (plan §3.3): after each change, a
//! subscriber's snapshot and the pushes after it are a fresh snapshot of the same `seq`; the
//! summary is pushed only when it changes; notices come once each, in order, the carry's ones
//! even when the change came and went while the topics task was held; `lagged` past capacity;
//! and midnight turns `decided_today`.
//!
//! Each daemon is in-process with `--dev`, and one URL bridge `b1` played by a fake.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddond::api::topics::Hold;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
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

/// A topic's state as a client keeps it: rows (or workstreams) by id, and the rest.
#[derive(Debug, PartialEq)]
struct Model {
    items: BTreeMap<String, Value>,
    rest: Value,
}

impl Model {
    fn of(topic: &str, snapshot: &Value) -> Self {
        let (list, id) = match topic {
            "inbox" => ("rows", "id"),
            "workstreams" => ("workstreams", "id"),
            other => panic!("{other}"),
        };
        let items = snapshot
            .get(list)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|i| (i[id].as_str().unwrap().to_owned(), i.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut rest = snapshot.clone();
        rest.as_object_mut().unwrap().remove(list);
        // `more` isn't pushed: the snapshot alone carries it.
        rest.as_object_mut().unwrap().remove("more");
        Self { items, rest }
    }

    fn apply(&mut self, push: &Value) {
        let data = &push["data"];
        match (
            push["topic"].as_str().unwrap(),
            data["change"].as_str().unwrap(),
        ) {
            ("inbox", "row") => {
                let row = &data["row"];
                self.items
                    .insert(row["id"].as_str().unwrap().to_owned(), row.clone());
            }
            ("inbox", "removed") => {
                self.items.remove(data["row"]["id"].as_str().unwrap());
            }
            ("inbox", "summary") => self.rest = data["summary"].clone(),
            ("workstreams", "changed") => {
                let head = &data["workstream"];
                self.items
                    .insert(head["id"].as_str().unwrap().to_owned(), head.clone());
            }
            ("workstreams", "removed") => {
                self.items.remove(data["id"].as_str().unwrap());
            }
            other => panic!("{other:?}"),
        }
    }
}

/// A subscriber to `inbox` or `workstreams` that keeps the topic's state from its snapshot and
/// pushes.
struct Sub {
    topic: &'static str,
    c: Client,
    seq: u64,
    model: Model,
}

impl Sub {
    async fn new(h: &Harness, topic: &'static str) -> Self {
        let mut c = h.client("armctl").await;
        let subscribed = c.ok("subscribe", json!({"topic": topic})).await;
        Self {
            topic,
            seq: subscribed["seq"].as_u64().unwrap(),
            model: Model::of(topic, &subscribed["snapshot"]),
            c,
        }
    }

    /// Reads and applies the next push.
    async fn next(&mut self) -> Value {
        let push = self.c.push().await;
        assert_eq!(push["topic"], self.topic, "{push}");
        assert_eq!(push["seq"].as_u64().unwrap(), self.seq + 1, "a gap: {push}");
        self.seq += 1;
        self.model.apply(&push);
        push
    }

    /// Reads and applies the pushes up to `seq`; how many.
    async fn catch_up(&mut self, seq: u64) -> Vec<Value> {
        let mut pushes = Vec::new();
        while self.seq < seq {
            let push = self.c.push().await;
            assert_eq!(push["topic"], self.topic, "{push}");
            assert_eq!(push["seq"].as_u64().unwrap(), self.seq + 1, "a gap: {push}");
            self.seq += 1;
            self.model.apply(&push);
            pushes.push(push);
        }
        pushes
    }

    /// Takes a fresh snapshot, reads up to its `seq`, and checks the two agree: the pushes read.
    async fn check(&mut self, h: &Harness, what: &str) -> Vec<Value> {
        let (seq, fresh) = fresh(h, self.topic).await;
        let pushes = self.catch_up(seq).await;
        assert_eq!(self.model, fresh, "{} after {what}", self.topic);
        pushes
    }
}

/// A new subscriber's `seq` and state.
async fn fresh(h: &Harness, topic: &str) -> (u64, Model) {
    let mut c = h.client("armctl").await;
    let subscribed = c.ok("subscribe", json!({"topic": topic})).await;
    (
        subscribed["seq"].as_u64().unwrap(),
        Model::of(topic, &subscribed["snapshot"]),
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
    // The watched event comes: the watch ends.
    let (status, body) = h.push("b1", "/v1/events", &common::events(1..2)).await;
    assert_eq!(status, 200, "{body}");
    sub.check(&h, "a watch ending").await;
    a.ok("workstreams.set_state", json!({"id": ws, "state": "done"}))
        .await;
    let pushes = sub.check(&h, "done").await;
    assert_eq!(changes(&pushes), ["removed"]);
    assert!(sub.model.items.is_empty());
}

/// The notices up to the first that `last` matches.
async fn notices_until(c: &mut Client, last: impl Fn(&Value) -> bool) -> Vec<(String, String)> {
    let mut notices = Vec::new();
    loop {
        let push = c
            .push_where("a notice", |p| p["topic"] == "notifications")
            .await;
        let data = &push["data"];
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
    a.ok(
        "autonomy.set",
        json!({"bridge": "b1", "kind": "message.send", "level": "countdown", "seconds": 600}),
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
    a.ok(
        "autonomy.set",
        json!({"bridge": "b1", "kind": "message.send", "level": "auto", "confirmed": true}),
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
    let (hold, held) = watch::channel(false);
    let (waiting_tx, waiting) = watch::channel(0);
    let (h, app, fake) = setup(Options {
        topics_hold: Some(Hold {
            held,
            waiting: Arc::new(waiting_tx),
        }),
        ..Options::default()
    })
    .await;
    (h, app, fake, Holding { hold, waiting })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_sent_while_the_task_is_held_gives_one_sent() {
    let (h, mut app, fake, hold) = held().await;
    let a = &mut app;
    let mut sub = h.client("armctl").await;
    sub.ok("subscribe", json!({"topic": "notifications"})).await;
    a.ok(
        "autonomy.set",
        json!({"bridge": "b1", "kind": "message.send", "level": "auto", "confirmed": true}),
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
    let a = &mut app;
    let mut sub = h.client("armctl").await;
    sub.ok("subscribe", json!({"topic": "notifications"})).await;
    a.ok(
        "autonomy.set",
        json!({"bridge": "b1", "kind": "message.send", "level": "countdown", "seconds": 1}),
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
    propose_with(
        a,
        params("k1", false, Some("PAY-42"), jiff::Timestamp::now()),
    )
    .await;
    let mut sub = Sub::new(&h, "inbox").await;
    let ws = a.ok("workstreams.list", json!({})).await["workstreams"][0]["id"].clone();
    // Marks the proposals; changes nothing the Inbox shows.
    a.ok("workstreams.mark_looked", json!({"id": ws})).await;
    let pushes = sub.check(&h, "a mark that changes nothing").await;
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

#[tokio::test(flavor = "multi_thread")]
async fn an_inbox_subscriber_past_capacity_is_told_lagged() {
    let (h, mut app, _fake) = setup(Options {
        topic_capacity: 8,
        ..Options::default()
    })
    .await;
    let mut slow = h.client("armctl").await;
    let start = slow.ok("subscribe", json!({"topic": "inbox"})).await["seq"]
        .as_u64()
        .unwrap();
    // Each proposal is a row and a summary; the slow subscriber reads nothing meanwhile, until
    // its socket and queue are full and the topic leaves it behind.
    for i in 0..2000 {
        let mut p = params(&format!("k{i}"), false, None, jiff::Timestamp::now());
        p["packet"]["why_now"] = json!(format!("{i} {}", "x".repeat(190)));
        propose_with(&mut app, p).await;
    }
    let mut last = start;
    loop {
        let line = slow.push().await;
        if line["topic"] == "lagged" {
            assert_eq!(line["data"]["topic"], "inbox", "{line}");
            assert!(line["data"]["missed"].as_u64().unwrap() > 0, "{line}");
            break;
        }
        assert_eq!(line["seq"].as_u64().unwrap(), last + 1, "{line}");
        last += 1;
    }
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

    // A later read that fails keeps the last good state: answered, and not as empty.
    store_sql(&h, BAD_PROPOSAL, &[&p1]);
    let mut app = h.app().await;
    let p2 = propose(&mut app, "k2").await;
    let (_, model) = fresh(&h, "inbox").await;
    assert_eq!(model.items.keys().collect::<Vec<_>>(), [&p1], "{p2}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn workstreams_that_cant_be_read_are_refused_never_shown_empty() {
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
    store_sql(
        &h,
        "UPDATE workstreams SET state = 'nonsense' WHERE id = ?1",
        &[&ws],
    );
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
    let (h, _app, _fake) = setup(Options::default()).await;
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
