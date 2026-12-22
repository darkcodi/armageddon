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
            ..Default::default()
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
        "Team GitLab\n!118 Fix login\ngitlab:mr:pay/api!118",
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
