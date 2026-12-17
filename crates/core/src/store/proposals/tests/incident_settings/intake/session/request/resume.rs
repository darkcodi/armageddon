//! A restart adopts the stopped daemon's one writer and carries its runs on. Without that
//! adoption, or with more than one writer to adopt, nothing it began can reserve or post.
use super::*;

fn restarted(path: &std::path::Path) -> Store {
    let mut s = Store::open(path).unwrap();
    start(&mut s);
    s
}

fn reserve_now(s: &mut Store, c: &IncidentClaim, run: &str, a: &NewAsk) -> Option<RequestId> {
    s.reserve_incident(c, run, Some(&a.id), &a.key, at("11:27"), |g| {
        Some(g.call.request_id.clone())
    })
    .unwrap()
}

fn stored_writer(s: &Store) -> [u8; 16] {
    s.connection()
        .query_row("SELECT writer FROM incident_sessions", [], |r| r.get(0))
        .unwrap()
}

fn interrupt(s: &mut Store, c: &IncidentClaim, run: &str, r: &SessionRecord) {
    let stopped = finish(r, IncidentEnd::Interrupted);
    s.close_incident(
        c,
        Some(run),
        IncidentEnd::Interrupted,
        &stopped,
        None,
        at("11:31"),
    )
    .unwrap();
    assert!(s.pending_incidents(None, 1).unwrap().is_empty());
}

#[test]
fn a_restart_reserves_only_after_adopting_the_one_open_writer_and_adopts_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adopt.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, _, a) = accepted(&mut s);
    let first = stored_writer(&s);
    drop(s);
    let mut s = restarted(&path);
    // Not adopted: the run is still the stopped process's.
    assert!(
        s.incident_resume(&c.session, at("11:27"))
            .unwrap()
            .is_none()
    );
    assert!(reserve_now(&mut s, &c, &run, &a).is_none());
    assert_eq!(count(&s, "incident_reads"), 0);
    assert!(s.adopt_incident_writer().unwrap());
    assert_eq!(s.incident_writer, Some(first));
    assert!(s.adopt_incident_writer().unwrap());
    assert_eq!(s.incident_writer, Some(first));
    let r = s.incident_resume(&c.session, at("11:27")).unwrap().unwrap();
    let p = r.plan.unwrap();
    assert!(r.claim == c && r.run == run);
    assert!(r.evidence.is_some());
    assert!(!p.reserved);
    assert!(matches!(
        p.ask.unwrap().state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::AllowOnce),
            ..
        }
    ));
    let id = reserve_now(&mut s, &c, &run, &a).unwrap();
    assert_eq!(p.request, id);
    assert_eq!(
        s.incident_delivery(&c.session, &id).unwrap(),
        Some((0, false))
    );
    drop(s);
    // The reserved read comes back with its grant as reserved, at its start.
    let mut s = restarted(&path);
    assert!(s.adopt_incident_writer().unwrap());
    let r = s.incident_resume(&c.session, at("11:28")).unwrap().unwrap();
    assert!(r.plan.unwrap().reserved);
    let grant = |s: &Store, key: &str| {
        s.incident_reserved(&c, &run, Some(&a.id), key, at("11:28"), |g| {
            Some((g.started_at, g.call.request_id))
        })
        .unwrap()
    };
    assert_eq!(grant(&s, &a.key), Some((at("11:27"), id)));
    assert_eq!(grant(&s, "another key"), None);
    assert_eq!(
        s.incident_reserved(&c, &run, None, &a.key, at("11:28"), |_| Some(()))
            .unwrap(),
        None
    );
}

#[test]
fn two_writers_among_the_open_runs_adopt_neither_and_the_run_can_only_end_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, r, a) = accepted(&mut s);
    // A second open run of another process: only its writer matters to adoption.
    s.connection()
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             INSERT INTO incident_sessions(generation,session_id,binding,run,ledger,as_of,writer)
             VALUES(999999,'other','{}','other/1','other-ledger',0,randomblob(16));
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
    drop(s);
    let mut s = restarted(&path);
    assert!(!s.adopt_incident_writer().unwrap());
    assert_eq!(s.incident_writer, None);
    assert!(
        s.incident_resume(&c.session, at("11:27"))
            .unwrap()
            .is_none()
    );
    assert!(reserve_now(&mut s, &c, &run, &a).is_none());
    s.connection()
        .execute("DELETE FROM incident_sessions WHERE session_id='other'", [])
        .unwrap();
    interrupt(&mut s, &c, &run, &r);
    assert_eq!(count(&s, "incident_reads"), 0);
}

#[test]
fn a_writer_of_this_process_refuses_adoption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("own.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, r, a) = accepted(&mut s);
    drop(s);
    let mut s = restarted(&path);
    // What this process's own begin leaves: its own writer, set before any adoption.
    s.incident_writer = Some([7; 16]);
    assert!(!s.adopt_incident_writer().unwrap());
    assert_eq!(s.incident_writer, Some([7; 16]));
    assert!(
        s.incident_resume(&c.session, at("11:27"))
            .unwrap()
            .is_none()
    );
    assert!(reserve_now(&mut s, &c, &run, &a).is_none());
    interrupt(&mut s, &c, &run, &r);
}
