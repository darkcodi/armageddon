//! What follows a draft that was outdated, refused or withdrawn. Its replacement waits for the
//! person at any permission, whichever turn makes it, until they have decided about one.
use super::gitlab::{DANA, Lab, NEXT, asked};
use super::policy::{elapse, permit};
use super::*;
use std::collections::BTreeMap;

/// GitLab refuses a comment, because Sam has pushed since the last scan. Only what is newer than
/// the connection gets sorted.
fn refused(level: Policy) -> (Rig, Arc<Mutex<Lab>>, Id, Id) {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", level);
    lab.lock().unwrap().push(0, NEXT);
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    if level != Policy::Always {
        elapse(&mut rig, first);
    }
    assert_eq!(rig.sent(first), Status::Superseded);
    assert_eq!(rig.card(first).note, "The merge request has new commits.");
    (rig, lab, asked, first)
}

/// The Sorting Hat links the events to the workstream. Returns the turn that this starts.
pub(super) fn sorted(rig: &mut Rig, events: &[Id]) -> Id {
    let stream = rig.stream;
    let sorted = rig.app.change(|s| {
        let task = s.queue(0, "Sort", String::new(), events.into()).clone();
        let rows = events.iter().map(|&event| Routing {
            event,
            event_revision: s.event(event).unwrap().revision,
            links: vec![stream],
            ..Default::default()
        });
        let rows = rows.collect();
        s.apply_routing(&task, rows)
    });
    assert!(sorted, "{}", rig.app.state.notice);
    for &id in events {
        assert_eq!(rig.app.state.event(id).unwrap().links, [stream]);
    }
    newest(rig, "Lead").id
}

pub(super) fn newest(rig: &Rig, role: &str) -> Task {
    let tasks = rig.app.state.tasks.iter();
    tasks.rev().find(|t| t.role == role).unwrap().clone()
}

/// The event of !119 itself. The workstream has it.
fn elsewhere(rig: &mut Rig) -> Id {
    let events = &rig.app.state.events;
    let other = events
        .iter()
        .find(|e| e.data.key == "gitlab:mr:pay/api!119");
    let other = other.unwrap().id;
    rig.link(&[other]);
    other
}

pub(super) fn finish(
    rig: &mut Rig,
    id: Id,
    output: AgentOutput,
    allowed: BTreeMap<Id, Vec<String>>,
) {
    assert!(rig.app.change(|s| {
        let turn = agents::Turn {
            output,
            patch: None,
            allowed,
        };
        s.complete(id, Ok(turn));
        Ok(())
    }));
    let done = rig.app.state.tasks.iter().find(|t| t.id == id).unwrap();
    assert_eq!(done.status, "Completed", "{}", done.result);
}

