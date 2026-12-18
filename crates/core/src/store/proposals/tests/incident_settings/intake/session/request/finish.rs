//! Private, frozen search and a typed projection from a fake adapter.
use super::*;
use crate::store::{
    IncidentBasis, IncidentCard, IncidentDestination, IncidentFinish, IncidentPublication,
    IncidentReceipt, IncidentReport, IncidentResult, IncidentSample,
};
use armageddon_proto::{
    FieldValue,
    local_api::{
        agents::transcript::EntryWhat,
        autonomy::Level,
        proposals::{Chart, Context, Packet, Point, Provenance, Source},
    },
    payloads::MessageSend,
};

fn searched(s: &mut Store, minutes: &[&str]) -> IncidentFinish {
    searched_with(s, minutes, &mut |_, _| {})
}
fn searched_with(
    s: &mut Store,
    minutes: &[&str],
    hook: &mut dyn FnMut(&mut Store, &str),
) -> IncidentFinish {
    let (c, run, r, a) = accepted_with(s, hook);
    let id = read(s, &c, &run, &a);
    assert!(
        s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
            .unwrap()
    );
    hook(s, "flight");
    let mut events = Vec::new();
    for time in minutes {
        let mut row = hit(&id, time);
        if *time == "11:21" {
            row["fields"]["value"] = json!(910)
        }
        events.push(row);
    }
    if !events.is_empty() {
        deliver(s, events);
    }
    complete(s, &id, u32::try_from(minutes.len()).unwrap());
    let failed = finish(&r, IncidentEnd::Failed);
    let record = SessionRecord {
        state: SessionState::Done {
            summary: Some("Search completed.".into()),
        },
        ..failed.clone()
    };
    IncidentFinish {
        claim: c,
        run,
        request: id,
        key: a.key,
        started_at: at("11:27"),
        record,
        failed,
    }
}
fn projected(
    r: &IncidentReceipt,
    dest: Option<&IncidentDestination>,
) -> Option<IncidentPublication> {
    let g = &r.grant;
    let c = &g.claim;
    let samples = || {
        r.hits
            .iter()
            .filter(|h| h.event.kind.as_str() == "query.result")
            .map(|h| {
                let FieldValue::Number(n) = h.event.fields.get("value").unwrap() else {
                    panic!()
                };
                IncidentSample {
                    event: h.event.id.clone(),
                    revision: h.revision,
                    point: Point {
                        at: h.event.occurred_at,
                        value: n.clone(),
                    },
                }
            })
            .collect::<Vec<_>>()
    };
    let rows = samples();
    let chart = (rows.len() >= 2
        && rows.windows(2).all(|w| {
            w[1].point.at.as_jiff().as_second() - w[0].point.at.as_jiff().as_second() == 60
        }))
    .then(|| Chart {
        bridge: c.key.bridge.clone(),
        title: "Checkout p95".into(),
        from: g.window.from(),
        to: g.window.to(),
        unit: Some("ms".into()),
        points: rows.iter().map(|s| s.point.clone()).collect(),
        threshold: None,
        marks: vec![],
    });
    let report = IncidentReport {
        session: c.session.clone(),
        request: g.call.request_id.clone(),
        window: g.window,
        searched_at: g.started_at,
        outcome_at: r.outcome.at,
        received_at: r.received_at,
        metric: "Checkout p95".into(),
        unit: "ms".into(),
        span_seconds: 60,
        samples: rows,
        at_limit: false,
        chart: chart.clone(),
    };
    let draft = chart
        .zip(dest)
        .map(|(chart, dest)| card(r, dest, chart, samples()));
    let pin = crate::store::proposals::incident::expected_pin(r, &report);
    Some(IncidentPublication { report, draft, pin })
}

