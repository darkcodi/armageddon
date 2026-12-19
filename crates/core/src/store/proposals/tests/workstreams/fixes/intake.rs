use super::*;
use crate::store::{NewRequest, ResultCheck, TriageWrite, events::last_change};
use armageddon_proto::{
    ErrorCode, ErrorDetail, RequestOutcome, local_api::agents::settings::PutAgentSettings,
};

fn stage(s: &Store, seq: i64) -> String {
    s.connection()
        .query_row("SELECT stage FROM fix_intake WHERE seq=?1", [seq], |r| {
            r.get(0)
        })
        .unwrap()
}

fn triage(s: &mut Store) -> bool {
    let write = TriageWrite {
        at: ts("09:00"),
        through: last_change(s.connection()).unwrap(),
        events: vec![],
        record: "opaque".into(),
        decisions: Vec::new(),
    };
    s.record_triage_with_work(&write, |_| false).unwrap().fixes
}
fn start(s: &mut Store) -> i64 {
    s.enable_fix_intake();
    s.begin_intake().unwrap()
}

fn ready() -> (Store, i64) {
    let mut s = prepare();
    choose(&mut s, "one");
    start(&mut s);
    let seq = report(&mut s);
    assert_eq!(stage(&s, seq), "intake");
    assert!(triage(&mut s));
    assert_eq!(stage(&s, seq), "work");
    (s, seq)
}

#[test]
fn the_commit_of_the_actual_pipeline_range_alone_promotes_the_pair() {
    let (mut s, seq) = ready();
    report(&mut s);
    assert_eq!(stage(&s, seq), "work");
    assert_eq!(count(&s, "fix_intake"), 1);
    assert_eq!(count(&s, "requests"), 0);
}

fn other(at: &str, status: &str) -> Value {
    let mut p = pipeline();
    p["id"] = json!("gitlab:pipeline:pay/api#5532");
    p["subject"] = p["id"].clone();
    p["occurred_at"] = json!(ts(at));
    if status == "failed" {
        p["kind"] = json!("pipeline.failed");
        p["fields"]["status"] = json!("failed");
    }
    p
}

fn observe(s: &mut Store, e: Value) -> i64 {
    push(s, "gitlab", vec![e], t("09:01"));
    last_change(s.connection()).unwrap()
}

fn reopen(s: Store) -> (tempfile::TempDir, Store) {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("moves.db");
    s.connection()
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    drop(s);
    (d, Store::open(&path).unwrap())
}

#[test]
fn v36_keeps_tied_observations_but_never_adopts_a_prior_success() {
    for tied in [false, true] {
        let mut s = prepare();
        choose(&mut s, "one");
        start(&mut s);
        let seq = report(&mut s);
        if tied {
            observe(&mut s, other("08:58", "failed"));
        }
        s.connection()
            .execute_batch(crate::store::proposals::tests::wire_migration::UNDO_V37)
            .unwrap();
        let (_dir, mut s) = reopen(s);
        start(&mut s);
        assert_eq!(count(&s, "fix_invalidations"), 0);
        assert_eq!(s.linked_fix(seq).unwrap().is_some(), !tied);
        report(&mut s);
        assert!(!triage(&mut s));
        assert_eq!(count(&s, "fix_intake"), 0);
        let mut fresh = other("09:00", "success");
        fresh["id"] = json!("gitlab:pipeline:pay/api#5533");
        fresh["subject"] = fresh["id"].clone();
        let new = observe(&mut s, fresh);
        assert!(triage(&mut s));
        assert_eq!(stage(&s, new), "work");
    }
}

fn ask(s: &mut Store, id: Option<&str>) {
    let mut settings = s.agent_settings().unwrap();
    settings.investigator_ask = id.into_iter().map(bridge).collect();
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
}

fn enabled(s: &mut Store, id: &str, value: bool) {
    s.set_bridge_enabled(&bridge(id), value, t("08:59"))
        .unwrap()
        .unwrap();
}

