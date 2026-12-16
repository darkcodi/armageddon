//! Actions change the mock's world, and end as the scenario, a flag or a queued outcome says;
//! requests are answered from the world.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use armageddon_bridge::testing::FakeDaemon;
use armageddon_mock::{Mock, Outcome, Scenario, executions, queue};
use common::*;
use serde_json::{Value, json};

const SAM: &str = "slack:msg:C0123:1734259000.000050";
const DANA: &str = "slack:msg:C0123:1734259200.000100";

fn reply(text: &str) -> Value {
    json!({"in": DANA, "text": text, "text_format": "plain"})
}

/// The ref and url a reply made at the story's now has: Slack's ts is its time.
fn made_now() -> (String, String) {
    let secs = now().as_jiff().as_second();
    (
        format!("slack:msg:C0123:{secs}.000000"),
        format!("https://acme.slack.com/archives/C0123/p{secs}000000"),
    )
}

async fn thread(played: &Played, daemon: &FakeDaemon, of: &str) -> Vec<Value> {
    let (outcome, events) = ask(played, daemon, "thread", json!({"ref": of})).await;
    assert_eq!(outcome["status"], "completed", "{outcome}");
    events
}

/// A reply is a message by the account in the thread: its receipt names it, the next scan of
/// its channel finds it (not the mentions scope, a search for mentions), and so does `thread`.
#[tokio::test]
async fn a_reply_is_in_the_world_as_its_receipt_says() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("slack").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    assert_eq!(ids(&thread(&played, &daemon, DANA).await), [SAM, DANA]);

    let (status, _) = act(&played, 1, "message.reply", reply("Looking now"), json!({})).await;
    assert_eq!(status, 202);
    let outcome = outcome(&daemon, 1).await;
    let (r#ref, url) = made_now();
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
    assert_eq!(outcome["receipt"]["ref"], r#ref.as_str());
    assert_eq!(outcome["receipt"]["url"], url.as_str());

    clock.advance(Duration::from_secs(1));
    let scanned = scan(
        &mock,
        &played,
        "channel:C0123",
        "2026-12-15T11:00:00Z",
        "2026-12-15T11:25:00Z",
    )
    .await;
    assert_eq!(ids(&scanned), [r#ref.as_str()]);
    let made = &scanned[0];
    assert_eq!(made["kind"], "message.thread_reply");
    assert_eq!(made["subject"], SAM);
    assert_eq!(made["subject_title"], "#team-payments: release planning");
    assert_eq!(made["actor"]["id"], "U0ZZZ");
    assert_eq!(
        made["actor"]["is_me"], true,
        "the account's own (SPEC §21.3)"
    );
    assert_eq!(made["text"], "Looking now");
    assert_eq!(made["occurred_at"], "2026-12-15T11:24:00Z");
    assert_eq!(made["scope"], "channel:C0123");
    assert!(
        scan(
            &mock,
            &played,
            "mentions",
            "2026-12-15T11:00:00Z",
            "2026-12-15T11:25:00Z"
        )
        .await
        .is_empty()
    );
    assert_eq!(
        ids(&thread(&played, &daemon, SAM).await),
        [SAM, DANA, r#ref.as_str()]
    );
    assert_eq!(executions(dir.path()).unwrap()[&key(1)], 1);
}

/// A message sent to a channel is the account's own in that channel: its receipt names it,
/// and the next scan of the channel finds it.
#[tokio::test]
async fn a_sent_message_is_in_its_channel_as_its_receipt_says() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("slack").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    let text = "Rolling back v2.31.1: p95 is over 800 ms";
    act(
        &played,
        1,
        "message.send",
        json!({"to": "slack:channel:C0456", "text": text, "text_format": "plain"}),
        json!({}),
    )
    .await;
    let sent = outcome(&daemon, 1).await;
    assert_eq!(sent["status"], "succeeded", "{sent}");
    let secs = now().as_jiff().as_second();
    assert_eq!(
        sent["receipt"]["ref"],
        format!("slack:msg:C0456:{secs}.000000")
    );
    assert_eq!(
        sent["receipt"]["url"],
        format!("https://acme.slack.com/archives/C0456/p{secs}000000")
    );
    clock.advance(Duration::from_secs(1));
    let (from, to) = ("2026-12-15T11:20:00Z", "2026-12-15T11:25:00Z");
    let found = scan(&mock, &played, "channel:C0456", from, to).await;
    assert_eq!(ids(&found), [sent["receipt"]["ref"].as_str().unwrap()]);
    assert_eq!(found[0]["kind"], "message.channel");
    assert_eq!(found[0]["text"], text);
    assert_eq!(found[0]["actor"]["is_me"], true);
    assert_eq!(found[0]["location"]["label"], "#checkout-oncall");
    assert!(
        scan(&mock, &played, "channel:C0123", from, to)
            .await
            .is_empty()
    );
}

/// `not_replied_since` holds until the account replies in the thread after that time. A reply
/// in a thread that isn't there fails `exists` first, and reacting to a message that isn't
/// there does too.
#[tokio::test]
async fn not_replied_since_is_checked_against_the_world() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    // As the daemon sends them: every precondition the scenario declares.
    let since = |t: &str| json!({"not_replied_since": t, "exists": true});
    act(
        &played,
        1,
        "message.reply",
        reply("first"),
        since("2026-12-15T10:00:00Z"),
    )
    .await;
    assert_eq!(outcome(&daemon, 1).await["status"], "succeeded");

    // A rejected call leaves a queued outcome for the next.
    queue(
        dir.path(),
        "message.reply",
        &"unknown:lost".parse().unwrap(),
    )
    .unwrap();
    act(
        &played,
        2,
        "message.reply",
        reply("second"),
        since("2026-12-15T11:00:00Z"),
    )
    .await;
    let refused = outcome(&daemon, 2).await;
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert_eq!(refused["error"]["code"], "precondition_failed");
    assert_eq!(refused["error"]["field"], "preconditions.not_replied_since");
    // When the account replied, in RFC 3339: the reply sent first, at the story's now.
    assert_eq!(
        refused["error"]["found"], "2026-12-15T11:24:00Z",
        "{refused}"
    );

    act(
        &played,
        3,
        "message.reply",
        reply("third"),
        since("2026-12-15T11:30:00Z"),
    )
    .await;
    assert_eq!(outcome(&daemon, 3).await["status"], "unknown");
    assert_eq!(
        thread(&played, &daemon, DANA).await.len(),
        4,
        "the second isn't in it"
    );

    // A thread that isn't there has no reply to find either: `exists` says it is gone.
    let gone = "slack:msg:C0123:1734250000.000001";
    let nothing = json!({
        "code": "precondition_failed",
        "message": "exists: found nothing",
        "field": "preconditions.exists"
    });
    act(
        &played,
        4,
        "message.reply",
        json!({"in": gone, "text": "Still there?", "text_format": "plain"}),
        since("2026-12-15T10:00:00Z"),
    )
    .await;
    assert_eq!(outcome(&daemon, 4).await["error"], nothing);
    act(
        &played,
        5,
        "message.react",
        json!({"on": gone, "emoji": "eyes"}),
        json!({"exists": true}),
    )
    .await;
    assert_eq!(outcome(&daemon, 5).await["error"], nothing);
}

/// A queued outcome is for the next call alone; failed changes nothing; then the scenario's.
#[tokio::test]
async fn a_queued_outcome_is_for_the_next_call_alone() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    let failed: Outcome = "failed:upstream_error:Slack answered 500".parse().unwrap();
    queue(dir.path(), "message.reply", &failed).unwrap();

    act(&played, 1, "message.reply", reply("one"), json!({})).await;
    let first = outcome(&daemon, 1).await;
    assert_eq!(first["status"], "failed", "{first}");
    assert_eq!(first["error"]["code"], "upstream_error");
    assert_eq!(first["error"]["message"], "Slack answered 500");
    assert_eq!(first["error"]["retryable"], false, "{first}");
    assert_eq!(
        thread(&played, &daemon, DANA).await.len(),
        2,
        "nothing happened"
    );

    let retryable: Outcome = "retryable:rate_limited".parse().unwrap();
    queue(dir.path(), "message.reply", &retryable).unwrap();
    act(&played, 2, "message.reply", reply("two"), json!({})).await;
    let second = outcome(&daemon, 2).await;
    assert_eq!(second["status"], "failed", "{second}");
    assert_eq!(second["error"]["code"], "rate_limited");
    assert_eq!(second["error"]["retryable"], true, "{second}");
    assert_eq!(thread(&played, &daemon, DANA).await.len(), 2);

    act(&played, 3, "message.reply", reply("three"), json!({})).await;
    assert_eq!(outcome(&daemon, 3).await["status"], "succeeded");
    assert_eq!(thread(&played, &daemon, DANA).await.len(), 3);
    assert!(
        queue(dir.path(), "test.echo", &failed).is_err(),
        "the SDK's own"
    );
}

/// An outcome set for every call (`--outcome`) holds after a queued one; `unknown` did post.
#[tokio::test]
async fn a_set_outcome_holds_for_every_call_and_unknown_did_post() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("slack").unwrap()).outcome(
        "message.reply",
        "unknown:the answer never came".parse().unwrap(),
    );
    let (played, _clock) = at_now(mock, &daemon, dir.path()).await;
    queue(dir.path(), "message.reply", &Outcome::Succeeded).unwrap();
    for n in 1..=3 {
        act(
            &played,
            n,
            "message.reply",
            reply(&format!("n{n}")),
            json!({}),
        )
        .await;
    }
    let mut statuses = Vec::new();
    for n in 1..=3 {
        statuses.push(outcome(&daemon, n).await["status"].clone());
    }
    assert_eq!(statuses, ["succeeded", "unknown", "unknown"]);
    assert_eq!(
        thread(&played, &daemon, DANA).await.len(),
        5,
        "an unknown one did post"
    );
}

