mod request;
use super::*;
use crate::store::{
    IncidentClaim, IncidentClaimed, IncidentEnd, IncidentEvidence, IncidentKey, IncidentPlan,
    LedgerCharge, LedgerReservation, MayPropose, NewAsk, RunOutcome, SessionRecord,
};
use armageddon_proto::{
    StandardRequestKind, Timestamp,
    local_api::{
        agents::{
            Failure, Held, SessionState,
            asks::{Answer, AskBrief, AskState, AskWhat, Call, Cut, Permission, PermissionChoice},
            settings::RoleSettings,
        },
        proposals::AgentRole,
    },
};
const LEDGER: &str = "01234567-8910-7abc-bdef-0123456789ab";
fn at(time: &str) -> Timestamp {
    t(time).into()
}
fn role(s: &Store) -> RoleSettings {
    s.agent_settings()
        .unwrap()
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Investigator)
        .unwrap()
}
fn candidate(e: &IncidentEvidence, role: &RoleSettings, n: u64) -> SessionRecord {
    SessionRecord {
        id: crate::ids::session_id(t("11:25")).unwrap(),
        role: AgentRole::Investigator,
        workstream: Some(e.workstream.clone()),
        thread: None,
        proposes: MayPropose::Any,
        cwd: "incident".into(),
        claude: format!("01234567-8910-4abc-bdef-{n:012x}"),
        model: role.model.clone(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at("11:25"),
        },
        started_at: at("11:25"),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    }
}
fn claim(s: &mut Store, key: &IncidentKey) -> IncidentClaim {
    let role = role(s);
    let IncidentClaimed::New(c, saved) = s
        .claim_incident(key, &role, at("11:25"), |e| {
            Ok((candidate(e, &role, key.generation), None))
        })
        .unwrap()
    else {
        panic!("expected new claim")
    };
    assert!(saved.brief.automatic_incident && !saved.brief.automatic_review);
    assert!(s.incident_claim(&c.session).unwrap().as_ref() == Some(&*c));
    *c
}
fn reserve(s: &mut Store, c: &IncidentClaim) -> (String, SessionRecord) {
    s.ledger_reserve(&LedgerReservation {
        run: LEDGER.into(),
        role: AgentRole::Investigator,
        most: Some(0),
        at: at("11:26"),
        session: Some(c.claude.clone()),
    })
    .unwrap();
    let r = s.agent_session_record(&c.session).unwrap().unwrap().record;
    (
        format!("{}/{LEDGER}", c.session),
        SessionRecord {
            state: SessionState::Working { doing: None },
            running_since: Some(at("11:26")),
            ..r
        },
    )
}
fn plan() -> IncidentPlan {
    IncidentPlan {
        request: crate::ids::request_id(t("11:26")).unwrap(),
        deadline: at("11:30"),
    }
}
fn launch(s: &mut Store, c: &IncidentClaim) -> (String, SessionRecord) {
    let (run, r) = reserve(s, c);
    let p = c.mapping_id.as_ref().map(|_| plan());
    let j = s
        .begin_incident(c, &run, &r, at("11:26"), p.as_ref())
        .unwrap()
        .unwrap();
    assert!(j.saved.brief.automatic_incident);
    assert_eq!(
        j.evidence.mapping.as_ref().map(|m| &m.id),
        c.mapping_id.as_ref()
    );
    (run, r)
}
fn finish(r: &SessionRecord, end: IncidentEnd) -> SessionRecord {
    let done = |summary: &str| SessionState::Done {
        summary: Some(summary.to_owned()),
    };
    let state = match end {
        IncidentEnd::Failed => SessionState::Failed {
            why: Failure::Error {
                text: "Could not complete this investigation.".into(),
            },
            retry: false,
        },
        IncidentEnd::Interrupted => SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        },
        IncidentEnd::Stopped => SessionState::Stopped,
        IncidentEnd::Denied => done("Search declined."),
        IncidentEnd::Expired => done("Search permission expired."),
        IncidentEnd::Observed => done("Alert observed. No search configured."),
    };
    SessionRecord {
        state,
        ended_at: Some(at("11:31")),
        cost_micros: Some(0),
        ran_ms: if r.running_since.is_some() {
            300_000
        } else {
            0
        },
        running_since: None,
        ..r.clone()
    }
}
fn charge(s: &mut Store, failed: bool) {
    s.ledger_charge(
        LEDGER,
        &LedgerCharge {
            usd: 0,
            session_total: Some(0),
            estimated: false,
            at: at("11:31"),
            failed,
        },
    )
    .unwrap();
}
#[test]
fn v39_keeps_the_exact_investigation_and_its_one_owner_after_a_lost_reply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v39.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let k = live(&mut s);
    let e = s.incident_evidence(&k, t("11:25")).unwrap().unwrap();
    let mut ordinary = candidate(&e, &role(&s), 99);
    ordinary.host = r#"{"automatic_incident":true}"#.into();
    s.save_session(&ordinary, at("11:25")).unwrap();
    s.connection()
        .execute_batch(wire_migration::UNDO_V40)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 39);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert!(
        !s.session_brief(&ordinary.id)
            .unwrap()
            .unwrap()
            .automatic_incident
    );
    assert_eq!(s.open_agent_sessions().unwrap().len(), 1);
    let c = claim(&mut s, &k);
    assert_eq!(c.workstream, e.workstream);
    let (run, r) = launch(&mut s, &c);
    assert!(s.run_of(&run).unwrap().is_none());
    assert_eq!(s.interrupt_runs().unwrap().runs, 0);
    assert!(
        s.begin_incident(&c, &run, &r, at("11:26"), None)
            .unwrap()
            .is_none()
    );
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert!(s.incident_work(None, 1).unwrap().keys.is_empty());
    let p = s.pending_incidents(None, 8).unwrap().pop().unwrap();
    assert!(p.claim == c && p.run.as_ref() == Some(&run) && p.waiting.is_none());
    assert_eq!(s.open_agent_sessions().unwrap()[0].record.id, ordinary.id);
    charge(&mut s, false);
    let done = finish(&r, IncidentEnd::Observed);
    let failed = finish(&r, IncidentEnd::Failed);
    let closed = s
        .close_incident(
            &c,
            Some(&run),
            IncidentEnd::Observed,
            &done,
            Some(&failed),
            at("11:31"),
        )
        .unwrap();
    assert_eq!(closed.saved.unwrap().brief.state, done.state);
    assert!(
        s.agent_session(&c.session)
            .unwrap()
            .unwrap()
            .head
            .automatic_incident
    );
    assert!(s.pending_incidents(None, 1).unwrap().is_empty());
    s.forget_bridge(&k.bridge, t("11:32")).unwrap();
    assert!(
        s.close_incident(
            &c,
            Some(&run),
            IncidentEnd::Observed,
            &done,
            Some(&failed),
            at("11:33")
        )
        .unwrap()
        .saved
        .is_none()
    );
    assert!(
        matches!(s.claim_incident(&k,&c.role,at("11:33"),|_|panic!()).unwrap(),IncidentClaimed::Existing(id) if id==c.session)
    );
    assert_eq!(count(&s, "requests"), 0);
}

