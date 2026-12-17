use super::super::results::push;
use super::*;
use crate::store::{IntakeEvent, ReviewId, TriageWrite};
use armageddon_proto::local_api::agents::settings::PutAgentSettings;
use armageddon_proto::local_api::proposals::AgentRole;

const MR: &str = "gitlab:mr:pay/api!118";
const KIND: &str = "change.review_requested";

fn support() -> Value {
    let mut h = declaration();
    h["event_kinds"] = json!([KIND, "change.updated", "change.commented"]);
    h
}
fn setup(s: &mut Store) {
    declare(s, support());
    add(s);
    s.begin_intake().unwrap();
}
fn connected() -> Store {
    let mut s = world();
    setup(&mut s);
    s
}
fn event(id: &str, at: &str) -> Value {
    json!({"id":format!("gitlab:note:{id}"),"kind":KIND,"subject":MR,"scope":"c",
    "occurred_at":format!("2026-12-15T{at}:00Z"),"actor":{"id":"sam","name":"Sam"}})
}
fn report(s: &mut Store, items: Vec<Value>) {
    push(s, "gitlab", items, t("11:31"));
}
fn record(s: &Store) -> TriageWrite {
    TriageWrite {
        at: t("11:32").into(),
        through: crate::store::events::last_change(s.connection()).unwrap(),
        events: Vec::new(),
        record: "opaque model verdict: Review".into(),
    }
}
fn rule(e: &IntakeEvent) -> bool {
    e.event.event.kind.as_str() == KIND
}
fn commit(s: &mut Store) -> Vec<ReviewId> {
    s.record_triage_with_reviews(&record(s), rule).unwrap()
}
fn reviewer(s: &mut Store, n: u32) {
    let mut settings = s.agent_settings().unwrap();
    settings
        .roles
        .iter_mut()
        .find(|r| r.role == AgentRole::Reviewer)
        .unwrap()
        .at_once = n;
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
}
#[test]
fn only_the_committed_range_runs_the_rule_and_a_rollback_retries_it_whole() {
    let mut s = connected();
    let start = s.intake_cursor().unwrap();
    report(&mut s, vec![event("a", "11:21")]);
    let w = record(&s);
    let mut unrelated = event("b", "11:22");
    unrelated["kind"] = json!("change.updated");
    report(&mut s, vec![unrelated, event("c", "11:23")]);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE UPDATE ON agent_intake
        BEGIN SELECT RAISE(ABORT,'cursor failed');END;",
        )
        .unwrap();
    assert!(s.record_triage_with_reviews(&w, rule).is_err());
    assert_eq!(s.intake_cursor().unwrap(), start);
    assert_eq!(count(&s, "triage_records"), 0);
    s.connection().execute_batch("DROP TRIGGER fail").unwrap();
    let seen = std::cell::RefCell::new(Vec::new());
    let inspect = |e: &IntakeEvent| {
        seen.borrow_mut().push(e.seq);
        rule(e)
    };
    // A newer same-MR trigger already superseded the first.
    assert!(
        s.record_triage_with_reviews(&w, inspect)
            .unwrap()
            .is_empty()
    );
    assert_eq!(*seen.borrow(), [w.through]);
    assert!(s.record_triage_with_reviews(&w, inspect).is_err());
    assert_eq!(
        s.record_triage_with_reviews(&record(&s), inspect)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(*seen.borrow(), [w.through, w.through + 1, w.through + 2]);
    assert_eq!(count(&s, "requests"), 0);
    assert_eq!(count(&s, "agent_sessions"), 0);
}
#[test]
fn grants_are_prospective_and_a_model_opinion_cannot_trigger_a_review() {
    let mut s = world();
    declare(&mut s, support());
    s.begin_intake().unwrap();
    let mut prior = event("a", "11:19");
    report(&mut s, vec![prior.clone()]);
    add(&mut s);
    report(&mut s, vec![prior.clone()]);
    assert!(commit(&mut s).is_empty());
    prior["text"] = json!("edited");
    report(&mut s, vec![prior, event("backfill", "11:17")]);
    assert!(commit(&mut s).is_empty());
    reviewer(&mut s, 0);
    let off = event("off", "11:20");
    report(&mut s, vec![off.clone()]);
    reviewer(&mut s, 2);
    report(&mut s, vec![off]);
    assert!(commit(&mut s).is_empty());
    report(&mut s, vec![event("denied", "11:21")]);
    assert!(
        s.record_triage_with_reviews(&record(&s), |_| false)
            .unwrap()
            .is_empty()
    );
    let mut opinion = event("opinion", "11:22");
    opinion["kind"] = json!("change.commented");
    let mut other = event("wrong-project", "11:23");
    other["subject"] = json!("gitlab:mr:pay/api2!118");
    let mut deleted = event("deleted", "11:24");
    deleted["deleted"] = json!(true);
    let mut own = event("me", "11:25");
    own["actor"]["is_me"] = json!(true);
    let mut scope = event("scope", "11:26");
    scope["scope"] = json!("missing");
    report(
        &mut s,
        vec![
            opinion,
            other,
            deleted,
            own,
            scope,
            event("answered", "11:24"),
        ],
    );
    assert!(
        s.record_triage_with_reviews(&record(&s), |_| true)
            .unwrap()
            .is_empty()
    );
    report(&mut s, vec![event("eligible", "11:27")]);
    assert_eq!(commit(&mut s).len(), 1);
}
#[test]
fn v31_migration_preserves_projects_without_adopting_previous_triggers() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("private.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    report(&mut s, vec![event("old", "11:20")]);
    let view = read(&s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V32)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(read(&s), view);
    assert!(commit(&mut s).is_empty());
    report(&mut s, vec![event("backfill", "11:16")]);
    assert!(commit(&mut s).is_empty());
    report(&mut s, vec![event("fresh", "11:21")]);
    assert_eq!(commit(&mut s).len(), 1);
}

