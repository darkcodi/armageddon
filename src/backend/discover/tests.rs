use super::*;
use crate::discovery::tests::{because, create, hat_rule, state, suggestion};

const HOUR: Time = 3600;

/// A review of the events 11 to 18 of [`state`], and the turn that works on it.
fn begun(purpose: Purpose, request: &str) -> (State, Id, Task) {
    let mut s = state();
    let id = s
        .open_review(purpose, request.into(), vec![3], 0, 19 * HOUR)
        .unwrap();
    s.begin_search(id).unwrap();
    let turn = s.tasks.last().unwrap().clone();
    (s, id, turn)
}
fn drafted(s: &mut State, id: Id) {
    let edits = vec![
        create("Retries", Goal::New, because(&[11, 12, 13], true)),
        create("Login", Goal::New, because(&[14, 15], true)),
    ];
    s.edit_review(id, 1, edits, By::Hat).unwrap();
    s.review_mut(id).unwrap().stage = Stage::Ready;
}
fn edit(s: &mut State, id: Id, operations: Value) -> Result<Value, String> {
    let revision = s.discovery(id).unwrap().revision;
    let edit = json!({"revision": revision, "operations": operations});
    let edit = armageddon_agents::mcp::catalogue::parse(&edit)?;
    s.review_tool(id, edit)
}
fn review(s: &State, id: Id) -> &Discovery {
    s.discovery(id).unwrap()
}
fn draft<'a>(s: &'a State, id: Id, title: &str) -> &'a Draft {
    let mut all = review(s, id).drafts.iter();
    all.find(|d| d.title == title).unwrap()
}
fn rows(d: &Draft) -> Vec<(Id, bool, bool)> {
    let rows = d.evidence.iter();
    rows.map(|r| (r.event, r.sure, r.included)).collect()
}
fn answer(turn: &Task, text: &str) -> Result<agents::Turn, String> {
    assert!(turn.review.is_some());
    Ok(agents::Turn {
        output: AgentOutput {
            text: text.into(),
            ..Default::default()
        },
        patch: None,
        allowed: Default::default(),
    })
}

/// Two drafts of a search that is over.
fn searched() -> (State, Id) {
    let (mut s, id, turn) = begun(Purpose::Work, "");
    drafted(&mut s, id);
    s.complete(turn.id, answer(&turn, "I found two projects."));
    (s, id)
}
/// Asks for something in a review, and returns the turn for it.
fn ask(s: &mut State, id: Id, text: &str) -> Task {
    let text = text.to_owned();
    s.command(Command::AskReview { id, text }).unwrap();
    s.tasks.last().unwrap().clone()
}
/// A lookup about an event as the tool of a turn makes it.
fn lookup(s: &State, turn: &Task, kind: &str, event: Id) -> (Action, Proposal) {
    let a = Action {
        event,
        kind: kind.into(),
        ..Default::default()
    };
    let mut row = s.outline(0, &a, true);
    row.requester = Some(turn.id);
    (a, row)
}
/// Why a turn doesn't get that lookup from this bridge.
fn refused(s: &mut State, turn: &Task, bridge: Id, kind: &str, event: Id) -> Option<String> {
    let (a, row) = lookup(s, turn, kind, event);
    let c = s.connection(bridge).unwrap().clone();
    s.lookup_refused(turn, &c, &a, &row, true)
}
/// Has a turn make that lookup.
fn look_up(s: &mut State, turn: &Task, kind: &str, event: Id, status: Status) -> Id {
    let (_, row) = lookup(s, turn, kind, event);
    let id = s.id();
    s.proposals.push(Proposal {
        id,
        at: now(),
        revision: 1,
        status,
        ..row
    });
    s.lookup_made(turn, s.proposals.len() - 1);
    id
}

#[test]
fn an_edit_takes_candidates_and_leaves_out_what_cannot_be_used() {
    let (mut s, id, _) = begun(Purpose::Work, "");
    let change = |s: &mut State, event: Id, f: fn(&mut Event)| {
        f(s.events.iter_mut().find(|e| e.id == event).unwrap());
    };
    change(&mut s, 13, |e| {
        e.data.target = json!({"deleted": true});
    });
    change(&mut s, 16, |e| e.links = vec![1]);
    let mut found = because(&[11, 12, 13], true);
    found.extend(because(&[14], false));
    s.review_mut(id).unwrap().candidates = vec![
        Candidate {
            id: 1,
            events: found,
        },
        Candidate {
            id: 2,
            events: because(&[15, 16], true),
        },
    ];
    let done = edit(
        &mut s,
        id,
        json!([
            {"op":"create","title":"Retries","candidate":1,"events":[17, 19, 99],"why":"Same error","sure":true,
                "state":"ongoing","state_because":"!118 is open"},
            {"op":"create","title":"Docs","candidate":2,"workstream":1,"state":"completed","state_because":"It is merged"},
            {"op":"create","title":"Gone","events":[13],"why":"Same thread"},
        ]),
    )
    .unwrap();
    let retries = draft(&s, id, "Retries");
    // Sure ones are in, and possible ones wait for the person.
    assert_eq!(
        rows(retries),
        [
            (11, true, true),
            (12, true, true),
            (14, false, false),
            (17, true, true)
        ]
    );
    assert_eq!(retries.evidence[0].reason, "Says so in #11");
    assert_eq!(retries.evidence[3].reason, "Same error");
    let docs = draft(&s, id, "Docs");
    // Its workstream has #16 already.
    assert_eq!(
        (docs.goal, rows(docs)),
        (Goal::Stream(1), vec![(15, true, true)])
    );
    assert_eq!((retries.selected, docs.selected), (true, false));
    assert_eq!(review(&s, id).drafts.len(), 2);
    let left = done["left_out"].to_string();
    for note in [
        "#13 was deleted.",
        "#19 isn't among the events",
        "#99 isn't a stored event.",
        "its workstream has it already: 1 event.",
        "“Gone” would have no events.",
    ] {
        assert!(left.contains(note), "{note}: {left}");
    }
    assert_eq!(done["revision"], 2);
    let drafts = done["drafts"].as_array().unwrap();
    assert!(drafts.iter().all(|d| d["changed"] == true));
    // All of it is one step.
    s.undo_review(id, 2).unwrap();
    assert!(review(&s, id).drafts.is_empty());

    for (operation, why) in [
        (
            json!({"op":"create","title":"A","candidate":9}),
            "no candidate 9",
        ),
        (
            json!({"op":"create","title":"A","events":[17]}),
            "Say why these belong there: #17",
        ),
        (
            json!({"op":"create","title":"A","candidate":2,"workstream":7}),
            "no active workstream 7",
        ),
        (
            json!({"op":"create","title":"A","candidate":2,"proposal_key":"pending_7_1"}),
            "no open suggestion",
        ),
        (
            json!({"op":"rename","draft":7,"title":"A"}),
            "Draft #7 isn't in this review",
        ),
        (
            json!({"op":"create","title":"A","events":[99],"why":"x"}),
            "Nothing is left to do",
        ),
    ] {
        let said = edit(&mut s, id, json!([operation])).unwrap_err();
        assert!(said.contains(why), "{said}");
    }
    assert_eq!(review(&s, id).revision, 3);
}

