use armageddon_proto::EventId;
use armageddon_proto::local_api::agents::{ListAgents, MAX_CURRENT, SessionState};
use armageddon_proto::local_api::ids::{Cursor, LiveId};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::WorkstreamTitle;

use super::super::sessions::{Name, allowed};
use super::*;
use crate::store::MAX_HOST_BYTES;

/// The `n` of each session made by [`sid`].
fn n_of(id: &armageddon_proto::local_api::ids::SessionId) -> u32 {
    id.as_str()
        .strip_prefix("ses_01JFQ")
        .unwrap()
        .parse()
        .unwrap()
}

fn names(list: &[SessionBrief]) -> Vec<u32> {
    list.iter().map(|b| n_of(&b.id)).collect()
}

fn refused<T: std::fmt::Debug>(r: Result<T, AgentsError>) -> String {
    match r {
        Err(AgentsError::Conflict(words)) => words,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

fn invalid_at<T: std::fmt::Debug>(r: Result<T, AgentsError>) -> &'static str {
    match r {
        Err(AgentsError::Invalid { path, .. }) => path,
        other => panic!("expected invalid_params, got {other:?}"),
    }
}

/// An assistant's life: made, working, needing you, working again, idle, resumed by your
/// message (queued, then working), done. Each write reads back as written, and its brief is
/// the session's.
#[test]
fn a_session_lives_from_queued_to_done() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = record(1, AgentRole::Assistant, "09:00");
    let brief = store.save_session(&r, t("12:00")).unwrap().brief;
    assert_eq!(brief.state, state(Name::Queued, "09:00"));
    assert_eq!(brief.ended_at, None);
    for (name, at) in [
        (Name::Working, "09:01"),
        (Name::NeedsYou, "09:02"),
        (Name::Working, "09:03"),
        (Name::Idle, "09:04"),
        (Name::Queued, "09:10"),
        (Name::Working, "09:11"),
        (Name::Done, "09:12"),
    ] {
        r.ran_ms += 1_000;
        r.cost_micros = Some(r.ran_ms * 10);
        let brief = go(&mut store, &mut r, name, at).unwrap();
        let stored = store.agent_session_record(&r.id).unwrap().unwrap();
        assert_eq!(stored.record, r, "{at}");
        assert_eq!(Some(brief.clone()), store.session_brief(&r.id).unwrap());
        assert_eq!(brief.state, r.state);
        assert_eq!(brief.ran_ms, r.ran_ms);
        assert_eq!(brief.cost_micros, r.cost_micros);
        assert_eq!(brief.running_since, r.running_since);
    }
    assert_eq!(
        store.session_brief(&r.id).unwrap().unwrap().ended_at,
        Some(t("09:12"))
    );
    assert!(store.open_agent_sessions().unwrap().is_empty());
}

/// Failed with Retry, then retried: queued again, its end cleared, and done.
#[test]
fn a_failed_session_retries() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = record(1, AgentRole::Investigator, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    go(&mut store, &mut r, Name::Working, "09:01").unwrap();
    go(&mut store, &mut r, Name::Failed, "09:02").unwrap();
    assert_eq!(
        store.session_brief(&r.id).unwrap().unwrap().state,
        SessionState::Failed {
            why: armageddon_proto::local_api::agents::Failure::Interrupted,
            retry: true
        }
    );
    go(&mut store, &mut r, Name::Queued, "09:03").unwrap();
    assert_eq!(store.session_brief(&r.id).unwrap().unwrap().ended_at, None);
    go(&mut store, &mut r, Name::Working, "09:04").unwrap();
    go(&mut store, &mut r, Name::Done, "09:05").unwrap();
}