fn configured(s: &mut Store) -> (IncidentClaim, String, SessionRecord, NewAsk) {
    configured_with(s, &mut |_, _| {})
}
fn configured_with(
    s: &mut Store,
    hook: &mut dyn FnMut(&mut Store, &str),
) -> (IncidentClaim, String, SessionRecord, NewAsk) {
    add(s);
    let mut settings = s.agent_settings().unwrap();
    settings.investigator_ask = vec![bridge("splunk")];
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
    let k = live_with(s, hook);
    let c = claim(s, &k);
    hook(s, "claimed");
    let (run, r) = launch(s, &c);
    let key = s
        .connection()
        .query_row("SELECT search_key FROM incident_sessions", [], |r| r.get(0))
        .unwrap();
    let params = armageddon_proto::jcs::to_string(
        &json!({"query":format!("  {QUERY} "),"scope":SCOPE,"limit":50}),
    )
    .unwrap();
    let why = format!(
        "Check {SUBJECT} for Checkout p95 (ms), every 60 seconds from {} up to but excluding {}. Saved search revision {}.",
        at("11:19"),
        at("11:24"),
        c.mapping_revision.unwrap()
    );
    let what = AskWhat::Permission(Permission {
        tool: Cut::new("mcp__armageddon__bridge_request", 64),
        display_name: None,
        call: Call::Bridge {
            bridge: k.bridge,
            kind: StandardRequestKind::Search.into(),
            params,
            why: Cut::new(&why, 1024),
        },
        always_allow: None,
    });
    let ask = NewAsk {
        id: crate::ids::ask_id(t("11:26")).unwrap(),
        session: c.session.clone(),
        key,
        what,
        rule: None,
        asked_at: at("11:26"),
        by_rule: false,
    };
    (c, run, r, ask)
}

