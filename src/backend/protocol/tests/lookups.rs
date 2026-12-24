//! What agents can look up, and which items they know about.
use super::{lab::*, *};
use crate::splunk::{Pattern, Rule, cluster::normalize_event};

fn is_lookup(p: &Proposal) -> bool {
    matches!(p.change, Change::Read(_))
}

/// Every bridge tool runs through the real hook, permission question and tool server.
#[test]
fn every_bridge_tool_works_for_the_lead_and_for_subagents() {
    if !child("lookups::every_bridge_tool_works_for_the_lead_and_for_subagents") {
        return;
    }
    let run = |role: &str, capability: &str, policy: Policy| {
        let _ = std::fs::remove_file(home().join("notes"));
        let mut lab = Lab::new(World::review());
        let event = lab.link("gitlab:note:pay/api!118:902");
        lab.permit_lookups(policy);
        lab.plan(&format!(
            r##"
# An approval needs a look at the changes, if there is one.
looked = role == "{role}" and not first and any("base_sha" in a.get("result", {{}}) for a in answers())
if data["task"] != ("Check" if role == "Lead" else "Look it up") and not looked: return
if role != "{role}": return note("spawned", call("spawn_subagent", label="Look", task="Look it up", capability="{capability}"))
looks = any(name.startswith("bridge_read") for name in tools)
for name in sorted(tools):
    if not name.startswith("bridge_"): continue
    if (looks and name.endswith("approve")) != looked: continue
    note("offered", name)
    args = dict(event={event})
    if name.endswith("search"): args["body"] = "retry"
    if name.endswith("comment"): args["body"] = "Looks good"
    if name.endswith("resolve"): args["body"] = "resolve"
    if name.startswith("bridge_read"): note(name, call(name, params=args, why="To answer"))
    else: note(name, call(name, payload=args, why_now="Asked"))
"##
        ));
        lab.say("Check");
        let cards = lab.settle(|_| Some(true));
        let mut offered = lab.notes("offered");
        offered.sort();
        for name in &offered {
            let answer = lab.last(name);
            assert!(answer.contains("proposal_id"), "{role} {name}: {answer}");
        }
        (lab, offered, cards)
    };
    for (role, capability) in [
        ("Lead", ""),
        ("Subagent", "read_only"),
        ("Subagent", "write_folders"),
    ] {
        let (lab, offered, cards) = run(role, capability, Policy::Ask);
        let id = lab.gitlab;
        assert_eq!(
            offered,
            [
                format!("bridge_propose__connection_{id}__change_approve"),
                format!("bridge_propose__connection_{id}__change_comment"),
                format!("bridge_propose__connection_{id}__x_gitlab_resolve"),
                format!("bridge_read__connection_{id}__change_diff"),
                format!("bridge_read__connection_{id}__object"),
                format!("bridge_read__connection_{id}__search"),
                format!("bridge_read__connection_{id}__thread"),
            ]
        );
        // One card for each lookup and draft, and none for the tool itself.
        assert_eq!(cards.len(), 7, "{role}: {cards:#?}");
        assert_eq!(cards.iter().filter(|p| is_lookup(p)).count(), 4);
        let sent = |p: &&Proposal| p.status == Status::Sent;
        assert_eq!(lab.app.state.proposals.iter().filter(sent).count(), 7);
        drop(lab);
        let (_lab, offered, cards) = run(role, capability, Policy::Always);
        assert_eq!(offered.len(), 7);
        assert_eq!(cards.len(), 3, "{role}: {cards:#?}");
        assert!(!cards.iter().any(is_lookup));
        let (_lab, offered, cards) = run(role, capability, Policy::Never);
        assert_eq!(offered.len(), 3);
        assert_eq!(cards.len(), 3, "{role}: {cards:#?}");
    }
}

