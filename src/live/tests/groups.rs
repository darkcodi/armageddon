//! Groups of workstreams: in the sidebar, where workstreams are dragged between them and they into
//! another order, beside the name in the header and on the New page.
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

/// The number in the heading of a group in the sidebar, and where it is.
fn number(h: &mut Harness, group: &str) -> (String, Pos2) {
    let name = at(h, group, true);
    let labels = h.frame(vec![]);
    let mut row = labels
        .into_iter()
        .filter(|(t, p)| t != group && p.x < SIDE && (p.y - name.y).abs() < 4.);
    let number = row.next().unwrap_or_else(|| panic!("no number: {group}"));
    assert!(number.1.x > name.x, "{number:?} at {name}");
    assert_eq!(row.next(), None);
    number
}

#[test]
fn each_group_shows_how_many_workstreams_it_has() {
    let mut h = grouped();
    assert_eq!(number(&mut h, "Payments").0, "2");
    assert_eq!(number(&mut h, "Platform").0, "1");

    // Hidden workstreams count too, also while the open one still shows.
    press(&mut h, "Payments", true);
    assert_eq!(number(&mut h, "Payments").0, "2");
    h.live.go(Chat(6));
    assert_eq!(number(&mut h, "Payments").0, "2");

    // Archived ones don't.
    h.state.streams[2].archived = true;
    assert_eq!(number(&mut h, "Payments").0, "1");
}

#[test]
fn a_long_group_name_leaves_room_for_its_number() {
    let mut h = grouped();
    let long = "Payments, refunds and everything else about money";
    for stream in &mut h.state.streams {
        stream.group = long.into();
    }
    for id in 100..200 {
        h.state.streams.push(Workspace {
            id,
            group: long.into(),
            ..Default::default()
        });
    }
    let count = h.state.streams.len().to_string();
    for side in [SIDE_MIN, SIDE] {
        h.live.side = side;
        let (text, at) = number(&mut h, long);
        assert_eq!(text, count);
        // Clear of the dot for one that waits.
        assert!(at.x + 12. < side - 29., "{at} in {side}");
    }
}

