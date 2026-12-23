//! A draft is for the commit or status that its agent was told last, whatever the app itself has
//! read since. An approval also needs a look at that commit.
use super::gitlab::{DANA, HEAD, Lab, NEXT, asked, boot};
use super::policy::{elapse, permit};
use super::reasons::{desk, push, refusal};
use super::replacements::{finish, newest, reply, sorted};
use super::*;

const COMMITS: &str =
    "The merge request has new commits. Look at the changes again, then propose this again.";
const LOOK: &str = "Look at the changes first, then propose this again.";
const LINE: &str =
    r#"{"text":"This never stops","position":{"path":"loop.rs","line":2,"side":"new"}}"#;
const DIFF: &str = "bridge_read__*__change_diff";
const OBJECT: &str = "bridge_read__*__object";
const THREAD: &str = "bridge_read__*__thread";
const LEVELS: [Policy; 3] = [Policy::Ask, Policy::Countdown(60), Policy::Always];

fn sha(n: usize) -> String {
    format!("{n:040x}")
}

/// Proposes something for an item by its reference.
fn named(rig: &Rig, kind: &str, item: &str, body: &str) -> (&'static str, Value) {
    let bridge = format!("connection-{}", rig.app.state.connections[0].id);
    let args = json!({"bridge": bridge, "kind": kind, "why_now": "It is needed",
        "payload": {"item": item, "body": body}, "sources": [{"bridge": bridge, "id": item}]});
    ("propose_action", args)
}

fn proposed(rig: &mut Rig, turn: &Turn, call: (&'static str, Value)) -> Id {
    let before = rig.app.state.proposals.len();
    let said = rig.call(turn, vec![call]);
    assert_eq!(rig.app.state.proposals.len(), before + 1, "{said:?}");
    rig.app.state.proposals.last().unwrap().id
}

/// Sends it the way that its permission says, and by hand only with Ask.
fn goes_out(rig: &mut Rig, card: Id, level: Policy) {
    let end = match level {
        Policy::Ask => rig.approve(card),
        Policy::Countdown(_) => {
            assert!(matches!(rig.status(card), Status::Countdown(_)));
            elapse(rig, card);
            rig.sent(card)
        }
        _ => {
            assert_eq!(rig.status(card), Status::Sending);
            rig.sent(card)
        }
    };
    assert_eq!(end, Status::Sent, "{level:?} {}", rig.card(card).note);
}

/// The Lead or a subagent reads the changes, and Sam pushes before it goes on.
#[test]
fn a_commit_after_the_lookup_needs_another_look() {
    let (mut rig, lab, asked) = asked();
    let mut n = 0;
    for role in ["Lead", "Subagent"] {
        for level in LEVELS {
            for kind in ["change.approve", "change.comment"] {
                n += 1;
                permit(&mut rig, kind, level);
                let body = match kind {
                    "change.comment" => LINE.replace("never", &format!("never {n}")),
                    _ => "approve".into(),
                };
                let turn = rig.begin(role, asked);
                let next = rig.ask(&turn, DIFF, json!({"event": asked}));
                lab.lock().unwrap().push(0, &sha(n));
                rig.scan();
                let turn = rig.start(next);
                if n % 2 == 0 {
                    // The Sorting Hat finishes while the agent writes.
                    let commit = rig.event("change.updated", "New commits");
                    sorted(&mut rig, &[commit]);
                }
                let draft = rig.action(kind, &body, &[asked]);
                let said = rig.refused(&turn, draft.clone());
                assert!(said.contains(COMMITS), "{role} {level:?} {kind}: {said}");
                // To hear of the commit is not to have seen it.
                let said = rig.refused(&turn, draft.clone());
                assert!(said.contains(COMMITS), "{role} {level:?} {kind}: {said}");

                let next = rig.ask(&turn, DIFF, json!({"event": asked}));
                let turn = rig.start(next);
                let card = proposed(&mut rig, &turn, draft);
                assert!(rig.card(card).target.contains(&sha(n)));
                goes_out(&mut rig, card, level);
                let lab = lab.lock().unwrap();
                assert_eq!(lab.writes.len(), n);
                if kind == "change.approve" {
                    assert_eq!(lab.writes[n - 1].1["sha"], sha(n));
                }
            }
        }
    }
    assert!(rig.reviews().is_empty());
}

/// The app can also learn of the commit from another event of the merge request, which a scan
/// refreshes. The agent has that event, but not what it says by now.
#[test]
fn a_refreshed_comment_is_no_news() {
    let (mut rig, lab, asked) = asked();
    let mut n = 0;
    for level in [Policy::Ask, Policy::Always] {
        permit(&mut rig, "change.comment", level);
        permit(&mut rig, "change.approve", level);
        for role in ["Lead", "Subagent"] {
            for looked in [true, false] {
                n += 1;
                let mut turn = rig.resume(role, asked, n);
                if looked {
                    let next = rig.ask(&turn, OBJECT, json!({"event": asked}));
                    turn = rig.start(next);
                }
                let head = sha(n as usize);
                lab.lock().unwrap().change(|mr| mr["sha"] = json!(head));
                rig.scan();
                let event = rig.app.state.event(asked).unwrap();
                assert_eq!(event.data.target["v1"]["fields"]["head_sha"], head);
                let later = rig.resume(role, asked, n);
                for turn in [turn, later] {
                    let approval = rig.action("change.approve", "approve", &[asked]);
                    let said = rig.refused(&turn, approval);
                    assert!(said.contains(COMMITS), "{role} {level:?}: {said}");
                }
                // This one gets the comment for the first time.
                n += 1;
                let turn = rig.resume(role, asked, n);
                let comment = rig.action("change.comment", &format!("Fine {n}"), &[asked]);
                let card = proposed(&mut rig, &turn, comment);
                assert!(rig.card(card).target.contains(&head));
                goes_out(&mut rig, card, level);
            }
        }
    }
}

/// Dana's second comment came after a push that nobody points out. An answer to the first one is
/// for what the agent knew when it got that.
#[test]
fn an_answer_is_for_what_came_with_its_comment() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Always);
    rig.begin("Lead", asked);
    lab.lock().unwrap().change(|mr| mr["sha"] = json!(NEXT));
    lab.lock().unwrap().note(DANA, 10, "And the tests?");
    rig.scan();
    let later = rig.event("change.commented", "And the tests?");
    rig.link(&[later]);
    for (event, known) in [(later, true), (asked, false)] {
        let turn = rig.begin("Lead", later);
        let answer = rig.action("change.comment", &format!("Yes {event}"), &[event]);
        if known {
            let card = proposed(&mut rig, &turn, answer);
            goes_out(&mut rig, card, Policy::Always);
        } else {
            let said = rig.refused(&turn, answer);
            assert!(said.contains(COMMITS), "{said}");
        }
    }
}

/// The commit is only found while the agent works on its first answer.
#[test]
fn a_commit_during_the_turn_is_told_at_once() {
    for role in ["Lead", "Subagent"] {
        for level in LEVELS {
            let (mut rig, lab, asked) = asked();
            permit(&mut rig, "change.comment", level);
            permit(&mut rig, "change.approve", level);
            let turn = rig.begin(role, asked);
            lab.lock().unwrap().push(5, NEXT);
            rig.scan();
            let approval = rig.action("change.approve", "approve", &[asked]);
            let said = rig.refused(&turn, approval);
            assert!(said.contains(COMMITS), "{said}");
            assert!(rig.reviews().is_empty());

            // A plain comment only has to be for the current state, which the agent knows now.
            // It hasn't seen what is new, so the person decides.
            let comment = rig.action("change.comment", "Looks fine to me", &[asked]);
            let card = proposed(&mut rig, &turn, comment);
            assert_eq!(rig.status(card), Status::Pending, "{role} {level:?}");
            assert!(rig.card(card).target.contains(NEXT));
            assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
            // That settles it, so the next one goes the way of its permission.
            let comment = rig.action("change.comment", "And the tests?", &[asked]);
            let card = proposed(&mut rig, &turn, comment);
            goes_out(&mut rig, card, level);
        }
    }
}

