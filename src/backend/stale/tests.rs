use super::*;
use serde_json::json;

fn ingest(s: &mut State, connection: Id, data: Delivery) {
    s.scanned(
        connection,
        1,
        200,
        Ok(Scan {
            account: "team/me".into(),
            deliveries: vec![data],
            ..Default::default()
        }),
    );
}

fn event(key: &str, item: &str, kind: &str, text: &str) -> Delivery {
    Delivery {
        key: key.into(),
        at: 100,
        target: json!({"object":item,"v1":{"kind":kind,"text":text}}),
        ..Default::default()
    }
}
fn slack(ts: &str, text: &str) -> Delivery {
    let thread = "slack:thread:C1:10.000001";
    event(
        &format!("slack:msg:C1:{ts}"),
        thread,
        "message.channel",
        text,
    )
}
fn mr(note: &str, text: &str) -> Delivery {
    let item = "gitlab:mr:pay/api!1";
    event(
        &format!("gitlab:note:{note}"),
        item,
        "change.commented",
        text,
    )
}

fn setup() -> State {
    let mut s = State::default();
    s.streams.push(Workspace {
        id: 1,
        name: "Incident".into(),
        ..Default::default()
    });
    for (id, source) in [(2, Source::Slack), (3, Source::GitLab), (4, Source::GitLab)] {
        let (actions, reads) = providers::capabilities(source);
        s.connections.push(Connection {
            id,
            source,
            actions,
            reads,
            enabled: true,
            interval: 1,
            revision: 1,
            ..Default::default()
        });
    }
    s.next = 4;
    ingest(&mut s, 2, slack("10.000001", "Is it ready?"));
    ingest(&mut s, 3, mr("a", "Ready"));
    for e in &mut s.events {
        e.links.push(1);
        e.pending = false;
    }
    s
}

fn action(body: &str) -> Action {
    Action {
        event: 5,
        depends_on: vec![6],
        kind: "message.reply".into(),
        body: body.into(),
        ..Default::default()
    }
}

fn draft(s: &mut State, body: &str) -> Id {
    s.suggest_action(1, action(body), false, false).unwrap();
    s.proposals.last().unwrap().id
}

#[test]
fn cross_bridge_target_changes_cancel_countdowns_once_and_survive_restart() {
    let mut s = setup();
    let pending = draft(&mut s, "Deployment failed.");
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Countdown(60));
    let countdown = draft(&mut s, "We are looking into it.");
    assert!(matches!(
        s.proposal(countdown).unwrap().status,
        Status::Countdown(_)
    ));
    // Another account, another comment, and the same one again.
    ingest(&mut s, 4, mr("a", "Not yet"));
    ingest(&mut s, 3, mr("b", "Not yet"));
    ingest(&mut s, 3, mr("a", "Ready"));
    assert!(s.tasks.is_empty());
    ingest(&mut s, 3, mr("a", "Not yet"));
    ingest(&mut s, 3, mr("a", "Not yet"));
    assert_eq!(s.tasks.len(), 1);
    assert_eq!(s.tasks[0].recheck, [pending, countdown]);
    let input = s.input(&s.tasks[0]);
    assert_eq!(input.proposals.len(), 2);
    assert_eq!(input.events.len(), 2); // unlinked arrivals stay out
    for id in [pending, countdown] {
        let p = s.proposal(id).unwrap();
        assert_eq!(p.status, Status::Superseded);
        assert_eq!(p.revision, 2);
        assert_eq!(p.note, "GitLab updated event #6.");
        assert!(s.decide(id, 1, true).is_err());
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut store, empty) = Store::open(dir.path()).unwrap();
    store.commit(&empty, &s).unwrap();
    drop(store);
    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.recover();
    assert_eq!(s.tasks.len(), 1);
    assert_eq!(s.proposal(countdown).unwrap().events, [5, 6]);
    assert_eq!(s.proposal(countdown).unwrap().status, Status::Superseded);
}

