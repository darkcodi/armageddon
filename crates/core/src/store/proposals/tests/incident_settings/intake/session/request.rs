use super::*;
use crate::store::{IncidentConsent, IncidentResolution};
use armageddon_proto::RequestId;

fn accepted(s: &mut Store) -> (IncidentClaim, String, SessionRecord, NewAsk) {
    let (c, run, r, a) = configured(s);
    s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    s.answer_incident_at(
        &a.id,
        &Answer::Permission(PermissionChoice::AllowOnce),
        at("11:27"),
        &r,
        at("11:27"),
    )
    .unwrap();
    (c, run, r, a)
}
fn read(s: &mut Store, c: &IncidentClaim, run: &str, a: &NewAsk) -> RequestId {
    s.reserve_incident(c, run, Some(&a.id), &a.key, at("11:27"), |g| {
        assert!(matches!(&g.consent, IncidentConsent::You(row) if row.id==a.id));
        assert_eq!(g.key, a.key);
        assert_eq!(g.window.from(), at("11:19"));
        assert_eq!(g.call.deadline, at("11:30"));
        assert_eq!(g.call.params["limit"], 50);
        Some(g.call.request_id.clone())
    })
    .unwrap()
    .unwrap()
}
#[test]
fn v40_only_one_reservation_and_four_same_id_attempts_even_after_a_lost_ack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incident.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, _, a) = accepted(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V41)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 40);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert_eq!(count(&s, "requests"), 0);
    let id = read(&mut s, &c, &run, &a);
    for _ in 0..4 {
        assert!(
            s.incident_request_current(&c.session, &id, at("11:28"), |_| true)
                .unwrap()
        );
        assert!(
            s.attempt_incident_request(&c.session, &id, at("11:28"), |_| true)
                .unwrap()
        );
    }
    assert!(
        !s.attempt_incident_request(&c.session, &id, at("11:28"), |_| true)
            .unwrap()
    );
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:28")).unwrap(),
        IncidentResolution::Pending
    ));
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert!(
        s.reserve_incident::<()>(&c, &run, Some(&a.id), &a.key, at("11:28"), |_| panic!())
            .unwrap()
            .is_none()
    );
    assert!(
        !s.incident_request_current(&c.session, &id, at("11:28"), |_| true)
            .unwrap()
    );
    assert_eq!(count(&s, "requests"), 1);
}

use crate::store::{Recorded, ResultCheck};
use armageddon_proto::{RequestOutcome, requests::RequestStatus};

fn sent(s: &mut Store) -> (IncidentClaim, RequestId) {
    let (c, run, _, a) = accepted(s);
    let id = read(s, &c, &run, &a);
    assert!(
        s.attempt_incident_request(&c.session, &id, at("11:27"), |_| true)
            .unwrap()
    );
    (c, id)
}
fn outcome(id: &RequestId, events: u32) -> RequestOutcome {
    RequestOutcome {
        request_id: id.clone(),
        at: at("11:28"),
        status: RequestStatus::Completed,
        events,
        result: None,
        error: None,
    }
}
fn complete(s: &mut Store, id: &RequestId, events: u32) {
    let (result, changes) = s
        .record_outcome_with_changes(
            &bridge("splunk"),
            &outcome(id, events),
            &ResultCheck::None,
            t("11:29"),
        )
        .unwrap();
    assert_eq!(result, Recorded::Stored);
    assert!(changes.answers.is_empty());
    assert_eq!(changes.ids, [id.clone()]);
}
fn hit(id: &RequestId, minute: &str) -> Value {
    json!({"id":format!("splunk:sample:{minute}"),"kind":"query.result","subject":SUBJECT,"scope":SCOPE,"request_id":id,"occurred_at":t(minute),
    "fields":{"metric":"Checkout p95","unit":"ms","value":433,"span_seconds":60}})
}
fn deliver(s: &mut Store, events: Vec<Value>) {
    results::push(s, "splunk", events, t("11:28"));
}

#[test]
fn the_first_receipt_freezes_the_exact_hits_and_echo_without_moving_the_deadline() {
    let mut s = ready();
    let (c, id) = sent(&mut s);
    let mut echo = alert("a", "11:21");
    echo["request_id"] = json!(&id);
    echo["observed_at"] = json!(t("11:28"));
    let row = hit(&id, "11:22");
    deliver(&mut s, vec![echo, row.clone(), row]);
    assert!(s.incident_evidence(&c.key, t("11:28")).unwrap().is_some());
    complete(&mut s, &id, 2);
    assert!(
        !s.incident_request_current(&c.session, &id, at("11:29"), |_| true)
            .unwrap()
    );
    assert_eq!(
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 2),
            &ResultCheck::None,
            t("11:30")
        )
        .unwrap(),
        Recorded::Duplicate
    );
    assert_eq!(
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 0),
            &ResultCheck::None,
            t("11:30")
        )
        .unwrap(),
        Recorded::Conflict
    );
    let mut late = hit(&id, "11:22");
    late["fields"]["value"] = json!(444);
    results::push(
        &mut s,
        "splunk",
        vec![alert("a", "11:21"), late, hit(&id, "11:23")],
        t("11:31"),
    );
    let IncidentResolution::Ready(receipt) =
        s.incident_resolution(&c.session, &id, at("11:31")).unwrap()
    else {
        panic!("lost first receipt")
    };
    assert_eq!(receipt.hits.len(), 2);
    assert_eq!(receipt.grant.started_at, at("11:27"));
    assert_eq!(receipt.received_at, at("11:29"));
    assert_eq!(receipt.outcome, outcome(&id, 2));
    assert!(receipt.grant.evidence.trigger.event.request_id.is_none());
    assert!(
        receipt
            .hits
            .iter()
            .all(|h| h.event.request_id.as_ref() == Some(&id))
    );
    assert!(receipt.hits.iter().any(|h| h.event.fields.get("value")
        == Some(&armageddon_proto::events::FieldValue::Number(433.into()))));
    assert_eq!(count(&s, "proposals"), 0);
}
#[test]
fn failed_delivery_beats_a_late_success_even_when_the_public_queue_accepts_it() {
    let mut s = ready();
    let (c, id) = sent(&mut s);
    s.request_failed(
        &id,
        &armageddon_proto::ErrorDetail::new(armageddon_proto::ErrorCode::Unavailable, "failed"),
        t("11:28"),
    )
    .unwrap();
    complete(&mut s, &id, 0);
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
        IncidentResolution::Failed
    ));
}
