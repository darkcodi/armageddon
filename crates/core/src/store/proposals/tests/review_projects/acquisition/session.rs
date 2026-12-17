mod finish;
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("uncertain");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let id = start(&mut s);
    complete(&mut s, id);
    let (j, _) = claim(&mut s, id, 1);
    let c = &j.claim;
    prepared(&mut s, &j);
    let (run, r) = reserve(&mut s, &j, "two");
    assert!(s.save_session(&r, r.started_at).is_err());
    assert!(s.start_run(&r.id, &run, r.started_at).is_err());
    assert!(s.begin_review(c, &run, &r, &role(&s)).unwrap().is_some());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let message = armageddon_proto::local_api::agents::transcript::EntryWhat::You {
        text: "continue".into(),
    };
    assert!(s.append_entry(&c.session, r.started_at, &message).is_err());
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
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(s.review_cleaned(c).is_err());
    assert!(s.pending_reviews(None, 8).unwrap().is_empty());
    assert!(s.save_session(&j.record.record, r.started_at).is_err());
    again(&mut s, &j);
}

use super::super::super::{agent::drafter, workstreams::new_ws};

#[test]
fn only_the_durable_binding_restricts_a_reviewer_and_even_a_replay_key_is_refused() {
    let mut s = connected();
    let mut ordinary = candidate(&role(&s), 9);
    ordinary.host = r#"{"automatic_review":true}"#.into();
    assert!(
        !s.save_session(&ordinary, ordinary.started_at)
            .unwrap()
            .brief
            .automatic_review
    );
    ordinary.state = SessionState::Working { doing: None };
    s.save_session(&ordinary, ordinary.started_at).unwrap();
    s.start_run(&ordinary.id, "generic", ordinary.started_at)
        .unwrap();
    let id = start(&mut s);
    complete(&mut s, id);
    let settings = role(&s);
    assert!(
        s.claim_review(&key(id), &settings, |workstream| Ok(SessionRecord {
            workstream,
            ..candidate(&settings, 9)
        }))
        .is_err()
    );
    let (j, _) = claim(&mut s, id, 1);
    assert_eq!(s.open_agent_sessions().unwrap()[0].record, ordinary);
    assert_eq!(s.interrupt_runs().unwrap().runs, 1);
    let public = s.agent_session(&j.claim.session).unwrap().unwrap();
    assert!(public.head.automatic_review && public.entries.is_empty());
    let json = serde_json::to_string(&public).unwrap();
    for private in [
        PATH,
        j.claim.claude.as_str(),
        j.claim.object_read.as_str(),
        j.claim.diff_read.as_str(),
    ] {
        assert!(!json.contains(private))
    }
    let d = drafter(&mut s, "11:36", None);
    let original = dev(&previews()[0], "old-key");
    s.propose_as_agent(&d.id, &original, &Accept, t("11:36"))
        .unwrap();
    let n = count(&s, "proposals");
    for proposal in [original, dev(&previews()[2], "new-key")] {
        assert!(
            s.propose_as_agent(&j.claim.session, &proposal, &Accept, t("11:37"))
                .is_err()
        );
    }
    assert_eq!(count(&s, "proposals"), n);
    let mut stolen = ordinary;
    stolen.id = crate::ids::session_id(t("11:38")).unwrap();
    stolen.claude = j.claim.claude.clone();
    stolen.state = j.record.record.state.clone();
    assert!(s.save_session(&stolen, stolen.started_at).is_err());
}