/// A new reply also changes what an event brings along, but it isn't an edit.
#[test]
fn an_edit_in_a_thread_is_known_since_the_last_one() {
    let with = |rows: &[(&str, &str)]| {
        let rows = rows.iter().map(|(id, text)| json!({"id":id,"text":text}));
        let mut data = mr("c", "Me too");
        data.target["v1"]["context"] = rows.collect();
        data
    };
    let mut s = setup();
    ingest(&mut s, 3, with(&[("a", "Keep it?")]));
    let mut edited = |rows: &[(&str, &str)]| {
        ingest(&mut s, 3, with(rows));
        let e = s.events.last().unwrap();
        assert_eq!(e.changed, 0);
        let ids = e.reworded.iter().map(|(at, id)| (s.next - at, id.clone()));
        ids.collect::<Vec<_>>()
    };
    assert_eq!(edited(&[("a", "Keep it?"), ("b", "Both?")]), []);
    let now = |id: &str| vec![(0, id.to_owned())];
    assert_eq!(edited(&[("a", "Drop it?"), ("b", "Both?")]), now("a"));
    assert_eq!(edited(&[("a", "Drop all?"), ("b", "Both?")]), now("a"));
    assert_eq!(edited(&[("b", "Both?")]), []);
    assert_eq!(edited(&[("b", "None?")]), now("b"));
}

/// Only a log line comes without the name of the search that a scan has found it with.
#[test]
fn a_title_from_a_lookup_counts() {
    let v1 = |kind: &str, title: &str| json!({"kind":kind,"title":title});
    for (kind, title) in [("change.opened", "Now"), ("query.result", "Before")] {
        let mut old = event("x:1", "x:item:1", kind, "");
        (old.scope, old.title) = ("pay/api".into(), "Before".into());
        old.target["v1"] = v1(kind, "Before");
        old.target["v1"]["subject_title"] = json!("Before");
        let mut new = event("x:1", "x:item:1", kind, "");
        new.title = "Now".into();
        new.target["v1"] = v1(kind, "Now");
        new.target["requested"] = json!(true);
        keep_place(&old, &mut new);
        assert_eq!((&*new.scope, &*new.title), ("pay/api", title));
        assert_eq!(new.target["v1"]["title"], title);
    }
}

#[test]
fn a_deletion_invalidates_also_what_had_no_text() {
    let mut s = setup();
    s.events[1].data.target["v1"]["text"].take();
    let id = draft(&mut s, "Ready to go");
    let mut gone = Delivery::clone(&s.events[1].data);
    gone.target["deleted"] = json!(true);
    ingest(&mut s, 3, gone);
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
}

#[test]
fn an_edit_invalidates_without_duplicating_or_upgrading_an_old_turn() {
    let mut s = setup();
    let id = draft(&mut s, "First");
    let observed = s.next;
    ingest(&mut s, 3, mr("a", "Not yet"));
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert_eq!(s.proposal(id).unwrap().changed_by, Some(6));
    assert_eq!(s.event(6).unwrap().revision, 2);
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Always);
    let mut late = action("Late draft");
    late.observed = Some(observed);
    s.suggest_action(1, late, false, false).unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Superseded);
    assert_eq!(s.tasks.len(), 1);

    // What the review proposes instead waits all the same.
    let t = &s.tasks[0];
    assert!(t.recheck.contains(&id));
    let allowed = s.input(t).capabilities;
    s.complete(
        t.id,
        Ok(agents::Turn {
            output: AgentOutput {
                actions: vec![action("Recovered")],
                ..Default::default()
            },
            allowed,
            patch: None,
        }),
    );
    let p = s.proposals.last().unwrap();
    assert_eq!(p.body, "Recovered");
    assert_eq!(p.status, Status::Pending);
    assert!(s.check_dispatch(p).is_ok());
}

