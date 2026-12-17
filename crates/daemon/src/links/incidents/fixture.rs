#![allow(clippy::unwrap_used)]
use crate::changes::Changes;
use armageddon_core::store::{Mode, Registration, Store};
use armageddon_proto::BridgeId;
use serde_json::json;

pub(crate) fn time(minute: u8) -> jiff::Timestamp {
    format!("2026-12-15T11:{minute:02}:00Z").parse().unwrap()
}

pub(crate) fn fixture() -> Store {
    let mut s = Store::open_in_memory().unwrap();
    let id: BridgeId = "splunk".try_into().unwrap();
    let url = "http://127.0.0.1:43210";
    s.insert_bridge(&Registration {
        id: id.clone(),
        name: "Ops".into(),
        enabled: true,
        removing: false,
        created_at: time(0).into(),
        mode: Mode::Url(url.parse().unwrap()),
    })
    .unwrap();
    let hello = serde_json::from_value(json!({
        "protocol":"1.0","system":"splunk","state":"ok","base_url":url,
        "bridge":{"name":"Private","version":"1"},
        "scopes":[{"id":"saved:checkout","label":"Checkout","kind":"search","interval_seconds":300}],
        "event_kinds":["alert.fired","query.threshold_breached","alert.resolved"],
        "action_kinds":[],"request_kinds":[{"kind":"search"}]
    })).unwrap();
    s.set_hello(&id, &hello, time(0)).unwrap();
    s.enable_incident_intake();
    s.begin_intake().unwrap();
    s
}

pub(crate) fn push(s: &mut Store, n: usize, kind: &str) -> i64 {
    let id = "splunk".try_into().unwrap();
    let events: Vec<_> = (0..n)
        .map(|i| {
            serde_json::from_value(json!({
        "id":format!("splunk:fired:{i}"),"kind":kind,"subject":format!("splunk:search:ops/{i}"),
        "scope":"saved:checkout","scan_id":"checkout","occurred_at":time(2),
        "fields":{"severity":"high","value":910,"threshold":800}
    })).unwrap()
        })
        .collect();
    s.ingest_events_with_changes(&id, &events, time(5))
        .unwrap()
        .through
        .unwrap()
}

pub(crate) fn scan(s: &mut Store, changes: &Changes, n: usize) {
    let id = "splunk".try_into().unwrap();
    let report = serde_json::from_value(json!({
        "scan_id":"checkout","scope":"saved:checkout","status":"partial",
        "error":{"code":"unavailable","message":"Limited"},"events":n,
        "started_at":time(5),"finished_at":time(6),"window":{"from":time(0),"to":time(6)}
    }))
    .unwrap();
    let receipt = s.ingest_scans(&id, &[report], time(6)).unwrap();
    assert!(receipt.response.rejected.is_empty());
    changes.scanned(&id, &receipt);
}