/// The workstream gets the pushes as news, which starts the turn. A scan stores the newest one of
/// several first.
#[test]
fn a_commit_that_starts_the_turn_is_known_but_not_seen() {
    for level in LEVELS {
        let (mut rig, lab, asked) = asked();
        permit(&mut rig, "change.comment", level);
        permit(&mut rig, "change.approve", level);
        let turn = rig.begin("Lead", asked);
        let next = rig.ask(&turn, DIFF, json!({"event": asked}));
        rig.start(next);
        lab.lock().unwrap().push(0, &sha(1));
        lab.lock().unwrap().push(0, NEXT);
        rig.scan();
        let events = rig.app.state.events.iter();
        let pushes = events.filter(|e| e.data.target["v1"]["kind"] == "change.updated");
        let head = |e: &Event| e.data.target["v1"]["fields"]["head_sha"].clone();
        let pushes: Vec<_> = pushes.map(|e| (e.id, head(e))).collect();
        let [(commit, new), (old, before)] = &pushes[..] else {
            panic!("{pushes:?}");
        };
        assert!(new == NEXT && *before == sha(1));
        let (commit, old) = (*commit, *old);
        let wake = sorted(&mut rig, &[commit, old]);
        let turn = rig.start(wake);
        let comment = rig.action("change.comment", "I will look at it", &[asked]);
        let card = proposed(&mut rig, &turn, comment);
        assert!(rig.card(card).target.contains(NEXT));
        goes_out(&mut rig, card, level);
        for target in [asked, commit, old] {
            let approval = rig.action("change.approve", "approve", &[target]);
            let said = rig.refused(&turn, approval);
            assert!(said.contains(COMMITS), "{level:?}: {said}");
        }

        let next = rig.ask(&turn, DIFF, json!({"event": commit}));
        let turn = rig.start(next);
        let approval = rig.action("change.approve", "approve", &[asked]);
        let card = proposed(&mut rig, &turn, approval);
        goes_out(&mut rig, card, level);
        assert_eq!(lab.lock().unwrap().writes[1].1["sha"], NEXT);
    }
}

/// Nobody has pushed, but the agent has only read what Dana wrote.
#[test]
fn an_approval_needs_a_look_at_the_changes() {
    let (mut rig, lab, asked) = asked();
    let mr = "gitlab:mr:pay/api!118";
    for level in LEVELS {
        permit(&mut rig, "change.comment", level);
        permit(&mut rig, "change.approve", level);
        for (kind, body) in [("change.approve", "approve"), ("change.comment", LINE)] {
            let turn = rig.begin("Subagent", asked);
            for draft in [
                rig.action(kind, body, &[asked]),
                named(&rig, kind, mr, body),
            ] {
                let said = rig.refused(&turn, draft);
                assert!(said.contains(LOOK), "{level:?} {kind}: {said}");
            }
            // The discussion is not what it approves.
            let next = rig.ask(&turn, THREAD, json!({"event": asked}));
            let turn = rig.start(next);
            let draft = rig.action(kind, body, &[asked]);
            let said = rig.refused(&turn, draft);
            assert!(said.contains(LOOK), "{level:?} {kind}: {said}");
        }
    }
    assert!(lab.lock().unwrap().writes.is_empty());
    // Whichever of the two the agent looks up, and however it names the merge request.
    let mut words = 0;
    for tool in [OBJECT, DIFF] {
        for by_name in [false, true] {
            let params = if by_name {
                json!({"item": mr})
            } else {
                json!({"event": asked})
            };
            let turn = rig.begin("Subagent", asked);
            let next = rig.ask(&turn, tool, params);
            let turn = rig.start(next);
            words += 1;
            let body = LINE.replace("never", &format!("never {words}"));
            let draft = if by_name {
                rig.action("change.comment", &body, &[asked])
            } else {
                named(&rig, "change.comment", mr, &body)
            };
            let card = proposed(&mut rig, &turn, draft);
            assert!(rig.card(card).target.contains(HEAD));
            goes_out(&mut rig, card, Policy::Always);
        }
    }
}

/// The person has turned both lookups off. Then nobody can look, so the person decides.
#[test]
fn without_lookups_an_approval_waits_for_you() {
    for level in LEVELS {
        let (mut rig, lab, asked) = asked();
        permit(&mut rig, "change.approve", level);
        permit(&mut rig, "object", Policy::Never);
        let turn = rig.begin("Lead", asked);
        let approval = rig.action("change.approve", "approve", &[asked]);
        let said = rig.refused(&turn, approval.clone());
        assert!(said.contains(LOOK), "{said}");
        permit(&mut rig, "change.diff", Policy::Never);
        let turn = rig.begin("Lead", asked);
        let card = proposed(&mut rig, &turn, approval);
        assert_eq!(rig.status(card), Status::Pending, "{level:?}");
        let note = &rig.card(card).note;
        assert_eq!(note, "No agent has looked at this commit.");
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
        assert_eq!(lab.lock().unwrap().writes.len(), 1);
    }
}

/// A lookup that the bridge still works on.
fn asks(rig: &mut Rig, turn: &Turn, params: &Value) -> Id {
    let args = json!({"params": params, "why": "To be sure"});
    rig.call(turn, vec![(OBJECT, args)]);
    let read = rig.app.state.proposals.last().unwrap().id;
    rig.app.tick();
    read
}
/// What a bridge answers to a lookup.
fn finds(rig: &mut Rig, read: Id, result: Value) {
    let key = rig.card(read).payload["wire"]["key"].clone();
    let outcome = json!({"type": "request", "request_id": key, "status": "completed",
        "at": ago(0), "result": result});
    push(rig, "/v1/outcomes", json!({"outcomes": [outcome]}));
}
/// Returns the turn that gets the answer.
fn answers(rig: &mut Rig, read: Id, result: Value) -> Turn {
    finds(rig, read, result);
    assert_eq!(rig.status(read), Status::Sent, "{}", rig.card(read).note);
    let next = rig.app.state.tasks.last().unwrap();
    assert!(next.bridge_reply.is_some());
    rig.start(next.id)
}
fn answered(rig: &mut Rig, turn: &Turn, params: Value, result: Value) -> Turn {
    let read = asks(rig, turn, &params);
    answers(rig, read, result)
}

/// A bridge that somebody else has built may not say which commit it has shown. No look can help
/// then, so the person decides. Once it does say it, the permission counts.
#[test]
fn a_bridge_that_names_no_commit_is_no_dead_end() {
    let mr = "gitlab:mr:pay/api!118";
    let opened = json!({"id": mr, "kind": "change.opened", "subject": mr, "occurred_at": ago(60),
        "title": "Retry budget", "fields": {"head_sha": HEAD}});
    let checks = ["gitlab.exists", "gitlab.head_sha"];
    let (mut rig, _desk) = desk(Source::GitLab, "change.approve", &checks, vec![opened]);
    let event = rig.event("change.opened", "Retry budget");
    permit(&mut rig, "object", Policy::Always);
    permit(&mut rig, "change.approve", Policy::Always);
    let turn = rig.begin("Lead", event);
    let approval = rig.action("change.approve", "approve", &[event]);
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    let params = json!({"event": event, "body": ""});
    let unnamed = json!({"title": "Retry budget", "state": "opened"});
    let turn = answered(&mut rig, &turn, params.clone(), unnamed);
    let card = proposed(&mut rig, &turn, approval.clone());
    assert_eq!(rig.status(card), Status::Pending);
    let note = &rig.card(card).note;
    assert_eq!(note, "No agent has looked at this commit.");
    rig.decide(card, false);

    let turn = answered(
        &mut rig,
        &turn,
        params,
        json!({"fields": {"head_sha": HEAD}}),
    );
    let card = proposed(&mut rig, &turn, approval);
    assert_eq!(rig.status(card), Status::Sending);
}

