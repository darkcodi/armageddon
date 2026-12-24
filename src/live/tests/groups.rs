//! Groups of workstreams: in the sidebar, beside the name in the header and on the New page.
use super::*;

/// Workstream 5, "Investigate", in no group; 6, "Checkout", and 7, "Refunds", in "Payments"; and
/// 8, "Release", in "Platform".
fn grouped() -> Harness {
    let mut s = state();
    for (id, name, group) in [
        (6, "Checkout", "Payments"),
        (7, "Refunds", "Payments"),
        (8, "Release", "Platform"),
    ] {
        s.streams.push(Workspace {
            id,
            name: name.into(),
            group: group.into(),
            ..Default::default()
        });
    }
    s.next = 9;
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    h
}
/// Where a text is, in the sidebar or on the page, if it is shown.
fn find(h: &mut Harness, text: &str, side: bool) -> Option<Pos2> {
    let labels = h.frame(vec![]);
    let mut found = labels.iter().filter(|(t, _)| t == text);
    found
        .find(|(_, pos)| (pos.x < SIDE) == side)
        .map(|(_, pos)| *pos)
}
fn at(h: &mut Harness, text: &str, side: bool) -> Pos2 {
    find(h, text, side).unwrap_or_else(|| panic!("missing {text}"))
}
fn press(h: &mut Harness, text: &str, side: bool) {
    let pos = at(h, text, side);
    h.click(pos);
}
fn moved(h: &Harness) -> Vec<(Id, &str)> {
    let moves = h.commands.iter().filter_map(|c| match c {
        Command::Group(id, group) => Some((*id, group.as_str())),
        _ => None,
    });
    moves.collect()
}

#[test]
fn the_sidebar_shows_each_group_with_its_workstreams() {
    let mut h = grouped();
    let order = [
        "Investigate",
        "Payments",
        "Checkout",
        "Refunds",
        "Platform",
        "Release",
    ];
    let heights: Vec<f32> = order.iter().map(|name| at(&mut h, name, true).y).collect();
    assert!(heights.is_sorted(), "{order:?} at {heights:?}");

    // A click on a group hides its workstreams, and another one shows them again.
    press(&mut h, "Platform", true);
    assert!(find(&mut h, "Release", true).is_none());
    assert!(find(&mut h, "Checkout", true).is_some());
    h.live.go(Chat(8));
    // The one that is open stays in sight.
    assert!(find(&mut h, "Release", true).is_some());
    h.live.go(Chat(5));
    press(&mut h, "Platform", true);
    assert!(find(&mut h, "Release", true).is_some());
    assert!(h.commands.is_empty());

    // An archived workstream leaves its group, and a group with none in it is gone.
    h.state.streams[3].archived = true;
    assert!(find(&mut h, "Platform", true).is_none());
}

#[test]
fn a_workstream_moves_to_a_group_from_its_header() {
    let mut h = grouped();
    h.live.go(Chat(6));
    // Its group, beside its name.
    let chip = at(&mut h, "Payments", false);
    assert!(chip.y < 68., "{chip}");
    h.click(chip);
    assert!(find(&mut h, "No group", false).is_some());
    press(&mut h, "Platform", false);
    assert_eq!(moved(&h), [(6, "Platform")]);
    assert!(find(&mut h, "No group", false).is_none());

    // A new group, named in the field below the others.
    press(&mut h, "Payments", false);
    press(&mut h, "New group", false);
    h.frame(vec![Event::Text(" Infra ".into())]);
    h.frame(vec![key(Key::Enter)]);
    h.frame(vec![]);
    assert_eq!(moved(&h)[1..], [(6, "Infra")]);
    assert!(h.live.new_group.is_empty());

    // Out of any group. The group that it is in already sends nothing.
    press(&mut h, "Payments", false);
    let labels = h.frame(vec![]);
    let listed = labels.iter().filter(|(t, p)| t == "Payments" && p.x > SIDE);
    let payments = listed.max_by(|a, b| a.1.y.total_cmp(&b.1.y)).unwrap().1;
    assert!(payments.y > chip.y + 20., "{payments}");
    h.click(payments);
    assert_eq!(moved(&h).len(), 2);
    press(&mut h, "Payments", false);
    press(&mut h, "No group", false);
    assert_eq!(moved(&h)[2..], [(6, "")]);
}

#[test]
fn a_new_workstream_can_start_in_a_group() {
    let mut h = grouped();
    h.live.go(New);
    h.live.name = "Chargebacks".into();
    // The groups that there are, to choose from.
    press(&mut h, "Payments", false);
    assert_eq!(h.live.group, "Payments");
    h.label("Create workstream");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Create { name, group, .. }) if name == "Chargebacks" && group == "Payments"
    ));
}

#[test]
fn a_suggested_group_shows_on_its_card() {
    let mut h = grouped();
    h.state.proposals.push(Proposal {
        id: 20,
        stream: 0,
        revision: 1,
        change: Change::Group(5),
        target: "Investigate".into(),
        body: "Platform".into(),
        note: "It is about the release.".into(),
        ..Default::default()
    });
    h.state.proposals.push(Proposal {
        id: 21,
        revision: 1,
        change: Change::Create,
        target: "Chargeback spike".into(),
        body: "Chargebacks".into(),
        payload: serde_json::json!({"group": "Payments"}),
        ..Default::default()
    });
    h.live.go(Queue);
    h.label("Investigate   ·   Platform");
    assert_eq!(h.live.screen, Review(20));
    let labels = h.frame(vec![]);
    for text in [
        "Move to group",
        "Investigate",
        "Platform",
        "It is about the release.",
    ] {
        assert!(labels.iter().any(|(t, _)| t == text), "{text}: {labels:?}");
    }
    h.label("Edit");
    h.label("Group");
    h.label("Cancel");
    h.label("Approve");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 20,
            revision: 1,
            approve: true
        })
    ));

    // A new workstream says which group it goes into.
    h.live.go(Review(21));
    let labels = h.frame(vec![]);
    let group = labels.iter().find(|(t, p)| t == "Payments" && p.x > SIDE);
    assert!(group.is_some(), "{labels:?}");
}
