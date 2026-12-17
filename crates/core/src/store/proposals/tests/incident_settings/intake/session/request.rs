use super::*;
use crate::store::{IncidentConsent, IncidentResolution};
use armageddon_proto::RequestId;

fn accepted(s: &mut Store) -> (IncidentClaim, String, SessionRecord, NewAsk) {
    accepted_with(s, &mut |_, _| {})
}
fn accepted_with(
    s: &mut Store,
    hook: &mut dyn FnMut(&mut Store, &str),
) -> (IncidentClaim, String, SessionRecord, NewAsk) {
    let (c, run, r, a) = configured_with(s, hook);
    s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    s.answer_incident_at(
        &a.id,
        &Answer::Permission(PermissionChoice::AllowOnce),
        at("11:27"),
        &r,
        at("11:27"),
    )
    .unwrap();
    (c, run, r, a)
}
fn read(s: &mut Store, c: &IncidentClaim, run: &str, a: &NewAsk) -> RequestId {
    s.reserve_incident(c, run, Some(&a.id), &a.key, at("11:27"), |g| {
        assert!(matches!(&g.consent, IncidentConsent::You(row) if row.id==a.id));
        assert_eq!(g.key, a.key);
        assert_eq!(g.window.from(), at("11:19"));
        assert_eq!(g.call.deadline, at("11:30"));
        assert_eq!(g.call.params["limit"], 50);
        Some(g.call.request_id.clone())
    })
    .unwrap()
    .unwrap()
}
#[test]
fn v40_inflight_plan_allows_recovery_but_no_post_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incident.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, _, a) = accepted(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V41)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 40);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert_eq!(count(&s, "requests"), 0);
    assert!(
        s.reserve_incident::<()>(&c, &run, Some(&a.id), &a.key, at("11:28"), |_| panic!(
            "recovered a live dispatch"
        ))
        .unwrap()
        .is_none()
    );
    assert_eq!(s.pending_incidents(None, 8).unwrap().len(), 1);
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn only_one_reservation_and_four_same_id_attempts_even_after_a_lost_ack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("four.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, _, a) = accepted(&mut s);
    let id = read(&mut s, &c, &run, &a);
    for ordinal in 1..=4 {
        for wrong in [ordinal - 1, ordinal + 1] {
            assert!(
                !s.attempt_incident_request(&c.session, &id, wrong, at("11:28"), |_| true)
                    .unwrap()
            );
        }
        assert!(
            s.incident_request_current(&c.session, &id, at("11:28"), |_| true)
                .unwrap()
        );
        assert!(
            s.attempt_incident_request(&c.session, &id, ordinal, at("11:28"), |_| true)
                .unwrap()
        );
    }
    assert!(
        !s.attempt_incident_request(&c.session, &id, 5, at("11:28"), |_| true)
            .unwrap()
    );
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:28")).unwrap(),
        IncidentResolution::Pending
    ));
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert!(
        s.reserve_incident::<()>(&c, &run, Some(&a.id), &a.key, at("11:28"), |_| panic!())
            .unwrap()
            .is_none()
    );
    assert!(
        !s.incident_request_current(&c.session, &id, at("11:28"), |_| true)
            .unwrap()
    );
    assert_eq!(count(&s, "requests"), 1);
}

use crate::store::{Recorded, ResultCheck};
use armageddon_proto::{RequestOutcome, requests::RequestStatus};

fn sent(s: &mut Store) -> (IncidentClaim, RequestId) {
    let (c, run, _, a) = accepted(s);
    let id = read(s, &c, &run, &a);
    assert!(
        s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
            .unwrap()
    );
    (c, id)
}
fn outcome(id: &RequestId, events: u32) -> RequestOutcome {
    RequestOutcome {
        request_id: id.clone(),
        at: at("11:28"),
        status: RequestStatus::Completed,
        events,
        result: None,
        error: None,
    }
}
fn complete(s: &mut Store, id: &RequestId, events: u32) {
    let (result, changes) = s
        .record_outcome_with_changes(
            &bridge("splunk"),
            &outcome(id, events),
            &ResultCheck::None,
            t("11:29"),
        )
        .unwrap();
    assert_eq!(result, Recorded::Stored);
    assert!(changes.answers.is_empty());
    assert_eq!(changes.ids, std::slice::from_ref(id));
}
fn hit(id: &RequestId, minute: &str) -> Value {
    json!({"id":format!("splunk:sample:{minute}"),"kind":"query.result","subject":SUBJECT,"scope":SCOPE,"request_id":id,"occurred_at":t(minute),
    "fields":{"metric":"Checkout p95","unit":"ms","value":433,"span_seconds":60}})
}
fn deliver(s: &mut Store, events: Vec<Value>) {
    results::push(s, "splunk", events, t("11:28"));
}

