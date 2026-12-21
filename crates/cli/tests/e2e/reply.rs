//! SPEC §21.3, a reply approved, end to end: the Post carries the key, the kind, the approved
//! text byte for byte, `not_replied_since` and the 15-minute deadline; the mock answers 202 and
//! pushes `succeeded` with its receipt; at the next scan the reply comes back as your own event,
//! the receipt's ref. It is the action's line in its workstream's timeline, no new input in the
//! Inbox, and Activity has it sent.

use std::sync::Arc;

use armageddond::timer::SystemTimer;
use serde_json::json;

use crate::harness::{E2e, time};
use crate::m4::{Inbox, approve, bridge, card, declared, get, propose, until_state};

/// The action's calls and their answers, as the executor logged them.
pub fn answers(e2e: &E2e, key: &str) -> Vec<(String, Option<String>)> {
    let db = rusqlite::Connection::open_with_flags(
        e2e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut statement = db
        .prepare("SELECT call, answer FROM action_calls WHERE idempotency_key = ?1 ORDER BY n")
        .unwrap();
    statement
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_approved_is_posted_once_and_comes_back_as_yours() {
    let mut e2e = E2e::start_dev(Arc::new(SystemTimer)).await;
    let mut api = e2e.api().await;
    let slack = bridge(&mut e2e, &mut api, "slack", "slack").await;
    let mut inbox = Inbox::subscribe(&e2e).await;

    let params = card("reply-dana", "e2e");
    let id = propose(&mut api, params.clone()).await;
    inbox.row_in(&id, "pending").await;
    let approved = get(&mut api, &id).await;
    slack.queue("message.reply", "succeeded");
    let (brief, key) = approve(&mut api, &id).await;
    let sent = until_state(&e2e, &id, "sent").await;

    // The Post, as the bridge was given it.
    let posts = slack.posts(&key);
    assert_eq!(posts.len(), 1, "{posts:?}");
    let post = &posts[0];
    assert_eq!(post["idempotency_key"], key.as_str());
    assert_eq!(post["kind"], "message.reply");
    assert_eq!(post["payload"], params["payload"], "{post}");
    assert_eq!(
        post["payload"]["text"].as_str().unwrap().as_bytes(),
        params["payload"]["text"].as_str().unwrap().as_bytes()
    );
    // Its preconditions are the ones approved, each one the hello declares for the kind.
    let declared = declared(&mut api, "slack", "message.reply").await;
    let preconditions = post["preconditions"].as_object().unwrap();
    assert_eq!(post["preconditions"], approved["action"]["preconditions"]);
    for name in preconditions.keys() {
        assert!(
            declared.contains(name),
            "{name} isn't declared: {declared:?}"
        );
    }
    // `not_replied_since` is the time of Dana's message, as the store has it.
    let dana = params["payload"]["in"].as_str().unwrap();
    let found = api
        .ok(
            "events.search",
            json!({"text": "PAY-42 before the release", "bridge": "slack", "limit": 20}),
        )
        .await;
    let dana_at = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event"]["id"] == dana)
        .map(|e| e["event"]["occurred_at"].clone())
        .unwrap_or_else(|| panic!("no {dana}: {found}"));
    assert_eq!(time(&preconditions["not_replied_since"]), time(&dana_at));
    // The deadline: 15 minutes after the approval.
    let approval = &brief["state"]["approval"];
    let at = time(&approval["at"]).unwrap();
    assert_eq!(time(&post["deadline"]), time(&approval["deadline"]));
    assert_eq!(
        time(&post["deadline"]),
        Some(at + jiff::SignedDuration::from_mins(15))
    );
    // 202, then the outcome pushed.
    let calls = crate::reply::answers(&e2e, &key);
    assert_eq!(
        calls,
        [("post".to_owned(), Some("accepted".to_owned()))],
        "{calls:?}"
    );
    assert_eq!(slack.executions(&key), 1);
    let receipt = sent["brief"]["state"]["receipt"]["ref"]
        .as_str()
        .unwrap_or_else(|| panic!("no receipt: {sent}"))
        .to_owned();

    // The next scan brings the reply back, as yours.
    let rows = inbox.rows.len();
    api.ok(
        "bridges.scan_now",
        json!({"id": "slack", "scopes": ["channel:C0123"]}),
    )
    .await;
    let text = params["payload"]["text"].as_str().unwrap().to_owned();
    let mine = e2e
        .until("bridges", "the reply at the next scan", async |api| {
            let found = api
                .ok(
                    "events.search",
                    json!({"text": "rounding fix", "bridge": "slack", "limit": 50}),
                )
                .await;
            found["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["event"]["id"] == receipt.as_str())
                .cloned()
        })
        .await;
    assert_eq!(mine["event"]["actor"]["is_me"], true, "{mine}");
    assert_eq!(mine["event"]["text"], text.as_str(), "{mine}");

    // The action's line in its workstream, with that receipt; no new row in the Inbox.
    let workstream = approved["brief"]["workstream"]["id"].clone();
    let timeline = api
        .ok("workstreams.timeline", json!({"id": workstream}))
        .await;
    let items = timeline["items"].as_array().unwrap();
    let action = items
        .iter()
        .find(|i| i["item"] == "action" && i["proposal"]["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no action line: {timeline}"));
    assert_eq!(action["proposal"]["state"]["state"], "sent");
    assert_eq!(
        action["proposal"]["state"]["receipt"]["ref"],
        receipt.as_str()
    );
    let fresh = Inbox::subscribe(&e2e).await.rows;
    assert!(fresh.len() <= rows, "the reply made Inbox rows: {fresh:?}");
    assert!(
        !fresh
            .values()
            .any(|r| r.to_string().contains(receipt.as_str())),
        "{fresh:?}"
    );

    // Activity: the action, sent.
    let activity = api
        .ok(
            "activity.list",
            json!({"workstream_id": workstream, "limit": 50}),
        )
        .await;
    let item = activity["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"]["type"] == "action" && i["item"]["proposal"]["id"] == id.as_str())
        .unwrap_or_else(|| panic!("not in Activity: {activity}"));
    assert_eq!(item["item"]["proposal"]["state"]["state"], "sent", "{item}");
    assert_eq!(slack.executions(&key), 1);
    e2e.stop().await;
}
