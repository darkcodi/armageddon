//! Activity's source items, live (M4-sources-daemon): a bridge itself behind, as the daemon
//! tells core from its runtime status, and its scopes stale, as core finds at ingest, at hello,
//! at enable and at its wake. Each is pushed on `activity`, and after each step a subscriber's
//! snapshot and its pushes equal a fresh snapshot.
//!
//! Each daemon is in-process, with one URL bridge `b1` played by a fake, which declares the
//! scopes `dms` and `mentions` (5 minutes each).

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, until, url};
use common::fake::Fake;
use common::topics::{Sub, fresh};
use serde_json::{Value, json};

/// A daemon with `options`, and `b1`, having said hello.
async fn setup(options: Options) -> (Harness, Client, Fake) {
    let h = Harness::start(options).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    hello(&h, &common::hello(&fake.url)).await;
    (h, app, fake)
}

async fn hello(h: &Harness, hello: &Value) {
    let (status, body) = h.push("b1", "/v1/hello", hello).await;
    assert_eq!(status, 200, "{body}");
}

/// b1 says its state is `state`, on both roads: its health answers say it too, before it is
/// pushed. A health answer that said otherwise after the push would be the bridge's latest
/// word, and a health round lands every 200 ms.
async fn says(h: &Harness, fake: &Fake, state: &str) {
    let said = json!({"state": state, "message": format!("b1 is {state}")});
    fake.set_health(said.clone());
    let (status, body) = h.push("b1", "/v1/status", &said).await;
    assert_eq!(status, 204, "{body}");
}

/// The source items `sub` holds, oldest first.
fn sources(sub: &Sub) -> Vec<Value> {
    let mut items: Vec<Value> = sub
        .model
        .items
        .values()
        .filter(|i| i["item"]["type"] == "source")
        .cloned()
        .collect();
    items.sort_by_key(|i| i["id"].as_str().unwrap().to_owned());
    items
}

/// The pushes on `sub` until a source item holds `done`; that item.
async fn until_source(sub: &mut Sub, done: impl Fn(&Value) -> bool) -> Value {
    loop {
        let push = sub.next().await;
        if push["data"]["item"]["type"] == "source" && done(&push["data"]) {
            return push["data"].clone();
        }
    }
}

fn open_as(lag: &str) -> impl Fn(&Value) -> bool + '_ {
    move |i| i["item"]["lag"] == lag && i["item"]["until"].is_null()
}