/// A Lead that works on selected files has no tools. It proposes the action with its answer.
pub(super) fn reply(rig: &mut Rig, turn: Turn, kind: &str, body: &str, event: Id) -> Id {
    let before = rig.app.state.proposals.len();
    let output = AgentOutput {
        text: "I have looked at it.".into(),
        actions: vec![Action {
            event,
            kind: kind.into(),
            body: body.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    finish(rig, turn.task.id, output, turn.input.capabilities);
    assert_eq!(rig.app.state.proposals.len(), before + 1);
    rig.app.state.proposals.last().unwrap().id
}

/// This turn doesn't know yet why the last draft was outdated, and hears it when it proposes one.
fn hears(rig: &mut Rig, turn: &Turn, events: &[Id]) {
    let call = rig.action("change.comment", "Looks fine to me", events);
    let said = rig.refused(turn, call);
    assert!(
        said.contains("The merge request has new commits."),
        "{said}"
    );
}

/// An action that this turn proposes waits, and nothing goes out.
fn waits(rig: &mut Rig, turn: &Turn, kind: &str, events: &[Id]) -> Id {
    let before = rig.app.state.proposals.len();
    let card = rig.propose(turn, kind, &format!("Fine by now {before}"), events);
    assert_eq!(rig.status(card), Status::Pending);
    rig.app.tick();
    assert_eq!(rig.status(card), Status::Pending);
    card
}

#[test]
fn the_turn_for_the_commits_that_gitlab_refused_for_is_a_review() {
    for level in [Policy::Always, Policy::Countdown(60)] {
        for by_hand in [false, true] {
            let (mut rig, lab, asked, first) = refused(level);
            let second = rig.review("change.comment", "Still looks fine", &[asked]);
            assert_eq!(rig.status(second), Status::Pending);
            rig.scan();
            let commit = rig.event("change.updated", "New commits");
            let wake = if by_hand {
                rig.link(&[commit]);
                newest(&rig, "Lead").id
            } else {
                sorted(&mut rig, &[commit])
            };
            let turn = rig.start(wake);
            assert_eq!(turn.task.events, [commit]);
            assert_eq!(turn.task.recheck, [first]);
            assert!(turn.input.proposals.iter().any(|p| p.id == first));
            waits(&mut rig, &turn, "change.comment", &[commit]);
            assert!(lab.lock().unwrap().writes.is_empty());
        }
    }
}

#[test]
fn the_turn_for_the_status_that_jira_refused_for_is_a_review() {
    let (mut rig, board, asked) = jira::asked();
    permit(&mut rig, "ticket.comment", Policy::Always);
    let done = json!({"name": "Done"});
    board.lock().unwrap().change("sam", "status", done, "Done");
    let first = rig.lead("ticket.comment", "On it", &[asked]);
    assert_eq!(rig.sent(first), Status::Superseded);
    assert_eq!(rig.card(first).note, "The status is now Done.");
    rig.scan();
    let moved = rig.event("ticket.transitioned", "Done");
    rig.link(&[moved]);
    let turn = rig.start(newest(&rig, "Lead").id);
    assert_eq!(turn.task.recheck, [first]);
    waits(&mut rig, &turn, "ticket.comment", &[moved]);
    assert!(board.lock().unwrap().writes.is_empty());
}

/// Dana writes again before the commit is sorted.
#[test]
fn so_is_any_other_turn_for_that_merge_request() {
    let (mut rig, lab, _, first) = refused(Policy::Always);
    lab.lock().unwrap().note(DANA, 0, "Any news?");
    rig.scan();
    let news = rig.event("change.commented", "Any news");
    let wake = sorted(&mut rig, &[news]);
    let turn = rig.start(wake);
    assert_eq!(turn.task.recheck, [first]);
    waits(&mut rig, &turn, "change.comment", &[news]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// The refused comment is for !119, and cites !118 with the new commits.
#[test]
fn the_turn_for_a_cited_merge_request_is_a_review() {
    let (mut rig, lab, asked) = asked();
    let other = elsewhere(&mut rig);
    permit(&mut rig, "change.comment", Policy::Always);
    lab.lock().unwrap().push(0, NEXT);
    let first = rig.lead("change.comment", "See !118", &[other, asked]);
    assert_eq!(rig.sent(first), Status::Superseded);
    let note = &rig.card(first).note;
    assert_eq!(note, "A merge request it cites has new commits.");
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    let wake = sorted(&mut rig, &[commit]);
    let turn = rig.start(wake);
    assert_eq!(turn.task.recheck, [first]);
    waits(&mut rig, &turn, "change.comment", &[other]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// The app learns of the commit from a lookup, before a scan finds it.
#[test]
fn the_turn_for_commits_that_a_lookup_found_is_a_review() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Countdown(60));
    permit(&mut rig, "object", Policy::Always);
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    lab.lock().unwrap().push(0, NEXT);
    let turn = rig.begin("Lead", asked);
    let args = json!({"params": {"event": asked, "body": ""}, "why": "To be sure"});
    rig.call(&turn, vec![("bridge_read__*__object", args)]);
    let read = rig.app.state.proposals.last().unwrap().id;
    assert_eq!(rig.sent(read), Status::Sent);
    assert_eq!(rig.status(first), Status::Superseded);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    let wake = sorted(&mut rig, &[commit]);
    let turn = rig.start(wake);
    assert_eq!(turn.task.recheck, [first]);
    waits(&mut rig, &turn, "change.comment", &[commit]);
}

/// What the review looks up goes out by itself. The person has not decided anything then.
#[test]
fn a_lookup_during_the_review_settles_nothing() {
    let (mut rig, lab, asked, first) = refused(Policy::Always);
    permit(&mut rig, "object", Policy::Always);
    let tasks = rig.app.state.tasks.iter();
    let review = tasks.rev().find(|t| t.recheck == [first]).unwrap().id;
    let turn = rig.start(review);
    let args = json!({"params": {"event": asked, "body": ""}, "why": "To be sure"});
    rig.call(&turn, vec![("bridge_read__*__object", args)]);
    let read = rig.app.state.proposals.last().unwrap().id;
    assert_eq!(rig.sent(read), Status::Sent);
    assert_eq!(rig.card(read).recheck, [first]);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    let wake = sorted(&mut rig, &[commit]);
    let turn = rig.start(wake);
    assert_eq!(turn.task.recheck, [first]);
    // Neither does the answer to a message, whose turn is no review.
    let turn = rig.begin("Lead", asked);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn the_turn_after_an_answer_that_came_later_cannot_send_it() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Always);
    permit(&mut rig, "object", Policy::Always);
    lab.lock().unwrap().push(0, NEXT);
    let turn = rig.begin("Lead", asked);
    let comment = rig.action("change.comment", "Looks fine to me", &[asked]);
    let args = json!({"params": {"event": asked, "body": ""}, "why": "To be sure"});
    rig.call(&turn, vec![comment, ("bridge_read__*__object", args)]);
    let cards: Vec<_> = rig.app.state.proposals.iter().map(|p| p.id).collect();
    let [first, read] = cards[..] else {
        panic!("{cards:?}");
    };
    assert_eq!(rig.sent(first), Status::Superseded);
    assert_eq!(rig.sent(read), Status::Sent);
    let next = newest(&rig, "Lead");
    assert!(next.bridge_reply.is_some());
    let turn = rig.start(next.id);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn neither_can_a_retried_turn() {
    let (mut rig, lab, asked, _) = refused(Policy::Always);
    let tasks = rig.app.state.tasks.iter();
    let failed = tasks.rev().find(|t| t.status == "Running").unwrap().id;
    assert!(rig.app.change(|s| {
        s.complete(failed, Err("Claude Code stopped responding.".into()));
        Ok(())
    }));
    rig.command(Command::Retry(failed));
    let turn = rig.start(newest(&rig, "Lead").id);
    hears(&mut rig, &turn, &[asked]);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn neither_can_a_subagent_nor_the_turn_that_gets_its_report() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Always);
    lab.lock().unwrap().push(0, NEXT);
    let lead = rig.begin("Lead", asked);
    let spawn = json!({"label": "The loop", "task": "Read the loop", "capability": "read_only"});
    let comment = rig.action("change.comment", "Looks fine to me", &[asked]);
    rig.call(&lead, vec![("spawn_subagent", spawn), comment]);
    let first = rig.app.state.proposals.last().unwrap().id;
    assert_eq!(rig.sent(first), Status::Superseded);
    let child = newest(&rig, "Subagent").id;
    let turn = rig.start(child);
    hears(&mut rig, &turn, &[asked]);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    for id in [lead.task.id, child] {
        finish(&mut rig, id, AgentOutput::default(), Default::default());
    }
    let report = newest(&rig, "Lead");
    assert_eq!(report.parent, Some(lead.task.id));
    let turn = rig.start(report.id);
    hears(&mut rig, &turn, &[asked]);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// The Lead starts one subagent before it withdraws its draft, and one after that. Only the second
/// one knows of it, but the first one's report comes first.
#[test]
fn neither_can_the_turn_that_gets_several_reports() {
    let (mut rig, lab, asked) = asked();
    let other = elsewhere(&mut rig);
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    permit(&mut rig, "change.comment", Policy::Always);
    let lead = rig.begin("Lead", asked);
    let spawn = |label: &str| {
        let args = json!({"label": label, "task": "Read it", "capability": "read_only"});
        ("spawn_subagent", args)
    };
    let withdraw = json!({"proposal_id": format!("prop_{first:026}"), "reason": "Too short"});
    let withdraw = ("withdraw_proposal", withdraw);
    let said = rig.call(&lead, vec![spawn("The tests"), withdraw, spawn("The loop")]);
    assert_eq!(rig.status(first), Status::Withdrawn, "{said:?}");
    let tasks = rig.app.state.tasks.iter();
    let children = tasks.filter(|t| t.parent == Some(lead.task.id));
    let children: Vec<_> = children.map(|t| (t.id, t.recheck.clone())).collect();
    let [(one, ref before), (two, ref after)] = children[..] else {
        panic!("{said:?}");
    };
    assert_eq!((&before[..], &after[..]), (&[][..], &[first][..]));
    for id in [lead.task.id, one, two] {
        finish(&mut rig, id, AgentOutput::default(), Default::default());
    }
    let report = newest(&rig, "Lead");
    assert_eq!(report.parent, Some(lead.task.id));
    let turn = rig.start(report.id);
    waits(&mut rig, &turn, "change.comment", &[other]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn neither_can_the_answer_to_a_message_in_between() {
    let (mut rig, lab, asked, _) = refused(Policy::Always);
    let stream = rig.stream;
    let send = |rig: &mut Rig| {
        rig.command(Command::Send {
            stream,
            text: "Mention the tests too".into(),
            events: vec![],
        });
        rig.start(newest(rig, "Lead").id)
    };
    let turn = send(&mut rig);
    hears(&mut rig, &turn, &[asked]);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    let turn = send(&mut rig);
    let card = reply(
        &mut rig,
        turn,
        "change.comment",
        "The tests are fine",
        asked,
    );
    assert_eq!(rig.status(card), Status::Pending);

    // A message to a subagent that worked on it before.
    let turn = rig.begin("Subagent", asked);
    assert!(rig.app.change(|s| {
        let task = s.tasks.iter_mut().find(|t| t.id == turn.task.id).unwrap();
        task.session = Some(LeadSession {
            id: uuid::Uuid::new_v4(),
            through: 0,
        });
        Ok(())
    }));
    finish(
        &mut rig,
        turn.task.id,
        AgentOutput::default(),
        Default::default(),
    );
    rig.command(Command::Continue(turn.task.id, "And the tests?".into()));
    let turn = rig.start(newest(&rig, "Subagent").id);
    hears(&mut rig, &turn, &[asked]);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn neither_can_a_turn_after_the_one_that_withdrew_it() {
    let (mut rig, lab, asked) = asked();
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    permit(&mut rig, "change.comment", Policy::Always);
    let turn = rig.begin("Lead", asked);
    let withdraw = json!({"proposal_id": format!("prop_{first:026}"), "reason": "Too short"});
    let said = rig.call(&turn, vec![("withdraw_proposal", withdraw)]);
    assert_eq!(rig.status(first), Status::Withdrawn, "{said:?}");
    let turn = rig.begin("Lead", asked);
    waits(&mut rig, &turn, "change.comment", &[asked]);
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn the_permission_counts_again_once_the_person_has_decided() {
    for approve in [true, false] {
        let (mut rig, lab, asked, _) = refused(Policy::Always);
        // Another merge request was never affected.
        let other = elsewhere(&mut rig);
        assert!(newest(&rig, "Lead").recheck.is_empty());
        let thanks = rig.lead("change.comment", "Thanks", &[other]);
        assert_eq!(rig.sent(thanks), Status::Sent);

        // The person decides about a draft of the review, or of another turn.
        let second = rig.review("change.comment", "Still looks fine", &[asked]);
        let turn = rig.begin("Lead", asked);
        let third = waits(&mut rig, &turn, "change.comment", &[asked]);
        let (decided, left, end) = if approve {
            (second, third, Status::Sent)
        } else {
            (third, second, Status::Rejected)
        };
        rig.decide(decided, approve);
        assert_eq!(rig.sent(decided), end, "{}", rig.card(decided).note);

        rig.scan();
        let commit = rig.event("change.updated", "New commits");
        let wake = sorted(&mut rig, &[commit]);
        let turn = rig.start(wake);
        assert!(turn.task.recheck.is_empty());
        let fourth = rig.propose(&turn, "change.comment", "The new loop is fine", &[commit]);
        assert_eq!(rig.sent(fourth), Status::Sent);
        assert_eq!(rig.status(left), Status::Pending);
        let writes = lab.lock().unwrap().writes.len();
        assert_eq!(writes, 2 + usize::from(approve));
    }
}

/// The Lead does something else instead. Once the person has seen that, later turns are no
/// reviews, but the next comment on the merge request itself still waits.
#[test]
fn a_draft_that_is_never_replaced_does_not_hold_everything_else() {
    for by_tool in [true, false] {
        let (mut rig, lab, _, first) = refused(Policy::Always);
        let other = elsewhere(&mut rig);
        let text = "!118 has new commits";
        let instead = if by_tool {
            rig.review("change.comment", text, &[other])
        } else {
            let tasks = rig.app.state.tasks.iter();
            let review = tasks.rev().find(|t| t.recheck == [first]).unwrap().id;
            let turn = rig.start(review);
            reply(&mut rig, turn, "change.comment", text, other)
        };
        assert_eq!(rig.status(instead), Status::Pending);
        let news = |rig: &mut Rig, text: &str| {
            lab.lock().unwrap().note(DANA, 0, text);
            rig.scan();
            let news = rig.event("change.commented", text);
            let wake = sorted(rig, &[news]);
            (news, rig.start(wake))
        };
        let (_, turn) = news(&mut rig, "Any news?");
        assert_eq!(turn.task.recheck, [first]);

        assert_eq!(rig.approve(instead), Status::Sent);
        let (again, turn) = news(&mut rig, "Please have a look");
        assert!(turn.task.recheck.is_empty());
        let thanks = rig.propose(&turn, "change.comment", "Thanks", &[other]);
        assert_eq!(rig.sent(thanks), Status::Sent);
        waits(&mut rig, &turn, "change.comment", &[again]);
    }
}

/// The person takes the permission away or moves the event, and thinks better of it.
#[test]
fn a_draft_that_the_person_ended_holds_nothing() {
    let (mut rig, _, asked) = asked();
    let stream = rig.stream;
    for (n, by_permission) in [true, false].into_iter().enumerate() {
        permit(&mut rig, "change.comment", Policy::Countdown(60));
        let first = rig.lead("change.comment", &format!("Looks fine {n}"), &[asked]);
        if by_permission {
            permit(&mut rig, "change.comment", Policy::Never);
        } else {
            let revision = rig.app.state.event(asked).unwrap().revision;
            rig.command(Command::Link {
                event: asked,
                revision,
                remove: Some(stream),
                add: None,
            });
            rig.link(&[asked]);
            assert!(newest(&rig, "Lead").recheck.is_empty());
        }
        assert_eq!(rig.status(first), Status::Superseded);
        permit(&mut rig, "change.comment", Policy::Always);
        let next = rig.lead("change.comment", &format!("Fine by now {n}"), &[asked]);
        assert_eq!(rig.sent(next), Status::Sent, "{}", rig.card(next).note);
    }
}

/// Until now, any activity outdated a draft. Those must not hold what comes after the update.
#[test]
fn drafts_that_an_earlier_version_outdated_hold_nothing() {
    let (mut rig, _, asked, first) = refused(Policy::Always);
    rig.scan();
    assert!(rig.app.change(|s| {
        let p = s.proposals.iter_mut().find(|p| p.id == first).unwrap();
        p.payload["binding"]
            .as_object_mut()
            .unwrap()
            .remove("basis");
        p.changed_by = Some(asked);
        // It didn't keep any of this either.
        p.told.clear();
        s.tasks.iter_mut().for_each(|t| t.told.clear());
        Ok(())
    }));
    let next = rig.lead("change.comment", "Fine by now", &[asked]);
    assert_eq!(rig.sent(next), Status::Sent);
}

/// A target that is only named counts by its item. The events of such a draft are all evidence.
#[test]
fn a_draft_for_a_named_merge_request_counts_for_that_one() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Always);
    permit(&mut rig, "object", Policy::Always);
    // Newer than the last scan, so nothing is known of it.
    lab.lock().unwrap().mrs.insert(0, super::gitlab::mr(120));
    let item = "gitlab:mr:pay/api!120";
    let turn = rig.begin("Lead", asked);
    let args = json!({"params": {"item": item}, "why": "To be sure"});
    let said = rig.call(&turn, vec![("bridge_read__*__object", args)]);
    let read = rig.app.state.proposals.last().expect(&said[0]).id;
    assert_eq!(rig.sent(read), Status::Sent, "{}", rig.card(read).note);
    let turn = rig.start(newest(&rig, "Lead").id);
    let (tool, mut args) = rig.action("change.comment", "", &[asked]);
    args["payload"] = json!({"item": item, "body": "Looks fine to me"});
    let said = rig.call(&turn, vec![(tool, args)]);
    let first = rig.app.state.proposals.last().unwrap();
    let id = first.item.as_ref().map(|i| i.id.as_str());
    assert_eq!(
        (id, &first.events[..]),
        (Some(item), &[asked][..]),
        "{said:?}"
    );
    let first = first.id;
    lab.lock().unwrap().push(0, NEXT);
    assert_eq!(
        rig.approve(first),
        Status::Superseded,
        "{}",
        rig.card(first).note
    );

    // The merge request that it only cites is free. The stand-in answers threads on its first one.
    lab.lock().unwrap().mrs.swap(0, 1);
    let thanks = rig.lead("change.comment", "Thanks", &[asked]);
    assert_eq!(rig.sent(thanks), Status::Sent, "{}", rig.card(thanks).note);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    let wake = newest(&rig, "Lead");
    assert_eq!(
        (&wake.events[..], &wake.recheck[..]),
        (&[commit][..], &[first][..])
    );
    let turn = rig.begin("Lead", commit);
    waits(&mut rig, &turn, "change.comment", &[commit]);
}
