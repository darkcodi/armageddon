//! The number of a turn, beside its answer in the chat.
use super::*;
use domain::Task;

fn turn(s: &mut State, role: &str, status: &str) -> domain::Id {
    s.next += 1;
    s.tasks.push(Task {
        id: s.next,
        stream: 5,
        role: role.into(),
        status: status.into(),
        prompt: format!("Prompt {}", s.next),
        ..Default::default()
    });
    s.next
}

fn write(s: &mut State, stream: domain::Id, author: &str, text: &str) -> domain::Id {
    s.next += 1;
    s.messages.push(Message {
        id: s.next,
        stream,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
    s.next
}

/// Ends a turn with this answer.
fn answer(s: &mut State, turn: domain::Id, text: &str) {
    let ended = write(s, 5, "Lead", text);
    let mut tasks = s.tasks.iter_mut();
    let t = tasks.find(|t| t.id == turn).unwrap();
    t.status = "Completed".into();
    t.result = text.into();
    t.ended = Some(ended);
}

/// The number beside each of these names, from top to bottom.
fn beside(h: &mut Harness, name: &str) -> Vec<(String, Pos2)> {
    let labels = h.frame(vec![]);
    let names: Vec<_> = labels.iter().filter(|(text, _)| text == name).collect();
    let near = |(text, at): &&(String, Pos2)| {
        text.parse::<usize>().is_ok()
            && names.iter().any(|(_, name)| {
                (at.y - name.y).abs() < 4. && (0.0..60.).contains(&(at.x - name.x))
            })
    };
    labels.iter().filter(near).cloned().collect()
}

#[test]
fn an_answer_has_the_number_of_its_turn_and_leads_to_it() {
    let mut s = state();
    let first = turn(&mut s, "Lead", "Running");
    // This one was asked for before the first had answered.
    let second = turn(&mut s, "Lead", "Queued");
    answer(&mut s, first, "Same words");
    answer(&mut s, second, "Same words");
    for _ in 0..30 {
        let id = turn(&mut s, "Subagent", "Completed");
        s.tasks.iter_mut().find(|t| t.id == id).unwrap().result = "Found it".into();
    }
    let last = turn(&mut s, "Lead", "Completed");
    answer(&mut s, last, "All of it");
    write(&mut s, 5, "Lead", "From nowhere");
    write(&mut s, 0, "Hat", "Sorted");

    let mut h = Harness::new(s);
    h.size.y = 3000.;
    h.live.go(Chat(5));
    h.frame(vec![]);
    let shown = beside(&mut h, "Lead");
    let numbers: Vec<_> = shown.iter().map(|(text, _)| &**text).collect();
    assert_eq!(numbers, ["1", "2", "33"]);

    // Each opens its own turn among the agents.
    for ((_, at), id) in shown.iter().zip([first, second, last]) {
        h.live.tasks.clear();
        h.live.go(Chat(5));
        h.frame(vec![]);
        h.click(*at);
        assert_eq!(h.live.screen, Agents(5));
        assert_eq!(h.live.tasks, BTreeSet::from([id]));
    }

    // The Sorting Hat has no list of agents to look it up in.
    h.live.go(Chat(0));
    h.frame(vec![]);
    assert!(beside(&mut h, "The Sorting Hat").is_empty());
}

#[test]
fn a_turn_that_was_opened_from_the_chat_is_in_view() {
    let mut s = state();
    let old = turn(&mut s, "Lead", "Running");
    for _ in 0..40 {
        turn(&mut s, "Subagent", "Completed");
    }
    answer(&mut s, old, "It took a while");
    let mut h = Harness::new(s);
    h.size = vec2(960., 650.);
    h.live.go(Chat(5));
    h.frame(vec![]);
    let [(number, at)] = &beside(&mut h, "Lead")[..] else {
        panic!("not once");
    };
    assert_eq!(number, "1");
    h.click(*at);
    assert_eq!(h.live.screen, Agents(5));
    let prompt = format!("Prompt {old}");
    let in_view = |h: &mut Harness| failures::frames(h, vec![]).pop().unwrap().count(&prompt);
    assert_eq!(in_view(&mut h), 1);
    // After that the page scrolls as usual.
    h.wheel(pos2(600., 300.), 2000.);
    assert_eq!(in_view(&mut h), 0);
}