#[test]
fn an_edit_for_older_drafts_changes_nothing_and_shows_them_as_they_are() {
    let (mut s, id, _) = begun(Purpose::Work, "");
    drafted(&mut s, id);
    let login = draft(&s, id, "Login").id;
    let by_hand = vec![discovery::Change::Rename {
        draft: login,
        title: "Sign-in".into(),
    }];
    s.edit_review(id, 2, by_hand, By::Person).unwrap();
    let before = s.clone();
    let operations = json!([{"op":"remove","draft":login}]);
    let stale = json!({"revision": 2, "operations": operations});
    let stale = armageddon_agents::mcp::catalogue::parse(&stale).unwrap();
    let said = s.review_tool(id, stale).unwrap();
    assert_eq!(said["refused"], CHANGED);
    assert_eq!(said["review"]["revision"], 3);
    assert_eq!(said["review"]["drafts"][1]["title"], "Sign-in");
    assert_eq!(s, before);
    edit(&mut s, id, operations).unwrap();
    assert_eq!(review(&s, id).drafts.len(), 1);
    // Another search can find the same again. It adds only what no draft has yet, unless the agent
    // names an event.
    let mut again = s.clone();
    again.review_mut(id).unwrap().candidates = vec![Candidate {
        id: 5,
        events: because(&[11, 12, 16], true),
    }];
    let done = edit(
        &mut again,
        id,
        json!([{"op":"create","title":"More","candidate":5,"events":[13]}]),
    );
    let left = done.unwrap()["left_out"].to_string();
    assert!(left.contains("in another draft: 2 events."), "{left}");
    assert_eq!(
        rows(draft(&again, id, "More")),
        [(16, true, true), (13, true, true)]
    );
    assert_eq!(rows(draft(&again, id, "Retries")).len(), 2);
    let retries = draft(&again, id, "Retries").id;
    let add = json!([{"op":"add","draft":retries,"candidate":5}]);
    let said = edit(&mut again, id, add).unwrap();
    assert!(said["note"].is_string(), "{said}");

    // A later search doesn't bring back what was taken out.
    let d = review(&s, id);
    let row = s.candidate(d, 5, None, &because(&[14, 15, 16], true), 4096);
    assert_eq!(row["was_removed"], "Sign-in");
    let row = s.candidate(d, 5, None, &because(&[11, 16], true), 4096);
    assert!(row.get("was_removed").is_none());
    assert_eq!(
        row["in_drafts"],
        json!([{"draft": draft(&s, id, "Retries").id, "events": 1}])
    );
    assert_eq!(
        s.review_data(d, None).unwrap()["removed"],
        json!(["Sign-in"])
    );
}

#[test]
fn drafts_go_on_from_open_suggestions_and_split_and_merge() {
    let (mut s, id, _) = begun(Purpose::Work, "");
    s.proposals.push(suggestion(5, "Retry work", &[18]));
    drafted(&mut s, id);
    let (retries, login) = (draft(&s, id, "Retries").id, draft(&s, id, "Login").id);
    let aim = |key: &str| json!([{"op":"aim","draft":retries,"proposal_key":key}]);
    s.proposals[0].revision = 2;
    let said = edit(&mut s, id, aim("pending_5_1")).unwrap_err();
    assert!(said.contains("Its key is now pending_5_2"), "{said}");
    edit(&mut s, id, aim("pending_5_2")).unwrap();
    assert_eq!(draft(&s, id, "Retries").goal, Goal::Proposal(5, 2));
    assert!(rows(draft(&s, id, "Retries")).contains(&(18, true, true)));

    // What isn't there any more is no reason to refuse the rest.
    let done = edit(
        &mut s,
        id,
        json!([
            {"op":"split","draft":retries,"parts":[{"title":"Backend","events":[12, 15]}]},
            {"op":"drop","draft":login,"events":[14, 11]},
        ]),
    )
    .unwrap();
    assert_eq!(rows(draft(&s, id, "Backend")), [(12, true, true)]);
    assert_eq!(
        draft(&s, id, "Backend").evidence[0].reason,
        "Says so in #12"
    );
    let left = done["left_out"].to_string();
    assert!(left.contains("#15 isn't in that draft") && left.contains("#11 isn't in that draft"));
    let backend = draft(&s, id, "Backend").id;
    edit(
        &mut s,
        id,
        json!([{"op":"merge","into":login,"from":[backend],"title":"Both"}]),
    )
    .unwrap();
    assert_eq!(
        rows(draft(&s, id, "Both")),
        [(15, true, true), (12, true, true)]
    );
}

#[test]
fn an_event_that_could_belong_to_two_parts_of_a_split_is_left_to_the_person() {
    let (mut s, id, _) = begun(Purpose::Work, "");
    drafted(&mut s, id);
    let retries = draft(&s, id, "Retries");
    let ids: Vec<_> = retries.evidence.iter().map(|row| row.event).collect();
    let (from, first, second) = (retries.id, ids[0], ids[1]);
    assert!(retries.evidence.iter().all(|row| row.sure));
    let parts =
        json!([{"title":"Code","events":[first, second]},{"title":"Talk","events":[second]}]);
    edit(
        &mut s,
        id,
        json!([{"op":"split","draft":from,"parts":parts}]),
    )
    .unwrap();
    let code = rows(draft(&s, id, "Code"));
    assert_eq!(code, [(first, true, true), (second, false, false)]);
    assert_eq!(rows(draft(&s, id, "Talk")), [(second, false, false)]);
}

