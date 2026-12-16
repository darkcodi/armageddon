//! SPEC §21.4, the connection dropped mid-action: the Post's answer never comes, so the daemon
//! asks with a Get, and each of its three answers is followed through. The bridge executes the
//! key once in all three:
//! - `404`, the Post never reached it: sent again, with the same key and the same bytes;
//! - `pending`, it holds the key: the daemon waits for the outcome's push;
//! - final: the outcome is recorded from the Get.

use std::sync::Arc;

use armageddond::timer::SystemTimer;

use crate::harness::E2e;
use crate::m4::{Bridge, approve, bridge, card, propose, until_state};
use crate::relay::Rule;
use crate::reply::answers;

/// A daemon with `--dev` and slack's mock; `reply-dana` proposed with a key of `suffix`.
async fn setup(suffix: &str) -> (E2e, Bridge, String) {
    let mut e2e = E2e::start_dev(Arc::new(SystemTimer)).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    let id = propose(&mut api, card("reply-dana", suffix)).await;
    (e2e, slack, id)
}

fn calls(list: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    list.iter()
        .map(|(c, a)| ((*c).to_owned(), Some((*a).to_owned())))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_that_never_arrived_is_sent_again_with_the_same_key_and_bytes() {
    let (e2e, slack, id) = setup("dropped-404").await;
    let mut api = e2e.api().await;
    // Read, then the connection closed: the mock never has it.
    slack.calls.next("POST", "/v1/actions", Rule::Cut);
    let (_, key) = approve(&mut api, &id).await;
    until_state(&e2e, &id, "sent").await;

    assert_eq!(
        answers(&e2e, &key),
        calls(&[
            ("post", "no_answer"),
            ("get", "not_found"),
            ("post", "accepted")
        ])
    );
    let posts: Vec<Vec<u8>> = slack
        .calls
        .of("POST", "/v1/actions")
        .into_iter()
        .filter(|s| s.json()["idempotency_key"] == key.as_str())
        .map(|s| s.body)
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[0], posts[1],
        "the Post sent again isn't the same bytes"
    );
    assert_eq!(slack.executions(&key), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_the_bridge_holds_waits_for_its_push() {
    let (e2e, slack, id) = setup("dropped-pending").await;
    let mut api = e2e.api().await;
    // The mock takes it and holds it 2 s; its 202 is lost on the way back.
    slack.queue("message.reply", "hold:2");
    slack.calls.next("POST", "/v1/actions", Rule::Swallow);
    let (_, key) = approve(&mut api, &id).await;
    until_state(&e2e, &id, "sent").await;

    assert_eq!(
        answers(&e2e, &key),
        calls(&[("post", "no_answer"), ("get", "pending")])
    );
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
    // The outcome came by its push.
    assert!(
        slack
            .pushes
            .of("POST", "/v1/outcomes")
            .iter()
            .any(|s| String::from_utf8_lossy(&s.body).contains(&key))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_done_before_the_get_is_recorded_from_the_get() {
    let (e2e, slack, id) = setup("dropped-final").await;
    let mut api = e2e.api().await;
    // The 202 is lost, the outcome's push refused, and the Get held until the mock is done.
    slack.calls.next("POST", "/v1/actions", Rule::Swallow);
    slack.calls.next("GET", "/v1/actions/", Rule::Hold);
    slack
        .pushes
        .always("POST", "/v1/outcomes", Rule::Answer(503));
    let (_, key) = approve(&mut api, &id).await;
    slack.pushes.until("the outcome's push", |seen| {
        seen.iter().any(|s| {
            s.path.starts_with("/v1/outcomes") && String::from_utf8_lossy(&s.body).contains(&key)
        })
    });
    slack.calls.release();
    until_state(&e2e, &id, "sent").await;
    slack.pushes.clear();

    assert_eq!(
        answers(&e2e, &key),
        calls(&[("post", "no_answer"), ("get", "final")])
    );
    assert_eq!(slack.posts(&key).len(), 1);
    assert_eq!(slack.executions(&key), 1);
}
