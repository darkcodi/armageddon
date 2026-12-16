//! What a bridge found, end to end (SPEC §12.4): an approved action whose precondition no longer
//! holds in the mock's world comes back `precondition_failed` with the bridge's `found`, and
//! the proposal is *Not sent* saying what was found, checked by the bridge.
//! - a ticket whose status changed: `found` is the status now;
//! - a ticket that isn't there: no `found`, on the precondition that failed (`exists` where the
//!   hello declares it for the kind, else the value's);
//! - a message you already answered: `changed_at` is your reply's time.

use std::sync::Arc;

use armageddond::timer::SystemTimer;
use serde_json::Value;

use crate::harness::{Api, E2e, time};
use crate::m4::{Bridge, approve, bridge, card, declared, propose, until_state};

async fn setup() -> (E2e, Api, Bridge, Bridge) {
    let mut e2e = E2e::start_dev(Arc::new(SystemTimer)).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    let jira = bridge(&mut e2e, &mut api, "jira", "jira").await;
    (e2e, api, slack, jira)
}

/// Approves `params`'s proposal and waits until it is `state`; its brief's state.
async fn approved_until(e2e: &E2e, api: &mut Api, params: Value, state: &str) -> (Value, String) {
    let id = propose(api, params).await;
    let (_, key) = approve(api, &id).await;
    let proposal = until_state(e2e, &id, state).await;
    (proposal["brief"]["state"].clone(), key)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_status_changed_is_found_by_the_bridge() {
    let (e2e, mut api, _slack, jira) = setup().await;
    // PAY-42 moves to In Review; the comment was prepared while it was In Progress.
    let moved = card("move-pay42", "found");
    let to = moved["payload"]["to_status"].as_str().unwrap().to_owned();
    approved_until(&e2e, &mut api, moved, "sent").await;
    let (state, key) =
        approved_until(&e2e, &mut api, card("comment-pay42", "found"), "not_sent").await;
    assert_eq!(state["precondition"], "ticket_status", "{state}");
    assert_eq!(state["found"], to.as_str(), "{state}");
    assert_eq!(state["by"], "bridge", "{state}");
    // The mock's `act` took it once and refused it; it was never sent again.
    assert_eq!(jira.executions(&key), 1);
    assert_eq!(jira.posts(&key).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_that_isnt_there_has_nothing_found() {
    let (e2e, mut api, _slack, jira) = setup().await;
    let text = card("comment-pay42", "gone").to_string();
    let gone: Value = serde_json::from_str(&text.replace("PAY-42", "PAY-999")).unwrap();
    let (state, key) = approved_until(&e2e, &mut api, gone, "not_sent").await;
    let declared = declared(&mut api, "jira", "ticket.comment").await;
    let failed = if declared.iter().any(|p| p == "exists") {
        "exists"
    } else {
        "ticket_status"
    };
    assert_eq!(state["precondition"], failed, "{state}");
    assert!(state.get("found").is_none(), "{state}");
    assert_eq!(state["by"], "bridge", "{state}");
    assert_eq!(jira.executions(&key), 1);
    assert_eq!(jira.posts(&key).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_you_already_answered_has_your_replys_time() {
    let (e2e, mut api, slack, _jira) = setup().await;
    let (first, _) = approved_until(&e2e, &mut api, card("reply-dana", "first"), "sent").await;
    let (state, key) =
        approved_until(&e2e, &mut api, card("reply-dana", "again"), "not_sent").await;
    assert_eq!(state["precondition"], "not_replied_since", "{state}");
    assert_eq!(state["by"], "bridge", "{state}");
    let replied = time(&state["changed_at"]).unwrap_or_else(|| panic!("no changed_at: {state}"));
    // Your reply was made between its approval and its outcome.
    let approved = time(&first["approval"]["at"]).unwrap();
    let sent = time(&first["at"]).unwrap();
    assert!(
        approved <= replied && replied <= sent + jiff::SignedDuration::from_secs(1),
        "{replied} isn't the first reply's time: {first}"
    );
    assert_eq!(slack.executions(&key), 1);
    assert_eq!(slack.posts(&key).len(), 1);
}