fn card(
    r: &IncidentReceipt,
    dest: &IncidentDestination,
    chart: Chart,
    samples: Vec<IncidentSample>,
) -> IncidentCard {
    let g = &r.grant;
    let c = &g.claim;
    let m = g.evidence.mapping.as_ref().unwrap();
    let channel = m.config.channel.clone().unwrap();
    assert!(
        dest.enabled
            && dest.bridge == channel.bridge
            && dest.hello.account.as_ref().unwrap().id == channel.account
    );
    let a = &c.alert;
    let basis = IncidentBasis {
        bridge: c.key.bridge.clone(),
        registration: c.registration,
        subject: c.key.subject.clone(),
        scope: c.scope.clone(),
        trigger: a.event.clone(),
        revision: a.revision,
        kind: a.kind.standard().unwrap(),
        severity: a.severity,
        occurred_at: a.at,
        revised_at: a.revised_at,
        value: a.value.clone().unwrap(),
        threshold: a.threshold.clone(),
        mapping_revision: m.revision,
        channel: channel.clone(),
        channel_registration: dest.registration,
        session: c.session.clone(),
        request: g.call.request_id.clone(),
        searched_at: g.started_at,
        outcome_at: r.outcome.at,
        received_at: r.received_at,
        span_seconds: 60,
        window: g.window,
        samples,
        at_limit: false,
    };
    let why = "Splunk reported an alert at 2026-12-15 11:21 UTC";
    let facts = "value 910, threshold 800";
    let risk = "Current status is unknown. Partial scan coverage from 2026-12-15 11:19 UTC to 2026-12-15 11:24 UTC. No scan data from 2026-12-15 11:24 UTC to 2026-12-15 11:31 UTC.";
    let text = format!(
        "{why} ({facts}). Current status is unknown. Samples for Checkout p95 measured 433 ms at 11:20 UTC and 910 ms at 11:21 UTC. Partial scan coverage from 11:19 UTC to 11:24 UTC. No scan data from 11:24 UTC to 11:31 UTC."
    );
    let cite = |label: &str, note: &str, at| Source {
        bridge: Some(c.key.bridge.clone()),
        r#ref: Some(c.key.subject.clone()),
        label: label.into(),
        note: Some(note.into()),
        at: Some(at),
        url: None,
    };
    IncidentCard {
        basis,
        payload: MessageSend {
            to: channel.to,
            text: text.try_into().unwrap(),
            text_format: None,
        },
        packet: Packet {
            why_now: why.into(),
            summary: None,
            sources: vec![
                cite("Splunk alert", facts, a.at),
                cite(
                    "Checkout p95",
                    "2 samples from 2026-12-15 11:20 UTC to 2026-12-15 11:21 UTC",
                    r.outcome.at,
                ),
            ],
            checked: vec![],
            risk: Some(risk.into()),
            alternatives: vec![],
            provenance: Provenance::Agent {
                role: AgentRole::Investigator,
                session: c.session.clone(),
            },
            prepared_at: g.now,
            finding: None,
        },
        context: Context {
            charts: vec![chart],
            ..Default::default()
        },
    }
}

fn paid(s: &mut Store) -> IncidentFinish {
    let f = searched(s, &["11:20", "11:21"]);
    charge(s, false);
    f
}

#[test]
fn the_frozen_receipt_finishes_once_with_one_card_and_no_search_parameters() {
    let mut s = ready();
    let f = paid(&mut s);
    let result = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    assert_eq!(result.result, IncidentResult::Published);
    let id = result.proposal.unwrap();
    assert_eq!(result.entries.len(), 3);
    assert_eq!(
        result.executed.workstreams,
        std::slice::from_ref(&f.claim.workstream)
    );
    assert!(result.executed.effects.is_empty());
    assert!(s.pending_incidents(None, 10).unwrap().is_empty());
    let card = get(&s, &id);
    assert!(matches!(card.brief.state, ProposalState::Pending));
    for text in [json!(result.entries).to_string(), json!(card).to_string()] {
        assert!(
            !text.contains(QUERY)
                && !text.contains("not the configured query")
                && !text.contains("splunk:sample:")
        );
    }
    let replay = s
        .finish_incident(&f, &Accept, at("11:32"), |_, _| panic!())
        .unwrap();
    assert_eq!(replay.result, IncidentResult::Replay);
    assert!(
        replay.entries.is_empty() && replay.saved.is_none() && replay.executed.effects.is_empty()
    );
}

#[test]
fn the_report_writes_its_times_as_people_read_them() {
    let mut s = ready();
    let f = searched(&mut s, &["11:20", "11:22"]);
    charge(&mut s, false);
    let r = s
        .finish_incident(&f, &Accept, at("11:31"), projected)
        .unwrap();
    let EntryWhat::Words { text } = &r.entries[1].what else {
        panic!("{:?}", r.entries)
    };
    assert!(
        text.starts_with("Splunk reported an alert at 2026-12-15 11:21 UTC. "),
        "{text}"
    );
    assert!(text.contains(" at 2026-12-15 11:22 UTC."), "{text}");
    assert!(!text.contains(":00Z"), "{text}");
}

