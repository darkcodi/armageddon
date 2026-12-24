//! How an agent is told about events, and that no event takes the room of the others.
use super::*;
use crate::domain::{Answer, Delivery, Source};

/// An event as the coordinator stores it.
fn event(id: Id, v1: Value) -> Event {
    let text = |key: &str| v1[key].as_str().unwrap_or_default().to_owned();
    Event {
        id,
        connection: 7,
        data: Delivery {
            key: text("id"),
            title: text(if v1["title"].is_null() {
                "subject_title"
            } else {
                "title"
            }),
            body: text("text"),
            url: text("url"),
            target: json!({"object":v1["subject"],"v1":v1}),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}
fn comment(id: Id, before: impl IntoIterator<Item = Id>) -> Event {
    let entry = |id: Id| {
        json!({"id":format!("echo:note:7:{id}"),"text":format!("Remark {id}."),
            "actor":{"id":"19","name":"dana"},"occurred_at":"2026-12-15T09:52:00Z"})
    };
    let mut v1 = entry(id);
    v1["kind"] = json!("change.commented");
    v1["subject"] = json!("echo:mr:7");
    v1["subject_title"] = json!("!7 Retry budget");
    v1["fields"] = json!({"path":"src/client.rs","line":118,"resolved":false});
    v1["context"] = json!(before.into_iter().map(entry).collect::<Vec<_>>());
    event(id, v1)
}
/// Every part as long as the protocol allows.
fn longest(id: Id) -> Event {
    let text = |bytes: usize| "\u{1}\"é\n".repeat(bytes / 5);
    let mut e = comment(id, id * 1000..id * 1000 + 20);
    e.data.title = text(4000);
    e.data.body = text(64 * 1024);
    e.data.url = format!("https://example.com/{}", "a".repeat(4000));
    let v1 = &mut e.data.target["v1"];
    for key in ["title", "subject_title"] {
        v1[key] = json!(text(4000));
    }
    v1["actor"] = json!({"id":"a".repeat(512),"name":text(4000),"display_name":text(8000)});
    v1["location"] = json!({"label":text(4000),"ref":format!("echo:project:{}", "a".repeat(490))});
    let refs = (0..50).map(|n| format!("echo:mr:{n}{}", "a".repeat(490)));
    v1["refs"] = json!(refs.collect::<Vec<_>>());
    for n in 0..47 {
        let value = if n % 2 == 0 {
            json!(text(4096))
        } else {
            json!([text(4096), text(4096)])
        };
        v1["fields"][format!("field_{n}")] = value;
    }
    for item in v1["context"].as_array_mut().unwrap() {
        item["text"] = json!(text(8 * 1024));
        item["actor"]["name"] = json!(text(4000));
    }
    e
}
fn told(input: &AgentInput) -> (Value, usize) {
    let bytes = context(input, None, None).unwrap();
    (serde_json::from_slice(&bytes).unwrap(), bytes.len())
}

#[test]
fn events_at_every_limit_leave_the_others_whole() {
    for role in ["Lead", "Subagent", "Sort"] {
        let mut input = fixture(role);
        input.events = (1..=24).map(longest).collect();
        input.events.insert(12, comment(100, [98, 99]));
        let (data, bytes) = told(&input);
        assert!(bytes < 260 * 1024, "{role}: {bytes}");
        let rows = data["events"].as_array().unwrap();
        assert_eq!(rows.len(), 25);
        for (row, e) in rows.iter().zip(&input.events) {
            assert_eq!(row["id"], e.id);
            assert_eq!(row["subject"], "echo:mr:7");
            if e.id != 100 {
                assert!(row["body"].as_str().unwrap().len() > 200, "{role}: {row:#}");
                assert!(row["actor"]["name"].is_string());
                let cut = row["shortened"].as_array().unwrap();
                assert!(cut.contains(&json!("body")), "{cut:?}");
                // Where it was said survives everything else.
                if role != "Sort" {
                    assert_eq!(row["fields"]["path"], "src/client.rs");
                    assert_eq!(row["fields"]["line"], 118);
                    assert!(cut.contains(&json!("fields")) && cut.contains(&json!("context")));
                }
            }
        }
        let row = &rows[12];
        assert_eq!(row["body"], "Remark 100.");
        assert_eq!(row["actor"], json!({"id":"19","name":"dana"}));
        assert!(row.get("shortened").is_none());
        if role != "Sort" {
            assert_eq!(row["context"][0]["text"], "Remark 98.");
            assert_eq!(row["context"][1]["text"], "Remark 99.");
        }
    }
}

#[test]
fn what_was_said_before_is_told_once() {
    let mut input = fixture("Lead");
    input.events = vec![comment(3, [1, 2]), comment(4, 1..4), comment(5, 1..5)];
    let (data, _) = told(&input);
    let rows = data["events"].as_array().unwrap();
    for (n, row) in rows.iter().enumerate() {
        assert_eq!(row["body"], format!("Remark {}.", n + 3));
        // Each one names the remark that began the discussion.
        assert_eq!(row["context"][0]["ref"], "echo:note:7:1");
    }
    let text = data.to_string();
    for id in 1..=5 {
        let text = text.matches(&format!("Remark {id}.")).count();
        assert_eq!(text, 1, "remark {id} in {data:#}");
    }
}

#[test]
fn a_long_discussion_keeps_its_beginning_and_the_newest_remarks() {
    let mut input = fixture("Lead");
    let mut e = comment(50, 1..=20);
    for item in e.data.target["v1"]["context"].as_array_mut().unwrap() {
        let text = format!("{}{}", item["text"].as_str().unwrap(), "x".repeat(3000));
        item["text"] = json!(text);
    }
    input.events = vec![e];
    let (data, _) = told(&input);
    let row = &data["events"][0];
    let refs: Vec<_> = row["context"].as_array().unwrap().iter().collect();
    assert!(refs.len() > 3 && refs.len() < 20, "{}", refs.len());
    assert_eq!(refs[0]["ref"], "echo:note:7:1");
    for (n, item) in refs.iter().rev().take(refs.len() - 1).enumerate() {
        assert_eq!(item["ref"], format!("echo:note:7:{}", 20 - n));
        assert!(item["text"].as_str().unwrap().len() > 3000);
    }
    assert_eq!(row["shortened"], json!(["context"]));
}

#[test]
fn parts_that_a_bridge_does_not_send_are_not_mentioned() {
    let mut input = fixture("Lead");
    let plain = json!({"id":"echo:msg:1","kind":"message.channel","subject":"echo:msg:1",
        "text":"hello","occurred_at":"2026-12-15T09:52:00Z"});
    let mut odd = plain.clone();
    for (key, value) in [
        ("subject_title", json!(7)),
        ("actor", json!("dana")),
        ("context", json!({"text":"x"})),
        ("refs", json!([1, null, ""])),
        ("fields", json!([1])),
        ("location", json!(["x"])),
        ("url", json!("http://private")),
    ] {
        odd[key] = value;
    }
    input.events = vec![event(1, plain), event(2, odd)];
    let (data, _) = told(&input);
    for row in data["events"].as_array().unwrap() {
        let mut keys: Vec<_> = row.as_object().unwrap().keys().cloned().collect();
        keys.retain(|key| !["links", "capabilities", "urgent", "bridge_v1"].contains(&&**key));
        // Another package can make them keep the order in which they were added.
        keys.sort();
        assert_eq!(
            keys,
            [
                "at",
                "body",
                "id",
                "kind",
                "occurred_at",
                "ref",
                "source",
                "subject"
            ]
        );
    }
}

#[test]
fn log_lines_give_way_before_the_comments_that_come_with_them() {
    let mut input = fixture("Lead");
    let mut lines: Vec<_> = (1..=20).map(longest).collect();
    for e in &mut lines {
        e.source = Source::Splunk;
        e.data.target["v1"]["kind"] = json!("query.result");
    }
    input.log_groups = crate::splunk::plan(lines[..1].iter(), false).groups;
    assert!(!input.log_groups.is_empty());
    let mut remark = comment(100, 200..220);
    remark.data.body = "Look at the pool. ".repeat(225);
    // A triggered alert comes from the same service, but is no log line.
    let mut alert = remark.clone();
    alert.id = 101;
    alert.source = Source::Splunk;
    alert.data.target["v1"]["kind"] = json!("alert.fired");
    alert.data.target["v1"]["context"] = json!([]);
    input.events = lines;
    input.events.extend([remark, alert]);
    let (data, bytes) = told(&input);
    assert!(bytes < 256 * 1024, "{bytes}");
    let rows = data["events"].as_array().unwrap();
    assert_eq!(rows.len(), 22);
    assert_eq!(rows[20]["context"].as_array().unwrap().len(), 20);
    for n in [20, 21] {
        assert_eq!(rows[n]["body"], input.events[n].data.body);
        assert!(rows[n].get("shortened").is_none());
    }
}

#[test]
fn an_answer_and_every_event_fit_into_one_turn() {
    let mut input = fixture("Lead");
    let files: Vec<_> = (0..24)
        .map(|n| json!({"path":format!("src/{n}.rs"),"diff":"+ a line\n".repeat(900)}))
        .collect();
    let answer = json!({"result":{"files":files}});
    let of = |text: String| {
        let request = json!({"kind":"change.diff","item":"gitlab:mr:pay/api!118"});
        vec![Answer { request, text }]
    };
    input.answers = of(answer.to_string());
    input.stream = 2;
    input.history = vec![Message {
        id: 9,
        stream: 2,
        author: "Bridge".into(),
        text: answer.to_string(),
        ..Default::default()
    }];
    input.events = (1..=25).map(longest).collect();
    let (data, bytes) = told(&input);
    let told_answer = &data["bridge_results"][0];
    assert_eq!(told_answer["answer"], answer);
    assert_eq!(told_answer["request"], input.answers[0].request);
    assert_eq!(data["history"], json!([]));
    assert_eq!(data["events"].as_array().unwrap().len(), 25);
    assert!(data.get("older_linked_events").is_none());
    input.older = 3;
    assert_eq!(told(&input).0["older_linked_events"], 3);
    // The program without a session takes at most 512 KiB.
    assert!(bytes < 400 * 1024, "{bytes}");
    // What isn't JSON, like an error, stays a text.
    input.answers = of("Read failed · Bridge offline".into());
    assert_eq!(
        told(&input).0["bridge_results"][0]["answer"],
        "Read failed · Bridge offline"
    );
}
