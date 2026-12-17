//! The briefing sheet and its whole-state topic over a real socket, on a manual clock.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, SECOND, until, url};
use common::fake::Fake;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde_json::{Value, json};

fn local(day: i8, hour: i8, minute: i8) -> Timestamp {
    TimeZone::system()
        .to_ambiguous_timestamp(jiff::civil::date(2026, 12, day).at(hour, minute, 0, 0))
        .earlier()
        .unwrap()
}

async fn start(at: Timestamp) -> (Harness, Arc<ManualTimer>, Client) {
    let timer = Arc::new(ManualTimer::new(at));
    let h = Harness::start(Options {
        timer: timer.clone(),
        ..Options::default()
    })
    .await;
    let app = h.app().await;
    (h, timer, app)
}

fn slot(kind: &str, at: Timestamp) -> Value {
    json!({"kind":kind, "at":at.to_string()})
}

async fn snapshot(c: &mut Client) -> Value {
    c.ok("subscribe", json!({"topic":"briefings"})).await
}

async fn change(sub: &mut Client, app: &mut Client, seq: u64, expected: Value) {
    let push = sub.push().await;
    assert_eq!(push["topic"], "briefings");
    assert_eq!(push["seq"], seq);
    assert_eq!(push["data"], expected);
    let fresh = snapshot(app).await;
    assert_eq!(fresh["seq"], seq);
    assert_eq!(fresh["snapshot"], push["data"]);
}

#[tokio::test]
async fn read_is_enough_for_the_topic_and_get_but_seen_requires_decide() {
    let (mut h, clock, mut app) = start(local(15, 8, 30)).await;
    app.ok("first_run.done", json!({})).await;
    drop(app);
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut c = Client::connect(&h.socket).await;
    let q = json!({"kind":"morning"});
    assert_eq!(
        c.err("briefings.get", q.clone()).await["code"],
        "hello_required"
    );
    c.hello("armctl").await;
    assert_eq!(snapshot(&mut c).await["snapshot"], json!({}));
    assert_eq!(c.err("briefings.get", q.clone()).await["code"], "not_found");
    assert_eq!(
        c.err("briefings.get", json!({"kind":"bad"})).await["path"],
        "kind"
    );
    let e = c.err("briefings.seen", json!({"kind":false})).await;
    assert_eq!(e["code"], "forbidden");
    assert_eq!(e["capability"], "decide");
    clock.set(local(15, 8, 45));
    let at = c.push().await["data"]["due"]["at"].clone();
    assert_eq!(at, clock.now().to_string());
    assert_eq!(c.ok("briefings.get", q).await["at"], at);
    c.hello("app").await;
    c.ok("focus.stop", json!({})).await;
    assert_eq!(actions(&h), vec![local(15, 8, 30)]);
    h.stop_now().await;
}