#[test]
fn claim_and_launch_are_each_single_winner_even_after_a_late_sql_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let id = start(&mut s);
    complete(&mut s, id);
    let mut other = Store::open(&path).unwrap();
    let attempt = |s: &mut Store, n: u32| {
        let role = role(s);
        s.claim_review(&key(id), &role, |workstream| {
            Ok(SessionRecord {
                workstream,
                ..candidate(&role, n)
            })
        })
    };
    let before = count(&s, "workstreams");
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_claim BEFORE UPDATE OF claimed ON review_intake
 BEGIN SELECT RAISE(ABORT,'rollback'); END;",
        )
        .unwrap();
    assert!(attempt(&mut s, 1).is_err());
    assert_eq!(count(&s, "workstreams"), before);
    assert_eq!(count(&s, "review_sessions"), 0);
    assert!(s.agents_snapshot().unwrap().current.is_empty());
    s.connection()
        .execute_batch("DROP TRIGGER no_claim")
        .unwrap();
    let barrier = std::sync::Barrier::new(2);
    let pair = std::thread::scope(|threads| {
        let second = threads.spawn(|| {
            barrier.wait();
            attempt(&mut other, 2).unwrap()
        });
        barrier.wait();
        (attempt(&mut s, 1).unwrap(), second.join().unwrap())
    });
    let (j, existing) = match pair {
        (ReviewClaimed::New(j, _, _), ReviewClaimed::Existing(id))
        | (ReviewClaimed::Existing(id), ReviewClaimed::New(j, _, _)) => (j, id),
        _ => panic!("expected exactly one new session"),
    };
    assert_eq!(j.claim.session, existing);
    assert_eq!(count(&s, "workstreams"), before + 1);
    prepared(&mut s, &j);
    let first = reserve(&mut s, &j, "first");
    let second = reserve(&mut s, &j, "second");
    let begin = |s: &mut Store, (run, r): &(String, SessionRecord)| {
        s.begin_review(&j.claim, run, r, &role(s))
    };
    s.connection().execute_batch("CREATE TEMP TRIGGER no_work BEFORE UPDATE OF state ON agent_sessions BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(begin(&mut s, &first).is_err());
    assert_eq!(count(&s, "agent_runs"), 0);
    assert!(s.fresh_review(&j.claim).unwrap().is_some());
    s.connection()
        .execute_batch("DROP TRIGGER no_work")
        .unwrap();
    let (a, b) = std::thread::scope(|threads| {
        let b = threads.spawn(|| {
            barrier.wait();
            begin(&mut other, &second).unwrap()
        });
        barrier.wait();
        (begin(&mut s, &first).unwrap(), b.join().unwrap())
    });
    assert_ne!(a.is_some(), b.is_some());
    assert_eq!(count(&s, "agent_runs"), 1);
    let run = if a.is_some() { &first.0 } else { &second.0 };
    assert!(
        matches!(&s.pending_reviews(None,1).unwrap()[0].phase,ReviewPhase::Started(name) if name==run)
    );
}

#[test]
fn only_one_current_compatible_link_can_be_used_and_a_late_link_never_redirects() {
    for case in 0..7 {
        let mut s = connected();
        let existing = if case == 1 {
            None
        } else {
            Some(new_ws(&mut s, "existing", &[MR], t("11:21")))
        };
        let id = start(&mut s);
        complete(&mut s, id);
        let n = count(&s, "workstreams");
        match case {
            0 => {
                let (j, marks) = claim(&mut s, id, 1);
                assert_eq!(j.claim.workstream, existing);
                assert!(marks.workstreams.is_empty());
                assert_eq!(count(&s, "workstreams"), n);
                continue;
            }
            1 | 2 => {
                new_ws(&mut s, "late", &[MR], t("11:29"));
            }
            3 => s
                .connection()
                .execute_batch("UPDATE workstreams SET state='archived'")
                .unwrap(),
            4 => s
                .connection()
                .execute_batch("UPDATE workstreams SET state='done'")
                .unwrap(),
            5 => s
                .connection()
                .execute_batch(
                    "DROP TRIGGER workstream_links_stay;
                    DELETE FROM workstream_links",
                )
                .unwrap(),
            _ => s
                .connection()
                .execute_batch(
                    "DROP TRIGGER workstream_links_never_change;
 UPDATE workstream_links SET source_bridge='gitlab',source_identity=x'bb'",
                )
                .unwrap(),
        }
        let n = count(&s, "workstreams");
        assert!(
            s.claim_review(&key(id), &role(&s), |_| panic!("unusable workstream"))
                .is_err()
        );
        assert!(s.ready_reviews(None, 1).unwrap().is_empty());
        assert_eq!(count(&s, "workstreams"), n);
        assert_eq!(count(&s, "review_sessions"), 0);
    }
}

