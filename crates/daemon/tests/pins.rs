//! The Pins page over the socket (M9-pins-serve): `pins.list`, `pins.press` and `pins.unpin`,
//! and the `pins` topic, which pushes each change in the order the store committed it: a
//! press, an unpin, a pin set (and any it evicted), and an expiry at `until` by the timer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddon_proto::local_api::SessionId;
use armageddon_proto::local_api::pins::SetPin;
use armageddond::timer::ManualTimer;
use common::api::{Harness, Options, until, url};
use common::fake::Fake;
use common::topics::Sub;
use serde_json::{Value, json};

/// Session `n`'s id.
fn ses(n: u32) -> SessionId {
    SessionId::try_from(format!("ses_{n:026}").as_str()).unwrap()
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap()
}

/// Session `n`, an investigator at work.
fn session(h: &Harness, n: u32) {
    db(h)
        .execute(
            "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, 'investigator', '', ?1, '', '{\"state\":\"working\"}', 'working', 0,
               0, '{}')",
            [ses(n).as_str()],
        )
        .unwrap();
}

/// Session `n` has finished.
fn end(h: &Harness, n: u32) {
    db(h)
        .execute(
            "UPDATE agent_sessions SET state='{\"state\":\"done\"}', state_name='done',
               ended_at=1 WHERE id=?1",
            [ses(n).as_str()],
        )
        .unwrap();
}

/// A pin of one choice: "Deploy now?".
fn decide(key: &str, until: Option<jiff::Timestamp>) -> SetPin {
    serde_json::from_value(json!({
        "key": key,
        "title": "Deploy pay/api?",
        "until": until.map(armageddon_proto::Timestamp::from),
        "blocks": [{"block": "choice", "id": "go", "question": "Deploy now?",
            "choices": ["Yes", "Later"]}],
    }))
    .unwrap()
}

async fn set(h: &Harness, n: u32, pin: SetPin) -> String {
    let (id, version) = h.daemon().executor().set_pin(ses(n), pin).await.unwrap();
    // The version the page shows.
    let listed = h
        .daemon()
        .store()
        .call(|s| Ok(s.pins()))
        .await
        .unwrap()
        .unwrap();
    let shown = listed.pins.iter().find(|p| p.id == id).unwrap();
    assert_eq!(version, shown.version);
    id.as_str().to_owned()
}

/// The next push, within 10 s.
async fn next(sub: &mut Sub) -> Value {
    tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("a pins push within 10 s")
}

fn choose(pin: &str, version: u64) -> Value {
    json!({"pin": pin, "version": version, "block": "go",
        "press": {"press": "choose", "index": 0}})
}

async fn started(clock: &Arc<ManualTimer>) -> Harness {
    Harness::start(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await
}

/// An empty page, then a pin set shows in `pins.list` and is pushed whole; a subscribe after
/// it holds it in its snapshot, and nothing is pushed again.
#[tokio::test]
async fn a_pin_set_is_listed_and_pushed() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    let mut app = h.app().await;
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    let mut sub = Sub::new(&h, "pins").await;
    assert!(sub.model.items.is_empty());
    session(&h, 1);
    let id = set(&h, 1, decide("deploy", None)).await;
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["change"], "changed", "{push}");
    assert_eq!(push["data"]["pin"]["id"], id.as_str());
    assert_eq!(push["data"]["pin"]["waits_on_you"], true);
    let listed = app.ok("pins.list", json!({})).await;
    assert_eq!(listed["pins"], json!([push["data"]["pin"]]));
    assert!(sub.check(&h, "a set").await.is_empty());
    h.stop_now().await;
}

