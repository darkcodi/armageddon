//! Requests and their outcomes (SPEC §9.6, §13): states, deadlines, the final outcome, and the
//! events a request brought.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::store::{NewRequest, Recorded, RequestState, ResultCheck, Store};
use armageddon_proto::{
    ErrorCode, ErrorDetail, PerItem, RequestId, RequestOutcome, vocab::RequestKind,
};
use common::*;
use serde_json::{Value, json};

fn id(n: u32) -> RequestId {
    RequestId::try_from(format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")).unwrap()
}

fn new(store: &mut Store, n: u32, bridge_id: &str, deadline: &str) -> RequestId {
    let request = NewRequest {
        id: id(n),
        bridge: bridge(bridge_id),
        kind: RequestKind::try_from("object").unwrap(),
        params: json!({"ref": "jira:issue:PAY-1"})
            .as_object()
            .unwrap()
            .clone(),
        deadline: at(deadline),
    };
    store.new_request(&request, now("10:00")).unwrap();
    request.id
}

fn outcome(n: u32, value: Value) -> RequestOutcome {
    let mut outcome =
        json!({"request_id": id(n), "status": "completed", "at": "2026-12-15T10:05:00Z"});
    if let (Value::Object(o), Value::Object(extra)) = (&mut outcome, value) {
        o.extend(extra);
    }
    serde_json::from_value(outcome).unwrap()
}

fn record(
    store: &mut Store,
    bridge_id: &str,
    outcome: &RequestOutcome,
    check: ResultCheck,
) -> Recorded {
    store
        .record_outcome(&bridge(bridge_id), outcome, &check, now("10:06"))
        .unwrap()
}

#[test]
fn a_request_goes_from_created_to_sent_to_its_outcome() {
    let mut store = Store::open_in_memory().unwrap();
    let r = new(&mut store, 1, "jira", "10:15");
    let stored = store.request(&r).unwrap().unwrap();
    assert_eq!(stored.state, RequestState::Created);
    assert_eq!(stored.kind.as_str(), "object");
    assert_eq!(stored.params["ref"], "jira:issue:PAY-1");
    assert_eq!(stored.deadline, at("10:15"));
    assert_eq!((stored.sent_at, stored.outcome.clone()), (None, None));

    store.request_sent(&r, now("10:01")).unwrap();
    assert_eq!(
        store.request(&r).unwrap().unwrap().state,
        RequestState::Sent
    );
    assert_eq!(store.open_requests(&bridge("jira")).unwrap(), 1);

    let result = json!({"ref": "jira:issue:PAY-1", "title": "Pay", "fields": {}});
    let o = outcome(1, json!({"events": 2, "result": result}));
    assert_eq!(
        record(&mut store, "jira", &o, ResultCheck::Valid),
        Recorded::Stored
    );
    let stored = store.request(&r).unwrap().unwrap();
    assert_eq!(stored.state, RequestState::Completed);
    assert_eq!(stored.finished_at, Some(at("10:06")));
    let kept = stored.outcome.unwrap();
    assert_eq!((kept.events, kept.at), (2, at("10:05")));
    assert_eq!(kept.result, Some(result));
    assert_eq!(kept.invalid_result, None);
    assert_eq!(store.open_requests(&bridge("jira")).unwrap(), 0);
}

#[test]
fn an_outcome_is_final_the_same_again_is_a_duplicate_another_a_conflict() {
    let mut store = Store::open_in_memory().unwrap();
    new(&mut store, 1, "jira", "10:15");
    let o = outcome(1, json!({"events": 3}));
    assert_eq!(
        record(&mut store, "jira", &o, ResultCheck::None),
        Recorded::Stored
    );
    let before = store.request(&id(1)).unwrap();
    // The same outcome, its keys in another order and spaced otherwise, is the same in JCS.
    let again: RequestOutcome = serde_json::from_str(&format!(
        r#"{{ "events": 3, "at": "2026-12-15T10:05:00Z", "status": "completed", "request_id": "{}" }}"#,
        id(1)
    ))
    .unwrap();
    assert_eq!(
        record(&mut store, "jira", &again, ResultCheck::None),
        Recorded::Duplicate
    );
    let other = outcome(1, json!({"events": 4}));
    assert_eq!(
        record(&mut store, "jira", &other, ResultCheck::None),
        Recorded::Conflict
    );
    let failed = outcome(
        1,
        json!({"status": "failed", "error": {"code": "internal", "message": "x"}}),
    );
    assert_eq!(
        record(&mut store, "jira", &failed, ResultCheck::None),
        Recorded::Conflict
    );
    assert_eq!(store.request(&id(1)).unwrap(), before);
}

#[test]
fn an_unknown_id_or_another_bridge_s_request_is_unknown() {
    let mut store = Store::open_in_memory().unwrap();
    new(&mut store, 1, "jira", "10:15");
    let o = outcome(1, json!({}));
    assert_eq!(
        record(&mut store, "slack", &o, ResultCheck::None),
        Recorded::Unknown
    );
    assert_eq!(
        record(
            &mut store,
            "jira",
            &outcome(2, json!({})),
            ResultCheck::None
        ),
        Recorded::Unknown
    );
    assert_eq!(
        store.request(&id(1)).unwrap().unwrap().state,
        RequestState::Created
    );
}

#[test]
fn deadlines_expire_open_requests_and_a_late_outcome_still_decides_the_state() {
    let mut store = Store::open_in_memory().unwrap();
    let early = new(&mut store, 1, "jira", "10:10");
    let sent = new(&mut store, 2, "jira", "10:12");
    let later = new(&mut store, 3, "jira", "10:30");
    let done = new(&mut store, 4, "jira", "10:05");
    store.request_sent(&sent, now("10:01")).unwrap();
    record(
        &mut store,
        "jira",
        &outcome(4, json!({})),
        ResultCheck::None,
    );
    assert_eq!(store.next_deadline().unwrap(), Some(at("10:10")));

    assert_eq!(
        store.expire_requests(now("10:09")).unwrap(),
        Vec::<RequestId>::new()
    );
    let mut expired = store.expire_requests(now("10:12")).unwrap();
    expired.sort();
    assert_eq!(expired, [early.clone(), sent.clone()]);
    assert_eq!(
        store.request(&sent).unwrap().unwrap().state,
        RequestState::Expired
    );
    assert_eq!(
        store.request(&later).unwrap().unwrap().state,
        RequestState::Created
    );
    assert_eq!(
        store.request(&done).unwrap().unwrap().state,
        RequestState::Completed
    );
    assert_eq!(store.next_deadline().unwrap(), Some(at("10:30")));
    // Expired once: a second sweep finds nothing more.
    assert_eq!(
        store.expire_requests(now("10:13")).unwrap(),
        Vec::<RequestId>::new()
    );

    // The late outcome lands, and decides the state; it was late by its own time.
    let late = outcome(
        2,
        json!({"status": "failed", "at": "2026-12-15T10:20:00Z",
        "error": {"code": "unavailable", "message": "Jira is down"}}),
    );
    assert_eq!(
        record(&mut store, "jira", &late, ResultCheck::None),
        Recorded::Stored
    );
    let stored = store.request(&sent).unwrap().unwrap();
    assert_eq!(stored.state, RequestState::Failed);
    assert_eq!(stored.error.unwrap().message, "Jira is down");
    assert!(stored.outcome.unwrap().at > stored.deadline);
}

#[test]
fn a_failed_delivery_keeps_its_error_until_an_outcome_replaces_it() {
    let mut store = Store::open_in_memory().unwrap();
    let r = new(&mut store, 1, "jira", "10:15");
    let error = ErrorDetail::new(ErrorCode::Unavailable, "the bridge didn't answer");
    store.request_failed(&r, &error, now("10:02")).unwrap();
    let stored = store.request(&r).unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.error),
        (RequestState::Failed, Some(error.clone()))
    );
    // A failed request isn't expired by the sweep.
    assert_eq!(
        store.expire_requests(now("10:20")).unwrap(),
        Vec::<RequestId>::new()
    );
    // Its outcome comes after all: completed, and the delivery error goes.
    record(
        &mut store,
        "jira",
        &outcome(1, json!({})),
        ResultCheck::None,
    );
    let stored = store.request(&r).unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.error),
        (RequestState::Completed, None)
    );
}

