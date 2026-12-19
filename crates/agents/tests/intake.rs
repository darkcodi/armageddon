//! The intake (M6-host-intake): stored events read by a cursor, triaged once in bursts, and
//! a thread's asks drafted by its one drafter. On a MemoryStore holding the events, a
//! FakeInference answering triage, FakeRuntime drafters, FakeTools making the cards, and
//! tokio's clock paused, so the collector's debounce and cooldown pass at once.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
mod intake_world;

use intake_world::*;

// ---------------------------------------------------------------- a burst to a reply

#[tokio::test(start_paused = true)]
async fn a_burst_gives_each_thread_one_drafter_whose_proposal_is_filed_under_its_record() {
    let (ga, gb) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&ga), drafter(&gb)],
        vec![asks(3)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.add(ask(12, THREAD_A));
    x.add(ask(14, THREAD_B));
    x.until("two drafters working", |x| {
        x.drafters().iter().filter(|r| working(r)).count() == 2
    })
    .await;
    // One call for the burst, its record kept with the cursor at its last seq.
    assert_eq!(x.inference.requests().len(), 1);
    let t = x.store.triages();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].through, t[0].events.clone()), (3, vec![1, 2, 3]));
    assert_eq!(x.store.cursor(), Some(3));
    let mut drafters = x.drafters();
    drafters.sort_by_key(|r| r.given_through);
    let (a, b) = (&drafters[0], &drafters[1]);
    assert_eq!(a.setup.role, Role::Drafter);
    assert_eq!(a.setup.thread, Some(thread(THREAD_A)));
    assert_eq!(a.setup.workstream, Some(ws()));
    assert_eq!(a.given_through, Some(2));
    assert_eq!(
        a.setup.proposes,
        Proposes::Reply {
            bridge: slack(),
            r#in: "slack:msg:C0123:1734259012.000100".try_into().unwrap(),
        }
    );
    assert_eq!(b.setup.thread, Some(thread(THREAD_B)));
    assert_eq!(b.given_through, Some(3));
    // The first turn holds the thread in its data block.
    assert!(x.sent().iter().any(|s| s.contains("question 12?")));
    // Proposed with a workstream of the model's: filed under the record's.
    let run_a = x
        .launcher
        .launched()
        .iter()
        .position(|(l, _)| l.session == a.id)
        .unwrap();
    assert_eq!(
        x.propose(run_a, "slack:msg:C0123:1734259012.000100", "On it.")
            .await,
        DoneWords::ProposalSaved
    );
    let cards = x.store.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].workstream.as_deref(), Some(WS));
    assert_eq!(cards[0].session, a.id);
    ga.open();
    gb.open();
    x.until("both done", |x| {
        x.drafters()
            .iter()
            .all(|r| matches!(r.state, SessionState::Done { .. }))
    })
    .await;
    let a = x.store.record(&a.id).unwrap();
    assert_eq!(
        a.state,
        SessionState::Done {
            summary: Some("Drafted the reply.".into())
        }
    );
    // Each run through the governor, and charged.
    x.until("both charged", |x| {
        x.ledger
            .entries()
            .iter()
            .filter(|e| e.charge.is_some())
            .count()
            == 2
    })
    .await;
}

/// A loose drafter, for an event in no workstream: its proposal is filed loose, whatever
/// the model wrote.
#[tokio::test(start_paused = true)]
async fn a_drafter_for_an_event_in_no_workstream_files_its_proposal_loose() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    let mut e = ask(10, THREAD_A);
    e.workstream = None;
    x.add(e);
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    assert_eq!(x.drafters()[0].setup.workstream, None);
    let (run, tools) = x.run_tools(0);
    assert_eq!(w(tools.run(&run)).await.unwrap().workstream, None);
    x.propose(0, "slack:msg:C0123:1734259010.000100", "On it.")
        .await;
    assert_eq!(x.store.cards()[0].workstream, None);
    g.open();
}

// ---------------------------------------------------------------- the cursor

#[tokio::test(start_paused = true)]
async fn the_first_start_begins_at_the_newest_event() {
    let store = MemoryStore::default();
    store.store_event(ask(1, THREAD_A));
    store.store_event(ask(2, THREAD_A));
    let g = Gate::new();
    let x = world(store, vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(3, THREAD_B));
    x.until("one drafter", |x| x.drafters().len() == 1).await;
    let t = x.store.triages();
    assert_eq!((t[0].through, t[0].events.clone()), (3, vec![3]));
    assert_eq!(x.store.reads()[0].0, 2, "read from the newest at the start");
    g.open();
}

#[tokio::test(start_paused = true)]
async fn a_batch_the_rules_drop_whole_moves_the_cursor_and_is_never_read_again() {
    let x = world(MemoryStore::default(), vec![], vec![]).await;
    for n in 1..=3 {
        let mut e = ask(n, THREAD_A);
        e.history = true;
        x.add(e);
    }
    x.until("recorded", |x| x.store.cursor() == Some(3)).await;
    let t = x.store.triages();
    assert_eq!((t[0].through, t[0].events.clone()), (3, vec![]));
    let mut mine = ask(4, THREAD_A);
    mine.event.actor =
        serde_json::from_value(json!({"id": "U0Z", "name": "zzz", "is_me": true})).unwrap();
    x.add(mine);
    x.until("recorded again", |x| x.store.cursor() == Some(4))
        .await;
    // Each seq read once: nothing at or below a recorded cursor again.
    let mut read: Vec<i64> = x.store.reads().into_iter().flat_map(|(_, s)| s).collect();
    read.sort_unstable();
    assert_eq!(read, vec![1, 2, 3, 4]);
    assert!(x.inference.requests().is_empty());
    assert!(x.drafters().is_empty());
}

/// History is stored and never triaged; an event after its scope's line is, even late.
#[tokio::test(start_paused = true)]
async fn a_new_bridges_backfill_is_recorded_untriaged_and_what_follows_is_triaged() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(2)]).await;
    for n in 1..=4 {
        let mut e = ask(n, THREAD_A);
        e.history = true;
        x.add(e);
    }
    x.until("the backfill recorded", |x| x.store.cursor() == Some(4))
        .await;
    assert_eq!(x.store.triages()[0].events, Vec::<i64>::new());
    assert!(x.inference.requests().is_empty());
    // After the line: triaged. The late one occurred before the other, and is triaged too.
    x.add(ask(20, THREAD_B));
    x.add(ask(15, THREAD_B));
    x.until("triaged", |x| x.store.cursor() == Some(6)).await;
    assert_eq!(x.store.triages()[1].events, vec![5, 6]);
    assert_eq!(x.inference.requests().len(), 1);
    assert_eq!(x.drafters().len(), 1);
    g.open();
}

