//! What agents can name and act on, and exactly where that lands.
use super::{lab::*, *};
use crate::domain::Item;

/// Everything the agent proposes for an item. Nothing in the workstream is about it.
fn target(p: &Proposal) -> (Status, &str) {
    (p.status.clone(), p.target.as_str())
}
/// A path of the made-up GitLab. It knows the project by its path and its number.
fn api(path: &str) -> String {
    format!("projects/3/merge_requests/{path}")
}

/// A Lead that is asked about something reads it and acts on it, although no event of that
/// bridge is in the workstream.
#[test]
fn agents_can_find_read_and_act_on_items_that_are_not_linked() {
    if !child("items::agents_can_find_read_and_act_on_items_that_are_not_linked") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    // Newer than the last scan, so nothing is known of it.
    lab.world
        .lock()
        .unwrap()
        .mr(131, 19, &[], "Cache the fee table", 4000);
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first:
    for e in answered().get("events", []): (home / "hit").write_text(str(e["id"]))
    return note("answer", answered())
mr, ask = "gitlab:mr:pay/api!131", data["task"]
if ask == "Approve": note("approve", draft({gl}, "change.approve", item=mr))
if ask == "Comment": note("comment", draft({gl}, "change.comment", item=mr, body="Looks good"))
if ask == "Find": note("search", read({gl}, "search", body="fee table"))
if ask == "Read":
    for kind in ["object", "thread", "change.diff"]: note(kind, read({gl}, kind, item=mr))
if ask == "Read the hit": note("hit", read({gl}, "object", event=int((home / "hit").read_text())))
"##
    ));
    // Nobody can approve a commit that nobody has seen.
    lab.say("Approve");
    assert_eq!(lab.settle(|_| None), []);
    let why = lab.last("approve");
    assert!(why.starts_with("refused: "), "{why}");
    assert!(why.contains("Look it up with object first"), "{why}");

    lab.say("Read");
    lab.settle(|_| None);
    for kind in ["object", "thread", "change.diff"] {
        assert!(lab.last(kind).contains("proposal_id"), "{}", lab.last(kind));
    }
    let answers = lab.notes("answer").join("\n");
    assert!(answers.contains(r#""head_sha":"#) && answers.contains("src/client.rs"));
    let reads = lab.world.lock().unwrap().reads.join("\n");
    assert!(reads.contains(&api("131/approvals")), "{reads}");

    lab.say("Approve");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{}", lab.last("approve"));
    let (status, text) = target(&cards[0]);
    assert_eq!(status, Status::Pending);
    for line in [
        "Team GitLab · https://gitlab.example.com · 42",
        "Cache the fee table",
        "gitlab:mr:pay/api!131",
        SHA,
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    assert_eq!(cards[0].note, "Not linked to this workstream.");
    lab.say("Comment");
    let more = lab.settle(|_| None);
    assert_eq!(more.len(), 1, "{}", lab.last("comment"));
    for p in cards.iter().chain(&more) {
        lab.decide(p, true);
    }
    lab.settle(|_| None);
    let posts = lab.world.lock().unwrap().posts.clone();
    let paths: Vec<_> = posts.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, [api("131/approve"), api("131/notes")]);
    assert_eq!(posts[0].1["sha"], SHA);
    assert_eq!(posts[1].1["body"], "Looks good");

    // A search needs no item at all, and its hits can be named by their number.
    lab.say("Find");
    lab.settle(|_| None);
    assert!(
        lab.last("search").contains("proposal_id"),
        "{}",
        lab.last("search")
    );
    assert!(lab.last("answer").contains("Cache the fee table"));
    let hit = lab.event("gitlab:mr:pay/api!131");
    assert!(hit.links.is_empty() && !hit.pending);
    let before = lab.world.lock().unwrap().reads.len();
    lab.say("Read the hit");
    lab.settle(|_| None);
    assert!(
        lab.last("hit").contains("proposal_id"),
        "{}",
        lab.last("hit")
    );
    let reads = lab.world.lock().unwrap().reads[before..].join("\n");
    assert!(reads.contains(&api("131/approvals")), "{reads}");
}

/// Tickets, messages and channels, through the declarations and checks of the real bridges.
#[test]
fn every_bridge_takes_an_item_by_its_reference() {
    if !child("items::every_bridge_takes_an_item_by_its_reference") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let issue = |call: &p::RequestCall| {
        let item = call.params["ref"].clone();
        if call.kind.as_str() == "object" {
            Answered::result(json!({"ref":item,"title":"Fees are wrong",
                "url":"https://tracker.example.com/1","fields":{"status":"In Progress"}}))
        } else {
            Answered::events(vec![])
        }
    };
    let thread = |_: &p::RequestCall| {
        let mut m = message(10, "Is the budget shared?");
        m["location"]["label"] = json!("#payments");
        Answered::events(vec![serde_json::from_value(m).unwrap()])
    };
    let (jira, tickets) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), issue);
    let (sentry, errors) = lab.join(Source::Sentry, sentry_bridge::SentryBridge::new(), issue);
    let (slack, chats) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), thread);
    lab.permit_lookups(Policy::Always);
    let root = "slack:msg:C0PAY00001:1797328810.000100";
    lab.plan(&format!(
        r##"
if not first: return
ask, issue, error, root = data["task"], "jira:issue:PAY-77", "sentry:issue:4500123", "{root}"
def go(row): note(ask, row)
if ask == "Look":
    for bridge, item in [({jira}, issue), ({sentry}, error)]:
        go(read(bridge, "object", item=item))
    go(read({jira}, "thread", item="jira:comment:PAY-77:10042"))
    go(read({slack}, "thread", item=root))
else:
    for bridge, item in [({jira}, issue), ({sentry}, error)]:
        go(draft(bridge, "ticket.comment", item=item, body="On it"))
    go(draft({jira}, "ticket.transition", item=issue, body="Done"))
    go(draft({jira}, "ticket.assign", item=issue, body="me"))
    go(draft({slack}, "message.reply", item=root, body="It is"))
    go(draft({slack}, "message.react", item=root, body="eyes"))
    go(draft({slack}, "message.send", item="slack:channel:C0OPS00001", body="Deploying"))
    go(draft({slack}, "message.send", item="slack:user:U0DANA0001", body="Hi"))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Act");
    let cards = lab.settle(|_| Some(true));
    for ask in ["Look", "Act"] {
        for row in lab.notes(ask) {
            assert!(row.contains("proposal_id"), "{ask}: {row}");
        }
    }
    assert_eq!(cards.len(), 8);
    assert!(
        cards
            .iter()
            .all(|p| p.note == "Not linked to this workstream.")
    );
    let sent = |seen: &Seen, what: &str| {
        let seen = seen.lock().unwrap();
        let rows = seen.iter().filter(|(k, _)| *k == what);
        rows.map(|(_, v)| v.clone()).collect::<Vec<_>>()
    };
    let refs = |seen| {
        let rows = sent(seen, "request").into_iter();
        rows.map(|r| r["params"]["ref"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        refs(&tickets),
        ["jira:issue:PAY-77", "jira:comment:PAY-77:10042"]
    );
    assert_eq!(refs(&errors), ["sentry:issue:4500123"]);
    assert_eq!(refs(&chats), [root]);
    let acts = |seen| {
        let rows = sent(seen, "act").into_iter();
        rows.map(|r| r["payload"].clone()).collect::<Vec<_>>()
    };
    let me = acts(&tickets)[2]["assignee"].clone();
    assert_eq!(
        acts(&tickets),
        [
            json!({"ticket":"jira:issue:PAY-77","text":"On it"}),
            json!({"ticket":"jira:issue:PAY-77","to_status":"Done"}),
            json!({"ticket":"jira:issue:PAY-77","assignee":me}),
        ]
    );
    assert_eq!(
        sent(&tickets, "act")[0]["checks"]["jira.ticket_status"],
        json!({"ticket":"jira:issue:PAY-77","status":"In Progress"})
    );
    assert_eq!(
        acts(&errors),
        [json!({"ticket":"sentry:issue:4500123","text":"On it"})]
    );
    assert_eq!(
        acts(&chats),
        [
            json!({"in":root,"text":"It is"}),
            json!({"on":root,"emoji":"eyes"}),
            json!({"to":"slack:channel:C0OPS00001","text":"Deploying"}),
            json!({"to":"slack:user:U0DANA0001","text":"Hi"}),
        ]
    );
}

/// The permission decides about the workstream's own items. An agent never writes to anything
/// else without you.
#[test]
fn an_action_outside_the_workstream_always_waits_for_you() {
    if !child("items::an_action_outside_the_workstream_always_waits_for_you") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (jira, _) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), nothing);
    let mut tickets = ["PAY-42", "PAY-43", "PAY-77"].map(|key| ticket(key, "Fees"));
    for t in &mut tickets {
        t["occurred_at"] = json!(ago(100));
    }
    lab.push(jira, tickets.to_vec());
    let linked = lab.link("jira:issue:PAY-42");
    // Not sorted yet, but about an issue that is linked.
    let cited = lab.link("jira:issue:PAY-43");
    let mut comment = ticket("PAY-43", "Fees");
    comment["id"] = json!("jira:comment:PAY-43:10042");
    comment["kind"] = json!("ticket.commented");
    lab.push(jira, vec![comment]);
    let comment = lab.event("jira:comment:PAY-43:10042").id;
    let other = lab.event("jira:issue:PAY-77").id;
    let mut turn = 0;
    lab.app.change(|s| {
        let about = (jira, "jira:issue:PAY-90");
        turn = looked(s, s.streams[0].id, about, stale::STATUS, "In Progress");
        Ok(())
    });
    let named = |id: &str| {
        let mut a = Action::default();
        a.aim.item = Some(Item {
            connection: jira,
            id: id.into(),
            ..Default::default()
        });
        a.aim.turn = Some(turn);
        a
    };
    let on = |event| Action {
        event,
        ..Default::default()
    };
    let stream = lab.stream;
    for policy in [Policy::Always, Policy::Countdown(30)] {
        lab.permit(jira, "ticket.comment", policy);
        let status = |a: Action, what: &str| {
            let mut s = (*lab.app.state).clone();
            let n = s.proposals.len();
            let a = Action {
                kind: "ticket.comment".into(),
                body: "On it".into(),
                ..a
            };
            s.suggest_action(stream, a, false, false).unwrap();
            assert_eq!(s.proposals.len(), n + 1, "{policy:?}: no card for {what}");
            s.proposals[n].status.clone()
        };
        let alone = |s| matches!(s, Status::Sending | Status::Countdown(_));
        assert!(alone(status(on(linked), "a linked event")), "{policy:?}");
        assert!(alone(status(on(comment), "its comment")), "{policy:?}");
        assert_eq!(status(on(other), "another event"), Status::Pending);
        assert_eq!(
            status(named("jira:issue:PAY-90"), "a name"),
            Status::Pending
        );
    }

    // The JSON of a bridge's own kind can name something else than the event given with it.
    let (echo, _) = lab.join(Source::Sentry, Mock(Default::default()), nothing);
    let place = json!({"text":"Mark this","location":{"ref":"echo:room:1","label":"Room"}});
    let row = occurrence("echo:msg:1", "message.channel", "echo:msg:1", place);
    lab.push(echo, vec![row]);
    let message = lab.link("echo:msg:1");
    lab.permit(echo, "x.echo.mark", Policy::Always);
    for (name, waits) in [("done", false), ("echo:msg:1", false), ("echo:msg:2", true)] {
        let mut s = (*lab.app.state).clone();
        let mark = Action {
            kind: "x.echo.mark".into(),
            body: json!({"name":name}).to_string(),
            ..on(message)
        };
        s.suggest_action(stream, mark, false, false).unwrap();
        let status = &s.proposals.last().unwrap().status;
        assert_eq!(*status == Status::Pending, waits, "{name}: {status:?}");
    }

    // Unlinking the issue takes the permission back, and so does unlinking what the draft cites.
    for (event, why) in [
        (linked, "Event is no longer linked"),
        (cited, "Supporting evidence is no longer linked"),
    ] {
        let mut s = (*lab.app.state).clone();
        let draft = Action {
            kind: "ticket.comment".into(),
            body: "On it".into(),
            depends_on: vec![cited],
            ..on(linked)
        };
        s.suggest_action(stream, draft, false, false).unwrap();
        let p = s.proposals.last().unwrap().clone();
        assert_eq!(s.check_dispatch(&p), Ok(()));
        let e = s.events.iter_mut().find(|e| e.id == event).unwrap();
        e.links.clear();
        assert_eq!(s.check_dispatch(&p), Err(why.into()));
    }
}

/// An approval is for this item, account, permission and text, and for as long as they hold.
#[test]
fn an_approved_action_on_a_named_item_is_checked_like_any_other() {
    if !child("items::an_approved_action_on_a_named_item_is_checked_like_any_other") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (slack, chats) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    lab.plan(&format!(
        r##"note("send", draft({slack}, "message.send", item="slack:channel:C0OPS00001", body="Deploying"))"##
    ));
    lab.say("Tell them");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{}", lab.last("send"));
    let p = cards[0].clone();
    assert!(p.item.is_some() && p.outside);
    assert_eq!(reloaded(&p), p);
    let check = |change: &dyn Fn(&mut State)| {
        let mut s = (*lab.app.state).clone();
        change(&mut s);
        let p = s.proposal(p.id).unwrap().clone();
        (p.status.clone(), s.check_dispatch(&p))
    };
    let row = |s: &mut State| s.proposals.iter().position(|q| q.id == p.id).unwrap();
    let c = |s: &mut State| s.connections.iter().position(|c| c.id == slack).unwrap();
    assert_eq!(check(&|_| ()), (Status::Pending, Ok(())));
    type Broken<'a> = (&'a str, &'a dyn Fn(&mut State));
    let broken: [Broken; 10] = [
        ("paused", &|s| {
            let i = c(s);
            s.connections[i].enabled = false;
        }),
        ("new settings", &|s| {
            let i = c(s);
            s.connections[i].revision += 1;
        }),
        ("another account", &|s| {
            let i = c(s);
            s.connections[i].account = "sam".into();
        }),
        ("no longer offered", &|s| {
            let i = c(s);
            s.connections[i].actions.clear();
        }),
        ("another meaning", &|s| {
            let i = c(s);
            let mut h = json!(s.connections[i].wire.as_ref().unwrap().hello);
            let kinds = h["action_kinds"].as_array_mut().unwrap();
            let send = kinds.iter_mut().find(|k| k["kind"] == "message.send");
            send.unwrap()["description"] = json!("Sends it to everyone");
            let hello = serde_json::to_vec(&h).unwrap();
            let hello = ingest::decode("/v1/hello", &hello, 0).unwrap();
            ingest::apply(s, slack, hello).unwrap();
        }),
        ("another channel", &|s| {
            let i = row(s);
            s.proposals[i].item.as_mut().unwrap().id = "slack:channel:C0ALL00001".into();
        }),
        ("another text", &|s| {
            let i = row(s);
            s.proposals[i].body = "Deployed".into();
        }),
        ("archived", &|s| {
            let i = s.streams.iter().position(|w| w.id == p.stream).unwrap();
            s.streams[i].archived = true;
        }),
        ("unresolved", &|s| {
            let id = s.id();
            let mut earlier = s.proposal(p.id).unwrap().clone();
            (earlier.id, earlier.status) = (id, Status::Unknown);
            earlier.body = "Something else".into();
            s.proposals.push(earlier);
        }),
        ("no bridge", &|s| {
            let i = c(s);
            s.connections.remove(i);
        }),
    ];
    for (what, change) in broken {
        let (status, checked) = check(change);
        assert!(checked.is_err() || status == Status::Superseded, "{what}");
    }
    let (status, checked) = check(&|s| {
        s.command(Command::Policy(slack, "message.send".into(), Policy::Never))
            .unwrap();
    });
    assert_ne!(status, Status::Pending, "turned off");
    assert!(checked.is_err());

    // Whatever arrives after the approval, the message goes where the card said.
    lab.decide(&p, true);
    let mut m = message(10, "Moved to slack:channel:C0ALL00001");
    m["location"] = json!({"ref":"slack:channel:C0ALL00001","label":"#ops"});
    lab.push(slack, vec![m]);
    lab.settle(|_| None);
    let seen = chats.lock().unwrap().clone();
    let sent: Vec<_> = seen.iter().map(|(_, v)| v["payload"].clone()).collect();
    assert_eq!(
        sent,
        [json!({"to":"slack:channel:C0OPS00001","text":"Deploying"})]
    );
}

/// You may loosen a permission while an agent is at work. It asked under the old one, so the new
/// one is for its next turn.
#[test]
fn a_permission_changed_during_a_turn_is_for_the_next_one() {
    if !child("items::a_permission_changed_during_a_turn_is_for_the_next_one") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    // Events are stored for !118. Nothing is known of !131.
    let mut world = lab.world.lock().unwrap();
    world.mr(131, 19, &[], "Cache the fee table", 4000);
    drop(world);
    lab.plan(&format!(
        r##"
import time
if not first: return
note("started", True)
while not (home / "go").exists(): time.sleep(.01)
for iid in [118, 131]: note("look", read({gl}, "object", item="gitlab:mr:pay/api!%d" % iid))
"##
    ));
    lab.say("Look");
    lab.run_until("agent", |lab| !lab.notes("started").is_empty());
    lab.permit(gl, "object", Policy::Always);
    std::fs::write(home().join("go"), "").unwrap();
    lab.settle(|_| None);
    for why in lab.notes("look") {
        let says = "refused: The person changed the settings";
        assert!(why.starts_with(says), "{why}");
    }
    assert_eq!(lab.app.state.proposals.len(), 0);
    lab.say("Look");
    lab.settle(|_| None);
    let answers = lab.notes("look").split_off(2);
    assert_eq!(answers.len(), 2);
    assert!(
        answers.iter().all(|a| a.contains("proposal_id")),
        "{answers:?}"
    );
}

/// A refusal says what is wrong with the call and what to do instead.
#[test]
fn a_target_that_cannot_be_used_is_refused_with_a_reason() {
    if !child("items::a_target_that_cannot_be_used_is_refused_with_a_reason") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (jira, _) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), nothing);
    let mut gone = ticket("PAY-43", "Gone");
    gone["deleted"] = json!(true);
    lab.push(jira, vec![ticket("PAY-42", "Retry budget"), gone]);
    let (issue, gone) = (lab.link("jira:issue:PAY-42"), lab.link("jira:issue:PAY-43"));
    let review = lab.link("gitlab:note:pay/api!118:902");
    // From before you removed these bridges. One of them is back as another connection.
    let mut old = [review, issue, review].map(|id| lab.app.state.event(id).unwrap().clone());
    lab.app.change(|s| {
        for e in &mut old {
            (e.id, e.connection) = (s.id(), 9999);
        }
        // This one is from another server with a project of that name.
        let mut c = s.connection(gl).unwrap().clone();
        (c.id, c.name, c.enabled) = (9998, "Partner GitLab".into(), false);
        s.connections.push(c);
        old[2].connection = 9998;
        s.events.extend(old.clone());
        Ok(())
    });
    let [before, elsewhere, partner] = old.map(|e| e.id);
    lab.permit(gl, "thread", Policy::Never);
    lab.permit(jira, "object", Policy::Ask);
    let mr = r#"item="gitlab:mr:pay/api!118""#;
    let rows = [
        // (the call, what the answer has to say)
        (
            format!("read({gl}, 'object')"),
            "Use the number of an event or the item's reference, such as gitlab:mr:group/project!123",
        ),
        (
            format!("read({gl}, 'object', item='!118')"),
            "!118 isn't an item of Team GitLab. Use the number",
        ),
        (
            format!("read({gl}, 'object', item='jira:issue:PAY-42')"),
            "jira:issue:PAY-42 isn't an item of Team GitLab",
        ),
        (
            format!("read({jira}, 'object', item='jira:issue:PAY-42\\n')"),
            "",
        ),
        (
            format!("read({jira}, 'object', item='jira:issue:PAY\\u202e-42')"),
            "isn't an item of Team Jira",
        ),
        (
            format!("read({gl}, 'object', item='gitlab:mr:pay')"),
            "Team GitLab can't use this. ref: not a GitLab ref to an MR or a pipeline",
        ),
        (
            format!("read({gl}, 'change.diff', item='gitlab:commit:pay/api@abc')"),
            "Team GitLab can't use this. ref: not a GitLab ref to an MR",
        ),
        (
            format!("read({gl}, 'object', event=99999)"),
            "There is no event #99999",
        ),
        (
            format!("read({gl}, 'object', event={issue})"),
            "is from another bridge. Use the tools of connection-",
        ),
        (
            format!("read({gl}, 'object', event={before})"),
            "came from a bridge that isn't connected now. Name its item gitlab:mr:pay/api!118 instead.",
        ),
        (
            format!("read({gl}, 'object', event={elsewhere})"),
            "is from a bridge that isn't connected now.",
        ),
        (
            format!("read({gl}, 'object', event={partner})"),
            "is from Partner GitLab, which is paused, offline or signed out. Try again later.",
        ),
        (
            format!("read({jira}, 'object', event={gone})"),
            "was deleted at the source",
        ),
        (
            format!("read({gl}, 'object', event={review}, {mr})"),
            "Give either event or item, not both",
        ),
        (
            format!("read({gl}, 'search', body=' ')"),
            "Put what to search for in body",
        ),
        (
            format!("draft({gl}, 'change.comment', {mr})"),
            "Put the text or the new value in body",
        ),
        (
            format!("draft({gl}, 'change.approve', {mr}, body='Nice')"),
            "An approval has no text",
        ),
        (
            format!("draft({jira}, 'ticket.comment', event={issue}, body='Hi', in_reply_to=4)"),
            "Only change.comment takes in_reply_to",
        ),
        (
            format!(
                "draft({jira}, 'ticket.comment', event={issue}, body='Hi', depends_on=[99999])"
            ),
            "depends_on takes the numbers of stored events",
        ),
        (
            format!("draft({jira}, 'ticket.comment', item='jira:issue:PAY-99', body='Hi')"),
            "Look it up with object first",
        ),
        (
            format!("draft({jira}, 'ticket.assign', event={issue}, body='Dana')"),
            "Invalid action payload. payload.assignee: ",
        ),
        (
            format!(
                "call('propose_action', bridge='connection-{gl}', kind='change.open', payload=dict({mr}), why_now='Asked', sources=[])"
            ),
            "",
        ),
        (
            format!(
                "propose({gl}, 'change.open', [dict(bridge='connection-{jira}', id='jira:issue:PAY-42')], {mr}, body='x')"
            ),
            "Team GitLab doesn't offer change.open",
        ),
        (
            format!(
                "propose({gl}, 'change.comment', [dict(bridge='connection-{jira}', id='jira:issue:PAY-9')], {mr}, body='x')"
            ),
            "No stored event matches the source jira:issue:PAY-9",
        ),
        (
            format!(
                "propose(77, 'change.comment', [dict(bridge='connection-{jira}', id='jira:issue:PAY-42')], {mr}, body='x')"
            ),
            "There is no bridge connection-77",
        ),
    ];
    let calls: Vec<_> = rows
        .iter()
        .map(|(call, _)| format!("note('row', {call})"))
        .collect();
    lab.plan(&format!(
        "note('thread', tool('bridge_read', {gl}, 'thread') in tools)\n{}",
        calls.join("\n")
    ));
    lab.say("Try");
    let cards = lab.settle(|_| None);
    let answers = lab.notes("row");
    assert_eq!(answers.len(), rows.len());
    for ((call, says), answer) in rows.iter().zip(&answers) {
        if !says.is_empty() {
            assert!(answer.starts_with("refused: "), "{call}: {answer}");
        }
        assert!(answer.contains(says), "{call}: {answer}");
    }
    // The one with only a line break at the end is what it says.
    assert_eq!(cards.len(), 1, "{cards:#?}");
    assert_eq!(cards[0].change, Change::Read("object".into()));
    assert_eq!(lab.last("thread"), "false", "Never isn't even offered");
    assert_eq!(lab.app.state.notice, "");
}

