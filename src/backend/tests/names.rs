//! Other names for workstreams, given by the person or suggested by an agent.
use super::*;

/// Workstreams 1, "Checkout", and 2, "Support". Nothing runs.
fn quiet() -> State {
    let mut s = seeded();
    s.tasks.clear();
    s
}
fn name(s: &State, id: Id) -> &str {
    &s.stream(id).unwrap().name
}
fn suggest(s: &mut State, chat: Id, id: Id, title: &str) -> Id {
    s.propose_rename(chat, Some(id), title, "It is about retries now")
        .unwrap()
}

#[test]
fn the_person_renames_a_workstream() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    s.command(Command::Rename(first, "  🚀 Checkout 👩‍💻  ".into()))
        .unwrap();
    assert_eq!(name(&s, first), "🚀 Checkout 👩‍💻");
    assert_eq!(name(&s, second), "Support");
    // The Lead reads the name in its next turn. It isn't woken for that.
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    for refused in ["", "   ", "Two\nlines", &"x".repeat(201), &"🚀".repeat(51)] {
        let command = Command::Rename(first, refused.into());
        assert!(s.command(command).is_err(), "{refused:?}");
    }
    assert!(s.command(Command::Rename(0, "Hat".into())).is_err());
    assert!(s.command(Command::Rename(999, "Nothing".into())).is_err());
    s.command(Command::Archive(second)).unwrap();
    let archived = Command::Rename(second, "Late".into());
    assert!(s.command(archived).is_err());
    assert_eq!(name(&s, first), "🚀 Checkout 👩‍💻");
    assert_eq!(name(&s, second), "Support");
}

#[test]
fn a_suggested_name_waits_for_the_person() {
    let mut s = quiet();
    let id = s.streams[0].id;
    let p = suggest(&mut s, id, id, "Payment retries");
    let card = s.proposal(p).unwrap();
    assert_eq!(card.status, Status::Pending);
    assert_eq!(
        (&*card.original, &*card.body),
        ("Checkout", "Payment retries")
    );
    assert_eq!(name(&s, id), "Checkout");

    // Their own words count, under the same rules as any name.
    let edit = |body: &str| Command::Edit {
        id: p,
        revision: 1,
        body: body.into(),
    };
    assert!(s.command(edit("Two\nlines")).is_err());
    assert!(s.command(edit(&"x".repeat(201))).is_err());
    s.command(edit(" Retries ")).unwrap();
    assert!(s.decide(p, 1, true).is_err());
    assert_eq!(name(&s, id), "Checkout");
    s.tasks.clear();
    s.decide(p, 2, true).unwrap();
    assert_eq!(name(&s, id), "Retries");
    assert_eq!(s.proposal(p).unwrap().status, Status::Approved);
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    // A rejected one changes nothing, and the Lead hears of it.
    let p = suggest(&mut s, id, id, "Something else");
    s.decide(p, 1, false).unwrap();
    assert_eq!(name(&s, id), "Retries");
    assert_eq!(s.tasks.len(), 1);
    assert!(s.tasks[0].prompt.contains("Rejected proposal"));

    // Nothing to decide.
    let same = s.propose_rename(id, None, " Retries ", "Again");
    assert!(same.unwrap_err().contains("already has this name"));
}

#[test]
fn an_old_suggestion_never_replaces_a_newer_name() {
    let mut s = quiet();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    let status = |s: &State, p: Id| s.proposal(p).unwrap().status.clone();

    // The Lead and the Sorting Hat suggest names for the same workstream. The last one counts.
    let lead = suggest(&mut s, first, first, "From the Lead");
    let hat = suggest(&mut s, 0, first, "From the Hat");
    let other = suggest(&mut s, 0, second, "Help desk");
    assert_eq!(status(&s, lead), Status::Superseded);
    assert!(s.decide(lead, 1, true).is_err());
    assert_eq!(status(&s, hat), Status::Pending);

    // The person has renamed it in the meantime, or given it the name that it has.
    s.command(Command::Rename(first, "Checkout".into()))
        .unwrap();
    assert_eq!(status(&s, hat), Status::Pending);
    s.command(Command::Rename(first, "By hand".into())).unwrap();
    assert_eq!(status(&s, hat), Status::Superseded);
    assert!(s.decide(hat, 1, true).is_err());
    assert_eq!(name(&s, first), "By hand");

    // The card of the Sorting Hat isn't in the chat of the workstream that is archived.
    assert_eq!(status(&s, other), Status::Pending);
    s.command(Command::Archive(second)).unwrap();
    assert_eq!(status(&s, other), Status::Superseded);
    assert!(s.propose_rename(0, Some(second), "Late", "x").is_err());
}

#[test]
fn a_lead_withdraws_its_own_suggestion() {
    let mut s = quiet();
    let id = s.streams[0].id;
    let own = suggest(&mut s, id, id, "Retries");
    let withdraw = |s: &mut State, p: Id| {
        let reason = "Not needed".into();
        s.withdraw(
            id,
            Withdrawal {
                id: p,
                revision: 1,
                reason,
            },
        )
    };
    withdraw(&mut s, own).unwrap();
    assert_eq!(s.proposal(own).unwrap().status, Status::Withdrawn);
    let hats = suggest(&mut s, 0, id, "Retries");
    assert!(withdraw(&mut s, hats).is_err());
}
