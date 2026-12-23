use super::*;
use fixtures::{CHECKOUT, HOOKS};

#[test]
fn concept_history_has_consistent_ids_wakes_and_routes() {
    let s = fixtures::seed(now()).unwrap();
    assert!(s.demo);
    assert_eq!(s.streams.len(), 7);
    assert_eq!(s.connections.len(), 5);
    assert_eq!(s.guidelines.len(), 3);
    assert_eq!(s.events.len(), 40);
    assert_eq!(s.batches.len(), 14);
    assert_eq!(s.tasks.len(), 6);
    assert_eq!(s.proposals.len(), 6);
    assert!(
        s.events
            .windows(2)
            .all(|e| e[0].id < e[1].id && e[0].received <= e[1].received)
    );
    for e in &s.events {
        assert_eq!(s.connection(e.connection).unwrap().source, e.source);
        let decisions = s
            .batches
            .iter()
            .flat_map(|b| &b.decisions)
            .filter(|r| r.event == e.id)
            .collect::<Vec<_>>();
        assert_eq!(decisions.len(), usize::from(!e.pending));
        if let Some(r) = decisions.first() {
            assert_eq!(r.links, e.links);
            if let Some(id) = r.proposal {
                assert_eq!(s.proposal(id).unwrap().events, [e.id]);
            }
        }
    }
    for w in &s.streams {
        let linked = s
            .events
            .iter()
            .filter(|e| e.links.contains(&w.id))
            .map(|e| e.id)
            .collect::<Vec<_>>();
        let wakes = s
            .messages
            .iter()
            .filter(|m| m.stream == w.id && m.author == "Wake")
            .flat_map(|m| m.events.iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(wakes, linked);
        if w.name == "SDK release 2.4" {
            assert_eq!(linked.len(), 16);
            assert!(s.messages.iter().filter(|m| m.stream == w.id).count() > 40);
        }
    }
}

#[test]
fn scheduled_sort_respects_manual_links_and_runs_once() {
    let mut demo = Demo::new().unwrap();
    let e = demo.state.events.last().unwrap();
    let due = e.received + 180;
    assert_eq!(demo.state.sort_at, Some(due));
    let event = e.id;
    demo.submit(Command::Link {
        event,
        revision: e.revision,
        remove: None,
        add: Some(HOOKS),
    });
    demo.tick(due - 1);
    assert_eq!(demo.state.batches.len(), 14);
    demo.tick(due);
    demo.tick(due + 1);
    let s = demo.state();
    assert_eq!(s.batches.len(), 15);
    assert_eq!(s.batches.last().unwrap().decisions.len(), 1);
    assert_eq!(s.event(event).unwrap().links, [HOOKS]);
    assert_eq!(s.events[s.events.len() - 2].links, [HOOKS]);
    assert_eq!(s.sort_at, None);
    assert!(!s.sorting);
}

#[test]
fn bulk_link_changes_all_events_or_none() {
    let mut demo = Demo::new().unwrap();
    let unlinked: Vec<_> = demo
        .state
        .events
        .iter()
        .filter(|e| !e.links.contains(&HOOKS))
        .take(3)
        .map(|e| (e.id, e.revision))
        .collect();
    let mut stale = unlinked.clone();
    stale[2].1 += 1;
    demo.submit(Command::LinkAll {
        events: stale,
        stream: HOOKS,
    });
    assert!(!demo.state.notice.is_empty());
    for (id, revision) in &unlinked {
        let e = demo.state.event(*id).unwrap();
        assert_eq!(e.revision, *revision);
        assert!(!e.links.contains(&HOOKS));
    }
    demo.submit(Command::LinkAll {
        events: unlinked.clone(),
        stream: HOOKS,
    });
    assert!(demo.state.notice.is_empty());
    for (id, _) in &unlinked {
        assert!(demo.state.event(*id).unwrap().links.contains(&HOOKS));
    }
}

#[test]
fn manual_sort_uses_the_shared_routing_and_correction_rules() {
    let mut demo = Demo::new().unwrap();
    demo.submit(Command::Sort);
    let batch = demo.state.batches.last().unwrap();
    assert_eq!(batch.decisions[0].links, [HOOKS]);
    assert_eq!(batch.decisions[1].links, [CHECKOUT]);
    let event = batch.decisions[1].event;
    demo.submit(Command::Link {
        event,
        revision: demo.state.event(event).unwrap().revision,
        remove: Some(CHECKOUT),
        add: None,
    });
    demo.submit(Command::Resort {
        event,
        revision: demo.state.event(event).unwrap().revision,
    });
    demo.submit(Command::Sort);
    assert!(demo.state.notice.is_empty());
    let e = demo.state.event(event).unwrap();
    assert!(!e.pending && e.links.is_empty());
    assert_eq!(e.removed_links, [CHECKOUT]);
}

#[test]
fn approvals_apply_locally_and_reopening_resets_the_session() {
    let mut demo = Demo::new().unwrap();
    let proposals = demo.state.proposals.clone();
    for p in &proposals {
        demo.submit(Command::Decide {
            id: p.id,
            revision: p.revision,
            approve: true,
        });
        let q = demo.state.proposal(p.id).unwrap();
        assert!(demo.state.notice.is_empty(), "{}", demo.state.notice);
        if matches!(p.change, Change::Action(_) | Change::Push) {
            assert_eq!(q.status, Status::Sent);
            assert!(q.note.contains("Simulated"));
        } else {
            assert_eq!(q.status, Status::Approved);
        }
    }
    assert_eq!(demo.state.guidelines.len(), 4);
    assert!(demo.state.guidelines.iter().any(|g| g.text.contains("UTC")));
    assert!(
        demo.state
            .streams
            .iter()
            .any(|w| w.archived && w.name == "Search relevance")
    );
    assert!(
        demo.state
            .streams
            .iter()
            .any(|w| w.name == "Invoice PDF failures")
    );
    let fresh = Demo::new().unwrap();
    assert!(
        fresh
            .state
            .proposals
            .iter()
            .all(|p| p.status == Status::Pending)
    );
    assert!(fresh.state.streams.iter().all(|w| !w.archived));
    assert_eq!(fresh.state.guidelines.len(), 3);
}

#[test]
fn routing_without_an_event_cannot_be_approved() {
    let mut demo = Demo::new().unwrap();
    let id = demo.state.propose(Proposal {
        change: Change::Route(vec![CHECKOUT]),
        ..Default::default()
    });
    demo.submit(Command::Decide {
        id,
        revision: 1,
        approve: true,
    });
    assert_eq!(demo.state.notice, "Missing routing event");
    let proposal = demo.state.proposal(id).unwrap();
    assert_eq!(proposal.status, Status::Pending);
    assert_eq!(proposal.revision, 1);
}

#[test]
fn failed_edits_are_atomic_and_stale_reviews_cannot_overwrite_changes() {
    let mut demo = Demo::new().unwrap();
    let rule = demo.state.guidelines.last().unwrap().clone();
    let proposal = demo
        .state
        .proposals
        .iter()
        .find(|p| p.change == Change::Guideline(rule.id))
        .unwrap()
        .clone();
    demo.submit(Command::Guideline {
        scope: GuidelineScope::all(),
        id: rule.id,
        revision: rule.revision,
        name: rule.name.clone(),
        text: Some("New billing instruction".into()),
    });
    demo.submit(Command::Decide {
        id: proposal.id,
        revision: proposal.revision,
        approve: true,
    });
    assert!(!demo.state.notice.is_empty());
    assert_eq!(
        demo.state.proposal(proposal.id).unwrap().status,
        Status::Superseded
    );
    assert_eq!(
        demo.state.guidelines.last().unwrap().text,
        "New billing instruction"
    );
    let next = demo.state.next;
    demo.submit(Command::Create {
        name: "Invalid first message".into(),
        first: "\0".into(),
    });
    assert_eq!(demo.state.next, next);
    assert_eq!(demo.state.streams.len(), 7);
}

#[test]
fn discovery_folder_connections_and_scans_use_offline_substitutes() {
    let mut demo = Demo::new().unwrap();
    demo.submit(Command::Discover);
    assert!(demo.state.settings.tools.contains_key("mcp:notion"));
    demo.submit(Command::Grant(
        CHECKOUT,
        "/nonexistent/demo/repo".into(),
        true,
    ));
    assert_eq!(
        demo.state.stream(CHECKOUT).unwrap().folders,
        ["/nonexistent/demo/repo"]
    );
    let address = "https://demo.invalid";
    demo.submit(Command::Connect {
        connection: Box::new(Connection {
            name: "Test".into(),
            source: Source::GitLab,
            address: address.into(),
            interval: 1,
            enabled: true,
            ..Default::default()
        }),
        secret: "discard this".into(),
    });
    assert!(demo.state.notice.is_empty(), "{}", demo.state.notice);
    let c = demo.state.connections.last().unwrap();
    assert_eq!(c.address, address);
    assert!(c.credential.is_empty());
    assert!(!c.coverage.is_empty());
    let id = c.id;
    let count = c.coverage.len();
    demo.submit(Command::Scan(id));
    assert!(demo.state.connection(id).unwrap().coverage.len() > count);
    demo.submit(Command::Enable(id, false));
    demo.submit(Command::Scan(id));
    assert!(demo.state.notice.contains("Resume"));
    demo.submit(Command::Disconnect(id));
    assert!(demo.state.connection(id).is_none());
}

#[test]
fn demo_replies_locally_to_referenced_drafts_without_setup() {
    let mut demo = Demo::new().unwrap();
    let event = demo
        .state
        .events
        .iter()
        .find(|e| e.links.contains(&CHECKOUT))
        .unwrap()
        .id;
    demo.submit(Command::Draft(CHECKOUT, "Explain".into(), vec![event]));
    demo.submit(Command::Send {
        stream: CHECKOUT,
        text: "Explain".into(),
        events: vec![event],
    });
    assert!(!demo.state.drafts.contains_key(&CHECKOUT));
    assert_eq!(demo.state.tasks.last().unwrap().events, [event]);
    assert_eq!(demo.state.tasks.last().unwrap().status, "Completed");
    assert_eq!(demo.state.messages.last().unwrap().author, "Lead");
}