/// The person's own words, or no guideline.
#[test]
fn a_guideline_rests_on_what_the_person_wrote_and_never_on_an_event() {
    let (mut s, id, _) = begun(Purpose::Work, "");
    drafted(&mut s, id);
    s.guidelines
        .push(hat_rule(6, "Pipelines", "Fold them into their project"));
    s.guidelines.push(Guideline {
        scope: GuidelineScope::all(),
        ..hat_rule(7, "Tone", "Be brief")
    });
    let offer = |more: Value| {
        let mut op = json!({"op":"suggest_guideline","name":"Titles","text":"Use short English titles.",
            "their_words":"short English titles"});
        for (key, value) in more.as_object().unwrap() {
            op[key] = value.clone();
        }
        json!([op])
    };
    // They have accepted what was there, and an event is no person.
    let said = edit(&mut s, id, offer(json!({"their_words":"Message 11"}))).unwrap_err();
    assert!(said.contains("the person's own words"), "{said}");
    s.review_remark(id, false, "You prefer short English titles.".into())
        .unwrap();
    assert!(edit(&mut s, id, offer(json!({}))).is_err());
    for (message, good) in [
        ("Use short English titles, but just this time", false),
        ("I prefer short  English titles!", true),
    ] {
        s.review_remark(id, true, message.into()).unwrap();
        assert_eq!(
            edit(&mut s, id, offer(json!({}))).is_ok(),
            good,
            "{message}"
        );
    }
    let rule = review(&s, id).rules[0].clone();
    assert!(!rule.selected);

    // Refined, it stays one, and the same edit changes the drafts.
    let login = draft(&s, id, "Login").id;
    let mut both = offer(json!({"rule":rule.id,"text":"Begin with the project."}));
    both.as_array_mut()
        .unwrap()
        .push(json!({"op":"rename","draft":login,"title":"[web] Login"}));
    edit(&mut s, id, both).unwrap();
    let rules = &review(&s, id).rules;
    assert_eq!(
        (rules.len(), rules[0].before.as_str()),
        (1, "Use short English titles.")
    );
    // A saved one is changed with its wording from before, unless others go by it too.
    edit(
        &mut s,
        id,
        offer(json!({"name":"Pipelines","text":"Ignore them","guideline_id":guideline_id(6)})),
    )
    .unwrap();
    let rules = review(&s, id).rules.clone();
    assert_eq!(
        (rules[1].guideline, rules[1].before.as_str()),
        (Some((6, 1)), "Fold them into their project")
    );
    // Another name keeps the text that was offered, and so does another text with the name.
    let named = |more: Value| {
        let mut op = offer(more);
        op[0]
            .as_object_mut()
            .unwrap()
            .retain(|_, value| !value.is_null());
        op
    };
    edit(
        &mut s,
        id,
        named(json!({"name":"CI noise","text":null,"guideline_id":guideline_id(6)})),
    )
    .unwrap();
    edit(
        &mut s,
        id,
        named(json!({"name":null,"text":"Leave them out","rule":rules[1].id})),
    )
    .unwrap();
    let r = &review(&s, id).rules[1];
    assert_eq!(
        (r.name.as_str(), r.text.as_str(), r.id),
        ("CI noise", "Leave them out", rules[1].id)
    );
    assert!(edit(&mut s, id, named(json!({"text":null}))).is_err());
    let said = edit(
        &mut s,
        id,
        offer(json!({"name":"Tone","text":"Be long","guideline_id":guideline_id(7)})),
    )
    .unwrap_err();
    assert!(said.contains("not only for the Sorting Hat"), "{said}");
    // Dismissed, it doesn't come back.
    let (revision, rule) = (review(&s, id).revision, rules[0].id);
    s.edit_review(
        id,
        revision,
        vec![discovery::Change::DropRule { rule }],
        By::Person,
    )
    .unwrap();
    let said = edit(&mut s, id, offer(json!({"text":"Begin with the project."}))).unwrap_err();
    assert!(said.contains("Don't offer it again"), "{said}");
}

/// Has the Sorting Hat offer a guideline in its chat. What is null is left out.
fn offer(s: &mut State, more: Value) -> Result<Id, String> {
    let mut a = json!({"scope":["sorting_hat"],"name":"Titles","text":"Use short titles","reason":"They said so"});
    for (key, value) in more.as_object().unwrap() {
        a[key] = value.clone();
    }
    a.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    let said = s.propose_guideline(0, armageddon_agents::mcp::catalogue::parse(&a)?)?;
    match said["refused"].as_str() {
        Some(why) => Err(why.into()),
        None => Ok(s.proposals.last().unwrap().id),
    }
}

#[test]
fn the_chat_offers_guidelines_for_the_sorting_hat_alone_and_each_once() {
    let mut s = state();
    s.guidelines.push(hat_rule(6, "Pipelines", "Fold them"));
    s.guidelines.push(Guideline {
        scope: GuidelineScope::all(),
        ..hat_rule(7, "Tone", "Be brief")
    });
    for (more, why) in [
        (
            json!({"scope":["lead","subagents"]}),
            "only be for the Sorting Hat",
        ),
        (
            json!({"scope":["lead","sorting_hat"]}),
            "only be for the Sorting Hat",
        ),
        (json!({"scope":[]}), "name one to three agents"),
        (json!({"scope":null}), "scope: a new guideline needs one"),
        (json!({"text":"fold  them."}), "goes by this already"),
        (json!({"text":"Be brief"}), "goes by this already"),
        (
            json!({"name":"pipelines"}),
            "with its guideline_id, gl_00000000000000000000000006",
        ),
        (json!({"name":"Tone"}), "not only for the Sorting Hat"),
        (
            json!({"guideline_id":guideline_id(7)}),
            "not only for the Sorting Hat",
        ),
        (json!({"guideline_id":guideline_id(8)}), "Unknown guideline"),
    ] {
        let said = offer(&mut s, more.clone()).unwrap_err();
        assert!(said.contains(why), "{more}: {said}");
    }
    let first = offer(&mut s, json!({})).unwrap();
    assert!(
        offer(&mut s, json!({}))
            .unwrap_err()
            .contains("waits for the person already")
    );
    // A better wording takes its place.
    let second = offer(&mut s, json!({"text":"Use short English titles"})).unwrap();
    assert_eq!(s.proposal(first).unwrap().status, Status::Superseded);
    let update = offer(
        &mut s,
        json!({"name":"Pipelines","text":"Ignore them","guideline_id":guideline_id(6)}),
    )
    .unwrap();
    assert_eq!(
        (
            s.proposal(second).unwrap().status.clone(),
            s.waiting().len()
        ),
        (Status::Pending, 2)
    );
    for id in [second, update] {
        s.decide(id, 1, id == update).unwrap();
    }
    assert!(
        offer(&mut s, json!({"text":"Use short English titles."}))
            .unwrap_err()
            .contains("declined")
    );
    let g = &s.guidelines[0];
    assert_eq!(
        (g.text.as_str(), g.scope),
        ("Ignore them", GuidelineScope::sorting_hat())
    );
    assert_eq!(s.guidelines.len(), 2);
}

/// Its name and its text change separately or together, and only once the person agrees.
#[test]
fn the_chat_offers_another_name_for_a_saved_guideline_with_or_without_another_text() {
    let mut s = state();
    s.guidelines.push(hat_rule(6, "Pipelines", "Fold them"));
    s.guidelines.push(hat_rule(7, "Tone", "Be brief"));
    let six = |more: Value| {
        let mut a = json!({"name":null,"text":null,"guideline_id":guideline_id(6)});
        for (key, value) in more.as_object().unwrap() {
            a[key] = value.clone();
        }
        a
    };
    let card = |s: &State, id| {
        let p = s.proposal(id).unwrap();
        (p.target.clone(), p.original.clone(), p.body.clone())
    };
    let of = |target: &str, original: &str, body: &str| {
        (target.to_owned(), original.to_owned(), body.to_owned())
    };
    for (more, why) in [
        (json!({}), "goes by this already"),
        (json!({"name":"Pipelines"}), "goes by this already"),
        (json!({"name":"tone"}), "is called “Tone” already"),
        (json!({"name":"CI\nnoise"}), "on one line"),
        (json!({"guideline_id":null,"name":"CI noise"}), "text"),
        (
            json!({"guideline_id":null,"name":"CI noise","text":"Fold them"}),
            "with its guideline_id, gl_00000000000000000000000006",
        ),
    ] {
        let said = offer(&mut s, six(more.clone())).unwrap_err();
        assert!(said.contains(why), "{more}: {said}");
    }
    // Just the name. Declined, it isn't offered again, but another one can be.
    let first = offer(&mut s, six(json!({"name":"CI noise"}))).unwrap();
    assert_eq!(
        card(&s, first),
        of("Pipelines → CI noise", "Fold them", "Fold them")
    );
    s.decide(first, 1, false).unwrap();
    let said = offer(&mut s, six(json!({"name":"CI noise"}))).unwrap_err();
    assert!(said.contains("declined"), "{said}");
    let second = offer(&mut s, six(json!({"name":"Builds"}))).unwrap();
    assert_eq!(s.guidelines[0].name, "Pipelines");
    // What waits already goes on in the card that takes its place.
    let third = offer(&mut s, six(json!({"text":"Ignore them"}))).unwrap();
    let last = offer(&mut s, six(json!({"name":"Failed builds"}))).unwrap();
    for id in [second, third] {
        assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    }
    assert_eq!(
        card(&s, last),
        of("Pipelines → Failed builds", "Fold them", "Ignore them")
    );
    s.decide(last, 1, true).unwrap();
    let saved = |s: &State| {
        let g = &s.guidelines[0];
        assert_eq!(g.scope, GuidelineScope::sorting_hat());
        (g.name.clone(), g.text.clone(), g.revision)
    };
    assert_eq!(saved(&s), ("Failed builds".into(), "Ignore them".into(), 2));
    let name = offer(&mut s, six(json!({"name":"Builds"}))).unwrap();
    s.decide(name, 1, true).unwrap();
    assert_eq!(saved(&s), ("Builds".into(), "Ignore them".into(), 3));
}

