//! Attention and Focus through the socket. Use the machine's calendar like the
//! daemon, but move only the test clock. All data and bridge calls are local.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddon_proto::local_api::Attention;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, url};
use common::fake::Fake;
use common::topics::Sub;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde_json::{Value, json};

fn local(hour: i8, minute: i8) -> Timestamp {
    TimeZone::system()
        .to_ambiguous_timestamp(jiff::civil::date(2026, 12, 15).at(hour, minute, 0, 0))
        .earlier()
        .unwrap()
}

async fn setup(at: Timestamp) -> (Harness, Client, Arc<ManualTimer>, Fake) {
    let clock = Arc::new(ManualTimer::new(at));
    let h = Harness::start(Options {
        dev: true,
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("b1", "Test", &fake.url))
        .await;
    let mut hello = common::hello(&fake.url);
    hello["event_kinds"] = json!(["message.dm", "alert.fired"]);
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    (h, app, clock, fake)
}

async fn propose(
    app: &mut Client,
    key: &str,
    at: Timestamp,
    event: Option<&Value>,
    board: bool,
) -> String {
    let target = if board {
        json!({"target":"new","title":"Release"})
    } else {
        json!({"target":"none"})
    };
    let events: Vec<_> = event.map(|e| &e["id"]).into_iter().collect();
    app.ok(
        "dev.propose",
        json!({
            "key":key,"workstream":target,"bridge":"b1","kind":"test.echo","payload":{"text":key},
            "packet":{"why_now":"test","provenance":{"by":"dev"},"prepared_at":at.to_string()},
            "context":{"events":events}
        }),
    )
    .await["proposal"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn push(h: &Harness, event: &Value) {
    let (status, body) = h.push("b1", "/v1/events", &json!({"events":[event]})).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.get("rejected").is_none_or(|a| a == &json!([])),
        "{body}"
    );
}

async fn set(app: &mut Client, settings: &Value) -> Value {
    app.ok("attention.set", json!({"attention":settings})).await
}

async fn settings(app: &mut Client) -> Value {
    app.ok("attention.get", json!({})).await
}

#[tokio::test]
async fn armctl_can_read_and_stop_but_cannot_set_start_or_finish_first_run() {
    let mut h = Harness::start(Options::default()).await;
    h.app().await.ok("focus.start", json!({})).await;
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut c = h.client("armctl").await;
    assert_eq!(settings(&mut c).await, json!(Attention::default()));
    let inbox = json!({"topic":"inbox"});
    assert!(
        c.ok("subscribe", inbox.clone()).await["snapshot"]
            .get("focus")
            .is_some()
    );
    assert_eq!(c.ok("focus.stop", json!({})).await, json!({}));
    assert!(
        c.ok("subscribe", inbox).await["snapshot"]
            .get("focus")
            .is_none()
    );
    for method in ["attention.set", "focus.start", "first_run.done"] {
        let e = c.err(method, json!({"minutes":"invalid"})).await;
        assert_eq!(e["code"], "forbidden", "{method} {e}");
        assert_eq!(e["capability"], "decide");
    }
    h.stop_now().await;
}

#[tokio::test]
async fn revisions_first_run_and_focus_survive_restart_without_revival() {
    let (mut h, mut app, clock, _fake) = setup(local(12, 0)).await;
    assert!(
        app.ok("status", json!({}))
            .await
            .get("first_run_done_at")
            .is_none()
    );
    let mut form = settings(&mut app).await;
    form["focus"]["minutes"] = json!(0);
    let e = app.err("attention.set", json!({"attention":form})).await;
    assert_eq!(e["path"], "attention.focus.minutes");
    assert_eq!(
        app.err("focus.start", json!({"minutes":0})).await["path"],
        "minutes"
    );
    form["focus"]["minutes"] = json!(15);
    let saved = set(&mut app, &form).await;
    assert_eq!(saved["revision"], 1);
    assert_eq!(
        app.err("attention.set", json!({"attention":form})).await["code"],
        "conflict"
    );
    app.ok("first_run.done", json!({})).await;
    let at = clock.now();
    let focus = app.ok("focus.start", json!({})).await;
    assert_eq!(
        focus["until"],
        (at + SignedDuration::from_mins(15)).to_string()
    );
    drop(app);
    h.restart().await;
    let mut app = h.app().await;
    clock.advance(Duration::from_secs(60));
    app.ok("first_run.done", json!({})).await;
    assert_eq!(
        app.ok("status", json!({})).await["first_run_done_at"],
        at.to_string()
    );
    assert_eq!(settings(&mut app).await, saved);
    assert_eq!(Sub::new(&h, "inbox").await.model.rest["focus"], focus);
    h.stop().await;
    clock.advance(Duration::from_secs(15 * 60));
    h.restart().await;
    assert!(
        Sub::new(&h, "inbox")
            .await
            .model
            .rest
            .get("focus")
            .is_none()
    );
    clock.set(at + SignedDuration::from_mins(2));
    assert!(
        Sub::new(&h, "inbox")
            .await
            .model
            .rest
            .get("focus")
            .is_none()
    );
    h.stop_now().await;
}

#[tokio::test]
async fn replacement_expiry_and_clock_rollback_change_only_the_summary() {
    let (h, mut app, clock, _fake) = setup(local(12, 0)).await;
    let id = propose(&mut app, "first", clock.now(), None, false).await;
    let mut sub = Sub::new(&h, "inbox").await;
    let row = sub.model.items[&id].clone();
    let first = app.ok("focus.start", json!({"minutes":1})).await;
    assert_eq!(first["held"], 1);
    sub.check(&h, "start").await;
    assert_eq!(sub.model.rest["focus"], first);
    let next = app.ok("focus.start", json!({"minutes":2})).await;
    clock.advance(Duration::from_secs(60));
    sub.check(&h, "old deadline").await;
    assert_eq!(sub.model.rest["focus"], next);
    assert_eq!(sub.model.rest["needs_you"], 1);
    clock.advance(Duration::from_secs(60));
    let push = sub.next().await;
    assert_eq!(push["data"]["change"], "summary");
    assert!(sub.model.rest.get("focus").is_none());
    app.ok("focus.start", json!({})).await;
    sub.check(&h, "again").await;
    clock.set(local(11, 58));
    sub.check(&h, "before focus start").await;
    assert!(sub.model.rest.get("focus").is_none());
    clock.set(local(12, 5));
    sub.check(&h, "forward again").await;
    assert!(sub.model.rest.get("focus").is_none());
    assert_eq!(sub.model.items[&id], row);
    h.stop_now().await;
}

/// Read the same pending cards through both methods, one per page. A repeated
/// cursor cannot make this run past the number of rows in the fixture.
async fn check_proposal_reads(app: &mut Client, sub: &Sub) {
    let mut seen = std::collections::HashSet::new();
    let mut params = json!({"filter":"needs_you","limit":1});
    for _ in 0..sub.model.items.len() {
        let page = app.ok("proposals.list", params.clone()).await;
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        let row = &page["rows"][0];
        let id = row["id"].as_str().unwrap();
        assert!(seen.insert(id.to_owned()));
        assert_eq!(row, &sub.model.items[id]);
        let get = app.ok("proposals.get", json!({"id":id})).await;
        assert_eq!(&get["brief"], row);
        if seen.len() == sub.model.items.len() {
            assert!(page.get("next").is_none());
        } else {
            params["before"] = json!(page["next"].as_str().unwrap());
        }
    }
}

#[tokio::test]
async fn edited_and_deleted_events_change_reasons_and_held_without_a_new_decision() {
    let (h, mut app, clock, fake) = setup(local(12, 0)).await;
    let mut dm = common::event(1);
    dm["actor"] = json!({"id":"U","name":"Dana"});
    push(&h, &dm).await;
    let mut alert = common::event(2);
    alert["kind"] = json!("alert.fired");
    alert["fields"] = json!({"severity":"high"});
    push(&h, &alert).await;
    let d = propose(&mut app, "dm", clock.now(), Some(&dm), false).await;
    let a = propose(&mut app, "alert", clock.now(), Some(&alert), false).await;
    let mut sub = Sub::new(&h, "inbox").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(sub.model.items[&a]["breaks_through"]["severity"], "high");
    let mut form = settings(&mut app).await;
    form["focus"]["people"]["people"] = json!([{"bridge":"b1","actor":dm["actor"]}]);
    let saved = set(&mut app, &form).await;
    sub.check(&h, "enable Dana").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(
        sub.model.items[&d]["breaks_through"]["rule"],
        "direct_message"
    );
    app.ok("focus.start", json!({})).await;
    sub.check(&h, "two exceptions").await;
    assert!(sub.model.rest["focus"].get("held").is_none());
    // Severity alone is a duplicate, which still refreshes the evidence.
    alert["fields"]["severity"] = json!("low");
    push(&h, &alert).await;
    sub.check(&h, "severity refreshed").await;
    check_proposal_reads(&mut app, &sub).await;
    assert!(sub.model.items[&a].get("breaks_through").is_none());
    assert_eq!(sub.model.rest["focus"]["held"], 1);
    dm["deleted"] = json!(true);
    push(&h, &dm).await;
    sub.check(&h, "DM deleted").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(sub.model.rest["focus"]["held"], 2);
    assert_eq!(sub.model.rest["needs_you"], 2);
    assert_eq!(sub.model.items.len(), 2);
    alert["text"] = json!("new revision");
    alert["fields"]["severity"] = json!("critical");
    push(&h, &alert).await;
    sub.check(&h, "alert revised").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(sub.model.rest["focus"]["held"], 1);
    assert_eq!(
        sub.model.items[&a]["breaks_through"]["severity"],
        "critical"
    );
    app.ok("bridges.remove", json!({"id":"b1"})).await;
    sub.check(&h, "removal").await;
    assert!(
        sub.model
            .items
            .values()
            .all(|row| row.get("breaks_through").is_none())
    );
    let current = settings(&mut app).await;
    assert_ne!(current["revision"], saved["revision"]);
    assert_ne!(
        current["focus"]["people"]["people"],
        saved["focus"]["people"]["people"]
    );
    assert!(fake.action_calls().is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn an_overnight_focus_rechecks_the_due_date_before_expiring() {
    let (h, mut app, clock, fake) = setup(local(23, 59)).await;
    let mut form = settings(&mut app).await;
    form["focus"]["promises_due"] = json!(true);
    set(&mut app, &form).await;
    let id = propose(&mut app, "promise", clock.now(), None, true).await;
    app.ok("focus.start", json!({"minutes":4})).await;
    let mut sub = Sub::new(&h, "inbox").await;
    check_proposal_reads(&mut app, &sub).await;
    let ws = &sub.model.items[&id]["workstream"]["id"];
    app.ok(
        "commitments.add",
        json!({"workstream":ws,"text":"Review","due":"2026-12-16"}),
    )
    .await;
    sub.check(&h, "tomorrow").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(sub.model.rest["focus"]["held"], 1);
    clock.advance(Duration::from_secs(60));
    sub.next().await;
    sub.check(&h, "midnight").await;
    check_proposal_reads(&mut app, &sub).await;
    assert_eq!(
        sub.model.items[&id]["breaks_through"]["rule"],
        "promise_due"
    );
    assert!(sub.model.rest["focus"].get("held").is_none());
    assert_eq!(sub.model.rest["needs_you"], 1);
    clock.advance(Duration::from_secs(180));
    sub.next().await;
    sub.check(&h, "expired").await;
    check_proposal_reads(&mut app, &sub).await;
    assert!(sub.model.rest.get("focus").is_none());
    assert!(fake.action_calls().is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn quiet_hours_and_focus_filter_notices_only_and_never_replay() {
    let (h, mut app, clock, _fake) = setup(local(8, 59)).await;
    let mut form = settings(&mut app).await;
    form["notifications"]["decisions"] = json!("banner_and_sound");
    set(&mut app, &form).await;
    let mut sub = Sub::new(&h, "inbox").await;
    let mut notices = h.app().await;
    let topic = json!({"topic":"notifications"});
    let start = notices.ok("subscribe", topic.clone()).await["seq"]
        .as_u64()
        .unwrap();

    propose(&mut app, "quiet", clock.now(), None, false).await;
    sub.check(&h, "before work").await;
    assert_eq!(sub.model.items.len(), 1);
    assert_eq!(notices.ok("subscribe", topic.clone()).await["seq"], start);

    clock.advance(Duration::from_secs(60));
    let visible = propose(&mut app, "working", clock.now(), None, false).await;
    let notice = notices.push().await;
    assert_eq!(notice["data"]["proposal"]["id"], visible);
    assert_eq!(notice["data"]["show"], "banner_and_sound");

    app.ok("focus.start", json!({})).await;
    propose(&mut app, "held", clock.now(), None, false).await;
    let mut alert = common::event(3);
    alert["kind"] = json!("alert.fired");
    alert["fields"] = json!({"severity":"critical"});
    push(&h, &alert).await;
    let urgent = propose(&mut app, "break", clock.now(), Some(&alert), false).await;
    let notice = notices.push().await;
    assert_eq!(notice["data"]["proposal"]["id"], urgent);
    assert_eq!(
        notice["data"]["proposal"]["breaks_through"]["rule"],
        "alert"
    );
    sub.check(&h, "focused").await;
    assert_eq!(sub.model.items.len(), 4);
    assert_eq!(sub.model.rest["focus"]["held"], 3);
    assert_eq!(sub.model.rest["needs_you"], 4);
    app.ok("focus.stop", json!({})).await;
    sub.check(&h, "stop").await;
    assert!(sub.model.rest.get("focus").is_none());
    assert_eq!(
        notices.ok("subscribe", topic.clone()).await["seq"],
        start + 2
    );

    clock.set(local(18, 0));
    propose(&mut app, "evening", clock.now(), None, false).await;
    sub.check(&h, "end of work").await;
    assert_eq!(
        notices.ok("subscribe", topic.clone()).await["seq"],
        start + 2
    );
    let through = propose(&mut app, "evening break", clock.now(), Some(&alert), false).await;
    assert_eq!(notices.push().await["data"]["proposal"]["id"], through);
    h.stop_now().await;
}
