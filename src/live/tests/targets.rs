//! What a card says about where an action goes.
use super::*;
use domain::{Item, Reply};

#[test]
fn a_card_says_whom_it_answers_and_which_item_it_is_for() {
    let mut s = state();
    s.connections.push(Connection {
        id: 40,
        name: "Team GitLab".into(),
        source: Source::GitLab,
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: 41,
        stream: 5,
        change: Change::Action("change.comment".into()),
        // Only the evidence is an event here, not the target.
        events: vec![2],
        item: Some(Item {
            connection: 40,
            id: "gitlab:mr:pay/api!118".into(),
            ..Default::default()
        }),
        reply: Some(Reply {
            id: "gitlab:note:pay/api!118:902".into(),
            title: "Reply to Dana on Fix login".into(),
        }),
        target: "Team GitLab\n!118 Fix login\ngitlab:mr:pay/api!118".into(),
        body: "Shared on purpose".into(),
        note: "Not linked to this workstream.".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    let shown = |h: &mut Harness| -> Vec<String> {
        h.frame(vec![]);
        h.frame(vec![]).into_iter().map(|(s, _)| s).collect()
    };
    h.live.go(Queue);
    let list = shown(&mut h);
    assert!(
        list.iter().any(|s| s == "Reply to Dana on Fix login"),
        "{list:?}"
    );
    h.live.go(Review(41));
    let card = shown(&mut h);
    for text in [
        "Reply to Dana on Fix login",
        "pay/api!118",
        "Shared on purpose",
        "Not linked to this workstream.",
        "Supporting evidence",
    ] {
        assert!(card.iter().any(|s| s == text), "{text} in {card:?}");
    }
    assert!(!card.iter().any(|s| s == "Comment on a merge request"));

    // Without an answer or an item, the card is what it was.
    let q = h.state.proposals.last_mut().unwrap();
    (q.item, q.reply) = (None, None);
    q.events = vec![2, 3];
    let card = shown(&mut h);
    for text in [
        "Comment on a merge request",
        "Target and supporting evidence",
    ] {
        assert!(card.iter().any(|s| s == text), "{text} in {card:?}");
    }
}

#[test]
fn comment_card_opens_only_the_target_mr_and_keeps_metadata_out_of_the_body() {
    let mut s = state();
    let mr = "gitlab:mr:pay/api!118";
    let url = "https://gitlab.example.com/team/pay/api/-/merge_requests/118";
    let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
    s.proposals.push(Proposal {
        id: 41,
        stream: 5,
        change: Change::Action("change.comment".into()),
        item: Some(Item {
            connection: 40,
            id: mr.into(),
            title: "!118 Fix login".into(),
            url: format!("{url}/diffs?diff_id=42"),
        }),
        target: format!("Team GitLab · @alex\n!118 Fix login\n{url}\n{mr}\n{sha}"),
        body: r#"{"text":"Please check","position":{"path":"login.rs","line":42,"side":"new"}}"#
            .into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Review(41));
    let labels = h.frame(vec![]);
    for text in [
        "pay/api!118 · Fix login",
        "login.rs",
        "Line 42",
        "Please check",
    ] {
        assert!(
            labels.iter().any(|(t, _)| t == text),
            "{text} in {labels:?}"
        );
    }
    for hidden in ["Team GitLab", url, mr, sha] {
        assert!(!labels.iter().any(|(t, _)| t.contains(hidden)));
    }
    assert!(h.opened_urls.is_empty());
    h.label("pay/api!118 · Fix login");
    assert_eq!(h.opened_urls, [url]);
    assert!(h.commands.is_empty());

    for unsafe_url in [
        "javascript:alert(1)",
        "http://gitlab.example.com/pay/api/-/merge_requests/118",
        "https://user:secret@gitlab.example.com/pay/api/-/merge_requests/118",
        "https://gitlab.example.com/pay/api/-/merge_requests/119",
    ] {
        h.state.proposals[0].item.as_mut().unwrap().url = unsafe_url.into();
        h.label("pay/api!118 · Fix login");
        assert_eq!(h.opened_urls, [url]);
    }
}

#[test]
fn reply_link_goes_to_the_merge_request_not_the_note() {
    let mut s = state();
    let url = "https://gitlab.example.com/pay/api/-/merge_requests/118";
    let note = "gitlab:note:pay/api!118:902";
    s.events.push(domain::Event {
        id: 12, connection: 40,
        data: Delivery {
            key: note.into(),
            url: format!("{url}#note_902"),
            target: serde_json::json!({"v1":{"subject":"gitlab:mr:pay/api!118","subject_title":"!118 Fix login"}}),
            ..Default::default()
        }.into(),
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: 41,
        stream: 5,
        events: vec![12],
        change: Change::Action("change.comment".into()),
        reply: Some(Reply {
            id: note.into(),
            title: "Reply to Dana on Fix login".into(),
        }),
        body: "Thanks".into(),
        target: format!("Team GitLab\n{url}#note_902\n{note}"),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Review(41));
    h.label("pay/api!118");
    assert_eq!(h.opened_urls, [url]);
    assert!(h.commands.is_empty());
}