#[test]
fn another_message_in_the_thread_does_not_invalidate_a_reply_or_reaction_but_an_edit_does() {
    let mut s = setup();
    let reply = draft(&mut s, "Reply");
    let mut reaction = action("eyes");
    reaction.kind = "message.react".into();
    reaction.depends_on.clear();
    s.suggest_action(1, reaction, false, false).unwrap();
    let react = s.proposals.last().unwrap().id;
    ingest(&mut s, 2, slack("10.000002", "Me too"));
    for id in [reply, react] {
        assert_eq!(s.proposal(id).unwrap().status, Status::Pending);
    }
    ingest(&mut s, 2, slack("10.000001", "Is it ready now?"));
    for id in [reply, react] {
        let p = s.proposal(id).unwrap();
        assert_eq!(p.status, Status::Superseded);
        assert_eq!(p.note, "Slack updated event #5.");
    }
}

#[test]
fn only_the_current_pending_revision_can_be_withdrawn_and_bad_turns_roll_back() {
    let mut s = setup();
    let id = draft(&mut s, "First");
    let second = draft(&mut s, "Second");
    let request = |id| Withdrawal {
        id,
        revision: 1,
        reason: "Already handled".into(),
    };
    assert!(s.withdraw(2, request(id)).is_err());
    let task = s.queue(1, "Lead", "Review".into(), vec![]).id;
    assert_eq!(s.input(s.tasks.last().unwrap()).proposals.len(), 2);
    s.command(Command::Edit {
        id: second,
        revision: 1,
        body: "My edit".into(),
    })
    .unwrap();
    s.complete(
        task,
        Ok(agents::Turn {
            output: AgentOutput {
                withdrawals: vec![request(id), request(second)],
                ..Default::default()
            },
            allowed: Default::default(),
            patch: None,
        }),
    );
    assert_eq!(s.proposal(id).unwrap().status, Status::Pending);
    assert_eq!(s.proposal(second).unwrap().body, "My edit");
    s.decide(second, 2, true).unwrap();
    assert!(
        s.withdraw(
            1,
            Withdrawal {
                revision: 3,
                ..request(second)
            }
        )
        .is_err()
    );
    let task = s.queue(1, "Lead", "Review".into(), vec![]).id;
    s.complete(
        task,
        Ok(agents::Turn {
            output: AgentOutput {
                withdrawals: vec![request(id)],
                ..Default::default()
            },
            allowed: Default::default(),
            patch: None,
        }),
    );
    let p = s.proposal(id).unwrap();
    assert_eq!(p.status, Status::Withdrawn);
    assert_eq!(p.revision, 2);
    assert!(p.note.contains("Already handled"));
    assert!(s.decide(id, 1, true).is_err());
}

#[test]
fn dispatch_precondition_failures_prompt_review_but_attempted_outcomes_are_preserved() {
    let mut s = setup();
    let id = draft(&mut s, "Reply");
    s.decide(id, 1, true).unwrap();
    s.dispatched(id, Err(providers::outdated("Thread changed")));
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert_eq!(s.tasks[0].recheck, [id]);
    for (body, result, expected) in [
        ("Sent", Ok("Delivered".into()), Status::Sent),
        ("Uncertain", Err("Unknown: timeout".into()), Status::Unknown),
    ] {
        let id = draft(&mut s, body);
        s.decide(id, 1, true).unwrap();
        s.dispatched(id, result);
        ingest(&mut s, 3, mr("a", body));
        assert_eq!(s.proposal(id).unwrap().status, expected);
    }
    ingest(&mut s, 3, mr("a", "Not yet"));
    assert_eq!(s.proposals[1].status, Status::Sent);
    assert_eq!(s.proposals[2].status, Status::Unknown);
    assert_eq!(s.tasks.len(), 2);
    assert!(s.tasks[1].recheck.is_empty());
    assert!(s.tasks[1].prompt.starts_with(workspace::USER_ACTION));
}

