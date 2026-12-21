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
use common::api::{Harness, Options, until};
use common::topics::Sub;
use serde_json::{Value, json};

/// Session `n`'s id.
fn ses(n: u32) -> SessionId {
    SessionId::try_from(format!("ses_{n:026}").as_str()).unwrap()
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap()
}

/// Session `n`, a subagent at work.
fn session(h: &Harness, n: u32) {
    db(h)
        .execute(
            "INSERT INTO agent_sessions (id, kind, capability, cwd, claude_session_id, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, 'subagent', 'read_only', '', ?1, '', '{\"state\":\"working\"}', 'working', 0,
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