#[tokio::test(start_paused = true)]
async fn an_event_edited_before_its_burst_is_triaged_once() {
    let x = world(
        MemoryStore::default(),
        vec![],
        vec![json!({"verdicts": []})],
    )
    .await;
    let mut e = stored(message(10, THREAD_A, "message.channel", "lunch?"));
    x.add(e.clone());
    e.event.text = Some("lunch at 1?".try_into().unwrap());
    x.add(e);
    x.until("recorded", |x| x.store.cursor() == Some(2)).await;
    assert_eq!(x.store.triages()[0].events, vec![1, 2]);
    let (req, _) = &x.inference.requests()[0];
    assert!(req.prompt.contains("\"lunch at 1?\""));
    assert!(!req.prompt.contains("\"lunch?\""));
}

/// The collector holds 10 when 25 more are stored: it reads only its room, so the burst
/// fills at the batch's end and the record holds every event to `through`. The 10 left are
/// triaged once by the next daemon.
#[tokio::test(start_paused = true)]
async fn a_burst_filled_mid_batch_then_a_restart_triages_the_rest_once() {
    let quiet = json!({"verdicts": []});
    let x = world(MemoryStore::default(), vec![], vec![quiet.clone(); 3]).await;
    let chat = |n: u32| stored(message(n, THREAD_A, "message.channel", "chat"));
    for n in 1..=10 {
        x.add(chat(n));
    }
    x.until("ten read", |x| {
        x.store.reads().iter().map(|(_, s)| s.len()).sum::<usize>() == 10
    })
    .await;
    for n in 11..=35 {
        x.store.store_event(chat(n));
    }
    x.signal();
    x.until("the full burst recorded", |x| !x.store.triages().is_empty())
        .await;
    // With 10 waiting, it read only the 15 that fit.
    let after_ten = x.store.reads().into_iter().find(|(from, _)| *from == 10);
    assert_eq!(after_ten.unwrap().1, (11..=25).collect::<Vec<i64>>());
    let t = x.store.triages();
    assert_eq!(t[0].through, 25);
    assert_eq!(t[0].events, (1..=25).collect::<Vec<i64>>());
    // The daemon dies before the next burst: a new one on what the store holds.
    let y = world(x.store.copy(), vec![], vec![quiet]).await;
    y.until("the rest recorded", |y| y.store.cursor() == Some(35))
        .await;
    let t = y.store.triages();
    assert_eq!(t.len(), 2);
    assert_eq!(t[1].events, (26..=35).collect::<Vec<i64>>());
}

/// The daemon dies after the drafter started and before the record: the next one triages
/// the burst again, finds the drafter, and gives it nothing twice.
#[tokio::test(start_paused = true)]
async fn a_restart_between_a_bursts_drafter_and_its_record_triages_it_once() {
    let g = Gate::new();
    let store = MemoryStore::default();
    store.refuse_records();
    let x = world(store, vec![drafter(&g)], vec![asks(2)]).await;
    x.add(ask(10, THREAD_A));
    x.add(ask(12, THREAD_A));
    x.until("the drafter working", |x| x.drafters().iter().any(working))
        .await;
    // Its thread and what it was given were written before its run was admitted.
    let first = x
        .store
        .log()
        .into_iter()
        .find_map(|w| match w {
            armageddon_agents::host::memory::Write::Saved(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert!(matches!(first.state, SessionState::Queued { .. }));
    assert_eq!(first.setup.thread, Some(thread(THREAD_A)));
    assert_eq!(first.given_through, Some(2));
    assert!(x.store.triages().is_empty());
    let g2 = Gate::new();
    let y = world(x.store.copy(), vec![drafter(&g2)], vec![asks(2)]).await;
    y.until("recorded", |y| y.store.cursor() == Some(2)).await;
    assert_eq!(y.store.triages().len(), 1);
    assert_eq!(y.inference.requests().len(), 1, "triaged again, once");
    assert_eq!(y.drafters().len(), 1, "no second drafter");
    // The restart resumed the drafter; it was sent the restart's line, never the thread
    // again.
    y.until("resumed", |y| !y.sent().is_empty()).await;
    assert!(
        y.sent().iter().all(|s| !s.contains("New messages")),
        "{:?}",
        y.sent()
    );
    g.open();
    g2.open();
}

// ---------------------------------------------------------------- one drafter per thread

/// Two asks in one thread a minute apart: one session, and one card, revised.
#[tokio::test(start_paused = true)]
async fn two_asks_in_one_thread_a_minute_apart_make_one_session_and_one_card() {
    let (g1, g2) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&g1), drafter(&g2)],
        vec![asks(1), asks(1)],
    )
    .await;
    let first_in = "slack:msg:C0123:1734259010.000100";
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    x.propose(0, first_in, "Thursday.").await;
    g1.open();
    x.until("done", |x| {
        matches!(x.drafters()[0].state, SessionState::Done { .. })
    })
    .await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    x.add(ask(11, THREAD_A));
    x.until("resumed", |x| x.starts() == [false, true]).await;
    assert_eq!(x.drafters().len(), 1);
    let more = x.sent().last().unwrap().clone();
    assert!(
        more.starts_with("New messages came in this thread."),
        "{more}"
    );
    assert!(more.contains("question 11?"));
    // Its second proposal revises the card: one card.
    assert_eq!(
        x.propose(1, first_in, "Thursday, and the notes Friday.")
            .await,
        DoneWords::ProposalRevised
    );
    let cards = x.store.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].revisions, 1);
    assert_eq!(x.drafters()[0].given_through, Some(2));
    g2.open();
}

/// Once its card is settled, a Done drafter is no longer its thread's: the next ask gets a
/// new one.
#[tokio::test(start_paused = true)]
async fn a_settled_card_lets_the_next_ask_have_a_new_drafter() {
    let (g1, g2) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&g1), drafter(&g2)],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    x.propose(0, "slack:msg:C0123:1734259010.000100", "Thursday.")
        .await;
    g1.open();
    x.until("done", |x| {
        matches!(x.drafters()[0].state, SessionState::Done { .. })
    })
    .await;
    x.store.settle(0);
    x.add(ask(11, THREAD_A));
    x.until("a second drafter", |x| x.drafters().len() == 2)
        .await;
    assert_eq!(x.starts(), [false, false]);
    g2.open();
}