#[test]
fn a_stale_first_ready_row_cannot_starve_an_eligible_mr() {
    let mut s = connected();
    let old = start(&mut s);
    complete(&mut s, old);
    let mut e = event("second", "11:27");
    let change = "gitlab:mr:pay/api!119";
    e["subject"] = json!(change);
    report(&mut s, vec![e]);
    let new = commit(&mut s)[0];
    for result in [
        json!({"ref":change,"fields":{"state":"opened","head_sha":A}}),
        patch(),
    ] {
        let ReviewStep::Dispatch(q) = step(&mut s, new) else {
            panic!("read")
        };
        answer(&mut s, &q, result);
    }
    assert!(matches!(step(&mut s, new), ReviewStep::Ready(_)));
    s.connection().execute_batch("UPDATE requests SET params='{}' WHERE json_extract(params,'$.ref')='gitlab:mr:pay/api!118'").unwrap();
    assert_eq!(s.ready_reviews(None, 1).unwrap(), [old]);
    assert!(
        s.claim_review(&key(old), &role(&s), |_| panic!("bad evidence"))
            .is_err()
    );
    assert_eq!(s.ready_reviews(None, 1).unwrap(), [new]);
    assert!(
        s.claim_review(&key(new), &role(&s), |_| panic!("wrong MR"))
            .is_err()
    );
    let mut target = key(new);
    target.change = change.parse().unwrap();
    let role = role(&s);
    assert!(matches!(
        s.claim_review(&target, &role, |workstream| Ok(SessionRecord {
            workstream,
            ..candidate(&role, 2)
        })),
        Ok(ReviewClaimed::New(..))
    ));
}

#[test]
fn an_exact_open_reservation_and_both_checkout_steps_precede_every_start() {
    let mut s = connected();
    let id = start(&mut s);
    complete(&mut s, id);
    let (j, _) = claim(&mut s, id, 1);
    let c = &j.claim;
    let (run, r) = reserve(&mut s, &j, "yes");
    let settings = role(&s);
    let owner = ReviewSnapshot::Creating(vec![4]);
    let receipt = ReviewSnapshot::Prepared(vec![5]);
    assert!(!s.prepare_review(c, &receipt).unwrap());
    assert!(
        s.prepare_review(c, &ReviewSnapshot::Creating(vec![]))
            .is_err()
    );
    assert!(
        s.prepare_review(c, &ReviewSnapshot::Creating(vec![1; 16385]))
            .is_err()
    );
    assert!(s.prepare_review(c, &owner).unwrap());
    assert!(!s.prepare_review(c, &owner).unwrap());
    assert!(s.begin_review(c, &run, &r, &settings).unwrap().is_none());
    assert!(s.prepare_review(c, &receipt).unwrap());
    assert!(
        !s.prepare_review(c, &ReviewSnapshot::Prepared(vec![7]))
            .unwrap()
    );
    assert!(s.review_cleaned(c).is_err());
    for name in ["wrong-role", "wrong-native", "budget", "charged", "absent"] {
        if name != "absent" {
            s.ledger_reserve(&LedgerReservation {
                run: name.into(),
                role: if name == "wrong-role" {
                    AgentRole::Coder
                } else {
                    AgentRole::Reviewer
                },
                session: Some(if name == "wrong-native" {
                    "other".into()
                } else {
                    c.claude.clone()
                }),
                most: (name == "budget").then_some(9),
                at: r.started_at,
            })
            .unwrap();
        }
        if name == "charged" {
            s.ledger_charge(
                name,
                &crate::store::LedgerCharge {
                    at: r.started_at,
                    usd: 1,
                    failed: false,
                    session_total: Some(1),
                    estimated: false,
                },
            )
            .unwrap();
        }
        assert!(
            s.begin_review(c, &format!("{}/{name}", c.session), &r, &settings)
                .unwrap()
                .is_none(),
            "{name}"
        );
    }
    let mut forged = c.clone();
    forged.source.push(1);
    assert!(
        s.begin_review(&forged, &run, &r, &settings)
            .unwrap()
            .is_none()
    );
    forged = c.clone();
    forged.diff_read = c.object_read.clone();
    assert!(
        s.begin_review(&forged, &run, &r, &settings)
            .unwrap()
            .is_none()
    );
    assert!(
        s.begin_review(c, "other/yes", &r, &settings)
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&s, "agent_runs"), 0);
    assert!(s.begin_review(c, &run, &r, &settings).unwrap().is_some());
    let done = SessionRecord {
        state: SessionState::Done { summary: None },
        ..stop(&r)
    };
    assert!(
        s.close_review(c, Some(&run), &done, ReviewEnd::Stopped)
            .is_err()
    );
    assert!(
        s.close_review(c, Some(&run), &stop(&r), ReviewEnd::Stopped)
            .unwrap()
            .cleanup
    );
    assert!(s.save_session(&done, done.started_at).is_err());
    assert!(s.begin_review(c, &run, &r, &settings).unwrap().is_none());
    assert!(matches!(
        s.session_brief(&c.session).unwrap().unwrap().state,
        SessionState::Stopped
    ));
}