/// An agent that gets such an event knows the commit or status. Any other event has only what was
/// so when it was read.
#[test]
fn a_push_a_move_and_an_alert_are_news() {
    let push = "gitlab:version:pay/api!118:2";
    let note = "gitlab:note:pay/api!118:9";
    let head = json!({"head_sha":"a"});
    let status = |now: &str| json!({"status":now});
    let moved = |to: &str| json!({"status":"Done","to_status":to});
    for (kind, key, fields, news) in [
        ("change.updated", push, head.clone(), true),
        // GitLab says the same for a new description.
        ("change.updated", note, head.clone(), false),
        ("change.updated", "forge:2", head.clone(), true),
        ("change.commented", note, head, false),
        ("ticket.transitioned", "jira:7", moved("Done"), true),
        // It was moved again since.
        ("ticket.transitioned", "jira:7", moved("Open"), false),
        ("ticket.transitioned", "jira:7", status("Done"), true),
        ("ticket.commented", "jira:8", status("Done"), false),
        ("alert.fired", "sentry:9", status("unresolved"), true),
        ("alert.fired", "sentry:9", status("resolved"), false),
        ("alert.resolved", "sentry:9", status("resolved"), true),
        ("alert.resolved", "sentry:9", status("ignored"), false),
    ] {
        let mut e = Event::default();
        e.data.key = key.into();
        e.data.target = json!({"object":key,"v1":{"kind":kind,"fields":fields}});
        let field = usize::from(!kind.starts_with("change."));
        assert_eq!(is_news(&e, field), news, "{kind} {:?}", e.data.target);
        // A scan has read something else in it since.
        e.moved[field] = Some((9, "b".into()));
        assert!(!is_news(&e, field), "{kind}");
    }
}