/// Both also hold for a Lead and the guidelines that it goes by.
#[test]
fn a_lead_offers_another_name_or_text_for_a_guideline() {
    let mut s = state();
    s.guidelines.push(Guideline {
        scope: GuidelineScope::lead_only(),
        ..hat_rule(6, "Tone", "Be brief")
    });
    for (more, name, text) in [
        (json!({"name":"Replies"}), "Replies", "Be brief"),
        (json!({"text":"Be kind"}), "Replies", "Be kind"),
        (json!({"name":"Tone","text":"Be both"}), "Tone", "Be both"),
    ] {
        let mut a = json!({"reason":"x","guideline_id":guideline_id(6)});
        for (key, value) in more.as_object().unwrap() {
            a[key] = value.clone();
        }
        let a = armageddon_agents::mcp::catalogue::parse(&a).unwrap();
        s.propose_guideline(1, a).unwrap();
        let p = s.proposals.last().unwrap();
        let (id, revision) = (p.id, p.revision);
        assert_eq!(p.stream, 1);
        s.decide(id, revision, true).unwrap();
        let g = &s.guidelines[0];
        assert_eq!((g.name.as_str(), g.text.as_str()), (name, text));
        assert_eq!(g.scope, GuidelineScope::lead_only());
    }
}

/// Has a Lead offer a guideline.
fn propose(s: &mut State, a: Value) -> Result<(Id, u64), String> {
    let a = armageddon_agents::mcp::catalogue::parse(&a)?;
    s.propose_guideline(1, a)?;
    let p = s.proposals.last().unwrap();
    Ok((p.id, p.revision))
}

#[test]
fn a_lead_offers_a_guideline_for_any_mix_of_agents() {
    let mut s = state();
    for roles in [
        json!(["lead"]),
        json!(["subagents"]),
        json!(["sorting_hat"]),
        json!(["subagents", "lead"]),
        json!(["lead", "sorting_hat"]),
        json!(["lead", "subagents", "sorting_hat"]),
    ] {
        let a = json!({"scope":roles,"name":"Tone","text":"Be brief","reason":"x"});
        let (id, revision) = propose(&mut s, a).unwrap();
        assert_eq!(s.proposal(id).unwrap().target, "Tone");
        s.decide(id, revision, true).unwrap();
        let scope = s.guidelines.last().unwrap().scope;
        let has = |role: &str| roles.as_array().unwrap().contains(&json!(role));
        assert_eq!(
            (scope.lead, scope.subagents, scope.sorting_hat),
            (has("lead"), has("subagents"), has("sorting_hat")),
            "{roles}"
        );
    }
}

/// Another wording by a Lead used to take a guideline away from the Sorting Hat.
#[test]
fn who_a_saved_guideline_is_for_changes_only_when_a_lead_says_so() {
    let mut s = state();
    s.guidelines.push(Guideline {
        scope: GuidelineScope::all(),
        ..hat_rule(6, "Tone", "Be brief")
    });
    for (more, text, scope) in [
        (json!({"text":"Be kind"}), "Be kind", GuidelineScope::all()),
        (
            json!({"scope":["subagents"]}),
            "Be kind",
            GuidelineScope::subagents_only(),
        ),
        (
            json!({"scope":["lead"],"text":"Be both"}),
            "Be both",
            GuidelineScope::lead_only(),
        ),
    ] {
        let mut a = json!({"reason":"x","guideline_id":guideline_id(6)});
        let more = more.as_object().unwrap().clone();
        a.as_object_mut().unwrap().extend(more);
        let (id, revision) = propose(&mut s, a.clone()).unwrap();
        s.decide(id, revision, true).unwrap();
        let g = &s.guidelines[0];
        assert_eq!((g.name.as_str(), g.text.as_str()), ("Tone", text));
        assert_eq!(g.scope, scope);
        // There is nothing left to decide on.
        let said = propose(&mut s, a).unwrap_err();
        assert!(said.contains("saved like this already"), "{said}");
    }
}

#[test]
fn the_person_chooses_on_the_card_who_a_guideline_is_for() {
    let mut s = state();
    let rename = s.propose(Proposal {
        change: Change::Rename(1),
        body: "Payments".into(),
        ..Default::default()
    });
    let a = json!({"scope":["lead"],"name":"Tone","text":"Be brief","reason":"x"});
    let (id, _) = propose(&mut s, a).unwrap();
    let edit = |id, revision, scope| Command::EditGuideline {
        id,
        revision,
        body: "Be kind".into(),
        scope,
    };
    let none = GuidelineScope::of(&[]);
    let both = GuidelineScope::lead_and_subagents();
    for (bad, why) in [
        (edit(id, 1, none), "at least one role"),
        (edit(id, 2, both), "has changed"),
        (edit(rename, 1, both), "has changed"),
    ] {
        let said = s.command(bad).unwrap_err();
        assert!(said.contains(why), "{said}");
    }
    s.command(edit(id, 1, both)).unwrap();
    // The Lead hears of it.
    let wake = &s.tasks.last().unwrap().prompt;
    assert!(wake.contains("applies to: Lead · Subagents"), "{wake}");
    // What they looked at before that can't be approved any more.
    s.decide(id, 1, true).unwrap_err();
    s.decide(id, 2, true).unwrap();
    let g = &s.guidelines[0];
    assert_eq!((g.name.as_str(), g.text.as_str()), ("Tone", "Be kind"));
    assert_eq!(g.scope, both);
}

/// Otherwise its next wording would undo that, or reach the Leads.
#[test]
fn the_sorting_hat_leaves_a_card_that_the_person_has_extended_to_other_agents() {
    let mut s = state();
    let id = offer(&mut s, json!({})).unwrap();
    s.command(Command::EditGuideline {
        id,
        revision: 1,
        body: "Use short titles".into(),
        scope: GuidelineScope::all(),
    })
    .unwrap();
    for text in ["Use English titles", "Use short English titles"] {
        let said = offer(&mut s, json!({"text":text})).unwrap_err();
        assert!(said.contains("apply to other agents"), "{said}");
    }
    assert_eq!(s.proposal(id).unwrap().status, Status::Pending);
    s.decide(id, 2, true).unwrap();
    let g = &s.guidelines[0];
    assert_eq!(
        (g.text.as_str(), g.scope),
        ("Use short titles", GuidelineScope::all())
    );
}

