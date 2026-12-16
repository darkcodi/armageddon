//! The stored body: JCS of the whole `POST /v1/actions` body, made once, hashing to what was
//! approved, sent as stored, and byte-identical after the store is closed and opened again.

use armageddon_proto::{ActionRequest, jcs};

use super::*;
use crate::effects::Effect;

fn body_of(store: &Store, key: &str) -> Vec<u8> {
    store
        .connection()
        .query_row(
            "SELECT body FROM actions WHERE idempotency_key = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn the_body_is_jcs_hashes_to_the_approval_and_survives_a_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let id = reply(&mut store, "bytes");
    let params = approve_params(&store, &id);
    let approved = store.approve(&params, t("11:24")).unwrap();
    let Effect::Post {
        key, body, bridge, ..
    } = approved.effects[0].clone()
    else {
        panic!("no Post")
    };
    assert_eq!(bridge.as_str(), "slack");
    assert_eq!(
        body,
        body_of(&store, key.as_str()),
        "the Post carries the stored bytes"
    );
    drop(store);

    let text = std::str::from_utf8(&body).unwrap();
    let value: Value = serde_json::from_str(text).unwrap();
    assert_eq!(jcs::to_string(&value).unwrap(), text, "the body is JCS");
    let request: ActionRequest = serde_json::from_value(value).unwrap();
    assert_eq!(request.idempotency_key, key);
    assert_eq!(
        request.payload_hash().unwrap(),
        params.payload_hash,
        "it hashes to the approval's hash"
    );
    let context = request.context.unwrap();
    assert_eq!(context.proposal_id.unwrap().as_str(), id.as_str());
    assert_eq!(context.revision, Some(1));
    assert_eq!(context.approved_at.unwrap().as_jiff(), t("11:24"));
    assert_eq!(
        request.deadline.as_jiff(),
        t("11:39"),
        "approval plus 15 minutes"
    );
    assert_eq!(
        serde_json::to_value(&request.preconditions).unwrap(),
        json!({"exists": true, "not_replied_since": "2026-12-15T09:21:00Z"}),
        "SPEC §21.3's preconditions"
    );

    let store = Store::open(&path).unwrap();
    assert_eq!(
        body_of(&store, key.as_str()),
        body,
        "byte-identical after reopening"
    );
}
