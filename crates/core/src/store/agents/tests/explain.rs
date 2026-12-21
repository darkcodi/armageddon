use super::super::sessions::sql;
use super::super::{asks, categorizer, entries, fetched, ledger, runs, sessions};
use super::*;
use crate::store::events::EVENT_COLUMNS;

/// Every hot query is a search by an index: no SCAN at all.
#[test]
fn each_hot_query_searches_an_index() {
    let store = Store::open_in_memory().unwrap();
    let after = categorizer::AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    let queries: [(&str, String, Vec<&dyn rusqlite::ToSql>); 22] = [
        ("a session by id", sql(sessions::BY_ID), vec![&"ses_x"]),
        (
            "an earlier page",
            sql(sessions::EARLIER),
            vec![&None::<&str>, &i64::MAX, &i64::MAX, &51],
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
            "the events after the intake's cursor",
            after.clone(),
            vec![&0, &500],
        ),
        (
            "whether you answered an event",
            categorizer::ANSWERED.into(),
            vec![&"s", &"slack", &0],
        ),
        (
            "since when an event's source is watched",
            categorizer::WATCHED_FROM.into(),
            vec![&"slack", &"c"],
        ),
        (
            "an event's workstreams",
            categorizer::LINKED_WS.into(),
            vec![&"slack", &"e"],
        ),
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
    let after = categorizer::AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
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
