use super::wire_migration::UNDO_V18;
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;
use crate::store::schema::MIGRATIONS;
use armageddon_proto::local_api::{Attention, BreakThrough};
use jiff::tz::TimeZone;
use rusqlite::Connection;

#[test]
fn v17_keeps_all_records_and_backfills_the_last_packet_after_a_manual_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v17.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let p = dev(&previews()[3], "cross");
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:20"))
        .unwrap()
        .0
        .proposal;
    let mut payload = p.payload;
    payload["text"] = json!("Updated");
    store
        .edit_and_approve(&edit_params(&store, &id, payload), &Accept, t("11:21"))
        .unwrap();
    drop(store);
    let mut kept = Vec::new();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(UNDO_V18).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        for step in &MIGRATIONS[..17] {
            fresh.execute_batch(step).unwrap();
        }
        assert_eq!(schema(&conn), schema(&fresh));
        for table in tables(&conn) {
            let cols = columns(&conn, &table, "main");
            let data = rows(&conn, &table, &cols);
            kept.push((table, cols, data));
        }
    }
    super::wire_migration::through_v24(&path);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        schema(store.connection()),
        schema(Store::open_in_memory().unwrap().connection())
    );
    assert!(
        !store
            .connection()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    for (table, cols, data) in kept {
        assert_eq!(rows(store.connection(), &table, &cols), data, "{table}");
    }
    assert_eq!(store.attention().unwrap(), Attention::default());
    assert_eq!(store.first_run_done_at().unwrap(), None);
    let inbox = store.inbox_in(t("11:22"), &TimeZone::UTC).unwrap();
    assert!(inbox.summary.focus.is_none());
    assert!(matches!(
        inbox.rows[0].breaks_through,
        Some(BreakThrough::Alert { .. })
    ));
}

fn splunk(store: &Store) -> Registration {
    store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == bridge("splunk"))
        .unwrap()
}

fn cite(store: &mut Store, key: &str, event: &str) -> ProposalId {
    let mut p = dev(&previews()[3], key);
    p.context.events = vec![event.parse().unwrap()];
    store
        .propose(&p, &Author::Dev, &Accept, t("11:30"))
        .unwrap()
        .0
        .proposal
}

fn linked(store: &Store, id: &ProposalId) -> bool {
    let linked = store
        .connection()
        .prepare("SELECT 1 FROM attention_sources WHERE proposal_id=?1 AND bridge_id='splunk'")
        .unwrap()
        .exists([id.as_str()])
        .unwrap();
    let reason = store
        .attention_for(Some(id), t("11:40"), &TimeZone::UTC)
        .unwrap()
        .breaks_through;
    assert_eq!(linked, matches!(reason, Some(BreakThrough::Alert { .. })));
    linked
}

fn upgrade(path: &std::path::Path) -> Store {
    Connection::open(path)
        .unwrap()
        .execute_batch(UNDO_V18)
        .unwrap();
    super::wire_migration::through_v24(path);
    Store::open(path).unwrap()
}

#[test]
fn v17_removed_source_stays_detached_on_a_new_card_after_readd() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let mut r = splunk(&store);
    store.forget_bridge(&r.id, t("11:05")).unwrap();
    drop(store);
    let mut store = upgrade(&path);
    r.created_at = t("11:10").into();
    store.insert_bridge(&r).unwrap();
    let event = previews()[3].action.as_ref().unwrap().context.events[0]
        .event
        .clone();
    let archived = cite(&mut store, "archived", event.id.as_str());
    assert!(!linked(&store, &archived));
    // A genuine duplicate changes no sequence and is valid only for new contexts.
    super::results::push(
        &mut store,
        "splunk",
        vec![serde_json::to_value(&event).unwrap()],
        t("11:25"),
    );
    let fresh = cite(&mut store, "fresh", event.id.as_str());
    assert!(linked(&store, &fresh));
    assert!(!linked(&store, &archived));
}

#[test]
fn v17_replacement_preserves_current_and_refreshed_events_among_older_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replaced.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let original = previews()[3].action.as_ref().unwrap().context.events[0]
        .event
        .clone();
    let sample = |id: &str| {
        let mut value = serde_json::to_value(&original).unwrap();
        value["id"] = json!(id);
        value
    };
    let mut r = splunk(&store);
    store.forget_bridge(&r.id, t("11:05")).unwrap();
    r.created_at = t("11:10").into();
    store.insert_bridge(&r).unwrap();
    // The sequence order and registration clock disagree. The first report
    // belongs to the replacement, then an earlier timestamp, then another new one.
    for (id, at) in [
        ("splunk:fired:first", "11:10"),
        ("splunk:fired:old", "11:04"),
        ("splunk:fired:last", "11:12"),
        (original.id.as_str(), "11:15"),
    ] {
        super::results::push(&mut store, "splunk", vec![sample(id)], t(at));
    }
    let prior = cite(&mut store, "prior", original.id.as_str());
    let prior_old = cite(&mut store, "prior-old", "splunk:fired:old");
    drop(store);
    let mut store = upgrade(&path);
    for (key, id, expected) in [
        ("old", "splunk:fired:old", false),
        ("first", "splunk:fired:first", true),
        ("last", "splunk:fired:last", true),
        ("refreshed", original.id.as_str(), true),
    ] {
        let card = cite(&mut store, key, id);
        assert_eq!(linked(&store, &card), expected, "{key}");
    }
    assert!(linked(&store, &prior));
    assert!(!linked(&store, &prior_old));
    assert_eq!(count(&store, "attention_refreshed"), 2);
}