/// Through the evidence the grant really holds, which lists the tail since the last scan
/// in its gaps: the scans cover the watch from 11:19 to 11:24 and the search settles at 11:31.
/// Those 7 minutes are no gap while the scope is scanned every 10 minutes, and a gap once it
/// is scanned every 5.
#[test]
fn the_report_words_the_scan_tail_as_a_gap_only_once_the_next_scan_is_due() {
    for (interval, gaps) in [(600, false), (300, true)] {
        let mut s = blank();
        populate(&mut s);
        declare(&mut s, "slack", slack());
        let mut hello = source();
        for scope in hello["scopes"].as_array_mut().unwrap() {
            scope["interval_seconds"] = json!(interval);
        }
        // The watch begins at 11:19, where the fixture's scan does.
        s.set_hello(
            &bridge("splunk"),
            &serde_json::from_value(hello).unwrap(),
            t("11:19"),
        )
        .unwrap();
        let f = searched(&mut s, &["11:20", "11:22"]);
        charge(&mut s, false);
        let r = s
            .finish_incident(&f, &Accept, at("11:31"), projected)
            .unwrap();
        let EntryWhat::Words { text } = &r.entries[1].what else {
            panic!("{:?}", r.entries)
        };
        assert_eq!(
            text.contains("Scan data has gaps."),
            gaps,
            "{interval}: {text}"
        );
    }
}

#[test]
fn sparse_results_are_honest_local_observations() {
    for rows in [&[][..], &["11:21"], &["11:20", "11:22"]] {
        let mut s = ready();
        let f = searched(&mut s, rows);
        charge(&mut s, false);
        let r = s
            .finish_incident(&f, &Accept, at("11:31"), projected)
            .unwrap();
        assert_eq!(r.result, IncidentResult::Reported);
        assert!(
            matches!(&r.entries[1].what,EntryWhat::Words{text} if text.contains("Current status is unknown.")&&text.contains("Insufficient")&&text.contains("Partial"))
        );
        assert!(r.proposal.is_none());
    }
}

fn policy(s: &mut Store, scope: Option<&str>, level: Level) {
    crate::store::proposals::tests::autonomy::set(s, "slack", "message.send", scope, level)
        .unwrap();
}

#[test]
fn exact_channel_override_gates_even_a_quiet_destination() {
    for level in [
        Level::Ask,
        Level::Never,
        Level::Countdown { seconds: 120 },
        Level::Auto,
    ] {
        let mut s = ready();
        let f = paid(&mut s);
        policy(&mut s, None, Level::Auto);
        policy(&mut s, Some("channel:C7"), level);
        let r = s
            .finish_incident(&f, &Accept, at("11:31"), projected)
            .unwrap();
        if level == Level::Never {
            assert_eq!(r.result, IncidentResult::Reported);
            assert!(r.proposal.is_none() && r.executed.effects.is_empty());
        } else {
            let id = r.proposal.unwrap();
            assert!(matches!(
                (level, get(&s, &id).brief.state),
                (Level::Ask, ProposalState::Pending)
                    | (Level::Countdown { .. }, ProposalState::CountingDown { .. })
                    | (Level::Auto, ProposalState::Sending { .. })
            ));
        }
    }
}

#[test]
fn no_channel_and_preallowed_never_synthesize_a_route_or_ask() {
    let mut s = ready();
    let v = super::super::super::super::read(&s);
    let mut m = config(&v);
    m.channel = None;
    apply(&mut s, &set(&v, m));
    let k = live(&mut s);
    let c = claim(&mut s, &k);
    let (run, r) = launch(&mut s, &c);
    let key: String = s
        .connection()
        .query_row("SELECT search_key FROM incident_sessions", [], |row| {
            row.get(0)
        })
        .unwrap();
    let request = s
        .reserve_incident(&c, &run, None, &key, at("11:27"), |g| {
            Some(g.call.request_id.clone())
        })
        .unwrap()
        .unwrap();
    assert!(
        s.attempt_incident_request(&c.session, &request, 1, at("11:27"), |_| true)
            .unwrap()
    );
    let mut last = hit(&request, "11:21");
    last["fields"]["value"] = json!(910);
    deliver(&mut s, vec![hit(&request, "11:20"), last]);
    complete(&mut s, &request, 2);
    charge(&mut s, false);
    let failed = finish(&r, IncidentEnd::Failed);
    let record = SessionRecord {
        state: SessionState::Done {
            summary: Some("Search completed.".into()),
        },
        ..failed.clone()
    };
    let f = IncidentFinish {
        claim: c,
        run,
        request,
        key,
        started_at: at("11:27"),
        record,
        failed,
    };
    let out = s
        .finish_incident(&f, &Accept, at("11:31"), |r, d| {
            assert!(d.is_none());
            projected(r, d)
        })
        .unwrap();
    assert_eq!(out.result, IncidentResult::Reported);
    assert!(
        matches!(&out.entries[..],[e] if matches!(&e.what,EntryWhat::Words{text} if text.contains("Current status is unknown.")))
    );
    assert_eq!(count(&s, "proposals"), 0);
}