/// The changes and the discussion of a pipeline are those of its merge request.
#[test]
fn a_pipeline_leads_to_its_merge_request() {
    if !child("items::a_pipeline_leads_to_its_merge_request") {
        return;
    }
    let mut world = World::review();
    world.mr(120, 42, &[], "Fix login", 50);
    world.pipeline(120, 77, "failed");
    let mut lab = Lab::new(world);
    let (gl, event) = (lab.gitlab, lab.link("gitlab:pipeline:pay/api#77:"));
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
if data["task"] == "Look":
    for kind in ["thread", "change.diff", "object"]: note("look", read({gl}, kind, event={event}, body=""))
    return
if data["task"] != "Answer": return
note("draft", draft({gl}, "change.comment", event={event}, body="The test is flaky"))
note("draft", draft({gl}, "change.approve", event={event}, body=""))
"##
    ));
    let before = lab.world.lock().unwrap().reads.len();
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Answer");
    let cards = lab.settle(|_| Some(true));
    for row in lab.notes("look").iter().chain(&lab.notes("draft")) {
        assert!(row.contains("proposal_id"), "{row}");
    }
    assert_eq!(cards.len(), 2);
    for p in &cards {
        let (_, text) = target(p);
        for line in ["!120 Fix login", "gitlab:mr:pay/api!120", SHA] {
            assert!(text.contains(line), "{line} in {text}");
        }
        assert!(!text.contains("pipeline"), "{text}");
        assert_eq!(p.events, [event]);
    }
    let states = lab.app.state.proposals.iter().map(|p| (&p.status, &p.note));
    let states: Vec<_> = states.collect();
    assert!(
        states.iter().all(|(s, _)| **s == Status::Sent),
        "{states:?}"
    );
    let world = lab.world.lock().unwrap();
    let paths: Vec<_> = world.posts.iter().map(|(path, _)| path.clone()).collect();
    assert_eq!(paths, [api("120/notes"), api("120/approve")]);
    let reads = world.reads[before..].join("\n");
    for path in [
        api("120/discussions"),
        api("120/versions"),
        "projects/pay%2Fapi/pipelines/77?".into(),
    ] {
        assert!(reads.contains(&path), "{path} in {reads}");
    }
}