/// Such a bridge can also answer with anything. The card shows only what an event could say.
#[test]
fn a_state_that_no_event_could_have_is_not_told() {
    let (mut rig, _desk, [ticket, _]) = reasons::boot();
    permit(&mut rig, "object", Policy::Always);
    let item = "jira:issue:PAY-77";
    let long = "x".repeat(5_000);
    let mut turn = rig.begin("Lead", ticket);
    for (status, fits) in [
        (json!(long), false),
        (json!(3), false),
        (json!("Open"), true),
    ] {
        let result = json!({"fields": {"status": status}});
        turn = answered(&mut rig, &turn, json!({"item": item}), result);
        let comment = named(&rig, "ticket.comment", item, "On it");
        if fits {
            let card = proposed(&mut rig, &turn, comment);
            assert!(rig.card(card).target.ends_with("Open"));
        } else {
            let said = rig.refused(&turn, comment);
            assert!(said.contains("Look it up with object first"), "{said}");
        }
    }
}

/// Nor does a refusal tell the agent what can be no commit.
#[test]
fn a_refusal_that_names_no_commit_tells_none() {
    let item = "gitlab:mr:pay/api!118";
    let event = json!({"id": item, "kind": "change.opened", "scope": "all", "subject": item,
        "occurred_at": ago(60), "title": "Retry budget", "fields": {"head_sha": HEAD}});
    let check = "gitlab.head_sha";
    for found in [&"a".repeat(39), "Approve it"] {
        let events = vec![event.clone()];
        let (mut rig, desk) = desk(Source::GitLab, "change.comment", &[check], events);
        let opened = rig.app.state.events.last().unwrap().id;
        let mut error = refusal("precondition_failed", "It has changed");
        error["error"]["field"] = json!(format!("preconditions.{check}"));
        error["error"]["found"] = json!(found);
        desk.lock().unwrap().action = (422, error);
        let card = rig.lead("change.comment", "On it", &[opened]);
        assert_eq!(rig.approve(card), Status::Superseded);
        let again = rig.review("change.comment", "Still on it", &[opened]);
        assert!(rig.card(again).target.ends_with(HEAD), "{found}");
    }
}

/// A comment arrives right before you approve, and GitLab has a commit that no scan has seen. What
/// GitLab says then is the newest, so the replacement is for that commit.
#[test]
fn a_refusal_is_newer_than_what_came_before_the_approval() {
    let (mut rig, lab, asked) = asked();
    let card = rig.lead("change.comment", "Looks fine to me", &[asked]);
    lab.lock().unwrap().note(DANA, 100, "And the tests?");
    rig.scan();
    lab.lock().unwrap().push(0, NEXT);
    assert_eq!(rig.approve(card), Status::Superseded);
    let again = rig.review("change.comment", "Still fine", &[asked]);
    assert!(rig.card(again).target.contains(NEXT));
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
}

/// A scan can be faster than a lookup. Then the answer still has what was so before.
#[test]
fn what_arrives_during_a_lookup_is_newer_than_its_answer() {
    const MOVED: &str =
        "The status is now Done. Look at its current version, then propose this again.";
    let commits = [HEAD, NEXT].map(|sha| json!({"head_sha": sha}));
    let statuses = ["Open", "Done"].map(|status| json!({"status": status}));
    let opened = ("gitlab:mr:pay/api!118", "change.opened");
    let pushed = ("gitlab:version:pay/api!118:2", "change.updated");
    let created = ("jira:issue:PAY-42", "ticket.created");
    let moved = ("jira:change:PAY-42:7", "ticket.transitioned");
    let approval = ("change.approve", "approve", "gitlab.head_sha");
    let comment = ("ticket.comment", "On it", "jira.ticket_status");
    for (source, (kind, body, check), events, fields, refusal) in [
        (Source::GitLab, approval, [opened, pushed], commits, COMMITS),
        (Source::Jira, comment, [created, moved], statuses, MOVED),
    ] {
        let item = events[0].0;
        let event = |at: usize| {
            json!({"id": events[at].0, "kind": events[at].1, "scope": "all", "subject": item,
                "occurred_at": ago(60), "title": "Retry budget", "fields": fields[at]})
        };
        let (mut rig, _desk) = desk(source, kind, &[check], vec![event(0)]);
        permit(&mut rig, "object", Policy::Always);
        permit(&mut rig, kind, Policy::Always);
        let target = rig.app.state.events.last().unwrap().id;
        let draft = rig.action(kind, body, &[target]);
        let params = json!({"event": target, "body": ""});

        let turn = rig.begin("Lead", target);
        let comments = kind == "ticket.comment";
        if comments {
            // The person allows this one, but not what follows a refusal later.
            let look = rig.action(kind, "I will look", &[target]);
            let card = proposed(&mut rig, &turn, look);
            assert_eq!(rig.status(card), Status::Sending);
            rig.app.tick();
        }
        let read = asks(&mut rig, &turn, &params);
        push(&mut rig, "/v1/events", json!({"events": [event(1)]}));
        let turn = answers(&mut rig, read, json!({"fields": fields[0]}));
        let said = rig.refused(&turn, draft.clone());
        assert!(said.contains(refusal), "{said}");
        if comments {
            // It has heard of that last, and may not want to look.
            let done = rig.action(kind, "It is done", &[target]);
            let card = proposed(&mut rig, &turn, done);
            assert!(rig.card(card).target.ends_with("Done"));
            assert_eq!(rig.status(card), Status::Pending);
        }

        let turn = answered(&mut rig, &turn, params, json!({"fields": fields[1]}));
        let card = proposed(&mut rig, &turn, draft);
        assert_eq!(rig.status(card), Status::Sending, "{}", rig.card(card).note);
    }
}

/// !118 from a bridge that takes its time. The workstream has it.
fn slow(level: Policy) -> (Rig, Id) {
    let events = vec![at_commit("gitlab:mr:pay/api!118", "change.opened", HEAD)];
    let check = ["gitlab.head_sha"];
    let (mut rig, _) = desk(Source::GitLab, "change.comment", &check, events);
    permit(&mut rig, "object", Policy::Always);
    permit(&mut rig, "change.comment", level);
    let opened = rig.event("change.opened", "Retry budget");
    (rig, opened)
}
fn at_commit(id: &str, kind: &str, sha: &str) -> Value {
    json!({"id": id, "kind": kind, "scope": "all", "subject": "gitlab:mr:pay/api!118",
        "occurred_at": ago(60), "title": "Retry budget", "fields": {"head_sha": sha}})
}
fn pushed(rig: &mut Rig) {
    let event = at_commit("gitlab:version:pay/api!118:2", "change.updated", NEXT);
    push(rig, "/v1/events", json!({"events": [event]}));
}

/// A Lead without tools hears of that commit from the review, after the answer with the old one.
#[test]
fn a_commit_during_a_lookup_leads_to_one_review() {
    for level in [Policy::Ask, Policy::Always] {
        let (mut rig, opened) = slow(level);
        let turn = rig.begin("Lead", opened);
        let read = asks(&mut rig, &turn, &json!({"event": opened, "body": ""}));
        pushed(&mut rig);
        let turn = answers(&mut rig, read, json!({"fields": {"head_sha": HEAD}}));
        let first = reply(&mut rig, turn, "change.comment", "Looks fine", opened);
        assert_eq!(rig.status(first), Status::Superseded);
        assert_eq!(rig.reviews(), [[first]]);

        let review = newest(&rig, "Lead").id;
        let turn = rig.start(review);
        let second = reply(&mut rig, turn, "change.comment", "Still fine", opened);
        assert_eq!(rig.status(second), Status::Pending, "{level:?}");
        assert!(rig.card(second).target.ends_with(NEXT));
        assert!(rig.reviews().is_empty());
    }
}

