//! Actions, against a fake `claude` that answers the mod's calls.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::{Acted, CheckOutcome};
use armageddon_proto::check::{CheckRequest, CheckResponse};
use armageddon_proto::error::ErrorDetail;
use armageddon_proto::{ErrorCode, Preconditions};
use common::*;
use serde_json::{Map, Value, json};
use slack_bridge::actions::{self, Acting};

const POSTED: &str = "1797328900.000100";

fn reply(in_ts: &str, since: &str) -> armageddon_proto::actions::ActionRequest {
    action(
        actions::REPLY,
        json!({"in": format!("slack:msg:{CHANNEL}:{in_ts}"), "text": "on it *today*"}),
        json!({"exists": true, "not_replied_since": since}),
    )
}

fn send_call(channel: &str, message: &str, root: Option<&str>) -> (String, Value) {
    let mut input = json!({"channel_id": channel, "message": message});
    if let Some(root) = root {
        input["thread_ts"] = json!(root);
    }
    ("slack_send_message".to_owned(), input)
}

fn rejected(acting: &Acting) -> &ErrorDetail {
    match &acting.acted {
        Acted::Rejected(detail) => detail,
        other => panic!("not rejected: {other:?}"),
    }
}

fn failed(acting: &Acting) -> &ErrorDetail {
    match &acting.acted {
        Acted::Failed(detail) => detail,
        other => panic!("not failed: {other:?}"),
    }
}

fn unknown(acting: &Acting) -> &str {
    match &acting.acted {
        Acted::Unknown(why) => why,
        other => panic!("not unknown: {other:?}"),
    }
}

#[tokio::test]
async fn a_reply_to_a_reply_goes_to_its_thread_once() {
    let fake = Fake::new();
    fake.answer(1, 1, &alone(DANA, "thanks, PAY-42 is ready"));
    let found = hit(CHANNEL, dana(), DANA, Some(ROOT), "thanks, PAY-42 is ready");
    fake.answer(1, 2, &search(&[found], None));
    fake.answer(2, 1, &thread());
    let link = format!(
        "https://acme.slack.com/archives/{CHANNEL}/p{}?thread_ts={ROOT}&cid={CHANNEL}",
        POSTED.replace('.', "")
    );
    fake.answer(3, 1, &json!({"ok": true, "message_link": link}));
    // My reply was at 07:40, before the time the action asks about.
    let action = reply(DANA, "2026-12-15T07:45:00Z");

    let acting = fake.act(&action).await;

    let Acted::Succeeded(receipt) = &acting.acted else {
        panic!("{acting:?}");
    };
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        json!({"external_id": POSTED, "ref": format!("slack:msg:{CHANNEL}:{POSTED}"), "url": link})
    );
    let write = send_call(CHANNEL, "on it *today*", Some(ROOT));
    assert_eq!(fake.runs(), 3);
    assert_eq!(fake.calls(3), [write]);
    assert!(!acting.needs_setup);

    let again = fake.act(&action).await;

    assert!(unknown(&again).contains("earlier attempt"), "{again:?}");
    assert_eq!(fake.runs(), 3);
}

#[tokio::test]
async fn a_reply_after_mine_is_refused_without_a_write() {
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    let found = hit(CHANNEL, dana(), ROOT, Some(ROOT), "Who takes the release?");
    fake.answer(1, 2, &search(&[found], None));

    let acting = fake.act(&reply(ROOT, "2026-12-15T07:35:00Z")).await;

    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        detail.field.as_deref(),
        Some("preconditions.not_replied_since")
    );
    assert_eq!(
        serde_json::to_value(detail).unwrap()["found"],
        "2026-12-15T07:40:00.0006Z"
    );
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn a_reaction_on_a_gone_message_fails_exists() {
    let fake = Fake::new();
    fake.fail(1, 1, "Failed to read thread: thread_not_found");
    let action = action(
        actions::REACT,
        json!({"on": format!("slack:msg:{CHANNEL}:{DANA}"), "emoji": "eyes"}),
        json!({"exists": true}),
    );

    let acting = fake.act(&action).await;

    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(detail.field.as_deref(), Some("preconditions.exists"));
    assert_eq!(fake.calls(1), [thread_call(DANA)]);
    assert_eq!(fake.runs(), 1);
}

