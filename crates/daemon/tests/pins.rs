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
    assert!(sub.check(&h, "refusals").await.is_empty());
    end(&h, 1);
    let ended = app.err("pins.press", choose(&id, 2)).await;
    assert_eq!(ended["code"], "unavailable", "{ended}");
    // Refused, nothing pushed; fresh snapshot shows the pin resting.
    let (seq, fresh) = common::topics::fresh(&h, "pins").await;
    assert_eq!(seq, sub.seq, "refused press pushed nothing");
    assert_eq!(fresh.items[&id]["resting"], true);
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

// ---------------------------------------------------------------------------------------------
// The built-in My MRs pin (M9-pins-mymrs).

async fn register_change_bridge(
    h: &Harness,
    app: &mut common::api::Client,
    id: &str,
    system: &str,
    fake: &Fake,
) {
    app.ok("bridges.register", url(id, id, &fake.url)).await;
    let hello = json!({
        "protocol": "1.0",
        "bridge": {"name": id, "version": "1.0.0"},
        "system": system,
        "base_url": fake.url,
        "state": "ok",
        "account": {"id": "U0ZZZ", "name": "zzz", "display_name": "Zed"},
        "scopes": [{"id": "project:pay/api", "label": "pay/api", "kind": "project"}],
        "event_kinds": [
            "change.opened",
            "change.updated",
            "change.commented",
            "change.approved",
            "change.unapproved",
            "change.merged",
            "change.closed",
            "pipeline.succeeded",
            "pipeline.failed",
        ],
        "action_kinds": [{"kind": "test.echo", "label": "Test", "payload_schema": null, "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}],
    });
    let (status, body) = h.push(id, "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
}

async fn push_events(h: &Harness, bridge: &str, events: Vec<Value>) {
    let (status, body) = h
        .push(bridge, "/v1/events", &json!({"events": events}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rejected"], json!([]), "{body}");
}

type TableCell = (Option<String>, String, Option<String>);

fn table_rows(pin: &Value) -> Vec<Vec<TableCell>> {
    let blocks = pin["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "{pin}");
    assert_eq!(blocks[0]["block"], "table", "{pin}");
    blocks[0]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|cell| {
                    (
                        cell.get("lead").and_then(Value::as_str).map(str::to_owned),
                        cell["text"].as_str().unwrap().to_owned(),
                        cell.get("glyph").and_then(Value::as_str).map(str::to_owned),
                    )
                })
                .collect()
        })
        .collect()
}

fn seed_live_coder_job(h: &Harness, bridge: &str, mr: &str) {
    let ws = seed_workstream(h, 99);
    let sid = ses(99);
    let conn = db(h);
    conn.execute(
        "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
           started_at, ran_ms, host)
         VALUES (?1, 'coder', '', ?1, '', '{\"state\":\"working\"}', 'working', 0, 0, '{}')",
        [sid.as_str()],
    )
    .unwrap();
    for req in [
        "req_00000000000000000000000001",
        "req_00000000000000000000000002",
    ] {
        conn.execute(
            "INSERT INTO requests (request_id, bridge_id, kind, params, deadline, state, created_at)
             VALUES (?1, ?2, 'object', '{}', 0, 'completed', 0)",
            rusqlite::params![req, bridge],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO coder_intake (generation, bridge_id, registration, coder_id, project, scope,
           change, pipeline, head, workstream, failed, observed_at, change_read, pipeline_read)
         VALUES (1, ?1, X'0102030405060708090a0b0c0d0e0f10', 'coder_1', 'pay/api',
           'project:pay/api', ?2, 'gitlab:pipeline:pay/api#5520', 'aaa', ?3, 'test_proration',
           0, 'req_00000000000000000000000001', 'req_00000000000000000000000002')",
        rusqlite::params![bridge, mr, ws],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase)
         VALUES (1, ?1, ?1, '{}', 0, 'claimed')",
        [sid.as_str()],
    )
    .unwrap();
}

/// Opening your MR sets My MRs (ignoring non-change bridges and others' MRs, even when you
/// comment on them); approval, pipeline, duplicate field refreshes, and pipeline staleness
/// on a new `head_sha` update the table live.
#[tokio::test]
async fn my_mrs_sets_from_events_updates_columns_and_clears_stale_pipeline() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    // Non-change bridge (Slack): never produces a My MRs pin.
    let slack = Fake::start().await;
    app.ok("bridges.register", url("slack", "Slack", &slack.url))
        .await;
    let slack_hello = json!({
        "protocol": "1.0",
        "bridge": {"name": "Slack", "version": "1.0.0"},
        "system": "slack",
        "base_url": slack.url,
        "state": "ok",
        "account": {"id": "U0ZZZ", "name": "zzz"},
        "scopes": [{"id": "channel:C1", "label": "#pay", "kind": "channel"}],
        "event_kinds": ["message.channel"],
        "action_kinds": [{"kind": "test.echo", "label": "Test", "payload_schema": null, "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}],
    });
    let (status, body) = h.push("slack", "/v1/hello", &slack_hello).await;
    assert_eq!(status, 200, "{body}");
    push_events(
        &h,
        "slack",
        vec![json!({
            "id": "slack:msg:C1:1",
            "kind": "message.channel",
            "occurred_at": "2026-12-15T09:01:00Z",
            "scope": "channel:C1",
            "subject": "slack:msg:C1:1",
            "text": "hi",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    assert!(sub.check(&h, "non-change bridge").await.is_empty());

    // GitLab bridge: someone else's MR + your comment on it must NOT appear.
    let gl = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;
    push_events(
        &h,
        "gitlab",
        vec![
            json!({
                "id": "gitlab:mr:pay/api!118",
                "kind": "change.opened",
                "occurred_at": "2026-12-15T09:02:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!118",
                "title": "!118 Retry budget",
                "actor": {"id": "U0SAM", "name": "sam"},
            }),
            json!({
                "id": "gitlab:note:pay/api!118:1",
                "kind": "change.commented",
                "occurred_at": "2026-12-15T09:03:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!118",
                "text": "LGTM",
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            }),
        ],
    )
    .await;
    assert!(sub.check(&h, "others MR").await.is_empty());

    // Open your MR !123.
    let open_123 = json!({
        "id": "gitlab:mr:pay/api!123",
        "kind": "change.opened",
        "occurred_at": "2026-12-15T09:05:00Z",
        "scope": "project:pay/api",
        "subject": "gitlab:mr:pay/api!123",
        "title": "!123 Fix refund rounding",
        "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        "fields": {
            "head_sha": "aaa",
            "reviewers": ["marco", "sam"],
            "approvals": 0,
            "approvals_required": 2,
        },
    });
    push_events(&h, "gitlab", vec![open_123.clone()]).await;
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["change"], "changed", "{push}");
    let pin = &push["data"]["pin"];
    assert_eq!(pin["kind"], "my_mrs");
    assert_eq!(pin["title"], "My MRs");
    assert_eq!(pin["bridge"], "gitlab");
    assert_eq!(pin["by"], json!({"by": "bridge", "bridge": "gitlab"}));
    assert_eq!(pin["wide"], true);
    assert!(pin.get("waits_on_you").is_none(), "{pin}");
    assert_eq!(
        pin["blocks"][0]["columns"],
        json!([
            {"label": "MR"},
            {"label": "Pipeline"},
            {"label": "Approvals", "align": "end"},
            {"label": "Waiting on", "sortable": true},
        ])
    );
    assert_eq!(
        table_rows(pin),
        vec![vec![
            (
                Some("!123".to_owned()),
                "Fix refund rounding".to_owned(),
                None
            ),
            (None, "—".to_owned(), None),
            (None, "0 of 2".to_owned(), None),
            (None, "Marco".to_owned(), None),
        ]]
    );

    // Marco approves + pipeline passes -> Passed (ok), 1 of 2, Waiting on Sam.
    push_events(
        &h,
        "gitlab",
        vec![
            json!({
                "id": "gitlab:note:pay/api!123:app1",
                "kind": "change.approved",
                "occurred_at": "2026-12-15T09:06:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!123",
                "actor": {"id": "U0MARCO", "name": "marco"},
                "fields": {"approvals": 1, "approvals_required": 2},
            }),
            json!({
                "id": "gitlab:pipeline:pay/api#5531",
                "kind": "pipeline.succeeded",
                "occurred_at": "2026-12-15T09:07:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:pipeline:pay/api#5531",
                "refs": ["gitlab:mr:pay/api!123"],
                "fields": {"status": "success", "sha": "aaa"},
            }),
        ],
    )
    .await;
    let push = next(&mut sub).await;
    assert_eq!(
        table_rows(&push["data"]["pin"]),
        vec![vec![
            (
                Some("!123".to_owned()),
                "Fix refund rounding".to_owned(),
                None
            ),
            (None, "Passed".to_owned(), Some("ok".to_owned())),
            (None, "1 of 2".to_owned(), None),
            (None, "Sam".to_owned(), None),
        ]]
    );

    // A duplicate event whose `fields` changed refreshes the row (approvals -> 2 of 2 -> You).
    let mut dup = open_123;
    dup["fields"]["approvals"] = json!(2);
    dup["occurred_at"] = json!("2026-12-15T09:08:00Z");
    push_events(&h, "gitlab", vec![dup]).await;
    let push = next(&mut sub).await;
    assert_eq!(
        table_rows(&push["data"]["pin"]),
        vec![vec![
            (
                Some("!123".to_owned()),
                "Fix refund rounding".to_owned(),
                None
            ),
            (None, "Passed".to_owned(), Some("ok".to_owned())),
            (None, "2 of 2".to_owned(), None),
            (None, "You".to_owned(), None),
        ]]
    );

    // A later `change.updated` with a new `head_sha` and no `pipeline_status` clears the
    // stale pipeline status instead of lying that the old commit's green run still holds.
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:note:pay/api!123:push2",
            "kind": "change.updated",
            "occurred_at": "2026-12-15T09:10:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!123",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            "fields": {"head_sha": "bbb"},
        })],
    )
    .await;
    let push = next(&mut sub).await;
    assert_eq!(
        table_rows(&push["data"]["pin"]),
        vec![vec![
            (
                Some("!123".to_owned()),
                "Fix refund rounding".to_owned(),
                None
            ),
            (None, "—".to_owned(), None),
            (None, "2 of 2".to_owned(), None),
            (None, "—".to_owned(), None),
        ]]
    );
    h.stop_now().await;
}

/// Unrelated comments don't churn My MRs' version (content guard), and a live Coder job on a
/// failed pipeline flips `Waiting on` from `You` to `Coder` on the agents wake.
#[tokio::test]
async fn my_mrs_content_guard_skips_churn_and_live_coder_updates_waiting_on() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;
    let gl = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;

    push_events(
        &h,
        "gitlab",
        vec![
            json!({
                "id": "gitlab:mr:pay/api!120",
                "kind": "change.opened",
                "occurred_at": "2026-12-15T09:05:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!120",
                "title": "!120 Billing minor units",
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                "fields": {"approvals": 0, "approvals_required": 2},
            }),
            json!({
                "id": "gitlab:pipeline:pay/api#5520",
                "kind": "pipeline.failed",
                "occurred_at": "2026-12-15T09:06:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:pipeline:pay/api#5520",
                "refs": ["gitlab:mr:pay/api!120"],
                "fields": {"status": "failed"},
            }),
        ],
    )
    .await;
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["pin"]["version"], 1);
    assert_eq!(
        table_rows(&push["data"]["pin"]),
        vec![vec![
            (
                Some("!120".to_owned()),
                "Billing minor units".to_owned(),
                None
            ),
            (None, "Failed".to_owned(), Some("failed".to_owned())),
            (None, "0 of 2".to_owned(), None),
            (None, "You".to_owned(), None),
        ]]
    );

    // An unrelated comment changes no column: content guard keeps version 1 with no push.
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:note:pay/api!120:c1",
            "kind": "change.commented",
            "occurred_at": "2026-12-15T09:07:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!120",
            "text": "Any luck?",
            "actor": {"id": "U0SAM", "name": "sam"},
        })],
    )
    .await;
    assert!(sub.check(&h, "unrelated comment").await.is_empty());
    assert_eq!(
        app.ok("pins.list", json!({})).await["pins"][0]["version"],
        1
    );

    // A live Coder job on !120 + `dirty.agents` wake flips `Waiting on` to `Coder`.
    seed_live_coder_job(&h, "gitlab", "gitlab:mr:pay/api!120");
    h.daemon().registry().links().changes().agents();
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["pin"]["version"], 2);
    assert_eq!(
        table_rows(&push["data"]["pin"]),
        vec![vec![
            (
                Some("!120".to_owned()),
                "Billing minor units".to_owned(),
                None
            ),
            (None, "Failed".to_owned(), Some("failed".to_owned())),
            (None, "0 of 2".to_owned(), None),
            (None, "Coder".to_owned(), None),
        ]]
    );
    h.stop_now().await;
}