/// Items change, so an agent has to be able to look again. Only a lookup that isn't answered
/// yet is a duplicate, and the agent is told so.
#[test]
fn a_finished_lookup_can_be_made_again() {
    if !child("lookups::a_finished_lookup_can_be_made_again") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let (gl, event) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.permit_lookups(Policy::Ask);
    lab.plan(&format!(
        r##"
def look(why): return call(tool("bridge_read", {gl}, "object"), params=dict(event={event}, body=""), why=why)
if data["task"] == "Look": note("look", look("To answer"))
if data["task"] == "Look twice":
    note("look", look("To answer"))
    note("again", look("To be sure"))
"##
    ));
    let read = |lab: &Lab| {
        let world = lab.world.lock().unwrap();
        let mr = "projects/pay%2Fapi/merge_requests/118?";
        world.reads.iter().filter(|r| r.starts_with(mr)).count()
    };
    let before = read(&lab);
    for n in 1..=2 {
        lab.say("Look");
        let cards = lab.settle(|_| Some(true));
        let answer = lab.last("look");
        assert!(answer.contains("proposal_id"), "{n}: {answer}");
        assert_eq!((cards.len(), read(&lab)), (1, before + n));
    }

    // While it waits for you.
    lab.say("Look twice");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{cards:#?}");
    let again = lab.last("again");
    assert!(
        again.starts_with("refused: The same lookup, prop_"),
        "{again}"
    );
    assert!(
        again.contains("is waiting for the person's approval"),
        "{again}"
    );
    // That is for the agent, not an error for the person to read.
    assert_eq!(lab.app.state.notice, "");
    lab.decide(&cards[0], true);
    lab.settle(|_| None);
    assert_eq!(read(&lab), before + 3);

    // While GitLab takes its time to answer.
    lab.permit(gl, "object", Policy::Always);
    let world = lab.world.clone();
    let slow = world.lock().unwrap();
    lab.say("Look twice");
    lab.run_until("second answer", |lab| lab.notes("again").len() == 2);
    drop(slow);
    lab.settle(|_| None);
    let again = lab.last("again");
    assert!(again.contains("is still running"), "{again}");
    assert_eq!(read(&lab), before + 4);
}

/// With a standing permission, nobody else would stop an agent that looks again after every
/// answer. Your word starts it over.
#[test]
fn an_agent_cannot_repeat_a_lookup_forever() {
    if !child("lookups::an_agent_cannot_repeat_a_lookup_forever") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    lab.permit(gl, "object", Policy::Always);
    lab.plan(&format!(
        r##"note("look", read({gl}, "object", item="gitlab:mr:pay/api!118"))"##
    ));
    for n in 1..=2 {
        lab.say("Look");
        lab.settle(|_| None);
        let answers = lab.notes("look");
        assert_eq!(answers.len(), n * 6, "{answers:?}");
        let last = lab.last("look");
        assert!(
            last.starts_with("refused: You have looked this up 5 times in a row"),
            "{last}"
        );
    }
}

/// You stop the turn, or allow the folder that it asks for, which stops it as well. Then you try
/// it again.
#[test]
fn what_a_stopped_turn_asked_for_can_be_asked_again() {
    if !child("lookups::what_a_stopped_turn_asked_for_can_be_asked_again") {
        return;
    }
    let code = home().join("code");
    std::fs::create_dir(&code).unwrap();
    for allow in [false, true] {
        for file in ["notes", "again"] {
            let _ = std::fs::remove_file(home().join(file));
        }
        let mut lab = Lab::new(World::review());
        let event = lab.link("gitlab:note:pay/api!118:902");
        lab.permit_lookups(Policy::Ask);
        lab.plan(&format!(
            r##"
if "bridge_results" in data: return note("answer", answers()[0]["result"]["title"])
if data["task"] != "What is it about?": return
note("look", read({gitlab}, "object", event={event}))
if (home / "again").exists(): return
(home / "again").write_text("")
note("folder", call("propose_add_folder", path={code:?}, reason="To read the code"))
sys.stdin.read()
"##,
            gitlab = lab.gitlab
        ));
        lab.say("What is it about?");
        lab.run_until("a folder", |lab| !lab.last("folder").is_empty());
        let turn = lab.app.state.tasks.last().unwrap().id;
        if allow {
            let mut cards = lab.app.state.proposals.iter();
            let card = cards.find(|p| p.change == Change::AddFolder).cloned();
            lab.decide(&card.unwrap(), true);
        } else {
            assert!(lab.app.change(|s| s.command(Command::Stop(turn))));
        }
        assert!(lab.app.change(|s| s.command(Command::Retry(turn))));
        let cards = lab.settle(|p| is_lookup(p).then_some(true));
        assert_eq!(cards.iter().filter(|p| is_lookup(p)).count(), 1);
        assert_eq!(lab.notes("answer").len(), 1, "{:?}", lab.notes("look"));
    }
}

/// A lookup's answer reaches only the agent that asked.
#[test]
fn two_agents_can_look_up_the_same_item() {
    if !child("lookups::two_agents_can_look_up_the_same_item") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let (gl, event) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.plan(&format!(
        r##"
if not first: return note("answer", role)
if (home / role).exists(): return
(home / role).write_text("")
note("look", read({gl}, "object", event={event}, body=""))
if role == "Lead": note("spawned", call("spawn_subagent", label="Look", task="Look too", capability="read_only"))
"##
    ));
    lab.say("Look");
    let cards = lab.settle(|_| None);
    assert!(cards.is_empty(), "{cards:#?}");
    let mut answered = lab.notes("answer");
    answered.sort();
    assert_eq!(answered, ["Lead", "Subagent"]);
}

#[test]
fn a_repeated_draft_is_refused_as_what_it_is() {
    if !child("lookups::a_repeated_draft_is_refused_as_what_it_is") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let (gl, event) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.plan(&format!(
        r##"
for why in ["Asked", "Really"]:
    note("draft", call(tool("bridge_propose", {gl}, "change.comment"), payload=dict(event={event}, body="Looks good"), why_now=why))
"##
    ));
    lab.say("Comment");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1);
    let again = lab.last("draft");
    assert!(
        again.starts_with("refused: The same draft, prop_"),
        "{again}"
    );
    assert!(
        again.contains("is already waiting. Withdraw it first"),
        "{again}"
    );
    lab.decide(&cards[0], true);
    lab.settle(|_| None);
    lab.wake(event);
    assert_eq!(lab.settle(|_| None).len(), 0);
    let again = lab.last("draft");
    assert!(again.contains("was already sent"), "{again}");
    assert_eq!(lab.world.lock().unwrap().posts.len(), 1);
}

