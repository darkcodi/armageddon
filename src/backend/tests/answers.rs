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
fn task(s: &mut State, id: Id) -> &mut Task {
    s.tasks.iter_mut().find(|t| t.id == id).unwrap()
}
fn row(s: &mut State, id: Id) -> &mut Proposal {
    s.proposals.iter_mut().find(|p| p.id == id).unwrap()
}
/// What a turn is told about the rest of its answers.
fn rest(s: &State, t: &Task) -> String {
    let prompt = s.input(t).prompt;
    let (_, rest) = prompt.split_once("same requests.").unwrap();
    rest.trim().into()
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
    let more = |s: &State| rest(s, waiting(s)[0]);
    assert_eq!(more(&s), "2 of your requests are still open.");
    s.dispatched(b, Err("Bridge offline".into()));
    assert_eq!(more(&s), "One of your requests is still open.");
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
    assert_eq!(more(&s), "");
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
    let first = waiting(&s)[0];
    assert_eq!(rest(&s, first), "2 of your requests are still open.");
}

/// One of the Leads sums up what its subagents have found. Such a turn can't start others.
#[test]
fn answers_stay_in_their_workstream_and_kind_of_turn() {
    let mut s = seeded();
    let [here, there, summary, later] = [1, 2, 1, 1].map(|n| asked(&mut s, "Lead", Some(n)));
    task(&mut s, there).stream = 2;
    task(&mut s, summary).parent = Some(here);
    task(&mut s, later).recheck = vec![77];
    let turns = [here, there, summary, later, there];
    for (n, turn) in turns.into_iter().enumerate() {
        for status in [Status::Pending, Status::Sending] {
            let id = look(&mut s, turn, status, "");
            let p = row(&mut s, id);
            p.stream = if turn == there { 2 } else { 1 };
            p.events = if turn == later { vec![4] } else { vec![] };
            s.dispatched(id, Ok(n.to_string()));
        }
    }
    let turns = waiting(&s);
    let kinds: Vec<_> = turns.iter().map(|t| (t.stream, t.parent)).collect();
    assert_eq!(kinds, [(1, None), (2, None), (1, Some(here))]);
    assert_eq!(told(&s), [vec!["0", "3"], vec!["1", "4"], vec!["2"]]);
    assert_eq!((&turns[0].events, &turns[0].recheck), (&vec![4], &vec![77]));
    // Three cards wait here, and the other answer comes next.
    assert_eq!(rest(&s, turns[0]), "4 of your requests are still open.");
    assert_eq!(rest(&s, turns[1]), "2 of your requests are still open.");
    let child = asked(&mut s, "Subagent", Some(3));
    let id = look(&mut s, child, Status::Sending, "");
    s.dispatched(id, Ok("5".into()));
    assert_eq!(rest(&s, waiting(&s)[3]), "");
}

/// Without tools, a Lead asks for commands and searches as well. Here you allow the second first.
#[test]
fn the_answer_to_a_command_says_which_it_was() {
    let mut s = seeded();
    s.streams[0].folder = "/work/api".into();
    s.streams[0].files = vec!["src/a.rs".into()];
    let ids = ["Bash", "WebSearch"].map(|kind| {
        s.settings.tools.insert(kind.into(), Policy::Ask);
        let ask = Action {
            kind: kind.into(),
            body: format!("wc {kind}"),
            ..Default::default()
        };
        s.suggest_tool(1, ask).unwrap();
        s.proposals.last().unwrap().id
    });
    // Whether another turn may read the files is no answer that this one gets.
    s.propose(Proposal {
        stream: 1,
        change: Change::Tool("Read".into()),
        ..Default::default()
    });
    for (n, id) in ids.into_iter().rev().enumerate() {
        s.decide(id, 1, true).unwrap();
        s.dispatched(id, Ok(n.to_string()));
        let open = rest(&s, waiting(&s)[0]);
        assert_eq!(open.is_empty(), n == 1, "{open}");
    }
    let input = s.input(waiting(&s)[0]);
    let got = input.answers.iter();
    let got: Vec<_> = got.map(|a| (&a.request["body"], &*a.text)).collect();
    assert_eq!(
        got,
        [(&json!("wc WebSearch"), "0"), (&json!("wc Bash"), "1")]
    );
}

/// You stop a turn whose lookups are still open. One waits for you, and a bridge has the other.
#[test]
fn nobody_waits_for_the_answers_of_a_stopped_turn() {
    for role in ["Lead", "Subagent"] {
        let mut s = seeded();
        let lead = asked(&mut s, "Lead", None);
        let [stopped, other] = [1, 2].map(|n| asked(&mut s, role, Some(n)));
        for id in [stopped, other] {
            task(&mut s, id).parent = (role == "Subagent").then_some(lead);
        }
        task(&mut s, stopped).status = "Running".into();
        let ids = [Status::Pending, Status::Sending].map(|status| {
            let id = look(&mut s, stopped, status, "");
            row(&mut s, id).events = vec![s.events[0].id];
            id
        });
        s.command(Command::Stop(stopped)).unwrap();
        s.report_children();
        let card = s.proposal(ids[0]).unwrap();
        assert_eq!(card.status, Status::Superseded);
        assert_eq!(card.note, "Its turn was stopped");
        // The Lead hears from its subagents at once.
        assert_eq!(waiting(&s).len(), usize::from(role == "Subagent"));

        // It can look up the same again.
        s.command(Command::Retry(stopped)).unwrap();
        let mut again = s.proposal(ids[1]).unwrap().clone();
        again.requester = s.tasks.last().map(|t| t.id);
        assert_eq!(s.repeats(&again, s.next), Ok(false));
        let before = waiting(&s).len();
        s.dispatched(ids[1], Ok("Late".into()));
        assert_eq!(waiting(&s).len(), before);
    }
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