#[test]
fn admission_rechecks_authority_the_two_reads_and_a_still_applicable_workstream() {
    for case in 0..9 {
        let mut s = connected();
        let id = start(&mut s);
        complete(&mut s, id);
        let (j, _) = claim(&mut s, id, 1);
        let c = &j.claim;
        prepared(&mut s, &j);
        let (run, r) = reserve(&mut s, &j, "reserved");
        match case {
            0 => {
                report(
                    &mut s,
                    vec![update("other", "11:36", B), update("returns", "11:37", A)],
                );
            }
            1 => {
                let op = disconnect(&read(&s));
                write(&mut s, &op);
                add(&mut s);
            }
            2 => {
                reviewer(&mut s, 0);
                reviewer(&mut s, 2);
            }
            3 => {
                s.connection()
                    .execute_batch("UPDATE workstreams SET state='done'")
                    .unwrap();
            }
            4 => {
                s.connection().execute_batch("UPDATE requests SET result_valid=0,result_problem='invalid' WHERE kind='change.diff'").unwrap();
            }
            5 => {
                s.connection()
                    .execute_batch("UPDATE requests SET params='{}' WHERE kind='object'")
                    .unwrap();
            }
            6 => {
                let mut settings = s.agent_settings().unwrap();
                settings
                    .roles
                    .iter_mut()
                    .find(|r| r.role == AgentRole::Reviewer)
                    .unwrap()
                    .model = "sonnet".parse().unwrap();
                s.put_agent_settings(&PutAgentSettings { settings })
                    .unwrap();
            }
            7 => {
                let mut e = event("replied", "11:38");
                e["kind"] = json!("change.commented");
                e["actor"]["is_me"] = json!(true);
                report(&mut s, vec![e]);
            }
            _ => {
                report(&mut s, vec![event("newer", "11:23")]);
                let next = commit(&mut s)[0];
                complete(&mut s, next);
                let (new, marks) = claim(&mut s, next, 2);
                assert_eq!(new.claim.workstream, c.workstream);
                assert!(marks.workstreams.is_empty());
                prepared(&mut s, &new);
            }
        }
        assert!(s.fresh_review(c).unwrap().is_none(), "{case}");
        assert!(
            s.begin_review(c, &run, &r, &role(&s)).unwrap().is_none(),
            "{case}"
        );
        let failed = SessionRecord {
            state: SessionState::Failed {
                why: Failure::Error {
                    text: "Could not complete this review.".into(),
                },
                retry: false,
            },
            ..stop(&j.record.record)
        };
        assert!(
            s.close_review(c, None, &failed, ReviewEnd::Failed)
                .unwrap()
                .cleanup
        );
        let mut wrong = c.clone();
        wrong.repository = [0; 32];
        assert!(s.review_cleaned(&wrong).is_err());
        assert!(s.pending_reviews(None,8).unwrap().iter().any(|row|row.claim==*c && matches!(&row.phase,ReviewPhase::Cleanup(ReviewSnapshot::Prepared(bytes)) if bytes==&[2])));
        s.review_cleaned(c).unwrap();
        again(&mut s, &j);
        assert_eq!(count(&s, "agent_runs"), 0);
        assert_eq!(count(&s, "workstreams"), 1);
        if case == 8 {
            let rows = s.pending_reviews(None, 8).unwrap();
            assert_eq!(rows.len(), 1);
            assert!(s.fresh_review(&rows[0].claim).unwrap().is_some());
        }
    }
}

#[test]
fn bounded_recovery_keeps_staging_ownership_across_restart_and_skips_closed_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let mut ids = Vec::new();
    for n in 1..=12 {
        report(&mut s, vec![event(&format!("request-{n}"), "11:26")]);
        let id = commit(&mut s)[0];
        complete(&mut s, id);
        let (j, _) = claim(&mut s, id, n);
        if n > 2 {
            assert!(
                s.prepare_review(&j.claim, &ReviewSnapshot::Creating(vec![1]))
                    .unwrap()
            );
            ids.push(j.claim.session.clone());
        }
        if n != 12 {
            let interrupted = SessionRecord {
                state: SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: false,
                },
                ..stop(&j.record.record)
            };
            let closed = s
                .close_review(&j.claim, None, &interrupted, ReviewEnd::Interrupted)
                .unwrap();
            assert_eq!(closed.cleanup, n > 2);
        }
    }
    ids.sort();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(s.pending_reviews(None, 0).unwrap().is_empty());
    let mut page = s.pending_reviews(None, usize::MAX).unwrap();
    assert_eq!(page.len(), 8);
    let after = page.last().unwrap().claim.session.clone();
    page.extend(s.pending_reviews(Some(&after), 8).unwrap());
    assert_eq!(
        page.iter()
            .map(|r| r.claim.session.clone())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        page.iter()
            .filter(
                |r| matches!(&r.phase,ReviewPhase::Cleanup(ReviewSnapshot::Creating(b)) if b==&[1])
            )
            .count(),
        9
    );
    assert!(
        page.iter()
            .any(|r| matches!(&r.phase,ReviewPhase::Preparing(Some(b)) if b==&[1]))
    );
    assert!(s.open_agent_sessions().unwrap().is_empty());
}

