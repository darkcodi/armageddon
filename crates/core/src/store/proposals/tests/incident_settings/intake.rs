mod session;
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
        decisions: Vec::new(),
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

/// Keep only the channel the saved route doesn't use.
fn only_g88(h: &mut Value) {
    h["scopes"]
        .as_array_mut()
        .unwrap()
        .retain(|x| x["id"] == "channel:G88");
}

/// The outage half of V39's "slack" case. V43 drops availability from the
/// route. Its identity, scope and declaration still end the observation.
#[test]
fn a_slack_outage_keeps_the_observation_but_a_route_change_ends_it() {
    for case in ["outage", "account", "scope", "send"] {
        let mut s = ready();
        add(&mut s);
        let key = live(&mut s);
        let mut h = slack();
        match case {
            "outage" => {
                h["state"] = json!("error");
                h["message"] = json!("unavailable");
            }
            "account" => h["account"]["id"] = json!("U2"),
            "scope" => only_g88(&mut h),
            _ => h["action_kinds"] = json!([]),
        }
        declare(&mut s, "slack", h);
        let during = s.incident_evidence(&key, t("11:26")).unwrap().is_some();
        declare(&mut s, "slack", slack());
        let after = s.incident_evidence(&key, t("11:26")).unwrap().is_some();
        let outage = case == "outage";
        assert_eq!((during, after), (outage, outage), "{case}");
        assert_eq!(
            s.incident_work(None, 25).unwrap().keys.len(),
            usize::from(outage),
            "{case}"
        );
        assert_eq!(
            stage(&s, "a"),
            if outage { "ready" } else { "stale" },
            "{case}"
        );
    }
}

fn live(s: &mut Store) -> crate::store::IncidentKey {
    start(s);
    push(s, alert("a", "11:21"));
    report(s, "one", "partial");
    assert!(commit(s).incidents);
    s.incident_work(None, 25).unwrap().keys.remove(0)
}

/// The scan arrives after triage, so the observation waits in between.
fn live_with(s: &mut Store, hook: &mut dyn FnMut(&mut Store, &str)) -> crate::store::IncidentKey {
    start(s);
    push(s, alert("a", "11:21"));
    assert!(!commit(s).incidents);
    assert_eq!(stage(s, "a"), "waiting");
    hook(s, "waiting");
    assert!(report(s, "one", "partial"));
    s.incident_work(None, 25).unwrap().keys.remove(0)
}

