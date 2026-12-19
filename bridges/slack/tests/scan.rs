//! Scans, against a fake `claude` that makes every call it is told to make.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::ErrorCode;
use common::*;
use serde_json::{Value, json};
use slack_bridge::scan::ScanResult;

fn events(result: &ScanResult) -> Vec<Value> {
    values(&result.found.events)
}

fn search_input(base: Value) -> Value {
    let mut input = base;
    let map = input.as_object_mut().unwrap();
    for (key, value) in [
        ("after", json!(AFTER)),
        ("before", json!(BEFORE)),
        ("sort", json!("timestamp")),
        ("include_context", json!(false)),
        ("include_bots", json!(true)),
        ("limit", json!(20)),
        ("natural_language_query", json!("")),
    ] {
        map.insert(key.into(), value);
    }
    input
}

#[tokio::test]
async fn a_channel_scan_reads_the_history_then_the_threads_with_new_replies() {
    let fake = Fake::new();
    fake.answer(
        1,
        1,
        &history(
            "=== Message from dana <dana@example.com> (U0DANA0001) at 2026-12-15 01:58:20 PST === \n\
             Message TS: 1797328700.000100\n\
             > Deploy of PAY-42 is done\n\
             >\n\
             > Reactions: eyes (2)\n\n\
             === Message from sam <sam@example.com> (U0SAM00001) at 2026-12-14 23:33:20 PST === \n\
             Message TS: 1797320000.000200\n\
             > Who takes the release?\n\
             > Thread: 2 replies (latest: 2026-12-15 01:59:10 PST)\n",
        ),
    );
    fake.answer(
        1,
        2,
        &search(
            &[
                hit(
                    CHANNEL,
                    "Sam Lee <sam@example.com> (ID: U0SAM00001)",
                    "1797328750.000300",
                    Some("1797320000.000200"),
                    "I can",
                ),
                hit(
                    "C0OTHER001",
                    "Sam Lee <sam@example.com> (ID: U0SAM00001)",
                    "1797328760.000400",
                    Some("1797320000.000500"),
                    "not here",
                ),
            ],
            None,
        ),
    );
    fake.answer(
        2,
        1,
        &json!({"messages": format!(
            "Channel: #pay-team ({CHANNEL})\n\n\
             === THREAD PARENT MESSAGE ===\n\
             From: sam <sam@example.com> (U0SAM00001)\n\
             Time: 2026-12-14 23:33:20 PST\n\
             Message TS: 1797320000.000200\n\
             > Who takes the release?\n\n\
             === THREAD REPLIES (2 of 2 replies) ===\n\n\
             --- Reply 1 of 2 ---\n\
             From: zzz <zed@example.com> ({ME})\n\
             Time: 2026-12-14 23:40:00 PST\n\
             Message TS: 1797320400.000600\n\
             > not me, I am out\n\n\
             --- Reply 2 of 2 ---\n\
             From: sam <sam@example.com> (U0SAM00001)\n\
             Time: 2026-12-15 01:59:10 PST\n\
             Message TS: 1797328750.000300\n\
             > I can\n"),
            "pagination_info": "There are no more messages in this thread.\n"}),
    );

    let result = fake.scan(&format!("channel:{CHANNEL}")).await;

    assert_eq!(fake.runs(), 2);
    assert_eq!(
        fake.calls(1),
        [
            (
                "slack_read_channel".to_owned(),
                json!({"channel_id": CHANNEL, "oldest": AFTER, "latest": BEFORE, "limit": 100})
            ),
            (
                "slack_search_public_and_private".to_owned(),
                search_input(json!({"filters": format!("in:<#{CHANNEL}> is:thread")}))
            ),
        ]
    );
    assert_eq!(
        fake.calls(2),
        [(
            "slack_read_thread".to_owned(),
            json!({"channel_id": CHANNEL, "message_ts": "1797320000.000200", "limit": 1000})
        )]
    );
    assert!(result.missed.is_empty(), "{:?}", result.missed);
    assert_eq!(result.workspace.as_deref(), Some("https://acme.slack.com"));
    let events = events(&result);
    let [reply, top] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(reply["id"], "slack:msg:C0PAY00001:1797328750.000300");
    assert_eq!(reply["kind"], "message.thread_reply");
    assert_eq!(reply["subject"], "slack:msg:C0PAY00001:1797320000.000200");
    assert_eq!(reply["subject_title"], "#pay-team: Who takes the release?");
    assert_eq!(reply["scope"], "channel:C0PAY00001");
    assert_eq!(
        reply["url"],
        "https://acme.slack.com/archives/C0PAY00001/p1797328750000300?thread_ts=1797320000.000200&cid=C0PAY00001"
    );
    assert_eq!(reply["context"][0]["text"], "Who takes the release?");
    assert_eq!(reply["context"][1]["text"], "not me, I am out");
    assert_eq!(reply["context"][1]["actor"]["is_me"], true);
    assert_eq!(top["id"], "slack:msg:C0PAY00001:1797328700.000100");
    assert_eq!(top["kind"], "message.channel");
    assert_eq!(top["subject"], top["id"]);
    assert_eq!(top["text"], "Deploy of PAY-42 is done");
    assert_eq!(top["refs"], json!(["jira:issue:PAY-42"]));
    assert_eq!(top["fields"]["reactions"], json!(["eyes:2"]));
    assert_eq!(
        top["url"],
        "https://acme.slack.com/archives/C0PAY00001/p1797328700000100"
    );
    assert!(!format!("{events:?}").contains("example.com"));
    assert!(matches!(result.into_scanned(), Scanned::Complete(e) if e.len() == 2));
}