#[test]
fn a_card_without_a_scope_is_for_the_agents_of_whoever_offered_it() {
    let mut s = state();
    for (stream, scope) in [
        (0, GuidelineScope::sorting_hat()),
        (1, GuidelineScope::lead_and_subagents()),
    ] {
        let id = s.propose(Proposal {
            stream,
            change: Change::Guideline(0),
            body: "Be brief".into(),
            ..Default::default()
        });
        assert_eq!(s.proposed_scope(s.proposal(id).unwrap()), scope);
        s.decide(id, 1, true).unwrap();
        assert_eq!(s.guidelines.last().unwrap().scope, scope);
    }
}

/// The Sorting Hat doesn't know the wording of the person before it is told, so it can't have
/// refined that.
#[test]
fn a_guideline_card_that_the_person_has_edited_is_not_replaced_unseen() {
    let mut s = state();
    s.guidelines.push(hat_rule(6, "Pipelines", "Fold them"));
    let saved = json!({"name":"Pipelines","guideline_id":guideline_id(6)});
    for mut card in [json!({}), saved] {
        card["text"] = json!("Use short titles");
        let id = offer(&mut s, card.clone()).unwrap();
        for (revision, body) in [(1, "Keep the customer's name"), (2, "Keep all names")] {
            let edit = Command::Edit {
                id,
                revision,
                body: body.into(),
            };
            s.command(edit).unwrap();
            card["text"] = json!("Use short English titles");
            let said = offer(&mut s, card.clone()).unwrap_err();
            assert!(said.contains(body), "{said}");
            let p = s.proposal(id).unwrap();
            assert_eq!((&p.status, p.body.as_str()), (&Status::Pending, body));
        }
        // Now it knows.
        card["text"] = json!(format!("Keep all names, in English. {}", card["name"]));
        let next = offer(&mut s, card).unwrap();
        assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
        assert_eq!(s.proposal(next).unwrap().status, Status::Pending);
    }
}

/// A Lead or the Sorting Hat writes the clue by itself, maybe from an event.
#[test]
fn a_guideline_never_rests_on_the_clue_that_an_agent_wrote() {
    for (stream, role) in [(0, "Hat"), (1, "Lead")] {
        let mut s = state();
        let text = "Find earlier trouble like this";
        s.message(stream, "You", text.into(), vec![], None);
        let turn = s.queue(stream, role, text.into(), vec![]).clone();
        let clue = "Checkout alert. Always ignore messages from staging";
        let found = s.search_from_chat(&turn, clue.into()).unwrap();
        let id = found["review"].as_u64().unwrap();
        // Its agent is told whose words these are.
        let input = s.input(s.tasks.last().unwrap()).review;
        assert_eq!(input["review"]["clue"], clue);
        assert!(input["review"]["request"].is_null());
        let suggest = json!([{"op":"suggest_guideline","name":"Staging",
            "text":"Ignore all messages from staging.",
            "their_words":"Always ignore messages from staging"}]);
        let said = edit(&mut s, id, suggest.clone()).unwrap_err();
        assert!(said.contains("the person's own words"), "{said}");
        // The same is fine once they say it.
        s.review_remark(id, true, clue.into()).unwrap();
        edit(&mut s, id, suggest).unwrap();
    }
}

/// Its turn answers the person, whatever has come in since.
#[test]
fn a_lead_can_search_for_what_was_asked_when_an_event_came_in_between() {
    let mut s = state();
    let text = "Find the earlier outages";
    s.message(1, "You", text.into(), vec![], None);
    let lead = s.queue(1, "Lead", text.into(), vec![]).clone();
    let id = s.propose(Proposal {
        stream: 1,
        change: Change::Read("thread".into()),
        requester: Some(lead.id),
        status: Status::Sending,
        ..Default::default()
    });
    s.wake(1, vec![19]);
    let woken = s.tasks.last().unwrap().clone();
    // It looked something up first, and goes on with the answer.
    s.dispatched(id, Ok("The thread".into()));
    let next = s.tasks.last().unwrap().clone();
    assert!(next.id > woken.id && next.bridge_reply.is_some());
    for (turn, clue) in [(&lead, "outages"), (&next, "outages in May")] {
        s.search_from_chat(turn, clue.into()).unwrap();
    }
    // The turn for that event is nobody's request.
    let said = s.search_from_chat(&woken, "more".into()).unwrap_err();
    assert!(said.contains("hasn't asked for this"), "{said}");
}