/// A press answers the pin as it is now, a version on, and that pin is pushed exactly once to
/// the subscriber attached; the press is kept for its owner. A stale version is `conflict`, a
/// pin that isn't there `not_found`, and an owner that has finished `unavailable`.
#[tokio::test]
async fn a_press_is_answered_pushed_once_and_kept_for_its_owner() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    let mut app = h.app().await;
    session(&h, 1);
    let id = set(&h, 1, decide("deploy", None)).await;
    let mut sub = Sub::new(&h, "pins").await;
    let pressed = app.ok("pins.press", choose(&id, 1)).await;
    assert_eq!(pressed["version"], 2, "{pressed}");
    assert_eq!(pressed["blocks"][0]["chosen"], 0, "{pressed}");
    let push = next(&mut sub).await;
    assert_eq!(push["data"], json!({"change": "changed", "pin": pressed}));
    assert!(sub.check(&h, "a press").await.is_empty(), "pushed once");
    let kept = h
        .daemon()
        .store()
        .call(|s| Ok(s.presses_for(&ses(1))))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        (kept[0].pin.as_str(), kept[0].pressed.version),
        (id.as_str(), 1)
    );

    let stale = app.err("pins.press", choose(&id, 1)).await;
    assert_eq!(stale["code"], "conflict", "{stale}");
    let gone = app
        .err("pins.press", choose("pin_01JFP0000000000000000000ZZ", 1))
        .await;
    assert_eq!(gone["code"], "not_found", "{gone}");
    end(&h, 1);
    let ended = app.err("pins.press", choose(&id, 2)).await;
    assert_eq!(ended["code"], "unavailable", "{ended}");
    // Refused, nothing changed: no push.
    assert!(sub.check(&h, "refusals").await.is_empty());
    h.stop_now().await;
}

/// Unpinned, a pin is pushed removed, and its agent never sets that key again.
#[tokio::test]
async fn an_unpinned_pin_is_pushed_removed_and_never_set_again() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    let mut app = h.app().await;
    session(&h, 1);
    let id = set(&h, 1, decide("deploy", None)).await;
    let mut sub = Sub::new(&h, "pins").await;
    assert_eq!(app.ok("pins.unpin", json!({"pin": id})).await, json!({}));
    let push = next(&mut sub).await;
    assert_eq!(push["data"], json!({"change": "removed", "id": id}));
    let again = h
        .daemon()
        .executor()
        .set_pin(ses(1), decide("deploy", None))
        .await
        .unwrap_err();
    assert!(format!("{again:?}").contains("key"), "{again:?}");
    let twice = app.err("pins.unpin", json!({"pin": id})).await;
    assert_eq!(twice["code"], "not_found", "{twice}");
    assert!(sub.check(&h, "an unpin").await.is_empty());
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    h.stop_now().await;
}

/// At its `until` the pin goes, pushed removed by the timer's wake alone.
#[tokio::test]
async fn a_pin_past_its_until_is_pushed_removed_by_the_timer() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    session(&h, 1);
    let until = clock.now() + jiff::SignedDuration::from_secs(60);
    let mut sub = Sub::new(&h, "pins").await;
    let id = set(&h, 1, decide("deploy", Some(until))).await;
    assert_eq!(next(&mut sub).await["data"]["change"], "changed");
    clock.advance(Duration::from_secs(61));
    let push = next(&mut sub).await;
    assert_eq!(push["data"], json!({"change": "removed", "id": id}));
    let mut app = h.app().await;
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    h.stop_now().await;
}

/// Agents' room full of pins whose owners have finished: one set more evicts the one set
/// longest ago, pushed removed before the new pin.
#[tokio::test]
async fn a_full_page_evicts_the_oldest_resting_pin_and_pushes_it_removed() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    let mut first = None;
    for n in 1..=7 {
        session(&h, n);
        for k in 0..4 {
            let id = set(&h, n, decide(&format!("pin-{k}"), None)).await;
            first.get_or_insert(id);
            clock.advance(Duration::from_secs(1));
        }
        end(&h, n);
    }
    let mut sub = Sub::new(&h, "pins").await;
    assert_eq!(sub.model.items.len(), 28);
    session(&h, 8);
    let new = set(&h, 8, decide("deploy", None)).await;
    let removed = next(&mut sub).await;
    assert_eq!(
        removed["data"],
        json!({"change": "removed", "id": first.unwrap()})
    );
    let changed = next(&mut sub).await;
    assert_eq!(changed["data"]["pin"]["id"], new.as_str(), "{changed}");
    assert!(sub.check(&h, "an eviction").await.is_empty());
    until("28 pins listed", async || {
        let mut app = h.app().await;
        app.ok("pins.list", json!({})).await["pins"]
            .as_array()
            .unwrap()
            .len()
            == 28
    })
    .await;
    h.stop_now().await;
}

