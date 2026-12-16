//! An `unknown` from the mock: the action is the *Did it post?* row in the Inbox, and your
//! answer is recorded, `posted` or `failed`, with nothing sent again. *Check* asks the bridge
//! once, and runs nothing.

use std::sync::Arc;

use armageddond::timer::SystemTimer;
use serde_json::json;

use crate::harness::E2e;
use crate::m4::{Bridge, Inbox, approve, bridge, card, propose, until_state};

/// A `reply-dana` approved that the mock ends `unknown`; its proposal and key, the row in the
/// Inbox read.
async fn unknown(suffix: &str) -> (E2e, Bridge, String, String) {
    let mut e2e = E2e::start_dev(Arc::new(SystemTimer)).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    let mut inbox = Inbox::subscribe(&e2e).await;
    let id = propose(&mut api, card("reply-dana", suffix)).await;
    slack.queue("message.reply", "unknown");
    let (_, key) = approve(&mut api, &id).await;
    let row = inbox.row_in(&id, "unknown").await;
    // The row asks you: did it post?
    assert_eq!(
        row["state"]["approval"]["idempotency_key"],
        key.as_str(),
        "{row}"
    );
    assert_eq!(slack.executions(&key), 1);
    (e2e, slack, id, key)
}

#[tokio::test(flavor = "multi_thread")]
async fn did_it_post_yes_makes_it_posted_and_sends_nothing() {
    let (e2e, slack, id, key) = unknown("unknown-yes").await;
    let mut api = e2e.api().await;
    let answered = api
        .ok(
            "proposals.answer_unknown",
            json!({"id": id, "posted": true}),
        )
        .await;
    assert_eq!(answered["state"]["state"], "sent", "{answered}");
    assert_eq!(answered["state"]["confirmed"], "you", "{answered}");
    until_state(&e2e, &id, "sent").await;
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn did_it_post_no_makes_it_failed_and_sends_nothing() {
    let (e2e, slack, id, key) = unknown("unknown-no").await;
    let mut api = e2e.api().await;
    let answered = api
        .ok(
            "proposals.answer_unknown",
            json!({"id": id, "posted": false}),
        )
        .await;
    assert_eq!(answered["state"]["state"], "failed", "{answered}");
    until_state(&e2e, &id, "failed").await;
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
}

/// `bridges.check_action` on an `unknown`, over the socket: one Get, nothing run again.
#[tokio::test(flavor = "multi_thread")]
async fn check_asks_the_bridge_once_and_runs_nothing() {
    let (e2e, slack, _id, key) = unknown("unknown-check").await;
    let mut api = e2e.api().await;
    let before = slack.gets(&key);
    let item = api
        .ok(
            "bridges.check_action",
            json!({"bridge": "slack", "idempotency_key": key}),
        )
        .await;
    assert_eq!(item["call"]["idempotency_key"], key.as_str(), "{item}");
    assert_eq!(slack.gets(&key), before + 1);
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
}