#[test]
fn a_result_that_fails_its_check_is_kept_but_never_given_as_valid() {
    let mut store = Store::open_in_memory().unwrap();
    let r = new(&mut store, 1, "jira", "10:15");
    let o = outcome(1, json!({"result": {"title": 3}}));
    let check = ResultCheck::Invalid("result.ref: missing field `ref`".into());
    assert_eq!(record(&mut store, "jira", &o, check), Recorded::Stored);
    let kept = store.request(&r).unwrap().unwrap().outcome.unwrap();
    assert_eq!(kept.result, None);
    assert_eq!(
        kept.invalid_result.as_deref(),
        Some("result.ref: missing field `ref`")
    );
    // The result itself is kept: store/tests.rs reads it back raw.
}

#[test]
fn a_request_s_events_are_found_by_its_id() {
    let mut store = Store::open_in_memory().unwrap();
    let r = new(&mut store, 1, "jira", "10:15");
    store
        .set_hello(&bridge("jira"), &hello(&[("c", None)]), now("09:00"))
        .unwrap();
    let mut events: Vec<PerItem<armageddon_proto::Event>> = Vec::new();
    for n in 0..3 {
        let mut e = message(n, "c", "10:01", "x");
        if n != 1 {
            e["request_id"] = json!(r);
        }
        events.push(serde_json::from_value(e).unwrap());
    }
    store
        .ingest_events(&bridge("jira"), &events, now("10:02"))
        .unwrap();
    let found: Vec<String> = store
        .request_events(&bridge("jira"), &r)
        .unwrap()
        .iter()
        .map(|e| e.event.id.as_str().to_owned())
        .collect();
    assert_eq!(found, ["slack:msg:C0123:0", "slack:msg:C0123:2"]);
    assert!(
        store
            .request_events(&bridge("other"), &r)
            .unwrap()
            .is_empty()
    );
    let kinds = store.request_kinds(&bridge("jira"), &[&r, &id(9)]).unwrap();
    assert_eq!(kinds.len(), 1);
    assert_eq!(kinds[&r].as_str(), "object");
}

#[test]
fn wire_public_requests_name_their_changes_without_agent_answers() {
    let mut store = Store::open_in_memory().unwrap();
    let r = new(&mut store, 1, "jira", "10:15");
    let changes = store
        .request_failed_with_changes(
            &r,
            &ErrorDetail::new(ErrorCode::Unavailable, "refused"),
            now("10:01"),
        )
        .unwrap();
    assert_eq!(changes.ids, std::slice::from_ref(&r));
    assert!(changes.answers.is_empty());
    let late = outcome(1, json!({"result":{"ref":"jira:issue:PAY-1"}}));
    let (recorded, changes) = store
        .record_outcome_with_changes(&bridge("jira"), &late, &ResultCheck::Valid, now("10:06"))
        .unwrap();
    assert_eq!(recorded, Recorded::Stored);
    assert_eq!(changes.ids, [r]);
    assert!(changes.answers.is_empty());
}