/// A branch's pipeline has no merge request to comment on. That is said before you see a card.
#[test]
fn a_pipeline_without_a_merge_request_is_refused_at_once() {
    if !child("items::a_pipeline_without_a_merge_request_is_refused_at_once") {
        return;
    }
    let mut world = World::review();
    world.mr(120, 42, &[], "Fix login", 50);
    world.pipeline(120, 77, "failed");
    let mut lab = Lab::new(world);
    let gl = lab.gitlab;
    lab.push(
        gl,
        vec![occurrence(
            "gitlab:pipeline:pay/api#78:1",
            "pipeline.failed",
            "gitlab:pipeline:pay/api#78",
            json!({"title":"Pipeline failed","subject_title":"Pipeline #78","fields":{"status":"failed"},
                "refs":["gitlab:commit:pay/api@a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"]}),
        )],
    );
    let event = lab.link("gitlab:pipeline:pay/api#78:");
    lab.permit(gl, "object", Policy::Ask);
    lab.plan(&format!(
        r##"
for kind in ["thread", "change.diff"]:
    note("no", read({gl}, kind, event={event}, body=""))
    note("no", read({gl}, kind, item="gitlab:pipeline:pay/api#78"))
    note("unknown", read({gl}, kind, item="gitlab:pipeline:pay/api#79"))
for kind, body in [("change.comment", "Flaky"), ("change.approve", "")]:
    note("no", draft({gl}, kind, event={event}, body=body))
note("object", read({gl}, "object", event={event}, body=""))
note("can", event({event})["capabilities"])
"##
    ));
    lab.say("Look");
    let cards = lab.settle(|_| None);
    let changes: Vec<_> = cards.iter().map(|p| p.change.clone()).collect();
    assert_eq!(changes, [Change::Read("object".into())]);
    let no = lab.notes("no");
    assert_eq!(no.len(), 6);
    for row in &no {
        assert_eq!(
            row,
            "refused: This pipeline doesn't belong to a merge request. Name a merge request, such as gitlab:mr:group/project!123."
        );
    }
    for row in &lab.notes("unknown") {
        assert!(row.contains("Armageddon doesn't know the merge request of gitlab:pipeline:pay/api#79. Name the merge request"), "{row}");
    }
    assert!(lab.last("object").contains("proposal_id"));
    assert_eq!(lab.last("can"), r#"["read:object","read:search"]"#);
}

/// The search that found a log line isn't the line.
#[test]
fn a_log_line_is_looked_up_by_its_own_reference() {
    if !child("items::a_log_line_is_looked_up_by_its_own_reference") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let line = "splunk:event:main~8~4E1F:8:31@1797328500123";
    let answer = move |call: &p::RequestCall| {
        if call.kind.as_str() == "object" {
            Answered::result(json!({"ref":call.params["ref"],"title":"A line"}))
        } else {
            Answered::events(vec![])
        }
    };
    let (splunk, seen) = lab.join(Source::Splunk, splunk_bridge::SplunkBridge::new(), answer);
    lab.push(
        splunk,
        vec![occurrence(
            line,
            "query.result",
            "splunk:query:checkout-errors",
            json!({"subject_title":"checkout-errors","text":"ERROR charge failed",
                "fields":{"host":"pay-1","index":"main"}}),
        )],
    );
    let event = lab.link(line);
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
for kind in ["thread", "object"]: note("look", read({splunk}, kind, event={event}, body=""))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    let rows = seen.lock().unwrap().clone();
    let rows: Vec<_> = rows
        .iter()
        .map(|(_, r)| (r["kind"].clone(), r["params"]["ref"].clone()))
        .collect();
    assert_eq!(
        rows,
        [
            (json!("thread"), json!(line)),
            (json!("object"), json!(line))
        ],
        "{:?}",
        lab.notes("look")
    );
}

/// A kind of the bridge's own says in its JSON what it is for. An event is only its context.
#[test]
fn a_bridges_own_request_takes_the_json_it_declares() {
    if !child("items::a_bridges_own_request_takes_the_json_it_declares") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let answer = |_: &p::RequestCall| {
        Answered::result(
            json!({"fields":["host"],"rows":[{"host":"pay-1"}],"truncated":false,"messages":[]}),
        )
    };
    let (splunk, seen) = lab.join(Source::Splunk, splunk_bridge::SplunkBridge::new(), answer);
    let rows = [
        (
            r#"body=dict(spl="index=main")"#,
            "This isn't what the bridge takes.",
        ),
        (r#"body="index=main""#, "Enter the declared JSON object"),
        (
            r#"body=dict(query="index=main | delete")"#,
            "Team Splunk can't use this. query: ",
        ),
        (
            r#"item="splunk:query:checkout-errors", body=asks"#,
            "This kind names its target in body. Leave item out",
        ),
        (
            r#"event="splunk:query:checkout-errors", body=asks"#,
            "event takes the number of an event",
        ),
        ("", "Put the JSON object that this kind takes in body"),
    ];
    let calls = rows.map(|(args, _)| format!("note('wrong', read({splunk}, table, {args}))"));
    lab.plan(&format!(
        r##"
if not first:
    for answer in answers(): note("answer", answer)
    return
table, asks = "x.splunk.query", dict(query="index=main error | stats count by host", limit=10)
offered = tools[tool("bridge_read", {splunk}, table)]["inputSchema"]["properties"]["params"]
note("schema", offered["properties"]["body"]["required"])
note("look", read({splunk}, table, body=asks))
note("look", read({splunk}, table, body=json.dumps(dict(asks, limit=11))))
{}
"##,
        calls.join("\n")
    ));
    lab.say("Look");
    let cards = lab.settle(|_| Some(true));
    for ((args, says), answer) in rows.iter().zip(lab.notes("wrong")) {
        assert!(
            answer.starts_with("refused: ") && answer.contains(says),
            "{args}: {answer}"
        );
    }
    assert!(cards.is_empty(), "{cards:#?}");
    let reads: Vec<_> = lab
        .app
        .state
        .proposals
        .iter()
        .filter(|p| matches!(p.change, Change::Read(_)))
        .collect();
    assert_eq!(reads.len(), 2, "{:?}", lab.notes("look"));
    assert_eq!(lab.last("schema"), r#"["query"]"#);
    assert!(reads[0].body.contains("stats count by host"));
    let seen = seen.lock().unwrap();
    let asked: Vec<_> = seen.iter().map(|(_, r)| r["params"].clone()).collect();
    let query = "index=main error | stats count by host";
    assert_eq!(asked, [10, 11].map(|n| json!({"query":query,"limit":n})));
    assert_eq!(lab.notes("answer").len(), 2);
    assert!(lab.last("answer").contains("pay-1"));
}

/// Pushes that a scan finds together are stored newest first, so the last one stored isn't the
/// current one.
#[test]
fn the_newest_of_several_pushes_is_the_one_that_counts() {
    if !child("items::the_newest_of_several_pushes_is_the_one_that_counts") {
        return;
    }
    let [old, new, next] = ["b", "c", "d"].map(|c| c.repeat(40));
    let pushes = |mr: &str, rows: &[(u64, &str)]| -> Vec<_> {
        let rows = rows.iter().map(|(n, sha)| {
            let more = json!({"title":format!("Push {n}"),"occurred_at":ago(40 - *n as i64),"fields":{"head_sha":sha}});
            occurrence(&format!("gitlab:version:{mr}:{n}"), "change.updated", &format!("gitlab:mr:{mr}"), more)
        });
        rows.collect()
    };
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    {
        let mut world = lab.world.lock().unwrap();
        world.commit(118, &new);
        // Nothing is known of this one.
        world.mr(131, 19, &[], "Cache the fee table", 4000);
        world.commit(131, &new);
    }
    lab.push(gl, pushes("pay/api!118", &[(13, &new), (12, &old)]));
    let (current, last) = (
        lab.link("gitlab:version:pay/api!118:13"),
        lab.link("gitlab:version:pay/api!118:12"),
    );
    assert!(current < last);
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
if data["task"].startswith("Review the outdated"):
    row = data["proposals"][-1]
    return note("review", dict(item=row["item"], status=row["status"], why=row["reason"], seen=data["events"]))
if data["task"] == "Look": return note("look", read({gl}, "object", item="gitlab:mr:pay/api!131"))
if data["task"] == "Comment": return note("comment", draft({gl}, "change.comment", item="gitlab:mr:pay/api!131", body="Nice"))
if data["task"] == "Look at both":
    for event in [{current}, {last}]: note("early", draft({gl}, "change.approve", event=event))
    return note("look", read({gl}, "object", event={last}, body=""))
note("draft", draft({gl}, "change.approve", event={last}))
"##
    ));
    // The agent has heard of the pushes, but it hasn't looked at the changes.
    lab.say("Look at both");
    assert_eq!(lab.settle(|_| None), []);
    let early = lab.notes("early");
    assert_eq!(early.len(), 2);
    for why in early {
        assert!(
            why.contains("has new commits. Look at the changes again"),
            "{why}"
        );
    }
    lab.say("Approve");
    let cards = lab.settle(|_| Some(true));
    assert_eq!(cards.len(), 1, "{}", lab.last("draft"));
    assert!(cards[0].target.ends_with(&new), "{}", cards[0].target);
    assert_eq!(lab.world.lock().unwrap().posts[0].1["sha"], new);

    // The same for a draft that waits while the pushes come in.
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Comment");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{}", lab.last("comment"));
    let status = |lab: &Lab| {
        let p = lab.app.state.proposal(cards[0].id).unwrap();
        (p.status.clone(), p.note.clone())
    };
    lab.push(gl, pushes("pay/api!131", &[(13, &new), (12, &old)]));
    assert_eq!(status(&lab).0, Status::Pending, "{}", status(&lab).1);
    lab.push(gl, pushes("pay/api!131", &[(14, &next)]));
    let (now, why) = status(&lab);
    assert_eq!(now, Status::Superseded);
    assert!(why.contains("new commit"), "{why}");
    // The Lead is asked about it, and sees what happened although nothing of it is linked.
    lab.settle(|_| None);
    let review: Value = serde_json::from_str(&lab.last("review")).unwrap();
    assert_eq!(review["item"], "gitlab:mr:pay/api!131");
    assert_eq!(review["status"], "outdated");
    assert_eq!(review["why"], why);
    let seen = review["seen"].to_string();
    assert!(seen.contains("Push 14"), "{seen}");
}

