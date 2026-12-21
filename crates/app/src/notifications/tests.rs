//! Focused unit tests for notification wording and privacy invariants.

use super::*;
use crate::api::fake::Goldens;
use armageddon_proto::local_api::{Notice, wire::Push};
use serde_json::{Value, json};

fn notice(n: usize) -> Notice {
    let p: Push =
        serde_json::from_slice(&Goldens::repo().unwrap().pushes("notifications")[n]).unwrap();
    serde_json::from_value(p.data).unwrap()
}

fn data(n: usize) -> Value {
    serde_json::to_value(notice(n)).unwrap()
}

#[test]
fn words_leave_inputs_and_secrets_out_of_both_surfaces() {
    let mut question = data(0);
    question["ask"]["what"] = json!({"ask":"question","question":"private"});
    let mut command = data(0);
    command["ask"]["what"]["call"] = json!({"call":"bash","command":"private"});
    let mut reply = data(3);
    reply["proposal"]["place"]["label"] = json!("#private\nApprove");
    reply["proposal"]["what"]["gist"] = json!({"text":"private"});
    for (payload, title) in [
        (question, "An agent has a question"),
        (command, "Permission needed"),
        (reply, "Reply posted"),
    ] {
        let words = words::words(&serde_json::from_value(payload).unwrap(), &[]);
        assert_eq!(words.title, title);
        assert_eq!(words.line, title);
        assert!(!words.body.contains("private"));
    }
    let words = words::words(&notice(3), &[]);
    assert_eq!(words.line, "Reply posted in #team-payments");
    assert_eq!(words.title, "Reply posted");
    assert!(!words.body.contains("#team-payments"));
}

#[test]
fn unknown_third_party_bridge_uses_hello_display_name_in_notifications() {
    let linear: armageddon_proto::local_api::Bridge = serde_json::from_value(json!({
        "id": "linear-work",
        "name": "linear-work",
        "mode": { "mode": "url", "base_url": "http://127.0.0.1:9999" },
        "enabled": true,
        "registered_at": "2026-12-15T09:00:00Z",
        "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
        "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
        "hello": {
            "at": "2026-12-15T09:00:00Z",
            "protocol": "1.0",
            "name": "linear-bridge",
            "version": "1.0.0",
            "display_name": "Linear",
            "icon": "layers",
            "system": "linear",
            "capabilities": ["read"],
            "scopes": [],
            "event_kinds": [],
            "action_kinds": [],
            "request_kinds": [],
            "has_settings": false
        }
    }))
    .unwrap();
    let mut ask = data(0);
    ask["ask"]["what"]["call"] = json!({
        "call": "bridge",
        "bridge": "linear-work",
        "kind": "search",
        "params": "{}",
        "why": { "text": "check", "chars": 5 }
    });
    let w = words::words(&serde_json::from_value(ask).unwrap(), &[linear]);
    assert_eq!(w.title, "Allow a Linear search?");
    assert!(!w.body.contains("linear-work"));
}