#[tokio::test]
async fn due_even_during_focus_then_a_new_sheet_stale_seen_and_restart() {
    let (mut h, clock, mut app) = start(local(15, 8, 44)).await;
    let mut sub = h.client("armctl").await;
    assert_eq!(snapshot(&mut sub).await["snapshot"], json!({}));
    app.ok("first_run.done", json!({})).await;
    app.ok("focus.start", json!({})).await;
    let notifications = json!({"topic":"notifications"});
    let before = app.ok("subscribe", notifications.clone()).await;
    clock.advance(Duration::from_secs(60));
    let morning = slot("morning", clock.now());
    change(&mut sub, &mut app, 1, json!({"due":morning})).await;
    let q = json!({"kind":"morning"});
    let first = app.ok("briefings.get", q.clone()).await;
    assert_eq!(first["since"], local(14, 18, 0).to_string());
    assert!(first.get("new_events").is_none());
    let fake = Fake::start().await;
    app.ok("bridges.register", url("b1", "Test", &fake.url))
        .await;
    // Events only. No scan deadlines should fall during the jump to the
    // evening sheet and add independent health notices to this assertion.
    let mut hello = common::hello(&fake.url);
    for scope in hello["scopes"].as_array_mut().unwrap() {
        scope["interval_seconds"] = Value::Null;
    }
    assert_eq!(h.push("b1", "/v1/hello", &hello).await.0, 200);
    clock.advance(SECOND);
    let mut event = common::event(1);
    event["occurred_at"] = json!(clock.now().to_string());
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events":[event]}))
            .await
            .1["accepted"],
        1
    );
    clock.advance(SECOND);
    assert_eq!(app.ok("briefings.get", q.clone()).await["new_events"], 1);
    assert_eq!(snapshot(&mut app).await["seq"], 1);
    clock.set(local(15, 17, 30));
    let evening = slot("end_of_day", clock.now());
    change(&mut sub, &mut app, 2, json!({"due":evening})).await;
    assert_eq!(app.ok("briefings.seen", morning.clone()).await, json!({}));
    assert_eq!(snapshot(&mut app).await["seq"], 2);
    let last = app.ok("briefings.get", q).await;
    assert_eq!(last["at"], morning["at"]);
    assert_eq!(
        app.ok("briefings.get", json!({"kind":"end_of_day"})).await["since"],
        morning["at"]
    );
    assert_eq!(
        app.ok("subscribe", notifications).await["seq"],
        before["seq"]
    );
    drop((app, sub));
    h.restart().await;
    let mut app = h.app().await;
    let mut sub = h.client("armctl").await;
    let baseline = snapshot(&mut sub).await;
    assert_eq!(baseline["seq"], 0);
    assert_eq!(baseline["snapshot"]["due"], evening);
    app.ok("briefings.seen", evening.clone()).await;
    change(&mut sub, &mut app, 1, json!({})).await;
    app.ok("briefings.seen", evening).await;
    assert_eq!(snapshot(&mut app).await["seq"], 1);
    drop((app, sub));
    h.restart().await;
    assert_eq!(snapshot(&mut h.app().await).await["snapshot"], json!({}));
    h.stop_now().await;
}

#[tokio::test]
async fn no_backfill_on_first_run_or_reenable_and_midnight_ends_the_window() {
    let (h, clock, mut app) = start(local(15, 9, 0)).await;
    let mut sub = h.app().await;
    snapshot(&mut sub).await;
    app.ok("first_run.done", json!({})).await;
    assert_eq!(snapshot(&mut app).await["snapshot"], json!({}));
    assert_eq!(
        app.err("briefings.get", json!({"kind":"morning"})).await["code"],
        "not_found"
    );
    clock.set(local(15, 18, 0));
    let evening = slot("end_of_day", local(15, 17, 30));
    change(&mut sub, &mut app, 1, json!({"due":evening})).await;
    let mut form = app.ok("attention.get", json!({})).await;
    form["briefings"]["end_of_day"]["on"] = json!(false);
    let mut saved = app.ok("attention.set", json!({"attention":form})).await;
    change(&mut sub, &mut app, 2, json!({})).await;
    saved["briefings"]["end_of_day"]["on"] = json!(true);
    app.ok("attention.set", json!({"attention":saved})).await;
    assert_eq!(snapshot(&mut app).await["seq"], 2);
    assert_eq!(
        app.ok("briefings.get", json!({"kind":"end_of_day"})).await["at"],
        evening["at"]
    );
    clock.set(local(16, 23, 59));
    let tomorrow = slot("end_of_day", local(16, 17, 30));
    change(&mut sub, &mut app, 3, json!({"due":tomorrow})).await;
    clock.advance(Duration::from_secs(60));
    change(&mut sub, &mut app, 4, json!({})).await;
    clock.set(local(16, 23, 58));
    assert_eq!(snapshot(&mut app).await["snapshot"]["due"], tomorrow);
    assert_eq!(sub.push().await["seq"], 5);
    h.stop_now().await;
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap()
}

fn actions(h: &Harness) -> Vec<Timestamp> {
    db(h)
        .prepare("SELECT at FROM app_actions ORDER BY at")
        .unwrap()
        .query_map([], |row| row.get::<_, i64>(0))
        .unwrap()
        .map(|at| Timestamp::from_nanosecond(i128::from(at.unwrap())).unwrap())
        .collect()
}