fn closed(i: &Value) -> bool {
    !i["item"]["until"].is_null()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_degraded_then_ok_is_one_item_opened_then_closed() {
    let (h, _app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    says(&h, &fake, "degraded").await;
    let item = until_source(&mut sub, open_as("degraded")).await;
    assert_eq!(
        (
            item["item"]["bridge"].as_str(),
            item["item"]["scope"].as_str()
        ),
        (Some("b1"), None),
        "{item}"
    );
    // From when it became degraded, as its status says, not when core was told.
    let mut c = h.client("armctl").await;
    let status = c.ok("bridges.get", json!({"id": "b1"})).await["status"].clone();
    let at = |v: &Value| v.as_str().unwrap().parse::<jiff::Timestamp>().unwrap();
    assert_eq!(
        at(&item["item"]["from"]),
        at(&status["since"]),
        "{item} {status}"
    );
    sub.check(&h, "degraded").await;
    says(&h, &fake, "ok").await;
    let ended = until_source(&mut sub, closed).await;
    assert_eq!(ended["id"], item["id"]);
    sub.check(&h, "ok").await;
    assert_eq!(sources(&sub).len(), 1, "{:?}", sources(&sub));
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_degraded_then_failing_is_the_same_item_failed() {
    let (h, _app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    says(&h, &fake, "degraded").await;
    let item = until_source(&mut sub, open_as("degraded")).await;
    says(&h, &fake, "error").await;
    let worse = until_source(&mut sub, open_as("failed")).await;
    assert_eq!(worse["id"], item["id"]);
    sub.check(&h, "error").await;
    assert_eq!(sources(&sub).len(), 1, "{:?}", sources(&sub));
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn needing_its_settings_makes_no_item() {
    let (h, _app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    says(&h, &fake, "needs_settings").await;
    // A change after it, so the settle that would have told it has run: then nothing.
    says(&h, &fake, "degraded").await;
    let item = until_source(&mut sub, open_as("degraded")).await;
    sub.check(&h, "degraded").await;
    assert_eq!(sources(&sub), [item]);
    h.stop_now().await;
}

/// The source items of a fresh snapshot, once `done` holds of them.
async fn sources_once(h: &Harness, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let mut found = Vec::new();
    until(what, async || {
        let (_, model) = fresh(h, "activity").await;
        found = model
            .items
            .into_values()
            .filter(|i| i["item"]["type"] == "source")
            .collect();
        done(&found)
    })
    .await;
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_failing_across_a_restart_is_one_item_closed_or_still_open_after_it() {
    let (mut h, _app, fake) = setup(Options::default()).await;
    says(&h, &fake, "error").await;
    let open = sources_once(&h, "the item open", |s| s.len() == 1).await;

    // Still failing after a restart: the same item, open. Its restored hello's "ok" comes
    // first, and isn't settled: the item never closes in between.
    h.restart().await;
    let mut sub = Sub::new(&h, "activity").await;
    until("b1 error again", async || {
        let mut c = h.client("armctl").await;
        c.ok("bridges.get", json!({"id": "b1"})).await["status"]["state"] == "error"
    })
    .await;
    sub.check(&h, "the restart").await;
    assert_eq!(sources(&sub), open);

    // Ok after another restart: the same item, closed.
    fake.set_health(json!({"state": "ok"}));
    h.restart().await;
    let ended = sources_once(&h, "the item closed", |s| s.iter().any(closed)).await;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["id"], open[0]["id"]);
    h.stop_now().await;
}

/// A complete scan report of `scope`, over the 5 minutes before `now`.
fn scan(id: &str, scope: &str, now: jiff::Timestamp) -> Value {
    let from = now - jiff::SignedDuration::from_secs(300);
    json!({"scan_id": id, "scope": scope,
           "window": {"from": from.to_string(), "to": now.to_string()},
           "status": "complete", "events": 0,
           "started_at": now.to_string(), "finished_at": now.to_string()})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scope_stale_by_time_alone_opens_then_a_scan_and_a_hello_close() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, _app, fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut sub = Sub::new(&h, "activity").await;
    // 3 × 5 minutes and a moment after the hello: both scopes stale, from the executor's wake.
    clock.advance(Duration::from_secs(15 * 60 + 1));
    while sources(&sub).len() < 2 {
        sub.next().await;
    }
    sub.check(&h, "stale").await;
    let scope = |name: &str| {
        sources(&sub)
            .into_iter()
            .find(|i| i["item"]["scope"] == name)
            .unwrap()
    };
    let (dms, mentions) = (scope("dms"), scope("mentions"));
    assert!(
        open_as("stale")(&dms) && open_as("stale")(&mentions),
        "{dms} {mentions}"
    );

    // A complete scan of dms: fresh, its item closed (the scans carry).
    let (status, body) = h
        .push(
            "b1",
            "/v1/scans",
            &json!({"scans": [scan("s-1", "dms", clock.now())]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let ended = until_source(&mut sub, closed).await;
    assert_eq!(
        (&ended["id"], &ended["item"]["unwatched"]),
        (&dms["id"], &Value::Null),
        "{ended}"
    );

    // A hello that no longer declares mentions: its item closed, unwatched (the hello carry).
    let mut less = common::hello(&fake.url);
    less["scopes"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["id"] != "mentions");
    hello(&h, &less).await;
    let ended = until_source(&mut sub, closed).await;
    assert_eq!(
        (&ended["id"], &ended["item"]["unwatched"]),
        (&mentions["id"], &json!(true)),
        "{ended}"
    );
    sub.check(&h, "the hello").await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_turned_off_ends_its_item_unwatched() {
    let (h, mut app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    says(&h, &fake, "degraded").await;
    let item = until_source(&mut sub, open_as("degraded")).await;
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": false}))
        .await;
    let ended = until_source(&mut sub, closed).await;
    assert_eq!(
        (&ended["id"], &ended["item"]["unwatched"]),
        (&item["id"], &json!(true)),
        "{ended}"
    );
    sub.check(&h, "turned off").await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_removed_ends_its_items_and_withdraws_its_card() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut activity = Sub::new(&h, "activity").await;
    let mut inbox = Sub::new(&h, "inbox").await;
    // Needing its settings: a card, which stays while it does.
    says(&h, &fake, "needs_settings").await;
    until("b1's card", async || {
        let (_, model) = fresh(&h, "inbox").await;
        model
            .items
            .values()
            .any(|r| r["what"]["suggestion"] == "bridge.setup")
    })
    .await;
    inbox.check(&h, "the card").await;
    // Its scopes stale: an item each.
    clock.advance(Duration::from_secs(15 * 60 + 1));
    until_source(&mut activity, |i| i["item"]["scope"] == "mentions").await;
    activity.check(&h, "stale").await;
    let items: Vec<Value> = sources(&activity);
    assert_eq!(items.len(), 2, "{items:?}");

    // Removed: core's `forget_bridge` ends its items and withdraws its card, carried.
    app.ok("bridges.remove", json!({"id": "b1"})).await;
    let mut closed_ids = Vec::new();
    while closed_ids.len() < 2 {
        let ended = until_source(&mut activity, closed).await;
        assert_eq!(ended["item"]["unwatched"], true, "{ended}");
        closed_ids.push(ended["id"].clone());
    }
    activity.check(&h, "removed").await;
    inbox.check(&h, "removed").await;
    assert!(
        !inbox
            .model
            .items
            .values()
            .any(|r| r["what"]["suggestion"] == "bridge.setup"),
        "{:?}",
        inbox.model.items
    );
    h.stop_now().await;
}

/// Held by the test that breaks the store, so the binary's one log has no other daemon's
/// failure while it counts.
static BREAKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// b1's state, as `bridges.get` answers it.
async fn state(h: &Harness) -> String {
    let mut c = h.client("armctl").await;
    c.ok("bridges.get", json!({"id": "b1"})).await["status"]["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A subscribe to `bridges`: answered after the topics task has taken what came before it,
/// and settled.
async fn nudge(h: &Harness) {
    let mut c = h.client("armctl").await;
    c.ok("subscribe", json!({"topic": "bridges"})).await;
}

fn store_sql(h: &Harness, sql: &str) {
    let conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    conn.execute_batch(sql).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tell_that_fails_is_logged_once_and_told_at_a_later_change() {
    let _breaking = BREAKING.lock().await;
    common::api::log();
    let failed = "couldn't tell core the bridge's status";
    let count = || common::api::log().matches(failed).count();
    let (h, _app, fake) = setup(Options::default()).await;
    let mut sub = Sub::new(&h, "activity").await;
    let before = count();

    // Core's lapses can't be written: two changes, two tells that fail, one line.
    store_sql(&h, "ALTER TABLE lapses RENAME TO lapses_gone");
    says(&h, &fake, "degraded").await;
    until("the first failure logged", async || count() == before + 1).await;
    says(&h, &fake, "error").await;
    // The topics task has read the change once a subscribe made after it is answered.
    nudge(&h).await;
    assert_eq!(count(), before + 1, "one line per failure");

    // A health answer newer than the push changes nothing: the bridge says the same on both
    // roads. The loop records each answer before its next round, so once call n + 2 has come,
    // the first answer after the push is recorded.
    let n = fake.health_calls();
    until("a health answer after the push", async || {
        fake.health_calls() >= n + 2
    })
    .await;
    assert_eq!(state(&h).await, "error");

    // Put right: the next settle (after any ask) tells it, and it lands, once.
    store_sql(&h, "ALTER TABLE lapses_gone RENAME TO lapses");
    nudge(&h).await;
    let item = until_source(&mut sub, open_as("failed")).await;
    sub.check(&h, "put right").await;
    assert_eq!(sources(&sub), [item]);
    assert_eq!(count(), before + 1);
    assert!(common::api::log().contains("core is told the bridge's status again"));
    h.stop_now().await;
}

/// The scopes of b1 the Inbox's summary has behind, by name.
fn behind_scopes(inbox: &Sub) -> Vec<String> {
    let mut scopes: Vec<String> = b1_behind(inbox)
        .iter()
        .filter_map(|b| b["scope"].as_str().map(str::to_owned))
        .collect();
    scopes.sort();
    scopes
}

/// What the Inbox's summary has behind of b1's (none: left out).
fn b1_behind(inbox: &Sub) -> Vec<Value> {
    inbox.model.rest["behind"]
        .as_array()
        .map(|all| {
            all.iter()
                .filter(|b| b["bridge"] == "b1")
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// The Inbox's pushes until its summary has b1's scopes `want` behind.
async fn until_behind(inbox: &mut Sub, want: &[&str]) {
    while behind_scopes(inbox) != want {
        inbox.next().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scope_stale_by_time_alone_is_in_the_summary_at_its_stale_time() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, _app, _fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut inbox = Sub::new(&h, "inbox").await;
    assert!(behind_scopes(&inbox).is_empty(), "{}", inbox.model.rest);
    clock.advance(Duration::from_secs(15 * 60 + 1));
    until_behind(&mut inbox, &["dms", "mentions"]).await;
    inbox.check(&h, "stale").await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_turned_off_leaves_the_summary_and_turned_on_comes_back() {
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, _fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut inbox = Sub::new(&h, "inbox").await;
    clock.advance(Duration::from_secs(15 * 60 + 1));
    until_behind(&mut inbox, &["dms", "mentions"]).await;

    // Off: neither scope is behind any more, nor anything else of b1's.
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": false}))
        .await;
    until_behind(&mut inbox, &[]).await;
    inbox.check(&h, "turned off").await;
    assert!(b1_behind(&inbox).is_empty(), "{}", inbox.model.rest);

    // On: watched from now, so neither is behind until 3 intervals have passed (SPEC §11.3);
    // then both are back, though no report came.
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": true}))
        .await;
    inbox.check(&h, "turned on").await;
    assert!(b1_behind(&inbox).is_empty(), "{}", inbox.model.rest);
    clock.advance(Duration::from_secs(15 * 60 + 1));
    until_behind(&mut inbox, &["dms", "mentions"]).await;
    inbox.check(&h, "watched 15 minutes").await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_on_warns_once_for_each_unread_lapse() {
    let _breaking = BREAKING.lock().await;
    let start = common::api::log().len();
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, _fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    clock.advance(Duration::from_secs(15 * 60 + 1));
    h.daemon().executor().wake().await.unwrap();
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": false}))
        .await;
    // Damage both scopes' rows. Their words must fit on one line with the token masked.
    store_sql(
        &h,
        "PRAGMA ignore_check_constraints = ON;
        UPDATE lapses SET lag = 'armb_' || hex(zeroblob(32)) || char(10) || 'after' ||
            hex(zeroblob(400)) || 'past-limit' WHERE scope IS NOT NULL;
        PRAGMA ignore_check_constraints = OFF;",
    );
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": true}))
        .await;
    let log = common::api::log();
    for scope in ["dms", "mentions"] {
        let prefix = format!("lapses: b1/{scope}: ");
        let lines: Vec<_> = log
            .get(start..)
            .unwrap()
            .lines()
            .filter(|l| l.contains(&prefix))
            .collect();
        assert_eq!(lines.len(), 1, "{scope}: {lines:?}");
        let line = lines[0];
        assert!(
            line.contains("WARN") && line.contains("armb_[redacted]"),
            "{line}"
        );
        assert!(
            line.contains("after") && !line.contains("past-limit"),
            "{line}"
        );
    }
    h.stop_now().await;
}
