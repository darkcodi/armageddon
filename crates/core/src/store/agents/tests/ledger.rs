use super::*;
use crate::store::{LedgerCharge, LedgerEntry, LedgerReservation, MAX_LEDGER_SESSION_BYTES};

/// Claude Code's id for a session, as the governor keys it.
const CLAUDE: &str = "0193f000-0000-7000-8000-000000000001";

fn reservation(run: &str, at: &str, session: Option<&str>) -> LedgerReservation {
    LedgerReservation {
        run: run.into(),
        role: AgentRole::Investigator,
        most: Some(500_000),
        at: t(at),
        session: session.map(str::to_owned),
    }
}

fn charge(usd: u64, at: &str, total: Option<u64>) -> LedgerCharge {
    LedgerCharge {
        usd,
        at: t(at),
        failed: false,
        session_total: total,
        estimated: false,
    }
}

fn runs(entries: &[LedgerEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.reservation.run.as_str()).collect()
}

/// A reservation is one write, all or nothing: written whole, or refused whole.
#[test]
fn a_reservation_is_written_once() {
    let mut store = Store::open_in_memory().unwrap();
    let r = reservation("run-1", "09:00", Some(CLAUDE));
    store.ledger_reserve(&r).unwrap();
    assert!(matches!(
        store.ledger_reserve(&reservation("run-1", "09:05", None)),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(
        store.ledger_since(t("00:00")).unwrap(),
        vec![LedgerEntry {
            reservation: r,
            charge: None
        }]
    );
    // The session's key is opaque text within its bound.
    let long = "x".repeat(MAX_LEDGER_SESSION_BYTES + 1);
    assert!(matches!(
        store.ledger_reserve(&reservation("run-2", "09:00", Some(&long))),
        Err(AgentsError::Invalid {
            path: "session",
            ..
        })
    ));
    let fits = "x".repeat(MAX_LEDGER_SESSION_BYTES);
    store
        .ledger_reserve(&reservation("run-3", "09:00", Some(&fits)))
        .unwrap();
    let mut triage = reservation("run-4", "09:00", None);
    triage.role = AgentRole::Triage;
    triage.most = None;
    store.ledger_reserve(&triage).unwrap();
    assert_eq!(store.ledger_since(t("00:00")).unwrap().len(), 3);
}

/// A charge closes its reservation; charging again replaces it; a run never reserved changes
/// nothing.
#[test]
fn a_charge_closes_a_reservation_and_a_second_replaces_it() {
    let mut store = Store::open_in_memory().unwrap();
    let r = reservation("run-1", "09:00", Some(CLAUDE));
    store.ledger_reserve(&r).unwrap();
    let first = charge(120_000, "09:10", Some(120_000));
    store.ledger_charge("run-1", &first).unwrap();
    let again = LedgerCharge {
        usd: 0,
        at: t("09:11"),
        failed: true,
        session_total: None,
        estimated: true,
    };
    store.ledger_charge("run-1", &again).unwrap();
    store
        .ledger_charge("never", &charge(1, "09:12", None))
        .unwrap();
    assert_eq!(
        store.ledger_since(t("00:00")).unwrap(),
        vec![LedgerEntry {
            reservation: r,
            charge: Some(again)
        }]
    );
}

/// `since(from)`: every run charged at or after `from`, and every reservation still open
/// however old, in the order reserved.
#[test]
fn since_is_what_was_charged_from_then_and_every_open_run() {
    let mut store = Store::open_in_memory().unwrap();
    for (run, at) in [
        ("old-open", "01:00"),
        ("old-charged", "02:00"),
        ("at-from", "08:00"),
        ("after", "09:00"),
        ("new-open", "10:00"),
    ] {
        store
            .ledger_reserve(&reservation(run, at, Some(CLAUDE)))
            .unwrap();
    }
    store
        .ledger_charge("old-charged", &charge(1, "07:59", None))
        .unwrap();
    store
        .ledger_charge("at-from", &charge(2, "08:00", None))
        .unwrap();
    store
        .ledger_charge("after", &charge(3, "09:30", None))
        .unwrap();
    assert_eq!(
        runs(&store.ledger_since(t("08:00")).unwrap()),
        ["old-open", "at-from", "after", "new-open"]
    );
    assert_eq!(
        runs(&store.ledger_since(t("00:00")).unwrap()),
        ["old-open", "old-charged", "at-from", "after", "new-open"]
    );
    assert_eq!(
        runs(&store.ledger_since(t("23:00")).unwrap()),
        ["old-open", "new-open"]
    );
}

/// A session's total is the highest charged for it, not the last; another session's and an
/// open run's don't count.
#[test]
fn a_sessions_total_is_the_highest_charged() {
    let mut store = Store::open_in_memory().unwrap();
    assert_eq!(store.ledger_session_total(CLAUDE).unwrap(), None);
    for (run, total) in [
        ("a", Some(300)),
        ("b", Some(900)),
        ("c", Some(500)),
        ("d", None),
    ] {
        store
            .ledger_reserve(&reservation(run, "09:00", Some(CLAUDE)))
            .unwrap();
        store
            .ledger_charge(run, &charge(100, "09:10", total))
            .unwrap();
    }
    store
        .ledger_reserve(&reservation("other", "09:00", Some("another")))
        .unwrap();
    store
        .ledger_charge("other", &charge(100, "09:10", Some(5_000)))
        .unwrap();
    store
        .ledger_reserve(&reservation("open", "09:00", Some(CLAUDE)))
        .unwrap();
    assert_eq!(store.ledger_session_total(CLAUDE).unwrap(), Some(900));
    assert_eq!(store.ledger_session_total("another").unwrap(), Some(5_000));
}

/// The database holds a charge whole.
#[test]
fn the_database_keeps_a_charge_whole() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .ledger_reserve(&reservation("run-1", "09:00", None))
        .unwrap();
    for set in [
        "charged_at = 1",
        "usd = 1",
        "failed = 0",
        "estimated = 0",
        "session_total = 1",
    ] {
        let err = store
            .connection()
            .execute(&format!("UPDATE agent_ledger SET {set}"), [])
            .unwrap_err();
        assert!(err.to_string().contains("CHECK"), "{set}: {err}");
    }
}