/// A pin no agent owns, as QA seeded one: your tick on it is answered and pushed once, with no
/// one to tell, and an answer to it is refused at `press` in words, never `unavailable`.
#[tokio::test]
async fn a_pin_no_agent_owns_takes_your_tick_over_the_socket() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let h = started(&clock).await;
    let blocks = json!([
        {"block": "checklist", "id": "today", "items": [{"id": "dana", "text": "Reply to Dana"}]},
        {"block": "choice", "id": "go", "question": "Deploy now?", "choices": ["Yes", "Later"]},
    ]);
    db(&h)
        .execute(
            "INSERT INTO pins (id, kind, by, title, wide, version, updated_at, blocks)
             VALUES ('pin_00000000000000000000000001', 'today', '{\"by\":\"you\"}', 'Today', 0,
               1, 0, ?1)",
            [blocks.to_string()],
        )
        .unwrap();
    let mut sub = Sub::new(&h, "pins").await;
    let id = "pin_00000000000000000000000001";
    let mut app = h.app().await;
    let tick = json!({"pin": id, "version": 1, "block": "today",
        "press": {"press": "tick", "item": "dana", "done": true}});
    let ticked = app.ok("pins.press", tick).await;
    assert_eq!(ticked["version"], 2, "{ticked}");
    assert_eq!(ticked["blocks"][0]["items"][0]["done"], true, "{ticked}");
    let push = next(&mut sub).await;
    assert_eq!(push["data"], json!({"change": "changed", "pin": ticked}));
    assert!(sub.check(&h, "a tick").await.is_empty(), "pushed once");
    let e = app.err("pins.press", choose(id, 2)).await;
    assert_eq!(
        (e["code"].clone(), e["path"].clone()),
        (json!("invalid_params"), json!("press")),
        "{e}"
    );
    assert_eq!(e["message"], "This pin takes no answers.");
    let kept: i64 = db(&h)
        .query_row("SELECT count(*) FROM pin_presses", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 0);
    h.stop_now().await;
}

// ---------------------------------------------------------------------------------------------
// The built-in Today pin (M9-pins-today).

fn local(day: i8, hour: i8, minute: i8) -> jiff::Timestamp {
    jiff::tz::TimeZone::system()
        .to_ambiguous_timestamp(jiff::civil::date(2026, 12, day).at(hour, minute, 0, 0))
        .earlier()
        .unwrap()
}

fn ws_id(n: u32) -> String {
    format!("ws_{n:026}")
}

fn cmt_id(n: u32) -> String {
    format!("cmt_{n:026}")
}

fn seed_workstream(h: &Harness, n: u32) -> String {
    let id = ws_id(n);
    db(h)
        .execute(
            "INSERT OR IGNORE INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Payments', 'doing', 0, 0)",
            [&id],
        )
        .unwrap();
    id
}

fn seed_commitment(
    h: &Harness,
    n: u32,
    ws: &str,
    text: &str,
    due: Option<&str>,
    created: i64,
) -> String {
    let id = cmt_id(n);
    db(h)
        .execute(
            "INSERT INTO commitments (id, workstream_id, text, due, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![&id, ws, text, due, created],
        )
        .unwrap();
    id
}

