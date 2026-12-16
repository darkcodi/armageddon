use armageddon_proto::local_api::agents::transcript::EntryWhat;

use super::super::sessions::Name;
use super::*;
use crate::store::{RunOf, RunOutcome};

fn words(text: &str) -> EntryWhat {
    EntryWhat::Words { text: text.into() }
}

fn run_row(store: &Store, run: &str) -> (i64, Option<i64>, Option<String>) {
    store
        .connection()
        .query_row(
            "SELECT started_at, ended_at, outcome FROM agent_runs WHERE run_id = ?1",
            [run],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn ns(hm: &str) -> i64 {
    crate::store::time::to_ns(t(hm)).unwrap()
}

/// A session's runs: numbered from 1, one at a time, each ended once; a resume is a second.
#[test]
fn a_session_runs_one_run_at_a_time() {
    let mut store = Store::open_in_memory().unwrap();
    let r = record(1, AgentRole::Assistant, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    assert_eq!(store.start_run(&r.id, "run-a", t("09:01")).unwrap(), 1);
    assert!(matches!(
        store.start_run(&r.id, "run-b", t("09:02")),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(
        store.run_of("run-a").unwrap(),
        Some(RunOf {
            session: r.id.clone(),
            n: 1,
            open: true
        })
    );
    store
        .end_run(&r.id, RunOutcome::Rested, t("09:05"), None)
        .unwrap();
    assert_eq!(
        run_row(&store, "run-a"),
        (ns("09:01"), Some(ns("09:05")), Some("rested".into()))
    );
    assert!(matches!(
        store.end_run(&r.id, RunOutcome::Rested, t("09:06"), None),
        Err(AgentsError::Conflict(_))
    ));
    // The resume: a second run. A run id is never given twice.
    assert!(matches!(
        store.start_run(&r.id, "run-a", t("09:10")),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(store.start_run(&r.id, "run-b", t("09:10")).unwrap(), 2);
    assert_eq!(store.run_of("run-b").unwrap().unwrap().n, 2);
    assert!(!store.run_of("run-a").unwrap().unwrap().open);
    // Ended before it began, by a clock stepped back: at its start.
    store
        .end_run(&r.id, RunOutcome::Failed, t("09:00"), None)
        .unwrap();
    assert_eq!(
        run_row(&store, "run-b"),
        (ns("09:10"), Some(ns("09:10")), Some("failed".into()))
    );
    // Another session's runs are its own.
    let other = record(2, AgentRole::Assistant, "09:00");
    store.save_session(&other, t("12:00")).unwrap();
    assert_eq!(store.start_run(&other.id, "run-c", t("09:11")).unwrap(), 1);
    assert_eq!(store.run_of("nothing").unwrap(), None);
    assert!(matches!(
        store.start_run(&sid(9), "run-d", t("09:11")),
        Err(AgentsError::NotFound("session"))
    ));
    assert!(matches!(
        store.start_run(&r.id, "", t("09:11")),
        Err(AgentsError::Invalid { path: "run", .. })
    ));
}

/// At start, each run still under way ends, interrupted, at the last thing known of it: its
/// session's last entry, or its start. An ended run and a live session are left alone.
#[test]
fn a_restart_ends_the_runs_under_way() {
    let mut store = Store::open_in_memory().unwrap();
    let mut a = record(1, AgentRole::Assistant, "09:00");
    store.save_session(&a, t("12:00")).unwrap();
    store.start_run(&a.id, "run-a", t("09:01")).unwrap();
    go(&mut store, &mut a, Name::Working, "09:01").unwrap();
    store
        .append_entry(&a.id, t("09:03"), &words("one"))
        .unwrap();
    store
        .append_entry(&a.id, t("09:07"), &words("two"))
        .unwrap();
    let b = record(2, AgentRole::Assistant, "09:00");
    store.save_session(&b, t("12:00")).unwrap();
    store.start_run(&b.id, "run-b", t("09:02")).unwrap();
    let c = record(3, AgentRole::Assistant, "09:00");
    store.save_session(&c, t("12:00")).unwrap();
    store.start_run(&c.id, "run-c", t("09:02")).unwrap();
    store
        .end_run(&c.id, RunOutcome::Parked, t("09:04"), None)
        .unwrap();

    assert_eq!(store.interrupt_runs().unwrap().runs, 2);
    assert_eq!(
        run_row(&store, "run-a"),
        (ns("09:01"), Some(ns("09:07")), Some("interrupted".into()))
    );
    assert_eq!(
        run_row(&store, "run-b"),
        (ns("09:02"), Some(ns("09:02")), Some("interrupted".into()))
    );
    assert_eq!(
        run_row(&store, "run-c"),
        (ns("09:02"), Some(ns("09:04")), Some("parked".into()))
    );
    assert_eq!(store.interrupt_runs().unwrap().runs, 0);
    // A session's state is the host's to write: untouched.
    assert_eq!(
        store.agent_session_record(&a.id).unwrap().unwrap().record,
        a
    );
}

/// The database holds a run to what it was started as, and to one under way per session.
#[test]
fn the_database_keeps_runs_whole() {
    let mut store = Store::open_in_memory().unwrap();
    let r = record(1, AgentRole::Assistant, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    store.start_run(&r.id, "run-a", t("09:01")).unwrap();
    let conn = store.connection();
    for set in ["run_id = 'x'", "n = 5", "started_at = 1", "session_seq = 2"] {
        let err = conn
            .execute(&format!("UPDATE agent_runs SET {set}"), [])
            .unwrap_err();
        assert!(err.to_string().contains("started as"), "{set}: {err}");
    }
    let err = conn
        .execute(
            "INSERT INTO agent_runs (session_seq, n, run_id, started_at) VALUES (1, 2, 'run-b', 0)",
            [],
        )
        .unwrap_err();
    assert!(err.to_string().contains("UNIQUE"), "{err}");
    let err = conn
        .execute("UPDATE agent_runs SET ended_at = 1", [])
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
}
