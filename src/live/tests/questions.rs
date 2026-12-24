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
    m.ask = Some(domain::Ask {
        choices,
        state: domain::Asked::Open,
    });
    m.id
}

fn close(s: &mut State, id: Id, state: domain::Asked) {
    let m = s.messages.iter_mut().find(|m| m.id == id).unwrap();
    m.ask.as_mut().unwrap().state = state;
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
        matches!(h.commands.as_slice(), [Command::Answer { stream: 5, question, choice: 1 }]
            if *question == id)
    );
    assert_eq!(h.live.composers[&5].text, "Half a thought");

    // Once it is answered, it stands in the chat like any other message.
    message(&mut h.state, "You", "Wait");
    close(&mut h.state, id, domain::Asked::Answered);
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
fn several_questions_are_answered_one_by_one_and_a_message_answers_none() {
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

    for (label, id, pick) in [("release", first, 1), ("Yes", second, 0)] {
        h.commands.clear();
        h.label(label);
        assert!(
            matches!(h.commands.as_slice(), [Command::Answer { question, choice, .. }]
                if (*question, *choice) == (id, pick)),
            "{label}"
        );
    }

    h.commands.clear();
    h.live.composers.remove(&5);
    h.state.drafts.insert(5, "By the way".into());
    h.click(pos2(500., 750.));
    h.frame(vec![key(Key::Enter)]);
    assert!(matches!(h.commands.last(), Some(Command::Send { text, .. }) if text == "By the way"));
    message(&mut h.state, "You", "By the way");
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    height(&labels, "2 questions and 1 approval waiting");
}

#[test]
fn the_cross_next_to_a_question_dismisses_that_one() {
    let mut s = state();
    ask(&mut s, "Which branch?", &[("main", ""), ("release", "")]);
    let second = ask(&mut s, "Slow tests too?", &[]);
    let mut h = Harness::new(s);
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    let hide = labels.iter().find(|(text, _)| text == "Hide").unwrap().1;
    // It ends with the row of the title above.
    h.click(pos2(hide.x + 27., height(&labels, "Slow tests too?")));
    assert!(
        matches!(h.commands.as_slice(), [Command::DismissQuestion { stream: 5, question }]
            if *question == second)
    );
}

#[test]
fn the_question_of_a_subagent_can_be_dismissed_where_it_is_answered() {
    let mut s = state();
    s.next += 1;
    let id = s.next;
    s.tasks.push(domain::Task {
        id,
        stream: 5,
        role: "Subagent".into(),
        label: "Trace review".into(),
        status: "Completed".into(),
        question: Some("Which branch?".into()),
        session: Some(domain::LeadSession {
            id: uuid::Uuid::nil(),
            through: 0,
        }),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Agents(5));
    h.live.tasks.insert(id);
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    let y = height(&labels, "Which branch?");
    // Only the cross does something in this row, and a click may miss it by a few pixels.
    let hits: Vec<_> = (300..1200)
        .step_by(12)
        .filter(|x| {
            h.commands.clear();
            h.click(pos2(*x as f32, y));
            !h.commands.is_empty()
        })
        .collect();
    assert!((1..=4).contains(&hits.len()), "{hits:?}");
    h.click(pos2(hits[0] as f32, y));
    assert!(matches!(h.commands.last(),
        Some(Command::DismissQuestion { stream: 5, question }) if *question == id));
}

#[test]
fn the_chat_says_why_a_question_is_gone() {
    let mut s = state();
    let questions = ["Which branch?", "Reply now?", "Deploy?", "Slow tests too?"];
    let [first, second, third, last] = questions.map(|question| ask(&mut s, question, &[]));
    let why = domain::Asked::Withdrawn("The branch was merged".into());
    close(&mut s, first, why);
    close(&mut s, second, domain::Asked::Replaced);
    close(&mut s, third, domain::Asked::Dismissed(9));
    close(&mut s, last, domain::Asked::Answered);
    let mut h = Harness::new(s);
    h.frame(vec![]);
    let labels = h.frame(vec![]);
    assert!(!shows(&labels, "waiting"));
    let order = [
        "Which branch?",
        "Withdrawn  ·  The branch was merged",
        "Reply now?",
        "Replaced",
        "Deploy?",
        "Dismissed",
        "Slow tests too?",
    ];
    let heights = order.map(|name| height(&labels, name));
    assert!(heights.is_sorted(), "{heights:?}");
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