use crate::store::{Recorded, RequestState, ResultCheck, ReviewStep};
use armageddon_proto::{ErrorCode, ErrorDetail, RequestOutcome};

const A: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
const B: &str = "b52d0f3a1c7e4d2f8b6a9c0e1d3f5a7b9c2e4f60";

fn start(s: &mut Store) -> ReviewId {
    report(s, vec![event("sam", "11:22")]);
    let ids = commit(s);
    assert_eq!(ids.len(), 1);
    assert_eq!(s.review_work(None, 50).unwrap(), ids);
    ids[0]
}
fn step(s: &mut Store, id: ReviewId) -> ReviewStep {
    s.advance_review(id, t("11:34"), t("11:50"), 64).unwrap()
}
fn dispatch(s: &mut Store, id: ReviewId, kind: &str) -> NewRequest {
    let ReviewStep::Dispatch(q) = step(s, id) else {
        panic!("expected {kind} dispatch")
    };
    assert_eq!(q.kind.as_str(), kind);
    assert_eq!(q.bridge, bridge("gitlab"));
    assert_eq!(json!(q.params), json!({"ref":MR}));
    let row = s.request(&q.id).unwrap().unwrap();
    assert_eq!(row.state, RequestState::Created);
    assert_eq!(row.params, q.params);
    assert!(s.review_request_current(id, &q.id, t("11:35")).unwrap());
    assert!(!s.review_request_current(id, &q.id, t("11:50")).unwrap());
    assert!(s.review_work(None, 50).unwrap().is_empty());
    assert_eq!(
        step(s, id),
        ReviewStep::Waiting {
            request: q.id.clone(),
            deadline: q.deadline
        }
    );
    q
}
fn answer(s: &mut Store, q: &NewRequest, result: Value) -> Recorded {
    let o: RequestOutcome = serde_json::from_value(json!({
        "request_id":q.id,"status":"completed","at":"2026-12-15T11:35:00Z",
        "result":result}))
    .unwrap();
    s.record_outcome(&q.bridge, &o, &ResultCheck::Valid, t("11:35"))
        .unwrap()
}
fn object() -> Value {
    json!({"ref":MR,"fields":{"state":"opened","head_sha":A}})
}
fn patch() -> Value {
    json!({"base_sha":B,"head_sha":A,"files":[]})
}
#[test]
fn a_headless_trigger_restarts_at_each_phase_without_reissuing_either_request() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("review.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    report(&mut s, vec![event("sam", "11:22")]);
    let before = dump(&s);
    let id = commit(&mut s)[0];
    assert_eq!(
        id.sequence(),
        s.intake_cursor().unwrap().unwrap().unsigned_abs()
    );
    assert_eq!(
        s.advance_review(id, t("11:33"), t("11:50"), 0).unwrap(),
        ReviewStep::Busy
    );
    assert_eq!(count(&s, "requests"), 0);
    let q = dispatch(&mut s, id, "object");
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(
        step(&mut s, id),
        ReviewStep::Waiting {
            request: q.id.clone(),
            deadline: q.deadline
        }
    );
    s.request_sent(&q.id, t("11:34")).unwrap();
    assert!(!s.review_request_current(id, &q.id, t("11:35")).unwrap());
    assert_eq!(answer(&mut s, &q, object()), Recorded::Stored);
    assert_eq!(answer(&mut s, &q, object()), Recorded::Duplicate);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.review_work(None, 1).unwrap(), [id]);
    let diff = dispatch(&mut s, id, "change.diff");
    assert_ne!(q.id, diff.id);
    assert!(!s.review_request_current(id, &q.id, t("11:35")).unwrap());
    assert_eq!(answer(&mut s, &diff, patch()), Recorded::Stored);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let ReviewStep::Ready(e) = step(&mut s, id) else {
        panic!("expected paired evidence")
    };
    assert_eq!(e.id, id);
    assert_eq!(e.bridge, q.bridge);
    assert_eq!(e.change.as_str(), MR);
    assert_eq!(e.head.as_str(), A);
    assert_eq!(e.mapping, read(&s).projects[0].id);
    assert_eq!(e.trigger.event.event.id.as_str(), "gitlab:note:sam");
    assert_eq!(e.object.call.request_id, q.id);
    assert_eq!(e.object.outcome.request_id, q.id);
    assert_eq!(e.diff.call.request_id, diff.id);
    assert_eq!(e.diff.outcome.request_id, diff.id);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.ready_reviews(None, 50).unwrap(), [id]);
    assert!(s.review_work(None, 50).unwrap().is_empty());
    assert_eq!(step(&mut s, id), ReviewStep::Ready(e));
    assert_eq!(count(&s, "requests"), 2);
    assert_eq!(count(&s, "agent_sessions"), 0);
    assert_eq!(before, dump(&s));
}
#[test]
fn first_failure_or_expiry_survives_a_late_success_and_restart() {
    for expired in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("late.db");
        let mut s = Store::open(&path).unwrap();
        populate(&mut s);
        setup(&mut s);
        let id = start(&mut s);
        let q = dispatch(&mut s, id, "object");
        let expected = if expired {
            assert_eq!(
                s.expire_requests(t("11:50")).unwrap(),
                std::slice::from_ref(&q.id)
            );
            ReviewStep::Expired
        } else {
            s.request_failed(
                &q.id,
                &ErrorDetail::new(ErrorCode::Unavailable, "failed"),
                t("11:35"),
            )
            .unwrap();
            ReviewStep::Failed
        };
        assert_eq!(answer(&mut s, &q, object()), Recorded::Stored);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(
            s.request(&q.id).unwrap().unwrap().state,
            RequestState::Completed
        );
        assert_eq!(step(&mut s, id), expected);
        assert!(s.review_work(None, 50).unwrap().is_empty());
        assert_eq!(count(&s, "requests"), 1);
    }
}
