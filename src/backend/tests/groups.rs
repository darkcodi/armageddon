//! Groups of workstreams, chosen by the person or suggested by an agent.
use super::*;

/// Workstreams 1, "Checkout", and 2, "Support". Nothing runs.
fn quiet() -> State {
    let mut s = seeded();
    s.tasks.clear();
    s
}
fn group(s: &State, id: Id) -> &str {
    &s.stream(id).unwrap().group
}
fn suggest(s: &mut State, chat: Id, id: Id, group: &str) -> Id {
    s.propose_group(chat, Some(id), group, "It belongs with the others")
        .unwrap()
}
fn status(s: &State, p: Id) -> Status {
    s.proposal(p).unwrap().status.clone()
}

#[test]
fn the_person_groups_and_moves_workstreams() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    s.command(Command::Group(first, "  💳 Payments  ".into()))
        .unwrap();
    s.command(Command::Group(second, "Customers".into()))
        .unwrap();
    assert_eq!(group(&s, first), "💳 Payments");
    assert_eq!(s.groups(), ["💳 Payments", "Customers"]);
    // The Lead reads it in its next turn. It isn't woken for that.
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    // Another group, then none. A group that nothing is in is gone.
    s.command(Command::Group(first, "Customers".into()))
        .unwrap();
    assert_eq!(s.groups(), ["Customers"]);
    s.command(Command::Group(second, "  ".into())).unwrap();
    assert_eq!(group(&s, second), "");

    for refused in ["Two\nlines", &"x".repeat(101), &"💳".repeat(26)] {
        let command = Command::Group(first, refused.into());
        assert!(s.command(command).is_err(), "{refused:?}");
    }
    assert!(s.command(Command::Group(0, "Hat".into())).is_err());
    assert!(s.command(Command::Group(999, "Nothing".into())).is_err());
    s.command(Command::Archive(first)).unwrap();
    assert!(s.command(Command::Group(first, "Late".into())).is_err());
    assert_eq!(group(&s, first), "Customers");
    // An archived workstream keeps its group, but the list doesn't show it.
    assert!(s.groups().is_empty());
}

#[test]
fn the_person_puts_the_groups_in_order() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    s.streams[0].group = "Payments".into();
    s.streams[1].group = "customers".into();
    // By their names, until the person moves one. A new one goes last.
    assert_eq!(s.groups(), ["customers", "Payments"]);
    let create = |name: &str, group: &str| Command::Create {
        name: name.into(),
        first: String::new(),
        group: group.into(),
    };
    s.command(create("Outage", "Alerts")).unwrap();
    assert_eq!(s.groups(), ["customers", "Payments", "Alerts"]);

    let to = |group: &str, before: Option<&str>| {
        Command::MoveGroup(group.into(), before.map(String::from))
    };
    s.command(to("Alerts", Some("Payments"))).unwrap();
    assert_eq!(s.groups(), ["customers", "Alerts", "Payments"]);
    s.command(to("customers", None)).unwrap();
    assert_eq!(s.groups(), ["Alerts", "Payments", "customers"]);
    s.command(to("Alerts", Some("Alerts"))).unwrap();
    assert_eq!(s.groups(), ["Alerts", "Payments", "customers"]);

    // A group that is empty for a while comes back to its place, whatever moved meanwhile.
    s.command(Command::Group(first, String::new())).unwrap();
    assert_eq!(s.groups(), ["Alerts", "customers"]);
    for refused in [
        to("Payments", None),
        to("Alerts", Some("Payments")),
        to("", None),
        to("Alerts", Some("")),
    ] {
        assert!(s.command(refused).is_err());
    }
    s.command(to("customers", Some("Alerts"))).unwrap();
    s.command(Command::Group(first, "Payments".into())).unwrap();
    assert_eq!(s.groups(), ["customers", "Alerts", "Payments"]);

    // A workstream that moves leaves the groups where they are.
    s.command(Command::Group(second, "Payments".into()))
        .unwrap();
    assert_eq!(s.groups(), ["Alerts", "Payments"]);
}