#[test]
fn the_number_of_a_group_among_the_icons_is_in_its_tip() {
    let mut h = grouped();
    let payments = at(&mut h, "Payments", true).y;
    let platform = at(&mut h, "Platform", true).y;
    h.live.small = true;
    for (y, tip) in [
        (payments, "Payments · Hide 2 workstreams"),
        (platform, "Platform · Hide 1 workstream"),
    ] {
        h.frame(vec![Event::PointerMoved(pos2(34., y))]);
        let shown = (0..90).any(|_| h.frame(vec![]).iter().any(|(t, _)| t == tip));
        assert!(shown, "{tip}");
    }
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

/// Drags a workstream in the sidebar onto another text in it.
fn drop_on(h: &mut Harness, name: &str, target: &str) {
    let from = at(h, name, true);
    let to = at(h, target, true);
    h.drag(from, to);
}

#[test]
fn a_workstream_dropped_on_a_group_in_the_sidebar_moves_there() {
    let mut h = grouped();
    // On the name of the group or on any workstream in it.
    drop_on(&mut h, "Investigate", "Payments");
    drop_on(&mut h, "Investigate", "Refunds");
    drop_on(&mut h, "Checkout", "Release");
    // A group whose workstreams are hidden takes it too.
    press(&mut h, "Platform", true);
    drop_on(&mut h, "Refunds", "Platform");
    let moves = [
        (5, "Payments"),
        (5, "Payments"),
        (6, "Platform"),
        (7, "Platform"),
    ];
    assert_eq!(moved(&h), moves);
    // Nothing else happened, and the page is still the same.
    assert_eq!(h.commands.len(), moves.len());
    assert_eq!(h.live.screen, Chat(5));
}

#[test]
fn a_workstream_dropped_above_the_groups_leaves_its_group() {
    let mut h = grouped();
    drop_on(&mut h, "Checkout", "Investigate");
    assert_eq!(moved(&h), [(6, "")]);
    // The heading of the list, for when each workstream is in a group.
    h.state.streams[0].group = "Platform".into();
    drop_on(&mut h, "Refunds", "Workstreams");
    assert_eq!(moved(&h)[1..], [(7, "")]);
}

#[test]
fn a_workstream_dropped_anywhere_else_stays_in_its_group() {
    let mut h = grouped();
    for target in ["Payments", "Refunds", "Proposals", "Events"] {
        drop_on(&mut h, "Checkout", target);
    }
    drop_on(&mut h, "Investigate", "Workstreams");
    let from = at(&mut h, "Checkout", true);
    let group = at(&mut h, "Platform", true);
    h.drag(from, pos2(SIDE + 200., group.y));
    h.drag(from, pos2(from.x, group.y + 200.));
    assert!(h.commands.is_empty(), "{:?}", moved(&h));

    // Escape puts it back, also over another group.
    h.hold(from, group);
    h.frame(vec![key(Key::Escape)]);
    h.release(group);
    assert!(h.commands.is_empty(), "{:?}", moved(&h));
    assert_eq!(h.live.screen, Chat(5));
}

#[test]
fn a_click_that_slips_onto_the_next_row_opens_the_workstream() {
    let mut h = grouped();
    h.live.go(Queue);
    let row = at(&mut h, "Investigate", true);
    let from = pos2(100., row.y + 18.5);
    let to = pos2(100., row.y + 24.);
    h.drag(from, to);
    assert!(h.commands.is_empty(), "{:?}", moved(&h));
    assert_eq!(h.live.screen, Chat(5));
    // From there, a longer way is a drag onto the group below.
    h.drag(from, to + vec2(20., 0.));
    assert_eq!(moved(&h), [(5, "Payments")]);
}

#[test]
fn a_dragged_workstream_is_shown_at_the_pointer() {
    let mut h = grouped();
    let from = at(&mut h, "Investigate", true);
    let to = at(&mut h, "Release", true);
    h.hold(from, to);
    let near = |labels: &[(String, Pos2)]| {
        let mut names = labels.iter().filter(|(t, _)| t == "Investigate");
        names.any(|(_, pos)| pos.distance(to) < 120.)
    };
    assert!(near(&h.frame(vec![])));
    h.release(to);
    assert!(!near(&h.frame(vec![])));
}

#[test]
fn a_workstream_moves_to_a_group_among_the_icons() {
    let mut h = grouped();
    let from = at(&mut h, "Investigate", true).y;
    let to = at(&mut h, "Release", true).y;
    h.live.small = true;
    h.frame(vec![]);
    h.drag(pos2(34., from), pos2(34., to));
    assert_eq!(moved(&h), [(5, "Platform")]);
}

#[test]
fn a_drag_to_the_edge_of_a_long_list_reaches_the_groups_below() {
    let mut h = grouped();
    for id in 100..130 {
        h.state.streams.push(Workspace {
            id,
            name: format!("Work {id}"),
            ..Default::default()
        });
    }
    let bottom = h.size.y - 70.;
    let from = at(&mut h, "Investigate", true);
    assert!(at(&mut h, "Platform", true).y > h.size.y);
    h.hold(from, pos2(from.x, bottom));
    for _ in 0..300 {
        h.frame(vec![]);
    }
    let group = at(&mut h, "Platform", true);
    assert!(group.y < bottom, "{group}");
    h.release(group);
    assert_eq!(moved(&h), [(5, "Platform")]);

    // And back up, to leave the group.
    let from = at(&mut h, "Release", true);
    h.hold(from, pos2(from.x, 256.));
    for _ in 0..300 {
        h.frame(vec![]);
    }
    let first = at(&mut h, "Investigate", true);
    assert!(first.y > 252., "{first}");
    h.release(first);
    assert_eq!(moved(&h)[1..], [(8, "")]);
}

/// The groups of `grouped`, and below them 9, "Outage", in "Support".
fn three_groups() -> Harness {
    let mut h = grouped();
    h.state.streams.push(Workspace {
        id: 9,
        name: "Outage".into(),
        group: "Support".into(),
        ..Default::default()
    });
    h.state.next = 10;
    h
}
/// The groups that were moved, each with the one that it went before.
fn ordered(h: &Harness) -> Vec<(&str, Option<&str>)> {
    let moves = h.commands.iter().filter_map(|c| match c {
        Command::MoveGroup(group, before) => Some((group.as_str(), before.as_deref())),
        _ => None,
    });
    moves.collect()
}

#[test]
fn a_group_dragged_in_the_sidebar_goes_where_it_is_dropped() {
    let mut h = three_groups();
    // The next group changes places with it, wherever on it the drop is.
    drop_on(&mut h, "Platform", "Payments");
    drop_on(&mut h, "Platform", "Refunds");
    drop_on(&mut h, "Platform", "Support");
    drop_on(&mut h, "Payments", "Platform");
    let moves = [
        ("Platform", Some("Payments")),
        ("Platform", Some("Payments")),
        ("Platform", None),
        ("Payments", Some("Support")),
    ];
    assert_eq!(ordered(&h), moves);
    // On one farther away, the nearer end counts.
    h.commands.clear();
    drop_on(&mut h, "Payments", "Support");
    drop_on(&mut h, "Payments", "Outage");
    drop_on(&mut h, "Support", "Refunds");
    drop_on(&mut h, "Support", "Payments");
    // Above the groups is before the first one, and below them is last.
    drop_on(&mut h, "Support", "Investigate");
    drop_on(&mut h, "Support", "Workstreams");
    let from = at(&mut h, "Payments", true);
    let last = at(&mut h, "Outage", true);
    h.drag(from, last + vec2(0., 90.));
    let moves = [
        ("Payments", Some("Support")),
        ("Payments", None),
        ("Support", Some("Platform")),
        ("Support", Some("Payments")),
        ("Support", Some("Payments")),
        ("Support", Some("Payments")),
        ("Payments", None),
    ];
    assert_eq!(ordered(&h), moves);
    // Nothing else happened: no group is hidden, and the page is still the same.
    assert_eq!(h.commands.len(), moves.len());
    assert!(h.live.folded.is_empty());
    assert_eq!(h.live.screen, Chat(5));
}

#[test]
fn a_group_dropped_anywhere_else_stays_in_its_place() {
    let mut h = three_groups();
    for target in ["Release", "Proposals", "Events"] {
        drop_on(&mut h, "Platform", target);
    }
    drop_on(&mut h, "Payments", "Investigate");
    let from = at(&mut h, "Platform", true);
    let first = at(&mut h, "Payments", true);
    let last = at(&mut h, "Outage", true);
    h.drag(from, pos2(SIDE + 200., first.y));
    h.drag(from, pos2(from.x, h.size.y - 20.));
    let own = at(&mut h, "Support", true);
    h.drag(own, last + vec2(0., 90.));
    h.hold(from, first);
    h.frame(vec![key(Key::Escape)]);
    h.release(first);
    assert!(h.commands.is_empty(), "{:?}", ordered(&h));
    assert!(h.live.folded.is_empty());

    // A click that slips onto the row above still hides the workstreams.
    h.drag(from - vec2(0., 11.), from - vec2(0., 16.));
    assert!(h.commands.is_empty(), "{:?}", ordered(&h));
    assert!(h.live.folded.contains("Platform"));
}

#[test]
fn the_groups_show_in_the_persons_order() {
    let mut h = three_groups();
    h.state.group_order = ["Support", "Payments", "Platform"].map(String::from).into();
    let order = |h: &mut Harness, side: bool| {
        let mut groups = ["Payments", "Platform", "Support"].map(|name| (at(h, name, side), name));
        groups.sort_by(|a, b| (a.0.y, a.0.x).partial_cmp(&(b.0.y, b.0.x)).unwrap());
        groups.map(|(_, name)| name)
    };
    let expected = ["Support", "Payments", "Platform"];
    assert_eq!(order(&mut h, true), expected);
    // The choice for a new workstream has the same order.
    h.live.go(New);
    assert_eq!(order(&mut h, false), expected);
}

#[test]
fn a_dragged_group_is_shown_at_the_pointer() {
    let mut h = grouped();
    let from = at(&mut h, "Platform", true);
    let to = at(&mut h, "Investigate", true);
    let near = |labels: &[(String, Pos2)]| {
        let mut names = labels.iter().filter(|(t, _)| t == "Platform");
        names.any(|(_, pos)| pos.distance(to) < 90.)
    };
    assert!(!near(&h.frame(vec![])));
    h.hold(from, to);
    assert!(near(&h.frame(vec![])));
    h.release(to);
    assert!(!near(&h.frame(vec![])));
}

#[test]
fn a_group_moves_among_the_icons() {
    let mut h = grouped();
    let from = at(&mut h, "Platform", true).y;
    let to = at(&mut h, "Checkout", true).y;
    h.live.small = true;
    h.frame(vec![]);
    h.drag(pos2(34., from), pos2(34., to));
    assert_eq!(ordered(&h), [("Platform", Some("Payments"))]);
}

#[test]
fn a_long_group_can_be_dragged_past_the_ones_out_of_view() {
    let mut h = three_groups();
    for id in 100..130 {
        h.state.streams.push(Workspace {
            id,
            name: format!("Work {id}"),
            group: "Payments".into(),
            ..Default::default()
        });
    }
    let bottom = h.size.y - 70.;
    let from = at(&mut h, "Payments", true);
    assert!(at(&mut h, "Platform", true).y > h.size.y);
    h.hold(from, pos2(from.x, bottom));
    for _ in 0..300 {
        h.frame(vec![]);
    }
    let last = at(&mut h, "Outage", true);
    assert!(last.y < h.size.y, "{last}");
    h.release(last);
    assert_eq!(ordered(&h), [("Payments", None)]);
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
