//! Requests, against a fake `claude` that makes every call it is told to make.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_proto::ErrorCode;
use armageddon_proto::requests::RequestCall;
use common::*;
use serde_json::{Value, json};
use slack_bridge::requests::{self, Reading};

fn events(reading: &Reading) -> Vec<Value> {
    match &reading.outcome {
        Ok(found) => {
            assert!(found.problems.is_empty(), "{:?}", found.problems);
            values(&found.events)
        }
        Err(e) => panic!("failed: {e:?}"),
    }
}

fn failure(reading: &Reading) -> (ErrorCode, String) {
    match &reading.outcome {
        Ok(found) => panic!("not failed: {found:?}"),
        Err(e) => e.clone(),
    }
}

#[tokio::test]
async fn a_thread_asked_by_its_root_is_every_message_in_it() {
    let fake = Fake::new();
    fake.answer(1, 1, &thread());
    fake.answer(
        1,
        2,
        &search(
            &[hit(
                CHANNEL,
                dana(),
                ROOT,
                Some(ROOT),
                "Who takes the release?",
            )],
            None,
        ),
    );

    let reading = fake
        .request(
            "thread",
            json!({"ref": format!("slack:msg:{CHANNEL}:{ROOT}")}),
        )
        .await;

    assert_eq!(fake.runs(), 1);
    assert_eq!(
        fake.calls(1),
        [
            thread_call(ROOT),
            (
                "slack_search_public_and_private".to_owned(),
                json!({"filters": format!("in:<#{CHANNEL}>"), "after": "1797319999",
                       "before": "1797320001", "sort": "timestamp", "include_context": false,
                       "include_bots": true, "limit": 20, "natural_language_query": ""})
            ),
        ]
    );
    assert_eq!(reading.workspace.as_deref(), Some("https://acme.slack.com"));
    assert!(!reading.needs_setup);
    let events = events(&reading);
    let [root, mine, dana] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(root["id"], format!("slack:msg:{CHANNEL}:{ROOT}"));
    assert_eq!(root["kind"], "message.channel");
    assert_eq!(root["request_id"], REQUEST);
    assert_eq!(root.get("scope"), None);
    assert_eq!(mine["actor"]["is_me"], true);
    assert_eq!(dana["kind"], "message.thread_reply");
    assert_eq!(dana["subject"], root["id"]);
    assert_eq!(dana["subject_title"], "#pay-team: Who takes the release?");
    assert_eq!(dana["refs"], json!(["jira:issue:PAY-42"]));
    assert_eq!(dana["context"][1]["text"], "I can, after lunch");
    assert_eq!(
        dana["url"],
        format!(
            "https://acme.slack.com/archives/{CHANNEL}/p1797328750000300?thread_ts={ROOT}&cid={CHANNEL}"
        )
    );
}

#[tokio::test]
async fn a_thread_asked_by_a_reply_is_read_from_its_root() {
    let fake = Fake::new();
    fake.answer(1, 1, &alone(DANA, "thanks, PAY-42 is ready"));
    fake.answer(
        1,
        2,
        &search(
            &[hit(
                CHANNEL,
                dana(),
                DANA,
                Some(ROOT),
                "thanks, PAY-42 is ready",
            )],
            None,
        ),
    );
    fake.answer(2, 1, &thread());

    let reading = fake
        .request(
            "thread",
            json!({"ref": format!("slack:msg:{CHANNEL}:{DANA}")}),
        )
        .await;

    assert_eq!(fake.runs(), 2);
    assert_eq!(fake.calls(1)[0], thread_call(DANA));
    assert_eq!(fake.calls(2), [thread_call(ROOT)]);
    let events = events(&reading);
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["message.channel", "message.channel", "message.thread_reply"]
    );
}