fn waiting(r: &SessionRecord, a: &NewAsk) -> SessionRecord {
    SessionRecord {
        state: SessionState::NeedsYou {
            ask: Box::new(AskBrief {
                id: a.id.clone(),
                what: a.what.clone(),
            }),
        },
        ..r.clone()
    }
}

#[test]
fn a_waiting_ask_outlives_removal_and_only_interruption_can_recover_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("waiting.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, r, a) = configured(&mut s);
    let saved = s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    assert!(saved.session.unwrap().automatic_incident);
    s.forget_bridge(&c.key.bridge, t("11:27")).unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.interrupt_runs().unwrap().runs, 0);
    let p = s.pending_incidents(None, 8).unwrap().pop().unwrap();
    assert!(p.claim == c);
    assert_eq!(p.waiting.as_deref(), Some(&saved.ask));
    let stopped = finish(&r, IncidentEnd::Interrupted);
    let closed = s
        .close_incident(
            &c,
            Some(&run),
            IncidentEnd::Interrupted,
            &stopped,
            None,
            at("11:31"),
        )
        .unwrap();
    assert_eq!(closed.saved.unwrap().asks.removed.len(), 1);
    assert_eq!(closed.entries.len(), 1);
    assert_eq!(closed.entries[0].at, a.asked_at);
    assert_eq!(
        s.agent_session(&c.session).unwrap().unwrap().entries,
        closed.entries
    );
    assert!(s.pending_incidents(None, 1).unwrap().is_empty());
}

#[test]
fn a_claim_never_trusts_an_altered_observation_registration_or_generation() {
    for path in ["$.alert.value", "$.registration[0]", "$.key.generation"] {
        let mut s = ready();
        let k = live(&mut s);
        let c = claim(&mut s, &k);
        // Simulate corruption even beyond the write-once SQL guard.
        s.connection()
            .execute_batch("DROP TRIGGER incident_binding_fixed")
            .unwrap();
        s.connection()
            .execute(
                "UPDATE incident_sessions SET binding=json_set(binding,?1,(json_extract(binding,?1)+1)%256)",
                [path],
            )
            .unwrap();
        assert!(s.pending_incidents(None, 8).is_err(), "{path}");
        assert!(s.incident_claim(&c.session).is_err(), "{path}");
    }
}

