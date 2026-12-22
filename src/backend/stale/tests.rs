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

fn slack(ts: &str, edit: &str, own: bool) -> Delivery {
    Delivery {
        key: format!("C1/{ts}/{edit}"),
        at: 10,
        target: json!({"object":"C1/10.000001","channel":"C1","root":"10.000001","ts":ts,
            "own":own,"state":{"ts":ts,"edit":(!edit.is_empty()).then_some(edit)}}),
        ..Default::default()
    }
}

fn mr(key: &str, at: Time, sha: &str) -> Delivery {
    Delivery {
        key: key.into(),
        at,
        target: json!({"object":"projects/1/merge_requests/1","state":{"sha":sha}}),
        ..Default::default()
    }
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
    ingest(&mut s, 2, slack("10.000001", "", false));
    ingest(&mut s, 3, mr("a", 100, "abc"));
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
    ingest(&mut s, 4, mr("b", 120, "def"));
    ingest(&mut s, 3, mr("old", 99, "def"));
    ingest(&mut s, 3, mr("a", 100, "abc"));
    let mut other = mr("other", 110, "def");
    other.target["object"] = json!("projects/1/merge_requests/2");
    ingest(&mut s, 3, other);
    assert!(s.tasks.is_empty());
    ingest(&mut s, 3, mr("b", 120, "def"));
    ingest(&mut s, 3, mr("b", 120, "def"));
    assert_eq!(s.tasks.len(), 1);
    assert_eq!(s.tasks[0].recheck, [pending, countdown]);
    let input = s.input(&s.tasks[0]);
    assert_eq!(input.proposals.len(), 2);
    assert_eq!(input.events.len(), 2); // unlinked arrivals stay out
    for id in [pending, countdown] {
        let p = s.proposal(id).unwrap();
        assert_eq!(p.status, Status::Superseded);
        assert_eq!(p.revision, 2);
        assert!(p.note.contains("head changed"));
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

#[test]
fn changed_head_on_a_replay_invalidates_without_duplicating_or_upgrading_an_old_turn() {
    let mut s = setup();
    let id = draft(&mut s, "First");
    let observed = s.next;
    ingest(&mut s, 3, mr("a", 100, "def"));
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert_eq!(s.event(6).unwrap().revision, 2);
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Always);
    let mut late = action("Late draft");
    late.observed = Some(observed);
    s.suggest_action(1, late, false, false).unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Superseded);
    ingest(&mut s, 3, mr("a", 99, "abc"));
    assert_eq!(s.event(6).unwrap().data.target["state"]["sha"], "def");
    assert_eq!(s.tasks.len(), 1);
}

#[test]
fn new_evidence_during_drafting_blocks_automatic_send_and_review_is_manual() {
    let mut s = setup();
    let first = draft(&mut s, "Old proposal");
    let observed = s.next;
    ingest(&mut s, 3, mr("b", 101, "def"));
    s.connections[0]
        .policies
        .insert("message.reply".into(), Policy::Always);
    let mut late = action("Out of date");
    late.observed = Some(observed);
    s.suggest_action(1, late, false, false).unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Superseded);
    let newest = s.events.last_mut().unwrap();
    newest.links.push(1);
    let mut replacement = action("Recovered");
    replacement.depends_on = vec![newest.id];
    let t = &s.tasks[0];
    assert!(t.recheck.contains(&first));
    let allowed = s.input(t).capabilities;
    s.complete(
        t.id,
        Ok(agents::Turn {
            output: AgentOutput {
                actions: vec![replacement],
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
fn slack_thread_replies_do_not_invalidate_reactions_but_edits_do() {
    let mut s = setup();
    let reply = draft(&mut s, "Reply");
    let mut reaction = action("eyes");
    reaction.kind = "message.react".into();
    reaction.depends_on.clear();
    s.suggest_action(1, reaction, false, false).unwrap();
    let react = s.proposals.last().unwrap().id;
    ingest(&mut s, 2, slack("10.000002", "", true));
    assert!(s.proposal(reply).unwrap().note.contains("already replied"));
    assert_eq!(s.proposal(react).unwrap().status, Status::Pending);
    ingest(&mut s, 2, slack("10.000001", "10.000003", false));
    assert_eq!(s.proposal(react).unwrap().status, Status::Superseded);
    assert!(s.proposal(react).unwrap().note.contains("edited"));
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
        ingest(&mut s, 4, mr(body, 110, "def"));
        assert_eq!(s.proposal(id).unwrap().status, expected);
    }
    ingest(&mut s, 3, mr("b", 110, "def"));
    assert_eq!(s.proposals[1].status, Status::Sent);
    assert_eq!(s.proposals[2].status, Status::Unknown);
    assert_eq!(s.tasks.len(), 1);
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
        },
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
fn a_thread_summary_replay_cancels_a_reply_but_not_an_unrelated_reaction() {
    let mut s = setup();
    let reply = draft(&mut s, "Answer");
    let mut reaction = action("eyes");
    reaction.kind = "message.react".into();
    s.suggest_action(1, reaction, false, false).unwrap();
    let reaction = s.proposals.last().unwrap().id;
    let mut refreshed = slack("10.000001", "", false);
    refreshed.target["state"]["last"] = json!("10.000002");
    ingest(&mut s, 2, refreshed.clone());
    ingest(&mut s, 2, refreshed);
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.proposal(reply).unwrap().status, Status::Superseded);
    assert_eq!(s.proposal(reaction).unwrap().status, Status::Pending);
    assert_eq!(s.tasks.len(), 1);
}

#[test]
fn later_routing_and_read_followups_keep_the_review_requirement() {
    let mut s = setup();
    let id = draft(&mut s, "Original");
    ingest(&mut s, 3, mr("b", 120, "def"));
    let event = s.events.last().unwrap().id;
    assert_eq!(s.proposal(id).unwrap().changed_by, Some(event));
    s.command(Command::Link {
        event,
        revision: 1,
        remove: None,
        add: Some(1),
    })
    .unwrap();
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
    s.decide(read, 1, true).unwrap();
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
    ingest(&mut s, 3, mr("b", 120, "def"));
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
fn slack_mcp_edit_supersedes_a_reaction_without_an_edit_timestamp() {
    let mut s = setup();
    s.events[0].data.target["state"]["content"] = json!("before");
    let mut reaction = action("eyes");
    reaction.kind = "message.react".into();
    s.suggest_action(1, reaction, false, false).unwrap();
    let mut edited = s.events[0].data.clone();
    edited.target["state"]["content"] = json!("after");
    ingest(&mut s, 2, edited.clone());
    ingest(&mut s, 2, edited);
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.events[0].revision, 2);
    assert_eq!(s.proposals.last().unwrap().status, Status::Superseded);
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
