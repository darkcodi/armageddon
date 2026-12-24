//! A Lead hears from its subagents once all of them are done. A question holds the others back
//! only for as long as you can see it.
use super::*;

const REPORT: &str = "Summarize the delegated findings";

/// A Lead whose two subagents are done. "Reviewer" asked something, "Logs" didn't.
fn group(question: &str) -> (State, Id) {
    let mut s = seeded();
    s.streams[0].lead_session = session();
    let lead = s.queue(1, "Lead", "Look into it".into(), vec![]);
    lead.status = "Completed".into();
    let lead = lead.id;
    let id = subagent_asks(&mut s, 1, question);
    s.tasks.last_mut().unwrap().result = "Half done".into();
    let other = s.queue(1, "Subagent", "Read the logs".into(), vec![]);
    other.label = "Logs".into();
    other.status = "Completed".into();
    other.result = "Found it".into();
    for t in s.tasks.iter_mut().filter(|t| t.role == "Subagent") {
        t.parent = Some(lead);
    }
    s.report_children();
    (s, id)
}

fn reports(s: &State) -> Vec<&str> {
    let tasks = s.tasks.iter().filter(|t| t.prompt.starts_with(REPORT));
    tasks.map(|t| t.prompt.as_str()).collect()
}

/// What the coordinator does with a command.
fn command(s: &mut State, c: Command) {
    s.command(c).unwrap();
    s.report_children();
}
fn tell(s: &mut State, text: &str) {
    say(s, 1, text);
    s.report_children();
}
/// The newest turn ends.
fn done(s: &mut State, result: &str) {
    let t = s.tasks.last_mut().unwrap();
    t.status = "Completed".into();
    t.result = result.into();
    s.report_children();
}
fn task(s: &mut State, id: Id) -> &mut Task {
    s.tasks.iter_mut().find(|t| t.id == id).unwrap()
}

#[test]
fn a_lead_closes_the_question_of_a_subagent_that_you_answered_in_the_chat() {
    let (mut s, id) = group("Which branch?\n• main \n• release ");
    assert_eq!(proposals(&s).count(), 1);
    tell(&mut s, "The release branch");
    assert_eq!((proposals(&s).count(), reports(&s).len()), (1, 0));
    // The Lead reads the question and your answer, and which one it can close.
    let input = s.input(s.tasks.last().unwrap());
    let at = |text: &str| {
        let mut rows = input.history.iter();
        rows.position(|m| m.text.contains(text)).unwrap()
    };
    assert!(at("Which branch?") < at("The release branch"));
    assert_eq!(input.questions.len(), 1);
    let row = &input.questions[0];
    assert_eq!(
        (&row["question_id"], &row["subagent"]),
        (&id.into(), &"Reviewer".into())
    );

    assert!(s.close_question(2, id, Asked::Answered).is_err());
    s.close_question(1, id, Asked::Answered).unwrap();
    assert!(s.close_question(1, id, Asked::Answered).is_err());
    s.report_children();
    quiet(&s);
    let all = reports(&s);
    assert_eq!(all.len(), 1, "the Lead still waits for them");
    for part in ["Reviewer", "Half done", "Which branch?", "Logs", "Found it"] {
        assert!(all[0].contains(part), "{part}: {}", all[0]);
    }
    assert_eq!(all[0].matches("asked the person").count(), 1);

    // You can still go on with the subagent, and the Lead hears of it.
    for t in &mut s.tasks {
        t.status = "Completed".into();
    }
    command(&mut s, Command::Continue(id, "The release branch".into()));
    assert_eq!(reports(&s).len(), 1);
    done(&mut s, "All done");
    let all = reports(&s);
    assert!(all.len() == 2 && all[1].contains("All done") && !all[1].contains("asked"));
}

#[test]
fn a_lead_can_close_the_question_of_a_subagent_that_is_still_busy() {
    let (mut s, id) = group("Which branch?");
    task(&mut s, id).status = "Running".into();
    let why = Asked::Withdrawn("The branch is gone".into());
    s.close_question(1, id, why.clone()).unwrap();
    s.report_children();
    assert!(reports(&s).is_empty());
    let asked = s.messages.iter().find(|m| m.author == "Question").unwrap();
    assert_eq!(asked.ask.as_ref().unwrap().state, why);
    task(&mut s, id).status = "Completed".into();
    s.report_children();
    quiet(&s);
    let all = reports(&s);
    assert!(all.len() == 1 && all[0].contains("Which branch?"));
}

#[test]
fn dismissing_the_question_of_a_subagent_lets_its_group_report() {
    let (mut s, id) = group("Which branch?");
    let dismiss = Command::DismissQuestion {
        stream: 1,
        question: id,
    };
    command(&mut s, dismiss);
    quiet(&s);
    let all = reports(&s);
    assert!(all.len() == 1 && all[0].contains("dismissed it: Which branch?"));
    let gone = s.input(s.tasks.last().unwrap()).dismissed;
    assert!(gone.len() == 1 && gone[0].as_str().unwrap().contains("Which branch?"));
    // It can still be given something to do.
    let child = task(&mut s, id).clone();
    assert!(s.can_follow_up(&child));
}