#[test]
fn the_exact_request_alone_can_wait_and_the_deadline_and_mapping_never_move() {
    let mut s = ready();
    let (c, run, r, a) = configured(&mut s);
    let mut changed = c.clone();
    changed.mapping_id = None;
    let next = plan();
    assert!(
        s.begin_incident(&changed, &run, &r, at("11:26"), Some(&next))
            .unwrap()
            .is_none()
    );
    assert!(
        s.begin_incident(&c, &run, &r, at("11:26"), Some(&next))
            .unwrap()
            .is_none()
    );
    for case in ["rule", "by_rule", "query", "key", "time", "kind", "another"] {
        let mut b = a.clone();
        let AskWhat::Permission(p) = &mut b.what else {
            panic!()
        };
        let Call::Bridge {
            params,
            kind,
            bridge: target,
            ..
        } = &mut p.call
        else {
            panic!()
        };
        match case {
            "rule" => b.rule = Some("{}".into()),
            "by_rule" => b.by_rule = true,
            "query" => params.push('!'),
            "key" => b.key.push('x'),
            "time" => b.asked_at = at("11:27"),
            "kind" => *kind = StandardRequestKind::Object.into(),
            _ => *target = bridge("another"),
        }
        assert!(
            s.ask_incident(&b, &waiting(&r, &b), at("11:27")).is_err(),
            "{case}"
        );
    }
    assert_eq!(count(&s, "agent_asks"), 0);
    let w = waiting(&r, &a);
    assert!(s.ask(&a, Some(&w)).is_err());
    assert!(s.ask_incident(&a, &w, at("11:30")).is_err());
    s.ask_incident(&a, &w, at("11:27")).unwrap();
    assert!(s.ask_incident(&a, &w, at("11:27")).is_err());
    assert!(
        s.answer_incident(
            &a.id,
            &Answer::Permission(PermissionChoice::AlwaysAllow),
            at("11:27"),
            &r
        )
        .is_err()
    );
    let yes = Answer::Permission(PermissionChoice::AllowOnce);
    assert!(s.answer_ask(&a.id, &yes, at("11:27"), &r).is_err());
    assert!(s.withdraw_ask(&a.id, at("11:27"), Some(&r)).is_err());
    assert!(s.expire_ask(&a.id, at("11:27"), Some(&r)).is_err());
    for time in ["11:25", "11:30"] {
        assert!(s.answer_incident(&a.id, &yes, at(time), &r).is_err());
    }
    let saved = s.answer_incident(&a.id, &yes, at("11:28"), &r).unwrap();
    assert!(matches!(saved.ask.state, AskState::Answered { .. }));
    assert!(s.answer_incident(&a.id, &yes, at("11:28"), &r).is_err());
    assert!(s.ask_incident(&a, &w, at("11:28")).is_err());
    assert_eq!(count(&s, "agent_asks"), 1);
    assert_eq!(count(&s, "agent_rules"), 0);
    assert_eq!(count(&s, "requests"), 0);
    charge(&mut s, false);
    let failed = finish(&r, IncidentEnd::Failed);
    for end in [
        IncidentEnd::Observed,
        IncidentEnd::Denied,
        IncidentEnd::Expired,
    ] {
        assert!(
            s.close_incident(
                &c,
                Some(&run),
                end,
                &finish(&r, end),
                Some(&failed),
                at("11:31")
            )
            .is_err()
        );
    }
}

#[test]
fn an_incident_answer_queued_across_the_deadline_leaves_the_permission_waiting() {
    for now in ["11:30", "11:31", "11:27"] {
        let mut s = ready();
        let (_, _, r, a) = configured(&mut s);
        let w = waiting(&r, &a);
        let original = s.ask_incident(&a, &w, at("11:26")).unwrap();
        let yes = Answer::Permission(PermissionChoice::AllowOnce);
        assert!(
            s.answer_incident_at(&a.id, &yes, at("11:28"), &r, at(now))
                .is_err(),
            "{now}"
        );
        let pending = s.pending_incidents(None, 1).unwrap().pop().unwrap();
        assert_eq!(pending.waiting.as_deref(), Some(&original.ask));
        assert_eq!(pending.record.record.state, w.state);
        assert_eq!(count(&s, "requests"), 0);
    }
}

#[test]
fn incident_evidence_must_hold_at_both_the_command_and_writer_times() {
    for eligible_at_command in [false, true] {
        let mut s = ready();
        let (c, _, r, a) = configured(&mut s);
        s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
        if eligible_at_command {
            // Make the observation expire while the permission still has time.
            s.connection()
                .execute(
                    "UPDATE incident_intake SET expires=?1",
                    [crate::store::time::to_ns(at("11:28")).unwrap()],
                )
                .unwrap();
        } else {
            let mut duplicate = alert("a", "11:21");
            duplicate["observed_at"] = json!(t("11:28"));
            results::push(&mut s, "splunk", vec![duplicate], t("11:28"));
        }
        for (time, expected) in [
            ("11:27", eligible_at_command),
            ("11:29", !eligible_at_command),
        ] {
            assert_eq!(
                s.incident_evidence(&c.key, t(time)).unwrap().is_some(),
                expected
            );
        }
        let yes = Answer::Permission(PermissionChoice::AllowOnce);
        assert!(
            s.answer_incident_at(&a.id, &yes, at("11:27"), &r, at("11:29"))
                .is_err()
        );
        assert!(s.pending_incidents(None, 1).unwrap()[0].waiting.is_some());
    }
}

#[test]
fn a_timely_incident_answer_records_the_command_time_after_queueing() {
    let mut s = ready();
    let (_, _, r, a) = configured(&mut s);
    s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    let yes = Answer::Permission(PermissionChoice::AllowOnce);
    let saved = s
        .answer_incident_at(&a.id, &yes, at("11:27"), &r, at("11:29"))
        .unwrap();
    assert_eq!(
        saved.ask.state,
        AskState::Answered {
            answer: yes,
            at: at("11:27")
        }
    );
    assert!(s.pending_incidents(None, 1).unwrap()[0].waiting.is_none());
}

