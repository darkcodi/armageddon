//! What the store's tests share: a bridge, its hello, events and reports as JSON, and times.

// Each test file uses some of these.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use armageddon_core::store::Store;
use armageddon_proto::{BridgeId, Event, Hello, PerItem, ScanReport, Timestamp};
use serde_json::{Value, json};

pub fn bridge(id: &str) -> BridgeId {
    BridgeId::try_from(id).unwrap()
}

/// A moment on 2026-12-15 (or the 16th, for `+HH:MM`), from `HH:MM` or `HH:MM:SS`.
pub fn at(time: &str) -> Timestamp {
    let (day, time) = match time.strip_prefix('+') {
        Some(time) => ("2026-12-16", time),
        None => ("2026-12-15", time),
    };
    let time = if time.len() == 5 {
        format!("{time}:00")
    } else {
        time.to_owned()
    };
    Timestamp::parse(&format!("{day}T{time}Z")).unwrap()
}

pub fn now(time: &str) -> jiff::Timestamp {
    at(time).as_jiff()
}

/// A hello declaring `scopes`, each `(id, interval_seconds)`.
pub fn hello(scopes: &[(&str, Option<u32>)]) -> Hello {
    let scopes: Vec<Value> = scopes
        .iter()
        .map(|(id, interval)| {
            json!({"id": id, "label": id, "kind": "channel", "interval_seconds": interval})
        })
        .collect();
    serde_json::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Mock", "version": "0.1.0"},
        "base_url": "http://127.0.0.1:47900",
        "system": "slack",
        "state": "ok",
        "scopes": scopes,
        "event_kinds": ["message.channel", "message.mention"],
        "action_kinds": [{"kind": "test.echo", "label": "Test", "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}]
    }))
    .unwrap()
}

/// A message event as JSON: `n` makes its id, `scope` and `time` place it.
pub fn message(n: u32, scope: &str, time: &str, text: &str) -> Value {
    json!({
        "id": format!("slack:msg:C0123:{n}"),
        "kind": "message.channel",
        "occurred_at": at(time).to_string(),
        "scope": scope,
        "subject": format!("slack:msg:C0123:{n}"),
        "text": text
    })
}

pub fn item<T: serde::de::DeserializeOwned>(value: Value) -> PerItem<T> {
    serde_json::from_value(value).unwrap()
}

pub fn events(values: impl IntoIterator<Item = Value>) -> Vec<PerItem<Event>> {
    values.into_iter().map(item).collect()
}

/// A scan report as JSON.
pub fn report(scan_id: &str, scope: &str, from: &str, to: &str, status: &str) -> Value {
    let mut report = json!({
        "scan_id": scan_id,
        "scope": scope,
        "window": {"from": at(from).to_string(), "to": at(to).to_string()},
        "status": status,
        "events": 0,
        "started_at": at(to).to_string(),
        "finished_at": at(to).to_string()
    });
    if status != "complete" {
        report["error"] = json!({"code": "rate_limited", "message": "slow down"});
    }
    report
}

pub fn reports(values: impl IntoIterator<Item = Value>) -> Vec<PerItem<ScanReport>> {
    values.into_iter().map(item).collect()
}

pub fn store_with(bridge_id: &str, scopes: &[(&str, Option<u32>)], time: &str) -> Store {
    let mut store = Store::open_in_memory().unwrap();
    store
        .set_hello(&bridge(bridge_id), &hello(scopes), now(time))
        .unwrap();
    store
}