fn checklist_items(pin: &Value) -> Vec<(String, String, bool)> {
    let blocks = pin["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "{pin}");
    assert_eq!(blocks[0]["block"], "checklist", "{pin}");
    assert_eq!(blocks[0]["id"], "today", "{pin}");
    blocks[0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["id"].as_str().unwrap().to_owned(),
                i["text"].as_str().unwrap().to_owned(),
                i["done"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

/// Seeded commitments build Today when the morning wake fires, in due order, leaving out
/// promises not yet due.
#[tokio::test]
async fn today_is_built_at_the_morning_wake_in_due_order() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut sub = Sub::new(&h, "pins").await;
    assert!(sub.model.items.is_empty());

    let ws = seed_workstream(&h, 1);
    let c_today = seed_commitment(&h, 1, &ws, "Reply to Dana", Some("2026-12-15"), 20);
    let c_overdue = seed_commitment(&h, 2, &ws, "Chase Priya", Some("2026-12-14"), 10);
    let _c_tomorrow = seed_commitment(&h, 3, &ws, "Merge !123", Some("2026-12-16"), 5);
    assert!(sub.check(&h, "before morning wake").await.is_empty());

    clock.set(local(15, 8, 45));
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["change"], "changed", "{push}");
    let pin = &push["data"]["pin"];
    assert_eq!(pin["kind"], "today", "{pin}");
    assert_eq!(pin["title"], "Today", "{pin}");
    assert_eq!(pin["by"], json!({"by": "you"}), "{pin}");
    assert!(pin.get("wide").is_none(), "{pin}");
    assert_eq!(pin["version"], 1, "{pin}");
    assert_eq!(
        checklist_items(pin),
        vec![
            (c_overdue, "Chase Priya".to_owned(), false),
            (c_today, "Reply to Dana".to_owned(), false),
        ]
    );
    assert!(sub.check(&h, "after morning build").await.is_empty());
    h.stop_now().await;
}

/// A tick on Today sets `done_at` and marks the workstream; draining the marks does not churn
/// Today's version when nothing else changed, and a new commitment rebuilds Today with the
/// kept promise still ticked.
#[tokio::test]
async fn a_tick_on_today_keeps_the_promise_without_churn_and_marks_rebuild_on_change() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    let ws = seed_workstream(&h, 1);
    let c1 = seed_commitment(&h, 1, &ws, "Chase Priya", Some("2026-12-15"), 10);
    let c2 = seed_commitment(&h, 2, &ws, "Reply to Dana", Some("2026-12-15"), 20);

    clock.set(local(15, 8, 45));
    let pin = next(&mut sub).await["data"]["pin"].clone();
    let id = pin["id"].as_str().unwrap().to_owned();
    assert_eq!(pin["version"], 1);

    let fake = Fake::start().await;
    app.ok("bridges.register", url("b1", "Test", &fake.url))
        .await;
    let mut hello = common::hello(&fake.url);
    for scope in hello["scopes"].as_array_mut().unwrap() {
        scope["interval_seconds"] = Value::Null;
    }
    assert_eq!(h.push("b1", "/v1/hello", &hello).await.0, 200);

    let tick = json!({
        "pin": id,
        "version": 1,
        "block": "today",
        "press": {"press": "tick", "item": c1, "done": true},
    });
    let ticked = app.ok("pins.press", tick).await;
    assert_eq!(ticked["version"], 2, "{ticked}");
    let push = next(&mut sub).await;
    assert_eq!(push["data"], json!({"change": "changed", "pin": ticked}));

    let done_at: Option<i64> = db(&h)
        .query_row(
            "SELECT done_at FROM commitments WHERE id = ?1",
            [&c1],
            |r| r.get(0),
        )
        .unwrap();
    assert!(done_at.is_some(), "done_at set on tick");

    // Ingest an event so the store drains `commitment_marks` into `Executed.workstreams`.
    clock.advance(Duration::from_secs(1));
    let mut event = common::event(1);
    event["occurred_at"] = json!(clock.now().to_string());
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events": [event]}))
            .await
            .1["accepted"],
        1
    );
    // Content guard: blocks already match `done_at`, so no redundant version push arrives.
    assert!(sub.check(&h, "marks after tick").await.is_empty());
    let listed = app.ok("pins.list", json!({})).await;
    assert_eq!(listed["pins"][0]["version"], 2, "{listed}");

    // Adding a promise marks workstreams and rebuilds Today with the kept item still ticked.
    let added = app
        .ok(
            "commitments.add",
            json!({"workstream": ws, "text": "Review !118", "due": "2026-12-15"}),
        )
        .await;
    let c3 = added["id"].as_str().unwrap().to_owned();
    let rebuilt = next(&mut sub).await;
    assert_eq!(rebuilt["data"]["change"], "changed", "{rebuilt}");
    assert_eq!(rebuilt["data"]["pin"]["id"], id.as_str());
    assert_eq!(rebuilt["data"]["pin"]["version"], 3, "{rebuilt}");
    assert_eq!(
        checklist_items(&rebuilt["data"]["pin"]),
        vec![
            (c1, "Chase Priya".to_owned(), true),
            (c2, "Reply to Dana".to_owned(), false),
            (c3, "Review !118".to_owned(), false),
        ]
    );
    h.stop_now().await;
}