#[test]
fn the_host_can_expire_an_incident_permission_before_the_search_deadline() {
    let mut s = ready();
    let (c, run, r, a) = configured(&mut s);
    s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    let expired = s.expire_incident(&a.id, at("11:27"), &r).unwrap();
    assert_eq!(expired.ask.state, AskState::Expired { at: at("11:27") });
    let yes = Answer::Permission(PermissionChoice::AllowOnce);
    assert!(
        s.answer_incident_at(&a.id, &yes, at("11:27"), &r, at("11:28"))
            .is_err()
    );
    charge(&mut s, true);
    let done = finish(&r, IncidentEnd::Expired);
    let failed = finish(&r, IncidentEnd::Failed);
    let out = s
        .close_incident(
            &c,
            Some(&run),
            IncidentEnd::Expired,
            &done,
            Some(&failed),
            at("11:31"),
        )
        .unwrap();
    assert_eq!(out.saved.unwrap().brief.state, done.state);
    assert_eq!(out.entries.len(), 1);
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn a_denial_or_expiry_is_recorded_once_with_the_original_ask_even_after_rollback() {
    for end in [IncidentEnd::Denied, IncidentEnd::Expired] {
        let mut s = ready();
        let (c, run, r, a) = configured(&mut s);
        s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
        if end == IncidentEnd::Denied {
            s.answer_incident(
                &a.id,
                &Answer::Permission(PermissionChoice::Deny),
                at("11:27"),
                &r,
            )
            .unwrap();
        } else {
            s.expire_incident(&a.id, at("11:30"), &r).unwrap();
        }
        assert!(s.pending_incidents(None, 1).unwrap()[0].waiting.is_none());
        charge(&mut s, true);
        let failed = finish(&r, IncidentEnd::Failed);
        let done = finish(&r, end);
        let close = |s: &mut Store| {
            s.close_incident(&c, Some(&run), end, &done, Some(&failed), at("11:31"))
        };
        s.connection().execute_batch("CREATE TEMP TRIGGER late BEFORE UPDATE OF terminal ON incident_sessions BEGIN SELECT RAISE(ABORT,'late'); END;").unwrap();
        assert!(close(&mut s).is_err());
        assert_eq!(s.pending_incidents(None, 1).unwrap().len(), 1);
        assert_eq!(count(&s, "agent_entries"), 0);
        s.connection().execute_batch("DROP TRIGGER late").unwrap();
        let out = close(&mut s).unwrap();
        assert_eq!(out.saved.unwrap().brief.state, done.state);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].at, a.asked_at);
        assert!(close(&mut s).unwrap().entries.is_empty());
        assert_eq!(count(&s, "agent_entries"), 1);
    }
}

#[test]
fn ordinary_paths_cannot_start_replay_or_end_an_investigation() {
    let mut s = ready();
    let k = live(&mut s);
    let c = claim(&mut s, &k);
    let id = &c.session;
    let queued = s.agent_session_record(id).unwrap().unwrap().record;
    assert!(s.save_session(&queued, at("11:26")).is_err());
    assert!(s.start_run(id, "ordinary", at("11:26")).is_err());
    let (run, r) = launch(&mut s, &c);
    assert!(
        s.end_run(id, RunOutcome::Stopped, at("11:31"), None)
            .is_err()
    );
    assert!(s.save_session(&r, at("11:26")).is_err());
    assert!(s.run_of(&run).unwrap().is_none());
    let params = dev(&previews()[0], "same");
    let drafter = agent::drafter(&mut s, "11:10", None);
    s.propose_as_agent(&drafter.id, &params, &Accept, t("11:25"))
        .unwrap();
    let before = dump(&s);
    assert_invalid_at(
        s.propose_as_agent(id, &params, &Accept, t("11:26")),
        "session",
    );
    assert_eq!(dump(&s), before);
    let end = finish(&r, IncidentEnd::Stopped);
    s.close_incident(
        &c,
        Some(&run),
        IncidentEnd::Stopped,
        &end,
        None,
        at("11:31"),
    )
    .unwrap();
    charge(&mut s, false);
    let ok = finish(&r, IncidentEnd::Observed);
    assert!(
        s.close_incident(
            &c,
            Some(&run),
            IncidentEnd::Observed,
            &ok,
            Some(&finish(&r, IncidentEnd::Failed)),
            at("11:31")
        )
        .is_err()
    );
    assert!(s.save_session(&queued, at("11:32")).is_err());
    assert_eq!(
        s.session_brief(id).unwrap().unwrap().state,
        SessionState::Stopped
    );
}

