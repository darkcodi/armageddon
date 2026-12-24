//! A Lead's questions, pinned above the chat composer with their choices.
use super::*;
use armageddon_agents::mcp::catalogue::Choice;

fn message<'a>(s: &'a mut State, author: &str, text: &str) -> &'a mut Message {
    s.next += 1;
    s.messages.push(Message {
        id: s.next,
        stream: 5,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
    s.messages.last_mut().unwrap()
}

/// A question of the same turn as the others.
fn ask(s: &mut State, question: &str, choices: &[(&str, &str)]) -> Id {
    let choices = choices.iter().map(|(title, detail)| Choice {
        title: (*title).into(),
        detail: (!detail.is_empty()).then(|| (*detail).into()),
    });
    let choices: Vec<_> = choices.collect();
    let m = message(
        s,
        "Question",
        &(question.to_owned() + &domain::choice_list(&choices)),
    );
    m.ask = Some(domain::Ask { turn: 1, choices });
    m.id
}

fn height(labels: &[(String, Pos2)], name: &str) -> f32 {
    let mut found = labels.iter().filter(|(text, _)| text == name);
    let (_, pos) = found
        .next()
        .unwrap_or_else(|| panic!("missing {name} in {labels:?}"));
    assert!(found.next().is_none(), "{name} shows twice");
    pos.y
}

fn shows(labels: &[(String, Pos2)], part: &str) -> bool {
    labels.iter().any(|(text, _)| text.contains(part))
}

#[test]
fn a_question_stays_above_the_composer_and_one_click_answers_it() {
    let mut s = state();
    let choices = [("Reply now", "Say it lands today"), ("Wait", "")];
    let id = ask(&mut s, "Reply now or **wait**?", &choices);
    for n in 0..40 {
        message(&mut s, "Lead", &format!("Update {n}"));
    }
    s.drafts.insert(5, "Half a thought".into());
    let mut h = Harness::new(s);
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    let order = [
        "Update 39",
        "1 question waiting",
        "Reply now or wait?",
        "Reply now",
        "Say it lands today",
        "Wait",
        "Half a thought",
    ];
    let heights = order.map(|name| height(&labels, name));
    assert!(heights.is_sorted(), "{heights:?}");
    assert!(heights[6] < h.size.y && !shows(&labels, "•"));

    h.label("Wait");
    assert!(
        matches!(h.commands.as_slice(), [Command::Answer { stream: 5, picks, text, events }]
            if *picks == [(id, 1)].into() && text.is_empty() && events.is_empty())
    );
    assert_eq!(h.live.composers[&5].text, "Half a thought");

    // Once it is answered, it stands in the chat like any other message.
    message(&mut h.state, "You", "Wait");
    h.state.messages.retain(|m| m.author != "Lead");
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    assert!(!shows(&labels, "question waiting") && shows(&labels, "• Wait"));
}

#[test]
fn needs_answer_opens_the_question_even_if_the_tray_was_hidden() {
    let mut s = state();
    ask(&mut s, "Which branch?", &[("main", ""), ("release", "")]);
    let mut h = Harness::new(s);
    h.label("Hide");
    let labels = h.frame(vec![]);
    height(&labels, "1 question waiting  ·  Which branch?");
    assert!(!shows(&labels, "main"));
    h.label("Proposals");
    h.label("Needs answer");
    assert_eq!(h.live.screen, Chat(5));
    h.label("release");
    assert!(matches!(h.commands.last(), Some(Command::Answer { .. })));
}

#[test]
fn several_questions_go_together_with_the_last_choice_or_a_message() {
    let mut s = state();
    let first = ask(&mut s, "Which branch?", &[("main", ""), ("release", "")]);
    let second = ask(&mut s, "Slow tests too?", &[("Yes", ""), ("No", "")]);
    s.proposals.push(Proposal {
        id: 6,
        stream: 5,
        change: Change::Action("change.comment".into()),
        body: "Fixed".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    height(&labels, "2 questions and 1 approval waiting");
    assert!(height(&labels, "Which branch?") < height(&labels, "Slow tests too?"));
    // The approval waits below them, closed.
    assert!(height(&labels, "Slow tests too?") < height(&labels, "Comment on a merge request"));
    assert!(!shows(&labels, "Approve"));

    // Neither of them is sent alone, and the choice can still be changed.
    h.label("main");
    h.label("release");
    assert!(h.commands.is_empty());

    // Compacting the session answers nothing.
    let field = pos2(500., 750.);
    for (text, picks) in [("/compact", None), ("Skip them", Some([(first, 1)].into()))] {
        h.commands.clear();
        h.live.composers.remove(&5);
        h.state.drafts.insert(5, text.into());
        h.click(field);
        h.frame(vec![key(Key::Enter)]);
        match h.commands.last() {
            Some(Command::Send { text: sent, .. }) => {
                assert_eq!((sent.as_str(), picks), (text, None))
            }
            Some(Command::Answer {
                text: sent,
                picks: to,
                ..
            }) => assert_eq!((sent.as_str(), picks.as_ref()), (text, Some(to))),
            _ => panic!("{text} wasn't sent"),
        }
    }

    h.commands.clear();
    h.label("Yes");
    let all = [(first, 1), (second, 0)].into();
    assert!(
        matches!(h.commands.as_slice(), [Command::Answer { picks, text, .. }] if *picks == all && text.is_empty())
    );
}

#[test]
fn a_choice_shows_all_that_it_says() {
    let mut s = state();
    let long = "Delete the release branch and every tag on it, then force-push the rest of main";
    assert!(long.chars().count() < 80);
    ask(&mut s, "What now?", &[(long, ""), ("Keep\u{202e}it", "")]);
    let mut h = Harness::new(s);
    h.size = vec2(960., 650.);
    h.live.side = SIDE_MAX;
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    height(&labels, long);
    height(&labels, "Keep\\u{202e}it");
}
