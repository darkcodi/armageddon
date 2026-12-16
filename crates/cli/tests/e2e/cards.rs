//! BRIEF §10's cards (`fixtures/cards/`), from the mocks' scenarios through `dev.propose`: each
//! is approved and sent once; and on one card of each source, Slack's, Jira's and GitLab's, it
//! is edited then approved, deferred until a time, deferred until a watch fires, and dismissed.
//! Each step's state is read from the `inbox` topic, as the app sees it.
//!
//! The suggested rule (`rule.add`) is M9's: nothing makes one before then, so it has no test
//! here.

use std::sync::Arc;
use std::time::Duration;

use armageddond::timer::ManualTimer;
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::harness::{Api, E2e};
use crate::m4::{Bridge, Inbox, approve, bridge, card, edit_and_approve, propose, until_state};

/// The nine, in an order where none changes what a later one rests on: PAY-42 moves last.
const CARDS: [&str; 9] = [
    "reply-dana",
    "post-oncall",
    "react-priya",
    "comment-pay42",
    "assign-pay57",
    "comment-118",
    "reply-118",
    "approve-123",
    "move-pay42",
];

/// The bridges `names` on one `--dev` daemon on a test clock at the real now (the mocks check
/// a deadline on their own clocks).
async fn setup(names: &[&str]) -> (E2e, Arc<ManualTimer>, Vec<Bridge>) {
    let timer = Arc::new(ManualTimer::new(Timestamp::now()));
    let mut e2e = E2e::start_dev(timer.clone()).await;
    let mut api = e2e.api().await;
    let mut bridges = Vec::new();
    for name in names {
        bridges.push(bridge(&mut e2e, &mut api, name, name).await);
    }
    (e2e, timer, bridges)
}

fn of<'a>(bridges: &'a [Bridge], id: &str) -> &'a Bridge {
    bridges.iter().find(|b| b.mock.id == id).unwrap()
}

/// Approves `id` and follows it out of the Inbox to sent; its key.
async fn approved(e2e: &E2e, api: &mut Api, inbox: &mut Inbox, id: &str) -> String {
    let (brief, key) = approve(api, id).await;
    assert_eq!(brief["state"]["approval"]["by"], "you", "{brief}");
    inbox.gone(id).await;
    until_state(e2e, id, "sent").await;
    key
}

#[tokio::test(flavor = "multi_thread")]
async fn each_card_is_approved_and_sent_once() {
    let (e2e, _timer, bridges) = setup(&["slack", "jira", "gitlab", "splunk"]).await;
    let mut api = e2e.api().await;
    let mut inbox = Inbox::subscribe(&e2e).await;
    for name in CARDS {
        let params = card(name, "approved");
        let id = propose(&mut api, params.clone()).await;
        inbox.row_in(&id, "pending").await;
        let key = approved(&e2e, &mut api, &mut inbox, &id).await;
        let to = of(&bridges, params["bridge"].as_str().unwrap());
        assert_eq!(to.posts(&key).len(), 1, "{name}");
        assert_eq!(to.posts(&key)[0]["payload"], params["payload"], "{name}");
        assert_eq!(to.executions(&key), 1, "{name}");
    }
    let executed: usize = bridges.iter().map(|b| b.all_executions().len()).sum();
    assert_eq!(executed, CARDS.len());
}

/// The card's main ref: what a watch on it waits for news of.
fn target(params: &Value) -> String {
    let payload = &params["payload"];
    ["to", "ticket", "change", "in", "on"]
        .iter()
        .find_map(|f| payload[f].as_str())
        .unwrap()
        .to_owned()
}

