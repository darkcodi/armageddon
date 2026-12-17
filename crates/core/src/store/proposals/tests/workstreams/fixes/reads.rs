use super::*;
use crate::store::{FixId, FixStep, NewRequest, ResultCheck, TriageWrite};
use armageddon_proto::RequestOutcome;

fn start() -> (Store, FixId) {
    let mut s = prepare();
    choose(&mut s, "mine");
    s.begin_intake().unwrap();
    let through = report(&mut s);
    assert!(s.fix_work(None, 10).unwrap().is_empty());
    s.record_triage_with_work(
        &TriageWrite {
            at: ts("08:59"),
            through,
            events: vec![],
            record: "nothing selected".into(),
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
