//! Countdown and Auto through the daemon's waker, on a test clock: a countdown sends at its
//! `sends_at` unless stopped, and Stop holds it with nothing sent; Auto sends at once, and only
//! once you confirmed it; Never takes no proposal of the kind.
//!
//! The clock starts at the real now: the mock checks a deadline on its own.

use std::sync::Arc;
use std::time::Duration;

use armageddond::timer::ManualTimer;
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::harness::{Api, E2e, time};
use crate::m4::{Bridge, Inbox, bridge, card, key_of, propose, until_state};

async fn setup() -> (E2e, Arc<ManualTimer>, Bridge) {
    let timer = Arc::new(ManualTimer::new(Timestamp::now()));
    let mut e2e = E2e::start_dev(timer.clone()).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    (e2e, timer, slack)
}

async fn level(api: &mut Api, kind: &str, level: Value) {
    let seen = api.ok("autonomy.get", json!({})).await;
    let mut params = json!({"op":"set", "bridge": "slack", "kind": kind});
    params
        .as_object_mut()
        .unwrap()
        .extend(level.as_object().unwrap().clone());
    api.ok(
        "autonomy.apply",
        json!({"revision":seen["revision"],"change":params}),
    )
    .await;
}

/// Moves the test clock to `at`.
fn set(timer: &ManualTimer, at: Timestamp) {
    let now = armageddon_core::clock::Clock::now(timer);
    if at > now {
        timer.advance(Duration::from_nanos(
            u64::try_from(at.duration_since(now).as_nanos()).unwrap(),
        ));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_countdown_sends_at_its_time() {
    let (e2e, timer, slack) = setup().await;
    let mut api = e2e.api().await;
    let mut inbox = Inbox::subscribe(&e2e).await;
    level(
        &mut api,
        "message.reply",
        json!({"level": "countdown", "seconds": 30}),
    )
    .await;
    let id = propose(&mut api, card("reply-dana", "countdown")).await;
    let row = inbox.row_in(&id, "counting_down").await;
    let key = key_of(&row);
    let sends_at = time(&row["state"]["sends_at"]).unwrap();
    assert_eq!(row["state"]["approval"]["by"], "countdown", "{row}");
    assert!(slack.posts(&key).is_empty());

    set(&timer, sends_at);
    until_state(&e2e, &id, "sent").await;
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_holds_a_countdown_and_nothing_is_sent() {
    let (e2e, timer, slack) = setup().await;
    let mut api = e2e.api().await;
    let mut inbox = Inbox::subscribe(&e2e).await;
    level(
        &mut api,
        "message.reply",
        json!({"level": "countdown", "seconds": 30}),
    )
    .await;
    level(
        &mut api,
        "message.react",
        json!({"level": "countdown", "seconds": 60}),
    )
    .await;
    let stopped = propose(&mut api, card("reply-dana", "stopped")).await;
    let row = inbox.row_in(&stopped, "counting_down").await;
    let key = key_of(&row);
    let held = api
        .ok("proposals.cancel_countdown", json!({"id": stopped}))
        .await;
    assert_eq!(held["state"]["state"], "pending", "{held}");

    // Another countdown, due after the one stopped: once it is sent, the waker has passed the
    // stopped one's time.
    let later = propose(&mut api, card("react-priya", "later")).await;
    let row = inbox.row_in(&later, "counting_down").await;
    set(&timer, time(&row["state"]["sends_at"]).unwrap());
    until_state(&e2e, &later, "sent").await;

    let row = inbox.row_in(&stopped, "pending").await;
    assert!(row["state"].get("approval").is_none(), "{row}");
    assert!(slack.posts(&key).is_empty());
    assert_eq!(slack.executions(&key), 0);
    assert_eq!(
        slack.all_executions().len(),
        1,
        "{:?}",
        slack.all_executions()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_sends_at_once_and_only_when_confirmed() {
    let (e2e, _timer, slack) = setup().await;
    let mut api = e2e.api().await;
    let seen = api.ok("autonomy.get", json!({})).await;
    let refused = api
        .call(
            "autonomy.apply",
            json!({"revision":seen["revision"],"change":{
                "op":"set","bridge":"slack","kind":"message.reply","level":"auto"
            }}),
        )
        .await;
    assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
    assert_eq!(refused["error"]["path"], "change.confirmed", "{refused}");
    let levels = api.ok("autonomy.get", json!({})).await;
    assert!(
        levels["kinds"]
            .as_array()
            .unwrap()
            .iter()
            .all(|k| k["level"] != "auto"),
        "Auto without confirmation was set: {levels}"
    );

    level(
        &mut api,
        "message.reply",
        json!({"level": "auto", "confirmed": true}),
    )
    .await;
    let id = propose(&mut api, card("reply-dana", "auto")).await;
    // No clock moved: sent at once.
    let sent = until_state(&e2e, &id, "sent").await;
    let key = key_of(&sent["brief"]);
    assert_eq!(sent["brief"]["state"]["approval"]["by"], "auto", "{sent}");
    assert_eq!(slack.executions(&key), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn never_takes_no_proposal() {
    let (e2e, _timer, slack) = setup().await;
    let mut api = e2e.api().await;
    level(&mut api, "message.reply", json!({"level": "never"})).await;
    let refused = api.call("dev.propose", card("reply-dana", "never")).await;
    assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
    assert_eq!(refused["error"]["path"], "kind", "{refused}");
    assert!(slack.all_executions().is_empty());
}