#[tokio::test]
async fn a_lone_message_the_search_does_not_show_yet_fails() {
    let fake = Fake::new();
    fake.answer(1, 1, &alone(DANA, "thanks"));
    fake.answer(1, 2, &search(&[], None));

    let reading = fake
        .request(
            "thread",
            json!({"ref": format!("slack:msg:{CHANNEL}:{DANA}")}),
        )
        .await;

    let (code, why) = failure(&reading);
    assert_eq!(code, ErrorCode::Unavailable);
    assert!(why.contains("search does not show it yet"), "{why}");
}

#[tokio::test]
async fn a_dm_thread_searches_im_and_mpim_without_channel_filter() {
    let fake = Fake::new();
    let dm = "D0DANA0001";
    let dm_thread = json!({"messages": format!(
        "Channel: DM ({dm})\n\n\
         === THREAD PARENT MESSAGE ===\n\
         From: dana <dana@example.com> (U0DANA0001)\n\
         Time: 2026-12-15 01:59:10 PST\n\
         Message TS: {DANA}\n\
         > hey, can we deploy?\n\n\
         No thread messsages\n"),
        "pagination_info": "There are no more messages in this thread.\n"});
    let dm_hit = format!(
        "Channel: DM (ID: {dm})\n\
         Participants: Zed Ward (ID: {ME}), Dana Kim (ID: U0DANA0001)\n\
         From: Dana Kim <dana@example.com> (ID: U0DANA0001) \n\
         Time: 2026-12-15 01:59:10 PST\n\
         Message_ts: {DANA}\n\
         Permalink: [link](https://acme.slack.com/archives/{dm}/p{})\n\
         Text: \n> hey, can we deploy?\n",
        DANA.replace('.', "")
    );
    fake.answer(1, 1, &dm_thread);
    fake.answer(1, 2, &search(&[dm_hit], None));

    let reading = fake
        .request("thread", json!({"ref": format!("slack:msg:{dm}:{DANA}")}))
        .await;

    assert_eq!(fake.runs(), 1);
    assert_eq!(
        fake.calls(1),
        [
            (
                "slack_read_thread".to_owned(),
                json!({"channel_id": dm, "message_ts": DANA, "limit": 1000})
            ),
            (
                "slack_search_public_and_private".to_owned(),
                json!({"channel_types": "im,mpim", "after": "1797328749",
                       "before": "1797328751", "sort": "timestamp", "include_context": false,
                       "include_bots": true, "limit": 20, "natural_language_query": ""})
            ),
        ]
    );
    let events = events(&reading);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "message.dm");
    assert_eq!(events[0]["location"]["label"], "Dana Kim");
}

#[tokio::test]
async fn a_thread_slack_cannot_find_is_not_found() {
    let fake = Fake::new();
    fake.fail(1, 1, "channel_not_found");
    fake.answer(1, 2, &search(&[], None));

    let reading = fake
        .request(
            "thread",
            json!({"ref": format!("slack:msg:{CHANNEL}:{ROOT}")}),
        )
        .await;

    assert_eq!(
        failure(&reading),
        (
            ErrorCode::NotFound,
            "Slack refused: channel_not_found".to_owned()
        )
    );
    assert!(matches!(
        reading.into_answered(),
        armageddon_bridge::sdk::Answered::Failed(_)
    ));
}