fn stage(s: &Store, name: &str) -> String {
    s.connection()
        .query_row(
            "SELECT stage FROM incident_intake WHERE event_id=?1",
            [format!("splunk:fired:{name}")],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn duplicate_metadata_and_declarations_never_recreate_a_grant() {
    for case in [
        "metadata",
        "delete",
        "edit",
        "source",
        "sender",
        "disable",
        "ask",
        "mapping",
        "close",
        "scope",
        "registration",
    ] {
        let mut s = ready();
        let saved = add(&mut s);
        let key = live(&mut s);
        let evidence = s.incident_evidence(&key, t("11:26")).unwrap().unwrap();
        let e = alert("a", "11:21");
        push(&mut s, e.clone());
        assert!(s.incident_evidence(&key, t("11:26")).unwrap().is_some());
        match case {
            "registration" => {
                let id = bridge("splunk");
                let original = s
                    .bridges()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.id == id)
                    .unwrap();
                s.forget_bridge(&id, t("11:23")).unwrap();
                s.insert_bridge(&original).unwrap();
                declare(&mut s, "splunk", source());
            }
            "close" => {
                use armageddon_proto::local_api::workstreams::{
                    SetWorkstreamState, WorkstreamState,
                };
                for state in [WorkstreamState::Done, WorkstreamState::Next] {
                    s.set_workstream_state(
                        &SetWorkstreamState {
                            id: evidence.workstream.clone(),
                            state,
                        },
                        t("11:25"),
                    )
                    .unwrap();
                }
            }
            "mapping" => {
                apply(&mut s, &set(&saved, config(&saved)));
            }
            "ask" => {
                for ask in [true, false] {
                    let mut settings = s.agent_settings().unwrap();
                    settings.investigator_ask = if ask { vec![bridge("splunk")] } else { vec![] };
                    s.put_agent_settings(&PutAgentSettings { settings })
                        .unwrap();
                }
            }
            "disable" => {
                for enabled in [false, true] {
                    s.set_bridge_enabled(&bridge("splunk"), enabled, t("11:18"))
                        .unwrap();
                }
            }
            "sender" | "source" | "scope" => {
                let (id, h) = ("splunk", source());
                let mut changed = h.clone();
                match case {
                    "sender" => changed["account"]["id"] = json!("replacement"),
                    "scope" => changed["scopes"] = json!([]),
                    _ => {
                        changed["state"] = json!("error");
                        changed["message"] = json!("unavailable");
                    }
                }
                declare(&mut s, id, changed);
                declare(&mut s, id, h);
            }
            _ => {
                let mut changed = e.clone();
                match case {
                    "metadata" => changed["fields"]["value"] = json!(907),
                    "delete" => changed["deleted"] = json!(true),
                    _ => changed["title"] = json!("changed"),
                }
                push(&mut s, changed);
            }
        }
        push(&mut s, e);
        assert!(
            s.incident_evidence(&key, t("11:26")).unwrap().is_none(),
            "{case}"
        );
        assert!(s.incident_work(None, 25).unwrap().keys.is_empty(), "{case}");
        assert_eq!(count(&s, "incident_intake"), 1);
    }
}

#[test]
fn an_expired_observation_cannot_revive_when_the_clock_moves_back() {
    let mut s = ready();
    let key = live(&mut s);
    s.wake(t("11:51")).unwrap();
    assert_eq!(stage(&s, "a"), "expired");
    assert!(s.incident_evidence(&key, t("11:26")).unwrap().is_none());
    assert!(s.incident_work(None, 25).unwrap().keys.is_empty());
}

#[test]
fn a_scan_from_a_previous_watch_never_becomes_current() {
    for case in ["scope", "registration", "disable", "sender"] {
        let mut s = ready();
        start(&mut s);
        report(&mut s, "old", "complete");
        let id = bridge("splunk");
        match case {
            "scope" => {
                let mut h = source();
                h["scopes"] = json!([]);
                declare(&mut s, "splunk", h);
            }
            "registration" => {
                let original = s
                    .bridges()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.id == id)
                    .unwrap();
                s.forget_bridge(&id, t("11:18")).unwrap();
                s.insert_bridge(&original).unwrap();
            }
            "disable" => {
                for enabled in [false, true] {
                    s.set_bridge_enabled(&id, enabled, t("11:18")).unwrap();
                }
            }
            _ => {
                let mut h = source();
                h["account"]["id"] = json!("different");
                declare(&mut s, "splunk", h);
            }
        }
        declare(&mut s, "splunk", source());
        push(&mut s, alert("a", "11:21"));
        assert!(!commit(&mut s).incidents);
        assert!(!report(&mut s, "old", "complete"));
        assert!(report(&mut s, "new", "partial"));
        let key = &s.incident_work(None, 25).unwrap().keys[0];
        let evidence = s.incident_evidence(key, t("11:25")).unwrap().unwrap();
        assert_eq!(evidence.coverage.complete_until, None, "{case}");
        assert_eq!(
            evidence.coverage.timeline[0].status,
            armageddon_proto::ScanStatus::Partial
        );
        assert!(
            s.coverage_now(&id, t("11:25"))
                .unwrap()
                .iter()
                .any(|x| x.summary.complete_until.is_some())
        );
    }
}

#[test]
fn observation_history_and_resolution_have_distinct_outcomes() {
    for case in ["later", "tied", "resolved", "older", "other", "ambiguous"] {
        let mut s = ready();
        let key = live(&mut s);
        let ws = s
            .incident_evidence(&key, t("11:25"))
            .unwrap()
            .unwrap()
            .workstream;
        let mut e = alert(
            "second",
            match case {
                "tied" => "11:21",
                "older" => "11:20",
                _ => "11:22",
            },
        );
        match case {
            "resolved" | "older" => e["kind"] = json!("alert.resolved"),
            "other" => e["subject"] = json!("splunk:search:search/other"),
            "ambiguous" => e["scope"] = json!("saved:5xx"),
            _ => e["kind"] = json!("query.threshold_breached"),
        }
        push(&mut s, e);
        report(&mut s, "two", "partial");
        let out = commit(&mut s);
        let expected = match case {
            "later" => "superseded",
            "tied" | "ambiguous" => "stale",
            "resolved" => "resolved",
            _ => "ready",
        };
        assert_eq!(stage(&s, "a"), expected, "{case}");
        assert_eq!(
            s.incident_evidence(&key, t("11:25")).unwrap().is_some(),
            expected == "ready"
        );
        if case == "later" {
            assert!(out.incidents);
            let page = s.incident_work(None, 25).unwrap();
            assert_eq!(page.keys.len(), 1);
            assert_ne!(page.keys[0], key);
            let new = s
                .incident_evidence(&page.keys[0], t("11:25"))
                .unwrap()
                .unwrap();
            assert_eq!(new.changes.len(), 1);
            assert_eq!(new.workstream, ws);
        }
    }
}