/// Merging or closing removes rows; closing the last open MR rests My MRs (`Removed`), and
/// reopening brings it back at its next version.
#[tokio::test]
async fn my_mrs_removes_merged_or_closed_rows_rests_when_empty_and_returns_on_reopen() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;
    let gl = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;

    push_events(
        &h,
        "gitlab",
        vec![
            json!({
                "id": "gitlab:mr:pay/api!123",
                "kind": "change.opened",
                "occurred_at": "2026-12-15T09:05:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!123",
                "title": "!123 First",
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            }),
            json!({
                "id": "gitlab:mr:pay/api!124",
                "kind": "change.opened",
                "occurred_at": "2026-12-15T09:06:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!124",
                "title": "!124 Second",
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            }),
        ],
    )
    .await;
    let first = next(&mut sub).await["data"]["pin"].clone();
    let id = first["id"].as_str().unwrap().to_owned();
    assert_eq!(table_rows(&first).len(), 2);

    // Merge !123 -> only !124 remains.
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!123:merged",
            "kind": "change.merged",
            "occurred_at": "2026-12-15T09:10:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!123",
        })],
    )
    .await;
    let after_merge = next(&mut sub).await["data"]["pin"].clone();
    assert_eq!(table_rows(&after_merge).len(), 1);
    assert_eq!(table_rows(&after_merge)[0][0].0.as_deref(), Some("!124"));

    // Close !124 -> no open MRs left, so My MRs rests (`Removed`).
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!124:closed",
            "kind": "change.closed",
            "occurred_at": "2026-12-15T09:11:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!124",
        })],
    )
    .await;
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": id})
    );
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));

    // Reopen !124 -> My MRs returns with the same id at version 3.
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!124:reopened",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:12:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!124",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    let back = next(&mut sub).await["data"]["pin"].clone();
    assert_eq!(back["id"], id.as_str());
    assert_eq!(back["version"], 3, "{back}");
    assert_eq!(table_rows(&back).len(), 1);
    h.stop_now().await;
}