/// Stopped while queued, or while working; a message resumes a stopped session.
#[test]
fn a_session_is_stopped() {
    let mut store = Store::open_in_memory().unwrap();
    let mut a = record(1, AgentRole::Assistant, "09:00");
    store.save_session(&a, t("12:00")).unwrap();
    go(&mut store, &mut a, Name::Stopped, "09:01").unwrap();
    let mut b = record(2, AgentRole::Assistant, "09:00");
    store.save_session(&b, t("12:00")).unwrap();
    go(&mut store, &mut b, Name::Working, "09:01").unwrap();
    go(&mut store, &mut b, Name::Stopped, "09:02").unwrap();
    assert_eq!(
        store.session_brief(&b.id).unwrap().unwrap().ended_at,
        Some(t("09:02"))
    );
    go(&mut store, &mut b, Name::Queued, "09:03").unwrap();
}

/// Where each state may go, written out: everything else is refused, through the store as
/// through the rule.
#[test]
fn each_transition_proto_refuses_is_refused() {
    let table = [
        "new>queued",
        "queued>queued",
        "queued>working",
        "queued>failed",
        "queued>stopped",
        "working>queued",
        "working>working",
        "working>needs_you",
        "working>idle",
        "working>live",
        "working>done",
        "working>failed",
        "working>stopped",
        "needs_you>queued",
        "needs_you>working",
        "needs_you>needs_you",
        "needs_you>live",
        "needs_you>failed",
        "needs_you>stopped",
        "idle>queued",
        "idle>idle",
        "idle>live",
        "idle>stopped",
        "live>queued",
        "live>working",
        "live>live",
        "done>queued",
        "done>live",
        "failed>queued",
        "failed>live",
        "stopped>queued",
        "stopped>live",
    ];
    // How to bring a session to each state.
    let path = |name: Name| -> Vec<Name> {
        match name {
            Name::Queued => vec![],
            Name::Working => vec![Name::Working],
            Name::NeedsYou => vec![Name::Working, Name::NeedsYou],
            Name::Idle => vec![Name::Working, Name::Idle],
            Name::Live => vec![Name::Working, Name::Live],
            Name::Done => vec![Name::Working, Name::Done],
            Name::Failed => vec![Name::Failed],
            Name::Stopped => vec![Name::Stopped],
        }
    };
    let mut n = 0;
    for to in Name::ALL {
        let key = format!("new>{}", to.as_str());
        assert_eq!(allowed(None, to), table.contains(&key.as_str()), "{key}");
        let mut store = Store::open_in_memory().unwrap();
        let r = moved(&record(1, AgentRole::Assistant, "09:00"), to, "09:00");
        assert_eq!(
            store.save_session(&r, t("12:00")).is_ok(),
            table.contains(&key.as_str()),
            "{key}"
        );
    }
    for from in Name::ALL {
        for to in Name::ALL {
            n += 1;
            let key = format!("{}>{}", from.as_str(), to.as_str());
            let yes = table.contains(&key.as_str());
            assert_eq!(allowed(Some(from), to), yes, "{key}");
            let mut store = Store::open_in_memory().unwrap();
            let mut r = record(n, AgentRole::Assistant, "09:00");
            store.save_session(&r, t("12:00")).unwrap();
            for step in path(from) {
                go(&mut store, &mut r, step, "09:01").unwrap();
            }
            let before = store.agent_session_record(&r.id).unwrap();
            let out = go(&mut store, &mut r.clone(), to, "09:02");
            assert_eq!(out.is_ok(), yes, "{key}: {out:?}");
            if !yes {
                assert!(refused(out).contains("can't become"), "{key}");
                assert_eq!(store.agent_session_record(&r.id).unwrap(), before, "{key}");
            }
        }
    }
}