#[test]
fn no_missing_settings_or_role_can_become_an_unconfigured_observation() {
    for case in ["missing", "corrupt", "role", "mapping"] {
        let mut s = ready();
        start(&mut s);
        match case {
            "missing" => s
                .connection()
                .execute_batch("DELETE FROM agent_settings")
                .unwrap(),
            "corrupt" => s
                .connection()
                .execute_batch("UPDATE agent_settings SET limits='{}'")
                .unwrap(),
            "role" => {
                let mut settings = s.agent_settings().unwrap();
                settings
                    .roles
                    .iter_mut()
                    .find(|r| {
                        r.role == armageddon_proto::local_api::proposals::AgentRole::Investigator
                    })
                    .unwrap()
                    .at_once = 0;
                s.put_agent_settings(&PutAgentSettings { settings })
                    .unwrap();
            }
            _ => {
                add(&mut s);
                s.connection()
                    .execute_batch(
                        "UPDATE incident_searches SET config='{}',channel_registration=NULL",
                    )
                    .unwrap();
            }
        }
        push(&mut s, alert("a", "11:21"));
        assert_eq!(count(&s, "incident_intake"), 0, "{case}");
    }
}

#[test]
fn intake_only_trusts_first_observations_and_the_current_range() {
    for case in [
        "off",
        "declined",
        "history",
        "edit",
        "threshold_low",
        "info",
        "unwatched",
        "request",
        "mine",
        "answered",
        "truncated",
        "not_declared",
        "resolved_first",
        "tied_first",
    ] {
        let mut s = ready();
        s.begin_intake().unwrap();
        if case != "off" {
            s.enable_incident_intake();
        }
        let mut e = alert("a", "11:21");
        match case {
            "history" => e["occurred_at"] = json!(t("11:17")),
            "edit" => e["edited_at"] = json!(t("11:22")),
            "threshold_low" => {
                e["kind"] = json!("query.threshold_breached");
                e["fields"]["severity"] = json!("low");
            }
            "info" => e["fields"]["severity"] = json!("info"),
            "unwatched" => e["scope"] = json!("saved:unwatched"),
            "truncated" => e["truncated"] = json!(true),
            "request" => e["request_id"] = json!("req_01M9WPRWJ0QZ3DANRQP3HAHVDZ"),
            "mine" => e["actor"] = json!({"id":"ops","name":"me","is_me":true}),
            "answered" | "resolved_first" | "tied_first" => {
                let mut other = alert(
                    "later",
                    if case == "tied_first" {
                        "11:21"
                    } else {
                        "11:22"
                    },
                );
                other["kind"] = json!("alert.resolved");
                if case == "answered" {
                    other["actor"] = json!({"id":"ops","name":"me","is_me":true});
                }
                push(&mut s, other);
            }
            "not_declared" => {
                let mut h = source();
                h["event_kinds"] = json!(["query.threshold_breached"]);
                declare(&mut s, "splunk", h);
            }
            _ => {}
        }
        let before = count(&s, "workstreams");
        push(&mut s, e.clone());
        s.enable_incident_intake();
        let mut update = write(&s);
        update.events = vec![update.through];
        let out = s
            .record_triage_with_incidents(&update, |_| true, |_| case != "declined")
            .unwrap();
        assert!(!out.incidents, "{case}");
        push(&mut s, alert("a", "11:21"));
        assert!(!report(&mut s, "one", "partial"), "{case}");
        assert!(s.incident_work(None, 1).unwrap().keys.is_empty(), "{case}");
        assert_eq!(before, count(&s, "workstreams"), "{case}");
    }
}

#[test]
fn a_failed_or_unrelated_report_does_not_resolve_or_confirm() {
    let mut s = ready();
    start(&mut s);
    let mut e = alert("a", "11:20");
    e["scan_id"] = json!("wanted");
    push(&mut s, e);
    assert!(!commit(&mut s).incidents);
    assert!(!report(&mut s, "other", "partial"));
    assert_eq!(stage(&s, "a"), "waiting");
    assert!(!report(&mut s, "wanted", "failed"));
    assert_eq!(stage(&s, "a"), "stale");
    assert!(!report(&mut s, "wanted", "complete"));
    assert!(!report(&mut s, "backfill", "complete"));
    assert!(s.incident_work(None, 1).unwrap().keys.is_empty());
}

