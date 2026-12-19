use super::*;
use crate::store::{FixId, FixStep, NewRequest, ResultCheck, TriageWrite};
use armageddon_proto::RequestOutcome;

fn start() -> (Store, FixId) {
    let mut s = prepare();
    choose(&mut s, "mine");
    s.enable_fix_intake();
    s.begin_intake().unwrap();
    let through = report(&mut s);
    assert!(s.fix_work(None, 10).unwrap().is_empty());
    s.record_triage_with_work(
        &TriageWrite {
            at: ts("08:59"),
            through,
            events: vec![],
            record: "nothing selected".into(),
            decisions: Vec::new(),
        },
        |_| false,
    )
    .unwrap();
    let rows = s.fix_work(None, 10).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "one fresh workstream for the passing pipeline"
    );
    let id = rows[0];
    assert!(s.fix_work(Some(id), 10).unwrap().is_empty());
    (s, id)
}

fn change() -> Value {
    json!({"ref":CHANGE,"text":"Closes PAY-42.","fields":{
        "state":"opened","author":"zzz","source_branch":"fix/refund-rounding",
        "head_sha":SHA,"pipeline_status":"success"}})
}
fn issue() -> Value {
    json!({"ref":TICKET,"fields":{"status":"In Progress","assignee":"zed"}})
}
fn step(s: &mut Store, id: FixId) -> FixStep {
    s.advance_fix(id, t("09:00"), t("09:10"), 1).unwrap()
}
fn reserve(s: &mut Store, id: FixId, name: &str, target: &str) -> NewRequest {
    assert_eq!(
        s.advance_fix(id, t("09:00"), t("09:10"), 0).unwrap(),
        FixStep::Busy
    );
    let FixStep::Dispatch(q) = step(s, id) else {
        panic!("expected object read for {target}")
    };
    assert_eq!(q.bridge, bridge(name));
    assert_eq!(q.kind.as_str(), "object");
    assert_eq!(json!(q.params), json!({"ref":target}));
    assert_eq!(s.open_requests(&q.bridge).unwrap(), 1);
    assert!(s.fix_request_current(id, &q.id, t("09:00")).unwrap());
    assert!(!s.fix_request_current(id, &q.id, t("09:10")).unwrap());
    assert_eq!(
        step(s, id),
        FixStep::Waiting {
            request: q.id.clone(),
            deadline: q.deadline
        }
    );
    assert!(s.fix_work(None, 5).unwrap().is_empty());
    q
}
fn finish(s: &mut Store, q: &NewRequest, result: Value) {
    let outcome: RequestOutcome = serde_json::from_value(json!({
        "request_id":q.id, "status":"completed", "at":ts("09:00"),"result":result
    }))
    .unwrap();
    s.record_outcome(&q.bridge, &outcome, &ResultCheck::Valid, t("09:00"))
        .unwrap();
}

#[test]
fn the_two_exact_reads_are_reserved_once_in_order() {
    let (mut s, id) = start();
    let first = reserve(&mut s, id, "gitlab", CHANGE);
    finish(&mut s, &first, change());
    assert!(!s.fix_request_current(id, &first.id, t("09:00")).unwrap());
    assert_eq!(s.fix_work(None, 1).unwrap(), [id]);
    let second = reserve(&mut s, id, "jira", TICKET);
    assert_ne!(first.id, second.id);
    finish(&mut s, &second, issue());
    assert_eq!(step(&mut s, id), FixStep::Ready);
    assert_eq!(step(&mut s, id), FixStep::Ready);
    assert!(s.fix_work(None, 1).unwrap().is_empty());
    let n: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM requests", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
}