/// A person's Retry of the thread's old drafter races the intake: the store refuses the new
/// one as busy, and the asks go to the old one, never dropped.
#[tokio::test(start_paused = true)]
async fn a_drafter_the_store_refuses_as_busy_gives_its_asks_to_the_current_one() {
    let (g1, g2) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&g1), drafter(&g2)],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    g1.open();
    x.until("done", |x| {
        matches!(x.drafters()[0].state, SessionState::Done { .. })
    })
    .await;
    let old: HostSessionId = x.drafters()[0].id.clone();
    x.store.busy_once(old.clone());
    x.add(ask(11, THREAD_A));
    x.until("the old one resumed", |x| x.starts() == [false, true])
        .await;
    assert_eq!(x.drafters().len(), 1);
    assert!(x.sent().last().unwrap().contains("question 11?"));
    assert_eq!(x.store.record(&old).unwrap().given_through, Some(2));
    g2.open();
}

/// A thread's new ask while its drafter works goes to the same process.
#[tokio::test(start_paused = true)]
async fn a_new_ask_while_its_drafter_works_goes_to_the_same_process() {
    let g = Gate::new();
    let x = world(
        MemoryStore::default(),
        vec![drafter(&g)],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    x.add(ask(11, THREAD_A));
    // Given to it (the record says so before it is sent); the fake reads its input past
    // the gate.
    x.until("given", |x| x.drafters()[0].given_through == Some(2))
        .await;
    g.open();
    x.until("sent to it", |x| x.sent().len() == 2).await;
    assert!(x.sent()[1].starts_with("New messages came in this thread."));
    assert_eq!(x.starts(), [false]);
    assert_eq!(x.drafters().len(), 1);
}

/// Every tool but `run` and `propose_action` goes to the daemon's tools unchanged, with the
/// run as the host knows it; a run that has ended serves nothing.
#[tokio::test(start_paused = true)]
async fn the_daemons_tools_get_the_run_and_an_ended_run_serves_nothing() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let (run, tools) = x.run_tools(0);
    let rec = w(tools.run(&run)).await.unwrap();
    assert_eq!(
        (rec.role, rec.live, rec.worktree.clone()),
        (Role::Drafter, true, None)
    );
    let search = serde_json::from_value(json!({"query": "PAY-42"})).unwrap();
    w(tools.events_search(&run, search)).await.unwrap();
    let calls = x.tools.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, McpTool::EventsSearch);
    assert_eq!(calls[0].0.session, x.drafters()[0].id);
    assert_eq!(calls[0].0.run, run);
    assert_eq!(calls[0].0.record, rec);
    g.open();
    x.until("done", |x| {
        matches!(x.drafters()[0].state, SessionState::Done { .. })
    })
    .await;
    assert_eq!(w(tools.run(&run)).await, None);
}

/// The store keeps one drafter to a thread: the host refuses a second, naming the first, and
/// launches nothing for it.
#[tokio::test(start_paused = true)]
async fn the_host_refuses_a_second_drafter_for_a_thread() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let first = x.drafters()[0].clone();
    let err = w(x.host.start_given(first.setup.clone(), Some(9)))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, HostError::DrafterBusy { current } if *current == first.id),
        "{err:?}"
    );
    assert_eq!(x.drafters().len(), 1);
    assert_eq!(x.launcher.launched().len(), 1);
    g.open();
}

// ---------------------------------------------------------------- ended drafters

/// A drafter's run that waits until it is stopped.
fn hanging() -> Script {
    Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }
}

fn stopped(r: &SessionRecord) -> bool {
    r.state == SessionState::Stopped
}