#[test]
fn cursor_rollback_and_two_writers_leave_one_exact_investigation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mut s = Store::open(&path).unwrap();
    setup(&mut s);
    start(&mut s);
    let before = count(&s, "workstreams");
    let cursor = s.intake_cursor().unwrap();
    push(&mut s, alert("a", "11:20"));
    report(&mut s, "one", "partial");
    let update = write(&s);
    s.connection().execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE ON agent_intake BEGIN SELECT RAISE(ABORT,'late'); END;").unwrap();
    assert!(
        s.record_triage_with_incidents(&update, |_| false, |_| true)
            .is_err()
    );
    assert_eq!(stage(&s, "a"), "intake");
    assert_eq!(s.intake_cursor().unwrap(), cursor);
    assert_eq!(count(&s, "workstreams"), before);
    s.connection().execute_batch("DROP TRIGGER fail").unwrap();
    let mut second = Store::open(&path).unwrap();
    start(&mut second);
    std::thread::scope(|scope| {
        let a = scope.spawn(|| s.record_triage_with_incidents(&update, |_| false, |_| true));
        let b = second.record_triage_with_incidents(&update, |_| false, |_| true);
        let a = a.join().unwrap();
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(a.or(b).unwrap().incidents);
    });
    drop(second);
    let key = s.incident_work(None, 25).unwrap().keys.remove(0);
    assert_eq!(count(&s, "workstreams"), before + 1);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(s.incident_work(None, 25).unwrap().keys.is_empty());
    push(&mut s, alert("a", "11:20"));
    start(&mut s);
    assert_eq!(
        s.incident_work(None, 25).unwrap().keys,
        std::slice::from_ref(&key)
    );
    assert!(s.incident_evidence(&key, t("11:25")).unwrap().is_some());
    assert!(
        s.record_triage_with_incidents(&update, |_| false, |_| true)
            .is_err()
    );
    let mut wrong = key;
    wrong.subject = "splunk:search:foo/bar".try_into().unwrap();
    assert!(s.incident_evidence(&wrong, t("11:25")).unwrap().is_none());
    assert_eq!(count(&s, "workstreams"), before + 1);
}

#[test]
fn bounded_scan_waits_and_pages_cannot_starve_later_generations() {
    let mut s = ready();
    start(&mut s);
    let rows = (0..257)
        .map(|n| {
            let mut e = alert(&format!("p{n}"), "11:21");
            e["subject"] = json!(format!("splunk:search:team/{n}"));
            e
        })
        .collect();
    results::push(&mut s, "splunk", rows, t("11:23"));
    let out = commit(&mut s);
    assert_eq!(out.executed.workstreams.len(), 257);
    assert_eq!(stage(&s, "p256"), "expired");
    assert!(report(&mut s, "one", "partial"));
    let page = s.incident_work(None, usize::MAX).unwrap();
    assert_eq!((page.keys.len(), page.scanned), (25, 25));
    let next = s.incident_work(page.through, 25).unwrap();
    assert_eq!(next.keys.len(), 25);
    assert!(page.through < next.through);
    let later = &next.keys[0];
    let mut stale = Vec::new();
    for n in 0..25 {
        let mut e = alert(&format!("p{n}"), "11:21");
        e["subject"] = json!(format!("splunk:search:team/{n}"));
        e["fields"]["value"] = json!(8);
        stale.push(e);
    }
    results::push(&mut s, "splunk", stale, t("11:24"));
    assert_eq!(s.incident_work(None, 1).unwrap().keys[0], *later);
    assert!(s.incident_evidence(later, t("11:26")).unwrap().is_some());
    let mut cursor = next.through;
    let mut count = 50;
    for _ in 0..11 {
        let page = s.incident_work(cursor, 25).unwrap();
        if page.scanned == 0 {
            assert!(page.through.is_none());
            break;
        }
        count += page.scanned;
        assert!(cursor < page.through);
        cursor = page.through;
    }
    assert_eq!(count, 256);
}

#[test]
fn overlapping_scan_redelivery_preserves_the_original_registration_and_report() {
    let mut s = ready();
    let key = live(&mut s);
    let mut e = alert("a", "11:21");
    e["scan_id"] = json!("next");
    e["observed_at"] = json!(t("11:24"));
    results::push(&mut s, "splunk", vec![e], t("11:24"));
    assert!(!report(&mut s, "next", "partial"));
    assert!(s.incident_evidence(&key, t("11:26")).unwrap().is_some());
    assert_eq!(s.incident_work(None, 25).unwrap().keys, [key]);
}

