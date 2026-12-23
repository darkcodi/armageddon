//! Pinned collapsible approval tray above the chat composer.
use super::*;

fn proposal(id: Id, stream: Id, change: Change, body: &str) -> Proposal {
    Proposal {
        id,
        stream,
        revision: 1,
        change,
        target: "acme/web !12".into(),
        body: body.into(),
        ..Default::default()
    }
}

#[test]
fn single_waiting_approval_is_pinned_above_composer_and_collapsible() {
    let mut s = state();
    s.messages.push(Message {
        id: 7,
        stream: 5,
        author: "Lead".into(),
        text: "I drafted a reply for you.".into(),
        ..Default::default()
    });
    s.messages.push(Message {
        id: 8,
        stream: 5,
        proposal: Some(6),
        ..Default::default()
    });
    s.proposals.push(proposal(
        6,
        5,
        Change::Action("change.comment".into()),
        "Let's back off on retries.",
    ));
    let mut h = Harness::new(s);
    let labels = h.frame(vec![]);

    let lead_y = labels
        .iter()
        .find(|(t, _)| t == "I drafted a reply for you.")
        .unwrap()
        .1
        .y;
    let tray_y = labels
        .iter()
        .find(|(t, _)| t == "1 approval waiting")
        .unwrap()
        .1
        .y;
    let approve_y = labels.iter().find(|(t, _)| t == "Approve").unwrap().1.y;
    let composer_y = labels
        .iter()
        .find(|(t, _)| t == "Message Lead…")
        .unwrap()
        .1
        .y;
    assert!(lead_y < tray_y && tray_y < approve_y && approve_y < composer_y);
    assert!(
        labels.iter().filter(|(t, _)| t == "Approve").count() == 1,
        "waiting card must not be duplicated inline"
    );

    // Collapsing the card hides the body and Approve button so nothing is approved unseen.
    h.label("Comment on a merge request");
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(t, _)| t == "Approve"));
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t == "Let's back off on retries.")
    );
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "Comment on a merge request")
    );

    // Expanding the card restores the body and controls.
    h.label("Comment on a merge request");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(t, _)| t == "Approve"));
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "Let's back off on retries.")
    );

    // Collapsing the whole tray shrinks it to a compact bar.
    h.label("Hide");
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(t, _)| t == "Approve"));
    assert!(labels.iter().any(|(t, _)| t == "Show"));
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "1 approval waiting  ·  Comment on a merge request")
    );

    // Re-opening the tray brings back the expanded card.
    h.label("Show");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(t, _)| t == "Approve"));

    // Once resolved, the tray disappears and the approved/sent card collapses
    // in chronological history until explicitly expanded.
    h.state.proposals[0].status = Status::Sent;
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(t, _)| t == "1 approval waiting"));
    assert!(labels.iter().any(|(t, _)| t == "Sent"));
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t == "Let's back off on retries.")
    );
    h.label("Comment on a merge request");
    let labels = h.frame(vec![]);
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "Let's back off on retries.")
    );
    h.label("Comment on a merge request");
    let labels = h.frame(vec![]);
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t == "Let's back off on retries.")
    );
}

#[test]
fn multiple_waiting_approvals_in_sorting_hat_start_collapsed_and_expand_individually() {
    let mut s = state();
    s.proposals
        .push(proposal(10, 0, Change::Create, "Checkout outage"));
    s.proposals.push(proposal(
        11,
        0,
        Change::Guideline(0),
        "Route billing alerts to Payments",
    ));
    s.messages.push(Message {
        id: 12,
        stream: 0,
        proposal: Some(10),
        ..Default::default()
    });
    s.messages.push(Message {
        id: 13,
        stream: 0,
        proposal: Some(11),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(0));
    h.frame(vec![]);
    let labels = h.frame(vec![]);

    assert!(labels.iter().any(|(t, _)| t == "2 approvals waiting"));
    assert!(labels.iter().any(|(t, _)| t == "Create workstream"));
    assert!(labels.iter().any(|(t, _)| t == "Add guideline"));
    assert!(
        !labels.iter().any(|(t, _)| t == "Approve"),
        "multiple waiting proposals should start collapsed without Approve"
    );

    // Expand just the second proposal and approve it.
    h.label("Add guideline");
    let labels = h.frame(vec![]);
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "Route billing alerts to Payments")
    );
    assert!(!labels.iter().any(|(t, _)| t == "Checkout outage"));
    h.label("Approve");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 11,
            revision: 1,
            approve: true
        })
    ));

    // When only one waiting proposal remains, it expands automatically.
    h.state.proposals[1].status = Status::Approved;
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(t, _)| t == "1 approval waiting"));
    assert!(labels.iter().any(|(t, _)| t == "Checkout outage"));
    assert!(labels.iter().any(|(t, _)| t == "Approve"));
}

#[test]
fn completed_and_always_allow_request_cards_collapse_by_default_in_chat() {
    let mut s = state();
    let mut read = proposal(
        20,
        5,
        Change::Read("object".into()),
        r#"{"id":"gitlab:mr:acme/web!12"}"#,
    );
    read.status = Status::Sent;
    let mut tool = proposal(21, 5, Change::Tool("Read".into()), "src/retry.rs");
    tool.status = Status::Sent;
    s.proposals.push(read);
    s.proposals.push(tool);
    s.messages.push(Message {
        id: 22,
        stream: 5,
        proposal: Some(20),
        ..Default::default()
    });
    s.messages.push(Message {
        id: 23,
        stream: 5,
        proposal: Some(21),
        ..Default::default()
    });

    let mut h = Harness::new(s);
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(t, _)| t == "Read details"));
    assert!(labels.iter().any(|(t, _)| t == "Read complete"));
    assert!(
        labels
            .iter()
            .any(|(t, _)| t == "Share files for inspection")
    );
    assert!(labels.iter().any(|(t, _)| t == "Completed"));
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t.contains("gitlab:mr:acme/web!12")),
        "completed read request body should be collapsed by default"
    );
    assert!(
        !labels.iter().any(|(t, _)| t == "src/retry.rs"),
        "completed tool request body should be collapsed by default"
    );

    // Expanding one leaves the other collapsed.
    h.label("Read details");
    let labels = h.frame(vec![]);
    assert!(
        labels
            .iter()
            .any(|(t, _)| t.contains("gitlab:mr:acme/web!12"))
    );
    assert!(!labels.iter().any(|(t, _)| t == "src/retry.rs"));

    // Clicking the header collapses it back.
    h.label("Read details");
    let labels = h.frame(vec![]);
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t.contains("gitlab:mr:acme/web!12"))
    );
}