/// Two change bridges each get their own My MRs pin, and removing one drops only its pin.
#[tokio::test]
async fn two_change_bridges_have_independent_my_mrs_pins_and_removal_drops_only_one() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;

    let gl = Fake::start().await;
    let gh = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;
    register_change_bridge(&h, &mut app, "github", "github", &gh).await;

    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!123",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:05:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!123",
            "title": "!123 GitLab MR",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    let gl_pin = next(&mut sub).await["data"]["pin"].clone();
    let gl_id = gl_pin["id"].as_str().unwrap().to_owned();
    assert_eq!(gl_pin["bridge"], "gitlab");

    push_events(
        &h,
        "github",
        vec![json!({
            "id": "github:pr:pay/api#42",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:06:00Z",
            "scope": "project:pay/api",
            "subject": "github:pr:pay/api#42",
            "title": "#42 GitHub PR",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    let gh_pin = next(&mut sub).await["data"]["pin"].clone();
    let gh_id = gh_pin["id"].as_str().unwrap().to_owned();
    assert_eq!(gh_pin["bridge"], "github");
    assert_ne!(gl_id, gh_id);
    assert_eq!(table_rows(&gh_pin)[0][0].0.as_deref(), Some("#42"));

    // Removing gitlab drops only gitlab's My MRs pin; github's stays.
    app.ok("bridges.remove", json!({"id": "gitlab"})).await;
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": gl_id})
    );
    let listed = app.ok("pins.list", json!({})).await;
    assert_eq!(listed["pins"].as_array().unwrap().len(), 1);
    assert_eq!(listed["pins"][0]["id"], gh_id.as_str());
    h.stop_now().await;
}

/// Unpinning a bridge's My MRs is final: further MR events never set it again.
#[tokio::test]
async fn an_unpinned_my_mrs_is_never_set_again() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;
    let mut sub = Sub::new(&h, "pins").await;
    let gl = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;

    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!123",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:05:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!123",
            "title": "!123 First",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    let id = next(&mut sub).await["data"]["pin"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(app.ok("pins.unpin", json!({"pin": id})).await, json!({}));
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": id})
    );

    for (n, at) in [(124, "2026-12-15T09:10:00Z"), (125, "2026-12-15T09:15:00Z")] {
        push_events(
            &h,
            "gitlab",
            vec![json!({
                "id": format!("gitlab:mr:pay/api!{n}"),
                "kind": "change.opened",
                "occurred_at": at,
                "scope": "project:pay/api",
                "subject": format!("gitlab:mr:pay/api!{n}"),
                "title": format!("!{n} More"),
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            })],
        )
        .await;
        assert!(sub.check(&h, "after unpin").await.is_empty());
    }
    assert_eq!(app.ok("pins.list", json!({})).await, json!({"pins": []}));
    h.stop_now().await;
}

/// On a full page with nothing resting, My MRs sets nothing and skips retrying for the rest of
/// that local day even after room opens up; the next day's event succeeds.
#[tokio::test]
async fn a_full_page_with_nothing_resting_skips_my_mrs_for_the_rest_of_the_day() {
    let clock = Arc::new(ManualTimer::new(local(15, 9, 0)));
    let h = started(&clock).await;
    let mut app = h.app().await;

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
        let bridge = format!("other-{k}");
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
                rusqlite::params![format!("pin_0000000000000000000000020{k}"), by, bridge, blocks],
            )
            .unwrap();
    }

    let gl = Fake::start().await;
    register_change_bridge(&h, &mut app, "gitlab", "gitlab", &gl).await;

    let mut sub = Sub::new(&h, "pins").await;
    assert_eq!(sub.model.items.len(), 32);

    // First MR on day 15 hits full page -> Ok(None), refused day recorded.
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!123",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:05:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!123",
            "title": "!123 First",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    assert!(sub.check(&h, "full page").await.is_empty());
    assert!(
        sub.model
            .items
            .values()
            .all(|p| p.get("bridge") != Some(&json!("gitlab")))
    );

    // Free a slot on the same day and open another MR: refused day skips retrying on day 15.
    let freed = first_pin.unwrap();
    assert_eq!(app.ok("pins.unpin", json!({"pin": freed})).await, json!({}));
    assert_eq!(
        next(&mut sub).await["data"],
        json!({"change": "removed", "id": freed})
    );
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!124",
            "kind": "change.opened",
            "occurred_at": "2026-12-15T09:10:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!124",
            "title": "!124 Second",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    assert!(sub.check(&h, "same day after room opens").await.is_empty());
    assert!(
        sub.model
            .items
            .values()
            .all(|p| p.get("bridge") != Some(&json!("gitlab")))
    );

    // Next day clears the refused day: a new event sets My MRs with all three open MRs.
    clock.set(local(16, 9, 0));
    push_events(
        &h,
        "gitlab",
        vec![json!({
            "id": "gitlab:mr:pay/api!125",
            "kind": "change.opened",
            "occurred_at": "2026-12-16T09:05:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:mr:pay/api!125",
            "title": "!125 Third",
            "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
        })],
    )
    .await;
    let push = next(&mut sub).await;
    assert_eq!(push["data"]["pin"]["bridge"], "gitlab");
    assert_eq!(table_rows(&push["data"]["pin"]).len(), 3);
    h.stop_now().await;
}