/// Edit, defer until a time, defer until a watch fires, and dismiss, on the card `name`; the
/// edit changes its `text`.
async fn every_step(name: &str, names: &[&str]) {
    let (e2e, timer, bridges) = setup(names).await;
    let mut api = e2e.api().await;
    let mut inbox = Inbox::subscribe(&e2e).await;
    let params = card(name, "edit");
    let to = of(&bridges, params["bridge"].as_str().unwrap());

    // Edited, then approved: the edit is what is sent.
    let id = propose(&mut api, params.clone()).await;
    inbox.row_in(&id, "pending").await;
    let mut edited = params["payload"].clone();
    edited["text"] = json!(format!("{} (edited)", edited["text"].as_str().unwrap()));
    let (brief, key) = edit_and_approve(&mut api, &id, edited.clone()).await;
    assert_eq!(brief["what"]["revision"], 2, "{brief}");
    inbox.gone(&id).await;
    until_state(&e2e, &id, "sent").await;
    assert_eq!(to.posts(&key).len(), 1);
    assert_eq!(to.posts(&key)[0]["payload"], edited);
    assert_eq!(to.executions(&key), 1);

    // Deferred until a time: back, pending, at that time.
    let id = propose(&mut api, card(name, "later")).await;
    inbox.row_in(&id, "pending").await;
    let now = armageddon_core::clock::Clock::now(&*timer);
    let at = now + jiff::SignedDuration::from_hours(1);
    let deferred = api
        .ok(
            "proposals.defer",
            json!({"id": id, "until": {"on": "time", "at": at.to_string()}}),
        )
        .await;
    assert_eq!(deferred["state"]["state"], "deferred", "{deferred}");
    inbox
        .until("deferred until a time", |rows| {
            rows.get(&id)
                .is_none_or(|r| r["state"]["state"] == "deferred")
        })
        .await;
    timer.advance(Duration::from_secs(3600));
    inbox.row_in(&id, "pending").await;

    // Deferred until a watch fires: back, pending, at the next event on its ref.
    let watched = card(name, "watch");
    let subject = target(&watched);
    let id = propose(&mut api, watched).await;
    inbox.row_in(&id, "pending").await;
    let deferred = api
        .ok(
            "proposals.defer",
            json!({"id": id, "until": {"on": "event", "subject": subject}}),
        )
        .await;
    assert_eq!(deferred["state"]["state"], "deferred", "{deferred}");
    inbox
        .until("deferred until a watch", |rows| {
            rows.get(&id)
                .is_none_or(|r| r["state"]["state"] == "deferred")
        })
        .await;
    news(&e2e, &mut api, to, &subject, &timer).await;
    inbox.row_in(&id, "pending").await;

    // Dismissed: gone, and nothing sent.
    let id = propose(&mut api, card(name, "dismissed")).await;
    inbox.row_in(&id, "pending").await;
    api.ok("proposals.dismiss", json!({"id": id})).await;
    inbox.gone(&id).await;
    let dismissed = crate::m4::get(&mut api, &id).await;
    assert_eq!(dismissed["brief"]["state"]["state"], "dismissed");
    assert_eq!(to.all_executions().len(), 1, "{:?}", to.all_executions());
}

/// A new event on `subject`, pushed as `bridge` would push it, in its first scope.
async fn news(e2e: &E2e, api: &mut Api, bridge: &Bridge, subject: &str, timer: &ManualTimer) {
    let hello = api.ok("bridges.get", json!({"id": bridge.mock.id})).await["hello"].clone();
    let scope = hello["scopes"][0]["id"].as_str().unwrap();
    let kind = hello["event_kinds"][0].as_str().unwrap();
    let system = hello["system"].as_str().unwrap();
    let now = armageddon_core::clock::Clock::now(timer);
    let event = json!({"id": format!("{system}:e2e:news-{}", now.as_nanosecond()),
                       "kind": kind, "occurred_at": now.to_string(), "scope": scope,
                       "subject": subject, "text": "news"});
    let (status, body) = e2e
        .push(
            &bridge.mock.token,
            "/v1/events",
            &json!({"events": [event]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slack_card_edited_deferred_and_dismissed() {
    every_step("post-oncall", &["slack", "splunk"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jira_card_edited_deferred_and_dismissed() {
    every_step("comment-pay42", &["slack", "jira"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gitlab_card_edited_deferred_and_dismissed() {
    every_step("comment-118", &["gitlab"]).await;
}