#[test]
fn the_first_receipt_freezes_the_exact_hits_and_echo_without_moving_the_deadline() {
    let mut s = ready();
    let (c, id) = sent(&mut s);
    let mut echo = alert("a", "11:21");
    echo["request_id"] = json!(&id);
    echo["observed_at"] = json!(t("11:28"));
    let row = hit(&id, "11:22");
    deliver(&mut s, vec![echo, row.clone(), row]);
    assert!(s.incident_evidence(&c.key, t("11:28")).unwrap().is_some());
    complete(&mut s, &id, 2);
    assert!(
        !s.incident_request_current(&c.session, &id, at("11:29"), |_| true)
            .unwrap()
    );
    assert_eq!(
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 2),
            &ResultCheck::None,
            t("11:30")
        )
        .unwrap(),
        Recorded::Duplicate
    );
    assert_eq!(
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 0),
            &ResultCheck::None,
            t("11:30")
        )
        .unwrap(),
        Recorded::Conflict
    );
    let mut late = hit(&id, "11:22");
    late["fields"]["value"] = json!(444);
    results::push(
        &mut s,
        "splunk",
        vec![alert("a", "11:21"), late, hit(&id, "11:23")],
        t("11:31"),
    );
    let IncidentResolution::Ready(receipt) =
        s.incident_resolution(&c.session, &id, at("11:31")).unwrap()
    else {
        panic!("lost first receipt")
    };
    assert_eq!(receipt.hits.len(), 2);
    assert_eq!(receipt.grant.started_at, at("11:27"));
    assert_eq!(receipt.received_at, at("11:29"));
    assert_eq!(receipt.outcome, outcome(&id, 2));
    assert!(receipt.grant.evidence.trigger.event.request_id.is_none());
    assert!(
        receipt
            .hits
            .iter()
            .all(|h| h.event.request_id.as_ref() == Some(&id))
    );
    assert!(receipt.hits.iter().any(|h| h.event.fields.get("value")
        == Some(&armageddon_proto::events::FieldValue::Number(433.into()))));
    assert_eq!(count(&s, "proposals"), 0);
}
#[test]
fn failed_delivery_beats_a_late_success_even_when_the_public_queue_accepts_it() {
    let mut s = ready();
    let (c, id) = sent(&mut s);
    s.request_failed(
        &id,
        &armageddon_proto::ErrorDetail::new(armageddon_proto::ErrorCode::Unavailable, "failed"),
        t("11:28"),
    )
    .unwrap();
    complete(&mut s, &id, 0);
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
        IncidentResolution::Failed
    ));
}

#[test]
fn preallowed_uses_the_frozen_window_without_synthesizing_a_prompt() {
    let mut s = ready();
    add(&mut s);
    let key = live(&mut s);
    let c = claim(&mut s, &key);
    let (run, _) = launch(&mut s, &c);
    let key: String = s
        .connection()
        .query_row("SELECT search_key FROM incident_sessions", [], |r| r.get(0))
        .unwrap();
    let extra = json!({"scan_id":"two","scope":SCOPE,"status":"complete","window":{"from":t("11:24"),"to":t("11:27")},
      "events":0,"started_at":t("11:27"),"finished_at":t("11:27")});
    let report = s
        .ingest_scans(
            &bridge("splunk"),
            &[serde_json::from_value(extra).unwrap()],
            t("11:27"),
        )
        .unwrap();
    assert!(report.response.rejected.is_empty());
    let id = s
        .reserve_incident(&c, &run, None, &key, at("11:27"), |g| {
            assert!(matches!(g.consent, IncidentConsent::Preallowed));
            assert_eq!(g.window.to(), at("11:24"));
            assert_eq!(g.call.params["query"], format!("  {QUERY} "));
            Some(g.call.request_id.clone())
        })
        .unwrap()
        .unwrap();
    assert!(
        s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
            .unwrap()
    );
    s.request_sent(&id, t("11:27")).unwrap();
    assert!(
        !s.attempt_incident_request(&c.session, &id, 2, at("11:28"), |_| true)
            .unwrap()
    );
    complete(&mut s, &id, 0);
    let IncidentResolution::Ready(receipt) =
        s.incident_resolution(&c.session, &id, at("11:29")).unwrap()
    else {
        panic!()
    };
    assert!(receipt.hits.is_empty());
    for table in ["agent_asks", "agent_rules", "proposals", "actions"] {
        assert_eq!(count(&s, table), 0);
    }
}