#[test]
fn each_first_observation_needs_active_intake_history_free_and_both_grants() {
    for case in [
        "inactive",
        "ask jira",
        "ask gitlab",
        "off",
        "history",
        "edited",
        "link",
        "two",
        "request",
    ] {
        let mut s = prepare();
        s.enable_fix_intake();
        if case != "inactive" {
            s.begin_intake().unwrap();
        }
        if case != "link" {
            choose(&mut s, "one");
        }
        let mut p = pipeline();
        match case {
            "ask jira" => ask(&mut s, Some("jira")),
            "ask gitlab" => ask(&mut s, Some("gitlab")),
            "off" => enabled(&mut s, "jira", false),
            "history" => {
                enabled(&mut s, "gitlab", false);
                enabled(&mut s, "gitlab", true);
            }
            "edited" => p["edited_at"] = json!(ts("08:59")),
            "request" => p["request_id"] = json!("req_01M9WPRWJ0QZ3DANRQP3HAHVDZ"),
            "two" => {
                choose(&mut s, "two");
            }
            _ => {}
        }
        observe(&mut s, p.clone());
        assert_eq!(count(&s, "fix_intake"), 0, "{case}");
        match case {
            "inactive" => {
                start(&mut s);
            }
            "link" => {
                choose(&mut s, "one");
            }
            "off" => enabled(&mut s, "jira", true),
            "ask jira" | "ask gitlab" => ask(&mut s, None),
            _ => {}
        }
        observe(&mut s, p);
        // Neither a duplicate nor a later change of the same event is fresh.
        let mut edited = pipeline();
        edited["title"] = json!("New title");
        observe(&mut s, edited);
        assert!(!triage(&mut s), "{case}");
        assert_eq!(count(&s, "fix_intake"), 0, "{case}");
    }
}

#[test]
fn intake_and_triage_rollback_together_and_neither_replay_nor_an_opinion_can_grant_work() {
    let mut s = prepare();
    choose(&mut s, "one");
    let before = start(&mut s);
    let mut mine = pipeline();
    mine["actor"] = json!({"id":"U0ZZZ","name":"zzz","is_me":true});
    let seq = observe(&mut s, mine);
    let write = TriageWrite {
        at: ts("09:00"),
        through: seq,
        events: vec![],
        record: "Mine".into(),
        decisions: Vec::new(),
    };
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE UPDATE ON agent_intake
        BEGIN SELECT raise(ABORT,'stop'); END;",
        )
        .unwrap();
    assert!(s.record_triage_with_work(&write, |_| true).is_err());
    assert_eq!(stage(&s, seq), "intake");
    assert_eq!(s.intake_cursor().unwrap(), Some(before));
    s.connection().execute_batch("DROP TRIGGER stop").unwrap();
    assert!(s.record_triage_with_work(&write, |_| false).unwrap().fixes);
    let (_dir, mut s) = reopen(s);
    assert!(s.record_triage_with_work(&write, |_| true).is_err());
    assert_eq!(stage(&s, seq), "work");
    assert_eq!(count(&s, "requests"), 0);
    let mut s = prepare();
    choose(&mut s, "one");
    start(&mut s);
    let seq = report(&mut s);
    s.record_triage_with_reviews(
        &TriageWrite {
            through: seq,
            ..write
        },
        |_| true,
    )
    .unwrap();
    assert_eq!(stage(&s, seq), "stale");
}

