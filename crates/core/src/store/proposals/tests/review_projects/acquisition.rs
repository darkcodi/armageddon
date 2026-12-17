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