/// You put a ticket back by hand and ask for the same move. An agent can't repeat it alone.
#[test]
fn what_was_sent_is_drafted_again_when_you_ask() {
    if !child("lookups::what_was_sent_is_drafted_again_when_you_ask") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (jira, tickets) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), nothing);
    let (slack, chats) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    let mut issue = ticket("PAY-42", "Fees");
    issue["occurred_at"] = json!(ago(90));
    lab.push(jira, vec![issue.clone()]);
    lab.push(slack, vec![message(10, "Standup?")]);
    lab.link("jira:issue:PAY-42");
    let event = lab.link("slack:msg:C0PAY00001:1797328810.000100");
    lab.plan(&format!(
        r##"
note("draft", draft({jira}, "ticket.transition", item="jira:issue:PAY-42", body="In Review"))
note("draft", draft({slack}, "message.reply", event={event}, body="On it"))
note("draft", draft({slack}, "message.send", item="slack:channel:C0OPS00001", body="Deploying"))
"##
    ));
    let sent = || tickets.lock().unwrap().len() + chats.lock().unwrap().len();
    let notes = |cards: &[Proposal]| cards.iter().map(|p| p.note.clone()).collect::<Vec<_>>();
    let refused = |lab: &Lab| {
        let last = lab.notes("draft").split_off(lab.notes("draft").len() - 3);
        last.iter().all(|why| why.contains("was already sent"))
    };
    lab.say("Move it on and tell them");
    let cards = lab.settle(|_| Some(true));
    assert_eq!(notes(&cards), ["", "", "Not linked to this workstream."]);
    assert_eq!(sent(), 3);
    let first = lab.app.state.clone();
    for (seconds, status) in [(60, "In Review"), (30, "In Progress")] {
        let key = format!("jira:change:PAY-42:{seconds}");
        let mut own = issue.clone();
        own["id"] = json!(key);
        own["kind"] = json!("ticket.updated");
        own["actor"] = json!({"id":"zed","name":"zed","is_me":true});
        own["occurred_at"] = json!(ago(seconds));
        own["fields"]["status"] = json!(status);
        lab.push(jira, vec![own]);
        lab.link(&key);
    }
    lab.wake(event);
    assert_eq!(lab.settle(|_| None).len(), 0);
    assert!(refused(&lab), "{:?}", lab.notes("draft"));

    lab.say("Once more, please. I had put it back");
    let cards = lab.settle(|_| Some(true));
    let again = "The same was already sent.";
    let outside = format!("Not linked to this workstream. {again}");
    let said = lab.notes("draft");
    assert_eq!(notes(&cards), [again, again, &outside], "{said:?}");
    assert_eq!(sent(), 6);
    // That was for one more time.
    lab.wake(event);
    assert_eq!(lab.settle(|_| None).len(), 0);
    assert!(refused(&lab), "{:?}", lab.notes("draft"));

    // The permission would let the agent send these alone.
    let stream = lab.stream;
    let reply = |body: &str| Action {
        event,
        kind: "message.reply".into(),
        body: body.into(),
        ..Default::default()
    };
    let draft = |s: &mut State, a: Action| {
        let n = s.proposals.len();
        s.suggest_action(stream, a, false, false).unwrap();
        s.proposals.get(n).cloned()
    };
    for policy in [Policy::Always, Policy::Countdown(30)] {
        let mut s = (*first).clone();
        let allow = Command::Policy(slack, "message.reply".into(), policy);
        s.command(allow).unwrap();
        assert_eq!(draft(&mut s, reply("On it")), None, "{policy:?}");
        // An agent that is still at work has not read what you write now.
        let busy = Action {
            observed: Some(s.next),
            ..reply("On it")
        };
        let ask = Command::Send {
            stream,
            text: "Tell them again".into(),
            events: vec![],
        };
        s.command(ask).unwrap();
        assert_eq!(draft(&mut s, busy), None, "{policy:?}");
        let p = draft(&mut s, reply("On it")).unwrap();
        assert_eq!((p.status, p.note.as_str()), (Status::Pending, again));
        // Other words don't repeat it, and neither do yours on the card.
        let other = draft(&mut s, reply("Done")).unwrap();
        assert_ne!(other.status, Status::Pending, "{policy:?}");
        assert_eq!(other.note, "");
        for (body, note) in [("On it", again), ("Still on it", "")] {
            let revision = s.proposal(p.id).unwrap().revision;
            let (id, body) = (p.id, body.to_owned());
            s.command(Command::Edit { id, revision, body }).unwrap();
            assert_eq!(s.proposal(id).unwrap().note, note);
        }
    }

    // The version before this one didn't store when an answer came.
    let mut s = (*first).clone();
    for p in &mut s.proposals {
        p.payload["wire"]
            .as_object_mut()
            .unwrap()
            .remove("answered");
    }
    assert_eq!(draft(&mut s, reply("On it")), None);
    s.message(stream, "You", "Tell them again".into(), vec![], None);
    assert_eq!(draft(&mut s, reply("On it")).unwrap().note, again);
}