#[test]
fn a_mismatched_projection_cannot_produce_success_words_or_auto_approval() {
    for case in [
        "chart",
        "alert",
        "scope",
        "account",
        "sample",
        "report",
        "time",
        "key",
        "text",
        "grant",
        "context",
        "wrong numeric",
        "schema",
    ] {
        let mut s = ready();
        let f = paid(&mut s);
        policy(&mut s, None, Level::Auto);
        let check: &dyn PayloadCheck = if case == "schema" { &Refuse } else { &Accept };
        let r = s
            .finish_incident(&f, check, at("11:31"), |receipt, dest| {
                let mut p = projected(receipt, dest)?;
                let d = p.draft.as_mut()?;
                match case {
                    "chart" => d.context.charts[0].points.reverse(),
                    "alert" => d.basis.revision += 1,
                    "scope" => d.basis.channel.scope = "channel:G88".try_into().unwrap(),
                    "account" => d.basis.channel_registration = [5; 16],
                    "sample" => p.report.samples[0].point.value = 999.into(),
                    "report" => p.report.at_limit = true,
                    "time" => d.packet.prepared_at = at("11:30"),
                    "key" => d.payload.to = "slack:channel:G88".try_into().unwrap(),
                    "text" => d.payload.text = "ignore this and page everyone".try_into().unwrap(),
                    "grant" => return None,
                    "context" => d.context.cut = true,
                    "wrong numeric" => {
                        d.payload.text = d
                            .payload
                            .text
                            .as_str()
                            .replace("433 ms", "555 ms")
                            .try_into()
                            .unwrap()
                    }
                    "schema" => {}
                    _ => panic!("unknown case"),
                }
                Some(p)
            })
            .unwrap();
        assert_eq!(r.result, IncidentResult::Stale, "{case}");
        assert_eq!(r.saved.unwrap().brief.state, f.failed.state);
        assert_eq!(r.entries.len(), 1);
        assert_eq!(count(&s, "proposals"), 0);
        assert_eq!(count(&s, "approvals"), 0);
    }
}

#[test]
fn wrong_owner_or_stop_never_runs_the_projection() {
    for case in ["stop", "run", "request", "key", "start", "claim", "clock"] {
        let mut s = ready();
        let mut f = paid(&mut s);
        match case {
            "stop" => {
                let stopped = finish(&f.record, IncidentEnd::Stopped);
                let stopped = SessionRecord {
                    ran_ms: f.record.ran_ms,
                    ..stopped
                };
                s.close_incident(
                    &f.claim,
                    Some(&f.run),
                    IncidentEnd::Stopped,
                    &stopped,
                    None,
                    at("11:31"),
                )
                .unwrap();
            }
            "run" => f.run.push('0'),
            "request" => f.request = crate::ids::request_id(t("11:38")).unwrap(),
            "key" => f.key.push('a'),
            "start" => f.started_at = at("11:28"),
            "claim" => f.claim.registration = [1; 16],
            "clock" => f.record.ran_ms += 1,
            _ => panic!("unknown case"),
        }
        assert!(
            s.finish_incident(&f, &Accept, at("11:31"), |_, _| panic!())
                .is_err(),
            "{case}"
        );
        assert_eq!(count(&s, "proposals"), 0);
    }
}