#[test]
fn the_writer_rejects_the_wrong_run_grant_and_command_without_a_queue_row() {
    let mut s = ready();
    let (c, run, r, a) = configured(&mut s);
    let yes = Answer::Permission(PermissionChoice::AllowOnce);
    let reject = |s: &mut Store, c: &IncidentClaim, run: &str, id, key: &str, now| {
        assert!(
            s.reserve_incident::<()>(c, run, id, key, now, |_| panic!("unexpected grant"))
                .unwrap()
                .is_none()
        );
        assert_eq!(count(s, "requests"), 0);
    };
    let id = Some(&a.id);
    let now = at("11:27");
    reject(&mut s, &c, &run, None, &a.key, now);
    s.ask_incident(&a, &waiting(&r, &a), at("11:26")).unwrap();
    reject(&mut s, &c, &run, id, &a.key, now);
    s.answer_incident(&a.id, &yes, now, &r).unwrap();
    reject(&mut s, &c, &run, None, &a.key, now);
    reject(&mut s, &c, &run, id, "other", now);
    reject(&mut s, &c, "other", id, &a.key, now);
    reject(&mut s, &c, &run, id, &a.key, at("11:26"));
    reject(&mut s, &c, &run, id, &a.key, at("11:30"));
    let mut wrong = c.clone();
    wrong.mapping_id = None;
    reject(&mut s, &wrong, &run, id, &a.key, now);
    assert!(
        s.reserve_incident::<()>(&c, &run, id, &a.key, now, |_| None)
            .unwrap()
            .is_none()
    );
    assert_eq!(count(&s, "requests"), 0);
    s.connection()
        .execute_batch(
            "DROP TRIGGER agent_asks_end_once; UPDATE agent_asks SET answered_by='rule';",
        )
        .unwrap();
    assert!(
        s.reserve_incident::<()>(&c, &run, id, &a.key, now, |_| panic!())
            .is_err()
    );
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn the_first_claim_and_receipt_survive_concurrency_and_late_database_faults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("writers.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, _, a) = accepted(&mut s);
    let reserve = |s: &mut Store| {
        s.reserve_incident(&c, &run, Some(&a.id), &a.key, at("11:27"), |g| {
            Some(g.call.request_id.clone())
        })
    };
    s.connection().execute_batch("CREATE TEMP TRIGGER inject BEFORE INSERT ON incident_reads BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(reserve(&mut s).is_err());
    assert_eq!(count(&s, "requests"), 0);
    s.connection().execute_batch("DROP TRIGGER inject").unwrap();
    let mut other = Store::open(&path).unwrap();
    start(&mut other);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| reserve(&mut s).unwrap());
        let second = reserve(&mut other).unwrap();
        (first.join().unwrap(), second)
    });
    let (s, other, id) = match results {
        (Some(id), None) => (&mut s, &mut other, id),
        (None, Some(id)) => (&mut other, &mut s, id),
        _ => panic!("expected one dispatch"),
    };
    assert!(
        !other
            .attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
            .unwrap()
    );
    assert!(
        !s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| false)
            .unwrap()
    );
    assert!(
        s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
            .unwrap()
    );
    s.connection().execute_batch("CREATE TEMP TRIGGER inject BEFORE UPDATE OF state ON incident_reads BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    assert!(
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 0),
            &ResultCheck::None,
            t("11:29")
        )
        .is_err()
    );
    assert!(s.request(&id).unwrap().unwrap().outcome.is_none());
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
        IncidentResolution::Pending
    ));
    s.connection().execute_batch("DROP TRIGGER inject").unwrap();
    complete(s, &id, 0);
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
        IncidentResolution::Ready(_)
    ));
}