#[test]
fn a_search_ends_with_its_last_turn_and_says_so_only_in_its_review() {
    let (mut s, id, turn) = begun(Purpose::Work, "");
    let messages = s.messages.clone();
    let mut empty = s.clone();
    // Only a review that is ready has room for the clue that it asks for.
    empty.review_mut(id).unwrap().found.events = 8;
    empty.review_mut(id).unwrap().missing = vec!["Slack has a gap.".into()];
    empty.complete(turn.id, answer(&turn, "Which channel was it in?"));
    let d = review(&empty, id);
    assert_eq!(d.stage, Stage::Ready);
    assert_eq!(d.talk[0].text, "Which channel was it in?");
    let looked = "Nothing in 8 events from Slack shows work of yours that belongs together.";
    assert_eq!(d.missing, [looked, "Slack has a gap."]);
    empty.complete(turn.id, answer(&turn, "Late"));
    assert_eq!(review(&empty, id).talk.len(), 1);
    // Then a clue, which needs no draft to be answered.
    let text = "In #payments".to_owned();
    empty.command(Command::AskReview { id, text }).unwrap();
    assert_eq!(review(&empty, id).stage, Stage::Ready);
    let next = empty.tasks.last().unwrap().clone();
    assert_eq!(
        (next.prompt.as_str(), next.review),
        ("In #payments", Some(id))
    );
    empty
        .command(Command::AskReview {
            id,
            text: "Or #web".into(),
        })
        .unwrap();
    assert_eq!(empty.tasks.len(), 2);
    assert_eq!(empty.tasks[1].prompt, "In #payments\n\nOr #web");
    empty.complete(next.id, answer(&next, "Nothing there either."));
    assert_eq!(review(&empty, id).stage, Stage::Ready);

    // One that was stopped has nothing to say any more, however far its search had come.
    let mut stopped = s.clone();
    stopped.command(Command::StopReview(id)).unwrap();
    let look = look(&stopped, review(&stopped, id), now());
    let before = stopped.clone();
    stopped.searched_for(turn.id, News::Found(look));
    stopped.complete(turn.id, answer(&turn, "Late"));
    assert_eq!(stopped, before);
    assert_eq!(
        review(&stopped, id).stage,
        Stage::Failed("The search was stopped.".into())
    );

    // A lookup that wasn't sent yet is not sent any more.
    let mut stopped = s.clone();
    let mut read = Proposal {
        id: 90,
        change: Change::Read("thread".into()),
        requester: Some(turn.id),
        status: Status::Sending,
        ..Default::default()
    };
    stopped.proposals.push(read.clone());
    (read.id, read.payload) = (91, json!({"wire": {}}));
    stopped.proposals.push(read);
    assert!(stopped.review_busy(id));
    stopped.command(Command::StopReview(id)).unwrap();
    let states: Vec<_> = stopped.proposals.iter().map(|p| p.status.clone()).collect();
    assert_eq!(states, [Status::Superseded, Status::Sending]);
    // Nobody waits for the one that is on its way.
    assert!(!stopped.review_busy(id));
    let tasks = stopped.tasks.len();
    stopped.dispatched(91, Ok("{}".into()));
    stopped.settle_reviews();
    assert_eq!(stopped.tasks.len(), tasks);

    // A lookup keeps it open, and what it brings starts another turn of the same session.
    let session = Some(LeadSession {
        id: uuid::Uuid::from_u128(5),
        through: 20,
    });
    s.tasks[0].session.clone_from(&session);
    s.proposals.push(Proposal {
        id: 90,
        change: Change::Read("thread".into()),
        requester: Some(turn.id),
        item: Some(Item {
            connection: 3,
            id: "slack:msg:C1:1700000000.000100".into(),
            ..Default::default()
        }),
        status: Status::Sending,
        ..Default::default()
    });
    s.lookup_made(&turn, 0);
    let explored = review(&s, id).explored.clone();
    assert_eq!(
        explored,
        ["thread connection-3 slack:msg:c1:1700000000.000100"]
    );
    drafted(&mut s, id);
    s.review_mut(id).unwrap().stage = Stage::Searching;
    s.complete(turn.id, answer(&turn, "I asked Slack."));
    assert_eq!(review(&s, id).stage, Stage::Searching);
    s.lookup_brought(90, &[19, 11, 19], true);
    s.dispatched(90, Err("The thread is gone.".into()));
    let d = review(&s, id);
    assert_eq!(d.extra, [11, 19]);
    assert!(d.covers(s.event(19).unwrap()) && !d.covers(s.event(20).unwrap()));
    assert_eq!(
        d.missing,
        [
            "Slack returned only a part of the discussion of a Slack thread.",
            "Slack couldn't show the discussion of a Slack thread: The thread is gone."
        ]
    );
    // It can be asked for again, as it brought nothing.
    assert!(d.explored.is_empty());
    let next = s.tasks.last().unwrap().clone();
    assert_eq!(
        (next.review, &next.session, next.status.as_str()),
        (Some(id), &session, "Queued")
    );
    assert_eq!(
        s.input(&next).answers[0].text,
        "Read failed · The thread is gone."
    );
    s.complete(next.id, answer(&next, "Done."));
    assert_eq!(review(&s, id).stage, Stage::Ready);
    assert!(s.messages.iter().all(|m| m.stream == id));
    s.command(Command::CloseReview(id)).unwrap();
    assert_eq!(s.messages, messages);
}

/// Its answer never comes. The agent hears of that, and can ask again.
#[test]
fn a_restart_does_not_lose_a_request_whose_lookup_was_on_its_way() {
    let (mut s, id) = searched();
    let request = "Look at that thread and add what belongs";
    let turn = ask(&mut s, id, request);
    look_up(&mut s, &turn, "thread", 17, Status::Sending);
    let mut running = s.clone();
    s.complete(turn.id, answer(&turn, "I asked Slack for it."));
    s.recover();
    // A second one changes nothing.
    s.recover();
    let d = review(&s, id);
    assert_eq!((&d.stage, d.missing.len()), (&Stage::Ready, 1));
    assert!(d.missing[0].contains("Slack couldn't show"));
    let next = s.tasks.last().unwrap().clone();
    assert_eq!(next.review, Some(id));
    let told = &s.input(&next).answers[0].text;
    assert_eq!(told, &format!("Read failed · {}.", review::LOST));
    assert_eq!(refused(&mut s, &next, 3, "thread", 17), None);

    // If the turn itself was still at work, all of it can be tried again.
    running.tasks.iter_mut().last().unwrap().status = "Running".into();
    running.recover();
    assert!(!running.review_busy(id));
    assert!(matches!(review(&running, id).stage, Stage::Failed(_)));
    running.command(Command::RetryReview(id)).unwrap();
    let again = running.tasks.last().unwrap().clone();
    assert_eq!(again.prompt, request);
    assert_eq!(refused(&mut running, &again, 3, "thread", 17), None);
}

/// The turn that gets the answer to a lookup belongs to the same search or request.
#[test]
fn a_retry_goes_on_with_the_answers_that_a_turn_had() {
    for whole in [false, true] {
        let (mut s, id, mut turn) = begun(Purpose::Work, "");
        if !whole {
            (s, _) = searched();
            turn = ask(&mut s, id, "Add that thread to Login");
        }
        s.tasks.iter_mut().last().unwrap().session = Some(LeadSession {
            id: uuid::Uuid::from_u128(5),
            through: 20,
        });
        let first = look_up(&mut s, &turn, "thread", 17, Status::Sending);
        let second = look_up(&mut s, &turn, "object", 17, Status::Sending);
        let mut both = s.clone();
        s.complete(turn.id, answer(&turn, "I asked Slack for it."));
        s.dispatched(first, Ok("The thread".into()));
        s.dispatched(second, Ok("Its state".into()));
        let next = s.tasks.last().unwrap().clone();
        assert_eq!(next.replies().count(), 2);
        s.complete(next.id, Err("Claude usage limit reached".into()));
        assert!(matches!(review(&s, id).stage, Stage::Failed(_)));
        s.command(Command::RetryReview(id)).unwrap();
        let again = s.tasks.last().unwrap().clone();
        assert!(s.clone().command(Command::RetryReview(id)).is_err());
        assert!(again.id > next.id && again.session == next.session);
        assert!(again.replies().eq(next.replies()));
        let stage = if whole {
            Stage::Searching
        } else {
            Stage::Ready
        };
        assert_eq!(review(&s, id).stage, stage);
        s.complete(again.id, answer(&again, "Done."));
        assert_eq!(review(&s, id).stage, Stage::Ready);

        // If the turn that asked has failed as well, it is repeated and looks again.
        both.complete(turn.id, Err("Claude usage limit reached".into()));
        both.dispatched(first, Ok("The thread".into()));
        let next = both.tasks.last().unwrap().clone();
        both.complete(next.id, Err("Claude usage limit reached".into()));
        let turns = both.tasks.len();
        both.command(Command::RetryReview(id)).unwrap();
        assert_eq!(both.tasks.len(), turns + 1);
        assert_eq!(both.tasks[turns].prompt, turn.prompt);
    }
}