/// Sam pushes after the agent has looked. Nothing is stored of the merge request that could tell.
#[test]
fn a_refused_draft_on_a_named_item_needs_another_look() {
    if !child("items::a_refused_draft_on_a_named_item_needs_another_look") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    let mut world = lab.world.lock().unwrap();
    world.mr(131, 19, &[], "Cache the fee table", 4000);
    drop(world);
    lab.permit(gl, "object", Policy::Always);
    lab.plan(&format!(
        r##"
mr, ask = "gitlab:mr:pay/api!131", data["task"]
def comment(body): return draft({gl}, "change.comment", item=mr, body=body)
def approve(): return draft({gl}, "change.approve", item=mr)
if ask == "Look": note("look", read({gl}, "object", item=mr))
if ask == "Comment":
    for body in ["One", "Two"]: note("draft", comment(body))
    note("draft", approve())
if ask.startswith("Review the outdated"):
    note("again", approve())
    note("look", read({gl}, "object", item=mr))
if not first and any(p["status"] == "outdated" for p in data["proposals"]): note("last", approve())
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Comment");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 3, "{:?}", lab.notes("draft"));
    let next = "d".repeat(40);
    lab.world.lock().unwrap().commit(131, &next);
    lab.decide(&cards[0], true);
    let again = lab.settle(|_| None);
    // The refusal is about all of them, and the old answer is no longer good enough.
    for card in &cards {
        let p = lab.app.state.proposal(card.id).unwrap();
        assert_eq!(p.status, Status::Superseded, "{}", p.note);
        assert_eq!(p.note, "The merge request has new commits.");
    }
    let why = lab.last("again");
    assert!(why.contains("Look at the changes again"), "{why}");
    assert_eq!(again.len(), 1, "{:?}", lab.notes("last"));
    assert!(again[0].target.ends_with(&next), "{}", again[0].target);
    lab.decide(&again[0], true);
    lab.settle(|_| None);
    let posts = lab.world.lock().unwrap().posts.clone();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].1["sha"], next);
}