#[test]
fn the_order_of_the_groups_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    s.command(Command::Group(first, "Customers".into()))
        .unwrap();
    s.command(Command::Group(second, "Payments".into()))
        .unwrap();
    let last = Command::MoveGroup("Customers".into(), None);
    s.command(last).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, s) = Store::open(dir.path()).unwrap();
    assert_eq!(s.groups(), ["Payments", "Customers"]);
}

#[test]
fn a_new_workstream_starts_in_a_group() {
    let mut s = quiet();
    let create = |name: &str, group: &str| Command::Create {
        name: name.into(),
        first: String::new(),
        group: group.into(),
    };
    s.command(create("Refunds", " Payments ")).unwrap();
    let w = s.streams.last().unwrap();
    assert_eq!((w.name.as_str(), w.group.as_str()), ("Refunds", "Payments"));

    // A group that can't be one makes no workstream at all.
    let count = s.streams.len();
    assert!(s.command(create("Broken", "Two\nlines")).is_err());
    assert_eq!(s.streams.len(), count);
}

#[test]
fn a_suggested_group_waits_for_the_person() {
    let mut s = quiet();
    let id = s.streams[0].id;
    let p = suggest(&mut s, id, id, "Payments");
    let card = s.proposal(p).unwrap();
    assert_eq!(card.status, Status::Pending);
    assert_eq!(card.change, Change::Group(id));
    assert_eq!(
        (&*card.target, &*card.original, &*card.body),
        ("Checkout", "", "Payments")
    );
    assert_eq!(group(&s, id), "");

    // Their own words count, under the same rules as any group.
    let edit = |body: &str| Command::Edit {
        id: p,
        revision: 1,
        body: body.into(),
    };
    assert!(s.command(edit("Two\nlines")).is_err());
    assert!(s.command(edit(&"x".repeat(101))).is_err());
    assert!(s.command(edit("  ")).is_err());
    s.command(edit(" Billing ")).unwrap();
    assert!(s.decide(p, 1, true).is_err());
    assert_eq!(group(&s, id), "");
    s.tasks.clear();
    s.decide(p, 2, true).unwrap();
    assert_eq!(group(&s, id), "Billing");
    assert_eq!(status(&s, p), Status::Approved);
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    // A rejected one changes nothing, and the Lead hears of it.
    let p = suggest(&mut s, id, id, "Elsewhere");
    assert_eq!(s.proposal(p).unwrap().original, "Billing");
    s.decide(p, 1, false).unwrap();
    assert_eq!(group(&s, id), "Billing");
    assert_eq!(s.tasks.len(), 1);
    assert!(s.tasks[0].prompt.contains("Rejected proposal"));

    // Nothing to decide, or nowhere to go.
    let same = s.propose_group(id, None, " Billing ", "Again");
    assert!(same.unwrap_err().contains("in this group already"));
    let none = s.propose_group(id, None, " ", "Out of it");
    assert!(none.unwrap_err().contains("Name the group"));
    let bad = s.propose_group(id, None, "Two\nlines", "Odd");
    assert!(bad.is_err());
}

#[test]
fn a_lead_moves_only_its_own_workstream_and_the_sorting_hat_any() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    let why = s.propose_group(first, Some(second), "Taken over", "Mine now");
    assert!(why.unwrap_err().contains("only your own workstream"));
    let why = s.propose_group(0, None, "Which one?", "x");
    assert!(why.unwrap_err().contains("Specify the workstream ID"));

    let own = s.propose_group(first, None, "Payments", "Mine").unwrap();
    assert_eq!(s.proposal(own).unwrap().stream, first);
    let hat = suggest(&mut s, 0, second, "Customers");
    let card = s.proposal(hat).unwrap();
    assert_eq!((card.stream, &card.change), (0, &Change::Group(second)));
    // The Lead sees its own suggestion among its drafts, the Sorting Hat's isn't one.
    assert!(s.proposal(own).unwrap().lead_draft(first));
    assert!(!card.lead_draft(second));
}