/// Past midnight, yesterday's Today rests (`Removed`) and the new day's Today is set
/// (`Changed`) without what was kept yesterday; when nothing is owed, Today stays absent.
#[tokio::test]
async fn a_new_morning_rests_yesterdays_today_and_drops_what_was_kept() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    let ws = seed_workstream(&h, 1);
    let c_kept = seed_commitment(&h, 1, &ws, "Done yesterday", Some("2026-12-15"), 10);
    let c_owed = seed_commitment(&h, 2, &ws, "Still owed", Some("2026-12-15"), 20);
    let c_next = seed_commitment(&h, 3, &ws, "Due tomorrow", Some("2026-12-16"), 30);

    clock.set(local(15, 8, 45));
    let id = next(&mut sub).await["data"]["pin"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.ok(
        "pins.press",
        json!({
            "pin": id,
            "version": 1,
            "block": "today",
            "press": {"press": "tick", "item": c_kept, "done": true},
        }),
    )
    .await;
    assert_eq!(next(&mut sub).await["data"]["pin"]["version"], 2);

    clock.set(local(16, 0, 0));
    let removed = next(&mut sub).await;
    assert_eq!(removed["data"], json!({"change": "removed", "id": id}));
    let changed = next(&mut sub).await;
    assert_eq!(changed["data"]["change"], "changed", "{changed}");
    let pin = &changed["data"]["pin"];
    assert_eq!(pin["id"], id.as_str());
    assert_eq!(pin["version"], 3, "{pin}");
    assert_eq!(
        checklist_items(pin),
        vec![
            (c_owed.clone(), "Still owed".to_owned(), false),
            (c_next.clone(), "Due tomorrow".to_owned(), false),
        ]
    );

    // Keep the remaining two promises, then cross to Dec 17: Today rests and stays absent.
    for (v, item) in [(3, c_owed), (4, c_next)] {
        app.ok(
            "pins.press",
            json!({
                "pin": id,
                "version": v,
                "block": "today",
                "press": {"press": "tick", "item": item, "done": true},
            }),
        )
        .await;
        next(&mut sub).await;
    }
    clock.set(local(17, 0, 0));
    let removed = next(&mut sub).await;
    assert_eq!(removed["data"], json!({"change": "removed", "id": id}));
    assert!(sub.check(&h, "no promises left").await.is_empty());
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    h.stop_now().await;
}

/// Unpinning Today is final: subsequent marks-driven refreshes on the same day or the next
/// never set it again.
#[tokio::test]
async fn an_unpinned_today_is_never_set_again() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    let ws = seed_workstream(&h, 1);
    seed_commitment(&h, 1, &ws, "Chase Priya", Some("2026-12-15"), 10);

    clock.set(local(15, 8, 45));
    let id = next(&mut sub).await["data"]["pin"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(app.ok("pins.unpin", json!({"pin": id})).await, json!({}));
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": id})
    );

    // Two marks-driven refreshes on the same day: first hits Ok(None) and records the refused
    // day, second skips retrying; nothing is set either time.
    for text in ["Second promise", "Third promise"] {
        app.ok(
            "commitments.add",
            json!({"workstream": ws, "text": text, "due": "2026-12-15"}),
        )
        .await;
        assert!(sub.check(&h, text).await.is_empty());
    }
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));

    // Even on the next day, the store's unpinned marker keeps Today off the page.
    clock.set(local(16, 0, 0));
    app.ok(
        "commitments.add",
        json!({"workstream": ws, "text": "Next day promise", "due": "2026-12-16"}),
    )
    .await;
    assert!(sub.check(&h, "next day after unpin").await.is_empty());
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    h.stop_now().await;
}

