//! What agents noted in a workstream, which the person can change and delete.
use super::*;

fn texts(s: &State, stream: Id) -> Vec<&str> {
    s.notes(stream).map(|m| m.text.as_str()).collect()
}

#[test]
fn the_person_changes_and_deletes_notes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    let mut s = seeded();
    s.tasks.clear();
    let [first, second] = [s.streams[0].id, s.streams[1].id];
    for (stream, author, text) in [
        (first, NOTE, "Old"),
        (first, "You", "Said"),
        (first, NOTE, "Wrong"),
        (second, NOTE, "Other"),
    ] {
        s.message(stream, author, text.into(), vec![], None);
    }
    let id = |s: &State, text: &str| s.messages.iter().find(|m| m.text == text).unwrap().id;
    let [old, said, wrong, other] = ["Old", "Said", "Wrong", "Other"].map(|text| id(&s, text));
    db.commit(&empty, &s).unwrap();
    let before = s.clone();

    s.command(Command::Note(old, Some("  New\n\n- one ".into())))
        .unwrap();
    s.command(Command::Note(wrong, None)).unwrap();
    assert_eq!(texts(&s, first), ["New\n\n- one"]);
    assert_eq!(texts(&s, second), ["Other"]);
    // The next turn gets them. Nobody is woken for that.
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);
    assert!(s.streams[0].notes_from > wrong);
    assert_eq!(s.streams[1].notes_from, 0);

    let long = "é".repeat(NOTE_CHARS);
    s.command(Command::Note(old, Some(long.clone()))).unwrap();
    for refused in ["", " \n ", "a\0b", &format!("{long}é")] {
        let command = Command::Note(old, Some(refused.into()));
        assert!(s.command(command).is_err(), "{refused:?}");
    }
    // Only notes can be changed, and only those that are there, in an active workstream.
    for gone in [said, wrong, 999] {
        for text in [None, Some("Changed".to_owned())] {
            assert!(s.command(Command::Note(gone, text)).is_err(), "{gone}");
        }
    }
    s.command(Command::Archive(second)).unwrap();
    assert!(s.command(Command::Note(other, None)).is_err());
    assert_eq!(texts(&s, first), [&long]);
    assert_eq!(texts(&s, second), ["Other"]);
    assert!(s.messages.iter().any(|m| m.text == "Said"));

    db.commit(&before, &s).unwrap();
    drop(db);
    let (_, saved) = Store::open(dir.path()).unwrap();
    assert_eq!(saved.messages, s.messages);
    assert_eq!(saved.streams, s.streams);
}