/// The intake's More never runs a stopped or failed session again: it answers Ended, launches
/// nothing and changes nothing.
#[tokio::test(start_paused = true)]
async fn more_for_a_stopped_or_failed_session_is_refused_and_changes_nothing() {
    let failing = Script {
        on_start: vec![],
        turns: vec![vec![Step::Exit(1)]],
    };
    let x = world(
        MemoryStore::default(),
        vec![hanging(), failing],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let a = x.drafters()[0].id.clone();
    w(x.host.stop(&a)).await.unwrap();
    x.until("stopped", |x| {
        x.store.record(&a).is_some_and(|r| stopped(&r))
    })
    .await;
    x.add(ask(10, THREAD_B));
    x.until("failed", |x| {
        x.drafters()
            .iter()
            .any(|r| matches!(r.state, SessionState::Failed { .. }))
    })
    .await;
    let b = x
        .drafters()
        .into_iter()
        .find(|r| matches!(r.state, SessionState::Failed { .. }))
        .unwrap()
        .id;
    for id in [a, b] {
        let before = x.store.record(&id).unwrap();
        let err = w(x
            .host
            .more(&id, Turn::more(String::from("New messages.")), 99))
        .await
        .unwrap_err();
        assert!(matches!(err, HostError::Ended), "{err:?}");
        assert_eq!(x.store.record(&id).unwrap(), before);
    }
    assert_eq!(x.launcher.launched().len(), 2);
}

/// The person stops a thread's drafter after the store named it and before its new asks go:
/// they go to a new drafter, and the stopped one stays stopped.
#[tokio::test(start_paused = true)]
async fn a_drafter_stopped_before_its_new_asks_go_leaves_them_to_a_new_one() {
    let g = Gate::new();
    let x = world(
        MemoryStore::default(),
        vec![hanging(), drafter(&g)],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let first = x.drafters()[0].id.clone();
    let (reached, go) = x.store.hold_drafter_of();
    tokio::time::sleep(Duration::from_secs(60)).await;
    x.add(ask(11, THREAD_A));
    within(PAUSED_BOUND, "the store named it", reached.notified()).await;
    w(x.host.stop(&first)).await.unwrap();
    x.until("stopped", |x| {
        x.store.record(&first).is_some_and(|r| stopped(&r))
    })
    .await;
    go.notify_one();
    x.until("a new drafter", |x| x.drafters().len() == 2).await;
    let second = x.drafters().into_iter().find(|r| r.id != first).unwrap();
    assert_eq!(second.setup.thread, Some(thread(THREAD_A)));
    assert_eq!(second.given_through, Some(2));
    assert!(stopped(&x.store.record(&first).unwrap()));
    assert_eq!(x.launcher.launched().len(), 2);
    g.open();
}

// ---------------------------------------------------------------- run names

/// A run's name is its own for all time: the same session's first run after a restart is
/// named otherwise, so the daemon's tools never take its calls for the earlier run's.
#[tokio::test(start_paused = true)]
async fn a_sessions_run_after_a_restart_has_a_name_no_earlier_run_had() {
    let x = world(MemoryStore::default(), vec![hanging()], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let y = world(x.store.copy(), vec![hanging()], vec![]).await;
    y.until("resumed", |y| y.starts() == [true]).await;
    let (before, after) = (x.run_tools(0).0, y.run_tools(0).0);
    assert_eq!(
        x.launcher.launched()[0].0.session,
        y.launcher.launched()[0].0.session
    );
    assert_ne!(before, after);
    let args = json!({"text": "On it."});
    assert_ne!(
        CallKey::of(&before, McpTool::ProposeAction, &args).unwrap(),
        CallKey::of(&after, McpTool::ProposeAction, &args).unwrap()
    );
}

/// The wait doubles to five minutes, no more: seven refused records, then one that lands.
#[tokio::test(start_paused = true)]
async fn an_intake_whose_records_keep_failing_waits_five_minutes_at_most() {
    let store = MemoryStore::default();
    store.refuse_records_times(7);
    let quiet = json!({"verdicts": []});
    let x = world(store, vec![], vec![quiet; 8]).await;
    x.add(stored(message(10, THREAD_A, "message.channel", "lunch?")));
    // Longer than `until`'s bound: 775 s of the paused clock.
    within(Duration::from_secs(900), "recorded", async {
        while x.store.cursor() != Some(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let at = x.store.record_attempts();
    // Each wait, then the collector's 20 s debounce.
    let gaps: Vec<u64> = at.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
    assert_eq!(gaps, [25, 30, 40, 60, 100, 180, 320]);
}

/// A drafter needing you for its question holds what comes meanwhile, within a bound: new
/// events past it aren't taken (its `given_through` unmoved), and the intake goes on with the
/// other threads rather than failing on them.
#[tokio::test(start_paused = true)]
async fn new_events_a_drafter_waiting_for_you_cant_hold_leave_the_intake_going() {
    use armageddon_agents::host::MAX_QUEUED_TURN_BYTES;
    use armageddon_agents::mcp::Data;
    use armageddon_agents::mcp::catalogue::{AskUser, BridgeRequest};
    let (ga, gb) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&ga), drafter(&gb)],
        vec![asks(1), asks(2)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    let a = x.drafters()[0].id.clone();
    let (run, tools) = x.run_tools(0);
    let q = AskUser {
        question: "Which total?".into(),
        choices: None,
        workstream: None,
    };
    let key = CallKey::of(&run, McpTool::AskUser, &serde_json::to_value(&q).unwrap()).unwrap();
    w(tools.ask_user(&run, key, q)).await.unwrap();
    let mut keys = Vec::new();
    for i in 0..5 {
        let b: BridgeRequest = serde_json::from_value(json!({
            "bridge": "jira", "kind": "search", "params": {"n": i}, "why": "to read it"
        }))
        .unwrap();
        let key = CallKey::of(
            &run,
            McpTool::BridgeRequest,
            &serde_json::to_value(&b).unwrap(),
        )
        .unwrap();
        w(tools.bridge_request(&run, key.clone(), b)).await.unwrap();
        keys.push(key);
    }
    ga.open();
    x.until("needing you, its run ended", |x| {
        let r = x.store.record(&a).unwrap();
        matches!(r.state, SessionState::NeedsYou { .. }) && r.running_since.is_none()
    })
    .await;
    // Four answers held, then a fifth that leaves less room than any new events take.
    let n = 500_000;
    let waiting = |k: &CallKey| {
        x.store
            .record(&a)
            .unwrap()
            .bridge_waits
            .into_iter()
            .find(|w| w.key == k.as_str())
            .unwrap()
    };
    for k in &keys[..4] {
        w(x.host
            .bridge_answered(&a, waiting(k), Data::from(json!("x".repeat(n)))))
        .await
        .unwrap();
    }
    let held = x.store.record(&a).unwrap().queued_turn.unwrap().text.len();
    let overhead = (held - 3 * 2) / 4 - (n + 2);
    let room = MAX_QUEUED_TURN_BYTES - held - 2;
    let fifth = room - overhead - 2 - 40;
    w(x.host
        .bridge_answered(&a, waiting(&keys[4]), Data::from(json!("x".repeat(fifth)))))
    .await
    .unwrap();
    let before = x.store.record(&a).unwrap();
    assert!(MAX_QUEUED_TURN_BYTES - before.queued_turn.as_ref().unwrap().text.len() < 64);
    assert_eq!(before.given_through, Some(1));
    x.add(ask(11, THREAD_A));
    x.add(ask(12, THREAD_B));
    x.until("thread B's drafter working", |x| {
        x.drafters().iter().any(|r| r.id != a && working(r))
    })
    .await;
    let after = x.store.record(&a).unwrap();
    assert_eq!(after.given_through, Some(1));
    assert_eq!(after.queued_turn, before.queued_turn);
    gb.open();
}

#[tokio::test(start_paused = true)]
async fn two_bridges_may_share_an_id_and_replay_keeps_both() {
    let (ga, gb) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&ga), drafter(&gb)],
        vec![asks(2), asks(1)],
    )
    .await;
    let mut b = ask(10, THREAD_A);
    b.bridge = "second".try_into().unwrap();
    b.event.text = Some("Another question?".try_into().unwrap());
    x.add(ask(10, THREAD_A));
    x.add(b);
    x.until("both recorded", |x| x.store.cursor() == Some(2))
        .await;
    assert_eq!(
        x.drafters().len(),
        2,
        "same id on two bridges lost a drafter"
    );
    assert_eq!(x.inference.requests().len(), 1);
    let record: armageddon_agents::triage::TriageRecord =
        serde_json::from_str(&x.store.triages()[0].record).unwrap();
    let refs = &record.calls[0].refs;
    assert_ne!(refs[0].event, refs[1].event);
    assert_eq!(refs[0].event.id(), refs[1].event.id());
    let fake = FakeInference::new([FakeInference::value(asks(1))]);
    let replay =
        armageddon_agents::triage::replay(&record, &fake, &TriageConfig::new("/unused".into()))
            .await;
    assert_eq!(replay.differences.len(), 1);
    assert_eq!(replay.differences[0].event, refs[1].event);
    for d in x.drafters() {
        let second = d.setup.thread.unwrap().bridge.as_str() == "second";
        assert_eq!(d.setup.first.text.contains("Another question?"), second);
        assert_eq!(d.given_through, Some(if second { 2 } else { 1 }));
    }
    ga.open();
    gb.open();
}

#[tokio::test(start_paused = true)]
async fn a_tombstone_replaces_the_question_before_flush() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    x.until("read but not yet triaged", |x| {
        x.store.reads().iter().any(|(_, v)| v.contains(&1))
    })
    .await;
    let mut gone = ask(10, THREAD_A);
    gone.event.deleted = true;
    gone.event.text = None;
    x.add(gone);
    x.until("deletion recorded", |x| x.store.cursor() == Some(2))
        .await;
    assert!(
        x.inference.requests().is_empty(),
        "sent a deleted question to triage"
    );
    assert_eq!(x.drafters().len(), 0);
    g.open();
}

fn mine(n: u32) -> StoredEvent {
    let mut e = ask(n, THREAD_A);
    e.event.actor.as_mut().unwrap().is_me = true;
    e
}

#[tokio::test(start_paused = true)]
async fn an_edit_to_mine_or_an_answer_on_its_bridge_prevents_drafting() {
    for n in [10, 11] {
        let x = world(MemoryStore::default(), vec![], vec![asks(1)]).await;
        x.add(ask(10, THREAD_A));
        x.until("pending", |x| {
            x.store.reads().iter().any(|(_, s)| s.contains(&1))
        })
        .await;
        x.add(mine(n));
        x.until("settled", |x| x.store.cursor() == Some(2)).await;
        assert!(x.inference.requests().is_empty());
        assert!(x.drafters().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn skips_and_edits_bound_the_batch_and_a_reply_on_another_bridge_does_not_settle_it() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    for _ in 0..60 {
        let mut own = mine(11);
        own.bridge = "second".parse().unwrap();
        x.add(own);
    }
    x.until("all marks recorded", |x| x.store.cursor() == Some(61))
        .await;
    let writes = x.store.triages();
    assert_eq!(writes[0].through, 25);
    assert_eq!(writes.len(), 3);
    assert_eq!(x.drafters().len(), 1);
    assert_eq!(x.inference.requests().len(), 1);
    g.open();
}

#[tokio::test(start_paused = true)]
async fn a_superseded_seq_past_the_batch_limit_is_only_triaged_at_its_new_seq() {
    let g = Gate::new();
    let x = world(MemoryStore::default(), vec![drafter(&g)], vec![asks(1)]).await;
    x.add(ask(10, THREAD_A));
    for _ in 0..24 {
        let mut old = ask(11, THREAD_B);
        old.history = true;
        x.add(old);
    }
    let mut edited = ask(10, THREAD_A);
    edited.event.text = Some("Newer words?".try_into().unwrap());
    x.add(edited);
    x.until("all recorded", |x| x.store.cursor() == Some(26))
        .await;
    let calls = x.inference.requests();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.prompt.contains("Newer words?"));
    assert!(!calls[0].0.prompt.contains("question 10?"));
    assert_eq!(x.drafters()[0].given_through, Some(26));
    g.open();
}

#[tokio::test(start_paused = true)]
async fn retry_after_a_refused_record_keeps_the_two_bridges_distinct() {
    let store = MemoryStore::default();
    store.refuse_records_times(1);
    let (a, b) = (Gate::new(), Gate::new());
    let x = world(
        store,
        vec![drafter(&a), drafter(&b)],
        vec![asks(2), asks(2)],
    )
    .await;
    let mut other = ask(10, THREAD_A);
    other.bridge = "second".parse().unwrap();
    x.add(ask(10, THREAD_A));
    x.add(other);
    x.until("one record after retry", |x| x.store.cursor() == Some(2))
        .await;
    assert_eq!(x.store.triages().len(), 1);
    assert_eq!(x.inference.requests().len(), 2);
    assert_eq!(x.drafters().len(), 2);
    assert_eq!(x.sent().len(), 2);
    a.open();
    b.open();
}

#[tokio::test(start_paused = true)]
async fn settings_are_refreshed_for_each_part_of_a_split_burst_and_its_replay_record() {
    use armageddon_agents::host::agent_role;
    use armageddon_proto::local_api::agents::settings::RoleSettings;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = AtomicUsize::new(0);
    let gate = Gate::new();
    let x = configured(
        MemoryStore::default(),
        vec![drafter(&gate)],
        vec![asks(1), asks(1), asks(1)],
        Some(Arc::new(move |role| {
            if role != Role::Triage {
                return None;
            }
            let (model, per_run_micros) = match count.fetch_add(1, Ordering::SeqCst) {
                0 => ("haiku", Some(120_000)),
                1 => ("sonnet", None),
                _ => return None,
            };
            Some(RoleSettings {
                role: agent_role(role),
                model: model.try_into().unwrap(),
                per_run_micros,
                at_once: 1,
                per_day_micros: None,
            })
        })),
        1,
    )
    .await;
    for n in 1..=3 {
        x.add(ask(n, THREAD_A));
    }
    x.until("the burst", |w| w.store.cursor() == Some(3)).await;
    let calls = x.inference.requests();
    let records = x.store.triages();
    assert_eq!(records.len(), 1);
    let record: armageddon_agents::triage::TriageRecord =
        serde_json::from_str(&records[0].record).unwrap();
    assert_eq!(calls.len(), 3);
    for (i, (model, budget)) in [
        (Some("haiku"), Some(0.12)),
        (Some("sonnet"), None),
        (None, None),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(calls[i].0.model.as_deref(), model);
        assert_eq!(calls[i].0.budget.map(|b| b.as_usd()), budget);
        assert_eq!(record.calls[i].model_asked.as_deref(), model);
    }
    gate.open();
}

#[tokio::test(start_paused = true)]
async fn drafter_receives_matching_guidance_and_counts_applied_once_on_launch() {
    use armageddon_proto::ids::BridgeId;
    use armageddon_proto::local_api::RuleId;

    let r_all = RuleId::try_from("rule_01JFQ000000000000000000001").unwrap();
    let r_slack = RuleId::try_from("rule_01JFQ000000000000000000002").unwrap();
    let r_other = RuleId::try_from("rule_01JFQ000000000000000000003").unwrap();
    let store = MemoryStore::default();
    store.add_guide_rule(r_all.clone(), None, "Keep replies concise.");
    store.add_guide_rule(
        r_slack.clone(),
        Some(BridgeId::try_from("slack").unwrap()),
        "No exclamation marks on Slack.",
    );
    store.add_guide_rule(
        r_other.clone(),
        Some(BridgeId::try_from("second").unwrap()),
        "Formal sign-off on second bridge.",
    );
    store.add_memory("I own checkout latency.");

    let (ga, gb) = (Gate::new(), Gate::new());
    // Only one runtime script: thread A launches; thread B fails inside `admitted.start`.
    let x = world(store, vec![drafter(&ga)], vec![asks(1), asks(1), asks(1)]).await;

    // First ask on thread A launches successfully -> matching guide rules counted once.
    x.add(ask(10, THREAD_A));
    x.until("drafter A working", |x| {
        x.drafters().iter().any(working) && !x.sent().is_empty()
    })
    .await;
    assert_eq!(x.store.guide_applied(&r_all), 1);
    assert_eq!(x.store.guide_applied(&r_slack), 1);
    assert_eq!(x.store.guide_applied(&r_other), 0);
    let rec_a = x.drafters().into_iter().next().unwrap();
    assert!(rec_a.pending_guides.is_empty());
    let first_turn = &x.sent()[0];
    let lines: Vec<&str> = first_turn.lines().collect();
    assert_eq!(lines.len(), 7, "{first_turn}");
    assert!(lines[1].starts_with("<<<GUIDANCE "));
    let g_json: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(
        g_json["rules"],
        serde_json::json!(["Keep replies concise.", "No exclamation marks on Slack."])
    );
    assert_eq!(
        g_json["memories"],
        serde_json::json!(["I own checkout latency."])
    );
    assert!(!lines[5].contains("Keep replies concise."));
    assert!(!lines[5].contains("I own checkout latency."));

    // Follow-up ask on the same thread (Host::more) does not re-send guidance or re-count applied.
    x.add(ask(11, THREAD_A));
    x.until("more given", |x| x.drafters()[0].given_through == Some(2))
        .await;
    ga.open();
    x.until("more turn sent", |x| x.sent().len() >= 2).await;
    assert!(!x.sent()[1].contains("<<<GUIDANCE"));
    assert_eq!(x.store.guide_applied(&r_all), 1);
    assert_eq!(x.store.guide_applied(&r_slack), 1);
    assert_eq!(x.store.guide_applied(&r_other), 0);

    // Second thread whose launch fails (`admitted.start` error) leaves `applied` unincremented
    // and preserves `pending_guides` on the failed record.
    x.add(ask(12, THREAD_B));
    x.until("drafter B failed", |x| {
        x.drafters()
            .iter()
            .any(|r| r.id != rec_a.id && matches!(r.state, SessionState::Failed { .. }))
    })
    .await;
    let rec_b = x.drafters().into_iter().find(|r| r.id != rec_a.id).unwrap();
    assert_eq!(x.store.guide_applied(&r_all), 1);
    assert_eq!(x.store.guide_applied(&r_slack), 1);
    assert_eq!(rec_b.pending_guides, vec![r_all.clone(), r_slack.clone()]);

    // After restart, retrying B launches it -> counts once and clears pending_guides.
    // A further retry after a mid-run failure never double-counts.
    let crashed = Script {
        on_start: vec![],
        turns: vec![vec![Step::Exit(1)]],
    };
    let y = world(x.store.copy(), vec![crashed, drafter(&gb)], vec![]).await;
    w(y.host.retry(&rec_b.id)).await.unwrap();
    y.until("drafter B failed after launch", |y| {
        y.store
            .record(&rec_b.id)
            .is_some_and(|r| matches!(r.state, SessionState::Failed { .. }) && r.claude_started)
    })
    .await;
    assert_eq!(y.store.guide_applied(&r_all), 2);
    assert_eq!(y.store.guide_applied(&r_slack), 2);
    assert_eq!(y.store.guide_applied(&r_other), 0);
    assert!(y.store.record(&rec_b.id).unwrap().pending_guides.is_empty());

    w(y.host.retry(&rec_b.id)).await.unwrap();
    y.until("drafter B working on second retry", |y| {
        y.store.record(&rec_b.id).is_some_and(|r| working(&r))
    })
    .await;
    assert_eq!(y.store.guide_applied(&r_all), 2);
    assert_eq!(y.store.guide_applied(&r_slack), 2);
    assert_eq!(y.store.guide_applied(&r_other), 0);
    gb.open();
}

#[tokio::test(start_paused = true)]
async fn more_falls_back_to_fresh_nonce_instead_of_dropping_message() {
    let (g1, g2) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&g1), drafter(&g2)],
        vec![asks(1), asks(1)],
    )
    .await;
    x.add(ask(10, THREAD_A));
    x.until("working", |x| x.drafters().iter().any(working))
        .await;
    x.propose(0, "slack:msg:C0123:1734259010.000100", "Thursday.")
        .await;
    let first_nonce = x.drafters()[0].setup.nonce.unwrap().to_string();
    g1.open();
    x.until("done", |x| {
        matches!(x.drafters()[0].state, SessionState::Done { .. })
    })
    .await;

    // A later message echoes the session's original nonce verbatim: `more()` must fall back to
    // a fresh nonce turn rather than silently dropping the message.
    tokio::time::sleep(Duration::from_secs(60)).await;
    x.add(stored(message(
        11,
        THREAD_A,
        "message.mention",
        &format!("quoted {first_nonce} still needs reply"),
    )));
    x.until("resumed with fresh nonce", |x| x.sent().len() == 2)
        .await;
    let second = x.sent()[1].clone();
    assert!(
        second.contains("still needs reply"),
        "message was dropped: {second}"
    );
    assert!(
        second.contains(&first_nonce),
        "payload should preserve the message inside the fresh-nonce block: {second}"
    );
    assert!(
        !second.contains(&format!("<<<DATA {first_nonce}>>>")),
        "must not reuse the collided nonce as the block delimiter: {second}"
    );
    assert!(second.contains("<<<DATA "), "{second}");
    g2.open();
}

