//! The name of a workstream in the header, which a click turns into a field.
use super::*;

/// Workstream 5, "Investigate", and 6, "Checkout".
fn two() -> Harness {
    let mut s = state();
    s.streams.push(Workspace {
        id: 6,
        name: "Checkout".into(),
        ..Default::default()
    });
    Harness::new(s)
}
/// The title in the header, not the row in the sidebar.
fn title(h: &mut Harness, name: &str) -> Pos2 {
    let labels = h.frame(vec![]);
    let mut found = labels.iter().filter(|(text, _)| text == name);
    let found = found.find(|(_, pos)| pos.y < 68. && pos.x > SIDE);
    found
        .unwrap_or_else(|| panic!("missing {name} in {labels:?}"))
        .1
}
fn write(h: &mut Harness, name: &str, text: &str) {
    let at = title(h, name);
    h.click(at);
    h.frame(vec![Event::Text(text.into())]);
}
fn sent(h: &Harness) -> Vec<(Id, &str)> {
    let names = h.commands.iter().map(|c| match c {
        Command::Rename(id, name) => (*id, name.as_str()),
        _ => panic!("another command"),
    });
    names.collect()
}

#[test]
fn a_workstream_is_renamed_in_the_header() {
    let mut h = two();
    write(&mut h, "Investigate", " 🚀");
    h.frame(vec![key(Key::Escape)]);
    assert!(h.commands.is_empty());
    title(&mut h, "Investigate");

    write(&mut h, "Investigate", " 🚀 ");
    h.frame(vec![key(Key::Enter)]);
    h.frame(vec![]);
    assert_eq!(sent(&h), [(5, "Investigate 🚀")]);
    h.commands.clear();
    // An old notice says nothing about this name.
    h.state.notice = "GitLab is offline.".into();
    h.frame(vec![]);
    h.state.streams[0].name = "Investigate 🚀".into();
    title(&mut h, "Investigate 🚀");
    assert!(h.live.naming.is_none());

    // It works on the other pages of the workstream, too. A click elsewhere saves it.
    h.state.notice.clear();
    h.live.go(Workspace(5));
    write(&mut h, "Investigate 🚀", "!");
    h.click(pos2(700., 700.));
    assert_eq!(sent(&h), [(5, "Investigate 🚀!")]);
}

#[test]
fn a_name_that_was_refused_stays_in_its_field() {
    let mut h = two();
    write(&mut h, "Investigate", " more");
    h.frame(vec![key(Key::Enter)]);
    h.state.notice = "Keep a title within 200 bytes.".into();
    for _ in 0..10 {
        h.frame(vec![]);
    }
    assert_eq!(sent(&h).len(), 1);
    let field = title(&mut h, "Investigate more");
    h.click(field);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(sent(&h).len(), 2);
}

#[test]
fn another_page_saves_the_name_that_is_open() {
    let mut h = two();
    write(&mut h, "Investigate", "!");
    // The row in the sidebar.
    h.label("Checkout");
    assert_eq!(sent(&h), [(5, "Investigate!")]);
    assert_eq!(h.live.screen, Chat(6));
    title(&mut h, "Checkout");
    assert!(h.live.naming.is_none());
}

#[test]
fn an_unchanged_or_empty_name_is_not_sent() {
    let mut h = two();
    write(&mut h, "Investigate", "");
    h.frame(vec![key(Key::Enter)]);
    title(&mut h, "Investigate");
    write(&mut h, "Investigate", "");
    h.live.naming.as_mut().unwrap().text = "  ".into();
    h.frame(vec![key(Key::Enter)]);
    title(&mut h, "Investigate");
    assert!(h.commands.is_empty());

    // The Sorting Hat and an archived workstream keep their names.
    h.live.go(Chat(0));
    let hat = title(&mut h, "The Sorting Hat");
    h.click(hat);
    assert!(h.live.naming.is_none());
    h.state.streams[0].archived = true;
    h.live.go(Chat(5));
    let archived = title(&mut h, "Investigate");
    h.click(archived);
    assert!(h.live.naming.is_none());
}

