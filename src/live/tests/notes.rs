//! The notes of a workstream, which the header opens.
use super::*;

/// Workstream 5 with two notes and workstream 6 with another.
fn noted() -> Harness {
    let mut s = state();
    s.streams.push(Workspace {
        id: 6,
        name: "Checkout".into(),
        ..Default::default()
    });
    for (id, stream, text) in [(20, 5, "Older"), (21, 5, "Newer"), (22, 6, "Elsewhere")] {
        s.messages.push(Message {
            id,
            stream,
            author: domain::NOTE.into(),
            text: text.into(),
            ..Default::default()
        });
    }
    let mut h = Harness::new(s);
    h.live.go(Notes(5));
    h.frame(vec![]);
    h
}
fn place(h: &mut Harness, text: &str) -> Option<Pos2> {
    let labels = h.frame(vec![]);
    let found = labels.iter().find(|(label, _)| label == text);
    found.map(|(_, pos)| *pos)
}
/// Clicks one of the two icons beside a note.
fn press(h: &mut Harness, note: &str, from_right: f32) {
    let y = place(h, note).expect(note).y;
    let end = (h.size.x + SIDE + 756.) / 2.;
    h.click(pos2(end - from_right, y));
}
const EDIT: f32 = 50.;
const DELETE: f32 = 16.;

fn sent(h: &mut Harness) -> Vec<(Id, Option<String>)> {
    let commands = h.commands.drain(..).map(|c| match c {
        Command::Note(id, text) => (id, text),
        _ => panic!("another command"),
    });
    commands.collect()
}

#[test]
fn the_header_opens_the_notes_of_a_workstream() {
    let mut h = noted();
    h.live.go(Chat(5));
    // The smallest window has only the icons, so that the workstream keeps its name.
    for (size, named) in [(h.size, true), (vec2(960., 650.), false)] {
        h.size = size;
        assert_eq!(place(&mut h, "Notes").is_some(), named, "{size:?}");
        let labels = h.frame(vec![]);
        let title =
            |(text, pos): &&(String, Pos2)| text == "Investigate" && pos.y < 68. && pos.x > SIDE;
        assert!(labels.iter().any(|l| title(&l)), "{labels:?}");
        // The badge with the number of notes is the last one in the header.
        let badges = labels.iter().filter(|(_, pos)| pos.y < 68.);
        let (count, at) = badges.max_by(|a, b| a.1.x.total_cmp(&b.1.x)).unwrap();
        assert_eq!(count, "2");
        h.click(*at);
        assert_eq!(h.live.screen, Notes(5));
        h.click(*at);
        assert_eq!(h.live.screen, Chat(5));
    }
    h.live.go(Notes(5));
    let [newer, older] = ["Newer", "Older"].map(|text| place(&mut h, text).unwrap());
    assert!(newer.y < older.y);
    assert!(place(&mut h, "Elsewhere").is_none());

    h.state.messages.clear();
    let empty = "No notes yet. Agents save here what they want to remember.";
    assert!(place(&mut h, empty).is_some());
}

#[test]
fn a_note_stays_open_until_its_text_is_saved() {
    let mut h = noted();
    press(&mut h, "Older", EDIT);
    h.frame(vec![Event::Text(" and wiser ".into())]);
    h.frame(vec![key(Key::Escape)]);
    assert!(h.live.note.is_none());
    assert!(place(&mut h, "Older").is_some());

    press(&mut h, "Older", EDIT);
    h.frame(vec![Event::Text(" and wiser ".into())]);
    h.label("Save");
    let saved = "Older and wiser";
    assert_eq!(sent(&mut h), [(20, Some(saved.into()))]);
    // It is refused, and sent again.
    h.state.notice = "Disk full".into();
    h.frame(vec![]);
    assert!(h.live.note.is_some());
    h.label("Save");
    assert_eq!(sent(&mut h), [(20, Some(saved.into()))]);
    h.state.messages[0].text = saved.into();
    assert!(place(&mut h, saved).is_some());
    assert!(h.live.note.is_none());

    // Nothing to save.
    press(&mut h, "Newer", EDIT);
    h.live.note.as_mut().unwrap().text = Some("  ".into());
    h.label("Save");
    assert!(sent(&mut h).is_empty());
    h.live.go(Chat(5));
    assert!(h.live.note.is_none());
}

#[test]
fn a_note_is_deleted_after_a_second_click() {
    let mut h = noted();
    press(&mut h, "Newer", DELETE);
    h.label("Cancel");
    assert!(place(&mut h, "Delete note").is_none());
    press(&mut h, "Newer", DELETE);
    assert!(h.commands.is_empty());
    h.label("Delete note");
    assert_eq!(sent(&mut h), [(21, None)]);
    h.state.messages.remove(1);
    assert!(place(&mut h, "Newer").is_none());

    // One that is gone meanwhile leaves nothing open.
    press(&mut h, "Older", EDIT);
    h.state.messages.remove(0);
    h.frame(vec![]);
    assert!(h.live.note.is_none());
}

#[test]
fn the_notes_of_an_archived_workstream_can_only_be_read() {
    let mut h = noted();
    h.state.streams[0].archived = true;
    for icon in [EDIT, DELETE] {
        press(&mut h, "Newer", icon);
        assert!(h.live.note.is_none());
    }
}
