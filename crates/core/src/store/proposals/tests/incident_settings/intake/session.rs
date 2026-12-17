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
    add(s);
    let mut settings = s.agent_settings().unwrap();
    settings.investigator_ask = vec![bridge("splunk")];
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
    let k = live(s);
    let c = claim(s, &k);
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