#[test]
fn each_attempt_and_the_first_success_require_the_same_source_and_grant() {
    for case in [
        "settings",
        "route",
        "remove",
        "resolution",
        "echo edit",
        "foreign echo",
        "charged",
        "queue",
        "params",
    ] {
        let mut s = ready();
        let (c, id) = sent(&mut s);
        match case {
            "settings" => {
                let mut settings = s.agent_settings().unwrap();
                settings.investigator_ask.clear();
                s.put_agent_settings(&PutAgentSettings { settings })
                    .unwrap();
            }
            "route" => {
                s.forget_bridge(&bridge("slack"), t("11:28")).unwrap();
            }
            "remove" => {
                s.forget_bridge(&bridge("splunk"), t("11:28")).unwrap();
            }
            "resolution" => {
                let mut e = alert("later", "11:27");
                e["kind"] = json!("alert.resolved");
                deliver(&mut s, vec![e]);
            }
            "echo edit" | "foreign echo" => {
                let mut e = alert("a", "11:21");
                if case == "echo edit" {
                    e["fields"]["value"] = json!(911);
                    e["request_id"] = json!(&id);
                } else {
                    e["request_id"] = json!(crate::ids::request_id(t("11:28")).unwrap());
                }
                deliver(&mut s, vec![e]);
                deliver(&mut s, vec![alert("a", "11:21")]);
            }
            "charged" => charge(&mut s, false),
            "queue" => {
                s.connection()
                    .execute("UPDATE requests SET deadline=deadline+1", [])
                    .unwrap();
            }
            _ => {
                s.connection()
                    .execute(
                        "UPDATE requests SET params=json_set(params,'$.limit',49)",
                        [],
                    )
                    .unwrap();
            }
        }
        assert!(
            !s.attempt_incident_request(&c.session, &id, 2, at("11:28"), |_| true)
                .unwrap(),
            "{case}"
        );
        complete(&mut s, &id, 0);
        assert!(
            matches!(
                s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
                IncidentResolution::Stale
            ),
            "{case}"
        );
    }
}

#[test]
fn a_late_final_or_expiry_cannot_buy_more_time_even_after_restart() {
    for sweep in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("expiry.db");
        let mut s = Store::open(&path).unwrap();
        setup(&mut s);
        let (c, id) = sent(&mut s);
        assert!(
            !s.attempt_incident_request(&c.session, &id, 2, at("11:30"), |_| true)
                .unwrap()
        );
        if sweep {
            assert_eq!(
                s.expire_requests(t("11:30")).unwrap(),
                std::slice::from_ref(&id)
            );
        }
        s.record_outcome(
            &bridge("splunk"),
            &outcome(&id, 0),
            &ResultCheck::None,
            t("11:30"),
        )
        .unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert!(matches!(
            s.incident_resolution(&c.session, &id, at("11:28")).unwrap(),
            IncidentResolution::Expired
        ));
    }
}

#[test]
fn an_unacknowledged_reservation_cannot_post_after_restart_and_can_be_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unacknowledged.db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    let (c, run, r, a) = accepted(&mut s);
    let id = read(&mut s, &c, &run, &a);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    start(&mut s);
    assert!(
        !s.attempt_incident_request(&c.session, &id, 1, at("11:28"), |_| true)
            .unwrap()
    );
    let stopped = finish(&r, IncidentEnd::Interrupted);
    s.close_incident(
        &c,
        Some(&run),
        IncidentEnd::Interrupted,
        &stopped,
        None,
        at("11:31"),
    )
    .unwrap();
    complete(&mut s, &id, 0);
    assert!(matches!(
        s.incident_resolution(&c.session, &id, at("11:31")).unwrap(),
        IncidentResolution::Stale
    ));
    assert!(s.pending_incidents(None, 1).unwrap().is_empty());
    assert_eq!(count(&s, "proposals"), 0);
}

#[test]
fn stopped_and_failed_runs_keep_their_ended_ask_even_after_a_delivery() {
    for end in [IncidentEnd::Stopped, IncidentEnd::Failed] {
        let mut s = ready();
        let (c, run, r, a) = accepted(&mut s);
        let id = read(&mut s, &c, &run, &a);
        assert!(
            s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
                .unwrap()
        );
        deliver(&mut s, vec![hit(&id, "11:22")]);
        assert_eq!(count(&s, "incident_hits"), 1);
        charge(&mut s, true);
        let done = finish(&r, end);
        let out = s
            .close_incident(&c, Some(&run), end, &done, None, at("11:31"))
            .unwrap();
        assert_eq!(out.saved.unwrap().brief.state, done.state);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(count(&s, "incident_hits"), 0);
        assert!(
            !s.attempt_incident_request(&c.session, &id, 2, at("11:29"), |_| true)
                .unwrap()
        );
        assert_eq!(count(&s, "proposals"), 0);
    }
}