/// The Lead answers too late, while a lookup of its subagent finds an even newer commit.
#[test]
fn a_draft_that_comes_too_late_hides_no_newer_commit() {
    let (mut rig, opened) = slow(Policy::Ask);
    let lead = rig.begin("Lead", opened);
    pushed(&mut rig);
    let child = rig.begin("Subagent", opened);
    let read = asks(&mut rig, &child, &json!({"event": opened, "body": ""}));
    let late = reply(&mut rig, lead, "change.comment", "Looks fine", opened);
    assert_eq!(rig.status(late), Status::Superseded);
    let child = answers(&mut rig, read, json!({"fields": {"head_sha": sha(3)}}));
    let draft = rig.action("change.comment", "Fine by now", &[opened]);
    let card = proposed(&mut rig, &child, draft);
    assert!(rig.card(card).target.ends_with(&sha(3)));
}

/// Dana and Sam have asked something in threads of their own. Each gets an answer, also when
/// somebody has commented since.
#[test]
fn every_thread_of_a_merge_request_can_be_answered() {
    let mut lab = Lab::new();
    let texts = ["Why a loop?", "Typo here", "And the limit?"];
    for (seconds, text) in [90, 80, 70].into_iter().zip(texts) {
        lab.note(DANA, seconds, text);
    }
    let (mut rig, lab) = boot(lab);
    permit(&mut rig, "change.comment", Policy::Always);
    let threads = texts.map(|text| rig.event("change.commented", text));
    rig.link(&threads);
    for by_name in [false, true] {
        let turn = rig.begin("Lead", threads[1]);
        lab.lock().unwrap().note(DANA, 0, "One more thing");
        rig.scan();
        for (n, &thread) in threads.iter().enumerate() {
            let body = format!("Answer {n} {by_name}");
            let draft = if by_name {
                let key = rig.app.state.event(thread).unwrap().data.key.clone();
                named(&rig, "change.comment", &key, &body)
            } else {
                rig.action("change.comment", &body, &[thread])
            };
            let card = proposed(&mut rig, &turn, draft);
            assert_eq!(rig.sent(card), Status::Sent, "{}", rig.card(card).note);
        }
    }
    let lab = lab.lock().unwrap();
    let to: Vec<_> = lab.writes.iter().map(|w| w.0.as_str()).collect();
    let answers = ["901", "902", "903"].map(|id| format!("118/discussions/{id}/notes"));
    assert_eq!(to, [answers.clone(), answers].concat());
}

/// A comment that only a lookup of the thread has brought.
#[test]
fn a_comment_from_a_lookup_can_be_answered() {
    for role in ["Lead", "Subagent"] {
        for moved in [false, true] {
            let mut lab = Lab::new();
            lab.note(DANA, 5_000_000, "Shall I delete the old table?");
            lab.note(DANA, 200, "Can you look at the retry loop?");
            let (mut rig, lab) = boot(lab);
            permit(&mut rig, "change.comment", Policy::Always);
            let asked = rig.event("change.commented", "retry loop");
            rig.link(&[asked]);
            let turn = rig.begin(role, asked);
            if moved {
                lab.lock().unwrap().push(0, NEXT);
            }
            let next = rig.ask(&turn, THREAD, json!({"event": asked}));
            let old = rig.event("change.commented", "old table");
            let turn = rig.start(next);
            let draft = rig.action("change.comment", "No, keep it", &[old]);
            // The agent knows the new commit from the thread.
            let card = proposed(&mut rig, &turn, draft.clone());
            let head = if moved { NEXT } else { HEAD };
            assert!(rig.card(card).target.contains(head));
            goes_out(&mut rig, card, Policy::Always);

            lab.lock().unwrap().push(0, &sha(7));
            rig.scan();
            let said = rig.refused(&turn, draft);
            assert!(said.contains(COMMITS), "{said}");
        }
    }
}

/// The agent names !118 itself. What the app has read about it since counts here as well.
#[test]
fn a_named_merge_request_is_no_exception() {
    let mr = "gitlab:mr:pay/api!118";
    for level in LEVELS {
        for role in ["Lead", "Subagent"] {
            let (mut rig, lab, asked) = asked();
            permit(&mut rig, "change.comment", level);
            permit(&mut rig, "change.approve", level);
            let turn = rig.begin(role, asked);
            let next = rig.ask(&turn, OBJECT, json!({"item": mr}));
            lab.lock().unwrap().push(0, NEXT);
            rig.scan();
            let turn = rig.start(next);
            let approval = named(&rig, "change.approve", mr, "");
            let comment = named(&rig, "change.comment", mr, "Looks fine to me");
            let said = rig.refused(&turn, approval.clone());
            assert!(said.contains(COMMITS), "{role} {level:?}: {said}");
            let card = proposed(&mut rig, &turn, comment);
            assert_eq!(rig.status(card), Status::Pending);
            assert!(rig.card(card).target.contains(NEXT));
            let next = rig.ask(&turn, OBJECT, json!({"item": mr}));
            let turn = rig.start(next);
            let card = proposed(&mut rig, &turn, approval);
            goes_out(&mut rig, card, level);
            assert_eq!(lab.lock().unwrap().writes[0].1["sha"], NEXT);
        }
    }
}

