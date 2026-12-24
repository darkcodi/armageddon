//! Who may suggest another name for a workstream. The calls go through the real tool server.
use super::*;

const TOOL: &str = "propose_rename_workstream";

#[test]
fn a_lead_renames_only_its_own_workstream_and_the_sorting_hat_any() {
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
        group: String::new(),
    });
    let (own, other) = (rig.stream, rig.app.state.streams[1].id);
    let before = rig.app.state.stream(own).unwrap().name.clone();
    let args = |id: Option<Id>, title: &str| json!({"workstream": id, "title": title, "reason": "Clearer"});

    // A Lead can't reach another workstream, whatever it calls it.
    let lead = rig.begin("Lead", 0);
    let why = rig.refused(&lead, (TOOL, args(Some(other), "Taken over")));
    assert!(why.contains("only your own workstream"), "{why}");
    let why = rig.refused(&lead, (TOOL, args(Some(999), "Nobody's")));
    assert!(why.contains("only your own workstream"), "{why}");

    // It can suggest a name for its own one, with its ID or without. The later one counts.
    for (id, title) in [(None, "Retries"), (Some(own), "🚀 Retries")] {
        let said = rig.call(&lead, vec![(TOOL, args(id, title))]);
        assert!(said[0].starts_with("Rename suggestion saved"), "{said:?}");
        let card = rig.app.state.proposals.last().unwrap();
        assert_eq!((card.stream, &card.change), (own, &Change::Rename(own)));
        assert_eq!(
            (card.original.as_str(), card.body.as_str()),
            (&*before, title)
        );
    }
    let waiting = rig.app.state.proposals.iter().filter(|p| p.waiting());
    assert_eq!(waiting.count(), 1);

    // The Sorting Hat has no workstream of its own, so it has to say which one.
    rig.stream = 0;
    let hat = rig.begin("Hat", 0);
    let why = rig.refused(&hat, (TOOL, args(None, "Which one?")));
    assert!(why.contains("Specify the workstream ID"), "{why}");
    for id in [own, other] {
        rig.call(&hat, vec![(TOOL, args(Some(id), "Found by the Hat"))]);
        let card = rig.app.state.proposals.last().unwrap();
        assert_eq!((card.stream, &card.change), (0, &Change::Rename(id)));
    }

    // All of that only suggests. The person's approval renames the one that the card names.
    let names = |rig: &Rig| {
        let streams = rig.app.state.streams.iter();
        streams.map(|w| w.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(names(&rig), [before.clone(), "Billing".into()]);
    let card = rig.app.state.proposals.last().unwrap();
    let (id, revision) = (card.id, card.revision);
    rig.command(Command::Decide {
        id,
        revision,
        approve: true,
    });
    assert_eq!(names(&rig), [before, "Found by the Hat".into()]);
}