#[test]
fn same_clock_ownership_and_permission_switches_are_final() {
    for case in [
        "gitlab",
        "jira",
        "ask jira",
        "ask gitlab",
        "another pair",
        "close",
        "scope",
        "object",
        "transition",
        "account",
        "event kind",
    ] {
        let (mut s, seq) = ready();
        match case {
            "gitlab" | "jira" => {
                enabled(&mut s, case, false);
                enabled(&mut s, case, true);
            }
            "ask gitlab" | "ask jira" => {
                ask(&mut s, case.strip_prefix("ask "));
                ask(&mut s, None);
            }
            "another pair" | "close" => {
                let id = if case == "close" {
                    choose(&mut s, "one")
                } else {
                    choose_at(&mut s, "other", "09:01")
                };
                s.set_workstream_state(
                    &SetWorkstreamState {
                        id: id.clone(),
                        state: WorkstreamState::Done,
                    },
                    t("09:01"),
                )
                .unwrap();
                if case == "close" {
                    s.set_workstream_state(
                        &SetWorkstreamState {
                            id,
                            state: WorkstreamState::Next,
                        },
                        t("09:01"),
                    )
                    .unwrap();
                }
            }
            _ => {
                let b = bridge(if case == "object" { "gitlab" } else { "jira" });
                let h = s
                    .hellos()
                    .unwrap()
                    .into_iter()
                    .find(|x| x.bridge == b)
                    .unwrap()
                    .hello;
                let mut changed = json!(h);
                match case {
                    "scope" => changed["scopes"] = json!([]),
                    "object" => changed["request_kinds"] = json!([{"kind":"test.ping"}]),
                    "transition" => changed["action_kinds"][0]["preconditions"] = json!(["exists"]),
                    "event kind" => changed["event_kinds"] = json!(["ticket.transitioned"]),
                    _ => changed["account"]["id"] = json!("different"),
                }
                s.set_hello(&b, &serde_json::from_value(changed).unwrap(), t("09:01"))
                    .unwrap();
                s.set_hello(&b, &h, t("09:01")).unwrap();
            }
        }
        assert_eq!(stage(&s, seq), "stale", "{case}");
    }
}

#[test]
fn later_or_tied_observations_end_work_even_when_the_head_is_the_same() {
    for (at, status) in [
        ("08:58", "failed"),
        ("08:59", "failed"),
        ("08:59", "success"),
    ] {
        let (mut s, seq) = ready();
        let mut old = other("08:57", "failed");
        old["id"] = json!("gitlab:pipeline:pay/api#5530");
        old["subject"] = old["id"].clone();
        observe(&mut s, old);
        assert_eq!(stage(&s, seq), "work");
        observe(&mut s, other(at, status));
        assert_eq!(stage(&s, seq), "stale");
        report(&mut s);
        assert!(s.linked_fix(seq).unwrap().is_none());
        assert!(!triage(&mut s));
        assert_eq!(count(&s, "fix_intake"), 1);
    }
}