#[test]
fn a_configured_search_is_specific_to_one_scope_and_subject_and_the_current_ask_policy() {
    let mut s = ready();
    let mut settings = s.agent_settings().unwrap();
    settings.investigator_ask = vec![bridge("splunk")];
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
    let view = add(&mut s);
    start(&mut s);
    let mut other = alert("b", "11:22");
    other["subject"] = json!("splunk:search:other/path");
    push(&mut s, alert("a", "11:21"));
    push(&mut s, other);
    report(&mut s, "pair", "partial");
    let out = commit(&mut s);
    assert!(out.incidents);
    let page = s.incident_work(None, 25).unwrap();
    assert_eq!(page.scanned, 2);
    let a = s
        .incident_evidence(&page.keys[0], t("11:25"))
        .unwrap()
        .unwrap();
    let b = s
        .incident_evidence(&page.keys[1], t("11:25"))
        .unwrap()
        .unwrap();
    assert_eq!(a.mapping.unwrap().id, view.saved.unwrap().id);
    assert_eq!(a.settings.investigator_ask, [bridge("splunk")]);
    assert!(b.mapping.is_none());
    assert_ne!(a.workstream, b.workstream);
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn an_existing_selection_must_have_one_active_owner() {
    use armageddon_proto::local_api::{
        search::{SearchQuery, Section},
        workstreams::{CreateWorkstream, Priority, SetWorkstreamState, WorkstreamState},
    };
    for case in ["exact", "ambiguous", "closed"] {
        let mut s = ready();
        start(&mut s);
        push(&mut s, alert("a", "11:21"));
        let hits = s
            .search_query(&SearchQuery {
                text: SUBJECT.into(),
                section: Some(Section::Refs),
                ..Default::default()
            })
            .unwrap()
            .refs;
        let p = CreateWorkstream {
            key: "first".try_into().unwrap(),
            title: "mine".into(),
            goal: None,
            priority: Priority::Normal,
            links: vec![hits[0].workstream_link().unwrap()],
        };
        let (head, _) = s.create_workstream(&p, t("11:24")).unwrap();
        match case {
            "ambiguous" => {
                s.create_workstream(
                    &CreateWorkstream {
                        key: "two".try_into().unwrap(),
                        ..p
                    },
                    t("11:24"),
                )
                .unwrap();
            }
            "closed" => {
                s.set_workstream_state(
                    &SetWorkstreamState {
                        id: head.id.clone(),
                        state: WorkstreamState::Archived,
                    },
                    t("11:24"),
                )
                .unwrap();
            }
            _ => {}
        }
        let before = count(&s, "workstreams");
        report(&mut s, "one", "partial");
        let out = commit(&mut s);
        assert_eq!(out.incidents, case == "exact");
        assert_eq!(count(&s, "workstreams"), before);
        if case == "exact" {
            let key = &s.incident_work(None, 1).unwrap().keys[0];
            assert_eq!(
                s.incident_evidence(key, t("11:25"))
                    .unwrap()
                    .unwrap()
                    .workstream,
                head.id
            );
        }
    }
}

#[test]
fn a_sender_change_begins_a_new_watch_even_when_the_scope_is_unchanged() {
    let mut s = ready();
    start(&mut s);
    let mut h = source();
    h["account"]["id"] = json!("replacement");
    s.set_hello(
        &bridge("splunk"),
        &serde_json::from_value(h).unwrap(),
        t("11:22"),
    )
    .unwrap();
    push(&mut s, alert("a", "11:21"));
    report(&mut s, "one", "partial");
    assert!(!commit(&mut s).incidents);
    assert_eq!(count(&s, "incident_intake"), 0);
}

#[test]
fn a_scan_never_walks_the_untriaged_backlog_and_the_first_report_still_wins() {
    let mut s = ready();
    start(&mut s);
    let mut named = alert("named", "11:21");
    named["scan_id"] = json!("target");
    let mut untitled = alert("unnamed", "11:21");
    untitled["subject"] = json!("splunk:search:other/latency");
    push(&mut s, named);
    push(&mut s, untitled);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_backlog BEFORE UPDATE ON incident_intake
       WHEN OLD.stage='intake' BEGIN SELECT RAISE(ABORT,'walked pre-triage backlog'); END;",
        )
        .unwrap();
    assert!(!report(&mut s, "initial", "failed"));
    assert!(!report(&mut s, "target", "partial"));
    s.connection()
        .execute_batch("DROP TRIGGER no_backlog")
        .unwrap();
    assert!(commit(&mut s).incidents);
    assert_eq!(stage(&s, "named"), "ready");
    assert_eq!(stage(&s, "unnamed"), "stale");
}