/// A scan can bring thousands of events into a long history. Each is compared only with the
/// drafts that it is about, and the history is searched only for another commit.
#[test]
fn an_arrival_without_news_costs_nothing_for_drafts_of_named_items() {
    let mut s = setup();
    let about = |id: Id, iid: u64, head: &str| Event {
        id,
        connection: 3,
        source: Source::GitLab,
        data: Delivery {
            key: format!("gitlab:note:pay/api!{iid}:{id}"),
            target: json!({"object":format!("gitlab:mr:pay/api!{iid}"),"v1":{
                "subject":format!("gitlab:mr:pay/api!{iid}"),"fields":{"head_sha":head}}}),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let old = 7..20_007;
    s.events
        .extend(old.clone().map(|id| about(id, id % 100, "a")));
    let drafts = old.end..old.end + 30;
    s.proposals.extend(drafts.clone().map(|id| Proposal {
        id,
        stream: 1,
        change: Change::Action("change.comment".into()),
        item: Some(Item {
            connection: 3,
            id: "gitlab:mr:pay/api!118".into(),
            ..Default::default()
        }),
        payload: json!({"binding":{"basis":{"item":{"head_sha":"a","status":null}}}}),
        ..Default::default()
    }));
    let start = std::time::Instant::now();
    let arrivals = drafts.end..drafts.end + 2_000;
    for id in arrivals.clone() {
        // Another merge request, or a comment on this one that has no news.
        let (iid, head) = if id % 2 == 0 { (7, "b") } else { (118, "a") };
        s.events.push(about(id, iid, head));
        s.review_changes(Some(&[s.events.len() - 1]));
    }
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    assert!(s.proposals.iter().all(|p| p.status == Status::Pending));

    s.events.push(about(arrivals.end, 118, "b"));
    s.review_changes(Some(&[s.events.len() - 1]));
    assert!(s.proposals.iter().all(|p| p.status == Status::Superseded));
}

#[test]
fn read_followups_keep_the_review_requirement() {
    let mut s = setup();
    let id = draft(&mut s, "Original");
    ingest(&mut s, 3, mr("a", "Not yet"));
    let event = 6;
    let wake = s.tasks.last().unwrap();
    assert_eq!(wake.recheck, [id]);
    let turn = s.input(wake);
    assert!(turn.events.iter().any(|e| e.id == event));
    assert!(turn.proposals.iter().any(|p| p.id == id));
    let task = wake.id;
    s.complete(
        task,
        Ok(agents::Turn {
            output: AgentOutput {
                reads: vec![Action {
                    event,
                    kind: "object".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            allowed: turn.capabilities,
            patch: None,
        }),
    );
    let read = s.proposals.last().unwrap().id;
    assert_eq!(s.proposal(read).unwrap().status, Status::Sending);
    s.dispatched(read, Ok("Recovered".into()));
    let task = s.tasks.last().unwrap();
    assert_eq!(task.recheck, [id]);
    let mut answer = action("Updated");
    answer.depends_on = vec![event];
    let allowed = s.input(task).capabilities;
    let task = task.id;
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Always);
    s.complete(
        task,
        Ok(agents::Turn {
            output: AgentOutput {
                actions: vec![answer],
                ..Default::default()
            },
            allowed,
            patch: None,
        }),
    );
    let replacement = s.proposals.last().unwrap();
    assert_eq!(replacement.body, "Updated");
    assert_eq!(replacement.status, Status::Pending);
}

#[test]
fn withdrawing_a_countdown_cannot_touch_system_or_decided_proposals() {
    let mut s = setup();
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Countdown(30));
    let id = draft(&mut s, "Original");
    let req = |id| Withdrawal {
        id,
        revision: 1,
        reason: "Issue resolved".into(),
    };
    s.withdraw(1, req(id)).unwrap();
    assert_eq!(s.proposal(id).unwrap().status, Status::Withdrawn);
    for change in [
        Change::Create,
        Change::Route(vec![1]),
        Change::Tool("Edit".into()),
        Change::Push,
    ] {
        let id = s.propose(Proposal {
            stream: 1,
            change,
            ..Default::default()
        });
        assert!(s.withdraw(1, req(id)).is_err());
    }
    for status in [
        Status::Sent,
        Status::Unknown,
        Status::Failed,
        Status::Rejected,
        Status::Sending,
        Status::Approved,
    ] {
        let id = s.propose(Proposal {
            stream: 1,
            change: Change::Action("message.reply".into()),
            status,
            ..Default::default()
        });
        assert!(s.withdraw(1, req(id)).is_err());
    }
}

#[test]
fn delegated_review_cannot_turn_into_an_automatic_write() {
    let mut s = setup();
    let id = draft(&mut s, "Initial");
    ingest(&mut s, 3, mr("a", "Not yet"));
    s.complete(
        s.tasks[0].id,
        Ok(agents::Turn {
            output: AgentOutput {
                tasks: vec![Delegation {
                    label: "Verify facts".into(),
                    task: "Check facts".into(),
                    capability: SubagentCapability::ReadOnly,
                }],
                ..Default::default()
            },
            allowed: Default::default(),
            patch: None,
        }),
    );
    let child = s.tasks.last().unwrap();
    assert_eq!(child.role, "Subagent");
    assert_eq!(child.label, "Verify facts");
    assert_eq!(child.capability, SubagentCapability::ReadOnly);
    s.complete(
        child.id,
        Ok(agents::Turn {
            output: AgentOutput {
                text: "Updated".into(),
                ..Default::default()
            },
            allowed: Default::default(),
            patch: None,
        }),
    );
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Always);
    let lead = s.tasks.last().unwrap();
    assert_eq!(lead.role, "Lead");
    assert_eq!(lead.recheck, [id]);
    let mut reply = action("I will verify.");
    reply.depends_on.clear();
    s.complete(
        lead.id,
        Ok(agents::Turn {
            output: AgentOutput {
                actions: vec![reply],
                ..Default::default()
            },
            allowed: s.input(lead).capabilities,
            patch: None,
        }),
    );
    assert_eq!(s.proposals.last().unwrap().status, Status::Pending);
}

#[test]
fn recovery_pauses_token_slack_and_invalidates_unfinished_approvals() {
    let mut s = setup();
    let id = draft(&mut s, "Don't send");
    s.connections[0].credential = "old-key".into();
    s.connections[0].address = "https://slack.com".into();
    s.recover();
    s.recover();
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert_eq!(s.connections[0].credential, "old-key");
    assert!(!s.connections[0].enabled);
    assert_eq!(s.connections[0].revision, 2);
    assert!(s.command(Command::Enable(2, true)).is_err());
    s.command(Command::Disconnect(2)).unwrap();
    assert_eq!(s.events.len(), 2);
}
