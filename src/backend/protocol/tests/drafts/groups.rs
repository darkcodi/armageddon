//! Who may suggest another group for a workstream. The calls go through the real tool server.
use super::*;

const TOOL: &str = "propose_workstream_group";

#[test]
fn a_lead_moves_only_its_own_workstream_and_the_sorting_hat_any() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, _) = engine(tmp.path());
    Arc::make_mut(&mut app.state).settings.concurrency = 0;
    let mut rig = Rig {
        stream: app.state.streams[0].id,
        app,
        rx,
        bridges: vec![],
        rt: runtime().unwrap(),
        tmp,
    };
    rig.command(Command::Create {
        name: "Billing".into(),
        first: String::new(),
        group: "Payments".into(),
    });
    let (own, other) = (rig.stream, rig.app.state.streams[1].id);
    let args = |id: Option<Id>, group: &str| json!({"workstream": id, "group": group, "reason": "Goes with billing"});

    // A Lead can't reach another workstream, whatever it calls it.
    let lead = rig.begin("Lead", 0);
    let why = rig.refused(&lead, (TOOL, args(Some(other), "Taken over")));
    assert!(why.contains("only your own workstream"), "{why}");
    let why = rig.refused(&lead, (TOOL, args(Some(999), "Nobody's")));
    assert!(why.contains("only your own workstream"), "{why}");

    // It can suggest a group for its own one, with its ID or without. The later one counts.
    for (id, group) in [(None, "Money"), (Some(own), "Payments")] {
        let said = rig.call(&lead, vec![(TOOL, args(id, group))]);
        assert!(said[0].starts_with("Group suggestion saved"), "{said:?}");
        let card = rig.app.state.proposals.last().unwrap();
        assert_eq!((card.stream, &card.change), (own, &Change::Group(own)));
        assert_eq!((card.original.as_str(), card.body.as_str()), ("", group));
    }
    let waiting = rig.app.state.proposals.iter().filter(|p| p.waiting());
    assert_eq!(waiting.count(), 1);

    // The Sorting Hat has no workstream of its own, so it has to say which one.
    rig.stream = 0;
    let hat = rig.begin("Hat", 0);
    let why = rig.refused(&hat, (TOOL, args(None, "Which one?")));
    assert!(why.contains("Specify the workstream ID"), "{why}");
    let why = rig.refused(&hat, (TOOL, args(Some(other), "Payments")));
    assert!(why.contains("in this group already"), "{why}");
    rig.call(&hat, vec![(TOOL, args(Some(own), "Platform"))]);
    let card = rig.app.state.proposals.last().unwrap();
    assert_eq!((card.stream, &card.change), (0, &Change::Group(own)));

    // All of that only suggests. The person's approval moves the one that the card names.
    let groups = |rig: &Rig| {
        let streams = rig.app.state.streams.iter();
        streams.map(|w| w.group.clone()).collect::<Vec<_>>()
    };
    assert_eq!(groups(&rig), ["", "Payments"]);
    let (id, revision) = (card.id, card.revision);
    rig.command(Command::Decide {
        id,
        revision,
        approve: true,
    });
    assert_eq!(groups(&rig), ["Platform", "Payments"]);
}
