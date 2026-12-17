//! Private registrations and literal settings. No live query or channel.
use super::workstreams_migration::{columns, rows, schema, tables};
use super::*;

const SCOPE: &str = "saved:checkout-p95";
const SUBJECT: &str = "splunk:search:search/checkout-p95";
const QUERY: &str = "index=checkout sourcetype=nginx | timechart span=1m p95(latency_ms)";

fn source() -> Value {
    let mut h = json!(hello_with(
        "splunk",
        world_kinds("splunk"),
        &[(SCOPE, "Checkout"), ("saved:5xx", "Errors")]
    ));
    h["account"] = json!({"id":"ops","name":"Ops"});
    h["event_kinds"] = json!(["alert.fired", "query.threshold_breached", "alert.resolved"]);
    h["request_kinds"] = json!([{"kind":"search"}]);
    for scope in h["scopes"].as_array_mut().unwrap() {
        scope["kind"] = json!("saved search");
    }
    h
}

fn slack() -> Value {
    let mut h = json!(hello_with(
        "slack",
        world_kinds("slack"),
        &[("channel:G88", "On call"), ("channel:C7", "Main")]
    ));
    h["account"] = json!({"id":"U1","name":"Me"});
    h
}

fn declare(s: &mut Store, id: &str, h: Value) {
    s.set_hello(&bridge(id), &serde_json::from_value(h).unwrap(), t("11:18"))
        .unwrap();
}

fn setup(s: &mut Store) {
    populate(s);
    declare(s, "splunk", source());
    declare(s, "slack", slack());
}

#[test]
fn v37_keeps_every_row_and_never_turns_an_alert_into_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    reply(&mut s, "unrelated");
    results::push(
        &mut s,
        "splunk",
        vec![json!({
           "id":"splunk:fired:test","kind":"alert.fired","scope":SCOPE,"subject":SUBJECT,
           "occurred_at":"2026-12-15T11:18:00Z","fields":{"severity":"high","query":QUERY}
        })],
        t("11:18"),
    );
    s.connection()
        .execute_batch(wire_migration::UNDO_V38)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 37);
    let old_schema = schema(s.connection());
    let old = tables(s.connection())
        .into_iter()
        .map(|name| {
            let cols = columns(s.connection(), &name, "main");
            let before = rows(s.connection(), &name, &cols);
            (name, cols, before)
        })
        .collect::<Vec<_>>();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(schema(s.connection()), schema(blank().connection()));
    assert_eq!(count(&s, "incident_searches"), 0);
    for (name, cols, before) in old {
        assert_eq!(rows(s.connection(), &name, &cols), before, "{name}");
    }
    s.connection()
        .execute_batch(wire_migration::UNDO_V38)
        .unwrap();
    assert_eq!(schema(s.connection()), old_schema);
}