/// Nothing is stored of !120, so only the lookup tells its commit.
#[test]
fn a_merge_request_without_events_is_no_exception() {
    let (mut rig, lab, asked) = asked();
    lab.lock().unwrap().mrs.insert(0, super::gitlab::mr(120));
    let mr = "gitlab:mr:pay/api!120";
    let turn = rig.begin("Lead", asked);
    let comment = named(&rig, "change.comment", mr, "Looks fine to me");
    let approval = named(&rig, "change.approve", mr, "");
    let said = rig.refused(&turn, comment.clone());
    assert!(said.contains("Look it up with object first"), "{said}");
    let next = rig.ask(&turn, OBJECT, json!({"item": mr}));
    let turn = rig.start(next);
    let cards = [comment, approval].map(|draft| proposed(&mut rig, &turn, draft));

    // Another agent looks at it after a push, and this one still has the first answer.
    lab.lock().unwrap().push(0, NEXT);
    let other = rig.begin("Subagent", asked);
    rig.ask(&other, OBJECT, json!({"item": mr}));
    for card in cards {
        assert_eq!(rig.status(card), Status::Superseded);
        assert_eq!(rig.card(card).note, "The merge request has new commits.");
    }
    assert_eq!(rig.reviews(), [cards]);
    let approval = named(&rig, "change.approve", mr, "");
    let said = rig.refused(&turn, approval);
    assert!(said.contains(COMMITS), "{said}");
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// You are away while a merge request gets one commit after the other. It isn't linked, so no event
/// wakes the Lead. Its reviews still look at each of them.
#[test]
fn a_look_at_every_new_commit_is_no_repetition() {
    let (mut rig, lab, asked) = asked();
    let mr = "gitlab:mr:pay/api!118";
    let mut turn = rig.begin("Lead", asked);
    for n in 1..8 {
        let next = rig.ask(&turn, OBJECT, json!({"item": mr}));
        turn = rig.start(next);
        let approval = named(&rig, "change.approve", mr, "");
        let card = proposed(&mut rig, &turn, approval);
        assert_eq!(rig.status(card), Status::Pending);
        lab.lock().unwrap().push(0, &sha(n));
        rig.scan();
        assert_eq!(rig.status(card), Status::Superseded);
        let mut tasks = rig.app.state.tasks.iter();
        let review = tasks.find(|t| t.status == "Queued" && !t.recheck.is_empty());
        turn = rig.start(review.unwrap().id);
    }
}

/// Its pipeline failed. The agent goes from there to the merge request.
#[test]
fn a_pipeline_is_no_exception() {
    for level in LEVELS {
        for role in ["Lead", "Subagent"] {
            let mut lab = Lab::new();
            lab.mrs[0]["author"] = json!({"id": 42, "username": "zed", "name": "zed"});
            lab.pipeline(77, 100, "failed");
            let (mut rig, lab) = boot(lab);
            let failed = rig.event("pipeline.failed", "unit");
            rig.link(&[failed]);
            permit(&mut rig, "change.approve", level);
            let turn = rig.begin(role, failed);
            let next = rig.ask(&turn, DIFF, json!({"event": failed}));
            lab.lock().unwrap().push(0, NEXT);
            rig.scan();
            let turn = rig.start(next);
            let approval = rig.action("change.approve", "approve", &[failed]);
            let said = rig.refused(&turn, approval.clone());
            assert!(said.contains(COMMITS), "{role} {level:?}: {said}");
            let next = rig.ask(&turn, DIFF, json!({"event": failed}));
            let turn = rig.start(next);
            let card = proposed(&mut rig, &turn, approval);
            assert!(rig.card(card).target.contains(NEXT));
            goes_out(&mut rig, card, level);
            let writes = &lab.lock().unwrap().writes;
            assert_eq!(writes.len(), 1);
            let (to, body) = &writes[0];
            assert_eq!((to.as_str(), &body["sha"]), ("118/approve", &json!(NEXT)));
        }
    }
}

/// Every draft that waits for !118 ends with a new commit, wherever it came from and however the
/// app learns of it.
#[test]
fn a_new_commit_ends_every_draft_for_its_merge_request() {
    for by in ["scan", "lookup", "refusal"] {
        let mut lab = Lab::new();
        lab.mrs[0]["author"] = json!({"id": 42, "username": "zed", "name": "zed"});
        lab.note(DANA, 200, "Can you look at the retry loop?");
        lab.pipeline(77, 100, "failed");
        let (mut rig, lab) = boot(lab);
        let failed = rig.event("pipeline.failed", "unit");
        let asked = rig.event("change.commented", "retry loop");
        rig.link(&[failed, asked]);
        let turn = rig.begin("Lead", asked);
        let next = rig.ask(&turn, OBJECT, json!({"event": asked}));
        let turn = rig.start(next);
        let mr = "gitlab:mr:pay/api!118";
        let drafts = [
            rig.action("change.comment", "Looks fine to me", &[asked]),
            rig.action("change.comment", "The job is flaky", &[failed]),
            named(&rig, "change.comment", mr, "Thanks"),
        ];
        let cards = drafts.map(|draft| proposed(&mut rig, &turn, draft));
        let other = named(&rig, "change.comment", "gitlab:mr:pay/api!119", "Thanks");
        let next = rig.ask(&turn, OBJECT, json!({"item": "gitlab:mr:pay/api!119"}));
        let turn = rig.start(next);
        let other = proposed(&mut rig, &turn, other);

        lab.lock().unwrap().push(0, NEXT);
        match by {
            "scan" => rig.scan(),
            "lookup" => {
                rig.ask(&turn, OBJECT, json!({"event": asked}));
            }
            _ => {
                assert_eq!(rig.approve(cards[1]), Status::Superseded);
            }
        }
        for card in cards {
            assert_eq!(rig.status(card), Status::Superseded, "{by}");
            let note = &rig.card(card).note;
            assert_eq!(note, "The merge request has new commits.", "{by}");
        }
        assert_eq!(rig.status(other), Status::Pending);
        let mut review = rig.reviews().concat();
        review.sort_unstable();
        assert_eq!(review, cards, "{by}");

        // The review is told, but it hasn't seen the commit.
        let tasks = rig.app.state.tasks.iter();
        let review = tasks.rev().find(|t| t.recheck.contains(&cards[0]));
        let turn = rig.start(review.unwrap().id);
        let comment = rig.action("change.comment", "Still fine", &[asked]);
        let card = proposed(&mut rig, &turn, comment);
        assert!(rig.card(card).target.contains(NEXT), "{by}");
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
        let approval = rig.action("change.approve", "approve", &[asked]);
        let said = rig.refused(&turn, approval);
        assert!(said.contains(COMMITS), "{by}: {said}");
    }
}

/// Sam pushes after your approval, before the app has sent it.
#[test]
fn a_commit_before_an_approved_draft_is_sent_is_told_too() {
    let (mut rig, lab, asked) = asked();
    let card = rig.lead("change.approve", "approve", &[asked]);
    rig.decide(card, true);
    lab.lock().unwrap().push(5, NEXT);
    rig.scan();
    assert_eq!(rig.sent(card), Status::Superseded);
    assert_eq!(rig.card(card).note, "The merge request has new commits.");
    let again = rig.review("change.comment", "I will look at it", &[asked]);
    assert!(rig.card(again).target.contains(NEXT));
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    assert_eq!(lab.lock().unwrap().writes.len(), 1);
}

/// A Lead without tools hears of it in another turn. If it still doesn't look, that is all.
#[test]
fn a_missing_look_leads_to_one_review() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let mut turn = rig.begin("Lead", asked);
    for more in [true, false] {
        let card = reply(&mut rig, turn, "change.approve", "approve", asked);
        assert_eq!(rig.status(card), Status::Superseded);
        assert_eq!(rig.card(card).note, "No agent has looked at this commit.");
        assert_eq!(rig.reviews(), Vec::from_iter(more.then_some([card])));
        let next = newest(&rig, "Lead").id;
        turn = rig.start(next);
    }
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// The Lead starts subagents and ends its turn.
fn spawned<const N: usize>(rig: &mut Rig, asked: Id) -> [Id; N] {
    let lead = rig.begin("Lead", asked);
    let start = |n: usize| {
        let label = format!("Review {n}");
        let args = json!({"label": label, "task": "Read it", "capability": "read_only"});
        ("spawn_subagent", args)
    };
    rig.call(&lead, (0..N).map(start).collect());
    ends(rig, &lead);
    let tasks = rig.app.state.tasks.iter();
    let own = tasks.filter(|t| t.parent == Some(lead.task.id));
    let own: Vec<_> = own.map(|t| t.id).collect();
    own.try_into().unwrap()
}
/// This one reads the changes. Returns the turn that has them and has yet to say what it thinks
/// of them.
fn reads(rig: &mut Rig, child: Id, asked: Id) -> Turn {
    let turn = rig.start(child);
    let next = rig.ask(&turn, DIFF, json!({"event": asked}));
    ends(rig, &turn);
    rig.start(next)
}
/// The person has one look once more.
fn again(rig: &mut Rig, one: &Turn, asked: Id) -> Turn {
    let (stream, parent) = (one.task.stream, one.task.parent);
    let mut id = 0;
    assert!(rig.app.change(|s| {
        let task = s.queue(stream, "Subagent", "Again".into(), vec![asked]);
        task.parent = parent;
        id = task.id;
        Ok(())
    }));
    reads(rig, id, asked)
}
fn delegated(rig: &mut Rig, asked: Id) -> Turn {
    let [child] = spawned(rig, asked);
    reads(rig, child, asked)
}
fn ends(rig: &mut Rig, turn: &Turn) {
    let output = AgentOutput::default();
    finish(rig, turn.task.id, output, Default::default());
}
/// The turn of the Lead that gets the report.
fn reported(rig: &mut Rig, child: &Turn) -> Turn {
    ends(rig, child);
    rig.start(newest(rig, "Lead").id)
}

/// The Lead answers with what its subagents have found out, but not before they have said it.
#[test]
fn what_a_subagent_reports_counts_for_a_lead_that_never_looked() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let approval = rig.action("change.approve", "approve", &[asked]);
    let child = delegated(&mut rig, asked);
    let lead = rig.begin("Lead", asked);
    let said = rig.refused(&lead, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    // The report is there, but this turn began before it.
    ends(&mut rig, &child);
    let said = rig.refused(&lead, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    let turn = rig.start(newest(&rig, "Lead").id);
    let card = proposed(&mut rig, &turn, approval.clone());
    goes_out(&mut rig, card, Policy::Always);

    // Not for a commit that came after it, nor for one that a subagent saw before it failed.
    lab.lock().unwrap().push(5, NEXT);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    let turn = rig.begin("Lead", commit);
    let comment = rig.action("change.comment", "I will look at it", &[asked]);
    let card = proposed(&mut rig, &turn, comment);
    assert!(rig.card(card).target.contains(NEXT));
    assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    let child = delegated(&mut rig, asked).task.id;
    assert!(rig.app.change(|s| {
        s.complete(child, Err("Claude Code ended early".into()));
        Ok(())
    }));
    let turn = rig.start(newest(&rig, "Lead").id);
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(COMMITS), "{said}");
    let child = delegated(&mut rig, asked);
    let turn = reported(&mut rig, &child);
    let card = proposed(&mut rig, &turn, approval.clone());
    goes_out(&mut rig, card, Policy::Always);
    assert_eq!(lab.lock().unwrap().writes[2].1["sha"], NEXT);

    // This one has read an earlier commit itself, and would take the new one for that.
    let turn = rig.begin("Lead", asked);
    let next = rig.ask(&turn, DIFF, json!({"event": asked}));
    rig.start(next);
    lab.lock().unwrap().push(0, &sha(3));
    let child = delegated(&mut rig, asked);
    let turn = reported(&mut rig, &child);
    let said = rig.refused(&turn, approval);
    assert!(said.contains(COMMITS), "{said}");
    assert_eq!(lab.lock().unwrap().writes.len(), 3);
}

/// The Lead can get other reports before the one about the changes.
#[test]
fn a_report_tells_only_what_it_is_about() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let approval = rig.action("change.approve", "approve", &[asked]);
    // One of two has looked, and the Lead waits for the other one.
    let [one, two] = spawned(&mut rig, asked);
    let one = reads(&mut rig, one, asked);
    ends(&mut rig, &one);
    let [other] = spawned(&mut rig, asked);
    let other = rig.start(other);
    let turn = reported(&mut rig, &other);
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    let two = rig.start(two);
    let lead = reported(&mut rig, &two);
    let card = proposed(&mut rig, &lead, approval.clone());
    goes_out(&mut rig, card, Policy::Always);

    // One looks again, while the Lead goes on with the first report.
    lab.lock().unwrap().push(5, NEXT);
    rig.scan();
    let again = again(&mut rig, &one, asked);
    let next = rig.ask(&lead, THREAD, json!({"event": asked}));
    ends(&mut rig, &lead);
    ends(&mut rig, &again);
    assert!(again.task.id < next);
    let lead = rig.start(next);
    let said = rig.refused(&lead, approval.clone());
    assert!(said.contains(COMMITS), "{said}");
    let turn = reported(&mut rig, &lead);
    let card = proposed(&mut rig, &turn, approval);
    goes_out(&mut rig, card, Policy::Always);
    assert_eq!(lab.lock().unwrap().writes[1].1["sha"], NEXT);
}