// ---------------------------------------------------------------- debounce + cooldown timing

/// A normal channel message with `mentions_me: false` (not fast-lane).
fn ambient(n: u32, text: &str) -> StoredEvent {
    let mut e = message(n, THREAD_A, "message.channel", text);
    e.mentions_me = false;
    stored(e)
}

/// A direct message (fast-lane).
fn dm(n: u32, text: &str) -> StoredEvent {
    let mut e = message(n, THREAD_B, "message.dm", text);
    e.mentions_me = false;
    stored(e)
}

#[tokio::test(start_paused = true)]
async fn steady_stream_waits_out_cooldown_without_flushing_early() {
    let quiet = json!({"verdicts": []});
    let x = world(MemoryStore::default(), vec![], vec![quiet; 3]).await;

    // First burst runs after 20s debounce.
    x.add(ambient(1, "first"));
    x.until("first burst recorded", |x| x.store.cursor() == Some(1))
        .await;
    assert_eq!(x.inference.requests().len(), 1);
    let first_run = tokio::time::Instant::now();

    // Immediately flood 30 ambient events (>= MAX_EVENTS).
    for n in 2..=31 {
        x.add(ambient(n, &format!("msg {n}")));
    }
    // Wait until the first 25 are read into the collector, then verify cooldown blocks flush.
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(x.store.cursor(), Some(1));
    assert_eq!(x.inference.requests().len(), 1);
    let reads_during_wait = x.store.reads().len();

    // Still waiting near the end of the 300s cooldown, with no extra store polls.
    tokio::time::sleep(Duration::from_secs(285)).await;
    assert_eq!(x.store.cursor(), Some(1));
    assert_eq!(x.inference.requests().len(), 1);
    assert_eq!(
        x.store.reads().len(),
        reads_during_wait,
        "must not busy-poll store while collector is full during cooldown"
    );

    // At 300s after first_run, the 25-event batch flushes.
    x.until("second burst recorded", |x| x.store.cursor() == Some(26))
        .await;
    let second_run = tokio::time::Instant::now();
    assert!(
        second_run.duration_since(first_run) >= Duration::from_secs(300),
        "flushed before cooldown elapsed: {:?}",
        second_run.duration_since(first_run)
    );
    assert_eq!(x.inference.requests().len(), 2);

    // The remaining 5 events wait out the next 300s cooldown too.
    tokio::time::sleep(Duration::from_secs(290)).await;
    assert_eq!(x.store.cursor(), Some(26));
    assert_eq!(x.inference.requests().len(), 2);
    x.until("third burst recorded", |x| x.store.cursor() == Some(31))
        .await;
    assert_eq!(x.inference.requests().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn fast_lane_event_arriving_during_cooldown_shortens_deadline() {
    let quiet = json!({"verdicts": []});
    let x = world(MemoryStore::default(), vec![], vec![quiet; 2]).await;

    x.add(ambient(1, "first"));
    x.until("first burst", |x| x.store.cursor() == Some(1))
        .await;
    let first_run = tokio::time::Instant::now();

    // Normal event arrives at +10s: would wait until +300s.
    tokio::time::sleep(Duration::from_secs(10)).await;
    x.add(ambient(2, "ambient"));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(x.store.cursor(), Some(1));

    // DM arrives at +15s: pulls into the same batch and shortens deadline to max(+30s, +30s).
    x.add(dm(3, "ping"));
    tokio::time::sleep(Duration::from_secs(14)).await;
    assert_eq!(x.store.cursor(), Some(1));

    x.until("fast-lane burst", |x| x.store.cursor() == Some(3))
        .await;
    let elapsed = tokio::time::Instant::now().duration_since(first_run);
    assert!(
        elapsed >= Duration::from_secs(30) && elapsed < Duration::from_secs(35),
        "expected fast-lane flush around 30s, got {elapsed:?}"
    );
    assert_eq!(x.inference.requests().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn fast_lane_disabled_makes_dm_wait_full_cooldown() {
    let quiet = json!({"verdicts": []});
    let (_tx, rx) = tokio::sync::watch::channel(CollectorTiming {
        debounce: Duration::from_secs(20),
        cooldown: Duration::from_secs(300),
        fast_lane_cooldown: None,
    });
    let x = world_with_timing(MemoryStore::default(), vec![], vec![quiet; 2], rx).await;

    x.add(ambient(1, "first"));
    x.until("first burst", |x| x.store.cursor() == Some(1))
        .await;
    let first_run = tokio::time::Instant::now();

    tokio::time::sleep(Duration::from_secs(5)).await;
    x.add(dm(2, "urgent dm"));
    tokio::time::sleep(Duration::from_secs(290)).await;
    assert_eq!(
        x.store.cursor(),
        Some(1),
        "DM must wait full cooldown when fast_lane_cooldown is None"
    );

    x.until("full cooldown burst", |x| x.store.cursor() == Some(2))
        .await;
    let elapsed = tokio::time::Instant::now().duration_since(first_run);
    assert!(
        elapsed >= Duration::from_secs(300),
        "flushed before full cooldown: {elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn live_timing_update_shortening_cooldown_wakes_and_flushes() {
    let quiet = json!({"verdicts": []});
    let (tx, rx) = tokio::sync::watch::channel(CollectorTiming::default());
    let x = world_with_timing(MemoryStore::default(), vec![], vec![quiet; 2], rx).await;

    x.add(ambient(1, "first"));
    x.until("first burst", |x| x.store.cursor() == Some(1))
        .await;
    let first_run = tokio::time::Instant::now();

    tokio::time::sleep(Duration::from_secs(10)).await;
    x.add(ambient(2, "waiting"));
    tokio::time::sleep(Duration::from_secs(30)).await;
    // At +40s: still waiting on the 300s cooldown.
    assert_eq!(x.store.cursor(), Some(1));

    // Shorten cooldown to 30s live: both debounce (+30s) and cooldown (+30s) are now elapsed.
    tx.send(CollectorTiming {
        debounce: Duration::from_secs(20),
        cooldown: Duration::from_secs(30),
        fast_lane_cooldown: Some(Duration::from_secs(30)),
    })
    .unwrap();

    x.until("woken and flushed", |x| x.store.cursor() == Some(2))
        .await;
    let elapsed = tokio::time::Instant::now().duration_since(first_run);
    assert!(
        elapsed < Duration::from_secs(45),
        "expected immediate flush after timing update at +40s, got {elapsed:?}"
    );
    assert_eq!(x.inference.requests().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn skipped_only_and_rule_only_drains_do_not_set_cooldown() {
    let quiet = json!({"verdicts": []});
    let x = world(MemoryStore::default(), vec![], vec![quiet]).await;

    // 1) Skipped-only events (history) drain immediately with 0 model calls.
    for n in 1..=3 {
        let mut h = ambient(n, "backfill");
        h.history = true;
        x.add(h);
    }
    x.until("history recorded", |x| x.store.cursor() == Some(3))
        .await;
    assert!(x.inference.requests().is_empty());

    // 2) Rule-only event (alert.resolved) settles with 0 model calls after debounce.
    let mut resolved = message(4, THREAD_A, "alert.resolved", "ok");
    resolved.mentions_me = false;
    x.add(stored(resolved));
    x.until("rule-only recorded", |x| x.store.cursor() == Some(4))
        .await;
    assert!(x.inference.requests().is_empty());

    // 3) Next ambient event should only wait the 20s debounce, NOT the 300s cooldown.
    let t0 = tokio::time::Instant::now();
    x.add(ambient(5, "real event"));
    x.until("real event triaged", |x| x.store.cursor() == Some(5))
        .await;
    let elapsed = tokio::time::Instant::now().duration_since(t0);
    assert!(
        elapsed >= Duration::from_secs(20) && elapsed < Duration::from_secs(25),
        "expected 20s debounce (no cooldown), got {elapsed:?}"
    );
    assert_eq!(x.inference.requests().len(), 1);
}

// ---------------------------------------------------------------- structured audit decisions

#[tokio::test(start_paused = true)]
async fn audit_decisions_record_skipped_events_with_revisions() {
    let x = world(MemoryStore::default(), vec![], vec![]).await;

    let mut hist = ambient(1, "old message");
    hist.history = true;
    hist.revision = 1;
    let hist_id = hist.event.id.clone();

    let mut own = mine(2);
    own.revision = 1;
    let own_id = own.event.id.clone();

    let mut gone = ambient(3, "deleted");
    gone.event.deleted = true;
    gone.event.text = None;
    gone.revision = 2;
    gone.workstream = None;
    let gone_id = gone.event.id.clone();

    x.add(hist);
    x.add(own);
    x.add(gone);
    x.until("skipped batch recorded", |x| x.store.cursor() == Some(3))
        .await;

    let writes = x.store.triages();
    assert_eq!(writes.len(), 1);
    let decisions = &writes[0].decisions;
    assert_eq!(decisions.len(), 3);

    for d in decisions {
        assert!(
            matches!(d.outcome, TriageOutcome::Skipped { ref reason } if !reason.is_empty()),
            "expected Skipped outcome, got {d:?}"
        );
        assert!(!d.needs_you);
        assert_eq!(d.playbook, None);
        assert!(d.runs.is_empty());
        assert!(!d.reason.is_empty());
        assert_eq!(d.bridge, slack());
    }

    assert_eq!(decisions[0].event_id, hist_id);
    assert_eq!(decisions[0].event_revision, 1);
    assert_eq!(
        decisions[0].workstream,
        WorkstreamDecision::Linked { workstream: ws() }
    );

    assert_eq!(decisions[1].event_id, own_id);
    assert_eq!(decisions[1].event_revision, 1);

    assert_eq!(decisions[2].event_id, gone_id);
    assert_eq!(decisions[2].event_revision, 2);
    assert_eq!(decisions[2].workstream, WorkstreamDecision::None);
}

#[tokio::test(start_paused = true)]
async fn audit_decisions_record_needs_you_without_playbook_and_fallbacks() {
    // Only returns a verdict for e1; e2 is omitted by the model so it hits Fallback::Missing.
    let answer = json!({
        "verdicts": [{
            "event": "e1",
            "kind": "update",
            "needs_you": true,
            "playbook": "none",
            "why_now": "Needs your sign-off before freeze"
        }]
    });
    let x = world(MemoryStore::default(), vec![], vec![answer]).await;

    let mut first = ambient(10, "can you sign off before freeze?");
    first.revision = 3;
    let first_id = first.event.id.clone();

    let mut second = ambient(11, "unclassified fallback event");
    second.workstream = None;
    second.revision = 1;
    let second_id = second.event.id.clone();

    let mut resolved = message(12, THREAD_A, "alert.resolved", "all clear");
    resolved.mentions_me = false;
    let resolved_id = resolved.id.clone();

    x.add(first);
    x.add(second);
    x.add(stored(resolved));
    x.until("burst recorded", |x| x.store.cursor() == Some(3))
        .await;

    let writes = x.store.triages();
    assert_eq!(writes.len(), 1);
    let decisions = &writes[0].decisions;
    assert_eq!(decisions.len(), 3);

    // e1: model verdict with needs_you=true, playbook=None.
    let d1 = &decisions[0];
    assert_eq!(d1.event_id, first_id);
    assert_eq!(d1.event_revision, 3);
    assert_eq!(d1.outcome, TriageOutcome::Decided);
    assert!(d1.needs_you);
    assert_eq!(d1.playbook, None);
    assert_eq!(d1.reason, "Needs your sign-off before freeze");
    assert_eq!(
        d1.workstream,
        WorkstreamDecision::Linked { workstream: ws() }
    );
    assert!(d1.runs.is_empty());

    // e2: missing verdict -> Fallback with needs_you=true, playbook=None, non-empty reason.
    let d2 = &decisions[1];
    assert_eq!(d2.event_id, second_id);
    assert_eq!(d2.event_revision, 1);
    assert!(
        matches!(d2.outcome, TriageOutcome::Fallback { ref reason } if !reason.is_empty()),
        "expected Fallback outcome, got {d2:?}"
    );
    assert!(d2.needs_you);
    assert_eq!(d2.playbook, None);
    assert!(!d2.reason.is_empty());
    assert_eq!(d2.workstream, WorkstreamDecision::None);
    assert!(d2.runs.is_empty());

    // alert.resolved: rule-decided with needs_you=false.
    let d3 = &decisions[2];
    assert_eq!(d3.event_id, resolved_id);
    assert_eq!(d3.outcome, TriageOutcome::Decided);
    assert!(!d3.needs_you);
    assert_eq!(d3.playbook, None);
    assert!(!d3.reason.is_empty());
    assert!(d3.runs.is_empty());
}

#[tokio::test(start_paused = true)]
async fn audit_decisions_record_started_and_updated_drafter_session_ids() {
    let (ga, gb) = (Gate::new(), Gate::new());
    let x = world(
        MemoryStore::default(),
        vec![drafter(&ga), drafter(&gb)],
        vec![asks(3), asks(1)],
    )
    .await;

    let a1 = ask(10, THREAD_A);
    let a2 = ask(12, THREAD_A);
    let b1 = ask(14, THREAD_B);
    let (a1_id, a2_id, b1_id) = (
        a1.event.id.clone(),
        a2.event.id.clone(),
        b1.event.id.clone(),
    );

    x.add(a1);
    x.add(a2);
    x.add(b1);
    x.until("first burst recorded", |x| x.store.cursor() == Some(3))
        .await;

    let mut drafters = x.drafters();
    drafters.sort_by_key(|r| r.given_through);
    assert_eq!(drafters.len(), 2);
    let drafter_a = drafters[0].id.clone();
    let drafter_b = drafters[1].id.clone();

    let first_write = &x.store.triages()[0];
    assert_eq!(first_write.decisions.len(), 3);
    for (d, expected_id, expected_run) in [
        (&first_write.decisions[0], &a1_id, &drafter_a),
        (&first_write.decisions[1], &a2_id, &drafter_a),
        (&first_write.decisions[2], &b1_id, &drafter_b),
    ] {
        assert_eq!(&d.event_id, expected_id);
        assert_eq!(d.outcome, TriageOutcome::Decided);
        assert!(d.needs_you);
        assert_eq!(d.playbook.as_deref(), Some("reply"));
        assert_eq!(
            d.workstream,
            WorkstreamDecision::Linked { workstream: ws() }
        );
        assert_eq!(d.runs, vec![expected_run.clone()]);
    }

    // Follow-up ask on THREAD_A routes through `more()` to drafter_a and records its SessionId.
    let a3 = ask(16, THREAD_A);
    let a3_id = a3.event.id.clone();
    x.add(a3);
    x.until("follow-up given to drafter_a", |x| {
        x.store
            .record(&drafter_a)
            .is_some_and(|r| r.given_through == Some(4))
    })
    .await;
    ga.open();
    gb.open();
    x.until("follow-up burst recorded", |x| x.store.cursor() == Some(4))
        .await;

    let second_write = &x.store.triages()[1];
    assert_eq!(second_write.decisions.len(), 1);
    let d4 = &second_write.decisions[0];
    assert_eq!(d4.event_id, a3_id);
    assert_eq!(d4.outcome, TriageOutcome::Decided);
    assert!(d4.needs_you);
    assert_eq!(d4.playbook.as_deref(), Some("reply"));
    assert_eq!(d4.runs, vec![drafter_a]);
}