#[test]
fn concurrent_claims_share_one_owner_and_a_late_error_never_consumes_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let k = live(&mut s);
    let mut other = Store::open(&path).unwrap();
    start(&mut other);
    let role = role(&s);
    let attempt = |s: &mut Store, n: u64| {
        s.claim_incident(&k, &role, at("11:25"), |e| {
            Ok((candidate(e, &role, n), None))
        })
    };
    s.connection().execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE OF owner_digest ON incident_intake BEGIN SELECT RAISE(ABORT,'late'); END;").unwrap();
    assert!(attempt(&mut s, 1).is_err());
    assert_eq!(count(&s, "agent_sessions"), 0);
    assert_eq!(count(&s, "incident_sessions"), 0);
    assert_eq!(s.incident_work(None, 1).unwrap().keys.len(), 1);
    s.connection().execute_batch("DROP TRIGGER fail").unwrap();
    std::thread::scope(|scope| {
        let one = scope.spawn(|| attempt(&mut s, 2));
        let two = attempt(&mut other, 3).unwrap();
        match (one.join().unwrap().unwrap(), two) {
            (IncidentClaimed::New(c, _), IncidentClaimed::Existing(id))
            | (IncidentClaimed::Existing(id), IncidentClaimed::New(c, _)) => {
                assert_eq!(c.session, id)
            }
            _ => panic!("expected one new claim"),
        }
    });
    let mut wrong = k;
    wrong.subject = "splunk:search:wrong/mr".parse().unwrap();
    assert!(
        s.claim_incident(&wrong, &role, at("11:26"), |_| panic!())
            .is_err()
    );
    assert_eq!(count(&s, "agent_sessions"), 1);
}

#[test]
fn only_an_exact_zero_reservation_can_open_a_run_and_its_write_is_atomic() {
    for case in [
        "amount",
        "uncapped",
        "wrong_role",
        "another",
        "closed",
        "wrong_run",
        "duplicate",
        "rollback",
        "mapping",
        "stale",
        "unconfigured",
    ] {
        let mut s = ready();
        if case == "mapping" {
            add(&mut s);
        }
        let k = live(&mut s);
        let c = claim(&mut s, &k);
        let (mut run, r) = reserve(&mut s, &c);
        let sql = match case {
            "amount" => "UPDATE agent_ledger SET most=1",
            "uncapped" => "UPDATE agent_ledger SET most=NULL",
            "wrong_role" => "UPDATE agent_ledger SET role='assistant'",
            "another" => "UPDATE agent_ledger SET session='another'",
            "closed" => {
                charge(&mut s, false);
                ""
            }
            "wrong_run" => {
                run = format!("other/{LEDGER}");
                ""
            }
            "duplicate" => {
                s.ledger_reserve(&LedgerReservation {
                    run: "other".into(),
                    role: AgentRole::Investigator,
                    session: Some(c.claude.clone()),
                    at: at("11:26"),
                    most: Some(0),
                })
                .unwrap();
                ""
            }
            "rollback" => {
                "CREATE TEMP TRIGGER late BEFORE UPDATE ON agent_sessions BEGIN SELECT RAISE(ABORT,'late'); END;"
            }
            "stale" => {
                let mut e = alert("a", "11:21");
                e["fields"]["value"] = json!(999);
                push(&mut s, e);
                ""
            }
            _ => "",
        };
        s.connection().execute_batch(sql).unwrap();
        let p = (case == "unconfigured").then(plan);
        let result = s.begin_incident(&c, &run, &r, at("11:26"), p.as_ref());
        if case == "rollback" {
            assert!(result.is_err())
        } else {
            assert!(result.unwrap().is_none(), "{case}")
        }
        assert_eq!(count(&s, "agent_runs"), 0);
        assert!(s.pending_incidents(None, 8).unwrap()[0].run.is_none());
    }
}