#[test]
fn an_old_suggestion_never_undoes_a_newer_move() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];

    // The Lead and the Sorting Hat suggest groups for the same workstream. The last one counts.
    let lead = suggest(&mut s, first, first, "From the Lead");
    let hat = suggest(&mut s, 0, first, "From the Hat");
    let other = suggest(&mut s, 0, second, "Customers");
    assert_eq!(status(&s, lead), Status::Superseded);
    assert!(s.decide(lead, 1, true).is_err());
    assert_eq!(status(&s, hat), Status::Pending);

    // A move to where it is changes nothing. A move elsewhere outdates the suggestion.
    s.command(Command::Group(first, String::new())).unwrap();
    assert_eq!(status(&s, hat), Status::Pending);
    s.command(Command::Group(first, "By hand".into())).unwrap();
    assert_eq!(status(&s, hat), Status::Superseded);
    assert!(s.decide(hat, 1, true).is_err());
    assert_eq!(group(&s, first), "By hand");

    // The card of the Sorting Hat isn't in the chat of the workstream that is archived.
    assert_eq!(status(&s, other), Status::Pending);
    s.command(Command::Archive(second)).unwrap();
    assert_eq!(status(&s, other), Status::Superseded);
    assert!(s.propose_group(0, Some(second), "Late", "x").is_err());
}

/// An unlinked event of the seeded bridge.
fn loose(s: &State, n: usize) -> Id {
    let loose: Vec<_> = s.events.iter().filter(|e| e.links.is_empty()).collect();
    loose[n].id
}

#[test]
fn a_proposed_workstream_goes_into_its_group() {
    let mut s = quiet();
    let events = [loose(&s, 0)];
    let (p, key) = s
        .hat_propose_routing(
            &events,
            &[],
            &[],
            "Refunds",
            " Payments ",
            "new_1",
            "Same bug",
        )
        .unwrap();
    let key = key.unwrap();
    assert_eq!(s.proposal(p).unwrap().group(), "Payments");
    let mut input = AgentInput::default();
    s.routing_context(&mut input);
    assert_eq!(input.pending_streams[0].group, "Payments");

    // The Sorting Hat may change it, take it out of any group, or leave it as it is.
    let (_, key, _) = s
        .update_workstream_proposal(&key, None, Some("Billing"), &[], &[], "Billing")
        .unwrap();
    let key = key.unwrap();
    assert_eq!(s.proposal(p).unwrap().group(), "Billing");
    let (_, key, _) = s
        .update_workstream_proposal(&key, Some("Refund retries"), None, &[], &[], "x")
        .unwrap();
    let key = key.unwrap();
    assert_eq!(s.proposal(p).unwrap().group(), "Billing");
    let bad = s.update_workstream_proposal(&key, None, Some("A\nB"), &[], &[], "x");
    assert!(bad.is_err());
    let (_, key, _) = s
        .update_workstream_proposal(&key, None, Some(""), &[], &[], "None")
        .unwrap();
    assert_eq!(s.proposal(p).unwrap().group(), "");
    let (_, _, _) = s
        .update_workstream_proposal(&key.unwrap(), None, Some("Billing"), &[], &[], "x")
        .unwrap();

    // Approval makes the workstream in that group.
    let revision = s.proposal(p).unwrap().revision;
    s.decide(p, revision, true).unwrap();
    let w = s.streams.last().unwrap();
    assert_eq!(
        (w.name.as_str(), w.group.as_str()),
        ("Refund retries", "Billing")
    );

    // A link to existing workstreams has no group to give.
    let linked = s.hat_propose_routing(&[loose(&s, 0)], &[w.id], &[], "", "Billing", "", "x");
    assert!(linked.unwrap_err().contains("not both"));
    let bad = s.hat_propose_routing(&[loose(&s, 0)], &[], &[], "New", "A\nB", "new_1", "x");
    assert!(bad.is_err());
}
