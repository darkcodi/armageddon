use super::*;
use crate::store::{TriageWrite, WorkQueued, events::last_change};

fn alert(name: &str, at: &str) -> Value {
    json!({"id":format!("splunk:fired:{name}"), "kind":"alert.fired", "subject":SUBJECT,"scope":SCOPE,
 "occurred_at":t(at),"fields":{"severity":"high","value":910,"threshold":800,"query":"not the configured query"}})
}
fn start(s: &mut Store) {
    s.enable_incident_intake();
    s.begin_intake().unwrap();
}
fn report(s: &mut Store, id: &str, status: &str) -> bool {
    let mut report = json!({"scan_id":id,"scope":SCOPE,"status":status,
 "window":{"from":t("11:19"),"to":t("11:24")},"events":1,
 "started_at":t("11:24"),"finished_at":t("11:24")});
    if status != "complete" {
        report["error"] = json!({"code":"unavailable","message":"timeout"});
    }
    let v = s
        .ingest_scans(
            &bridge("splunk"),
            &[serde_json::from_value(report).unwrap()],
            t("11:24"),
        )
        .unwrap();
    assert!(v.response.rejected.is_empty(), "{v:?}");
    v.incidents
}
fn push(s: &mut Store, e: Value) {
    results::push(s, "splunk", vec![e], t("11:23"));
}
fn write(s: &Store) -> TriageWrite {
    TriageWrite {
        through: last_change(s.connection()).unwrap(),
        events: vec![],
        at: t("11:25").into(),
        record: "opaque".into(),
    }
}
fn commit(s: &mut Store) -> WorkQueued {
    s.record_triage_with_incidents(&write(s), |_| false, |_| true)
        .unwrap()
}
#[test]
fn partial_scans_confirm_real_observations_on_either_side_of_triage() {
    for configured in [false, true] {
        let mut s = ready();
        let expected = configured.then(|| add(&mut s).saved.unwrap());
        start(&mut s);
        let before = count(&s, "workstreams");
        push(&mut s, alert("a", "11:21"));
        if configured {
            assert!(!report(&mut s, "one", "partial"));
        }
        let out = commit(&mut s);
        assert_eq!(out.incidents, configured);
        assert_eq!(out.executed.workstreams.len(), 1);
        assert!(out.executed.effects.is_empty());
        assert_eq!(count(&s, "workstreams"), before + 1);
        if !configured {
            assert!(s.incident_work(None, 25).unwrap().keys.is_empty());
            assert!(report(&mut s, "one", "partial"));
        }
        let page = s.incident_work(None, 25).unwrap();
        assert_eq!(page.keys.len(), 1);
        let e = s
            .incident_evidence(&page.keys[0], t("11:25"))
            .unwrap()
            .unwrap();
        assert_eq!(e.workstream, out.executed.workstreams[0]);
        assert_eq!(e.mapping.map(|m| m.config), expected.map(|m| m.config));
        assert_eq!(e.coverage.timeline.len(), 1);
        assert_eq!(
            e.coverage.timeline[0].status,
            armageddon_proto::ScanStatus::Partial
        );
        assert_eq!(e.coverage.gaps.len(), 2);
        assert_eq!(e.trigger.revision, 1);
        assert_eq!(count(&s, "requests"), 0);
        assert_eq!(count(&s, "agent_sessions"), 0);
    }
}
#[test]
fn v38_keeps_coverage_but_cannot_supply_an_incident_or_its_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    add(&mut s);
    s.begin_intake().unwrap();
    push(&mut s, alert("a", "11:20"));
    report(&mut s, "old", "partial");
    s.connection()
        .execute_batch(wire_migration::UNDO_V39)
        .unwrap();
    let before = schema(s.connection());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    s.enable_incident_intake();
    assert_eq!(schema(s.connection()), schema(blank().connection()));
    assert!(!commit(&mut s).incidents);
    assert_eq!(count(&s, "incident_intake"), 0);
    push(&mut s, alert("b", "11:21"));
    assert!(!commit(&mut s).incidents);
    assert!(!report(&mut s, "old", "partial"));
    assert_eq!(count(&s, "scan_reports"), 1);
    assert!(report(&mut s, "new", "complete"));
    s.connection()
        .execute_batch(wire_migration::UNDO_V39)
        .unwrap();
    assert_eq!(before, schema(s.connection()));
}