#[tokio::test]
async fn only_valid_operate_and_decide_calls_from_the_authenticated_app_count() {
    let start_at = local(11, 8, 0);
    let (h, clock, mut app) = start(start_at).await;
    app.ok("first_run.done", json!({})).await;
    let conflict_at = local(11, 16, 0);
    clock.set(conflict_at);
    let mut wrong = app.ok("attention.get", json!({})).await;
    wrong["revision"] = json!(42);
    assert_eq!(
        app.err("attention.set", json!({"attention":wrong})).await["code"],
        "conflict"
    );
    let friday = local(11, 18, 10);
    clock.set(friday);
    app.ok("focus.stop", json!({})).await;
    clock.set(local(12, 10, 0));
    assert_eq!(snapshot(&mut app).await["snapshot"], json!({}));
    app.ok("status", json!({})).await;
    app.ok("briefings.get", json!({"kind":"morning"})).await;
    for bad in [json!({"minutes":false}), json!({"minutes":0})] {
        assert_eq!(app.err("focus.start", bad).await["code"], "invalid_params");
    }
    // The same authenticated binary can declare itself a different client.
    // An extra key in params cannot change that choice.
    app.hello("armctl").await;
    app.ok("focus.stop", json!({"client":"app"})).await;
    app.hello("other").await;
    app.ok("focus.stop", json!({})).await;
    app.hello("app").await;
    let midnight = local(14, 0, 0);
    clock.set(midnight);
    app.ok("focus.start", json!({})).await;
    assert_eq!(actions(&h), [start_at, conflict_at, friday, midnight]);
    clock.set(local(14, 8, 45));
    let b = app.ok("briefings.get", json!({"kind":"morning"})).await;
    assert_eq!(b["since"], friday.to_string());
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_survives_a_changed_hello_and_disconnect_while_the_writer_is_busy() {
    let at = local(14, 0, 0) - SignedDuration::from_nanos(1);
    let (h, clock, mut app) = start(at).await;
    let (ready, held) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let writer = h.daemon().store().clone();
    let job = tokio::spawn(async move {
        writer
            .call(move |_| {
                ready.send(()).unwrap();
                wait.recv_timeout(15 * SECOND).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    });
    tokio::time::timeout(5 * SECOND, held)
        .await
        .unwrap()
        .unwrap();
    app.send("focus.stop", json!({})).await;
    // The next hello is answered inline, proving the call has been dispatched.
    assert!(app.hello("armctl").await.get("result").is_some());
    drop(app);
    clock.set(local(14, 0, 1));
    release.send(()).unwrap();
    job.await.unwrap();
    until("accepted action", async || !actions(&h).is_empty()).await;
    assert_eq!(actions(&h), [at]);
    h.stop_now().await;
}

#[tokio::test]
async fn a_failed_read_resets_subscribers_and_can_recover_without_a_new_mark() {
    let (h, clock, mut app) = start(local(15, 8, 30)).await;
    app.ok("first_run.done", json!({})).await;
    let mut sub = h.app().await;
    snapshot(&mut sub).await;
    let conn = db(&h);
    conn.execute_batch("ALTER TABLE briefing_slots RENAME TO broken_slots")
        .unwrap();
    clock.set(local(15, 8, 45));
    let push = sub.push().await;
    assert_eq!(push["topic"], "lagged");
    assert_eq!(push["data"]["topic"], "briefings");
    for (method, params) in [
        ("subscribe", json!({"topic":"briefings"})),
        ("briefings.get", json!({"kind":"morning"})),
        ("briefings.seen", slot("morning", clock.now())),
    ] {
        let e = app.err(method, params).await;
        assert_eq!(e["code"], "internal");
        assert!(!e.to_string().contains("briefing_slots"));
    }
    conn.execute_batch("ALTER TABLE broken_slots RENAME TO briefing_slots")
        .unwrap();
    assert_eq!(
        snapshot(&mut app).await["snapshot"]["due"],
        slot("morning", clock.now())
    );
    h.stop_now().await;
}