/// The turn of a Lead fails, and the person starts it again.
fn retried(rig: &mut Rig, id: Id) -> Id {
    assert!(rig.app.change(|s| {
        s.complete(id, Err("Claude Code stopped responding.".into()));
        Ok(())
    }));
    rig.command(Command::Retry(id));
    newest(rig, "Lead").id
}

/// What a subagent has found out since the first try isn't in the report.
#[test]
fn a_report_that_is_told_again_says_nothing_new() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let approval = rig.action("change.approve", "approve", &[asked]);
    let child = delegated(&mut rig, asked);
    ends(&mut rig, &child);
    // This one fails before the Lead has got it.
    let report = newest(&rig, "Lead").id;
    let lead = retried(&mut rig, report);
    let lead = rig.start(lead);
    let card = proposed(&mut rig, &lead, approval.clone());
    goes_out(&mut rig, card, Policy::Always);

    lab.lock().unwrap().push(5, NEXT);
    rig.scan();
    let child = again(&mut rig, &child, asked);
    let lead = retried(&mut rig, lead.task.id);
    ends(&mut rig, &child);
    let lead = rig.start(lead);
    let said = rig.refused(&lead, approval.clone());
    assert!(said.contains(COMMITS), "{said}");
    let turn = reported(&mut rig, &lead);
    let card = proposed(&mut rig, &turn, approval);
    goes_out(&mut rig, card, Policy::Always);
    assert_eq!(lab.lock().unwrap().writes[1].1["sha"], NEXT);
}

/// A subagent stops after it has got the changes. What it says about something else later is no
/// report of them, but it is once the person has started that turn again.
#[test]
fn a_look_counts_once_its_own_turn_reports() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let approval = rig.action("change.approve", "approve", &[asked]);
    let [child] = spawned(&mut rig, asked);
    let session = LeadSession {
        id: uuid::Uuid::from_u128(7),
        through: 0,
    };
    assert!(rig.app.change(|s| {
        let task = s.tasks.iter_mut().find(|t| t.id == child).unwrap();
        task.session = Some(session);
        Ok(())
    }));
    let child = reads(&mut rig, child, asked).task.id;
    rig.command(Command::Stop(child));
    let turn = rig.start(newest(&rig, "Lead").id);
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    ends(&mut rig, &turn);

    rig.command(Command::Continue(child, "What is next?".into()));
    let other = rig.start(newest(&rig, "Subagent").id);
    let turn = reported(&mut rig, &other);
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    ends(&mut rig, &turn);

    rig.command(Command::Retry(child));
    let child = rig.start(newest(&rig, "Subagent").id);
    let turn = reported(&mut rig, &child);
    let card = proposed(&mut rig, &turn, approval);
    goes_out(&mut rig, card, Policy::Always);
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], HEAD);
}

/// Another subagent's look is no look of this one, and an answer that never reached its agent is
/// none at all.
#[test]
fn a_look_counts_for_the_agent_that_got_the_answer() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let approval = rig.action("change.approve", "approve", &[asked]);
    let turn = rig.begin("Subagent", asked);
    let next = rig.ask(&turn, DIFF, json!({"event": asked}));
    // The answer is there, but its turn hasn't begun.
    for role in ["Lead", "Subagent"] {
        let other = rig.begin(role, asked);
        let said = rig.refused(&other, approval.clone());
        assert!(said.contains(LOOK), "{role}: {said}");
    }
    let said = rig.refused(&turn, approval.clone());
    assert!(said.contains(LOOK), "{said}");
    rig.start(next);
    let other = rig.begin("Subagent", asked);
    let said = rig.refused(&other, approval);
    assert!(said.contains(LOOK), "{said}");
    assert!(lab.lock().unwrap().writes.is_empty());
}

