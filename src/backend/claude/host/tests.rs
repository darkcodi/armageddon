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
            }
            .into(),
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

fn hat_state() -> State {
    let mut s = State {
        next: 100,
        ..Default::default()
    };
    s.streams.push(Workspace {
        id: 1,
        name: "Payments".into(),
        ..Default::default()
    });
    s.streams.push(Workspace {
        id: 2,
        name: "Checkout".into(),
        ..Default::default()
    });
    for id in 1..=6 {
        s.events.push(Event {
            id,
            connection: 7,
            source: Source::Slack,
            revision: 1,
            data: Delivery {
                key: format!("slack:msg:{id}"),
                title: format!("Event {id}"),
                body: format!("Body {id}"),
                at: DAY + id as Time,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
    }
    s
}

#[test]
fn hat_context_exposes_pending_proposal_events_while_sort_omits_them() {
    let mut s = hat_state();
    let pid = s.propose(Proposal {
        change: Change::Create,
        body: "Billing outage".into(),
        events: vec![1, 2, 3],
        target: "Event 1".into(),
        ..Default::default()
    });
    let key = s.proposal(pid).unwrap().pending_stream_key().unwrap();

    let mut hat_input = AgentInput {
        role: "Hat".into(),
        ..Default::default()
    };
    s.routing_context(&mut hat_input);
    assert_eq!(hat_input.pending_streams.len(), 1);
    assert_eq!(hat_input.pending_streams[0].key, key);
    assert_eq!(hat_input.pending_streams[0].events, vec![1, 2, 3]);
    assert_eq!(hat_input.pending_streams[0].total_events, 0);

    let mut sort_input = AgentInput {
        role: "Sort".into(),
        ..Default::default()
    };
    s.routing_context(&mut sort_input);
    assert_eq!(sort_input.pending_streams.len(), 1);
    assert!(sort_input.pending_streams[0].events.is_empty());
}

#[test]
fn hat_can_rename_remove_add_move_and_withdraw_workstream_proposals() {
    let mut s = hat_state();
    let p1 = s.propose(Proposal {
        change: Change::Create,
        body: "Wrong name".into(),
        events: vec![1, 2],
        target: "Event 1".into(),
        ..Default::default()
    });
    let p2 = s.propose(Proposal {
        change: Change::Create,
        body: "Other stream".into(),
        events: vec![3],
        target: "Event 3".into(),
        ..Default::default()
    });
    let k1 = s.proposal(p1).unwrap().pending_stream_key().unwrap();

    // Rename p1.
    let (id, new_key, withdrawn) = s
        .update_workstream_proposal(
            &k1,
            Some("Better name"),
            None,
            &[],
            &[],
            "User requested rename",
        )
        .unwrap();
    assert_eq!(id, p1);
    assert!(!withdrawn);
    let k1_v2 = new_key.unwrap();
    assert_ne!(k1_v2, k1);
    assert_eq!(s.proposal(p1).unwrap().body, "Better name");
    assert_eq!(s.proposal(p1).unwrap().revision, 2);
    assert_eq!(s.proposal(p1).unwrap().status, Status::Pending);

    // Stale key is rejected, and approving old revision is rejected.
    assert!(
        s.update_workstream_proposal(&k1, Some("Stale"), None, &[], &[], "Stale")
            .is_err()
    );
    assert!(s.decide(p1, 1, true).is_err());

    // Move event 3 from p2 into p1 and remove event 2 from p1.
    // Moving event 3 out of p2 leaves p2 empty, so p2 is marked stale.
    let (_, k1_v3, withdrawn) = s
        .update_workstream_proposal(&k1_v2, None, None, &[3], &[2], "Fix grouping")
        .unwrap();
    assert!(!withdrawn);
    let k1_v3 = k1_v3.unwrap();
    assert_eq!(s.proposal(p1).unwrap().events, vec![1, 3]);
    assert_eq!(s.proposal(p2).unwrap().status, Status::Superseded);

    // Linked event cannot be added to a workstream creation proposal.
    s.events[3].links.push(1);
    assert!(
        s.update_workstream_proposal(&k1_v3, None, None, &[4], &[], "Already linked")
            .is_err()
    );

    // Removing all remaining events withdraws the proposal.
    let (_, none_key, withdrawn) = s
        .update_workstream_proposal(&k1_v3, None, None, &[], &[1, 3], "Empty now")
        .unwrap();
    assert!(withdrawn);
    assert!(none_key.is_none());
    assert_eq!(s.proposal(p1).unwrap().status, Status::Withdrawn);

    // Explicit withdraw works on a pending proposal and rejects stale keys.
    let p3 = s.propose(Proposal {
        change: Change::Create,
        body: "Noise".into(),
        events: vec![5],
        target: "Event 5".into(),
        ..Default::default()
    });
    let k3 = s.proposal(p3).unwrap().pending_stream_key().unwrap();
    assert_eq!(
        s.withdraw_workstream_proposal(&k3, "Not an incident")
            .unwrap(),
        p3
    );
    assert_eq!(s.proposal(p3).unwrap().status, Status::Withdrawn);
    assert!(s.withdraw_workstream_proposal(&k3, "Again").is_err());
}

#[test]
fn hat_can_split_and_merge_workstream_proposals() {
    let mut s = hat_state();
    let big = s.propose(Proposal {
        change: Change::Create,
        body: "Big mixed incident".into(),
        events: vec![1, 2, 3, 4],
        target: "Event 1".into(),
        ..Default::default()
    });

    // Split events 3 and 4 into a new workstream proposal.
    let (split_id, split_key) = s
        .hat_propose_routing(&[3, 4], &[], &[], "Sub-incident B", "", "", "Split out B")
        .unwrap();
    assert!(split_key.is_some());
    assert_eq!(s.proposal(big).unwrap().events, vec![1, 2]);
    assert_eq!(s.proposal(split_id).unwrap().events, vec![3, 4]);
    assert_eq!(s.proposal(big).unwrap().status, Status::Pending);
    assert_eq!(s.proposal(split_id).unwrap().status, Status::Pending);

    // Now merge them back together with a new unified title.
    let big_key = s.proposal(big).unwrap().pending_stream_key().unwrap();
    let split_key = s.proposal(split_id).unwrap().pending_stream_key().unwrap();
    assert!(
        s.merge_workstream_proposals(&big_key, std::slice::from_ref(&big_key), None, "Self merge")
            .is_err()
    );

    let (merged_id, merged_key) = s
        .merge_workstream_proposals(
            &big_key,
            &[split_key],
            Some("Unified incident"),
            "Same root cause",
        )
        .unwrap();
    assert_eq!(merged_id, big);
    assert_ne!(merged_key, big_key);
    assert_eq!(s.proposal(big).unwrap().body, "Unified incident");
    assert_eq!(s.proposal(big).unwrap().events, vec![1, 2, 3, 4]);
    assert_eq!(s.proposal(split_id).unwrap().status, Status::Withdrawn);

    // Approving the merged proposal creates the workstream with the updated title and all 4 events.
    let rev = s.proposal(big).unwrap().revision;
    s.decide(big, rev, true).unwrap();
    let created = s
        .streams
        .iter()
        .find(|w| w.name == "Unified incident")
        .expect("created workstream");
    for id in 1..=4 {
        assert_eq!(s.event(id).unwrap().links, vec![created.id]);
    }
}

#[test]
fn hat_can_propose_atomic_move_and_unlink_on_existing_workstreams() {
    let mut s = hat_state();
    // Event 1 is currently linked to workstream 1 ("Payments").
    s.events[0].links.push(1);
    // Event 2 is currently linked to workstream 1 ("Payments").
    s.events[1].links.push(1);

    // Atomic move of event 1 from workstream 1 to workstream 2 ("Checkout").
    let (move_id, move_key) = s
        .hat_propose_routing(&[1], &[2], &[1], "", "", "", "Belongs to Checkout")
        .unwrap();
    assert!(move_key.is_none());
    // Still pending until approved — active workstreams are untouched!
    assert_eq!(s.event(1).unwrap().links, vec![1]);
    assert_eq!(s.proposal(move_id).unwrap().status, Status::Pending);
    assert!(
        s.proposal(move_id)
            .unwrap()
            .body
            .starts_with("Move from Payments to Checkout")
    );

    let rev = s.proposal(move_id).unwrap().revision;
    s.decide(move_id, rev, true).unwrap();
    assert_eq!(s.event(1).unwrap().links, vec![2]);
    assert!(s.event(1).unwrap().removed_links.contains(&1));

    // Hat proposes unlinking event 2 from workstream 1 (card posted in stream 0).
    let unlink_id = s.propose(Proposal {
        stream: 0,
        change: Change::Unlink,
        body: "Unlink from Payments\nWrongly linked".into(),
        events: vec![2],
        payload: json!({"stream": 1, "revisions": [s.event(2).unwrap().revision]}),
        ..Default::default()
    });
    assert_eq!(s.event(2).unwrap().links, vec![1]);
    let rev = s.proposal(unlink_id).unwrap().revision;
    s.decide(unlink_id, rev, true).unwrap();
    assert!(s.event(2).unwrap().links.is_empty());
    assert!(s.event(2).unwrap().removed_links.contains(&1));
}
