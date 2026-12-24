use super::*;
use crate::discovery::{Goal, Stage};
use fixtures::{CHECKOUT, HOOKS};

#[test]
fn concept_history_has_consistent_ids_wakes_and_routes() {
    let s = fixtures::seed(now()).unwrap();
    assert!(s.demo);
    assert_eq!(s.streams.len(), 7);
    assert_eq!(s.connections.len(), 5);
    assert_eq!(s.guidelines.len(), 3);
    // Those that an import has brought are older, and nobody has sorted them.
    let imported = s.events.iter().filter(|e| e.imported).count();
    assert_eq!(imported, 36);
    assert_eq!(s.events.len() - imported, 40);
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
        assert_eq!(decisions.len(), usize::from(!e.pending && !e.imported));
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
            .filter(|e| e.links.contains(&w.id) && !e.imported)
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
        group: String::new(),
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

#[test]
fn an_import_makes_progress_leaves_one_gap_and_can_be_tried_again() {
    use crate::history::{Lookback, Progress};
    let mut demo = Demo::new().unwrap();
    // As if the bridge had been connected without its past.
    demo.state.connections[0].history = Default::default();
    let last = demo.state.next;
    let id = demo.state.connections[0].id;
    let news = |demo: &Demo| (demo.state.sort_at, demo.state.proposals.len());
    let before = news(&demo);
    let state = |demo: &Demo| {
        let c = demo.state.connection(id).unwrap();
        c.import_summary(now())
    };
    assert_eq!(state(&demo).state, Progress::NotAsked);

    demo.submit(Command::Import(id, Lookback::Days(30)));
    assert!(demo.state.notice.is_empty(), "{}", demo.state.notice);
    let mut at = now();
    let mut run = |demo: &mut Demo, seconds| {
        for _ in 0..seconds {
            at += 1;
            demo.tick(at);
        }
    };
    run(&mut demo, 3);
    let summary = state(&demo);
    let Progress::Running(share) = summary.state else {
        panic!("{:?}", summary.state);
    };
    assert!(share > 0. && share < 1.);
    assert!(summary.events > 0);

    // Paused, it waits.
    demo.submit(Command::Enable(id, false));
    assert_eq!(state(&demo).state, Progress::Waiting);
    demo.submit(Command::Enable(id, true));

    run(&mut demo, 60);
    let summary = state(&demo);
    assert_eq!(summary.state, Progress::Partial);
    let gaps: Vec<_> = summary.places.iter().flat_map(|p| &p.gaps).collect();
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert!(!gaps[0].lost && summary.can_retry());
    let events = demo.state.events.iter();
    let brought: Vec<_> = events.filter(|e| e.imported && e.id >= last).collect();
    assert_eq!(brought.len(), summary.events);
    let from = summary.from.unwrap();
    assert!(brought.iter().all(|e| !e.pending && e.links.is_empty()));
    assert!(
        brought
            .iter()
            .all(|e| e.data.at >= from && e.data.at < now())
    );
    assert_eq!(news(&demo), before, "nothing is sorted or proposed");

    demo.submit(Command::Import(id, Lookback::Now));
    run(&mut demo, 60);
    assert_eq!(state(&demo).state, Progress::Complete);

    demo.submit(Command::Import(id, Lookback::Days(90)));
    run(&mut demo, 2);
    demo.submit(Command::CancelImport(id));
    run(&mut demo, 5);
    assert_eq!(state(&demo).state, Progress::Cancelled);
}

#[test]
fn a_new_connection_in_the_demo_imports_what_was_chosen() {
    use crate::history::{Lookback, Progress};
    let mut demo = Demo::new().unwrap();
    let mut c = Connection {
        name: "Test".into(),
        source: Source::Jira,
        address: "https://demo.invalid".into(),
        username: "alex@acme.example".into(),
        interval: 5,
        enabled: true,
        ..Default::default()
    };
    c.history.wanted = Lookback::Days(7);
    demo.submit(Command::Connect {
        connection: Box::new(c),
        secret: String::new(),
    });
    assert!(demo.state.notice.is_empty(), "{}", demo.state.notice);
    let at = now();
    (1..60).for_each(|n| demo.tick(at + n));
    let c = demo.state.connections.last().unwrap();
    let summary = c.import_summary(now());
    assert_eq!(summary.state, Progress::Complete);
    assert!(summary.events > 0);
}

#[test]
fn a_discovery_leaves_only_drafts_until_it_is_confirmed() {
    let mut demo = Demo::new().unwrap();
    let sources: Vec<_> = demo.state.connections.iter().map(|c| c.id).collect();
    let before = demo.state.clone();
    demo.submit(Command::FindWork {
        sources,
        from: now() - 14 * 86_400,
    });
    assert_eq!(demo.state.reviews[0].stage, Stage::Searching);
    demo.tick(now() + 10);
    let d = demo.state.reviews[0].clone();
    assert_eq!(d.stage, Stage::Ready);
    let titles: Vec<_> = d
        .drafts
        .iter()
        .map(|d| (d.title.as_str(), d.selected))
        .collect();
    let found = [
        ("Payment retries redesign", true),
        ("OAuth migration", true),
        ("Limits for the public API", true),
        ("Deployment guide", false),
    ];
    assert_eq!(titles, found);
    // One of them is there already, and one event is only a guess.
    assert_eq!(d.drafts[1].goal, Goal::Stream(7));
    let unsure = d.drafts[0].evidence.iter().filter(|row| !row.sure);
    assert_eq!(unsure.filter(|row| !row.included).count(), 1);
    assert!(demo.state.events == before.events);
    assert!(demo.state.streams == before.streams);

    // Asking changes the drafts, a guideline waits for its check mark, and nothing else happens.
    demo.submit(Command::AskReview {
        id: d.id,
        text: "I always prefer names like Review !298 for Jon".into(),
    });
    assert!(
        demo.state
            .tasks
            .iter()
            .any(|t| t.review == Some(d.id) && t.status == "Running")
    );
    demo.tick(now() + 10);
    let d = demo.state.reviews[0].clone();
    assert!(d.drafts.iter().any(|d| d.title == "Review !298 for Jon"));
    assert!(matches!(d.rules.as_slice(), [rule] if !rule.selected));
    assert!(d.talk.last().is_some_and(|r| !r.mine));
    assert!(demo.state.guidelines == before.guidelines);

    demo.submit(Command::ConfirmReview {
        id: d.id,
        revision: d.revision,
    });
    assert_eq!(demo.state.notice, "");
    assert_eq!(demo.state.streams.len(), before.streams.len() + 2);
    assert_eq!(demo.state.reviews[0].stage, Stage::Confirmed);
    assert!(demo.state.guidelines == before.guidelines);
}

#[test]
fn a_search_for_related_events_offers_them_to_its_workstream() {
    let mut demo = Demo::new().unwrap();
    demo.submit(Command::FindRelated {
        stream: Some(CHECKOUT),
        text: "PAY-448".into(),
    });
    demo.tick(now() + 10);
    let d = demo.state.reviews[0].clone();
    assert_eq!(d.drafts.len(), 1);
    assert_eq!(d.drafts[0].goal, Goal::Stream(CHECKOUT));
    let linked = |s: &State| {
        let events = s.events.iter();
        events.filter(|e| e.links.contains(&CHECKOUT)).count()
    };
    let before = linked(&demo.state);
    demo.submit(Command::ConfirmReview {
        id: d.id,
        revision: d.revision,
    });
    let done = demo.state.reviews[0].done.unwrap();
    assert_eq!((done.created, done.extended), (0, 1));
    assert_eq!(linked(&demo.state), before + done.linked);

    demo.submit(Command::FindRelated {
        stream: None,
        text: "zebra".into(),
    });
    demo.tick(now() + 20);
    let d = demo.state.reviews.last().unwrap();
    assert_eq!((&d.stage, d.drafts.len()), (&Stage::Ready, 0));
}

#[test]
fn a_request_that_was_stopped_changes_nothing_any_more() {
    let mut demo = Demo::new().unwrap();
    let sources = demo.state.connections.iter().map(|c| c.id).collect();
    let from = now() - 14 * 86_400;
    demo.submit(Command::FindWork { sources, from });
    demo.tick(now() + 10);
    let id = demo.state.reviews[0].id;
    let text = "Merge payment retries and the OAuth migration".into();
    demo.submit(Command::AskReview { id, text });
    demo.submit(Command::StopReview(id));
    let stopped = demo.state.reviews[0].clone();
    demo.tick(now() + 1);
    demo.tick(now() + 10);
    let d = &demo.state.reviews[0];
    assert_eq!((&d.drafts, &d.talk), (&stopped.drafts, &stopped.talk));
}