#[test]
fn lost_evidence_does_not_return_after_a_metadata_refresh_or_a_head_round_trip() {
    for case in [
        "refs", "status", "time", "owner", "deleted", "closed", "open", "head", "ticket",
        "assigned",
    ] {
        let (mut s, seq) = ready();
        let mut p = pipeline();
        match case {
            "refs" => p["refs"] = json!([]),
            "status" => p["fields"]["status"] = json!("failed"),
            "time" => p["occurred_at"] = json!(ts("08:57")),
            "owner" => {
                p = opening();
                p["actor"]["id"] = json!("alien");
            }
            "deleted" => p["deleted"] = json!(true),
            "open" => {
                p = opening();
                p["id"] = json!("gitlab:note:other");
            }
            "closed" | "head" => {
                p = json!({"id":"gitlab:note:later","subject":CHANGE,"kind":"change.updated",
                    "scope":"project:pay/api","occurred_at":ts("08:58")});
                p["fields"] = if case == "head" {
                    json!({"head_sha":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"})
                } else {
                    json!({"state":"merged"})
                };
            }
            _ => {
                let id = if case == "ticket" {
                    "jira:changelog:PAY-42:40210"
                } else {
                    "jira:changelog:PAY-42:40211"
                };
                push(
                    &mut s,
                    "jira",
                    vec![
                        json!({"id":id,"subject":TICKET,"kind":"ticket.assigned","scope":"project:PAY",
                            "occurred_at":ts(if case=="ticket"{"08:03"}else{"08:58"}),"fields":{"assignee":"other"}}),
                    ],
                    t("09:01"),
                );
            }
        }
        observe(&mut s, p);
        if case == "head" {
            observe(
                &mut s,
                json!({"id":"gitlab:note:back","subject":CHANGE,"kind":"change.updated",
                    "scope":"project:pay/api","occurred_at":ts("09:00"),"fields":{"head_sha":SHA}}),
            );
        }
        report(&mut s);
        assert_eq!(stage(&s, seq), "stale", "{case}");
    }
}

// Simulate the private queue's reservation. No bridge or session is involved.
fn reserve(s: &mut Store, seq: i64, gitlab: bool) -> NewRequest {
    let q = NewRequest {
        id: if gitlab {
            "req_01M9WPRWJ0QZ3DANRQP3HAHVDZ"
        } else {
            "req_01M9WPRWJ0QZ3DANRQP3HAHVDX"
        }
        .try_into()
        .unwrap(),
        bridge: bridge(if gitlab { "gitlab" } else { "jira" }),
        kind: "object".try_into().unwrap(),
        params: Default::default(),
        deadline: ts("09:20"),
    };
    s.new_request(&q, t("09:00")).unwrap();
    let stmt = if gitlab {
        "UPDATE fix_intake SET change_id=?1,waiting=?1,stage='waiting' WHERE seq=?2 AND stage='work'"
    } else {
        "UPDATE fix_intake SET ticket_id=?1,waiting=?1,stage='waiting' WHERE seq=?2 AND stage='work'"
    };
    assert_eq!(
        s.connection()
            .execute(stmt, rusqlite::params![q.id.as_str(), seq])
            .unwrap(),
        1
    );
    q
}

fn settle(s: &mut Store, q: &NewRequest, valid: bool, at: &str) {
    let outcome: RequestOutcome = serde_json::from_value(json!({
        "request_id":q.id,"at":ts("09:01"),"status":"completed",
        "result":{"ref":if q.bridge==bridge("gitlab"){CHANGE}else{TICKET}}
    }))
    .unwrap();
    let check = if valid {
        ResultCheck::Valid
    } else {
        ResultCheck::Invalid("invalid object".into())
    };
    s.record_outcome(&q.bridge, &outcome, &check, t(at))
        .unwrap();
}

#[test]
fn first_settlement_only_ever_wakes_a_current_and_unexpired_reservation() {
    for (case, expected) in [
        ("expired", "expired"),
        ("deadline", "expired"),
        ("bad", "failed"),
        ("unavailable", "failed"),
        ("revoked", "stale"),
        ("superseded", "stale"),
        ("ok", "work"),
    ] {
        let (mut s, seq) = ready();
        let q = reserve(&mut s, seq, true);
        let (_dir, mut s) = reopen(s);
        assert_eq!(stage(&s, seq), "waiting");
        match case {
            "expired" => assert_eq!(s.expire_requests(t("09:20")).unwrap(), vec![q.id.clone()]),
            "unavailable" => s
                .request_failed(
                    &q.id,
                    &ErrorDetail::new(ErrorCode::Unavailable, "failed"),
                    t("09:01"),
                )
                .unwrap(),
            "revoked" => ask(&mut s, Some("jira")),
            "superseded" => {
                observe(&mut s, other("08:58", "failed"));
            }
            _ => {}
        }
        settle(
            &mut s,
            &q,
            case != "bad",
            if matches!(case, "expired" | "deadline") {
                "09:20"
            } else {
                "09:01"
            },
        );
        let (_dir, mut s) = reopen(s);
        settle(&mut s, &q, true, "09:02");
        assert_eq!(stage(&s, seq), expected, "{case}");
        assert_eq!(count(&s, "requests"), 1);
    }
}

#[test]
fn a_late_invalidation_keeps_both_reads_and_the_original_card() {
    let (mut s, seq) = ready();
    let change = reserve(&mut s, seq, true);
    settle(&mut s, &change, true, "09:01");
    let ticket = reserve(&mut s, seq, false);
    settle(&mut s, &change, true, "09:02");
    assert_eq!(stage(&s, seq), "waiting");
    settle(&mut s, &ticket, true, "09:03");
    assert_eq!(stage(&s, seq), "work");
    let id = suggestion(&mut s, 1);
    s.connection()
        .execute(
            "UPDATE fix_intake SET stage='proposed',proposal=?1 WHERE seq=?2",
            rusqlite::params![id.as_str(), seq],
        )
        .unwrap();
    assert_eq!(count(&s, "fix_invalidations"), 0);
    // A settings change leaves its mark for the next wake, even across restart.
    enabled(&mut s, "gitlab", false);
    let (_dir, s) = reopen(s);
    assert_eq!(count(&s, "fix_invalidations"), 1);
    assert_eq!(
        s.connection()
            .execute(
                "DELETE FROM fix_invalidations WHERE proposal=?1",
                [id.as_str()]
            )
            .unwrap(),
        1
    );
    // Rechecking an already stale card after consumption is quiet.
    s.connection()
        .execute("UPDATE fix_intake SET stage='stale' WHERE seq=?1", [seq])
        .unwrap();
    assert_eq!(count(&s, "fix_invalidations"), 0);
    assert_eq!(stage(&s, seq), "stale");
    assert!(
        s.connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM fix_intake f JOIN proposals p ON p.id=f.proposal
         WHERE f.seq=?1 AND f.proposal=?2 AND p.state_name='pending'
         AND f.change_id=?3 AND f.ticket_id=?4 AND f.waiting IS NULL)",
                rusqlite::params![seq, id.as_str(), change.id.as_str(), ticket.id.as_str()],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert!(
        s.connection()
            .execute("UPDATE fix_intake SET proposal=NULL WHERE seq=?1", [seq])
            .is_err()
    );
}

#[test]
fn a_new_head_can_start_once_after_the_superseded_one() {
    let (mut s, seq) = ready();
    let sha = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    observe(
        &mut s,
        json!({"id":"gitlab:note:push","subject":CHANGE,"kind":"change.updated",
             "scope":"project:pay/api","occurred_at":ts("08:59"),"fields":{"head_sha":sha}}),
    );
    let before = last_change(s.connection()).unwrap();
    let mut success = other("09:00", "success");
    success["fields"]["sha"] = json!(sha);
    let next = observe(&mut s, success);
    let work = s
        .record_triage_with_work(
            &TriageWrite {
                at: ts("09:00"),
                through: before,
                events: vec![],
                record: "opaque".into(),
                decisions: Vec::new(),
            },
            |_| false,
        )
        .unwrap();
    assert!(!work.fixes);
    assert_eq!(stage(&s, seq), "stale");
    assert_eq!(stage(&s, next), "intake");
    assert!(triage(&mut s));
    assert_eq!(stage(&s, next), "work");
    assert_eq!(count(&s, "fix_intake"), 2);
}

#[test]
fn the_second_pair_becoming_active_or_a_permission_loss_before_commit_is_final() {
    for permission in [true, false] {
        let mut s = prepare();
        choose(&mut s, "one");
        let other = choose(&mut s, "other");
        s.set_workstream_state(
            &SetWorkstreamState {
                id: other.clone(),
                state: WorkstreamState::Archived,
            },
            t("08:45"),
        )
        .unwrap();
        start(&mut s);
        let seq = report(&mut s);
        assert_eq!(stage(&s, seq), "intake");
        if permission {
            ask(&mut s, Some("gitlab"));
            ask(&mut s, None);
        } else {
            for state in [WorkstreamState::Next, WorkstreamState::Done] {
                s.set_workstream_state(
                    &SetWorkstreamState {
                        id: other.clone(),
                        state,
                    },
                    t("08:59"),
                )
                .unwrap();
            }
        }
        assert!(s.linked_fix(seq).unwrap().is_some());
        assert!(!triage(&mut s));
        assert_eq!(stage(&s, seq), "stale");
    }
}

#[test]
fn an_agents_off_restart_never_stamps_a_pipeline_for_a_later_worker() {
    let mut s = prepare();
    choose(&mut s, "one");
    let (dir, mut s) = reopen(s);
    let path = dir.path().join("moves.db");
    let cursor = start(&mut s);
    drop(s);

    // The cursor survives while the process that started it has gone.
    let mut off = Store::open(&path).unwrap();
    let seq = report(&mut off);
    assert!(off.linked_fix(seq).unwrap().is_some());
    let stamps = count(&off, "fix_intake");
    drop(off);

    let mut later = Store::open(&path).unwrap();
    assert_eq!(start(&mut later), cursor);
    report(&mut later);
    assert_eq!((stamps, triage(&mut later)), (0, false));
    assert_eq!(count(&later, "fix_intake"), 0);

    // A different fresh report after activation is still eligible.
    later.enable_fix_intake();
    let fresh = observe(&mut later, other("09:00", "success"));
    assert!(triage(&mut later));
    assert_eq!(stage(&later, fresh), "work");
}

#[test]
fn commitments_only_triage_cannot_queue_a_move() {
    let mut s = prepare();
    choose(&mut s, "one");
    s.begin_intake().unwrap();
    let seq = report(&mut s);
    assert!(s.linked_fix(seq).unwrap().is_some());
    assert_eq!((count(&s, "fix_intake"), triage(&mut s)), (0, false));
    assert_eq!(s.intake_cursor().unwrap(), Some(seq));
}

#[test]
fn restarting_without_the_worker_preserves_queued_work_and_observes_new_evidence() {
    let (s, seq) = ready();
    let (dir, mut off) = reopen(s);
    let path = dir.path().join("moves.db");
    assert_eq!(stage(&off, seq), "work");
    report(&mut off);
    assert_eq!(stage(&off, seq), "work");
    let mut worker = Store::open(&path).unwrap();
    start(&mut worker);
    assert_eq!(stage(&worker, seq), "work");

    // Enabling the second handle does not grant the first one authority.
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    observe(
        &mut off,
        json!({"id":"gitlab:note:new","subject":CHANGE,
        "kind":"change.updated","scope":"project:pay/api","occurred_at":ts("08:59"),
        "fields":{"head_sha":sha}}),
    );
    assert_eq!(stage(&worker, seq), "stale");
    let mut p = other("09:00", "success");
    p["fields"]["sha"] = json!(sha);
    let incoming = observe(&mut off, p);
    assert!(worker.linked_fix(incoming).unwrap().is_some());
    assert!(!triage(&mut worker));
    assert_eq!(count(&worker, "fix_intake"), 1);
}

#[test]
fn an_off_worker_still_vetoes_a_tied_pipeline_and_never_promotes_uncommitted_work() {
    let (s, seq) = ready();
    let (_dir, mut off) = reopen(s);
    observe(&mut off, other("08:58", "failed"));
    assert_eq!(stage(&off, seq), "stale");
    assert!(off.linked_fix(seq).unwrap().is_none());

    let mut s = prepare();
    choose(&mut s, "one");
    start(&mut s);
    let seq = report(&mut s);
    assert_eq!(stage(&s, seq), "intake");
    let (_dir, mut off) = reopen(s);
    off.begin_intake().unwrap();
    assert!(!triage(&mut off));
    assert_eq!(stage(&off, seq), "stale");
}

#[test]
fn only_a_published_move_marks_the_inbox_and_rollback_restores_both_rows() {
    let (mut s, seq) = ready();
    let id = suggestion(&mut s, 1);
    let db = s.connection();
    db.execute_batch("SAVEPOINT before_card").unwrap();
    db.execute("UPDATE fix_intake SET stage='stale' WHERE seq=?1", [seq])
        .unwrap();
    assert_eq!(count(&s, "fix_invalidations"), 0);
    db.execute_batch("ROLLBACK TO before_card; RELEASE before_card")
        .unwrap();

    db.execute(
        "UPDATE fix_intake SET stage='proposed',proposal=?1 WHERE seq=?2",
        rusqlite::params![id.as_str(), seq],
    )
    .unwrap();
    db.execute_batch("SAVEPOINT before_loss").unwrap();
    db.execute("UPDATE fix_intake SET stage='stale' WHERE seq=?1", [seq])
        .unwrap();
    assert_eq!(count(&s, "fix_invalidations"), 1);
    db.execute_batch("ROLLBACK TO before_loss; RELEASE before_loss")
        .unwrap();
    assert_eq!(stage(&s, seq), "proposed");
    assert_eq!(count(&s, "fix_invalidations"), 0);

    // A second reason to invalidate cannot displace an undrained mark.
    db.execute(
        "INSERT INTO fix_invalidations(proposal) VALUES(?1)",
        [id.as_str()],
    )
    .unwrap();
    enabled(&mut s, "jira", false);
    assert_eq!(stage(&s, seq), "stale");
    assert_eq!(count(&s, "fix_invalidations"), 1);
}