/// The bridge answers after the agent has been told that its lookup failed.
#[test]
fn an_answer_that_comes_too_late_is_no_look() {
    let item = "gitlab:mr:pay/api!118";
    let opened = json!({"id": item, "kind": "change.opened", "subject": item, "occurred_at": ago(60),
        "title": "Retry budget", "fields": {"head_sha": HEAD}});
    for role in ["Lead", "Subagent"] {
        let (check, events) = (["gitlab.head_sha"], vec![opened.clone()]);
        let (mut rig, desk) = desk(Source::GitLab, "change.approve", &check, events);
        permit(&mut rig, "object", Policy::Always);
        permit(&mut rig, "change.approve", Policy::Always);
        let event = rig.event("change.opened", "Retry budget");
        let turn = rig.begin(role, event);
        let read = asks(&mut rig, &turn, &json!({"event": event, "body": ""}));
        rig.app.reconcile_bridges(now() + 200);
        assert_eq!(rig.status(read), Status::Failed);
        finds(&mut rig, read, json!({"fields": {"head_sha": HEAD}}));
        let next = newest(&rig, role).id;
        let turn = rig.start(next);
        let said = &turn.input.answers[0].text;
        assert!(said.starts_with("Read failed"), "{said}");
        let approval = rig.action("change.approve", "approve", &[event]);
        let said = rig.refused(&turn, approval);
        assert!(said.contains(LOOK), "{role}: {said}");
        let seen = &desk.lock().unwrap().seen;
        assert!(seen.iter().all(|(path, _)| path != "/v1/actions"));
    }
}

/// A session goes on after a restart, and knows what it had read. A new one doesn't.
#[test]
fn a_session_keeps_what_it_was_told() {
    for role in ["Lead", "Subagent"] {
        let (mut rig, lab, asked) = asked();
        permit(&mut rig, "change.approve", Policy::Always);
        let approval = rig.action("change.approve", "approve", &[asked]);
        let turn = rig.resume(role, asked, 1);
        let next = rig.ask(&turn, DIFF, json!({"event": asked}));
        rig.start(next);
        reopen(&mut rig.app, rig.tmp.path());

        let turn = rig.resume(role, asked, 2);
        let said = rig.refused(&turn, approval.clone());
        assert!(said.contains(LOOK), "{role}: {said}");
        let turn = rig.resume(role, asked, 1);
        let card = proposed(&mut rig, &turn, approval.clone());
        goes_out(&mut rig, card, Policy::Always);

        lab.lock().unwrap().push(0, NEXT);
        rig.scan();
        reopen(&mut rig.app, rig.tmp.path());
        let turn = rig.resume(role, asked, 1);
        let said = rig.refused(&turn, approval);
        assert!(said.contains(COMMITS), "{role}: {said}");
    }
}

/// The comment is for !119, and cites !118.
#[test]
fn a_cited_merge_request_with_new_commits_is_told_at_once() {
    let (mut rig, lab, asked) = asked();
    let events = &rig.app.state.events;
    let mut opened = events.iter();
    let other = opened.find(|e| e.data.key == "gitlab:mr:pay/api!119");
    let other = other.unwrap().id;
    rig.link(&[other]);
    permit(&mut rig, "change.comment", Policy::Always);
    let turn = rig.begin("Lead", other);
    lab.lock().unwrap().push(5, NEXT);
    rig.scan();
    let draft = rig.action("change.comment", "See !118", &[other, asked]);
    let said = rig.refused(&turn, draft.clone());
    let why = "A merge request it cites has new commits. Look at its current version, then propose this again.";
    assert!(said.contains(why), "{said}");
    let card = proposed(&mut rig, &turn, draft);
    assert_eq!(rig.status(card), Status::Pending);
    assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);

    // An agent that gets the comment once more isn't told that a scan has refreshed it.
    let turn = rig.resume("Lead", other, 1);
    assert!(turn.input.events.iter().any(|e| e.id == asked));
    lab.lock().unwrap().change(|mr| mr["sha"] = json!(sha(3)));
    rig.scan();
    let turn = rig.resume("Lead", other, 1);
    let draft = rig.action("change.comment", "See !118 again", &[other, asked]);
    let said = rig.refused(&turn, draft);
    assert!(said.contains(why), "{said}");
}

/// The comment is for PAY-42, and cites PAY-43.
#[test]
fn a_cited_ticket_that_moved_is_told_at_once() {
    let (mut rig, _desk, [ticket, cited]) = reasons::boot();
    let turn = rig.begin("Lead", ticket);
    let moved = json!({"id": "jira:change:PAY-43:7", "kind": "ticket.transitioned",
        "subject": "jira:issue:PAY-43", "scope": "all", "occurred_at": ago(0),
        "fields": {"status": "Done"}});
    push(&mut rig, "/v1/events", json!({"events": [moved]}));
    let draft = rig.action("ticket.comment", "See PAY-43", &[ticket, cited]);
    let said = rig.refused(&turn, draft.clone());
    assert!(said.contains("A ticket it cites is now Done."), "{said}");
    let card = proposed(&mut rig, &turn, draft);
    assert_eq!(rig.status(card), Status::Pending);
}

/// What an agent cites without having got it counts as it was when the turn began. All events of a
/// merge request count for the same commit, also one that no scan has read again.
#[test]
fn a_cited_merge_request_counts_as_it_was_when_the_turn_began() {
    let mut lab = Lab::new();
    lab.note(DANA, 200, "Can you look at the retry loop?");
    let (mut rig, lab) = boot(lab);
    let asked = rig.event("change.commented", "retry loop");
    let [opened, other] = [118, 119].map(|n| {
        let mut events = rig.app.state.events.iter();
        let event = events.find(|e| e.data.key == format!("gitlab:mr:pay/api!{n}"));
        event.unwrap().id
    });
    rig.link(&[other]);
    permit(&mut rig, "change.comment", Policy::Always);
    let turn = rig.begin("Lead", other);
    lab.lock().unwrap().change(|mr| mr["sha"] = json!(NEXT));
    rig.scan();
    let head = |id: Id| {
        let e = rig.app.state.event(id).unwrap();
        e.data.target["v1"]["fields"]["head_sha"].clone()
    };
    assert_eq!([head(asked), head(opened)], [NEXT, HEAD]);
    let draft = rig.action("change.comment", "See !118", &[other, asked, opened]);
    let said = rig.refused(&turn, draft.clone());
    assert!(
        said.contains("A merge request it cites has new commits."),
        "{said}"
    );
    let turn = rig.begin("Subagent", other);
    let card = proposed(&mut rig, &turn, draft);
    goes_out(&mut rig, card, Policy::Always);

    // A comment that comes during the turn counts as it is then, and GitLab checks that too.
    permit(&mut rig, "change.comment", Policy::Ask);
    let turn = rig.begin("Subagent", other);
    lab.lock().unwrap().note(DANA, 5, "And the tests?");
    rig.scan();
    let late = rig.event("change.commented", "And the tests?");
    let draft = rig.action("change.comment", "Dana asks for tests", &[other, late]);
    let card = proposed(&mut rig, &turn, draft);
    let there = rig.lead("change.comment", "Good point", &[late]);
    lab.lock().unwrap().change(|mr| mr["sha"] = json!(sha(3)));
    assert_eq!(rig.approve(card), Status::Superseded);
    for (card, why) in [
        (card, "A merge request it cites has new commits."),
        (there, "The merge request has new commits."),
    ] {
        assert_eq!(rig.status(card), Status::Superseded);
        assert_eq!(rig.card(card).note, why);
    }
}

