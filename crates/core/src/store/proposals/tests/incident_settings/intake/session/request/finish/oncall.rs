//! M9-pins-oncall: the Investigator's On-call pin set atomically in `finish_incident`,
//! refreshed on each settled search, rested on alert resolution, search removal/replacement,
//! bridge removal, or search refusal, best-effort on a full page, and never pressable.
use super::*;
use armageddon_proto::local_api::ApiErrorCode;
use armageddon_proto::local_api::agents::incident::{ApplyIncidentSettings, IncidentChange};
use armageddon_proto::local_api::pins::{
    Block, BlockId, ChartStyle, Glyph, Marker, PinBy, PinKind, PinsChange, Press, PressPin, SetPin,
    UnpinPin,
};

fn settle_one(s: &mut Store) -> (IncidentFinish, crate::store::IncidentFinished) {
    let f = paid(s);
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    (f, out)
}

struct Next<'a> {
    name: &'a str,
    alert_at: &'a str,
    scan_to: &'a str,
    finish_at: &'a str,
    samples: (&'a str, &'a str),
    req_id: &'a str,
    val_b: u64,
}

fn claim_at(s: &mut Store, key: &IncidentKey, when: &str) -> IncidentClaim {
    let ev = s.incident_evidence(key, t(when)).unwrap().unwrap();
    let r_settings = role(s);
    let mut rec = candidate(&ev, &r_settings, key.generation);
    rec.started_at = at(when);
    rec.state = SessionState::Queued {
        why: Held::AtOnce,
        since: at(when),
    };
    match s
        .claim_incident(key, &r_settings, at(when), |_| Ok((rec.clone(), None)))
        .unwrap()
    {
        IncidentClaimed::New(c, _) => *c,
        _ => panic!("expected new claim"),
    }
}

fn reserve_at(s: &mut Store, c: &IncidentClaim, when: &str) -> (String, SessionRecord) {
    let ledger = format!("0193a5a0-0000-7000-8000-{:012x}", c.key.generation);
    s.ledger_reserve(&LedgerReservation {
        run: ledger.clone(),
        role: AgentRole::Investigator,
        most: Some(0),
        at: at(when),
        session: Some(c.claude.clone()),
    })
    .unwrap();
    let r = s.agent_session_record(&c.session).unwrap().unwrap().record;
    (
        format!("{}/{ledger}", c.session),
        SessionRecord {
            state: SessionState::Working { doing: None },
            running_since: Some(at(when)),
            ..r
        },
    )
}