#[test]
fn a_bad_charge_or_stale_observation_closes_as_failure_without_publication() {
    for case in [
        "unset",
        "amount",
        "failed",
        "missing_total",
        "estimated",
        "stale",
        "resolved",
        "expired",
        "removed",
    ] {
        let mut s = ready();
        let k = live(&mut s);
        let c = claim(&mut s, &k);
        let (run, r) = launch(&mut s, &c);
        let mut now = at("11:31");
        if case != "unset" {
            charge(&mut s, case == "failed");
        }
        match case {
            "amount" => s
                .connection()
                .execute_batch("UPDATE agent_ledger SET usd=1")
                .unwrap(),
            "estimated" => s
                .connection()
                .execute_batch("UPDATE agent_ledger SET estimated=1")
                .unwrap(),
            "missing_total" => s
                .connection()
                .execute_batch("UPDATE agent_ledger SET session_total=NULL")
                .unwrap(),
            "stale" => {
                let mut e = alert("a", "11:21");
                e["fields"]["threshold"] = json!(0);
                push(&mut s, e);
            }
            "resolved" => {
                let mut e = alert("resolved", "11:22");
                e["kind"] = json!("alert.resolved");
                push(&mut s, e);
            }
            "expired" => now = at("11:51"),
            "removed" => {
                s.forget_bridge(&k.bridge, t("11:29")).unwrap();
            }
            _ => {}
        }
        let done = finish(&r, IncidentEnd::Observed);
        let mut failed = finish(&r, IncidentEnd::Failed);
        failed.host = r#"{"failed":true}"#.into();
        let closed = s
            .close_incident(
                &c,
                Some(&run),
                IncidentEnd::Observed,
                &done,
                Some(&failed),
                now,
            )
            .unwrap();
        assert_eq!(closed.saved.unwrap().brief.state, failed.state, "{case}");
        assert_eq!(
            s.agent_session_record(&c.session).unwrap().unwrap().record,
            failed
        );
        assert!(closed.entries.is_empty());
        assert_eq!(count(&s, "requests"), 0);
    }
}

#[test]
fn recovery_skips_closed_owners_and_interrupts_even_unstarted_claims_in_bounded_pages() {
    let mut s = ready();
    start(&mut s);
    let rows = (0..18)
        .map(|n| {
            let mut e = alert(&format!("p{n}"), "11:21");
            e["subject"] = json!(format!("splunk:search:team/{n}"));
            e
        })
        .collect();
    results::push(&mut s, "splunk", rows, t("11:23"));
    commit(&mut s);
    report(&mut s, "one", "complete");
    let keys = s.incident_work(None, 25).unwrap().keys;
    assert_eq!(keys.len(), 18);
    for k in &keys {
        claim(&mut s, k);
    }
    assert!(s.incident_work(None, 1).unwrap().keys.is_empty());
    let mut after = None;
    for n in [8, 8, 2, 0] {
        let page = s.pending_incidents(after.as_ref(), usize::MAX).unwrap();
        assert_eq!(page.len(), n);
        for p in page {
            let c = p.claim;
            assert!(after.as_ref().is_none_or(|prev| prev < &c.session));
            let end = finish(&p.record.record, IncidentEnd::Interrupted);
            s.close_incident(&c, None, IncidentEnd::Interrupted, &end, None, at("11:31"))
                .unwrap();
            assert!(
                matches!(s.claim_incident(&c.key,&c.role,at("11:32"),|_|panic!()).unwrap(),IncidentClaimed::Existing(id) if id==c.session)
            );
            after = Some(c.session);
        }
    }
    assert_eq!(count(&s, "agent_runs"), 0);
    assert_eq!(count(&s, "agent_ledger"), 0);
    assert!(s.pending_incidents(None, 8).unwrap().is_empty());
}

#[test]
fn generic_context_writes_and_new_agent_requests_are_closed_for_the_binding() {
    let mut s = ready();
    let k = live(&mut s);
    let c = claim(&mut s, &k);
    launch(&mut s, &c);
    let words = armageddon_proto::local_api::agents::transcript::EntryWhat::Words {
        text: "generic".into(),
    };
    assert!(s.append_entry(&c.session, at("11:26"), &words).is_err());
    let p = plan();
    let req = crate::store::NewRequest {
        id: p.request,
        bridge: k.bridge,
        kind: StandardRequestKind::Search.into(),
        params: Default::default(),
        deadline: p.deadline,
    };
    assert!(
        s.new_agent_request(&req, &c.session, &"0".repeat(64), t("11:26"))
            .is_err()
    );
    assert_eq!(count(&s, "requests"), 0);
    assert_eq!(count(&s, "agent_entries"), 0);
}

