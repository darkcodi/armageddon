//! A Lead's question with choices to pick from, and what the Lead gets as the answer.
use super::*;
use armageddon_agents::mcp::catalogue::Choice;

const NOW: &str = "Reply now or wait?";
const BRANCH: &str = "Which branch?\nThe fix is on both.";

/// What a Lead asks in one turn. Returns the questions.
fn asks(s: &mut State, questions: &[(&str, &[&str])]) -> Vec<Id> {
    let t = s.queue(1, "Lead", "Look into it".into(), vec![]).clone();
    let ask = |(question, titles): &(&str, &[&str])| {
        let choices = titles.iter().map(|title| Choice {
            title: (*title).into(),
            detail: Some("Because of the release".into()),
        });
        s.ask(&t, (*question).into(), choices.collect(), None)
            .unwrap()
    };
    questions.iter().map(ask).collect()
}

fn answer(s: &mut State, question: Id, choice: usize) -> Result<(), String> {
    s.command(Command::Answer {
        stream: 1,
        question,
        choice,
    })
}

/// What the person has said last, which the Lead's next turn is for.
fn said(s: &State) -> &str {
    let t = s.tasks.last().unwrap();
    let m = s.messages.last().unwrap();
    assert_eq!((m.author.as_str(), t.role.as_str()), ("You", "Lead"));
    assert_eq!((&m.text, m.id + 1), (&t.prompt, t.id));
    &m.text
}

fn restart(s: &State) -> State {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, s).unwrap();
    drop(db);
    Store::open(dir.path()).unwrap().1
}

#[test]
fn a_choice_is_the_answer_and_leaves_your_draft_alone() {
    let mut s = seeded();
    let id = asks(&mut s, &[(NOW, &["Reply now", "Wait"])])[0];
    s.message(1, "Lead", "Meanwhile I read on.".into(), vec![], None);
    let draft = Command::Draft(1, "And what about".into(), vec![]);
    s.command(draft).unwrap();

    // The question and its choices are still apart after a restart.
    let mut s = restart(&s);
    let m = s.questions(1)[0];
    assert_eq!((m.id, m.question()), (id, NOW));
    assert_eq!(m.choices()[1].title, "Wait");
    // The agents and the chat read them in the text.
    assert!(m.text.ends_with("\n• Wait Because of the release"));

    answer(&mut s, id, 1).unwrap();
    assert_eq!(said(&s), "Wait");
    assert_eq!(s.drafts[&1], "And what about");
    quiet(&s);
}

#[test]
fn a_choice_only_answers_the_question_it_was_for() {
    let mut s = seeded();
    let old = asks(&mut s, &[(NOW, &["Yes", "No"])])[0];
    let ids = asks(
        &mut s,
        &[(BRANCH, &["main"]), ("Slow tests?", &["Yes", "No"])],
    );
    let waiting = |s: &State| s.questions(1).iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(waiting(&s), [old, ids[0], ids[1]]);
    assert!(answer(&mut s, ids[0], 1).is_err());
    let elsewhere = Command::Answer {
        stream: 2,
        question: old,
        choice: 0,
    };
    assert!(s.command(elsewhere).is_err());
    assert_eq!(waiting(&s).len(), 3);

    // The Lead reads which of them it is for.
    answer(&mut s, ids[0], 0).unwrap();
    assert_eq!(said(&s), "Which branch?\n→ main");
    assert_eq!(waiting(&s), [old, ids[1]]);
    // The second click of a double click.
    let tasks = s.tasks.len();
    assert!(answer(&mut s, ids[0], 0).is_err());
    assert_eq!(s.tasks.len(), tasks);
    answer(&mut s, old, 1).unwrap();
    answer(&mut s, ids[1], 0).unwrap();
    assert_eq!(said(&s), "Yes");
    quiet(&s);
}