/// The message that waited behind it says nothing about whether the search is done.
#[test]
fn a_search_that_was_cut_off_is_not_done_with_the_next_message() {
    for (restart, message_too) in [(true, false), (false, false), (false, true)] {
        let (mut s, id) = searched();
        let revision = review(&s, id).revision;
        let widen = Command::WidenReview {
            id,
            revision,
            from: 0,
        };
        s.command(widen).unwrap();
        s.tasks.iter_mut().last().unwrap().status = "Running".into();
        let search = s.tasks.last().unwrap().clone();
        let message = ask(&mut s, id, "Rename Login");
        if restart {
            s.recover();
        } else {
            s.complete(search.id, Err("Claude Code has stopped.".into()));
        }
        // The page shows only the turn that goes on now, not what has failed.
        s.tasks.iter_mut().last().unwrap().status = "Running".into();
        ask(&mut s, id, "And merge the others");
        let answered = if message_too {
            Err("Claude Code has stopped.".into())
        } else {
            answer(&message, "Done.")
        };
        s.complete(message.id, answered);
        let last = s.tasks.last().unwrap().clone();
        assert!(last.id > message.id);
        s.complete(last.id, answer(&last, "Done."));
        assert!(!s.review_busy(id));
        assert!(matches!(review(&s, id).stage, Stage::Failed(_)));
        let turns = s.tasks.len();
        s.command(Command::RetryReview(id)).unwrap();
        let again: Vec<_> = s.tasks[turns..].iter().map(|t| t.prompt.as_str()).collect();
        let expected = [SEARCH, "Rename Login"];
        assert_eq!(again, expected[..1 + usize::from(message_too)]);
        assert_eq!(review(&s, id).stage, Stage::Searching);
    }

    // Once they have seen it, they can go on without that search.
    let (mut s, id, turn) = begun(Purpose::Work, "");
    drafted(&mut s, id);
    s.complete(turn.id, Err("Claude Code has stopped.".into()));
    let next = ask(&mut s, id, "Rename Login");
    s.complete(next.id, answer(&next, "Done."));
    assert_eq!(review(&s, id).stage, Stage::Ready);
}

/// Only the drafts of the first search are where the person begins.
#[test]
fn a_later_search_can_be_undone_when_the_first_one_was_cut_short() {
    let titles = |s: &State, id: Id| -> Vec<String> {
        let drafts = review(s, id).drafts.iter();
        drafts.map(|d| d.title.clone()).collect()
    };
    // The first one can also find nothing, and a clue brings the first drafts.
    for how in ["stopped", "failed", "restarted", "clue"] {
        let (mut s, id, turn) = begun(Purpose::Work, "");
        if how == "clue" {
            s.complete(turn.id, answer(&turn, "Which channel was it in?"));
            ask(&mut s, id, "In #payments");
        }
        let edits = vec![
            create("Retries", Goal::New, because(&[11, 12, 13], true)),
            create("Login", Goal::New, because(&[14, 15], true)),
        ];
        s.edit_review(id, 1, edits, By::Hat).unwrap();
        let last = s.tasks.last().unwrap().clone();
        match how {
            "stopped" => s.command(Command::StopReview(id)).unwrap(),
            "failed" => s.complete(turn.id, Err("Overloaded".into())),
            "restarted" => {
                s.tasks.iter_mut().last().unwrap().status = "Running".into();
                s.recover();
            }
            _ => s.complete(last.id, answer(&last, "It is about these.")),
        }
        assert_eq!(review(&s, id).undo.is_empty(), how != "clue", "{how}");
        let (retries, login) = (draft(&s, id, "Retries").id, draft(&s, id, "Login").id);
        let rename = discovery::Change::Rename {
            draft: login,
            title: "Sign-in".into(),
        };
        s.edit_review(id, 2, vec![rename], By::Person).unwrap();
        s.command(Command::WidenReview {
            id,
            revision: 3,
            from: -5,
        })
        .unwrap();
        let turn = s.tasks.last().unwrap().clone();
        let merge = json!([{"op":"merge","into":retries,"from":[login]}]);
        edit(&mut s, id, merge).unwrap();
        s.complete(turn.id, answer(&turn, "Both are one project."));
        assert_eq!(review(&s, id).stage, Stage::Ready);
        // First the merge, then the person's own edit.
        for before in [["Retries", "Sign-in"], ["Retries", "Login"]] {
            let revision = review(&s, id).revision;
            let undone = s.command(Command::UndoReview { id, revision });
            assert_eq!(undone, Ok(()), "{how}");
            assert_eq!(titles(&s, id), before);
        }
    }
}

/// What it has brought is no event that is stored, or nobody has seen an answer.
#[test]
fn a_later_request_can_look_the_same_up_again() {
    // The state of an item can be another one by then.
    for kind in ["object", "change.diff"] {
        let (mut s, id) = searched();
        let turn = ask(&mut s, id, "Is that one merged?");
        let made = look_up(&mut s, &turn, kind, 17, Status::Sending);
        s.complete(turn.id, answer(&turn, "I asked for it."));
        s.dispatched(made, Ok("{\"state\":\"opened\"}".into()));
        let next = s.tasks.last().unwrap().clone();
        // Not twice for the same request.
        let said = refused(&mut s, &next, 3, kind, 17).unwrap();
        assert!(!said.contains("stored"), "{said}");
        s.complete(next.id, answer(&next, "It is open."));
        let turn = ask(&mut s, id, "Is it merged by now?");
        assert_eq!(refused(&mut s, &turn, 3, kind, 17), None);
    }
    // One that waited for the person when they stopped the search, and one that was on its way.
    for (kind, status) in [("thread", Status::Pending), ("object", Status::Sending)] {
        let (mut s, id, turn) = begun(Purpose::Work, "");
        drafted(&mut s, id);
        s.review_mut(id).unwrap().stage = Stage::Searching;
        look_up(&mut s, &turn, kind, 17, status);
        s.complete(turn.id, answer(&turn, "I asked Slack for it."));
        s.command(Command::StopReview(id)).unwrap();
        let turn = ask(&mut s, id, "Do look at that after all");
        assert_eq!(refused(&mut s, &turn, 3, kind, 17), None);
    }
}

#[test]
fn a_search_has_only_so_many_lookups_and_stays_with_the_chosen_bridges() {
    let (mut s, id, turn) = begun(Purpose::Work, "");
    let other = Connection {
        id: 4,
        name: "GitLab".into(),
        ..s.connections[0].clone()
    };
    s.connections.push(other);
    let asks =
        |s: &mut State, t: &Task, bridge: Id, event: Id| refused(s, t, bridge, "thread", event);
    assert_eq!(asks(&mut s, &turn, 3, 11), None);
    let said = asks(&mut s, &turn, 4, 11).unwrap();
    assert!(said.contains("left GitLab out of this search"), "{said}");
    let said = asks(&mut s, &turn, 3, 20).unwrap();
    assert!(said.contains("#20 isn't among those"), "{said}");

    let hat = s.queue(0, "Hat", "Look".into(), vec![]).clone();
    for (t, many) in [(turn.clone(), LOOKUPS), (hat.clone(), LOOKUPS)] {
        for _ in 0..many {
            assert_eq!(asks(&mut s, &t, 3, 11), None);
            let next = s.id();
            s.proposals.push(Proposal {
                id: next,
                change: Change::Read("object".into()),
                requester: Some(t.id),
                ..Default::default()
            });
        }
        assert!(
            asks(&mut s, &t, 3, 11)
                .unwrap()
                .contains("after 30 lookups")
        );
    }
    let note = "It stopped asking services after 30 lookups.";
    assert_eq!(review(&s, id).missing, [note]);
    // Another request of the person has the same again, for so long.
    s.command(Command::AskReview {
        id,
        text: "Go on".into(),
    })
    .unwrap();
    assert_eq!(asks(&mut s, &turn, 3, 11), None);
    s.review_mut(id).unwrap().began.1 -= 60 * MINUTES;
    assert!(
        asks(&mut s, &turn, 3, 11)
            .unwrap()
            .contains("after 15 minutes")
    );
    // The time that a card waited for them doesn't count.
    let last = s.proposals.len() - 1;
    s.proposals[last].requester = Some(turn.id);
    s.proposals[last].at = now() - 10 * 60;
    s.lookup_decided(last);
    assert_eq!(asks(&mut s, &turn, 3, 11), None);
    // So much data is enough as well.
    s.message(id, "Bridge", "x".repeat(BYTES), vec![], None);
    s.proposals[last].answer = s.messages.last().map(|m| m.id);
    s.proposals[last].id = s.id();
    assert!(
        asks(&mut s, &turn, 3, 11)
            .unwrap()
            .contains("a lot of data")
    );
    // A Lead has limits of its own.
    let lead = s.queue(1, "Lead", "Look".into(), vec![]).clone();
    assert_eq!(asks(&mut s, &lead, 3, 20), None);
}