/// An unconfirmed message holds back the next one, whatever else there is to know about it.
#[test]
fn a_card_that_is_held_back_keeps_its_other_notes() {
    if !child("lookups::a_card_that_is_held_back_keeps_its_other_notes") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (slack, _) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    lab.plan(&format!(
        r##"
if data["task"] != "Tell them": return
for body in ["One", "Two"]: note("draft", draft({slack}, "message.send", item="slack:channel:C0OPS00001", body=body))
"##
    ));
    lab.say("Tell them");
    lab.settle(|p| Some(p.body == "One"));
    let state = Arc::make_mut(&mut lab.app.state);
    let two = state
        .proposals
        .iter_mut()
        .find(|p| p.body == "Two")
        .unwrap();
    two.status = Status::Unknown;
    lab.plan(&format!(
        r##"
for body in ["One", "Three"]: note("draft", draft({slack}, "message.send", item="slack:channel:C0OPS00001", body=body))
"##
    ));
    lab.say("Tell them again, and that it's the third time");
    let cards = lab.settle(|_| None);
    let notes: Vec<_> = cards.iter().map(|p| p.note.as_str()).collect();
    let held = "Not linked to this workstream. Resolve the unconfirmed operation for this destination first.";
    let again = format!("{held} The same was already sent.");
    assert_eq!(notes, [again.as_str(), held], "{:?}", lab.notes("draft"));
}