#[test]
fn the_host_record_cannot_supply_or_reassign_an_independent_wait() {
    for sql in [
        "DROP TRIGGER agent_asks_never_change; UPDATE agent_asks SET ask_key='another'",
        "DROP TRIGGER agent_asks_never_change; UPDATE agent_asks SET asked_at=asked_at+1",
        "UPDATE agent_asks SET state_name='expired',ended_at=asked_at",
        "INSERT INTO agent_asks(id,session_seq,run_seq,ask_key,kind,what,asked_at,state_name)
  SELECT 'another',session_seq,run_seq,'another',kind,what,asked_at,'waiting' FROM agent_asks",
        "UPDATE agent_sessions SET running_since=running_since+1",
    ] {
        let mut s = ready();
        let (_, _, r, a) = configured(&mut s);
        s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
        assert_eq!(s.pending_incidents(None, 1).unwrap().len(), 1);
        s.connection().execute_batch(sql).unwrap();
        assert!(s.pending_incidents(None, 1).is_err(), "{sql}");
    }
}

#[test]
fn an_inactive_setting_or_expired_observation_cannot_be_claimed_or_retargeted() {
    let mut s = ready();
    add(&mut s);
    let k = live(&mut s);
    let role = role(&s);
    let mut other = role.clone();
    other.at_once = 0;
    assert!(
        s.claim_incident(&k, &other, at("11:25"), |_| panic!())
            .is_err()
    );
    assert!(
        s.claim_incident(&k, &role, at("11:25"), |e| Ok((
            candidate(e, &role, 1),
            Some("invented".into())
        )))
        .is_err()
    );
    assert!(
        s.claim_incident(&k, &role, at("11:51"), |_| panic!())
            .is_err()
    );
    assert!(
        s.claim_incident(&k, &role, at("11:25"), |_| panic!())
            .is_err()
    );
    assert!(s.incident_work(None, 1).unwrap().keys.is_empty());
    assert_eq!(count(&s, "agent_sessions"), 0);
    let mut s = ready();
    let before = add(&mut s);
    let k = live(&mut s);
    let c = claim(&mut s, &k);
    let (run, r) = reserve(&mut s, &c);
    let p = plan();
    assert!(
        s.begin_incident(&c, &run, &r, p.deadline, Some(&p))
            .unwrap()
            .is_none()
    );
    let after = apply(&mut s, &set(&before, config(&before)));
    assert_ne!(before.saved.unwrap().id, after.saved.unwrap().id);
    assert!(
        s.begin_incident(&c, &run, &r, at("11:26"), Some(&p))
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&s, "agent_runs"), 0);
}

#[test]
fn identity_mapping_deadline_and_ask_are_write_once() {
    let mut s = ready();
    let (c, run, r, a) = configured(&mut s);
    let e = s.incident_evidence(&c.key, t("11:27")).unwrap().unwrap();
    let mut copy = candidate(&e, &c.role, 88);
    copy.claude = c.claude.clone();
    assert!(s.save_session(&copy, at("11:27")).is_err());
    s.ask_incident(&a, &waiting(&r, &a), at("11:27")).unwrap();
    for sql in [
        "UPDATE incident_sessions SET deadline=deadline+1",
        "UPDATE incident_sessions SET binding=json_set(binding,'$.mapping_id','other')",
        "UPDATE incident_sessions SET request='another'",
        "UPDATE incident_sessions SET ask=NULL",
        "UPDATE incident_intake SET owner_digest=NULL",
    ] {
        assert!(s.connection().execute_batch(sql).is_err(), "{sql}");
    }
    s.close_incident(
        &c,
        Some(&run),
        IncidentEnd::Stopped,
        &finish(&r, IncidentEnd::Stopped),
        None,
        at("11:31"),
    )
    .unwrap();
    assert!(
        s.connection()
            .execute_batch("UPDATE incident_sessions SET terminal=NULL")
            .is_err()
    );
}
