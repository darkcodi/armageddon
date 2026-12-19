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
        decisions: Vec::new(),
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
    received(s, q, result, t("11:35"))
}
fn received(s: &mut Store, q: &NewRequest, result: Value, now: jiff::Timestamp) -> Recorded {
    let o: RequestOutcome = serde_json::from_value(json!({
        "request_id":q.id,"status":"completed","at":"2026-12-15T11:35:00Z",
        "result":result}))
    .unwrap();
    s.record_outcome(&q.bridge, &o, &ResultCheck::Valid, now)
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
    let ws = super::super::workstreams::new_ws(&mut s, "Review", &[MR], t("11:19"));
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
    assert_eq!(e.trigger.workstream.as_ref().unwrap().id, ws);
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

fn update(id: &str, at: &str, sha: &str) -> Value {
    let mut e = event(id, at);
    e["kind"] = json!("change.updated");
    e["fields"] = json!({"head_sha":sha});
    e
}
fn complete(s: &mut Store, id: ReviewId) {
    let q = dispatch(s, id, "object");
    answer(s, &q, object());
    let d = dispatch(s, id, "change.diff");
    answer(s, &d, patch());
    assert!(matches!(step(s, id), ReviewStep::Ready(_)));
}

#[test]
fn the_newest_request_wins_ties_by_sequence_and_older_backfill_never_replaces_it() {
    let mut s = connected();
    let first = start(&mut s);
    let old = dispatch(&mut s, first, "object");
    report(&mut s, vec![event("sam", "11:22")]);
    assert!(
        s.review_request_current(first, &old.id, t("11:35"))
            .unwrap()
    );
    report(&mut s, vec![event("backfill", "11:21")]);
    assert!(commit(&mut s).is_empty());
    assert!(
        s.review_request_current(first, &old.id, t("11:35"))
            .unwrap()
    );
    report(&mut s, vec![event("second", "11:22")]);
    assert!(
        !s.review_request_current(first, &old.id, t("11:35"))
            .unwrap()
    );
    let second = commit(&mut s)[0];
    assert!(second > first);
    assert_eq!(
        s.advance_review(second, t("11:35"), t("11:43"), 1).unwrap(),
        ReviewStep::Busy
    );
    assert_eq!(answer(&mut s, &old, object()), Recorded::Stored);
    assert_eq!(step(&mut s, first), ReviewStep::Stale);
    assert_eq!(s.review_work(None, 10).unwrap(), [second]);
    dispatch(&mut s, second, "object");
}
#[test]
fn a_reply_or_event_change_during_capacity_cancels_the_exact_permit_permanently() {
    for case in 0..4 {
        let mut s = connected();
        report(&mut s, vec![update("previous", "11:20", A)]);
        let id = start(&mut s);
        let q = dispatch(&mut s, id, "object");
        let other = crate::ids::request_id(t("11:34")).unwrap();
        assert!(!s.review_request_current(id, &other, t("11:35")).unwrap());
        let mut e = event("sam", "11:22");
        match case {
            0 => {
                e = event("reply", "11:23");
                e["actor"]["is_me"] = json!(true);
                e["kind"] = json!("change.commented");
            }
            1 => e["text"] = json!("edit"),
            2 => e["subject"] = json!("gitlab:mr:pay/api!134"),
            _ => e["deleted"] = json!(true),
        }
        report(&mut s, vec![e.clone()]);
        assert!(!s.review_request_current(id, &q.id, t("11:35")).unwrap());
        if case == 0 {
            e["deleted"] = json!(true)
        } else {
            e = event("sam", "11:22")
        }
        report(&mut s, vec![e]);
        answer(&mut s, &q, object());
        assert_eq!(step(&mut s, id), ReviewStep::Stale);
        assert_eq!(count(&s, "requests"), 1);
    }
}
#[test]
fn later_head_metadata_or_ambiguity_is_final_even_after_ready() {
    for ready in [false, true] {
        let mut s = connected();
        report(&mut s, vec![update("known", "11:19", A)]);
        let id = start(&mut s);
        let q = dispatch(&mut s, id, "object");
        answer(&mut s, &q, object());
        let diff = dispatch(&mut s, id, "change.diff");
        report(&mut s, vec![update("older", "11:18", B)]);
        assert!(s.review_request_current(id, &diff.id, t("11:35")).unwrap());
        if ready {
            answer(&mut s, &diff, patch());
            assert!(matches!(step(&mut s, id), ReviewStep::Ready(_)));
        }
        let seq = record(&s).through;
        report(&mut s, vec![update("known", "11:19", B)]);
        assert_eq!(record(&s).through, seq);
        assert!(!s.review_request_current(id, &diff.id, t("11:35")).unwrap());
        report(&mut s, vec![update("back", "11:23", A)]);
        answer(&mut s, &diff, patch());
        assert_eq!(step(&mut s, id), ReviewStep::Stale);
        assert!(s.ready_reviews(None, 1).unwrap().is_empty());
    }
}

#[test]
fn mapping_sender_role_declaration_and_enablement_aba_never_revive_work() {
    for case in 0..7 {
        let mut s = connected();
        let id = start(&mut s);
        let q = dispatch(&mut s, id, "object");
        match case {
            0 => {
                let old = read(&s);
                write(&mut s, &disconnect(&old));
                add(&mut s);
            }
            1 => {
                let mut h = support();
                h["account"] = json!({"id":"other"});
                declare(&mut s, h);
                declare(&mut s, support());
                add(&mut s);
            }
            2 => {
                reviewer(&mut s, 0);
                reviewer(&mut s, 2);
            }
            3 => {
                declare(&mut s, declaration());
                declare(&mut s, support());
            }
            4 => {
                let mut h = support();
                h["scopes"] = json!([]);
                declare(&mut s, h);
                declare(&mut s, support());
            }
            5 => {
                let mut h = support();
                h["request_kinds"] = json!([{"kind":"test.ping"}]);
                declare(&mut s, h);
                declare(&mut s, support());
            }
            _ => {
                for enabled in [false, true] {
                    s.set_bridge_enabled(&q.bridge, enabled, t("11:18"))
                        .unwrap();
                }
            }
        }
        report(&mut s, vec![event("sam", "11:22")]);
        assert!(
            !s.review_request_current(id, &q.id, t("11:35")).unwrap(),
            "{case}"
        );
        assert_eq!(step(&mut s, id), ReviewStep::Stale);
        assert!(s.review_work(None, 50).unwrap().is_empty());
        report(&mut s, vec![event("next", "11:25")]);
        assert_eq!(commit(&mut s).len(), 1, "{case}");
    }
}

#[test]
fn even_ready_rechecks_both_reads_and_current_authority() {
    for case in 0..5 {
        let mut s = connected();
        let id = start(&mut s);
        complete(&mut s, id);
        let statement = match case {
            0 => "UPDATE events SET link_source=x'BB' WHERE id='gitlab:note:sam'",
            1 => "UPDATE requests SET params='{}' WHERE kind='object'",
            2 => "UPDATE requests SET result_valid=0,result_problem='bad' WHERE kind='change.diff'",
            3 => "UPDATE requests SET outcome_at=outcome_at+1 WHERE kind='object'",
            _ => "UPDATE review_intake SET mapping='obsolete'",
        };
        s.connection().execute_batch(statement).unwrap();
        assert!(matches!(
            step(&mut s, id),
            ReviewStep::Stale | ReviewStep::Failed
        ));
        assert!(s.ready_reviews(None, 10).unwrap().is_empty());
        assert_eq!(count(&s, "requests"), 2);
    }
}

#[test]
fn neither_the_cursor_nor_a_page_can_skip_an_omitted_trigger() {
    let mut s = connected();
    let first = s.intake_cursor().unwrap().unwrap();
    let rows = (1..=501)
        .map(|i| {
            let mut e = event(&format!("note-{i}"), "11:20");
            e["subject"] = json!(format!("gitlab:mr:pay/api!{i}"));
            e
        })
        .collect();
    report(&mut s, rows);
    let mut w = record(&s);
    assert!(s.record_triage_with_reviews(&w, rule).is_err());
    assert_eq!(s.intake_cursor().unwrap(), Some(first));
    assert!(s.review_work(None, 50).unwrap().is_empty());
    w.through = first + 500;
    let mut ids = s.record_triage_with_reviews(&w, rule).unwrap();
    ids.extend(commit(&mut s));
    assert_eq!(ids.len(), 501);
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(s.review_work(None, 0).unwrap().is_empty());
    let mut cursor = None;
    for expected in ids.chunks(50) {
        let page = s.review_work(cursor, u32::MAX).unwrap();
        assert_eq!(page, expected);
        cursor = page.last().copied();
    }
    assert!(s.review_work(cursor, 10).unwrap().is_empty());
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn a_rollback_and_two_writers_leave_only_one_dispatch_per_phase() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("race.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let id = start(&mut s);
    let mut second = Store::open(&path).unwrap();
    for (count_before, kind) in [(0, "object"), (1, "change.diff")] {
        s.connection()
            .execute_batch(
                "CREATE TEMP TRIGGER refuse_wait BEFORE UPDATE OF waiting ON review_intake
            BEGIN SELECT RAISE(ABORT,'not committed');END;",
            )
            .unwrap();
        assert!(s.advance_review(id, t("11:34"), t("11:50"), 64).is_err());
        assert_eq!(count(&s, "requests"), count_before);
        assert_eq!(s.review_work(None, 1).unwrap(), [id]);
        s.connection()
            .execute_batch("DROP TRIGGER refuse_wait")
            .unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (x, y) = std::thread::scope(|threads| {
            let other = threads.spawn(|| {
                barrier.wait();
                step(&mut second, id)
            });
            barrier.wait();
            let mine = step(&mut s, id);
            (mine, other.join().unwrap())
        });
        let (q, waiting) = match (x, y) {
            (ReviewStep::Dispatch(q), wait) | (wait, ReviewStep::Dispatch(q)) => (q, wait),
            _ => panic!("expected one dispatch"),
        };
        assert_eq!(q.kind.as_str(), kind);
        assert_eq!(
            waiting,
            ReviewStep::Waiting {
                request: q.id.clone(),
                deadline: q.deadline
            }
        );
        assert_eq!(count(&s, "requests"), count_before + 1);
        answer(
            &mut s,
            &q,
            if kind == "object" { object() } else { patch() },
        );
    }
    assert!(matches!(step(&mut s, id), ReviewStep::Ready(_)));
}

#[test]
fn only_the_exact_open_mr_and_a_bounded_matching_diff_can_be_used() {
    for case in 0..9 {
        let mut s = connected();
        let mut trigger = event("sam", "11:22");
        trigger["fields"] = json!({"head_sha":A});
        report(&mut s, vec![trigger]);
        let id = commit(&mut s)[0];
        let q = dispatch(&mut s, id, "object");
        let mut mr = object();
        let mut diff = patch();
        match case {
            0 => mr["ref"] = json!("gitlab:mr:pay/api!119"),
            1 => mr["fields"]["head_sha"] = json!(B),
            2 => mr["fields"]["state"] = json!("closed"),
            3 => mr["fields"] = json!({"state":"opened"}),
            4 => mr["fields"]["head_sha"] = json!("bad"),
            5 => mr["ignored"] = json!("x".repeat(65536)),
            6 => diff["head_sha"] = json!(B),
            7 => diff["files"] = json!([{}]),
            _ => diff["ignored"] = json!("y".repeat(65536)),
        }
        answer(&mut s, &q, mr);
        if case >= 6 {
            let d = dispatch(&mut s, id, "change.diff");
            answer(&mut s, &d, diff);
        }
        assert!(
            matches!(step(&mut s, id), ReviewStep::Failed | ReviewStep::Stale),
            "{case}"
        );
        assert!(s.ready_reviews(None, 1).unwrap().is_empty());
        assert!(s.review_work(None, 1).unwrap().is_empty());
        assert_eq!(count(&s, "requests"), if case >= 6 { 2 } else { 1 });
    }
}

#[test]
fn a_changed_trigger_moves_out_of_the_range_without_skipping_its_neighbors() {
    let mut s = connected();
    report(&mut s, vec![event("a", "11:20"), event("b", "11:22")]);
    let mut w = record(&s);
    let mut edit = event("b", "11:22");
    edit["text"] = json!("edited");
    report(&mut s, vec![edit]);
    w.events = vec![w.through + 1];
    assert!(
        s.record_triage_with_reviews(&w, |_| panic!("bad range"))
            .is_err()
    );
    w.events.clear();
    let seen = std::cell::RefCell::new(Vec::new());
    assert!(
        s.record_triage_with_reviews(&w, |e| {
            seen.borrow_mut().push(e.seq);
            true
        })
        .unwrap()
        .is_empty()
    );
    assert_eq!(*seen.borrow(), [w.through - 1]);
    assert!(commit(&mut s).is_empty());
    assert!(s.review_work(None, 10).unwrap().is_empty());
}

fn merged(at: &str) -> Value {
    let mut closed = update("done", at, A);
    closed["fields"] = json!({"state":"merged"});
    closed
}

#[test]
fn a_known_merge_stops_an_older_or_tied_request_before_the_first_read() {
    for at in ["11:26", "11:22"] {
        let mut s = connected();
        report(&mut s, vec![merged(at)]);
        let old = start(&mut s);
        assert_eq!(step(&mut s, old), ReviewStep::Stale);
        assert_eq!(count(&s, "requests"), 0);
        report(&mut s, vec![event("fresh", "11:27")]);
        let fresh = commit(&mut s);
        assert_eq!(fresh.len(), 1);
        complete(&mut s, fresh[0]);
    }
}

#[test]
fn a_contrary_observation_at_the_object_read_stops_before_diff() {
    for at in ["11:35", "11:36", "11:34"] {
        let mut s = connected();
        report(
            &mut s,
            vec![update("other", at, B), update("back", "11:37", A)],
        );
        let id = start(&mut s);
        let q = dispatch(&mut s, id, "object");
        // A late delivery doesn't advance the object's own 11:35 observation.
        received(&mut s, &q, object(), t("11:38"));
        if at == "11:34" {
            dispatch(&mut s, id, "change.diff");
        } else {
            assert_eq!(step(&mut s, id), ReviewStep::Stale);
            assert_eq!(count(&s, "requests"), 1);
        }
    }
}

#[test]
fn a_waiting_diff_cannot_dispatch_without_its_object_clock() {
    let mut s = connected();
    let id = start(&mut s);
    let q = dispatch(&mut s, id, "object");
    answer(&mut s, &q, object());
    let diff = dispatch(&mut s, id, "change.diff");
    s.connection()
        .execute(
            "UPDATE requests SET outcome_at=NULL WHERE kind='object'",
            [],
        )
        .unwrap();
    assert!(!s.review_request_current(id, &diff.id, t("11:37")).unwrap());
    assert_eq!(step(&mut s, id), ReviewStep::Stale);
}

mod session;