#[test]
fn an_unattempted_incomplete_or_inconsistent_answer_is_never_a_receipt() {
    for case in [
        "unattempted",
        "missing",
        "changed",
        "metric",
        "unit",
        "span",
        "grid",
        "duplicate minute",
        "out of window",
        "before",
        "future",
        "subject",
        "scope",
        "untagged",
    ] {
        let mut s = ready();
        let (c, run, _, a) = accepted(&mut s);
        let id = read(&mut s, &c, &run, &a);
        let mut count = 1;
        let mut result = outcome(&id, 1);
        let mut first = hit(&id, "11:22");
        let mut rows = Vec::new();
        if case != "unattempted" {
            assert!(
                s.attempt_incident_request(&c.session, &id, 1, at("11:27"), |_| true)
                    .unwrap()
            );
        }
        match case {
            "unattempted" => count = 0,
            "changed" => {
                rows.push(first.clone());
                first["fields"]["value"] = json!(702);
            }
            "metric" => first["fields"]["metric"] = json!("Checkout p50"),
            "unit" => first["fields"]["unit"] = json!("seconds"),
            "span" => first["fields"]["span_seconds"] = json!(120),
            "grid" => first["occurred_at"] = json!(results::at("11:22", 10)),
            "duplicate minute" => {
                rows.push(first.clone());
                first["id"] = json!("splunk:sample:another");
                count = 2;
            }
            "out of window" => first = hit(&id, "11:24"),
            "before" => result.at = at("11:26"),
            "future" => result.at = at("11:30"),
            "subject" => first["subject"] = json!("splunk:search:other"),
            "scope" => first["scope"] = json!("saved:5xx"),
            "untagged" => {
                first.as_object_mut().unwrap().remove("request_id");
            }
            _ => {}
        }
        result.events = count;
        if !matches!(case, "missing" | "unattempted") {
            rows.push(first);
            deliver(&mut s, rows);
        }
        s.record_outcome(&bridge("splunk"), &result, &ResultCheck::None, t("11:29"))
            .unwrap();
        assert!(
            matches!(
                s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
                IncidentResolution::Failed | IncidentResolution::Stale
            ),
            "{case}"
        );
        assert_eq!(super::count(&s, "incident_hits"), 0);
    }
}

#[test]
fn private_hit_capture_is_bounded_by_count_and_encoded_bytes() {
    for large in [false, true] {
        let mut s = ready();
        let (c, id) = sent(&mut s);
        let n = if large { 24 } else { 51 };
        for i in 0..n {
            let mut row = hit(&id, "11:22");
            row["id"] = json!(format!("splunk:sample:row{i}"));
            if large {
                row["text"] = json!("\u{1}".repeat(65536));
            }
            deliver(&mut s, vec![row]);
            if !large && i == 49 {
                assert_eq!(count(&s, "incident_hits"), 50);
            }
            if large && i == 1 {
                assert_eq!(count(&s, "incident_hits"), 2);
            }
        }
        assert_eq!(count(&s, "incident_hits"), 0);
        complete(&mut s, &id, 0);
        assert!(matches!(
            s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
            IncidentResolution::Failed
        ));
    }
}

#[test]
fn a_pending_read_cannot_use_a_replaced_sample_or_a_retracted_observation() {
    for kind in ["sample", "trigger"] {
        let mut s = ready();
        let (c, id) = sent(&mut s);
        let mut row = hit(&id, "11:22");
        deliver(&mut s, vec![row.clone()]);
        if kind == "sample" {
            row.as_object_mut().unwrap().remove("request_id");
        } else {
            row = alert("a", "11:21");
        }
        row["fields"]["value"] = json!(4);
        deliver(&mut s, vec![row]);
        complete(&mut s, &id, 1);
        assert!(
            !matches!(
                s.incident_resolution(&c.session, &id, at("11:29")).unwrap(),
                IncidentResolution::Ready(_)
            ),
            "{kind}"
        );
    }
}

#[test]
fn repeated_transport_tags_keep_one_investigation_and_cannot_extend_the_receipt() {
    for after in [true, false] {
        let mut s = ready();
        let (c, id) = sent(&mut s);
        let n = count(&s, "workstreams");
        let mut e = alert("a", "11:21");
        e["request_id"] = json!(&id);
        if after {
            complete(&mut s, &id, 0);
        }
        deliver(&mut s, vec![e.clone(), e.clone()]);
        e["raw"] = json!({"transport":"ignored"});
        e["observed_at"] = json!(t("11:28"));
        deliver(&mut s, vec![e]);
        if !after {
            complete(&mut s, &id, 1);
        }
        let IncidentResolution::Ready(receipt) =
            s.incident_resolution(&c.session, &id, at("11:29")).unwrap()
        else {
            panic!("lost observation, after={after}")
        };
        assert_eq!(receipt.hits.len(), usize::from(!after));
        assert_eq!(receipt.grant.claim.alert.event, c.alert.event);
        assert!(receipt.grant.evidence.trigger.event.request_id.is_none());
        assert_eq!(count(&s, "incident_intake"), 1);
        assert_eq!(count(&s, "workstreams"), n);
        assert!(s.incident_work(None, 25).unwrap().keys.is_empty());
    }
}
mod finish;
mod resume;