#[tokio::test]
async fn a_dm_scan_follows_the_search_cursor() {
    let fake = Fake::new();
    let bot = "Channel: DM (ID: D0BOTDX001)\n\
               Participants: Zed Ward (ID: U07ZZZ0WARD), DX (ID: U0BOTDX001)\n\
               From: DX (ID: U0BOTDX001)  [BOT]\n\
               Time: 2026-12-15 01:59:00 PST\n\
               Message_ts: 1797328740.000100\n\
               Permalink: [link](https://acme.slack.com/archives/D0BOTDX001/p1797328740000100)\n\
               Text: \n\n"
        .to_owned();
    let dana = "Channel: DM (ID: D0DANA0001)\n\
                Participants: Zed Ward (ID: U07ZZZ0WARD), Dana Kim (ID: U0DANA0001)\n\
                From: Dana Kim <dana@example.com> (ID: U0DANA0001) \n\
                Time: 2026-12-15 01:58:30 PST\n\
                Message_ts: 1797328710.000200\n\
                Permalink: [link](https://acme.slack.com/archives/D0DANA0001/p1797328710000200)\n\
                Text: \n> got a minute?\n"
        .to_owned();
    fake.answer(1, 1, &search(&[bot], Some("UEFHRTI=")));
    fake.answer(2, 1, &search(&[dana], None));

    let result = fake.scan("dms").await;

    assert_eq!(fake.runs(), 2);
    assert_eq!(
        fake.calls(1)[0].1,
        search_input(json!({"channel_types": "im,mpim"}))
    );
    assert_eq!(fake.calls(2)[0].1["cursor"], "UEFHRTI=");
    assert!(result.missed.is_empty(), "{:?}", result.missed);
    let events = events(&result);
    let [bot, dana] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(bot["kind"], "message.dm");
    assert_eq!(bot["actor"]["is_bot"], true);
    assert_eq!(bot.get("text"), None);
    assert_eq!(bot["location"]["label"], "DX");
    assert_eq!(dana["kind"], "message.dm");
    assert_eq!(dana["subject_title"], "Dana Kim: got a minute?");
    assert_eq!(dana["actor"]["name"], "Dana Kim");
}

#[tokio::test]
async fn a_mention_scan_keeps_only_real_mentions() {
    let fake = Fake::new();
    fake.answer(
        1,
        1,
        &search(
            &[
                hit(
                    CHANNEL,
                    "Dana Kim (ID: U0DANA0001)",
                    "1797328720.000100",
                    Some("1797320000.000200"),
                    "<@U07ZZZ0WARD|zzz> please look",
                ),
                hit(
                    CHANNEL,
                    "Dana Kim (ID: U0DANA0001)",
                    "1797328730.000200",
                    None,
                    "U07ZZZ0WARD is the id",
                ),
            ],
            None,
        ),
    );

    let result = fake.scan("mentions").await;

    assert_eq!(
        fake.calls(1)[0].1,
        search_input(json!({"keywords": ["<@U07ZZZ0WARD>"],
                            "channel_types": "public_channel,private_channel"}))
    );
    let events = events(&result);
    let [mention] = events.as_slice() else {
        panic!("{events:#?}");
    };
    assert_eq!(mention["kind"], "message.mention");
    assert_eq!(mention["mentions_me"], true);
    assert_eq!(mention["text"], "@zzz please look");
    assert_eq!(mention["subject"], "slack:msg:C0PAY00001:1797320000.000200");
    assert_eq!(mention["subject_title"], "#pay-team");
}

#[tokio::test]
async fn a_call_with_no_answer_makes_the_scan_partial() {
    let fake = Fake::new();
    fake.answer(1, 1, &history(""));

    let result = fake.scan(&format!("channel:{CHANNEL}")).await;

    assert_eq!(fake.runs(), 1);
    assert_eq!(
        result.missed,
        ["the search for thread replies: the call failed: the fake has no answer"]
    );
    let Scanned::Partial(events, error) = result.into_scanned() else {
        panic!("not partial");
    };
    assert!(events.is_empty());
    assert_eq!(error.code, ErrorCode::UpstreamError);
}

#[tokio::test]
async fn a_failed_call_makes_the_scan_partial() {
    let fake = Fake::new();
    fake.fail(1, 1, "channel_not_found");
    fake.answer(1, 2, &search(&[], None));

    let result = fake.scan(&format!("channel:{CHANNEL}")).await;

    assert_eq!(result.missed, ["the channel history: channel_not_found"]);
    assert!(matches!(result.into_scanned(), Scanned::Partial(..)));
}

#[tokio::test]
async fn an_unknown_scope_reads_nothing() {
    let fake = Fake::new();
    let result = fake.scan("channel:nope").await;
    assert_eq!(fake.runs(), 0);
    assert!(matches!(result.into_scanned(), Scanned::Partial(..)));
}