// V33 accepted a previously known close and could have kept the read
// waiting, the acquisition Ready, or a session already queued. Recreate
// those durable states without depending on today's admission rules.
fn v33_late_evidence(s: &mut Store, contrary: bool) {
    if contrary {
        // Keep the same current SHA and tie the prior head to object.at.
        let changed = s
            .connection()
            .execute(
                "UPDATE change_heads SET last_other_at=
             (SELECT outcome_at FROM requests WHERE kind='object') WHERE subject=?1",
                [MR],
            )
            .unwrap();
        assert_eq!(changed, 1);
    } else {
        // This event was formerly recorded without invalidating the intake.
        let previous: (String, Option<String>) = s
            .connection()
            .query_row("SELECT stage,waiting FROM review_intake", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        report(s, vec![merged("11:26")]);
        s.connection()
            .execute(
                "UPDATE review_intake SET stage=?1,waiting=?2",
                rusqlite::params![previous.0, previous.1],
            )
            .unwrap();
    }
    s.connection()
        .execute_batch(wire_migration::UNDO_V34)
        .unwrap();
}

#[test]
fn v33_waiting_reads_lose_dispatch_authority_on_upgrade() {
    for (diff, contrary) in [(false, false), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("waiting");
        let mut s = Store::open(&path).unwrap();
        populate(&mut s);
        setup(&mut s);
        report(&mut s, vec![update("known", "11:37", A)]);
        let id = start(&mut s);
        let mut q = dispatch(&mut s, id, "object");
        if diff {
            answer(&mut s, &q, object());
            q = dispatch(&mut s, id, "change.diff");
        }
        v33_late_evidence(&mut s, contrary);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert!(!s.review_request_current(id, &q.id, t("11:36")).unwrap());
        assert_eq!(step(&mut s, id), ReviewStep::Stale);
        assert_eq!(count(&s, "requests"), if diff { 2 } else { 1 });
    }
}

#[test]
fn v33_ready_and_queued_reviews_recheck_both_observations_before_launch() {
    for queued in [false, true] {
        for contrary in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("queue");
            let mut s = Store::open(&path).unwrap();
            populate(&mut s);
            setup(&mut s);
            report(&mut s, vec![update("known", "11:37", A)]);
            let id = start(&mut s);
            complete(&mut s, id);
            let job = queued.then(|| {
                let (j, _) = claim(&mut s, id, 1);
                prepared(&mut s, &j);
                j
            });
            v33_late_evidence(&mut s, contrary);
            drop(s);
            let mut s = Store::open(&path).unwrap();
            if let Some(j) = job {
                assert!(s.fresh_review(&j.claim).unwrap().is_none());
                let (run, r) = reserve(&mut s, &j, "late");
                assert!(
                    s.begin_review(&j.claim, &run, &r, &role(&s))
                        .unwrap()
                        .is_none()
                );
            } else {
                assert!(
                    s.claim_review(&key(id), &role(&s), |_| panic!("stale candidate"))
                        .is_err()
                );
                assert!(s.ready_reviews(None, 1).unwrap().is_empty());
            }
            assert_eq!(count(&s, "agent_runs"), 0);
            assert_eq!(count(&s, "requests"), 2);
        }
    }
}

#[test]
fn v39_upgrade_preserves_the_original_review_marker_and_workstream() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v39.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let id = start(&mut s);
    complete(&mut s, id);
    let (j, _) = claim(&mut s, id, 1);
    let before = s.agent_session(&j.claim.session).unwrap().unwrap();
    s.connection()
        .execute_batch(wire_migration::UNDO_V40)
        .unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    let after = s.agent_session(&j.claim.session).unwrap().unwrap();
    assert_eq!(before, after);
    assert!(after.head.automatic_review && !after.head.automatic_incident);
    assert!(s.pending_incidents(None, 1).unwrap().is_empty());
}