#[test]
fn two_writers_see_only_one_dispatch_and_recover_the_same_completed_pair() {
    fn actions(s: &Store) -> i64 {
        s.connection()
            .query_row(
                "SELECT count(*) FROM proposals WHERE kind IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
    let (source, id) = start();
    assert_eq!(actions(&source), 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fix.db");
    source
        .connection()
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    drop(source);
    let mut a = Store::open(&path).unwrap();
    let mut b = Store::open(&path).unwrap();
    let mr = reserve(&mut a, id, "gitlab", CHANGE);
    assert_eq!(
        step(&mut b, id),
        FixStep::Waiting {
            request: mr.id.clone(),
            deadline: mr.deadline
        }
    );
    a.request_sent(&mr.id, t("09:00")).unwrap();
    assert!(!b.fix_request_current(id, &mr.id, t("09:00")).unwrap());
    assert_eq!(
        step(&mut b, id),
        FixStep::Waiting {
            request: mr.id.clone(),
            deadline: mr.deadline
        }
    );
    drop(a);
    finish(&mut b, &mr, change());
    let mut c = Store::open(&path).unwrap();
    assert_eq!(c.fix_work(None, 1).unwrap(), [id]);
    let ticket = reserve(&mut c, id, "jira", TICKET);
    assert!(!b.fix_request_current(id, &mr.id, t("09:00")).unwrap());
    finish(&mut b, &mr, change());
    assert!(b.fix_request_current(id, &ticket.id, t("09:00")).unwrap());
    finish(&mut b, &ticket, issue());
    drop(b);
    drop(c);
    let mut recovered = Store::open(&path).unwrap();
    assert_eq!(step(&mut recovered, id), FixStep::Ready);
    assert_eq!(recovered.ready_fixes(None, 10).unwrap(), [id]);
    assert!(recovered.ready_fixes(Some(id), 10).unwrap().is_empty());
    assert!(recovered.fix_work(None, 10).unwrap().is_empty());
    assert_eq!(count(&recovered, "requests"), 2);
    assert_eq!(actions(&recovered), 0);
}

#[test]
fn invalid_first_receipts_and_late_results_cannot_release_a_ticket_read() {
    for (case, expected) in [
        ("wrong ref", FixStep::Failed),
        ("wrong head", FixStep::Stale),
        ("branch", FixStep::Stale),
        ("description", FixStep::Stale),
        ("large", FixStep::Failed),
        ("wrong parameters", FixStep::Failed),
        ("before creation", FixStep::Failed),
        ("deadline", FixStep::Expired),
        ("timeout", FixStep::Expired),
        ("late", FixStep::Expired),
        ("wrong request", FixStep::Failed),
    ] {
        let (mut s, id) = start();
        let q = reserve(&mut s, id, "gitlab", CHANGE);
        let mut mr = change();
        let mut at = "09:00";
        let mut received = "09:00";
        match case {
            "wrong ref" => mr["ref"] = json!("gitlab:mr:pay/api!124"),
            "wrong head" => mr["fields"]["head_sha"] = json!("a".repeat(40)),
            "branch" => mr["fields"]["source_branch"] = json!("main"),
            "description" => mr["text"] = json!("Closes PAY-43."),
            "large" => mr["fields"]["extra"] = json!("x".repeat(65536)),
            "before creation" => at = "08:59",
            "deadline" => received = "09:10",
            "timeout" => {
                assert_eq!(
                    s.advance_fix(id, t("09:10"), t("09:20"), 1).unwrap(),
                    FixStep::Expired
                );
            }
            "late" => {
                s.expire_requests(t("09:11")).unwrap();
            }
            "wrong parameters" => {
                s.connection()
                    .execute("UPDATE requests SET params='{}'", [])
                    .unwrap();
            }
            _ => {}
        }
        let item: RequestOutcome = serde_json::from_value(json!({
            "request_id":q.id,"status":"completed","at":ts(at),"result":mr
        }))
        .unwrap();
        s.record_outcome(&q.bridge, &item, &ResultCheck::Valid, t(received))
            .unwrap();
        if case == "wrong request" {
            s.connection().execute("UPDATE requests SET outcome=json_set(outcome,'$.request_id','req_01M9WPRWJ0QZ3DANRQP3HAHVDZ')",[]).unwrap();
        }
        assert_eq!(step(&mut s, id), expected, "{case}");
        finish(&mut s, &q, change());
        assert_eq!(step(&mut s, id), expected, "{case}");
        assert!(s.fix_work(None, 1).unwrap().is_empty());
        assert_eq!(count(&s, "requests"), 1);
    }
}

#[test]
fn recheck_the_original_reservation_and_both_sources_after_capacity() {
    for case in ["query", "first", "jira", "gitlab", "other", "head"] {
        let (mut s, id) = start();
        let mr = reserve(&mut s, id, "gitlab", CHANGE);
        finish(&mut s, &mr, change());
        let ticket = reserve(&mut s, id, "jira", TICKET);
        match case {
            "query" => {
                s.connection().execute("UPDATE requests SET params=json_set(params,'$.extra','x') WHERE request_id=?1",[ticket.id.as_str()]).unwrap();
            }
            "first" => {
                s.connection()
                    .execute(
                        "UPDATE requests SET result_valid=0, result_problem='invalid' WHERE request_id=?1",
                        [mr.id.as_str()],
                    )
                    .unwrap();
            }
            "jira" | "gitlab" => {
                for on in [false, true] {
                    s.set_bridge_enabled(&bridge(case), on, t("09:00"))
                        .unwrap()
                        .unwrap();
                }
            }
            "other" => {
                choose_at(&mut s, "another", "09:00");
            }
            _ => {
                push(
                    &mut s,
                    "gitlab",
                    vec![json!({"id":"gitlab:note:new","subject":CHANGE,
                "kind":"change.updated","scope":"project:pay/api","occurred_at":ts("09:00"),
                "fields":{"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}})],
                    t("09:00"),
                );
            }
        }
        let before = s.connection().total_changes();
        assert!(
            !s.fix_request_current(id, &ticket.id, t("09:00")).unwrap(),
            "{case}"
        );
        assert_eq!(s.connection().total_changes(), before);
        finish(&mut s, &ticket, issue());
        assert!(
            matches!(step(&mut s, id), FixStep::Failed | FixStep::Stale),
            "{case}"
        );
        assert!(s.ready_fixes(None, 1).unwrap().is_empty());
    }
}

#[test]
fn the_issue_must_still_belong_to_the_confirmed_assignee_and_be_in_progress() {
    for changed in ["status", "assignee", "ref"] {
        let (mut s, id) = start();
        let mr = reserve(&mut s, id, "gitlab", CHANGE);
        finish(&mut s, &mr, change());
        let ticket = reserve(&mut s, id, "jira", TICKET);
        let mut wrong = issue();
        match changed {
            "status" => wrong["fields"]["status"] = json!("Done"),
            "assignee" => wrong["fields"]["assignee"] = json!("other"),
            _ => wrong["ref"] = json!("jira:issue:PAY-43"),
        }
        finish(&mut s, &ticket, wrong);
        assert!(matches!(step(&mut s, id), FixStep::Failed | FixStep::Stale));
        assert!(s.ready_fixes(None, 10).unwrap().is_empty());
        assert_eq!(count(&s, "requests"), 2);
    }
}

#[test]
fn a_full_bridge_and_a_rollback_neither_lose_nor_duplicate_the_move() {
    let (mut s, id) = start();
    let other = NewRequest {
        id: "req_01M9WPRWJ0QZ3DANRQP3HAHVDZ".try_into().unwrap(),
        bridge: bridge("jira"),
        kind: "test.ping".try_into().unwrap(),
        params: Default::default(),
        deadline: ts("09:10"),
    };
    s.new_request(&other, t("09:00")).unwrap();
    let mr = reserve(&mut s, id, "gitlab", CHANGE);
    finish(&mut s, &mr, change());
    assert_eq!(step(&mut s, id), FixStep::Busy);
    assert_eq!(s.fix_work(None, 1).unwrap(), [id]);
    finish(&mut s, &other, json!({"pong":true}));
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop AFTER UPDATE OF ticket_id ON fix_intake
        BEGIN SELECT RAISE(ABORT,'rollback'); END",
        )
        .unwrap();
    assert!(s.advance_fix(id, t("09:00"), t("09:10"), 1).is_err());
    assert_eq!(s.fix_work(None, 1).unwrap(), [id]);
    assert_eq!(count(&s, "requests"), 2);
    s.connection().execute_batch("DROP TRIGGER stop").unwrap();
    let _ticket = reserve(&mut s, id, "jira", TICKET);
    assert_eq!(count(&s, "requests"), 3);
}
mod publication;