/// A draft that waited while you updated goes where its card said then. This is how the version
/// before this one stored it, including the hash that the approval is for.
#[test]
fn a_draft_from_before_the_update_keeps_its_place() {
    if !child("items::a_draft_from_before_the_update_keeps_its_place") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    let id = lab.link("gitlab:note:pay/api!118:902");
    let (e, c) = (
        lab.event("gitlab:note:pay/api!118:902"),
        lab.app.state.connection(gl).unwrap().clone(),
    );
    let saved = json!({
        "id":lab.app.state.next + 1,"revision":1,"status":"Pending","at":1,"stream":lab.stream,
        "events":[id],"change":{"Action":"change.comment"},"target":"GitLab","body":"Shared on purpose",
        "original":"","note":"","base":c.revision,
        "payload":{"binding":{"hash":"904b6fe1842efb7fd08c6785840ace22be857894cd3d0022207320ee2651389a","evidence":[[id, e.revision, gl, c.revision, c.account]]}},
    });
    let p: Proposal = serde_json::from_value(saved).unwrap();
    let id = p.id;
    assert!(lab.app.change(|s| {
        s.next = id + 1;
        s.proposals.push(p);
        Ok(())
    }));
    let p = lab.app.state.proposal(id).unwrap().clone();
    assert_eq!(
        lab.app.state.bridge_binding(&p).unwrap(),
        p.payload["binding"]
    );
    lab.decide(&p, true);
    lab.settle(|_| None);
    let posts = lab.world.lock().unwrap().posts.clone();
    let posts: Vec<_> = posts
        .iter()
        .map(|(path, body)| (path.as_str(), body["body"].as_str()))
        .collect();
    assert_eq!(
        posts,
        [(
            "projects/3/merge_requests/118/notes",
            Some("Shared on purpose")
        )]
    );
}