/// A live session stays live as one `live` until handed back, keeping the pid the app gave.
#[test]
fn a_live_session_is_one_live_until_handed_back() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = record(1, AgentRole::Coder, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    go(&mut store, &mut r, Name::Working, "09:01").unwrap();
    go(&mut store, &mut r, Name::Live, "09:02").unwrap();
    let live = LiveId::try_from("live_01JFQ0000000000000000LIVE1").unwrap();
    store.live_started(&r.id, &live, 4242).unwrap();
    // Written again as the same live: the pid stays.
    r.cost_micros = Some(10);
    store.save_session(&r, t("12:00")).unwrap();
    assert_eq!(
        store.agent_session_record(&r.id).unwrap().unwrap().live_pid,
        Some(4242)
    );
    // Another live is refused.
    let mut other = r.clone();
    other.state = SessionState::Live {
        since: t("09:03"),
        live: LiveId::try_from("live_01JFQ0000000000000000LIVE2").unwrap(),
    };
    assert!(refused(store.save_session(&other, t("12:00"))).contains("one `live`"));
    // Handed back: no driver of the app's.
    go(&mut store, &mut r, Name::Working, "09:04").unwrap();
    assert_eq!(
        store.agent_session_record(&r.id).unwrap().unwrap().live_pid,
        None
    );
    // Live again: a new driver, no pid yet.
    go(&mut store, &mut r, Name::Live, "09:05").unwrap();
    assert_eq!(
        store.agent_session_record(&r.id).unwrap().unwrap().live_pid,
        None
    );
}

/// `agents.live_started`: only the session's current live, once, with a real pid.
#[test]
fn live_started_takes_one_pid_for_the_current_live() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = record(1, AgentRole::Coder, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    let live = LiveId::try_from("live_01JFQ0000000000000000LIVE1").unwrap();
    let other = LiveId::try_from("live_01JFQ0000000000000000LIVE2").unwrap();
    // Not live yet.
    refused(store.live_started(&r.id, &live, 4242));
    go(&mut store, &mut r, Name::Working, "09:01").unwrap();
    go(&mut store, &mut r, Name::Live, "09:02").unwrap();
    assert_eq!(invalid_at(store.live_started(&r.id, &live, 1)), "pid");
    refused(store.live_started(&r.id, &other, 4242));
    store.live_started(&r.id, &live, 4242).unwrap();
    refused(store.live_started(&r.id, &live, 4243));
    assert!(matches!(
        store.live_started(&sid(9), &live, 4242),
        Err(AgentsError::NotFound("session"))
    ));
    assert_eq!(
        store.agent_session_record(&r.id).unwrap().unwrap().live_pid,
        Some(4242)
    );
}

/// A live session's state and driver read back unchanged after the store is closed and opened
/// again: nothing at start changes it.
#[test]
fn a_live_session_stays_live_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let mut r = record(1, AgentRole::Coder, "09:00");
    let live = LiveId::try_from("live_01JFQ0000000000000000LIVE1").unwrap();
    let before = {
        let mut store = Store::open(&path).unwrap();
        store.save_session(&r, t("12:00")).unwrap();
        go(&mut store, &mut r, Name::Working, "09:01").unwrap();
        go(&mut store, &mut r, Name::Live, "09:02").unwrap();
        store.live_started(&r.id, &live, 4242).unwrap();
        store.agent_session_record(&r.id).unwrap().unwrap()
    };
    let mut store = Store::open(&path).unwrap();
    store.interrupt_runs().unwrap();
    let after = store.agent_session_record(&r.id).unwrap().unwrap();
    assert_eq!(after, before);
    assert_eq!(after.live_pid, Some(4242));
    assert_eq!(
        after.record.state,
        SessionState::Live {
            since: t("09:02"),
            live
        }
    );
    assert_eq!(store.open_agent_sessions().unwrap(), vec![after]);
}