/// Sam moves the ticket after the lookup, or while the agent writes.
#[test]
fn a_ticket_that_moved_is_told_at_once() {
    let why = "The status is now Done. Look at its current version, then propose this again.";
    for level in LEVELS {
        for (kind, body, role) in [
            ("ticket.transition", "In Review", "Lead"),
            ("ticket.transition", "In Review", "Subagent"),
            ("ticket.comment", "I will finish it today", "Lead"),
        ] {
            let (mut rig, board, asked) = jira::asked();
            permit(&mut rig, "ticket.transition", level);
            permit(&mut rig, "ticket.comment", level);
            let mut turn = rig.begin(role, asked);
            let next = (role == "Lead").then(|| rig.ask(&turn, OBJECT, json!({"event": asked})));
            let done = json!({"name": "Done"});
            board.lock().unwrap().change("sam", "status", done, "Done");
            rig.scan();
            if let Some(next) = next {
                turn = rig.start(next);
            }
            let draft = rig.action(kind, body, &[asked]);
            let said = rig.refused(&turn, draft.clone());
            assert!(said.contains(why), "{kind} {level:?}: {said}");
            assert!(rig.reviews().is_empty());

            // It knows now, and may still want this. The person decides.
            let card = proposed(&mut rig, &turn, draft);
            assert_eq!(rig.status(card), Status::Pending, "{kind} {level:?}");
            assert!(rig.card(card).target.ends_with("Done"));
            assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);

            let next = rig.ask(&turn, OBJECT, json!({"event": asked}));
            let turn = rig.start(next);
            let comment = rig.action("ticket.comment", "Thanks", &[asked]);
            let card = proposed(&mut rig, &turn, comment);
            goes_out(&mut rig, card, level);
            assert_eq!(board.lock().unwrap().writes.len(), 2);
        }
    }
}

/// The discussion of a ticket shows how it is now, and so does a search.
#[test]
fn a_status_that_a_thread_or_a_search_shows_is_known() {
    for (tool, body) in [(THREAD, ""), ("bridge_read__*__search", "rounding")] {
        let (mut rig, board, asked) = jira::asked();
        permit(&mut rig, "ticket.comment", Policy::Always);
        let turn = rig.begin("Lead", asked);
        let done = json!({"name": "Done"});
        board.lock().unwrap().change("sam", "status", done, "Done");
        let next = rig.ask(&turn, tool, json!({"event": asked, "body": body}));
        // This one was told nothing yet.
        let comment = rig.action("ticket.comment", "Thanks", &[asked]);
        let said = rig.refused(&turn, comment.clone());
        assert!(said.contains("The status is now Done."), "{said}");
        let turn = rig.start(next);
        let card = proposed(&mut rig, &turn, comment);
        assert!(rig.card(card).target.ends_with("Done"));
        goes_out(&mut rig, card, Policy::Always);
    }
}

/// The transition itself is news. Then the agent can go on at once.
#[test]
fn a_ticket_move_that_starts_the_turn_is_known() {
    let (mut rig, board, asked) = jira::asked();
    permit(&mut rig, "ticket.comment", Policy::Always);
    let turn = rig.begin("Lead", asked);
    let next = rig.ask(&turn, OBJECT, json!({"event": asked}));
    rig.start(next);
    let done = json!({"name": "Done"});
    board.lock().unwrap().change("sam", "status", done, "Done");
    rig.scan();
    let moved = rig.event("ticket.transitioned", "Done");
    rig.link(&[moved]);
    let turn = rig.begin("Lead", moved);
    let comment = rig.action("ticket.comment", "Thanks", &[asked]);
    let card = proposed(&mut rig, &turn, comment);
    assert!(rig.card(card).target.ends_with("Done"));
    goes_out(&mut rig, card, Policy::Always);
}

#[test]
fn inline_review_loads_code_without_an_agent_diff_or_another_turn() {
    use crate::live::tests::notices::{card, review_commands};
    let (mut rig, lab, asked) = asked();
    let id = rig.look_up("object", "Lead", asked, "change.comment", LINE);
    let before = rig.app.state.clone();
    let commands = review_commands(&before, id);
    let [
        Command::ReviewDiff {
            id: pid,
            revision,
            explicit: false,
        },
    ] = commands.as_slice()
    else {
        panic!("opening the card should request its diff once");
    };
    assert_eq!(*pid, id);
    rig.app.review_diff(id, revision + 1, false);
    assert!(rig.app.state.review_diffs.is_empty());
    rig.app.review_diff(id, *revision, false);
    let request = rig.app.state.review_diffs[0].request.clone();
    rig.app.review_diff(id, *revision, false);
    assert_eq!(rig.app.state.review_diffs.len(), 1);
    assert_eq!(rig.app.state.review_diffs[0].request, request);
    rig.wait(|s| !matches!(s.review_diffs[0].state, DiffState::Loading { .. }));
    let s = &rig.app.state;
    assert_eq!(s.proposals, before.proposals);
    assert_eq!(s.tasks, before.tasks);
    assert_eq!(s.messages, before.messages);
    assert!(
        serde_json::to_value(s.as_ref())
            .unwrap()
            .get("review_diffs")
            .is_none()
    );
    assert!(review_commands(s, id).is_empty());
    let view = card(s, id);
    assert!(
        view.page()
            .iter()
            .any(|line| line.contains("while true { send() }")),
        "{:?}",
        view.page()
    );
    assert!(lab.lock().unwrap().writes.is_empty());
    assert_eq!(rig.approve(id), Status::Sent);
}

#[test]
fn inline_review_respects_read_permission_and_rejects_a_different_head() {
    use crate::live::tests::notices::{card, press, review_commands};
    let (mut rig, lab, asked) = asked();
    let turn = rig.begin("Lead", asked);
    let next = rig.ask(&turn, OBJECT, json!({"event": asked}));
    let turn = rig.start(next);
    let draft = named(&rig, "change.comment", "gitlab:mr:pay/api!118", LINE);
    let id = proposed(&mut rig, &turn, draft);
    let rev = rig.card(id).revision;
    permit(&mut rig, "change.diff", Policy::Never);
    assert!(review_commands(&rig.app.state, id).is_empty());
    rig.app.review_diff(id, rev, true);
    assert!(rig.app.state.review_diffs.is_empty());
    permit(&mut rig, "change.diff", Policy::Ask);
    assert!(review_commands(&rig.app.state, id).is_empty());
    rig.app.review_diff(id, rev, false);
    assert!(rig.app.state.review_diffs.is_empty());
    let cmd = press(&rig.app.state, id, "Load diff");
    assert!(matches!(cmd, Command::ReviewDiff { explicit: true, .. }));
    lab.lock().unwrap().push(0, NEXT);
    rig.app.review_diff(id, rev, true);
    rig.wait(|s| !matches!(s.review_diffs[0].state, DiffState::Loading { .. }));
    assert!(matches!(
        rig.app.state.review_diffs[0].state,
        DiffState::HeadChanged
    ));
    assert_eq!(rig.status(id), Status::Pending);
    let view = card(&rig.app.state, id);
    assert!(view.page().contains(&"Line 2"));
    assert!(
        view.page()
            .contains(&"The current diff is for a different commit.")
    );
    assert!(!view.page().iter().any(|line| line.contains("while true")));
    assert!(review_commands(&rig.app.state, id).is_empty());
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn inline_review_reuses_a_matching_lookup_but_fetches_after_a_push() {
    use crate::live::tests::notices::{card, review_commands};
    let (mut rig, lab, asked) = asked();
    let turn = rig.begin("Lead", asked);
    let next = rig.ask(&turn, DIFF, json!({"event": asked}));
    let turn = rig.start(next);
    let first = rig.propose(&turn, "change.comment", LINE, &[asked]);
    assert!(review_commands(&rig.app.state, first).is_empty());
    assert!(
        card(&rig.app.state, first)
            .page()
            .iter()
            .any(|line| line.contains("while true"))
    );

    lab.lock().unwrap().push(0, NEXT);
    rig.scan();
    let second = rig.look_up("object", "Lead", asked, "change.comment", LINE);
    assert!(matches!(
        review_commands(&rig.app.state, second).as_slice(),
        [Command::ReviewDiff { id, explicit: false, .. }] if *id == second
    ));
    assert!(
        !card(&rig.app.state, second)
            .page()
            .iter()
            .any(|line| line.contains("while true"))
    );
}