/// A reply goes to the thread, and `slack.exists` names the message in it that it answers.
#[tokio::test]
async fn a_reply_to_a_message_that_is_gone_with_its_thread_fails_exists() {
    let fake = Fake::new();
    fake.fail(1, 1, "Failed to read thread: thread_not_found");
    fake.answer(1, 2, &search(&[], None));
    fake.fail(2, 1, "Failed to read thread: thread_not_found");
    let reply = action(
        actions::REPLY,
        json!({"in": format!("slack:msg:{CHANNEL}:{ROOT}"), "text": "on it"}),
        json!({"slack.exists": {"target": format!("slack:msg:{CHANNEL}:{DANA}"), "exists": true}}),
    );

    let acting = fake.act(&reply).await;

    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(detail.field.as_deref(), Some("preconditions.slack.exists"));
    assert_eq!(fake.calls(2), [thread_call(DANA)]);
    assert_eq!(fake.runs(), 2);
}

#[tokio::test]
async fn a_reaction_has_no_receipt() {
    let fake = Fake::new();
    fake.answer(1, 1, &alone(DANA, "thanks, PAY-42 is ready"));
    fake.answer(2, 1, &json!({"ok": true}));
    let action = action(
        actions::REACT,
        json!({"on": format!("slack:msg:{CHANNEL}:{DANA}"), "emoji": "white_check_mark"}),
        json!({"exists": true}),
    );

    let acting = fake.act(&action).await;

    let Acted::Succeeded(receipt) = &acting.acted else {
        panic!("{acting:?}");
    };
    assert_eq!(serde_json::to_value(receipt).unwrap(), json!({}));
    let write = (
        "slack_add_reaction".to_owned(),
        json!({"channel_id": CHANNEL, "message_ts": DANA, "emoji": "white_check_mark"}),
    );
    assert_eq!(fake.calls(2), [write]);
}

fn send_to_channel() -> armageddon_proto::actions::ActionRequest {
    action(
        actions::SEND,
        json!({"to": format!("slack:channel:{CHANNEL}"), "text": "release at 3"}),
        json!({}),
    )
}

#[tokio::test]
async fn slack_that_is_not_connected_fails_before_the_write() {
    let fake = Fake::new();
    fake.answer_mod(
        1,
        &json!({"connected": false, "reason": "auth", "message": "Sign in again."}),
    );

    let acting = fake.act(&send_to_channel()).await;

    let detail = failed(&acting);
    assert_eq!(detail.code, ErrorCode::UpstreamError);
    assert!(detail.message.contains("Sign in again."), "{detail:?}");
    assert!(acting.needs_setup);
}