/// Its reference alone doesn't tell you which message it is.
#[test]
fn only_a_message_that_was_seen_gets_an_answer_or_a_reaction() {
    if !child("items::only_a_message_that_was_seen_gets_an_answer_or_a_reaction") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let thread = |_: &p::RequestCall| {
        let row = message(20, "Shall I drop the old table?");
        Answered::events(vec![serde_json::from_value(row).unwrap()])
    };
    let (slack, chats) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), thread);
    lab.push(slack, vec![message(10, "Standup?")]);
    lab.link("slack:msg:C0PAY00001:1797328810.000100");
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
old = "slack:msg:C0PAY00001:1797328820.000100"
if data["task"] == "Look": return note("look", read({slack}, "thread", item=old))
note("draft", draft({slack}, "message.react", item=old, body="white_check_mark"))
note("draft", draft({slack}, "message.reply", item=old, body="Yes"))
"##
    ));
    lab.say("Answer");
    assert_eq!(lab.settle(|_| None), []);
    let answers = lab.notes("draft");
    assert_eq!(answers.len(), 2);
    for why in answers {
        assert!(why.starts_with("refused: "), "{why}");
        assert!(why.contains("Look it up with thread first"), "{why}");
    }
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Answer");
    let cards = lab.settle(|_| Some(true));
    assert_eq!(cards.len(), 2, "{:?}", lab.notes("draft"));
    let seen = lab.event("slack:msg:C0PAY00001:1797328820.000100");
    assert!(cards.iter().all(|p| p.events == [seen.id]));
    let sent = chats
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, _)| *k == "act")
        .count();
    assert_eq!(sent, 2);
}

