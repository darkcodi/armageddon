//! How the answers of lookups reach the agent that made them.
use super::*;
use serde_json::json;

/// A finished turn, which has asked for things.
fn asked(s: &mut State, role: &str, session: Option<u128>) -> Id {
    let t = s.queue(1, role, "Compare these".into(), vec![]);
    t.status = "Completed".into();
    t.session = session.map(|id| LeadSession {
        id: uuid::Uuid::from_u128(id),
        through: 3,
    });
    t.id
}
/// A lookup that this turn has made.
fn look(s: &mut State, turn: Id, status: Status, about: &str) -> Id {
    s.propose(Proposal {
        requester: Some(turn),
        change: Change::Read("search".into()),
        stream: 1,
        body: about.into(),
        payload: json!({"binding":{}}),
        status,
        told: vec![Told {
            about: (7, about.into()),
            value: "Done".into(),
            ..Default::default()
        }],
        ..Default::default()
    })
}
fn waiting(s: &State) -> Vec<&Task> {
    s.tasks.iter().filter(|t| t.status == "Queued").collect()
}
/// What each waiting turn is about to be told.
fn told(s: &State) -> Vec<Vec<String>> {
    let texts = |t: &&Task| s.input(t).answers.into_iter().map(|a| a.text).collect();
    waiting(s).iter().map(texts).collect()
}

#[test]
fn an_agent_gets_the_answers_that_wait_in_one_turn() {
    let mut s = seeded();
    let lead = asked(&mut s, "Lead", Some(1));
    let [a, b] = ["a", "b"].map(|about| look(&mut s, lead, Status::Sending, about));
    let c = look(&mut s, lead, Status::Pending, "c");
    s.dispatched(a, Ok(json!({"events":[]}).to_string()));
    let first = waiting(&s)[0].id;
    let prompt = |s: &State| s.input(waiting(s)[0]).prompt;
    assert!(
        prompt(&s).ends_with("2 of your lookups are still open. You get their answers later."),
        "{}",
        prompt(&s)
    );
    s.dispatched(b, Err("Bridge offline".into()));
    assert!(
        prompt(&s).ends_with("One of your lookups is still open. You get its answer later."),
        "{}",
        prompt(&s)
    );
    let revision = s.proposal(c).unwrap().revision;
    s.decide(c, revision, false).unwrap();
    s.command(Command::Send {
        stream: 1,
        text: "Never mind".into(),
        events: vec![],
    })
    .unwrap();

    // One turn, and then what the person has written in the meantime.
    let turns = waiting(&s);
    assert_eq!(turns.len(), 2, "{turns:#?}");
    assert_eq!(
        (turns[0].id, turns[1].prompt.as_str()),
        (first, "Never mind")
    );
    assert!(!prompt(&s).contains("still open"), "{}", prompt(&s));
    let input = s.input(turns[0]);
    let answers: Vec<_> = input.answers.iter().map(|a| a.text.as_str()).collect();
    assert_eq!(
        answers,
        [
            r#"{"events":[]}"#,
            "Read failed · Bridge offline",
            "The person declined this read. Do not repeat it.",
        ]
    );
    // Each says what it is for. Only the one that worked tells the agent how something is.
    for (n, (id, about)) in [(a, "a"), (b, "b"), (c, "c")].into_iter().enumerate() {
        let request = &input.answers[n].request;
        assert_eq!(request["proposal_id"], super::claude::proposal_id(id));
        assert_eq!(
            (&request["kind"], &request["body"]),
            (&json!("search"), &json!(about))
        );
        let told = input.told.iter().any(|t| t.about.1 == about);
        assert_eq!(told, id == a, "{about}");
    }
    let bytes = crate::runtime::context(&input, None, None).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["bridge_results"][0]["answer"], json!({"events":[]}));
    assert_eq!(data["bridge_results"][1]["answer"], answers[1]);
    let before = data["history"].as_array().unwrap();
    assert!(
        before.iter().all(|m| m["author"] != "Bridge"),
        "{before:#?}"
    );

    // The same again after a failure.
    let whole = told(&s)[0].clone();
    s.command(Command::Stop(first)).unwrap();
    s.command(Command::Retry(first)).unwrap();
    assert_eq!(told(&s), [vec![], whole]);
}

#[test]
fn an_answer_goes_only_into_a_turn_of_the_same_agent_that_has_room() {
    let mut s = seeded();
    let agents = [
        asked(&mut s, "Lead", None),
        asked(&mut s, "Subagent", Some(1)),
        asked(&mut s, "Subagent", Some(2)),
    ];
    for n in 1..=2 {
        for agent in agents {
            let id = look(&mut s, agent, Status::Sending, "");
            s.dispatched(id, Ok(format!("{agent} {n}")));
        }
    }
    let both = agents.map(|agent| vec![format!("{agent} 1"), format!("{agent} 2")]);
    assert_eq!(told(&s), both);
    let roles: Vec<_> = waiting(&s).iter().map(|t| t.role.clone()).collect();
    assert_eq!(roles, ["Lead", "Subagent", "Subagent"]);

    // A turn that has begun doesn't hear of more.
    let mut s = seeded();
    let lead = asked(&mut s, "Lead", None);
    let answer = |s: &mut State, text: &str| {
        let id = look(s, lead, Status::Sending, "");
        s.dispatched(id, Ok(text.into()));
    };
    answer(&mut s, "first");
    let running = waiting(&s)[0].id;
    s.tasks.iter_mut().find(|t| t.id == running).unwrap().status = "Running".into();
    // Two long ones are too much for one turn. A short one still fits.
    let long = ["x", "y"].map(|c| c.repeat(150 * 1024));
    for text in [&long[0], &long[1], "last"] {
        answer(&mut s, text);
    }
    assert_eq!(
        told(&s),
        [vec![long[0].clone()], vec![long[1].clone(), "last".into()]]
    );
}

/// Without tools, a Lead asks with its reply. Three answers in a row start a turn at most.
#[test]
fn the_answers_to_what_a_reply_asked_for_come_in_one_turn_too() {
    let mut s = seeded();
    let read = |s: &mut State| {
        let id = look(s, 0, Status::Sending, "");
        let p = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
        p.requester = None;
        id
    };
    let open = |s: &State| s.input(waiting(s)[0]).prompt.contains("still open");
    let all = [(); 5].map(|()| read(&mut s));
    for (n, id) in all.into_iter().enumerate() {
        s.dispatched(id, Ok(n.to_string()));
        assert_eq!(open(&s), n < 4);
    }
    let texts = ["0", "1", "2", "3", "4"].map(str::to_owned);
    assert_eq!(told(&s), [texts.to_vec()]);
    for t in s.tasks.iter_mut() {
        t.status = "Completed".into();
    }
    let id = read(&mut s);
    s.dispatched(id, Ok("6".into()));
    assert!(waiting(&s).is_empty());
}
