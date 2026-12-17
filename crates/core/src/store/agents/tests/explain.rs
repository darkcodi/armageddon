use super::super::sessions::sql;
use super::super::{asks, entries, fetched, ledger, runs, sessions, triage};
use super::*;
use crate::store::events::EVENT_COLUMNS;

/// Every hot query is a search by an index: no SCAN at all.
#[test]
fn each_hot_query_searches_an_index() {
    let store = Store::open_in_memory().unwrap();
    let after = triage::AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    let done_drafter = sessions::DONE_DRAFTER.replace("{OPEN}", crate::store::proposals::OPEN);
    let queries: [(&str, String, Vec<&dyn rusqlite::ToSql>); 29] = [
        ("a session by id", sql(sessions::BY_ID), vec![&"ses_x"]),
        (
            "an earlier page",
            sql(sessions::EARLIER),
            vec![&i64::MAX, &i64::MAX, &51],
        ),
        (
            "the drafter of a thread",
            sessions::DRAFTER.into(),
            vec![&"t"],
        ),
        ("a session's run under way", runs::OPEN_RUN.into(), vec![&1]),
        (
            "a session's newest entries, and a page before n",
            entries::NEWEST.into(),
            vec![&1, &40, &51],
        ),
        (
            "since(from), and the open reservations",
            ledger::SINCE.into(),
            vec![&0],
        ),
        (
            "a session's total",
            ledger::SESSION_TOTAL.into(),
            vec![&"c"],
        ),
        (
            "a fetched record by (session, ref)",
            fetched::BY_REF.into(),
            vec![&1, &"r"],
        ),
        (
            "a run's oldest record kept",
            fetched::OLDEST_KEPT.into(),
            vec![&1],
        ),
        (
            "a run's oldest record dropped",
            fetched::OLDEST_DROPPED.into(),
            vec![&1],
        ),
        (
            "triage records older than a time",
            triage::OLD.into(),
            vec![&0, &500],
        ),
        (
            "triage records by time",
            triage::BY_TIME.into(),
            vec![&0, &1, &10],
        ),
        (
            "the events after the intake's cursor",
            after.clone(),
            vec![&0, &500],
        ),
        (
            "the newest Done drafter of a thread with an open card",
            done_drafter,
            vec![&"t"],
        ),
        (
            "whether you answered an event",
            triage::ANSWERED.into(),
            vec![&"s", &"slack", &0],
        ),
        (
            "since when an event's source is watched",
            triage::WATCHED_FROM.into(),
            vec![&"slack", &"c"],
        ),
        ("an event's workstream", triage::LINKED.into(), vec![&1]),
        (
            "the waiting asks, newest first",
            asks::sql(asks::WAITING),
            vec![&100],
        ),
        ("how many asks wait", asks::WAITING_COUNT.into(), vec![]),
        ("an ask's row by id", asks::sql(asks::BY_ID), vec![&"ask_x"]),
        ("an ask's row by seq", asks::sql(asks::BY_SEQ), vec![&1]),
        ("an ask by id", asks::HELD.into(), vec![&"ask_x"]),
        (
            "an ask by (session, key)",
            asks::BY_KEY.into(),
            vec![&1, &"k"],
        ),
        (
            "whether an ask waits on its session",
            asks::WAITS_ON.into(),
            vec![&"ask_x", &1],
        ),
        (
            "a session's waiting asks",
            asks::OF_SESSION.into(),
            vec![&1],
        ),
        (
            "a run's waiting permission requests",
            asks::OF_RUN.into(),
            vec![&1],
        ),
        (
            "a workstream's waiting asks",
            asks::IN_WORKSTREAM.into(),
            vec![&"ws_x"],
        ),
        (
            "the rules of a workstream and role",
            asks::RULES.into(),
            vec![&"ws_x", &"coder"],
        ),
        (
            "a run by its id",
            "SELECT s.id, r.n, r.ended_at IS NULL FROM agent_runs r
             JOIN agent_sessions s ON s.seq = r.session_seq WHERE r.run_id = ?1"
                .into(),
            vec![&"run"],
        ),
    ];
    for (what, query, params) in queries {
        let steps = plan(&store, &query, &params);
        assert!(!steps.is_empty(), "{what}");
        for step in &steps {
            assert!(!step.contains("SCAN"), "{what}: {steps:?}");
        }
    }
}

/// The intake reads by change seq, from its index, in its order: no sort.
#[test]
fn the_intake_reads_by_its_change_index() {
    let store = Store::open_in_memory().unwrap();
    let after = triage::AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    assert_eq!(
        plan(&store, &after, &[&0, &500]),
        ["SEARCH e USING INDEX events_by_change (change_seq>?)"]
    );
}

/// The current sessions, in their order and counted past the snapshot's bound, are read from
/// their partial index, which holds only the sessions not ended, from its start: never the
/// table.
#[test]
fn the_current_sessions_are_read_from_their_index_alone() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(
        plan(&store, &sql(sessions::CURRENT), &[&500]),
        ["SCAN s USING INDEX agent_sessions_current"]
    );
    assert_eq!(
        plan(&store, sessions::CURRENT_COUNT, &[]),
        ["SCAN agent_sessions USING COVERING INDEX agent_sessions_current"]
    );
}

#[test]
fn wire_reads_are_indexed_and_thread_events_are_already_in_reply_order() {
    use super::super::settings;
    use crate::store::{events, requests};
    let store = Store::open_in_memory().unwrap();
    let sql = events::THREAD.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    let thread = plan(&store, &sql, &[&"slack", &"thread", &30]);
    assert_eq!(thread.len(), 1, "{thread:?}");
    assert!(
        thread[0].starts_with("SEARCH e USING INDEX events_by_thread"),
        "{thread:?}"
    );
    assert!(
        thread[0].contains("bridge_id=? AND subject=?"),
        "{thread:?}"
    );
    let pending = requests::sql(requests::PENDING);
    let last = requests::sql(requests::LAST_CALL);
    let queries: [(&str, Vec<&dyn rusqlite::ToSql>); 10] = [
        (settings::GET, vec![]),
        (settings::REGISTERED, vec![&"bridge"]),
        (settings::PUT, vec![&0, &"json"]),
        (requests::RUNNING, vec![&1]),
        (&pending, vec![&"s", &"key"]),
        (&last, vec![&"s", &"key"]),
        (requests::PRIOR, vec![&"request"]),
        (requests::FAILED, vec![&"id", &0, &"error"]),
        (requests::EXPIRED, vec![&0]),
        (fetched::LATEST_RUN, vec![&"s"]),
    ];
    for (query, params) in queries {
        let steps = plan(&store, query, &params);
        assert!(
            !steps.is_empty() && steps.iter().all(|s| s.starts_with("SEARCH")),
            "{query}: {steps:?}"
        );
    }
    let all = plan(&store, settings::ASK, &[]);
    assert_eq!(all.len(), 1);
    assert!(all[0].contains("USING COVERING INDEX"), "{all:?}");
}
