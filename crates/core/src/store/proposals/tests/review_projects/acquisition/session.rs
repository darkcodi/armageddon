use super::*;
use crate::store::{
    LedgerReservation, MayPropose, ReviewClaimed, ReviewEnd, ReviewJob, ReviewKey, ReviewPhase,
    ReviewSnapshot, RunOutcome, SessionRecord,
};
use armageddon_proto::local_api::agents::{Failure, Held, SessionState, settings::RoleSettings};

fn role(s: &Store) -> RoleSettings {
    s.agent_settings()
        .unwrap()
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Reviewer)
        .unwrap()
}
fn key(id: ReviewId) -> ReviewKey {
    ReviewKey {
        bridge: bridge("gitlab"),
        change: MR.parse().unwrap(),
        sequence: id.sequence(),
    }
}
fn candidate(role: &RoleSettings, n: u32) -> SessionRecord {
    let at = t("11:35");
    SessionRecord {
        id: crate::ids::session_id(at).unwrap(),
        role: AgentRole::Reviewer,
        workstream: None,
        thread: None,
        proposes: MayPropose::Any,
        cwd: "review".into(),
        claude: format!("a5d58372-1701-4a47-9b07-{n:012x}"),
        model: role.model.clone(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at.into(),
        },
        started_at: at.into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    }
}
fn claim(s: &mut Store, id: ReviewId, n: u32) -> (Box<ReviewJob>, crate::effects::Executed) {
    let role = role(s);
    let ReviewClaimed::New(job, saved, marks) = s
        .claim_review(&key(id), &role, |workstream| {
            Ok(SessionRecord {
                workstream,
                ..candidate(&role, n)
            })
        })
        .unwrap()
    else {
        panic!("expected fresh review")
    };
    assert!(saved.brief.automatic_review);
    assert_eq!(job.claim.session, saved.brief.id);
    assert!(marks.effects.is_empty());
    assert_eq!(job.claim.repository, IDENTITY);
    assert!(job.claim.mapping == read(s).projects[0].id);
    (job, marks)
}
fn again(s: &mut Store, j: &ReviewJob) {
    let ReviewClaimed::Existing(id) = s
        .claim_review(&j.claim.key, &role(s), |_| panic!("second factory"))
        .unwrap()
    else {
        panic!("second session")
    };
    assert_eq!(id, j.claim.session)
}
fn prepared(s: &mut Store, j: &ReviewJob) {
    let c = &j.claim;
    assert!(
        s.prepare_review(c, &ReviewSnapshot::Creating(vec![1]))
            .unwrap()
    );
    assert!(
        s.prepare_review(c, &ReviewSnapshot::Prepared(vec![2]))
            .unwrap()
    );
    assert!(s.fresh_review(c).unwrap().unwrap().claim == *c)
}
fn reserve(s: &mut Store, j: &ReviewJob, name: &str) -> (String, SessionRecord) {
    s.ledger_reserve(&LedgerReservation {
        role: AgentRole::Reviewer,
        run: name.into(),
        most: role(s).per_run_micros,
        at: t("11:36").into(),
        session: Some(j.claim.claude.clone()),
    })
    .unwrap();
    (
        format!("{}/{name}", j.claim.session),
        SessionRecord {
            running_since: Some(t("11:36").into()),
            state: SessionState::Working { doing: None },
            ..j.record.record.clone()
        },
    )
}
fn stop(r: &SessionRecord) -> SessionRecord {
    SessionRecord {
        state: SessionState::Stopped,
        ended_at: Some(t("11:37").into()),
        running_since: None,
        ..r.clone()
    }
}
#[test]
fn v32_ready_is_claimed_once_with_its_history_and_a_durable_terminal_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let id = start(&mut s);
    complete(&mut s, id);
    s.connection()
        .execute_batch(wire_migration::UNDO_V33)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.ready_reviews(None, 1).unwrap(), [id]);
    let (j, marks) = claim(&mut s, id, 1);
    let c = &j.claim;
    let ws = c.workstream.clone().unwrap();
    assert_eq!(marks.workstreams.as_slice(), std::slice::from_ref(&ws));
    assert!(
        s.connection()
            .prepare(
                "SELECT 1 FROM workstreams w JOIN workstream_links l ON w.id=l.workstream_id
 JOIN workstream_events x ON x.workstream_id=w.id JOIN events e ON x.event=e.rowid
 WHERE w.id=?1 AND w.state='next' AND l.ref=?2 AND l.source_identity=?3 AND e.id=?4"
            )
            .unwrap()
            .exists(rusqlite::params![
                ws.as_str(),
                MR,
                c.source,
                c.trigger.as_str()
            ])
            .unwrap()
    );
    assert!(s.ready_reviews(None, 1).unwrap().is_empty());
    assert_eq!(step(&mut s, id), ReviewStep::Stale);
    again(&mut s, &j);
    prepared(&mut s, &j);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let rows = s.pending_reviews(None, 8).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(matches!(&rows[0].phase,ReviewPhase::Queued(bytes) if bytes==&[2]));
    let (run, r) = reserve(&mut s, &j, "one");
    assert!(
        s.begin_review(c, &run, &r, &role(&s))
            .unwrap()
            .unwrap()
            .brief
            .automatic_review
    );
    assert!(s.begin_review(c, &run, &r, &role(&s)).unwrap().is_none());
    assert!(
        s.close_review(c, None, &stop(&r), ReviewEnd::Stopped)
            .is_err()
    );
    let end = s
        .close_review(c, Some(&run), &stop(&r), ReviewEnd::Stopped)
        .unwrap();
    assert!(end.cleanup && end.saved.unwrap().brief.automatic_review);
    assert!(
        s.close_review(c, Some(&run), &stop(&r), ReviewEnd::Stopped)
            .unwrap()
            .saved
            .is_none()
    );
    s.review_cleaned(c).unwrap();
    s.review_cleaned(c).unwrap();
    assert!(s.pending_reviews(None, 8).unwrap().is_empty());
    report(&mut s, vec![event("new", "11:39")]);
    commit(&mut s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    again(&mut s, &j);
    assert!(
        s.session_brief(&c.session)
            .unwrap()
            .unwrap()
            .automatic_review
    );
}