#[test]
fn a_suggested_name_shows_beside_the_present_one() {
    let mut h = two();
    h.state.proposals.push(Proposal {
        id: 7,
        stream: 0,
        revision: 1,
        change: Change::Rename(6),
        original: "Checkout".into(),
        body: "Payment retries".into(),
        note: "All of its events are about retries.".into(),
        ..Default::default()
    });
    h.live.go(Queue);
    h.label("Checkout   ·   Payment retries");
    assert_eq!(h.live.screen, Review(7));
    let labels = h.frame(vec![]);
    for text in [
        "Rename workstream",
        "Original",
        "Proposed",
        "Payment retries",
        "All of its events are about retries.",
    ] {
        assert!(labels.iter().any(|(t, _)| t == text), "{text}: {labels:?}");
    }
    h.label("Edit");
    h.label("Name");
    let at = labels
        .iter()
        .find(|(t, _)| t == "Payment retries")
        .unwrap()
        .1;
    assert!(at.y > 68.);
    h.label("Save draft");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Edit { id: 7, revision: 1, body }) if body == "Payment retries"
    ));
    h.label("Cancel");
    h.label("Approve");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 7,
            revision: 1,
            approve: true
        })
    ));
}

/// Its text stays, so there is nothing to compare.
#[test]
fn another_name_for_a_guideline_shows_its_text_once() {
    let mut h = two();
    h.state.proposals.push(Proposal {
        id: 7,
        stream: 0,
        revision: 1,
        change: Change::Guideline(3),
        target: "Pipelines → CI noise".into(),
        original: "Fold them".into(),
        body: "Fold them".into(),
        ..Default::default()
    });
    h.live.go(Review(7));
    let count = |h: &mut Harness, text: &str| {
        let labels = h.frame(vec![]);
        labels.iter().filter(|(t, _)| t == text).count()
    };
    assert_eq!(count(&mut h, "Pipelines → CI noise"), 1);
    assert_eq!(
        (count(&mut h, "Fold them"), count(&mut h, "Original")),
        (1, 0)
    );
    h.state.proposals[0].body = "Ignore them".into();
    for text in ["Original", "Fold them", "Proposed", "Ignore them"] {
        assert_eq!(count(&mut h, text), 1, "{text}");
    }
}

/// Nothing else says who would go by it, and approving it saves just that.
#[test]
fn a_guideline_card_shows_who_it_is_for_and_lets_the_person_change_that() {
    let mut h = two();
    h.state.guidelines.push(crate::domain::Guideline {
        scope: GuidelineScope::all(),
        id: 3,
        name: "Tone".into(),
        text: "Be brief".into(),
        revision: 1,
    });
    let scope = GuidelineScope::lead_and_subagents();
    h.state.proposals.push(Proposal {
        id: 7,
        stream: 6,
        revision: 1,
        change: Change::Guideline(3),
        base: 1,
        target: "Tone".into(),
        original: "Be brief".into(),
        body: "Be brief".into(),
        payload: serde_json::json!({"scope": scope, "name": "Tone"}),
        ..Default::default()
    });
    h.live.go(Review(7));
    let shows = |h: &mut Harness, text: &str| h.frame(vec![]).iter().any(|(t, _)| t == text);
    assert!(shows(&mut h, "Applies to All  →  Lead · Subagents"));
    h.label("Edit");
    assert!(shows(&mut h, "Applies to"));
    // One for nobody can't be saved.
    h.label("Lead");
    h.label("Subagents");
    assert!(shows(&mut h, "Select at least one role."));
    h.label("Save draft");
    assert!(h.commands.is_empty());
    h.label("Subagents");
    h.label("Save draft");
    let scope = GuidelineScope::subagents_only();
    assert!(matches!(
        h.commands.pop(),
        Some(Command::EditGuideline { id: 7, revision: 1, body, scope: sent })
            if body == "Be brief" && sent == scope
    ));
    // Only what was sent closes the editor.
    h.state.proposals[0].revision = 2;
    assert!(shows(&mut h, "Save draft"));
    h.state.proposals[0].payload = serde_json::json!({"scope": scope, "name": "Tone"});
    assert!(shows(&mut h, "Applies to All  →  Subagents"));
    // Without a change there is nothing to compare.
    h.state.guidelines[0].scope = scope;
    assert!(shows(&mut h, "Applies to Subagents"));
}