/// What a session is never changes once made: each such field is refused, by the store and by
/// the database.
#[test]
fn what_a_session_is_never_changes() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Checkout latency", "doing");
    let r = record(1, AgentRole::Drafter, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    type Change = fn(&mut SessionRecord, &WorkstreamId);
    let changes: [(&str, Change); 7] = [
        ("role", |r, _| r.role = AgentRole::Coder),
        ("workstream", |r, ws| r.workstream = Some(ws.clone())),
        ("thread", |r, _| r.thread = Some("slack:c:2".into())),
        ("proposes", |r, _| {
            r.proposes = MayPropose::Reply {
                bridge: BridgeId::try_from("slack").unwrap(),
                r#in: EventId::try_from("slack:msg:c:1").unwrap(),
            }
        }),
        ("cwd", |r, _| r.cwd = "/elsewhere".into()),
        ("claude", |r, _| r.claude = "another".into()),
        ("started_at", |r, _| r.started_at = t("08:00")),
    ];
    for (field, change) in changes {
        let mut changed = r.clone();
        change(&mut changed, &ws);
        let words = refused(store.save_session(&changed, t("12:00")));
        assert_eq!(words, format!("a session's {field} never changes"));
    }
    for column in [
        "role = 'assistant'",
        "workstream_id = 'ws_01JFQ000000000000000000001'",
        "thread = 'x'",
        "proposes_bridge = 'slack', proposes_in = 'm'",
        "cwd = '/x'",
        "claude = 'x'",
        "started_at = 1",
        "id = 'ses_01JFQ000000000000000000009'",
    ] {
        let err = store
            .connection()
            .execute(&format!("UPDATE agent_sessions SET {column}"), [])
            .unwrap_err();
        assert!(
            err.to_string().contains("what it was made as"),
            "{column}: {err}"
        );
    }
    let err = store
        .connection()
        .execute("DELETE FROM agent_sessions", [])
        .unwrap_err();
    assert!(err.to_string().contains("kept"), "{err}");
}

