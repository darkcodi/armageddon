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