fn ask_for(s: &Store, c: &IncidentClaim, when: &str) -> NewAsk {
    let (key, from_ns, to_ns): (String, i64, i64) = s
        .connection()
        .query_row(
            "SELECT search_key, window_from, window_to FROM incident_sessions WHERE session_id=?1",
            [c.session.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let from = Timestamp::from(jiff::Timestamp::from_nanosecond(i128::from(from_ns)).unwrap());
    let to = Timestamp::from(jiff::Timestamp::from_nanosecond(i128::from(to_ns)).unwrap());
    let params = armageddon_proto::jcs::to_string(
        &json!({"query": format!("  {QUERY} "), "scope": SCOPE, "limit": 50}),
    )
    .unwrap();
    let why = format!(
        "Check {SUBJECT} for Checkout p95 (ms), every 60 seconds from {from} up to but excluding {to}. Saved search revision {}.",
        c.mapping_revision.unwrap()
    );
    NewAsk {
        id: format!("ask_{:026}", c.key.generation).try_into().unwrap(),
        session: c.session.clone(),
        key,
        what: armageddon_proto::local_api::agents::asks::AskWhat::Permission(
            armageddon_proto::local_api::agents::asks::Permission {
                tool: armageddon_proto::local_api::agents::asks::Cut::new(
                    "mcp__armageddon__bridge_request",
                    64,
                ),
                display_name: None,
                call: armageddon_proto::local_api::agents::asks::Call::Bridge {
                    bridge: bridge("splunk"),
                    kind: armageddon_proto::StandardRequestKind::Search.into(),
                    params,
                    why: armageddon_proto::local_api::agents::asks::Cut::new(&why, 1024),
                },
                always_allow: None,
            },
        ),
        rule: None,
        asked_at: at(when),
        by_rule: false,
    }
}

/// Runs a second alert generation (`next`) on the same saved search, returning its finish
/// receipt and result.
fn settle_next(s: &mut Store, n: Next<'_>) -> (IncidentFinish, crate::store::IncidentFinished) {
    let Next {
        name,
        alert_at,
        scan_to,
        finish_at,
        samples: (sample_a, sample_b),
        req_id,
        val_b,
    } = n;
    let mut e = alert(name, alert_at);
    e["fields"]["value"] = json!(val_b);
    let _ = s
        .ingest_events_with_changes(
            &bridge("splunk"),
            &[serde_json::from_value(e).unwrap()],
            t(alert_at),
        )
        .unwrap();
    let scan = json!({
        "scan_id": format!("scan-{name}"),
        "scope": SCOPE,
        "status": "complete",
        "window": {"from": t(sample_a), "to": t(scan_to)},
        "events": 1,
        "started_at": t(scan_to),
        "finished_at": t(scan_to),
    });
    s.ingest_scans(
        &bridge("splunk"),
        &[serde_json::from_value(scan).unwrap()],
        t(scan_to),
    )
    .unwrap();
    let tw = TriageWrite {
        through: last_change(s.connection()).unwrap(),
        events: vec![],
        at: at(scan_to),
        record: "opaque".into(),
        decisions: Vec::new(),
    };
    s.record_triage_with_incidents(&tw, |_| false, |_| true)
        .unwrap();
    let keys = s.incident_work(None, 25).unwrap().keys;
    let key = keys.last().unwrap().clone();
    let c = claim_at(s, &key, scan_to);
    let (run, mut run_rec) = reserve_at(s, &c, scan_to);
    let deadline = at(finish_at);
    let req: RequestId = req_id.try_into().unwrap();
    let plan = IncidentPlan {
        request: req.clone(),
        deadline,
    };
    s.begin_incident(&c, &run, &run_rec, at(scan_to), Some(&plan))
        .unwrap()
        .unwrap();
    let a = ask_for(s, &c, scan_to);
    let wait_rec = waiting(&run_rec, &a);
    s.ask_incident(&a, &wait_rec, at(scan_to)).unwrap();
    run_rec.state = SessionState::Working { doing: None };
    s.answer_incident_at(
        &a.id,
        &armageddon_proto::local_api::agents::asks::Answer::Permission(
            armageddon_proto::local_api::agents::asks::PermissionChoice::AllowOnce,
        ),
        at(scan_to),
        &run_rec,
        at(scan_to),
    )
    .unwrap();
    let req = s
        .reserve_incident(&c, &run, Some(&a.id), &a.key, at(scan_to), |g| {
            Some(g.call.request_id.clone())
        })
        .unwrap()
        .unwrap();
    assert!(
        s.attempt_incident_request(&c.session, &req, 1, at(scan_to), |_| true)
            .unwrap()
    );
    let mut row_a = hit(&req, sample_a);
    row_a["fields"]["value"] = json!(433);
    let mut row_b = hit(&req, sample_b);
    row_b["fields"]["value"] = json!(val_b);
    let _ = s
        .ingest_events_with_changes(
            &bridge("splunk"),
            &[
                serde_json::from_value(row_a).unwrap(),
                serde_json::from_value(row_b).unwrap(),
            ],
            t(scan_to),
        )
        .unwrap();
    let outcome = armageddon_proto::RequestOutcome {
        request_id: req.clone(),
        status: armageddon_proto::requests::RequestStatus::Completed,
        at: at(scan_to),
        events: 2,
        result: None,
        error: None,
    };
    s.record_outcome_with_changes(
        &bridge("splunk"),
        &outcome,
        &crate::store::ResultCheck::None,
        t(scan_to),
    )
    .unwrap();
    let ledger = format!("0193a5a0-0000-7000-8000-{:012x}", c.key.generation);
    s.ledger_charge(
        &ledger,
        &LedgerCharge {
            usd: 0,
            session_total: Some(0),
            estimated: false,
            at: at(finish_at),
            failed: false,
        },
    )
    .unwrap();
    let failed = SessionRecord {
        state: SessionState::Failed {
            why: armageddon_proto::local_api::agents::Failure::Error {
                text: "Could not complete this investigation.".into(),
            },
            retry: false,
        },
        ended_at: Some(at(finish_at)),
        running_since: None,
        ran_ms: u64::try_from(t(finish_at).as_millisecond() - t(scan_to).as_millisecond()).unwrap(),
        cost_micros: Some(0),
        ..run_rec.clone()
    };
    let record = SessionRecord {
        state: SessionState::Done {
            summary: Some("Search completed.".into()),
        },
        ..failed.clone()
    };
    let f = IncidentFinish {
        claim: c,
        run,
        request: req,
        key: a.key,
        started_at: at(scan_to),
        record,
        failed,
    };
    let out = s
        .finish_incident(&f, &Accept, at(finish_at), |r, _| {
            // Unrouted or routed: build exact report + pin (no card needed for second gen).
            let mut p = projected(r, None)?;
            p.draft = None;
            Some(p)
        })
        .unwrap();
    (f, out)
}

#[test]
fn finish_incident_sets_oncall_pin_atomically_and_rejects_tampered_pin_and_presses() {
    let mut s = ready();
    let (f, out) = settle_one(&mut s);
    assert_eq!(out.result, IncidentResult::Published);
    assert_eq!(out.executed.pins.len(), 1);
    let PinsChange::Changed { pin } = &out.executed.pins[0] else {
        panic!("expected Changed: {:?}", out.executed.pins);
    };
    assert_eq!(pin.kind, PinKind::Agent);
    assert_eq!(
        pin.by,
        PinBy::Agent {
            role: armageddon_proto::local_api::proposals::AgentRole::Investigator,
            session: f.claim.session.clone(),
        }
    );
    assert_eq!(pin.bridge, None);
    assert_eq!(pin.title, "On-call: Checkout p95");
    assert!(pin.wide);
    assert_eq!(pin.until, None);
    assert!(!pin.waits_on_you);
    assert!(pin.resting);
    assert!(out.saved.as_ref().unwrap().pins.is_empty());
    assert_eq!(
        pin.workstream.as_ref().map(|w| &w.id),
        Some(&f.claim.workstream)
    );
    assert_eq!(pin.blocks.len(), 3);
    assert!(matches!(&pin.blocks[0], Block::Stat { stats } if stats[0].value == "910"));
    assert!(matches!(
        &pin.blocks[1],
        Block::Chart(c) if c.style == ChartStyle::Line && c.points.len() == 2 && c.threshold == Some(serde_json::from_value(json!(800)).unwrap()) && c.marks.is_empty()
    ));
    assert!(matches!(
        &pin.blocks[2],
        Block::List(l) if l.marker == Marker::Glyph && l.items[0].glyph == Some(Glyph::Alert) && l.items[0].text == "Alert observed at 11:21 UTC"
    ));

    // Listed on the page, and replay emits nothing.
    let listed = s.pins().unwrap().pins;
    assert_eq!(listed, vec![(**pin).clone()]);
    let replay = s
        .finish_incident(&f, &Accept, at("11:32"), |_, _| panic!("replayed"))
        .unwrap();
    assert_eq!(replay.result, IncidentResult::Replay);
    assert!(replay.executed.pins.is_empty());

    // Any crafted press on the On-call pin is refused and creates no pin_presses row.
    let press = PressPin {
        pin: pin.id.clone(),
        version: pin.version,
        block: BlockId::try_from("chart").unwrap(),
        press: Press::Button {
            id: BlockId::try_from("x").unwrap(),
        },
    };
    let err = s.press_pin(&press, t("11:32")).unwrap_err();
    match err {
        crate::store::CallError::Refused(e) => assert_eq!(e.code, ApiErrorCode::Unavailable),
        other => panic!("expected refused: {other:?}"),
    }
    assert_eq!(count(&s, "pin_presses"), 0);

    // Tampered pin projection (guessed mark, altered title, or omitted pin) is rejected.
    for tamper in ["guessed_mark", "wrong_title", "missing_pin"] {
        let mut s = ready();
        let f = paid(&mut s);
        let out = s
            .finish_incident(&f, &Accept, at("11:31"), |r, d| {
                let mut p = projected(r, d)?;
                match tamper {
                    "guessed_mark" => {
                        let Block::Chart(c) = &mut p.pin.as_mut().unwrap().blocks[1] else {
                            panic!();
                        };
                        c.marks.push(armageddon_proto::local_api::pins::Mark {
                            at: at("11:20"),
                            label: "v2.31.0".into(),
                        });
                    }
                    "wrong_title" => p.pin.as_mut().unwrap().title = "On-call: guessed".into(),
                    "missing_pin" => p.pin = None,
                    _ => panic!("unknown tamper {tamper}"),
                }
                Some(p)
            })
            .unwrap();
        assert_eq!(out.result, IncidentResult::Stale, "{tamper}");
        assert!(s.pins().unwrap().pins.is_empty(), "{tamper}");
        assert_eq!(count(&s, "proposals"), 0, "{tamper}");
    }
}

#[test]
fn a_second_generation_replaces_the_first_and_unpin_only_clears_that_alert() {
    let mut s = ready();
    let (_, first) = settle_one(&mut s);
    let PinsChange::Changed { pin: pin1 } = &first.executed.pins[0] else {
        panic!();
    };
    // Second alert generation on the same saved search retires pin1 and sets pin2.
    let (_, second) = settle_next(
        &mut s,
        Next {
            name: "b",
            alert_at: "11:34",
            scan_to: "11:35",
            finish_at: "11:36",
            samples: ("11:33", "11:34"),
            req_id: "req_01JFR000000000000000000002",
            val_b: 950,
        },
    );
    assert_eq!(second.result, IncidentResult::Reported);
    assert_eq!(second.executed.pins.len(), 2);
    assert_eq!(
        second.executed.pins[0],
        PinsChange::Removed {
            id: pin1.id.clone()
        }
    );
    let PinsChange::Changed { pin: pin2 } = &second.executed.pins[1] else {
        panic!();
    };
    assert!(pin2.resting);
    assert!(second.saved.as_ref().unwrap().pins.is_empty());
    assert_ne!(pin2.id, pin1.id);
    assert_eq!(s.pins().unwrap().pins.len(), 1);
    assert_eq!(s.pins().unwrap().pins[0].id, pin2.id);

    // Person unpins pin2 -> gone; a later alert (generation 3) sets a fresh On-call pin (Q2).
    s.unpin_pin(
        &UnpinPin {
            pin: pin2.id.clone(),
        },
        t("11:37"),
    )
    .unwrap();
    assert!(s.pins().unwrap().pins.is_empty());
    let (_, third) = settle_next(
        &mut s,
        Next {
            name: "c",
            alert_at: "11:39",
            scan_to: "11:40",
            finish_at: "11:41",
            samples: ("11:38", "11:39"),
            req_id: "req_01JFR000000000000000000003",
            val_b: 980,
        },
    );
    assert_eq!(third.result, IncidentResult::Reported);
    assert_eq!(third.executed.pins.len(), 1);
    assert_eq!(s.pins().unwrap().pins.len(), 1);
}

#[test]
fn oncall_pin_rests_on_newer_resolved_search_change_bridge_removal_and_refusal() {
    // 1. Newer alert.resolved rests it; older late alert.resolved leaves it alone.
    let mut s = ready();
    let (_, out) = settle_one(&mut s);
    let PinsChange::Changed { pin } = &out.executed.pins[0] else {
        panic!();
    };
    let older: armageddon_proto::PerItem<armageddon_proto::Event> = serde_json::from_value(json!({
        "id": "splunk:resolved:old",
        "kind": "alert.resolved",
        "subject": SUBJECT,
        "scope": SCOPE,
        "occurred_at": t("11:20"),
        "fields": {"severity": "high"},
    }))
    .unwrap();
    let r = s
        .ingest_events_with_changes(&bridge("splunk"), &[older], t("11:32"))
        .unwrap();
    assert!(r.executed.pins.is_empty());
    assert_eq!(s.pins().unwrap().pins.len(), 1);

    let newer: armageddon_proto::PerItem<armageddon_proto::Event> = serde_json::from_value(json!({
        "id": "splunk:resolved:new",
        "kind": "alert.resolved",
        "subject": SUBJECT,
        "scope": SCOPE,
        "occurred_at": t("11:32"),
        "fields": {"severity": "high"},
    }))
    .unwrap();
    let r = s
        .ingest_events_with_changes(&bridge("splunk"), &[newer], t("11:32"))
        .unwrap();
    assert_eq!(
        r.executed.pins,
        vec![PinsChange::Removed { id: pin.id.clone() }]
    );
    assert!(s.pins().unwrap().pins.is_empty());

    // Comes back on the next settled search after resting.
    let (_, back) = settle_next(
        &mut s,
        Next {
            name: "after-resolve",
            alert_at: "11:34",
            scan_to: "11:35",
            finish_at: "11:36",
            samples: ("11:33", "11:34"),
            req_id: "req_01JFR000000000000000000004",
            val_b: 920,
        },
    );
    assert_eq!(back.result, IncidentResult::Reported);
    assert_eq!(s.pins().unwrap().pins.len(), 1);
    let pin_back = s.pins().unwrap().pins[0].id.clone();

    // 2. Saved search replaced, then removed via apply_incident_settings_with_changes rests it.
    let view = super::super::super::super::super::read(&s);
    let saved = view.saved.unwrap();
    let replace = ApplyIncidentSettings {
        bridge: bridge("splunk"),
        revision: view.revision,
        change: IncidentChange::Set {
            config: saved.config,
            replace: Some(saved.id),
        },
    };
    let (after_replace, removed) = s
        .apply_incident_settings_with_changes(&replace, t("11:37"))
        .unwrap();
    assert_eq!(removed, vec![PinsChange::Removed { id: pin_back }]);
    assert!(s.pins().unwrap().pins.is_empty());

    // After replacement, a new alert on the replacement search sets a new pin, and Remove rests it.
    let (_, replaced_set) = settle_next(
        &mut s,
        Next {
            name: "after-replace",
            alert_at: "11:39",
            scan_to: "11:40",
            finish_at: "11:41",
            samples: ("11:38", "11:39"),
            req_id: "req_01JFR000000000000000000006",
            val_b: 930,
        },
    );
    assert_eq!(replaced_set.result, IncidentResult::Reported);
    let pin_replaced = s.pins().unwrap().pins[0].id.clone();
    let remove = ApplyIncidentSettings {
        bridge: bridge("splunk"),
        revision: after_replace.revision,
        change: IncidentChange::Remove {
            id: after_replace.saved.unwrap().id,
        },
    };
    let (_, removed) = s
        .apply_incident_settings_with_changes(&remove, t("11:42"))
        .unwrap();
    assert_eq!(removed, vec![PinsChange::Removed { id: pin_replaced }]);
    assert!(s.pins().unwrap().pins.is_empty());

    // 3. Splunk bridge forgotten via forget_bridge rests its On-call pin.
    let mut s = ready();
    let (_, out) = settle_one(&mut s);
    let PinsChange::Changed { pin } = &out.executed.pins[0] else {
        panic!();
    };
    let gone = s.forget_bridge(&bridge("splunk"), t("11:32")).unwrap();
    assert!(
        gone.pins
            .contains(&PinsChange::Removed { id: pin.id.clone() })
    );
    assert!(s.pins().unwrap().pins.is_empty());

    // 4. Later search refused (Denied) rests the saved search's On-call pin.
    let mut s = ready();
    let (_, out) = settle_one(&mut s);
    let PinsChange::Changed { pin } = &out.executed.pins[0] else {
        panic!();
    };
    let e2 = alert("denied", "11:34");
    s.ingest_events_with_changes(
        &bridge("splunk"),
        &[serde_json::from_value(e2).unwrap()],
        t("11:34"),
    )
    .unwrap();
    let scan = json!({
        "scan_id": "scan-denied",
        "scope": SCOPE,
        "status": "complete",
        "window": {"from": t("11:33"), "to": t("11:35")},
        "events": 1,
        "started_at": t("11:35"),
        "finished_at": t("11:35"),
    });
    s.ingest_scans(
        &bridge("splunk"),
        &[serde_json::from_value(scan).unwrap()],
        t("11:35"),
    )
    .unwrap();
    let tw = TriageWrite {
        through: last_change(s.connection()).unwrap(),
        events: vec![],
        at: at("11:35"),
        record: "opaque".into(),
        decisions: Vec::new(),
    };
    s.record_triage_with_incidents(&tw, |_| false, |_| true)
        .unwrap();
    let key = s.incident_work(None, 25).unwrap().keys.pop().unwrap();
    let c2 = claim_at(&mut s, &key, "11:35");
    let (run2, mut run_rec2) = reserve_at(&mut s, &c2, "11:35");
    let plan2 = IncidentPlan {
        request: "req_01JFR000000000000000000005".try_into().unwrap(),
        deadline: at("11:40"),
    };
    s.begin_incident(&c2, &run2, &run_rec2, at("11:35"), Some(&plan2))
        .unwrap()
        .unwrap();
    let a2 = ask_for(&s, &c2, "11:35");
    let wait_rec2 = waiting(&run_rec2, &a2);
    s.ask_incident(&a2, &wait_rec2, at("11:35")).unwrap();
    run_rec2.state = SessionState::Working { doing: None };
    s.answer_incident_at(
        &a2.id,
        &armageddon_proto::local_api::agents::asks::Answer::Permission(
            armageddon_proto::local_api::agents::asks::PermissionChoice::Deny,
        ),
        at("11:36"),
        &run_rec2,
        at("11:36"),
    )
    .unwrap();
    let ledger2 = format!("0193a5a0-0000-7000-8000-{:012x}", c2.key.generation);
    s.ledger_charge(
        &ledger2,
        &LedgerCharge {
            usd: 0,
            session_total: Some(0),
            estimated: false,
            at: at("11:36"),
            failed: true,
        },
    )
    .unwrap();
    let ended_rec = SessionRecord {
        state: SessionState::Done {
            summary: Some("Search declined.".into()),
        },
        ended_at: Some(at("11:36")),
        running_since: None,
        ran_ms: u64::try_from(t("11:36").as_millisecond() - t("11:35").as_millisecond()).unwrap(),
        cost_micros: Some(0),
        ..run_rec2.clone()
    };
    let fallback_rec = SessionRecord {
        state: SessionState::Failed {
            why: armageddon_proto::local_api::agents::Failure::Error {
                text: "Could not complete this investigation.".into(),
            },
            retry: false,
        },
        ..ended_rec.clone()
    };
    let closed = s
        .close_incident(
            &c2,
            Some(&run2),
            IncidentEnd::Denied,
            &ended_rec,
            Some(&fallback_rec),
            at("11:36"),
        )
        .unwrap();
    assert_eq!(
        closed.pins,
        vec![PinsChange::Removed { id: pin.id.clone() }]
    );
    assert!(s.pins().unwrap().pins.is_empty());
}

#[test]
fn full_pins_page_with_nothing_resting_skips_oncall_pin_without_losing_report_or_card() {
    let mut s = ready();
    let f = paid(&mut s);
    // Fill all 28 agent pin slots with active (non-ended) sessions.
    for n in 1..=7u32 {
        let ses: armageddon_proto::local_api::SessionId =
            format!("ses_fill{n:022}").try_into().unwrap();
        s.connection()
            .execute(
                "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
                   started_at, ran_ms, host)
                 VALUES (?1, 'investigator', '', ?1, '', '{\"state\":\"working\"}', 'working', 0,
                   0, '{}')",
                [ses.as_str()],
            )
            .unwrap();
        for k in ["a", "b", "c", "d"] {
            let set = SetPin {
                key: BlockId::try_from(k).unwrap(),
                title: "Busy".into(),
                workstream: None,
                wide: false,
                until: None,
                blocks: vec![Block::Text {
                    markdown: "Busy".into(),
                }],
            };
            s.set_pin(&ses, &set, t("11:25")).unwrap();
        }
    }
    assert_eq!(s.pins().unwrap().pins.len(), crate::store::AGENT_ROOM);
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    assert_eq!(out.result, IncidentResult::Published);
    assert!(out.proposal.is_some());
    assert!(out.executed.pins.is_empty());
    assert_eq!(s.pins().unwrap().pins.len(), crate::store::AGENT_ROOM);
    assert_eq!(count(&s, "proposals"), 1);
}