#[test]
fn a_follow_up_answers_only_its_own_subagent() {
    let (mut s, id) = group("Which branch?");
    let parent = task(&mut s, id).parent;
    let other = subagent_asks(&mut s, 1, "Which folder?");
    task(&mut s, other).parent = parent;
    command(&mut s, Command::Continue(id, "The release branch".into()));
    done(&mut s, "Compared them");
    assert_eq!((proposals(&s).count(), reports(&s).len()), (1, 0));
    command(&mut s, Command::Continue(other, "The shared one".into()));
    done(&mut s, "Read it");
    quiet(&s);
    let all = reports(&s);
    assert!(all.len() == 1 && !all[0].contains("asked the person"));
}

#[test]
fn a_question_that_nobody_can_answer_any_more_holds_nothing_back() {
    // It asked and looked something up. The answer of the bridge started its next turn.
    let (mut s, id) = group("Which branch?");
    assert_eq!((proposals(&s).count(), reports(&s).len()), (1, 0));
    let t = task(&mut s, id).clone();
    let next = s.queue(1, "Subagent", "Use the bridge_results".into(), vec![]);
    (next.label, next.session, next.parent) = (t.label, t.session, t.parent);
    s.report_children();
    quiet(&s);
    assert!(reports(&s).is_empty(), "it is still busy");
    done(&mut s, "Took main");
    quiet(&s);
    let all = reports(&s);
    assert_eq!(all.len(), 1, "the Lead still waits for them");
    assert!(all[0].contains("Which branch?") && all[0].contains("Took main"));

    // Its turn broke off and was started again.
    let (mut s, id) = group("Which branch?");
    task(&mut s, id).status = "Failed".into();
    command(&mut s, Command::Retry(id));
    done(&mut s, "Took main");
    quiet(&s);
    assert_eq!(reports(&s).len(), 1, "the Lead still waits for them");
}

/// Like `CALLS`, but one turn can use several tools: "calls [{…},{…}]". Any other turn
/// answers with what it was given to read.
fn several() -> String {
    let many = "    for i,call in enumerate(json.loads(task[6:])):\n        answer=rpc(2+i,\"tools/call\",name=call[\"tool\"],arguments=call[\"arguments\"])\n        assert not answer.get(\"isError\"),answer\n";
    let read = "json.dumps([task,data[\"history\"],data.get(\"open_questions\")])";
    let script = CALLS
        .replace("startswith(\"call \")", "startswith(\"calls \")")
        .replace("    call=json.loads(task[5:])\n    answer=rpc(2,\"tools/call\",name=call[\"tool\"],arguments=call[\"arguments\"])\n    assert not answer.get(\"isError\"),answer\n", many)
        .replace(
            "result=\"Done\"",
            &format!("result=\"Done\" if task.startswith(\"calls \") else {read}"),
        );
    assert!(script.contains(many) && script.contains(read));
    script
}

#[test]
fn the_lead_reads_your_answer_and_the_report_with_the_real_tools() {
    if !isolated_cli(
        "backend::tests::notices::groups::the_lead_reads_your_answer_and_the_report_with_the_real_tools",
        &several(),
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    let submit = |c| assert!(backend.submit(c).is_ok());
    let tell = |text: String| {
        submit(Command::Send {
            stream: 1,
            text,
            events: vec![],
        })
    };
    let calls = |all: serde_json::Value| format!("calls {all}");
    // The window shows the setup of a new profile until then.
    submit(Command::Setup(crate::setup::Move::Skip));
    submit(Command::Create {
        name: "Release".into(),
        first: String::new(),
        group: String::new(),
    });
    let ask = calls(serde_json::json!([
        {"tool":"ask_user","arguments":{"question":"Which branch?","choices":[{"title":"main"},{"title":"release"}]}}
    ]));
    tell(calls(serde_json::json!([
        {"tool":"spawn_subagent","arguments":{"label":"Reviewer","task":ask,"capability":"read_only"}},
        {"tool":"spawn_subagent","arguments":{"label":"Logs","task":"Read the logs","capability":"read_only"}}
    ])));
    let ended = |s: &State, n| s.tasks.len() == n && s.tasks.iter().all(|t| terminal(&t.status));
    let view = wait_for(&backend, |s| ended(s, 3));
    let look = proposals(&view);
    assert!(look.count() == 1 && look.group("Questions")[0].starts_with("Which branch?"));

    tell("The second one, please".into());
    let view = wait_for(&backend, |s| ended(s, 4));
    assert_eq!(proposals(&view).count(), 1);
    let child = view.tasks[1].id;
    tell(calls(serde_json::json!([
        {"tool":"withdraw_question","arguments":{"question_id":child,"answered":true}}
    ])));
    let view = wait_for(&backend, |s| ended(s, 6));
    quiet(&view);
    // The report of both follows once the Lead has closed the question.
    let report = &view.tasks[5];
    assert!(report.role == "Lead" && report.prompt.starts_with(REPORT));
    for part in ["Reviewer", "Which branch?", "release", "Logs"] {
        assert!(report.prompt.contains(part), "{part}: {}", report.prompt);
    }
    // What the Lead was given to read with your message.
    let read = &view.tasks[3].result;
    assert!(read.starts_with("[\"The second one, please\""), "{read}");
    assert!(read.contains("Reviewer asks\\nWhich branch?"), "{read}");
    let listed = format!("\"question_id\": {child}, \"subagent\": \"Reviewer\"");
    assert!(read.contains(&listed), "{read}");
}
