use super::*;
use crate::store::{
    FETCH_AGAIN, Fetched, MAX_FETCHED, MAX_FETCHED_BYTES, MAX_REF_BYTES, Missing, RunOutcome,
};

fn running(store: &mut Store, n: u32, run: &str) -> SessionId {
    let r = record(n, AgentRole::Investigator, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    store.start_run(&r.id, run, t("09:00")).unwrap();
    r.id
}

fn object(text: &str) -> Fetched {
    Fetched::Object(format!(r#"{{"text":"{text}"}}"#))
}

/// What a run fetched is found by its ref, in any run of its session; what it never fetched,
/// or another session fetched, is not.
#[test]
fn a_fetched_object_is_found_and_a_made_up_one_is_not() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    store
        .record_fetched("run-1", "o1", &object("PAY-42"), t("09:01"))
        .unwrap();
    store
        .record_fetched("run-1", "e1", &Fetched::Event(7), t("09:02"))
        .unwrap();
    assert_eq!(store.fetched(&s, "o1").unwrap(), Ok(object("PAY-42")));
    assert_eq!(store.fetched(&s, "e1").unwrap(), Ok(Fetched::Event(7)));
    assert_eq!(store.fetched(&s, "made-up").unwrap(), Err(Missing::Never));
    let other = running(&mut store, 2, "run-2");
    assert_eq!(store.fetched(&other, "o1").unwrap(), Err(Missing::Never));
    // A later run of the session still finds it; fetched again, the newest is found.
    store
        .end_run(&s, RunOutcome::Rested, t("09:03"), None)
        .unwrap();
    store.start_run(&s, "run-3", t("09:04")).unwrap();
    assert_eq!(store.fetched(&s, "o1").unwrap(), Ok(object("PAY-42")));
    store
        .record_fetched("run-3", "o1", &object("PAY-42 v2"), t("09:05"))
        .unwrap();
    assert_eq!(store.fetched(&s, "o1").unwrap(), Ok(object("PAY-42 v2")));
    assert!(matches!(
        store.fetched(&sid(9), "o1"),
        Err(AgentsError::NotFound("session"))
    ));
}

/// Only a run under way records, and a ref and an object are within bounds.
#[test]
fn a_record_needs_a_run_under_way() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    store
        .end_run(&s, RunOutcome::Rested, t("09:01"), None)
        .unwrap();
    assert!(matches!(
        store.record_fetched("run-1", "o1", &object("x"), t("09:02")),
        Err(AgentsError::Conflict(_))
    ));
    assert!(matches!(
        store.record_fetched("run-9", "o1", &object("x"), t("09:02")),
        Err(AgentsError::NotFound("run"))
    ));
    store.start_run(&s, "run-2", t("09:03")).unwrap();
    for bad in [String::new(), "r".repeat(MAX_REF_BYTES + 1)] {
        assert!(matches!(
            store.record_fetched("run-2", &bad, &object("x"), t("09:04")),
            Err(AgentsError::Invalid { path: "ref", .. })
        ));
    }
    store
        .record_fetched(
            "run-2",
            &"r".repeat(MAX_REF_BYTES),
            &object("x"),
            t("09:04"),
        )
        .unwrap();
    let huge = Fetched::Object("x".repeat(usize::try_from(MAX_FETCHED_BYTES).unwrap() + 1));
    assert!(matches!(
        store.record_fetched("run-2", "big", &huge, t("09:04")),
        Err(AgentsError::Invalid { path: "object", .. })
    ));
}

/// Past a run's [`MAX_FETCHED`] records, its oldest go: a proposal naming one is told to
/// fetch it again.
#[test]
fn past_its_count_a_runs_oldest_record_is_dropped() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    for i in 0..=MAX_FETCHED {
        store
            .record_fetched("run-1", &format!("o{i}"), &object("x"), t("09:01"))
            .unwrap();
    }
    assert_eq!(store.fetched(&s, "o0").unwrap(), Err(Missing::Dropped));
    assert_eq!(store.fetched(&s, "o1").unwrap(), Ok(object("x")));
    assert_eq!(
        store.fetched(&s, &format!("o{MAX_FETCHED}")).unwrap(),
        Ok(object("x"))
    );
    assert!(FETCH_AGAIN.contains("fetch it again"));
    let kept: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM agent_fetched WHERE dropped = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, MAX_FETCHED);
}

/// Past a run's [`MAX_FETCHED_BYTES`], its oldest go until it fits.
#[test]
fn past_its_bytes_a_runs_oldest_records_are_dropped() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    let third = usize::try_from(MAX_FETCHED_BYTES / 3).unwrap();
    let big = |c: &str| Fetched::Object(c.repeat(third));
    store
        .record_fetched("run-1", "a", &big("a"), t("09:01"))
        .unwrap();
    store
        .record_fetched("run-1", "b", &big("b"), t("09:01"))
        .unwrap();
    store
        .record_fetched("run-1", "c", &big("c"), t("09:01"))
        .unwrap();
    assert_eq!(store.fetched(&s, "a").unwrap(), Ok(big("a")));
    store
        .record_fetched("run-1", "d", &big("d"), t("09:01"))
        .unwrap();
    assert_eq!(store.fetched(&s, "a").unwrap(), Err(Missing::Dropped));
    assert_eq!(store.fetched(&s, "b").unwrap(), Ok(big("b")));
    // An event costs nothing against the bytes.
    store
        .record_fetched("run-1", "e", &Fetched::Event(1), t("09:01"))
        .unwrap();
    assert_eq!(store.fetched(&s, "b").unwrap(), Ok(big("b")));
    // Another run's records are its own.
    let other = running(&mut store, 2, "run-2");
    store
        .record_fetched("run-2", "z", &big("z"), t("09:01"))
        .unwrap();
    store
        .record_fetched("run-2", "y", &big("y"), t("09:01"))
        .unwrap();
    assert_eq!(store.fetched(&s, "b").unwrap(), Ok(big("b")));
    assert_eq!(store.fetched(&other, "z").unwrap(), Ok(big("z")));
    let counts: (i64, i64, i64) = store
        .connection()
        .query_row(
            "SELECT kept_n, kept_bytes, dropped_n FROM agent_runs WHERE run_id = 'run-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    // b, c, d and the event.
    assert_eq!(counts, (4, 3 * i64::try_from(third).unwrap(), 1));
}