/// A bridge can answer a lookup with anything. The next draft takes over only a link that fits on
/// a card.
#[test]
fn a_draft_takes_only_a_safe_link_from_a_lookup() {
    if !child("items::a_draft_takes_only_a_safe_link_from_a_lookup") {
        return;
    }
    let long = "x".repeat(5_000);
    let site = "https://tracker.example.com";
    let rows = [
        // (what the bridge says, the link on the card)
        (format!("{site}/PAY-1#top"), format!("{site}/PAY-1#top")),
        (format!("{site}/{long}"), String::new()),
        (
            format!("{site}/\u{202e}3-YAP ok"),
            format!("{site}/%E2%80%AE3-YAP%20ok"),
        ),
        ("http://tracker.example.com/PAY-4".into(), String::new()),
        ("https://zed:secret@example.com/5".into(), String::new()),
        ("file:///etc/passwd".into(), String::new()),
        ("PAY-7".into(), String::new()),
    ];
    let urls: Vec<String> = rows.iter().map(|(url, _)| url.clone()).collect();
    let issue = move |call: &p::RequestCall| {
        let item = call.params["ref"].as_str().unwrap();
        let number: usize = item.trim_start_matches("jira:issue:PAY-").parse().unwrap();
        let url = urls.get(number - 1).map_or(site, String::as_str);
        let fields = json!({"status":"In Progress"});
        Answered::result(json!({"ref":item,"title":"Fees","url":url,"fields":fields}))
    };
    let mut lab = Lab::new(World::review());
    let (jira, _) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), issue);
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
for n in range(1, 8):
    item = "jira:issue:PAY-%d" % n
    if data["task"] == "Look": note("look", read({jira}, "object", item=item))
    else: note("draft", draft({jira}, "ticket.comment", item=item, body="On it"))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Answer");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), rows.len(), "{:?}", lab.notes("draft"));
    for (n, (p, (_, link))) in cards.iter().zip(&rows).enumerate() {
        let item = format!("jira:issue:PAY-{}", n + 1);
        let lines = ["Team Jira ·  · zed", "Fees", link, &item, "In Progress"];
        let lines: Vec<_> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        assert_eq!(p.target.lines().collect::<Vec<_>>(), lines);
        assert_eq!(p.item.as_ref().unwrap().url, *link);
    }
}

/// The card without its first line, which says from where it is sent.
fn lines(p: &Proposal) -> Vec<&str> {
    p.target.lines().skip(1).collect()
}

/// You know people and channels by their names. A card with only an ID can't show you a wrong one.
#[test]
fn a_card_names_who_gets_a_message() {
    if !child("items::a_card_names_who_gets_a_message") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (jira, _) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), nothing);
    let (slack, _) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    let mut married = message(11, "Me again");
    married["actor"]["display_name"] = json!("Dana Kim-Lee");
    // The bridge gives the ID where it can't find out the name.
    let mut unnamed = message(12, "Beep");
    unnamed["actor"] = json!({"id":"U0GHOST001","name":"U0GHOST001"});
    unnamed["location"] = json!({"ref":"slack:channel:C0RAW00001","label":"#C0RAW00001"});
    // Known only from what was said before in the thread. One of them would like to be you.
    let mallory = json!({"id":"U0MALL0001","name":"mallory","display_name":"You"});
    unnamed["context"] = json!([{"text":"Hm","actor":{"id":"U0SAMP0001","name":"Sam Patel"}},
        {"text":"Pay me","actor":mallory}]);
    lab.push(slack, vec![message(10, "Standup?")]);
    lab.push(slack, vec![married, unnamed]);
    let mut other = ticket("PAY-42", "Fees");
    other["actor"] = json!({"id":"U0NOBODY01","name":"Somebody else"});
    lab.push(jira, vec![other]);
    // Nothing was said yet in a channel that the bridge watches.
    let state = Arc::make_mut(&mut lab.app.state);
    let mut hello = json!(
        state
            .connection(slack)
            .unwrap()
            .wire
            .as_ref()
            .unwrap()
            .hello
    );
    let scope = json!({"id":"channel:C0OPS00001","label":"#ops","kind":"channel"});
    hello["scopes"].as_array_mut().unwrap().push(scope);
    let hello = serde_json::to_vec(&hello).unwrap();
    let hello = ingest::decode("/v1/hello", &hello, 0).unwrap();
    ingest::apply(state, slack, hello).unwrap();
    let event = lab.link("slack:msg:C0PAY00001:1797328810.000100");
    let rows = [
        ("slack:user:U0DANA0001", "Dana Kim-Lee"),
        ("slack:user:U0SAMP0001", "Sam Patel"),
        ("slack:user:U0MALL0001", "mallory"),
        ("slack:user:U0GHOST001", "Name unknown"),
        ("slack:user:U0NOBODY01", "Name unknown"),
        ("slack:channel:C0PAY00001", "#payments"),
        ("slack:channel:C0OPS00001", "#ops"),
        ("slack:channel:C0RAW00001", "Name unknown"),
        ("slack:channel:C0ALL00001", "Name unknown"),
    ];
    let to: Vec<_> = rows.iter().map(|(to, _)| to).collect();
    lab.plan(&format!(
        r##"
for to in {to:?}: note("draft", draft({slack}, "message.send", item=to, body="Hi"))
note("draft", draft({slack}, "message.send", event={event}, body="Hi all"))
"##
    ));
    lab.say("Tell them");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), rows.len() + 1, "{:?}", lab.notes("draft"));
    let by_number = ("slack:channel:C0PAY00001", "#payments");
    for (p, (to, name)) in cards.iter().zip(rows.iter().chain([&by_number])) {
        assert_eq!(lines(p), [*name, *to]);
    }
}

/// A chat that isn't built in.
struct Chat;
impl Bridge for Chat {
    fn describe(&self) -> Describe {
        Describe::new("Chat", "1.0", "chat")
            .event_kinds(["message.channel"])
            .request("object")
            .action("message.send", "Send", ["exists"])
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        Configured::ok()
    }
    async fn act(&self, _: &p::ActionRequest, _: &Ctx) -> Acted {
        Acted::succeeded(p::Receipt::default())
    }
    async fn request(&self, _: &p::RequestCall, _: &Ctx) -> Answered {
        Answered::events(vec![])
    }
}

/// Its lookups can name a room as well, before anybody has written there.
#[test]
fn a_card_names_a_room_that_was_looked_up() {
    if !child("items::a_card_names_a_room_that_was_looked_up") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let room = |call: &p::RequestCall| {
        let url = "https://chat.example.com/5";
        Answered::result(json!({"ref":call.params["ref"],"title":"Ops room","url":url}))
    };
    let (chat, _) = lab.join(Source::Sentry, Chat, room);
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
if data["task"] == "Look": return note("look", read({chat}, "object", item="chat:room:5"))
for to in ["chat:room:5", "chat:room:6"]: note("draft", draft({chat}, "message.send", item=to, body="Hi"))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Tell them");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 2, "{:?}", lab.notes("draft"));
    let found = ["Ops room", "https://chat.example.com/5", "chat:room:5"];
    assert_eq!(lines(&cards[0]), found);
    assert_eq!(lines(&cards[1]), ["Name unknown", "chat:room:6"]);
}