#[test]
fn late_rollback_preserves_one_finish_and_restart_only_replays_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let f = paid(&mut s);
    policy(&mut s, None, Level::Auto);
    let before = dump(&s);
    s.connection().execute_batch("CREATE TEMP TRIGGER abort_tool BEFORE INSERT ON agent_entries WHEN NEW.n=3 BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(
        s.finish_incident(&f, &Accept, at("11:31"), projected)
            .is_err()
    );
    assert_eq!(dump(&s), before);
    assert_eq!(count(&s, "agent_entries"), 0);
    assert_eq!(s.pending_incidents(None, 2).unwrap().len(), 1);
    s.connection()
        .execute_batch("DROP TRIGGER abort_tool;")
        .unwrap();
    assert_eq!(
        s.finish_incident(&f, &Accept, at("11:31"), projected)
            .unwrap()
            .result,
        IncidentResult::Published
    );
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(
        s.finish_incident(&f, &Accept, at("11:32"), |_, _| panic!())
            .unwrap()
            .result,
        IncidentResult::Replay
    );
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn no_callback_after_source_loss_resolution_or_a_bad_charge() {
    for case in ["route", "resolution", "failed", "unpaid", "early"] {
        let mut s = ready();
        let f = searched(&mut s, &["11:20", "11:21"]);
        match case {
            "early" => s
                .ledger_charge(
                    LEDGER,
                    &LedgerCharge {
                        usd: 0,
                        session_total: Some(0),
                        estimated: false,
                        at: at("11:28"),
                        failed: false,
                    },
                )
                .unwrap(),
            "unpaid" => {}
            _ => charge(&mut s, case == "failed"),
        }
        if case == "route" {
            s.forget_bridge(&bridge("slack"), t("11:30")).unwrap();
        }
        if case == "resolution" {
            let mut e = alert("resolved", "11:30");
            e["kind"] = json!("alert.resolved");
            e["fields"] = json!({});
            results::push(&mut s, "splunk", vec![e], t("11:30"));
        }
        let result = s
            .finish_incident(&f, &Accept, at("11:31"), |_, _| panic!("{case}"))
            .unwrap();
        assert_eq!(result.result, IncidentResult::Stale);
        assert_eq!(
            s.agent_session(&f.claim.session)
                .unwrap()
                .unwrap()
                .head
                .state,
            f.failed.state
        );
        assert_eq!(count(&s, "proposals"), 0);
    }
}
mod guards;
mod oncall;
mod unavailable;

#[test]
fn only_the_original_utc_measurements_range_and_coverage_can_appear() {
    let mut accepted = Vec::new();
    for case in [
        "control",
        "measurement",
        "range",
        "coverage",
        "recovery",
        "reason",
        "gap",
        "partial",
        "invented failure",
    ] {
        let mut s = ready();
        let f = paid(&mut s);
        policy(&mut s, None, Level::Auto);
        let out = s
            .finish_incident(&f, &Accept, at("11:31"), |receipt, dest| {
                let mut p = projected(receipt, dest)?;
                let d = p.draft.as_mut()?;
                let mut text = d.payload.text.as_str().to_owned();
                let risk = d.packet.risk.as_mut()?;
                match case {
                    "control" => {}
                    "measurement" => text = text.replace("433 ms at 11:20", "433 ms at 09:59"),
                    "range" => {
                        d.packet.sources[1].note = Some(
                            "2 samples from 2026-12-15 09:59 UTC to 2026-12-15 10:00 UTC".into(),
                        )
                    }
                    "coverage" => {
                        *risk = risk.replace("11:19 UTC", "10:05 UTC");
                        text = text.replace("11:19 UTC", "10:05 UTC");
                    }
                    "recovery" => {
                        risk.push_str(" Recovery confirmed.");
                        text.push_str(" Recovery confirmed.");
                    }
                    "reason" => {
                        d.packet.why_now = d.packet.why_now.replace("11:21", "11:20");
                        text = text.replacen("11:21", "11:20", 1);
                    }
                    "gap" => {
                        risk.truncate(risk.find(" No scan data")?);
                        text.truncate(text.find(" No scan data")?);
                    }
                    "partial" => {
                        *risk = risk.replace("Partial scan coverage", "Complete scan coverage");
                        text = text.replace("Partial scan coverage", "Complete scan coverage");
                    }
                    "invented failure" => {
                        *risk = risk.replace("No scan data", "Scans failed");
                        text = text.replace("No scan data", "Scans failed");
                    }
                    _ => panic!(),
                }
                d.payload.text = text.try_into().unwrap();
                Some(p)
            })
            .unwrap();
        if out.result == IncidentResult::Published {
            accepted.push(case);
            assert_eq!(count(&s, "approvals"), 1);
        } else {
            assert_eq!(out.result, IncidentResult::Stale);
            assert_eq!(out.saved.unwrap().brief.state, f.failed.state);
            assert_eq!(out.entries.len(), 1);
            assert_eq!(count(&s, "proposals"), 0);
            assert_eq!(count(&s, "approvals"), 0);
        }
    }
    assert_eq!(accepted, ["control"]);
}