#[test]
fn a_lead_can_replace_or_withdraw_one_question_and_leave_the_others() {
    let mut s = seeded();
    let ids = asks(&mut s, &[(NOW, &["Yes", "No"]), (BRANCH, &["main"])]);
    let t = s.queue(1, "Lead", "News".into(), vec![]).clone();
    let listed = s.input(&t).questions;
    let numbers: Vec<_> = listed.iter().map(|q| q["question_id"].as_u64()).collect();
    assert_eq!(numbers, [Some(ids[0]), Some(ids[1])]);
    assert!(listed[1]["text"].as_str().unwrap().contains("• main"));

    let new = s.ask(&t, "Reply today?".into(), vec![], Some(ids[0]));
    let new = new.unwrap();
    // Asked again word for word, it is still the same question.
    let again = s.ask(&t, "Reply today?".into(), vec![], None);
    assert_eq!(again, Ok(new));
    let why = Asked::Withdrawn("The branch was merged".into());
    s.close_question(1, ids[1], why.clone()).unwrap();

    let s = restart(&s);
    let open: Vec<_> = s.questions(1).iter().map(|m| m.id).collect();
    assert_eq!(open, [new]);
    let state = |id| {
        let m = s.messages.iter().find(|m| m.id == id).unwrap();
        m.ask.clone().unwrap().state
    };
    assert_eq!((state(ids[0]), state(ids[1])), (Asked::Replaced, why));
}

#[test]
fn a_question_that_no_longer_waits_cannot_be_replaced_or_withdrawn() {
    let mut s = seeded();
    let id = asks(&mut s, &[(NOW, &["Yes", "No"])])[0];
    let t = s.queue(1, "Lead", "News".into(), vec![]).clone();
    // The person was faster than the Lead.
    answer(&mut s, id, 0).unwrap();
    assert!(s.close_question(1, id, Asked::Replaced).is_err());
    assert!(s.ask(&t, "Or later?".into(), vec![], Some(id)).is_err());
    quiet(&s);

    // A subagent can't take the place of what its Lead asks.
    let id = asks(&mut s, &[(BRANCH, &["main"])])[0];
    let child = s.queue(1, "Subagent", "Look".into(), vec![]).clone();
    let taken = s.ask(&child, "Which one?".into(), vec![], Some(id));
    assert!(taken.is_err());
    assert_eq!(s.questions(1)[0].id, id);
}

#[test]
fn a_question_that_was_stored_without_a_state_counts_as_answered() {
    let mut s = seeded();
    s.message(1, "Question", "Reply?\n• Yes \n• No ".into(), vec![], None);
    let old = serde_json::json!({"turn":1,"choices":[{"title":"main"}]});
    s.message(1, "Question", "Which branch?".into(), vec![], None);
    s.messages.last_mut().unwrap().ask = serde_json::from_value(old).unwrap();
    quiet(&restart(&s));
}

#[test]
fn a_dismissed_question_is_news_for_one_turn_and_starts_none() {
    let mut s = seeded();
    s.streams[0].lead_session = session();
    let ids = asks(&mut s, &[(NOW, &["Yes", "No"]), (BRANCH, &["main"])]);
    let dismiss =
        |s: &mut State, stream, question| s.command(Command::DismissQuestion { stream, question });
    let (messages, tasks) = (s.messages.len(), s.tasks.len());
    assert!(dismiss(&mut s, 2, ids[0]).is_err());
    dismiss(&mut s, 1, ids[0]).unwrap();
    assert!(dismiss(&mut s, 1, ids[0]).is_err());
    assert_eq!((s.messages.len(), s.tasks.len()), (messages, tasks));
    let mut s = restart(&s);
    let open: Vec<_> = s.questions(1).iter().map(|m| m.id).collect();
    assert_eq!(open, [ids[1]]);

    let t = s.queue(1, "Lead", "News".into(), vec![]).clone();
    let input = s.input(&t);
    let gone = &input.dismissed;
    assert!(gone.len() == 1 && gone[0].as_str().unwrap().starts_with(NOW));
    assert_eq!(input.questions.len(), 1);
    // Not for another Lead, and not once this one has had a turn with it.
    let other = s.queue(2, "Lead", "News".into(), vec![]).clone();
    assert!(s.input(&other).dismissed.is_empty());
    s.streams[0].lead_session.as_mut().unwrap().through = input.observed;
    assert!(s.input(&t).dismissed.is_empty());
    dismiss(&mut s, 1, ids[1]).unwrap();
    assert_eq!(s.input(&t).dismissed.len(), 1);
    quiet(&s);
}