/// Today slices its checklist to the `pins` frame's five rows, preserving due order.
#[tokio::test]
async fn today_slices_its_checklist_to_the_frames_five_rows_in_due_order() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut sub = Sub::new(&h, "pins").await;

    let ws = seed_workstream(&h, 1);
    // Insert out of due order to prove the slice follows due order, not insertion order.
    let c6 = seed_commitment(&h, 6, &ws, "Sixth", Some("2026-12-15"), 60);
    let c3 = seed_commitment(&h, 3, &ws, "Third", Some("2026-12-12"), 30);
    let c7 = seed_commitment(&h, 7, &ws, "Seventh", Some("2026-12-15"), 70);
    let c1 = seed_commitment(&h, 1, &ws, "First", Some("2026-12-10"), 10);
    let c5 = seed_commitment(&h, 5, &ws, "Fifth", Some("2026-12-14"), 50);
    let c2 = seed_commitment(&h, 2, &ws, "Second", Some("2026-12-11"), 20);
    let c4 = seed_commitment(&h, 4, &ws, "Fourth", Some("2026-12-13"), 40);
    let _ = (c6, c7);

    clock.set(local(15, 8, 45));
    let push = next(&mut sub).await;
    let items = checklist_items(&push["data"]["pin"]);
    assert_eq!(items.len(), 5, "{items:?}");
    let ids: Vec<&str> = items.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids, [c1, c2, c3, c4, c5]);
    h.stop_now().await;
}

/// A full page of 32 live pins with nothing resting sets nothing and skips further attempts
/// for the rest of that day even after room opens up; the next day's build succeeds.
#[tokio::test]
async fn a_full_page_with_nothing_resting_sets_nothing_and_skips_the_rest_of_the_day() {
    let clock = Arc::new(ManualTimer::new(local(15, 8, 30)));
    let h = started(&clock).await;
    let mut app = h.app().await;

    // 28 live agent pins (7 live sessions × 4) + 4 other live built-in pins = 32 shown pins,
    // none resting.
    let mut first_pin = None;
    for n in 1..=7 {
        session(&h, n);
        for k in 0..4 {
            let id = set(&h, n, decide(&format!("pin-{k}"), None)).await;
            first_pin.get_or_insert(id);
        }
    }
    let blocks = json!([{"block": "text", "markdown": "ok"}]).to_string();
    for k in 1..=4_u32 {
        let bridge = format!("gitlab-{k}");
        let by = json!({"by": "bridge", "bridge": bridge}).to_string();
        db(&h)
            .execute(
                "INSERT INTO bridges (bridge_id, name, created_at, enabled, mode, url)
                 VALUES (?1, ?1, 0, 1, 'url', 'http://127.0.0.1:1')",
                [&bridge],
            )
            .unwrap();
        db(&h)
            .execute(
                "INSERT INTO pins (id, kind, by, bridge_id, title, wide, version, updated_at, blocks)
                 VALUES (?1, 'my_mrs', ?2, ?3, 'My MRs', 1, 1, 0, ?4)",
                rusqlite::params![format!("pin_0000000000000000000000010{k}"), by, bridge, blocks],
            )
            .unwrap();
    }

    let ws = seed_workstream(&h, 1);
    let c1 = seed_commitment(&h, 1, &ws, "Chase Priya", Some("2026-12-15"), 10);

    let mut sub = Sub::new(&h, "pins").await;
    assert_eq!(sub.model.items.len(), 32);

    // Morning wake on Dec 15: page is full with nothing resting -> Ok(None), nothing set.
    clock.set(local(15, 8, 45));
    assert!(sub.check(&h, "full page wake").await.is_empty());
    assert!(
        sub.model.items.values().all(|p| p["kind"] != "today"),
        "Today must not be set on a full page"
    );

    // Free a slot on the same day and trigger a marks-driven refresh: the refused day skips
    // retrying until the next day.
    let freed = first_pin.unwrap();
    assert_eq!(app.ok("pins.unpin", json!({"pin": freed})).await, json!({}));
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": freed})
    );
    let c2 = app
        .ok(
            "commitments.add",
            json!({"workstream": ws, "text": "Reply to Dana", "due": "2026-12-15"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sub.check(&h, "same day after room opens").await.is_empty());
    assert!(
        sub.model.items.values().all(|p| p["kind"] != "today"),
        "refused day must skip retrying until the next day"
    );

    // Next day clears the refused day, and room is open: Today is set with both promises.
    clock.set(local(16, 0, 0));
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["change"], "changed", "{push}");
    assert_eq!(push["data"]["pin"]["kind"], "today", "{push}");
    assert_eq!(
        checklist_items(&push["data"]["pin"]),
        vec![
            (c1, "Chase Priya".to_owned(), false),
            (c2, "Reply to Dana".to_owned(), false),
        ]
    );
    h.stop_now().await;
}
