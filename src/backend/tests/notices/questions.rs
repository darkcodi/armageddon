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
        s.ask(&t, (*question).into(), choices.collect()).unwrap();
        s.messages.last().unwrap().id
    };
    questions.iter().map(ask).collect()
}

fn answer(s: &mut State, picks: &[(Id, usize)], text: &str) -> Result<(), String> {
    s.command(Command::Answer {
        stream: 1,
        picks: picks.iter().copied().collect(),
        text: text.into(),
        events: vec![],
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

    answer(&mut s, &[(id, 1)], "").unwrap();
    assert_eq!(said(&s), "Wait");
    assert_eq!(s.drafts[&1], "And what about");
    quiet(&s);
}

#[test]
fn a_choice_only_answers_the_question_it_was_for() {
    let mut s = seeded();
    let old = asks(&mut s, &[(NOW, &["Yes", "No"])])[0];
    let new = asks(&mut s, &[("Delete the branch?", &["Yes", "No"])])[0];
    let (messages, tasks) = (s.messages.len(), s.tasks.len());
    // The Lead has asked something else since the window was drawn.
    assert!(answer(&mut s, &[(old, 0)], "").is_err());
    assert!(answer(&mut s, &[(old, 0)], "Go on").is_err());
    assert!(answer(&mut s, &[(new, 2)], "").is_err());
    assert!(answer(&mut s, &[], "").is_err());
    assert_eq!((s.messages.len(), s.tasks.len()), (messages, tasks));
    answer(&mut s, &[(new, 1)], "").unwrap();
    // The second click of a double click.
    assert!(answer(&mut s, &[(new, 1)], "").is_err());
    assert_eq!(said(&s), "No");
}

#[test]
fn questions_of_one_turn_wait_together_until_all_are_answered() {
    let mut s = seeded();
    let questions: [(&str, &[&str]); 2] = [(NOW, &["Reply now", "Wait"]), (BRANCH, &["main"])];
    let ids = asks(&mut s, &questions);
    let open: Vec<_> = s.questions(1).iter().map(|m| m.id).collect();
    assert_eq!(open, ids);
    assert_eq!(proposals(&s).count(), 2);
    // An answer to one of them would close the other, too.
    assert!(answer(&mut s, &[(ids[0], 1)], "").is_err());

    let mut typed = s.clone();
    answer(&mut s, &[(ids[0], 1), (ids[1], 0)], "").unwrap();
    assert_eq!(said(&s), format!("{NOW}\n→ Wait\n\nWhich branch?\n→ main"));
    quiet(&s);

    // What you write answers the rest.
    typed.drafts.insert(1, "Neither".into());
    answer(&mut typed, &[(ids[0], 1)], "Neither").unwrap();
    assert_eq!(said(&typed), format!("{NOW}\n→ Wait\n\nNeither"));
    assert!(typed.drafts.is_empty());
    quiet(&typed);
}

#[test]
fn a_question_from_before_the_update_still_waits() {
    let mut s = seeded();
    s.message(1, "Question", "Reply?\n• Yes \n• No ".into(), vec![], None);
    let row = serde_json::to_value(s.messages.last().unwrap()).unwrap();
    assert!(row.get("ask").is_none());
    let s = restart(&s);
    let m = s.questions(1)[0];
    assert_eq!((m.question(), m.choices().len()), (m.text.as_str(), 0));
}
