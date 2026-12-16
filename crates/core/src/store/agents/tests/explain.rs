use super::super::sessions::sql;
use super::super::{entries, fetched, ledger, runs, sessions, triage};
use super::*;
use crate::store::events::EVENT_COLUMNS;

/// Every hot query is a search by an index: no SCAN at all.
#[test]
fn each_hot_query_searches_an_index() {
    let store = Store::open_in_memory().unwrap();
    let after = triage::AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS);
    let queries: [(&str, String, Vec<&dyn rusqlite::ToSql>); 14] = [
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
            after,
            vec![&0, &500],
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