/// Fifteen events, of which the newest are all from Slack.
fn busy(lab: &mut Lab, slack: Id) {
    lab.link("gitlab:note:pay/api!118:902");
    let messages: Vec<_> = (10..24)
        .map(|n| message(n, &format!("Status {n}")))
        .collect();
    let keys: Vec<_> = messages
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    lab.push(slack, messages);
    for key in &keys {
        lab.link(key);
    }
}

/// The merge request that everybody is talking about in Slack stays in sight.
#[test]
fn a_busy_workstream_still_shows_the_newest_event_of_every_bridge() {
    if !child("lookups::a_busy_workstream_still_shows_the_newest_event_of_every_bridge") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (slack, _) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    busy(&mut lab, slack);
    let gl = lab.gitlab;
    lab.plan(&format!(
        r##"
if data["task"].startswith("Summarize"): return
note(role, [e["reference"]["bridge"] for e in data["events"]])
note(role + " older", data.get("older_linked_events", 0))
note(role + " object", tool("bridge_read", {gl}, "object") in tools)
found = json.loads(call("events_search", query="Status 11"))
note(role + " found", found)
if role == "Lead": call("spawn_subagent", label="Look", task="Look too", capability="read_only")
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    let (gitlab, slack) = (format!("connection-{gl}"), format!("connection-{slack}"));
    for role in ["Lead", "Subagent"] {
        let shown: Vec<String> = serde_json::from_str(&lab.last(role)).unwrap();
        assert_eq!(shown.iter().filter(|b| **b == slack).count(), 10, "{role}");
        assert_eq!(shown.iter().filter(|b| **b == gitlab).count(), 1, "{role}");
        assert_eq!(lab.last(&format!("{role} older")), "4");
        assert_eq!(lab.last(&format!("{role} object")), "true");
        assert!(lab.last(&format!("{role} found")).contains("Status 11"));
    }
}

/// Log lines wake a Lead with a selection of their own, which left out what the work is about.
#[test]
fn a_turn_for_new_log_lines_shows_the_other_bridges_too() {
    if !child("lookups::a_turn_for_new_log_lines_shows_the_other_bridges_too") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (slack, _) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    let (splunk, _) = lab.join(Source::Splunk, splunk_bridge::SplunkBridge::new(), nothing);
    busy(&mut lab, slack);
    let line = |n: u32| {
        occurrence(
            &format!("splunk:event:main~8~4E1F:8:{n}@1797328500123"),
            "query.result",
            "splunk:query:checkout-errors",
            json!({"title":"checkout-errors","text":format!("ERROR charge failed for order {n}"),
                "fields":{"host":"pay-1","source":"app","sourcetype":"log","index":"main"}}),
        )
    };
    lab.push(splunk, (1..=3).map(line).collect());
    let ids: Vec<_> = (1..=3)
        .map(|n| lab.link(&format!("splunk:event:main~8~4E1F:8:{n}@")))
        .collect();
    lab.plan(
        r##"
note("shown", sorted({e["reference"]["bridge"] for e in data["events"]}))
note("older", data.get("older_linked_events", 0))
note("groups", len(data["splunk_groups"]))
"##,
    );
    let stream = lab.stream;
    assert!(lab.app.change(|s| {
        s.log_wake(stream, ids, now());
        Ok(())
    }));
    lab.settle(|_| None);
    let shown: Vec<String> = serde_json::from_str(&lab.last("shown")).unwrap();
    let mut all = [lab.gitlab, slack, splunk].map(|id| format!("connection-{id}"));
    all.sort();
    assert_eq!(shown, all);
    assert_eq!(lab.last("groups"), "1");
    // Thirteen of the fourteen messages. The log lines are in their group.
    assert_eq!(lab.last("older"), "13");
}

/// What only an agent has seen is that agent's business, until a scan reports it as new.
#[test]
fn an_item_seen_by_a_lookup_first_is_sorted_when_a_scan_reports_it() {
    if !child("lookups::an_item_seen_by_a_lookup_first_is_sorted_when_a_scan_reports_it") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let tickets = || ["PAY-50", "PAY-51", "PAY-52", "PAY-53"].map(|k| ticket(k, "Fees are wrong"));
    let answer = tickets().map(|t| serde_json::from_value::<p::Event>(t).unwrap());
    let found = move |_: &p::RequestCall| Answered::events(answer.to_vec());
    let (jira, _) = lab.join(Source::Jira, jira_bridge::JiraBridge::new(), found);
    lab.push(jira, vec![ticket("PAY-42", "Retry budget")]);
    let event = lab.link("jira:issue:PAY-42");
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"if first: note("search", read({jira}, "search", event={event}, body="fees"))"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.until("the search", |s| {
        s.events.iter().filter(|e| e.connection == jira).count() == 5
    });
    let of = |lab: &Lab, key: &str| lab.event(&format!("jira:issue:{key}"));
    assert!(!of(&lab, "PAY-50").pending, "only the agent asked");
    // The person puts one of them into the workstream and takes another out again.
    let stream = lab.stream;
    let (linked, removed, skipped) = (of(&lab, "PAY-51"), of(&lab, "PAY-52"), of(&lab, "PAY-53"));
    assert!(lab.app.change(|s| {
        s.command(Command::Link {
            event: linked.id,
            revision: linked.revision,
            remove: None,
            add: Some(stream),
        })?;
        for (remove, add) in [(None, Some(stream)), (Some(stream), None)] {
            s.command(Command::Link {
                event: removed.id,
                revision: s.event(removed.id).unwrap().revision,
                remove,
                add,
            })?;
        }
        // The Sorting Hat had this one before and left it out.
        let id = s.id();
        s.batches.push(crate::domain::Batch {
            id,
            decisions: vec![crate::domain::Routing {
                event: skipped.id,
                ..Default::default()
            }],
            ..Default::default()
        });
        Ok(())
    }));
    lab.push(jira, tickets().to_vec());
    lab.until("the scan", |s| {
        s.events.iter().all(|e| e.data.target["requested"] != true)
    });
    assert!(of(&lab, "PAY-50").pending, "a scan found it");
    for key in ["PAY-51", "PAY-52", "PAY-53"] {
        assert!(!of(&lab, key).pending, "{key} is already sorted");
    }
    assert!(lab.app.state.sort_at.is_some());
}

/// A lookup brings an event without the watched place that it was found in, and a log line without
/// its search. What you correct is learned by them, and the rules for logs go by them.
#[test]
fn a_lookup_keeps_where_a_scan_found_an_event() {
    if !child("lookups::a_lookup_keeps_where_a_scan_found_an_event") {
        return;
    }
    const LINE: &str = "splunk:event:main~8~4E1F:8:31@1797328500123";
    let line = |subject: &str, more: Value| {
        let mut e = occurrence(LINE, "query.result", subject, more);
        e["text"] = json!("ERROR charge failed");
        e["fields"] = json!({"host":"pay-1","index":"main"});
        e
    };
    // A line that is looked up is its own item, without a name.
    let alone: p::Event = serde_json::from_value(line(LINE, json!({}))).unwrap();
    let found = move |_: &p::RequestCall| Answered::events(vec![alone.clone()]);
    let mut lab = Lab::new(World::review());
    let (gl, real) = (lab.gitlab, splunk_bridge::SplunkBridge::new());
    let (splunk, _) = lab.join(Source::Splunk, real, found);
    let name = json!({"subject_title":"checkout-errors"});
    let watched = line("splunk:query:checkout-errors", name);
    lab.push(splunk, vec![watched]);
    let (log, note) = (lab.link(LINE), lab.link("gitlab:note:pay/api!118:902"));
    let stream = lab.stream;
    lab.app.change(|s| {
        let kind = normalize_event(s.event(log).unwrap());
        s.log_rules.push(Rule {
            pattern: Pattern {
                bucket: kind.bucket,
                tokens: kind.tokens,
            },
            links: vec![stream],
            last_hit: now(),
            hits: 1,
            ..Default::default()
        });
        Ok(())
    });
    let places = |lab: &Lab| {
        [log, note].map(|id| {
            let e = lab.app.state.event(id).unwrap();
            let item = e.data.target["v1"]["subject"].clone();
            (e.data.scope.clone(), crate::event::headline(e), item)
        })
    };
    let before = places(&lab);
    assert_eq!(
        (before[0].0.as_str(), before[0].1.as_str()),
        ("all", "checkout-errors")
    );
    assert!(!before[1].0.is_empty());

    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
for b, e in [({splunk}, {log}), ({gl}, {note})]: note("look", read(b, "thread", event=e))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    for id in [log, note] {
        let e = lab.app.state.event(id).unwrap();
        assert_eq!(e.data.target["requested"], true, "{:?}", lab.notes("look"));
    }
    assert_eq!(places(&lab), before);

    // You take both out again.
    for event in [log, note] {
        let revision = lab.app.state.event(event).unwrap().revision;
        let out = Command::Link {
            event,
            revision,
            remove: Some(stream),
            add: None,
        };
        assert!(lab.app.change(|s| s.command(out)));
    }
    let rules = &lab.app.state.log_rules;
    assert!(rules.iter().all(|r| r.links.is_empty()), "{rules:?}");
    let mut s = (*lab.app.state).clone();
    let mut next = s.event(note).unwrap().clone();
    next.id = s.id();
    next.removed_links.clear();
    next.pending = true;
    let id = next.id;
    s.events.push(next);
    let sort = s.queue(0, "Sort", String::new(), vec![id]).clone();
    assert_eq!(s.input(&sort).corrections.len(), 1);
}

/// Claude Code takes only so much from a tool, so an agent has to know when there is more.
#[test]
fn a_search_of_events_says_when_there_are_more() {
    if !child("lookups::a_search_of_events_says_when_there_are_more") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let nothing = |_: &p::RequestCall| Answered::events(vec![]);
    let (slack, _) = lab.join(Source::Slack, slack_bridge::SlackBridge::new(), nothing);
    // Every name is as long as a bridge may send it, also the reference.
    let wide = "\u{1f680}".repeat(100);
    let long = |n: u32| {
        let refs = (0..50).map(|r| format!("slack:msg:C0{n}:{r}-{}", "y".repeat(480)));
        let mut e = message(n, &"word ".repeat(2000));
        e["title"] = json!(format!("Long {n} {wide}"));
        e["actor"]["name"] = json!(wide);
        e["refs"] = json!(refs.collect::<Vec<_>>());
        e
    };
    let short = (10..15).map(|n| message(n, &format!("Status {n}")));
    let rows: Vec<_> = short.chain((20..80).map(long)).collect();
    let keys: Vec<_> = rows
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    for part in rows.chunks(9) {
        lab.push(slack, part.to_vec());
    }
    for key in &keys {
        lab.link(key);
    }
    lab.plan(
        r##"
for query, limit in [("status", 3), ("status", 5), ("long", 50)]:
    text = call("events_search", query=query, limit=limit)
    found = json.loads(text)
    note("found", [len(text.encode()), len(found["events"]), found.get("more", False)])
    note("first", found["events"][0]["title" if query == "long" else "body"])
got = call("events_get", events=[dict(bridge=e["reference"]["bridge"], id=e["reference"]["id"]) for e in found["events"][:20]])
note("got", [len(got.encode()), len(json.loads(got)["events"])])
"##,
    );
    lab.say("Look");
    lab.settle(|_| None);
    let rows = |key: &str| -> Vec<(usize, usize, bool)> {
        let rows = lab.notes(key);
        rows.iter()
            .map(|r| serde_json::from_str(r).unwrap())
            .collect()
    };
    let found = rows("found");
    assert_eq!((found[0].1, found[0].2), (3, true));
    assert_eq!((found[1].1, found[1].2), (5, false));
    let first = lab.notes("first");
    assert_eq!(first[0], "Status 14", "the newest");
    assert!(first[2].starts_with("Long 79"), "{}", first[2]);
    let (bytes, count, more) = found[2];
    assert!(
        bytes <= 50 * 1024 && (10..50).contains(&count) && more,
        "{found:?}"
    );
    let (bytes, _): (usize, usize) = serde_json::from_str(&lab.last("got")).unwrap();
    assert!(bytes <= 50 * 1024, "{bytes}");
}