/// The text of the card is an ID as well. Its name has to follow when you change it.
#[test]
fn a_card_names_who_gets_an_issue() {
    if !child("items::a_card_names_who_gets_an_issue") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (jira, seen) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), nothing);
    let (dana, sam) = ("557058:5b10a2844c20", "70121:9f3c1d");
    let mut issue = ticket("PAY-42", "Fees");
    issue["actor"] = json!({"id":dana,"name":"dana","display_name":"Dana Kim"});
    let reporter = "5f0c71e2a9b8d3004f6e1c22";
    issue["fields"]["reporter"] = json!(reporter);
    issue["fields"]["reporter_name"] = json!("Lee Wong");
    // Somebody who calls themselves that.
    let mallory = "712020:66613666";
    issue["fields"]["assignee"] = json!(mallory);
    issue["fields"]["assignee_name"] = json!("You");
    let mut comment = ticket("PAY-42", "Fees");
    comment["id"] = json!("jira:comment:PAY-42:10042");
    comment["kind"] = json!("ticket.commented");
    comment["actor"] = json!({"id":sam,"name":"Sam Patel"});
    comment["occurred_at"] = json!(ago(60));
    lab.push(jira, vec![comment, issue]);
    lab.link("jira:issue:PAY-42");
    lab.plan(&format!(
        r##"
for to in ["{dana}", "{reporter}", "712020:0000", "{mallory}"]:
    note("draft", draft({jira}, "ticket.assign", item="jira:issue:PAY-42", body="jira:user:" + to))
note("draft", draft({jira}, "ticket.assign", item="jira:issue:PAY-42", body="me"))
"##
    ));
    lab.say("Give it to Dana");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 5, "{:?}", lab.notes("draft"));
    // Below the title.
    let about = [
        "https://jira.example.com/browse/PAY-42",
        "jira:issue:PAY-42",
        "In Progress",
    ];
    let with = |name: &'static str| [&about[..], &[name]].concat();
    assert_eq!(lines(&cards[0])[1..], with("Dana Kim"));
    assert_eq!(lines(&cards[1])[1..], with("Lee Wong"));
    assert_eq!(lines(&cards[2])[1..], with("Name unknown"));
    assert_eq!(lines(&cards[3])[1..], with("Name unknown"));
    assert_eq!(lines(&cards[4])[1..], about);

    let edit = |lab: &mut Lab, body: &str| {
        let id = cards[0].id;
        let revision = lab.app.state.proposal(id).unwrap().revision;
        let body = body.to_owned();
        let edit = Command::Edit { id, revision, body };
        assert!(lab.app.change(|s| s.command(edit)));
        lab.app.state.proposal(id).unwrap().clone()
    };
    assert_eq!(lines(&edit(&mut lab, "me"))[1..], about);
    let card = edit(&mut lab, &format!("jira:user:{sam}"));
    assert_eq!(lines(&card)[1..], with("Sam Patel"));
    lab.decide(&card, true);
    lab.settle(|_| None);
    let sent = seen.lock().unwrap()[0].1["payload"]["assignee"].clone();
    assert_eq!(sent, format!("jira:user:{sam}"));
}

/// The JSON of a bridge's own kind can name a second item. You can take that one back as well.
#[test]
fn a_countdown_ends_when_an_item_in_its_json_is_unlinked() {
    if !child("items::a_countdown_ends_when_an_item_in_its_json_is_unlinked") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (echo, seen) = lab.join(Source::Sentry, Mock(Default::default()), nothing);
    let row = |id: &str| {
        let place = json!({"text":"Mark this","location":{"ref":"echo:room:1","label":"Room"}});
        occurrence(id, "message.channel", id, place)
    };
    lab.push(echo, vec![row("echo:msg:1"), row("echo:msg:2")]);
    let (one, two) = (lab.link("echo:msg:1"), lab.link("echo:msg:2"));
    lab.permit(echo, "x.echo.mark", Policy::Countdown(30));
    let stream = lab.stream;
    let countdown = |lab: &mut Lab, meanwhile: Option<Command>| {
        let mark = Action {
            event: one,
            kind: "x.echo.mark".into(),
            body: json!({"name":"echo:msg:2"}).to_string(),
            ..Default::default()
        };
        lab.app
            .change(|s| s.suggest_action(stream, mark, false, false));
        let p = lab.app.state.proposals.last().unwrap();
        assert!(matches!(p.status, Status::Countdown(_)), "{p:?}");
        let id = p.id;
        if let Some(command) = meanwhile {
            assert!(lab.app.change(|s| s.command(command)));
        }
        let row = |s: &mut State| s.proposals.iter().position(|p| p.id == id).unwrap();
        lab.app.change(|s| {
            let i = row(s);
            s.proposals[i].status = Status::Countdown(now());
            Ok(())
        });
        lab.settle(|_| None);
        lab.app.state.proposal(id).unwrap().clone()
    };
    let unlink = Command::Link {
        event: two,
        revision: lab.event("echo:msg:2").revision,
        remove: Some(stream),
        add: None,
    };
    let p = countdown(&mut lab, Some(unlink));
    assert_ne!(p.status, Status::Sent);
    assert_eq!(p.note, "Event is no longer linked");
    assert_eq!(seen.lock().unwrap().len(), 0);
    // With both of them in the workstream the permission is enough.
    lab.link("echo:msg:2");
    let p = countdown(&mut lab, None);
    assert_eq!(p.status, Status::Sent, "{}", p.note);
    assert_eq!(
        seen.lock().unwrap()[0].1["payload"],
        json!({"name":"echo:msg:2"})
    );
}

/// What you write into the JSON yourself can be sent after your approval, like anything else.
#[test]
fn a_card_follows_the_json_that_you_write() {
    if !child("items::a_card_follows_the_json_that_you_write") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (echo, seen) = lab.join(Source::Sentry, Mock(Default::default()), nothing);
    let place = json!({"text":"Mark this","location":{"ref":"echo:room:1","label":"Room"}});
    let row = occurrence("echo:msg:1", "message.channel", "echo:msg:1", place);
    lab.push(echo, vec![row]);
    let event = lab.link("echo:msg:1");
    lab.plan(&format!(
        r##"note("draft", draft({echo}, "x.echo.mark", event={event}, body=json.dumps(dict(name="echo:msg:1"))))"##
    ));
    lab.say("Mark it");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{}", lab.last("draft"));
    assert_eq!(cards[0].note, "");
    let id = cards[0].id;
    let outside = "Not linked to this workstream.";
    for (name, note) in [
        ("echo:msg:7", outside),
        ("echo:msg:1", ""),
        ("echo:msg:8", outside),
    ] {
        let edit = Command::Edit {
            id,
            revision: lab.app.state.proposal(id).unwrap().revision,
            body: json!({"name":name}).to_string(),
        };
        assert!(lab.app.change(|s| s.command(edit)));
        assert_eq!(lab.app.state.proposal(id).unwrap().note, note, "{name}");
    }
    let card = lab.app.state.proposal(id).unwrap().clone();
    lab.decide(&card, true);
    lab.settle(|_| None);
    let sent = seen.lock().unwrap()[0].1["payload"].clone();
    assert_eq!(sent, json!({"name":"echo:msg:8"}));
}