#[test]
fn a_lost_begin_reply_never_restarts_or_cleans_an_uncertain_launch() {
    let mut s = connected();
    let id = start(&mut s);
    complete(&mut s, id);
    let (j, _) = claim(&mut s, id, 1);
    let c = &j.claim;
    prepared(&mut s, &j);
    let (run, r) = reserve(&mut s, &j, "two");
    assert!(s.save_session(&r, r.started_at).is_err());
    assert!(s.start_run(&r.id, &run, r.started_at).is_err());
    assert!(s.begin_review(c, &run, &r, &role(&s)).unwrap().is_some());
    assert!(s.run_of(&run).unwrap().is_none());
    assert!(
        s.end_run(&r.id, RunOutcome::Rested, r.started_at, None)
            .is_err()
    );
    assert!(s.open_agent_sessions().unwrap().is_empty());
    assert_eq!(s.interrupt_runs().unwrap().runs, 0);
    assert!(
        matches!(&s.pending_reviews(None,1).unwrap()[0].phase,ReviewPhase::Started(name) if name==&run)
    );
    let interrupted = SessionRecord {
        state: SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        },
        ..stop(&r)
    };
    assert!(
        !s.close_review(c, Some(&run), &interrupted, ReviewEnd::Uncertain)
            .unwrap()
            .cleanup
    );
    assert!(s.review_cleaned(c).is_err());
    assert!(s.pending_reviews(None, 8).unwrap().is_empty());
    assert!(s.save_session(&j.record.record, r.started_at).is_err());
    again(&mut s, &j);
}