#[tokio::test]
async fn a_search_follows_its_cursor_and_reads_the_threads_of_replies() {
    let fake = Fake::new();
    let dm = "Channel: DM (ID: D0DANA0001)\n\
              Participants: Zed Ward (ID: U07ZZZ0WARD), Dana Kim (ID: U0DANA0001)\n\
              From: Dana Kim <dana@example.com> (ID: U0DANA0001) \n\
              Time: 2026-12-15 01:58:30 PST\n\
              Message_ts: 1797328710.000200\n\
              Permalink: [link](https://acme.slack.com/archives/D0DANA0001/p1797328710000200)\n\
              Text: \n> deploy is done\n"
        .to_owned();
    fake.answer(
        1,
        1,
        &search(
            &[
                dm,
                hit(CHANNEL, dana(), DANA, Some(ROOT), "thanks, PAY-42 is ready"),
            ],
            Some("UEFHRTI="),
        ),
    );
    fake.answer(
        2,
        1,
        &search(
            &[hit(
                CHANNEL,
                dana(),
                "1797328720.000100",
                None,
                "<@U07ZZZ0WARD|zzz> deploy?",
            )],
            Some("UEFHRTM="),
        ),
    );
    fake.answer(3, 1, &thread());

    let reading = fake
        .request(
            "search",
            json!({"query": "deploy from:<@U0DANA0001>", "limit": 3}),
        )
        .await;

    assert_eq!(fake.runs(), 3);
    assert_eq!(
        fake.calls(1),
        [(
            "slack_search_public_and_private".to_owned(),
            json!({"keywords": ["deploy"], "filters": "from:<@U0DANA0001>",
                   "include_context": false, "include_bots": true,
                   "natural_language_query": "", "limit": 3})
        )]
    );
    assert_eq!(fake.calls(2)[0].1["cursor"], "UEFHRTI=");
    assert_eq!(fake.calls(3), [thread_call(ROOT)]);
    let events = events(&reading);
    let [dm, reply, mention] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(dm["kind"], "message.dm");
    assert_eq!(dm["location"]["label"], "Dana Kim");
    assert_eq!(reply["kind"], "message.thread_reply");
    assert_eq!(reply["context"][0]["text"], "Who takes the release?");
    assert_eq!(mention["kind"], "message.mention");
    assert_eq!(mention["location"]["label"], "#pay-team");
    assert_eq!(mention["request_id"], REQUEST);
}

#[tokio::test]
async fn a_search_of_the_mentions_keeps_only_real_mentions() {
    let fake = Fake::new();
    fake.answer(
        1,
        1,
        &search(
            &[
                hit(
                    CHANNEL,
                    dana(),
                    "1797328720.000100",
                    None,
                    "<@U07ZZZ0WARD> ping",
                ),
                hit(
                    CHANNEL,
                    dana(),
                    "1797328730.000200",
                    None,
                    "U07ZZZ0WARD ping",
                ),
            ],
            None,
        ),
    );

    let reading = fake
        .request("search", json!({"query": "ping", "scope": "mentions"}))
        .await;

    assert_eq!(
        fake.calls(1)[0].1["keywords"],
        json!(["ping", "<@U07ZZZ0WARD>"])
    );
    assert_eq!(fake.calls(1)[0].1["limit"], 20);
    let events = events(&reading);
    let [mention] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(mention["kind"], "message.mention");
}

#[tokio::test]
async fn a_search_slack_refuses_fails() {
    let fake = Fake::new();
    fake.fail(1, 1, "invalid_arguments");

    let reading = fake.request("search", json!({"query": "deploy"})).await;

    assert_eq!(failure(&reading).0, ErrorCode::UpstreamError);
}

#[tokio::test]
async fn params_the_bridge_cannot_read_are_refused() {
    let call = |kind: &str, params: Value| -> RequestCall {
        serde_json::from_value(json!({"request_id": REQUEST, "kind": kind,
                                      "params": params, "deadline": TO}))
        .unwrap()
    };
    let paths = |call: &RequestCall| -> Vec<String> {
        requests::check(call, None)
            .into_iter()
            .map(|p| p.path)
            .collect()
    };
    assert_eq!(
        paths(&call("thread", json!({"ref": "slack:channel:C0PAY00001"}))),
        ["ref"]
    );
    assert_eq!(
        paths(&call(
            "search",
            json!({"query": " ", "limit": 51, "scope": "channel:nope"})
        )),
        ["query", "limit", "scope"]
    );
    assert!(paths(&call("search", json!({"query": "x", "scope": "dms"}))).is_empty());

    let fake = Fake::new();
    let reading = fake
        .request(
            "object",
            json!({"ref": format!("slack:msg:{CHANNEL}:{ROOT}")}),
        )
        .await;
    assert_eq!(failure(&reading).0, ErrorCode::UnknownKind);
    assert_eq!(fake.runs(), 0);
}