/// `settle` ends unknown at once, then settles on the SDK's clock: as succeeded with the reply
/// in the world from the start, or as failed with the world unchanged.
#[tokio::test]
async fn a_settled_action_ends_unknown_then_as_it_says() {
    for (then, status, posted, retryable) in [
        ("succeeded", "succeeded", 3, None),
        (
            "failed:not_found:the thread is gone",
            "failed",
            2,
            Some(false),
        ),
        ("retryable:unavailable", "failed", 2, Some(true)),
    ] {
        let daemon = FakeDaemon::accepting().await;
        let dir = tempfile::tempdir().unwrap();
        let (played, clock) = at_now(
            Mock::new(Scenario::named("slack").unwrap()),
            &daemon,
            dir.path(),
        )
        .await;
        queue(
            dir.path(),
            "message.reply",
            &format!("settle:30:{then}").parse().unwrap(),
        )
        .unwrap();
        act(&played, 1, "message.reply", reply("late"), json!({})).await;
        assert_eq!(outcome(&daemon, 1).await["status"], "unknown", "{then}");
        until("the settle's wait", || {
            clock.sleeps().contains(&Duration::from_secs(30))
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let of_key = |daemon: &FakeDaemon| {
            daemon
                .outcomes()
                .into_iter()
                .filter(|o| o["idempotency_key"] == key(1))
                .collect::<Vec<_>>()
        };
        assert_eq!(of_key(&daemon).len(), 1, "not before its time");
        clock.advance(Duration::from_secs(30));
        until("the settled outcome", || of_key(&daemon).len() == 2).await;
        let settled = &of_key(&daemon)[1];
        assert_eq!(settled["status"], status, "{then}");
        assert_eq!(settled["error"]["retryable"].as_bool(), retryable, "{then}");
        assert_eq!(thread(&played, &daemon, DANA).await.len(), posted, "{then}");
        assert_eq!(executions(dir.path()).unwrap()[&key(1)], 1);
    }
}

/// `hold` waits on the SDK's clock before it ends.
#[tokio::test]
async fn a_held_action_ends_once_its_time_has_passed() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    queue(
        dir.path(),
        "message.reply",
        &"hold:30:failed:unavailable".parse().unwrap(),
    )
    .unwrap();
    act(&played, 1, "message.reply", reply("slow"), json!({})).await;
    until("the hold", || {
        clock.sleeps().contains(&Duration::from_secs(30))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(daemon.outcomes().is_empty(), "not before its time");
    clock.advance(Duration::from_secs(30));
    let ended = outcome(&daemon, 1).await;
    assert_eq!(
        (&ended["status"], &ended["error"]["code"]),
        (&json!("failed"), &json!("unavailable"))
    );
}

/// The mock counts its executions per key: the same key sent twice runs once.
#[tokio::test]
async fn executions_are_counted_per_key() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    act(&played, 1, "message.reply", reply("once"), json!({})).await;
    outcome(&daemon, 1).await;
    act(&played, 1, "message.reply", reply("once"), json!({})).await;
    act(
        &played,
        2,
        "message.react",
        json!({"on": DANA, "emoji": "eyes"}),
        json!({}),
    )
    .await;
    outcome(&daemon, 2).await;
    let counts = executions(dir.path()).unwrap();
    assert_eq!(counts.len(), 2, "{counts:?}");
    assert_eq!((counts[&key(1)], counts[&key(2)]), (1, 1));
}

/// Requests read the world: `search` newest first and within a scope, and `not_found` for
/// what isn't there.
#[tokio::test]
async fn requests_are_answered_from_the_world() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    let (_, found) = ask(&played, &daemon, "search", json!({"query": "RELEASE"})).await;
    assert_eq!(ids(&found), [DANA, SAM]);
    let (_, found) = ask(
        &played,
        &daemon,
        "search",
        json!({"query": "release", "scope": "mentions"}),
    )
    .await;
    assert_eq!(ids(&found), [DANA]);
    let (missing, _) = ask(
        &played,
        &daemon,
        "thread",
        json!({"ref": "slack:msg:C0123:1.000000"}),
    )
    .await;
    assert_eq!(missing["status"], "failed", "{missing}");
    assert_eq!(missing["error"]["code"], "not_found");
}

/// A reply to a Confluence comment on a page is a comment by the account: it shows where the
/// comment was found but in the mentions search, and its receipt links to it on the page.
#[tokio::test]
async fn a_reply_to_a_page_comment_shows_where_the_comment_was() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("confluence").unwrap());
    let (played, clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    let set = json!({
        "base_revision": "r0",
        "values": {"base_url": "https://acme.atlassian.net/wiki"},
        "secrets": {"api_token": "test-secret-value"}
    });
    assert_eq!(put_settings(&played, &set).await.0, 200);
    let mention = "confluence:comment:88213";
    act(
        &played,
        1,
        "message.reply",
        json!({"in": mention, "text": "Checking"}),
        json!({}),
    )
    .await;
    let done = outcome(&daemon, 1).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    let made = done["receipt"]["ref"].as_str().unwrap().to_owned();
    assert!(made.starts_with("confluence:comment:"), "{made}");
    assert_eq!(
        done["receipt"]["url"],
        format!(
            "https://acme.atlassian.net/wiki/spaces/PAY/pages/4411?focusedCommentId={}",
            made.rsplit(':').next().unwrap()
        )
    );

    clock.advance(Duration::from_secs(1));
    let (from, to) = ("2026-12-15T11:00:00Z", "2026-12-15T11:25:00Z");
    let comments = scan(&mock, &played, "comments", from, to).await;
    // Sam's comment at 11:22, then the reply.
    assert_eq!(ids(&comments), ["confluence:comment:88220", made.as_str()]);
    assert_eq!(comments[1]["subject"], "confluence:page:4411");
    assert_eq!(comments[1]["subject_title"], "Refunds: rounding rules");
    assert!(scan(&mock, &played, "mentions", from, to).await.is_empty());
}

/// A precondition whose value or target the mock can't read is refused, never passed, and
/// the world doesn't change (SPEC §12.4).
#[tokio::test]
async fn a_precondition_the_mock_cant_read_is_refused() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let (played, _clock) = at_now(
        Mock::new(Scenario::named("slack").unwrap()),
        &daemon,
        dir.path(),
    )
    .await;
    let soon = json!({"not_replied_since": "soon"});
    act(&played, 1, "message.reply", reply("now"), soon).await;
    let refused = outcome(&daemon, 1).await;
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert_eq!(refused["error"]["code"], "precondition_failed");
    assert_eq!(refused["error"]["field"], "preconditions.not_replied_since");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("\"soon\""),
        "{refused}"
    );
    // A number isn't a time either. (A standard payload without its target never gets here:
    // the SDK refuses it as invalid_payload.)
    act(
        &played,
        2,
        "message.reply",
        reply("now"),
        json!({"not_replied_since": 5}),
    )
    .await;
    let refused = outcome(&daemon, 2).await;
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert_eq!(
        thread(&played, &daemon, DANA).await.len(),
        2,
        "nothing happened"
    );
}
