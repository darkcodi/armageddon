//! What the event tools tell an agent.
use super::*;

const DAY: Time = 1_797_328_000;

/// Two remarks and a merge that belong to the workstream, and a remark that doesn't.
fn workspace() -> (State, Task) {
    let mut s = State::default();
    let task = Task {
        stream: 1,
        ..Default::default()
    };
    let note = |n: u64, text: &str| {
        json!({"id":format!("gitlab:note:pay/api!118:{n}"),"kind":"change.commented",
            "subject":"gitlab:mr:pay/api!118","subject_title":"!118 Retry budget","text":text,
            "actor":{"id":"19","name":"dana","display_name":"Dana Kim"},"refs":["jira:issue:PAY-42"],
            "fields":{"path":"src/client.rs","line":118,"resolved":false},
            "context":[{"id":"gitlab:note:pay/api!118:1","text":"Which limit is right?",
                "actor":{"id":"12","name":"sam"}}]})
    };
    let merged = json!({"id":"gitlab:state:pay/api!121:merged","kind":"change.merged","title":"Merged",
        "subject":"gitlab:mr:pay/api!121","subject_title":"!121 Remove the old flag",
        "actor":{"id":"42","name":"zzz","display_name":"Zed Ward","is_me":true}});
    let events = [
        note(2, "Ten, I think"),
        note(3, &"nit: call it `budget`\n".repeat(400)),
        merged,
        note(4, "Private"),
    ];
    for (id, v1) in (1..).zip(events) {
        let title = v1["title"].as_str().or(v1["subject_title"].as_str());
        s.events.push(Event {
            id,
            connection: 7,
            source: Source::GitLab,
            data: Delivery {
                key: v1["id"].as_str().unwrap().into(),
                title: title.unwrap().into(),
                body: v1["text"].as_str().unwrap_or_default().into(),
                at: DAY + id as Time,
                target: json!({"object":v1["subject"],"v1":v1}),
                ..Default::default()
            },
            links: if id == 4 { vec![] } else { vec![1] },
            ..Default::default()
        });
    }
    (s, task)
}
fn found(s: &State, t: &Task, args: Value) -> Vec<u64> {
    let rows = search(s, t, &serde_json::from_value(args).unwrap());
    let rows = rows["events"].as_array().unwrap().iter();
    rows.map(|r| r["id"].as_u64().unwrap()).collect()
}

#[test]
fn a_search_finds_people_items_references_and_kinds() {
    let (s, t) = workspace();
    for (query, ids) in [
        ("BUDGET", vec![2, 1]),
        ("dana kim", vec![2, 1]),
        ("old flag", vec![3]),
        ("Zed", vec![3]),
        ("pay/api!121", vec![3]),
        ("PAY-42", vec![2, 1]),
        ("src/client.rs", vec![2, 1]),
        ("private", vec![]),
    ] {
        assert_eq!(found(&s, &t, json!({"query":query})), ids, "{query}");
    }
    let kind = json!({"query":"!","kind":"change.merged"});
    assert_eq!(found(&s, &t, kind), [3]);
    let window = json!({"query":"!","from":"2026-12-15T09:46:42Z","to":"2026-12-15T09:46:43Z"});
    assert_eq!(found(&s, &t, window), [2]);
}

#[test]
fn a_match_is_short_and_a_whole_event_says_where_and_what_came_before() {
    let (s, t) = workspace();
    let args = json!({"query":"nit"});
    let rows = search(&s, &t, &serde_json::from_value(args).unwrap());
    let short = &rows["events"][0];
    assert!(short["body"].as_str().unwrap().len() <= 1024);
    assert_eq!(short["shortened"], json!(["body"]));
    assert_eq!(short["actor"]["display_name"], "Dana Kim");
    assert_eq!(short["subject_title"], "!118 Retry budget");

    let args = json!({"events":[short["reference"]]});
    let rows = get(&s, &t, &serde_json::from_value(args).unwrap()).unwrap();
    let whole = &rows["events"][0];
    assert_eq!(whole["id"], 2);
    assert_eq!(whole["body"], s.events[1].data.body);
    assert_eq!(whole["ref"], "gitlab:note:pay/api!118:3");
    assert_eq!(whole["fields"]["path"], "src/client.rs");
    assert_eq!(whole["fields"]["line"], 118);
    assert_eq!(whole["context"][0]["text"], "Which limit is right?");
    assert_eq!(whole["context"][0]["actor"]["name"], "sam");
    assert!(whole.get("shortened").is_none());

    // An event of another workstream stays out of reach.
    let other = json!({"events":[reference(&s.events[3])]});
    assert!(get(&s, &t, &serde_json::from_value(other).unwrap()).is_err());
}

#[test]
fn many_long_events_fit_into_one_answer() {
    let (mut s, t) = workspace();
    for id in 5..25 {
        let mut e = s.events[1].clone();
        e.id = id;
        e.data.body = "nit: call it `budget`\n".repeat(2500);
        s.events.push(e);
    }
    let all: Vec<_> = s.events[4..].iter().map(reference).collect();
    let args = json!({"events":all});
    let rows = get(&s, &t, &serde_json::from_value(args).unwrap()).unwrap();
    assert!(rows.to_string().len() < 52 * 1024);
    let rows = rows["events"].as_array().unwrap();
    assert_eq!(rows.len(), 20);
    for row in rows {
        assert!(row["body"].as_str().unwrap().len() > 1000);
        assert_eq!(row["shortened"], json!(["body"]));
        assert_eq!(row["fields"]["line"], 118);
    }
    let args = serde_json::from_value(json!({"query":"nit","limit":50})).unwrap();
    let rows = search(&s, &t, &args);
    assert_eq!(rows["events"].as_array().unwrap().len(), 21);
    assert!(rows.to_string().len() < 52 * 1024);
}

#[test]
fn a_proposal_to_unlink_names_the_item() {
    let (s, _) = workspace();
    assert_eq!(
        label(&s.events[2]),
        "#3 Merged  ·  !121 Remove the old flag"
    );
}

#[test]
fn sorting_hat_can_search_and_read_any_stored_event_including_by_id() {
    let (s, _) = workspace();
    let hat = Task {
        stream: 0,
        role: "Hat".into(),
        ..Default::default()
    };
    assert_eq!(found(&s, &hat, json!({"query": "private"})), [4]);
    assert_eq!(found(&s, &hat, json!({"query": "#2"})), [2]);
    assert_eq!(found(&s, &hat, json!({"query": "#4"})), [4]);

    let unlinked = json!({"events": [reference(&s.events[3])]});
    let rows = get(&s, &hat, &serde_json::from_value(unlinked).unwrap()).unwrap();
    let whole = &rows["events"][0];
    assert_eq!(whole["id"], 4);
    assert_eq!(whole["body"], "Private");
}
