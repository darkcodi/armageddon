use super::*;
use domain::Task;

const WHY: &str = "You've hit your limit · resets 9pm (Europe/Berlin)";

fn failed(role: &str, id: domain::Id, stream: domain::Id) -> (Task, Message) {
    let task = Task {
        id,
        stream,
        role: role.into(),
        prompt: "Is it ready?".into(),
        status: "Failed".into(),
        result: WHY.into(),
        ..Default::default()
    };
    let message = Message {
        id: id + 1,
        stream,
        author: "System".into(),
        text: format!("{role} failed · {WHY}"),
        ..Default::default()
    };
    (task, message)
}

fn told(h: &mut Harness, screen: Screen) -> Vec<String> {
    h.live.go(screen);
    h.frame(vec![]);
    let texts = h.frame(vec![]).into_iter().map(|(text, _)| text);
    texts.filter(|text| text.contains(WHY)).collect()
}

#[test]
fn a_failed_turn_is_told_in_one_place() {
    let mut s = state();
    for (role, id, stream) in [("Lead", 10, 5), ("Sort", 20, 0)] {
        let (task, message) = failed(role, id, stream);
        s.notice = message.text.clone();
        s.tasks.push(task);
        s.messages.push(message);
    }
    // The row of the turn says it, next to Retry.
    let mut h = Harness::new(s);
    for screen in [Chat(0), Agents(0)] {
        assert_eq!(told(&mut h, screen), [WHY], "{screen:?}");
    }
    // Everywhere else the banner does, and names what failed.
    let banner = format!("Sort failed · {WHY}");
    for screen in [Home, Events(None), Queue, Agents(5)] {
        let texts = told(&mut h, screen);
        assert_eq!(
            texts.iter().filter(|t| **t == banner).count(),
            1,
            "{texts:?}"
        );
    }
    h.label("Dismiss");
    assert!(matches!(h.commands.last(), Some(Command::ClearNotice)));
    h.state.notice.clear();
    assert_eq!(told(&mut h, Chat(5)), [WHY]);
    // Without the row, the message is what is left.
    h.state.tasks.clear();
    assert_eq!(told(&mut h, Chat(5)), [format!("Lead failed · {WHY}")]);
}

#[test]
fn another_error_still_shows_beside_a_failed_turn() {
    let mut s = state();
    let (task, message) = failed("Lead", 10, 5);
    s.tasks.push(task);
    s.messages.push(message);
    s.notice = "Disk full".into();
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    let texts = h.frame(vec![]);
    assert!(
        texts.iter().any(|(text, _)| text == "Disk full"),
        "{texts:?}"
    );
}