/// A run remembers at most 10,000 dropped refs: past them, the oldest reads as never fetched,
/// still refused.
#[test]
fn a_runs_dropped_refs_are_bounded_too() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    let total = MAX_FETCHED + 10_000 + 1;
    for i in 0..total {
        store
            .record_fetched("run-1", &format!("o{i}"), &Fetched::Event(i), t("09:01"))
            .unwrap();
    }
    assert_eq!(store.fetched(&s, "o0").unwrap(), Err(Missing::Never));
    assert_eq!(store.fetched(&s, "o1").unwrap(), Err(Missing::Dropped));
    assert_eq!(
        store.fetched(&s, &format!("o{}", total - 1)).unwrap(),
        Ok(Fetched::Event(total - 1))
    );
    let rows: i64 = store
        .connection()
        .query_row("SELECT count(*) FROM agent_fetched", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, MAX_FETCHED + 10_000);
}

/// A ref fetched again and dropped in a later run is still found as an earlier run keeps it.
#[test]
fn a_ref_is_found_while_any_run_keeps_it() {
    let mut store = Store::open_in_memory().unwrap();
    let s = running(&mut store, 1, "run-1");
    store
        .record_fetched("run-1", "o1", &object("first"), t("09:01"))
        .unwrap();
    store
        .end_run(&s, RunOutcome::Rested, t("09:02"), None)
        .unwrap();
    store.start_run(&s, "run-2", t("09:03")).unwrap();
    store
        .record_fetched("run-2", "o1", &object("second"), t("09:04"))
        .unwrap();
    for i in 0..MAX_FETCHED {
        store
            .record_fetched("run-2", &format!("p{i}"), &object("x"), t("09:05"))
            .unwrap();
    }
    assert_eq!(store.fetched(&s, "o1").unwrap(), Ok(object("first")));
}

const REF: &str = "slack:msg:D1:1.0";

fn context(bridge: &str, title: &str) -> Fetched {
    Fetched::Object(
        json!({"bridge":bridge,"fetched_at":t("09:02"),
        "object":{"ref":REF,"title":title}})
        .to_string(),
    )
}

#[test]
fn context_finds_the_newest_object_for_each_bridge_even_with_a_newer_event() {
    let mut store = Store::open_in_memory().unwrap();
    let id = running(&mut store, 1, "run-1");
    let other = running(&mut store, 2, "run-2");
    let b1: BridgeId = "b1".parse().unwrap();
    for f in [
        context("b1", "old"),
        context("b1", "current"),
        context("b2", "other"),
        Fetched::Event(8),
    ] {
        store.record_fetched("run-1", REF, &f, t("09:02")).unwrap();
    }
    assert_eq!(store.fetched(&id, REF).unwrap(), Ok(Fetched::Event(8)));
    for (bridge, title) in [("b1", "current"), ("b2", "other")] {
        let b = bridge.parse().unwrap();
        let found = store.fetched_object(&id, &b, REF).unwrap().unwrap();
        assert_eq!(found.bridge, b);
        assert_eq!(found.object.title.as_deref(), Some(title));
    }
    assert_eq!(
        store.fetched_object(&other, &b1, REF).unwrap(),
        Err(Missing::Never)
    );
    assert!(matches!(
        store.fetched_object(&id, &"b3".parse().unwrap(), REF),
        Err(AgentsError::Conflict(_))
    ));
    store
        .record_fetched("run-1", "other", &context("b1", "wrong ref"), t("09:02"))
        .unwrap();
    assert!(matches!(
        store.fetched_object(&id, &b1, "other"),
        Err(AgentsError::Conflict(_))
    ));
}

#[test]
fn an_evicted_object_leaves_only_a_refetch_hint_even_if_an_event_is_kept() {
    let mut store = Store::open_in_memory().unwrap();
    let id = running(&mut store, 1, "one");
    let bridge = "b1".parse().unwrap();
    store
        .record_fetched("one", REF, &context("b1", "gone"), t("09:02"))
        .unwrap();
    store
        .record_fetched("one", REF, &Fetched::Event(2), t("09:03"))
        .unwrap();
    let full = Fetched::Object("a".repeat(usize::try_from(MAX_FETCHED_BYTES).unwrap()));
    store
        .record_fetched("one", "large", &full, t("09:04"))
        .unwrap();
    assert_eq!(store.fetched(&id, REF).unwrap(), Ok(Fetched::Event(2)));
    assert_eq!(
        store.fetched_object(&id, &bridge, REF).unwrap(),
        Err(Missing::Dropped)
    );
    store
        .record_fetched("one", REF, &context("b1", "new"), t("09:05"))
        .unwrap();
    let found = store.fetched_object(&id, &bridge, REF).unwrap().unwrap();
    assert_eq!(found.object.title.as_deref(), Some("new"));
}