#[tokio::test]
async fn a_mod_that_breaks_during_the_write_is_unknown() {
    let fake = Fake::new();
    fake.answer_mod(1, &json!({"broken": "timeout: no message"}));

    let acting = fake.act(&send_to_channel()).await;

    assert!(unknown(&acting).contains("may have happened"), "{acting:?}");
    let again = fake.act(&send_to_channel()).await;
    assert!(unknown(&again).contains("earlier attempt"), "{again:?}");
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn a_write_with_no_answer_is_unknown() {
    let fake = Fake::new();
    fake.answer(1, 1, &json!({"result": "Dana Kim (U0DANA0001)"}));
    let action = action(
        actions::SEND,
        json!({"to": "slack:user:U0DANA0001", "text": "release at 3", "text_format": "plain"}),
        json!({"exists": true}),
    );

    let acting = fake.act(&action).await;

    assert!(unknown(&acting).contains("no answer"), "{acting:?}");
    assert_eq!(
        fake.calls(1),
        [(
            "slack_read_user_profile".to_owned(),
            json!({"user_id": "U0DANA0001", "response_format": "concise"})
        )]
    );
    assert_eq!(
        fake.calls(2),
        [send_call("U0DANA0001", "release at 3", None)]
    );
}

#[tokio::test]
async fn a_write_slack_refuses_fails() {
    let fake = Fake::new();
    fake.fail(1, 1, "Failed to send message: channel_not_found");

    let acting = fake.act(&send_to_channel()).await;

    let detail = failed(&acting);
    assert_eq!(detail.code, ErrorCode::NotFound);
    assert_eq!(fake.runs(), 1);
    assert!(!fake.file("actions").join(KEY).exists());

    // Retrying the same key attempts the write again instead of returning Unknown.
    fake.answer(2, 1, &json!({"ok": true}));
    let retry = fake.act(&send_to_channel()).await;
    assert!(matches!(retry.acted, Acted::Succeeded(_)), "{retry:?}");
    assert_eq!(fake.runs(), 2);
    assert!(fake.file("actions").join(KEY).exists());
}

#[tokio::test]
async fn unsent_write_failures_remove_the_mark_so_retrying_attempts_the_write() {
    // NoSlack (!error.maybe_sent())
    let fake = Fake::new();
    fake.answer_mod(
        1,
        &json!({"connected": false, "reason": "auth", "message": "Sign in again."}),
    );
    let acting = fake.act(&send_to_channel()).await;
    assert_eq!(failed(&acting).code, ErrorCode::UpstreamError);
    assert!(acting.needs_setup);
    assert!(!fake.file("actions").join(KEY).exists());

    fake.answer(2, 1, &json!({"ok": true}));
    let retry = fake.act(&send_to_channel()).await;
    assert!(matches!(retry.acted, Acted::Succeeded(_)), "{retry:?}");
    assert_eq!(fake.runs(), 2);
    assert!(fake.file("actions").join(KEY).exists());

    // NotLoggedIn (!error.maybe_sent())
    let fake = Fake::new();
    fake.raw_report(
        1,
        &json!({"type": "result", "is_error": true, "num_turns": 0,
                "result": "Not logged in · Please run /login"}),
    );
    let acting = fake.act(&send_to_channel()).await;
    assert_eq!(failed(&acting).code, ErrorCode::Unauthorized);
    assert!(acting.needs_setup);
    assert!(!fake.file("actions").join(KEY).exists());

    fake.answer(2, 1, &json!({"ok": true}));
    let retry = fake.act(&send_to_channel()).await;
    assert!(matches!(retry.acted, Acted::Succeeded(_)), "{retry:?}");
    assert_eq!(fake.runs(), 2);

    // Mod refused call (!missing.maybe_sent)
    let fake = Fake::new();
    fake.answer_mod(1, &json!({"results": [{"refused": "blocked by mod"}]}));
    let acting = fake.act(&send_to_channel()).await;
    assert_eq!(failed(&acting).code, ErrorCode::UpstreamError);
    assert!(!fake.file("actions").join(KEY).exists());

    fake.answer(2, 1, &json!({"ok": true}));
    let retry = fake.act(&send_to_channel()).await;
    assert!(matches!(retry.acted, Acted::Succeeded(_)), "{retry:?}");
    assert_eq!(fake.runs(), 2);
}

#[tokio::test]
async fn exists_false_on_an_existing_target_fails_precondition_without_writing() {
    // send to an existing channel
    let fake = Fake::new();
    fake.answer(1, 1, &history(""));
    let send = action(
        actions::SEND,
        json!({"to": format!("slack:channel:{CHANNEL}"), "text": "release at 3"}),
        json!({"exists": false}),
    );
    let acting = fake.act(&send).await;
    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(detail.field.as_deref(), Some("preconditions.exists"));
    assert_eq!(serde_json::to_value(detail).unwrap()["found"], "true");
    assert_eq!(fake.runs(), 1);

    // react to an existing message
    let fake = Fake::new();
    fake.answer(1, 1, &alone(DANA, "thanks, PAY-42 is ready"));
    let react = action(
        actions::REACT,
        json!({"on": format!("slack:msg:{CHANNEL}:{DANA}"), "emoji": "eyes"}),
        json!({"exists": false}),
    );
    let acting = fake.act(&react).await;
    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(detail.field.as_deref(), Some("preconditions.exists"));
    assert_eq!(serde_json::to_value(detail).unwrap()["found"], "true");
    assert_eq!(fake.runs(), 1);

    // reply to an existing message
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    let found = hit(CHANNEL, dana(), ROOT, Some(ROOT), "Who takes the release?");
    fake.answer(1, 2, &search(&[found], None));
    let reply = action(
        actions::REPLY,
        json!({"in": format!("slack:msg:{CHANNEL}:{ROOT}"), "text": "on it"}),
        json!({"exists": false}),
    );
    let acting = fake.act(&reply).await;
    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(detail.field.as_deref(), Some("preconditions.exists"));
    assert_eq!(serde_json::to_value(detail).unwrap()["found"], "true");
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn non_bool_exists_precondition_is_rejected_as_invalid_payload() {
    let fake = Fake::new();
    for act in [
        action(
            actions::SEND,
            json!({"to": format!("slack:channel:{CHANNEL}"), "text": "hi"}),
            json!({"exists": "yes"}),
        ),
        action(
            actions::REACT,
            json!({"on": format!("slack:msg:{CHANNEL}:{DANA}"), "emoji": "eyes"}),
            json!({"exists": "yes"}),
        ),
        action(
            actions::REPLY,
            json!({"in": format!("slack:msg:{CHANNEL}:{ROOT}"), "text": "hi"}),
            json!({"exists": "yes"}),
        ),
    ] {
        let acting = fake.act(&act).await;
        let detail = rejected(&acting);
        assert_eq!(detail.code, ErrorCode::InvalidPayload);
        assert_eq!(detail.field.as_deref(), Some("preconditions.exists"));
    }
    assert_eq!(fake.runs(), 0);
}

#[test]
fn payloads_slack_cannot_take_are_problems() {
    let problems = |kind: &str, payload: Value| -> Vec<String> {
        actions::check(&action(kind, payload, json!({})))
            .iter()
            .map(|p| p.path.clone())
            .collect()
    };
    let long = "a".repeat(5001);
    assert_eq!(
        problems(
            actions::REPLY,
            json!({"in": "slack:channel:C0PAY00001", "text": " "})
        ),
        ["in", "text"]
    );
    assert_eq!(
        problems(
            actions::SEND,
            json!({"to": "slack:user:C0PAY00001", "text": long})
        ),
        ["to", "text"]
    );
    assert_eq!(
        problems(
            actions::REACT,
            json!({"on": format!("slack:msg:{CHANNEL}:{DANA}"), "emoji": ":eyes:"})
        ),
        ["emoji"]
    );
    let fine = json!({"in": format!("slack:msg:{CHANNEL}:{DANA}"), "text": "ok"});
    assert!(problems(actions::REPLY, fine).is_empty());
}

fn check_req(preconditions: Value, ignore_receipts: &[&str]) -> CheckRequest {
    let map: Map<String, Value> = serde_json::from_value(preconditions).unwrap();
    CheckRequest {
        preconditions: Preconditions::try_from(map).unwrap(),
        ignore_receipts: ignore_receipts.iter().map(|r| r.parse().unwrap()).collect(),
    }
}

fn assert_no_writes(fake: &Fake) {
    for run in 1..=fake.runs() {
        for (tool, _) in fake.calls(run) {
            assert!(
                tool != "slack_send_message" && tool != "slack_add_reaction",
                "unexpected write tool {tool} in run {run}"
            );
        }
    }
}

/// Thread with root (07:33:20) and only Armageddon's own reply (`MINE` at 07:40:00).
fn thread_with_only_my_reply() -> Value {
    json!({"messages": format!(
        "Channel: #pay-team ({CHANNEL})\n\n\
         === THREAD PARENT MESSAGE ===\n\
         From: sam <sam@example.com> (U0SAM00001)\n\
         Time: 2026-12-14 23:33:20 PST\n\
         Message TS: {ROOT}\n\
         > Who takes the release?\n\n\
         === THREAD REPLIES (1 of 1 replies) ===\n\n\
         --- Reply 1 of 1 ---\n\
         From: zzz <zed@example.com> ({ME})\n\
         Time: 2026-12-14 23:40:00 PST\n\
         Message TS: {MINE}\n\
         > I can, after lunch\n"),
        "pagination_info": "There are no more messages in this thread.\n"})
}

#[tokio::test]
async fn act_accepts_slack_prefixed_preconditions() {
    let thread_ref = format!("slack:msg:{CHANNEL}:{ROOT}");

    // slack.not_replied_since rejects when I replied after since.
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    let found = hit(CHANNEL, dana(), ROOT, Some(ROOT), "Who takes the release?");
    fake.answer(1, 2, &search(std::slice::from_ref(&found), None));
    let req = action(
        actions::REPLY,
        json!({"in": thread_ref, "text": "on it"}),
        json!({
            "slack.exists": {"target": thread_ref, "exists": true},
            "slack.not_replied_since": {"thread": thread_ref, "since": "2026-12-15T07:35:00Z"}
        }),
    );
    let acting = fake.act(&req).await;
    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        detail.field.as_deref(),
        Some("preconditions.slack.not_replied_since")
    );
    assert_no_writes(&fake);

    // slack.thread_quiet_since rejects when Dana posted after since.
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(1, 2, &search(&[found], None));
    let req = action(
        actions::REPLY,
        json!({"in": thread_ref, "text": "on it"}),
        json!({
            "slack.thread_quiet_since": {"thread": thread_ref, "since": "2026-12-15T08:00:00Z"}
        }),
    );
    let acting = fake.act(&req).await;
    let detail = rejected(&acting);
    assert_eq!(detail.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        detail.field.as_deref(),
        Some("preconditions.slack.thread_quiet_since")
    );
    assert_no_writes(&fake);

    // slack.exists: true succeeds and writes when channel exists.
    let fake = Fake::new();
    fake.answer(1, 1, &history(""));
    fake.answer(2, 1, &json!({"ok": true}));
    let req = action(
        actions::SEND,
        json!({"to": format!("slack:channel:{CHANNEL}"), "text": "shipped"}),
        json!({"slack.exists": true}),
    );
    let acting = fake.act(&req).await;
    assert!(matches!(acting.acted, Acted::Succeeded(_)), "{acting:?}");
    assert_eq!(fake.runs(), 2);
}

#[tokio::test]
async fn check_preconditions_thread_quiet_since_and_ignore_receipts() {
    let thread_ref = format!("slack:msg:{CHANNEL}:{ROOT}");
    let my_ref = format!("slack:msg:{CHANNEL}:{MINE}");
    let found = hit(CHANNEL, dana(), ROOT, Some(ROOT), "Who takes the release?");

    // 1. Passes when thread has no newer messages (since is after Dana's reply at 09:59:10).
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(1, 2, &search(std::slice::from_ref(&found), None));
    let req = check_req(
        json!({
            "slack.thread_quiet_since": {
                "thread": thread_ref,
                "since": "2026-12-15T10:00:00Z"
            }
        }),
        &[],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert_eq!(checking.outcome, CheckOutcome::ok());
    assert_no_writes(&fake);

    // 2. Passes when the ONLY newer message's ref IS in ignore_receipts (Armageddon's own post).
    let fake = Fake::new();
    fake.answer(1, 1, &thread_with_only_my_reply());
    fake.answer(1, 2, &search(std::slice::from_ref(&found), None));
    let req = check_req(
        json!({
            "slack.thread_quiet_since": {
                "thread": thread_ref,
                "since": "2026-12-15T07:35:00Z"
            }
        }),
        &[&my_ref],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert_eq!(checking.outcome, CheckOutcome::ok());
    assert_no_writes(&fake);

    // 3. Fails when another person (Dana) posts after since, even if my own post is ignored.
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(1, 2, &search(&[found], None));
    let req = check_req(
        json!({
            "slack.thread_quiet_since": {
                "thread": thread_ref,
                "since": "2026-12-15T07:35:00Z"
            }
        }),
        &[&my_ref],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    match checking.outcome {
        CheckOutcome::Reply(CheckResponse::Failed {
            precondition,
            found,
            message,
        }) => {
            assert_eq!(precondition.as_str(), "slack.thread_quiet_since");
            assert_eq!(found, "2026-12-15T09:59:10.0003Z");
            assert!(
                message
                    .as_deref()
                    .is_some_and(|m| m.contains("dana") && m.contains("PAY-42")),
                "{message:?}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_no_writes(&fake);
}

#[tokio::test]
async fn check_preconditions_exists_not_replied_and_unsupported() {
    let thread_ref = format!("slack:msg:{CHANNEL}:{ROOT}");
    let my_ref = format!("slack:msg:{CHANNEL}:{MINE}");
    let channel_ref = format!("slack:channel:{CHANNEL}");
    let found = hit(CHANNEL, dana(), ROOT, Some(ROOT), "Who takes the release?");

    // slack.exists: existing channel -> ok; missing channel -> failed (absent).
    let fake = Fake::new();
    fake.answer(1, 1, &history(""));
    let req = check_req(
        json!({"slack.exists": {"target": channel_ref, "exists": true}}),
        &[],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert_eq!(checking.outcome, CheckOutcome::ok());
    assert_no_writes(&fake);

    let fake = Fake::new();
    fake.fail(1, 1, "channel_not_found");
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert!(matches!(
        checking.outcome,
        CheckOutcome::Reply(CheckResponse::Failed { precondition, found, .. })
            if precondition.as_str() == "slack.exists" && found == "absent"
    ));
    assert_no_writes(&fake);

    // slack.not_replied_since: fails without ignore_receipts, passes when my post is ignored.
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(1, 2, &search(std::slice::from_ref(&found), None));
    let req = check_req(
        json!({
            "slack.not_replied_since": {
                "thread": thread_ref,
                "since": "2026-12-15T07:35:00Z"
            }
        }),
        &[],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert!(matches!(
        checking.outcome,
        CheckOutcome::Reply(CheckResponse::Failed { precondition, found, .. })
            if precondition.as_str() == "slack.not_replied_since"
                && found == "2026-12-15T07:40:00.0006Z"
    ));
    assert_no_writes(&fake);

    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(1, 2, &search(&[found], None));
    let req = check_req(
        json!({
            "slack.not_replied_since": {
                "thread": thread_ref,
                "since": "2026-12-15T07:35:00Z"
            }
        }),
        &[&my_ref],
    );
    let checking = actions::check_preconditions(Some(&fake.session()), &req).await;
    assert_eq!(checking.outcome, CheckOutcome::ok());
    assert_no_writes(&fake);

    // Unknown precondition -> Unsupported (even when unconfigured, zero runs!).
    let fake = Fake::new();
    let req = check_req(json!({"gitlab.head_sha": "deadbeef"}), &[]);
    let checking = actions::check_preconditions(None, &req).await;
    assert!(matches!(
        checking.outcome,
        CheckOutcome::Reply(CheckResponse::Unsupported { precondition, .. })
            if precondition.as_str() == "gitlab.head_sha"
    ));
    assert_eq!(fake.runs(), 0);
}