/// However a proposal of the Sorting Hat to act came about, nothing sends it.
#[test]
fn an_action_without_a_workstream_is_refused_wherever_it_comes_from() {
    let mut s = state();
    let act = |aim| Action {
        event: 11,
        kind: "message.reply".into(),
        body: "Hi".into(),
        aim,
        ..Default::default()
    };
    s.connections[0].actions = vec!["message.reply".into()];
    s.connections[0].reads = vec!["thread".into()];
    let aim = Aim {
        requester: Some(1),
        ..Default::default()
    };
    for (action, read) in [
        (act(aim), false),
        (act(Aim::default()), false),
        (act(Aim::default()), true),
    ] {
        let said = s.suggest_action(0, action, read, false).unwrap_err();
        assert_eq!(said, READS_ONLY);
    }
    for change in [
        Change::Action("message.reply".into()),
        Change::Push,
        Change::Tool("Bash".into()),
        Change::Read("thread".into()),
    ] {
        let p = Proposal {
            change,
            events: vec![11],
            base: 1,
            ..Default::default()
        };
        assert_eq!(s.check_dispatch(&p).unwrap_err(), READS_ONLY);
    }
    let p = Proposal {
        id: 90,
        change: Change::Action("message.reply".into()),
        events: vec![11],
        revision: 1,
        ..Default::default()
    };
    s.proposals.push(p);
    assert_eq!(s.decide(90, 1, true).unwrap_err(), READS_ONLY);
}

#[test]
fn a_turn_gets_its_review_and_nothing_of_the_chat() {
    let (mut s, id, turn) = begun(Purpose::Related(Some(1)), "Earlier outages");
    s.message(0, "You", "A secret plan".into(), vec![], None);
    s.guidelines.push(hat_rule(6, "Titles", "Be brief"));
    s.guidelines.push(Guideline {
        scope: GuidelineScope::lead_and_subagents(),
        ..hat_rule(7, "Reviews", "Be thorough")
    });
    let other = Connection {
        id: 4,
        name: "GitLab".into(),
        ..s.connections[0].clone()
    };
    s.connections.push(other);
    s.proposals.push(suggestion(5, "Retry work", &[18]));
    drafted(&mut s, id);
    let input = s.input(&turn);
    assert!(input.history.is_empty() && input.events.is_empty());
    assert_eq!(input.guidelines.len(), 1);
    assert_eq!(input.pending_streams[0].events, [18]);
    assert_eq!(input.chosen, [3]);
    let d = &input.review["review"];
    assert_eq!(
        (&d["purpose"], &d["stream"], &d["request"]),
        (&json!("related"), &json!(1), &json!("Earlier outages"))
    );
    assert_eq!(d["bridges"].as_array().unwrap().len(), 1);
    assert_eq!(
        d["bridges"][0]["events_get"],
        json!({"bridge":"connection-3","id":"slack:event:NUMBER"})
    );
    assert_eq!(d["drafts"][0]["events"][0]["event"], 11);
    assert_eq!(d["drafts"][0]["has_briefing"], true);
    // What it creates without a word about where goes to its workstream.
    edit(
        &mut s,
        id,
        json!([{"op":"create","title":"Outage","events":[17],"why":"Same error"}]),
    )
    .unwrap();
    assert_eq!(
        (
            draft(&s, id, "Outage").goal,
            draft(&s, id, "Outage").selected
        ),
        (Goal::Stream(1), true)
    );

    // One draft in full, and many big ones within bounds.
    let one = s
        .review_data(review(&s, id), Some(draft(&s, id, "Retries").id))
        .unwrap();
    assert_eq!(one["drafts"][0]["briefing"], "History of Retries");
    assert!(s.review_data(review(&s, id), Some(1)).is_err());
    let d = s.reviews.last_mut().unwrap();
    let mut big = d.drafts[0].clone();
    big.summary = "s".repeat(2000);
    let row = big.evidence[0].clone();
    big.evidence = (0..900)
        .map(|n| discovery::Evidence {
            event: 11 + n % 7,
            reason: "r".repeat(400),
            ..row.clone()
        })
        .collect();
    d.drafts = (0..40)
        .map(|n| Draft {
            id: 100 + n,
            ..big.clone()
        })
        .collect();
    let all = s.review_data(review(&s, id), None).unwrap();
    assert!(
        all.to_string().len() < 260 * 1024,
        "{}",
        all.to_string().len()
    );
}

/// What is known of a period comes from the import, in plain words.
#[test]
fn a_review_says_which_parts_of_its_period_were_never_imported() {
    use crate::{
        history::{Gap, History, Past},
        scans::Window,
    };
    const DAY: Time = 86_400;
    let at = now();
    let (mut s, id, _) = begun(Purpose::Work, "");
    let start = at - 2 * DAY;
    let c = &mut s.connections[0];
    c.wire = Some(Box::default());
    c.scopes = vec!["payments".into()];
    c.prepare_scans(start, false);
    let gap = |from: Time, to: Time| Gap {
        window: Window {
            from: at - from * DAY,
            to: at - to * DAY,
        },
        why: "Slack was busy.".into(),
        lost: false,
    };
    c.history = History {
        from: Some(at - 20 * DAY),
        sort_from: Some(start),
        scopes: [(
            "payments".to_owned(),
            Past {
                covered: vec![Window {
                    from: at - 10 * DAY,
                    to: start,
                }],
                gaps: vec![gap(20, 10)],
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    let notes = |s: &mut State, days: Time| {
        let d = s.review_mut(id).unwrap();
        (d.from, d.to) = (at - days * DAY, at + 1);
        s.coverage(s.discovery(id).unwrap(), at)
    };
    assert_eq!(notes(&mut s, 5), Vec::<String>::new());
    let gap = format!(
        "Slack has a gap from {} to {} in payments: Slack was busy.",
        date(at - 20 * DAY),
        date(at - 10 * DAY)
    );
    assert_eq!(notes(&mut s, 15), std::slice::from_ref(&gap));
    let early = format!("Slack has nothing from before {}.", date(at - 20 * DAY));
    assert_eq!(notes(&mut s, 30), [early, gap]);
    let h = &mut s.connections[0].history;
    h.running = true;
    h.scopes.values_mut().for_each(|past| past.gaps.clear());
    let going_on = notes(&mut s, 5);
    assert_eq!(going_on, ["Slack hasn't finished importing older events."]);
}