/// A session's fields agree with its state, and what it holds is within bounds.
#[test]
fn a_session_agrees_with_itself() {
    let mut store = Store::open_in_memory().unwrap();
    let r = record(1, AgentRole::Assistant, "09:00");

    let mut ended = r.clone();
    ended.ended_at = Some(t("09:00"));
    assert_eq!(
        invalid_at(store.save_session(&ended, t("12:00"))),
        "ended_at"
    );
    let mut running = r.clone();
    running.running_since = Some(t("09:00"));
    assert_eq!(
        invalid_at(store.save_session(&running, t("12:00"))),
        "running_since"
    );
    let mut big = r.clone();
    big.host = "x".repeat(MAX_HOST_BYTES + 1);
    match store.save_session(&big, t("12:00")) {
        Err(AgentsError::Invalid { path, message }) => {
            assert_eq!(path, "host");
            assert!(message.contains("at most 8388608"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    let mut fits = r.clone();
    fits.host = "x".repeat(MAX_HOST_BYTES);
    store.save_session(&fits, t("12:00")).unwrap();
    assert_eq!(
        store
            .agent_session_record(&r.id)
            .unwrap()
            .unwrap()
            .record
            .host
            .len(),
        MAX_HOST_BYTES
    );

    for role in [AgentRole::Triage, AgentRole::Summarize] {
        let mut no = record(2, role, "09:00");
        no.id = sid(2);
        assert_eq!(invalid_at(store.save_session(&no, t("12:00"))), "role");
    }
    let mut thread = record(3, AgentRole::Assistant, "09:00");
    thread.thread = Some("slack:c:1".into());
    assert_eq!(
        invalid_at(store.save_session(&thread, t("12:00"))),
        "thread"
    );
    let mut empty = record(4, AgentRole::Drafter, "09:00");
    empty.thread = Some(String::new());
    assert_eq!(invalid_at(store.save_session(&empty, t("12:00"))), "thread");

    // The database holds the same agreements.
    let conn = store.connection();
    for set in [
        "state_name = 'idle'",
        "ended_at = 1",
        "running_since = 1",
        "live_id = 'live_x'",
        "live_pid = 7",
        "entries_dropped = 1",
    ] {
        let err = conn
            .execute(&format!("UPDATE agent_sessions SET {set}"), [])
            .unwrap_err();
        assert!(err.to_string().contains("CHECK"), "{set}: {err}");
    }
    // What it may propose is a bridge and a message, or neither.
    let insert = |bridge: Option<&str>| {
        conn.execute(
            "INSERT INTO agent_sessions (id, role, proposes_bridge, cwd, claude, model, state,
               state_name, started_at, ran_ms, host)
             VALUES ('ses_01JFQ000000000000000000077', 'drafter', ?1, '/r', 'c', 'm',
               '{\"state\":\"idle\"}', 'idle', 0, 0, '')",
            [bridge],
        )
    };
    let err = insert(Some("slack")).unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
    insert(None).unwrap();
}

/// A session's state is kept as its brief fits it: a summary past its bound is cut.
#[test]
fn a_state_is_kept_fit() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = record(1, AgentRole::Drafter, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    go(&mut store, &mut r, Name::Working, "09:01").unwrap();
    r.state = SessionState::Done {
        summary: Some("x".repeat(300)),
    };
    r.ended_at = Some(t("09:02"));
    r.running_since = None;
    store.save_session(&r, t("12:00")).unwrap();
    let SessionState::Done { summary: Some(s) } = store
        .agent_session_record(&r.id)
        .unwrap()
        .unwrap()
        .record
        .state
    else {
        panic!()
    };
    assert_eq!(s.chars().count(), 200);
}

/// One drafter per thread: a second, not ended, is refused naming the first; once it has
/// ended, a new one may start; a resume of the first is then refused, naming the new one. The
/// database holds it too.
#[test]
fn one_drafter_works_a_thread() {
    let mut store = Store::open_in_memory().unwrap();
    let drafter = |n| {
        let mut r = record(n, AgentRole::Drafter, "09:00");
        r.thread = Some("slack:c:1".into());
        r.proposes = MayPropose::Reply {
            bridge: BridgeId::try_from("slack").unwrap(),
            r#in: EventId::try_from("slack:msg:c:1").unwrap(),
        };
        r
    };
    let mut a = drafter(1);
    let mut b = drafter(2);
    store.save_session(&a, t("12:00")).unwrap();
    assert_eq!(store.drafter_of("slack:c:1").unwrap(), Some(a.id.clone()));
    assert_eq!(store.drafter_of("slack:c:2").unwrap(), None);
    match store.save_session(&b, t("12:00")) {
        Err(AgentsError::DrafterBusy { current }) => assert_eq!(current, a.id),
        other => panic!("{other:?}"),
    }
    go(&mut store, &mut a, Name::Working, "09:01").unwrap();
    go(&mut store, &mut a, Name::Done, "09:02").unwrap();
    assert_eq!(store.drafter_of("slack:c:1").unwrap(), None);
    store.save_session(&b, t("12:00")).unwrap();
    assert_eq!(store.drafter_of("slack:c:1").unwrap(), Some(b.id.clone()));
    match go(&mut store, &mut a, Name::Queued, "09:03") {
        Err(AgentsError::DrafterBusy { current }) => assert_eq!(current, b.id),
        other => panic!("{other:?}"),
    }
    // A drafter's own writes go on while it works the thread.
    go(&mut store, &mut b, Name::Working, "09:04").unwrap();
    // The database refuses a second current drafter on its own.
    let err = store
        .connection()
        .execute(
            "UPDATE agent_sessions SET state = '{\"state\":\"idle\"}', state_name = 'idle',
               ended_at = NULL WHERE id = ?1",
            [a.id.as_str()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("UNIQUE"), "{err}");
    // A drafter run loose, in no workstream, is a drafter like any other.
    let mut loose = drafter(3);
    loose.thread = Some("slack:c:9".into());
    store.save_session(&loose, t("12:00")).unwrap();
    assert_eq!(
        store.session_brief(&loose.id).unwrap().unwrap().workstream,
        None
    );
}

/// A session's workstream is named by its title, archived or not; an unknown one is refused.
#[test]
fn a_session_names_its_workstream() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = workstream(&store, 1, "Checkout latency after v2.31.0", "archived");
    let mut r = record(1, AgentRole::Investigator, "09:00");
    r.workstream = Some(ws.clone());
    assert_eq!(
        store.save_session(&r, t("12:00")).unwrap().brief.workstream,
        Some(WorkstreamTitle {
            id: ws,
            title: "Checkout latency after v2.31.0".into()
        })
    );
    let mut lost = record(2, AgentRole::Investigator, "09:00");
    lost.workstream = Some(WorkstreamId::try_from("ws_01JFQ000000000000000000099").unwrap());
    assert!(matches!(
        store.save_session(&lost, t("12:00")),
        Err(AgentsError::NotFound("workstream"))
    ));
}

/// The `agents` snapshot: needing you, then working, then the rest, each newest first; then
/// the ended ones, the newest ended first.
#[test]
fn the_agents_snapshot_puts_you_first() {
    let mut store = Store::open_in_memory().unwrap();
    let plan = [
        (1, "09:01", vec![Name::Working, Name::Idle]),
        (2, "09:02", vec![Name::Working]),
        (3, "09:03", vec![Name::Working, Name::NeedsYou]),
        (4, "09:04", vec![]),
        (5, "09:05", vec![Name::Working, Name::NeedsYou]),
        (6, "09:06", vec![Name::Working]),
        (7, "09:07", vec![Name::Working, Name::Live]),
        (8, "09:08", vec![Name::Working, Name::Done]),
        (9, "09:09", vec![Name::Stopped]),
        (10, "09:10", vec![Name::Failed]),
    ];
    for (n, at, steps) in plan {
        let mut r = record(n, AgentRole::Assistant, at);
        store.save_session(&r, t("12:00")).unwrap();
        // Each ends in the reverse order it started: 10 first.
        let end = format!("10:{:02}", 20 - n);
        for step in steps {
            go(&mut store, &mut r, step, &end).unwrap();
        }
    }
    let list = store.agents_snapshot().unwrap();
    let current = names(&list.current);
    assert_eq!(current, [5, 3, 6, 2, 7, 4, 1]);
    assert_eq!(names(&list.earlier), [8, 9, 10]);
    assert_eq!(list.current_more, 0);
    assert_eq!(list.next, None);
    let open: Vec<_> = store
        .open_agent_sessions()
        .unwrap()
        .into_iter()
        .map(|s| n_of(&s.record.id))
        .collect();
    assert_eq!(open, current);
}

/// At most [`MAX_CURRENT`] current sessions; the oldest past it are counted.
#[test]
fn the_snapshot_counts_the_current_past_its_bound() {
    let mut store = Store::open_in_memory().unwrap();
    let extra = 3;
    for n in 0..u32::try_from(MAX_CURRENT).unwrap() + extra {
        let mut r = record(n, AgentRole::Assistant, "09:00");
        r.started_at = (j("09:00") + jiff::SignedDuration::from_secs(i64::from(n))).into();
        r.state = state(Name::Queued, "09:00");
        store.save_session(&r, t("12:00")).unwrap();
    }
    let list = store.agents_snapshot().unwrap();
    assert_eq!(list.current.len(), MAX_CURRENT);
    assert_eq!(list.current_more, extra);
    // The newest are kept.
    assert_eq!(
        list.current[0].id,
        sid(u32::try_from(MAX_CURRENT).unwrap() + extra - 1)
    );
    assert_eq!(list.current.last().unwrap().id, sid(extra));
}

/// Earlier's pages: each before the last, the newest ended first, every ended session once;
/// a cursor this store didn't give is refused.
#[test]
fn earlier_pages_go_back_to_the_first_session() {
    let mut store = Store::open_in_memory().unwrap();
    let total = 120;
    for n in 0..total {
        let r = record(n, AgentRole::Assistant, "09:00");
        store.save_session(&r, t("12:00")).unwrap();
        let mut done = moved(&r, Name::Stopped, "09:00");
        // Two at each time, so the seq breaks ties.
        done.ended_at =
            Some((j("10:00") + jiff::SignedDuration::from_secs(i64::from(n / 2))).into());
        store.save_session(&done, t("12:00")).unwrap();
    }
    let list = store.agents_snapshot().unwrap();
    assert_eq!(list.earlier.len(), 50);
    let mut seen = names(&list.earlier);
    let mut next = list.next;
    while let Some(before) = next {
        let page = store
            .agents_page(&ListAgents {
                before: Some(before),
                limit: Some(30),
            })
            .unwrap();
        assert!(page.sessions.len() <= 30);
        seen.extend(names(&page.sessions));
        next = page.next;
    }
    let want: Vec<u32> = (0..total).rev().collect();
    assert_eq!(seen, want);

    for bad in ["x", "1.2.3", "5.99999", "0.1"] {
        let r = store.agents_page(&ListAgents {
            before: Some(Cursor::try_from(bad).unwrap()),
            limit: None,
        });
        assert_eq!(invalid_at(r), "before", "{bad}");
    }
    // A current session's seq is no cursor either.
    let r = record(999, AgentRole::Assistant, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    let seq: i64 = store
        .connection()
        .query_row(
            "SELECT seq FROM agent_sessions WHERE id = ?1",
            [r.id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    let r = store.agents_page(&ListAgents {
        before: Some(Cursor::try_from(format!("0.{seq}").as_str()).unwrap()),
        limit: None,
    });
    assert_eq!(invalid_at(r), "before");
}

#[test]
fn save_session_with_guides_counts_applied_atomically_and_rolls_back_on_error() {
    use armageddon_proto::local_api::rules::{AddRule, RulePart};

    let mut store = Store::open_in_memory().unwrap();
    let (r1, _) = store
        .add_rule(
            &AddRule {
                name: "Keep it short".into(),
                does: RulePart::Guide {
                    bridge: None,
                    kind: None,
                },
                enabled: true,
            },
            j("09:00"),
        )
        .unwrap();
    let (r2, _) = store
        .add_rule(
            &AddRule {
                name: "No emojis".into(),
                does: RulePart::Guide {
                    bridge: None,
                    kind: None,
                },
                enabled: true,
            },
            j("09:00"),
        )
        .unwrap();

    let applied_of = |store: &Store, id: &armageddon_proto::local_api::RuleId| {
        let r = store
            .rules_book()
            .unwrap()
            .rules
            .into_iter()
            .find(|r| &r.id == id)
            .unwrap();
        (r.applied, r.version)
    };

    let mut a = record(1, AgentRole::Drafter, "09:00");
    a.thread = Some("slack:c:1".into());
    store.save_session(&a, t("09:00")).unwrap();
    assert_eq!(applied_of(&store, &r1.id), (0, 1));

    // Launching A with guides counts each distinct id once in the same transaction without bumping version.
    let working_a = moved(&a, Name::Working, "09:01");
    store
        .save_session_with_guides(
            &working_a,
            &[r1.id.clone(), r1.id.clone(), r2.id.clone()],
            t("09:01"),
        )
        .unwrap();
    assert_eq!(applied_of(&store, &r1.id), (1, 1));
    assert_eq!(applied_of(&store, &r2.id), (1, 1));

    // Conflicting save (DrafterBusy on the same thread) rolls back applied cleanly.
    let mut b = record(2, AgentRole::Drafter, "09:02");
    b.thread = Some("slack:c:1".into());
    let err = store.save_session_with_guides(&b, &[r1.id.clone(), r2.id.clone()], t("09:02"));
    assert!(matches!(err, Err(AgentsError::DrafterBusy { current }) if current == a.id));
    assert_eq!(applied_of(&store, &r1.id), (1, 1));
    assert_eq!(applied_of(&store, &r2.id), (1, 1));

    // Applied caps at u32::MAX without wrapping or erroring.
    store
        .connection()
        .execute(
            "UPDATE rules SET applied = 4294967295 WHERE id = ?1",
            [r1.id.as_str()],
        )
        .unwrap();
    let mut c = record(3, AgentRole::Drafter, "09:03");
    c.thread = Some("slack:c:2".into());
    store
        .save_session_with_guides(&c, std::slice::from_ref(&r1.id), t("09:03"))
        .unwrap();
    assert_eq!(applied_of(&store, &r1.id), (u32::MAX, 1));
}
