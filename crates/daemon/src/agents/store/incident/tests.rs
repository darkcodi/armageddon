//! Real V39 intake and scan rows in memory. No host, calls or ledger.
#![allow(clippy::unwrap_used, clippy::panic)]

use super::{claim, current, job, snapshot};
use armageddon_agents::playbook::incident::{
    ConfiguredRoute, SavedSeries, SeriesSpec, State, Unit, search::Plan,
};
use armageddon_core::store::{
    IncidentEvidence, IncidentKey, Mode, Registration, Store, TriageWrite,
};
use armageddon_proto::{
    ScanStatus, Timestamp, Window,
    local_api::AgentRole,
    local_api::agents::{
        asks::{AskWhat, Call},
        settings::PutAgentSettings,
    },
};
use serde_json::json;

const SUBJECT: &str = "splunk:search:ops/p95";
const SCOPE: &str = "saved:latency";
pub(super) const QUERY: &str = "  index=fixture | stats p95(duration)  ";
const REQUEST: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q";
const SESSION: &str = "ses_00000000000000000000000001";

pub(super) fn t(minute: u8) -> Timestamp {
    format!("2026-12-17T11:{minute:02}:00Z").parse().unwrap()
}

fn source(s: &mut Store, system: &str, scope: &str, kind: &str) {
    let endpoint = "http://127.0.0.1:43210";
    let id: armageddon_proto::BridgeId = system.try_into().unwrap();
    s.insert_bridge(&Registration {
        id: id.clone(),
        name: system.into(),
        enabled: true,
        removing: false,
        created_at: t(10),
        mode: Mode::Url(endpoint.parse().unwrap()),
    })
    .unwrap();
    let hello: armageddon_proto::Hello = serde_json::from_value(json!({
        "protocol":"1.0","bridge":{"name":"Private","version":"1"},
        "system":system,"state":"ok","base_url":endpoint,"account":{"id":"U12"},
        "scopes":[{"id":scope,"label":"On call","kind":kind,"interval_seconds":300}],
        "event_kinds":["alert.fired","alert.resolved","query.threshold_breached"],
        "request_kinds":[{"kind":"test.ping"},{"kind":"search"}],
        "action_kinds":[{"kind":"test.echo","label":"Echo","preconditions":[]},
            {"kind":"message.send","label":"Send","preconditions":[]}]
    }))
    .unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    s.set_hello(&id, &hello, t(10).as_jiff()).unwrap();
}

fn fixture(mapped: bool, channel: bool, ask: bool) -> (Store, IncidentKey) {
    seed(Store::open_in_memory().unwrap(), mapped, channel, ask)
}

pub(super) fn seed(mut s: Store, mapped: bool, channel: bool, ask: bool) -> (Store, IncidentKey) {
    source(&mut s, "splunk", SCOPE, "search");
    source(&mut s, "slack", "channel:C42", "channel");
    let bridge: armageddon_proto::BridgeId = "splunk".try_into().unwrap();
    let mut settings = s.agent_settings().unwrap();
    settings.investigator_ask = if ask { vec![bridge.clone()] } else { vec![] };
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
    if mapped {
        let before = s
            .incident_settings(&serde_json::from_value(json!({"bridge":bridge})).unwrap())
            .unwrap();
        let mut config = json!({"subject":SUBJECT,"scope":SCOPE,"query":QUERY,
            "metric":"Latency","unit": if channel {"ms"} else {"%"}});
        if channel {
            config["channel"] = json!(before.channels.first().unwrap());
        }
        let edit = serde_json::from_value(json!({"bridge":bridge,"revision":before.revision,
            "change":{"op":"set","config":config}}))
        .unwrap();
        s.apply_incident_settings(&edit, t(11).as_jiff()).unwrap();
    }
    s.enable_incident_intake();
    s.begin_intake().unwrap();
    let events = [("alert.resolved", 16), ("alert.fired", 21)].map(|(kind, at)| {
        serde_json::from_value(json!({"id":format!("splunk:fired:{at}"),"kind":kind,
            "subject":SUBJECT,"scope":SCOPE,"occurred_at":t(at),
            "fields":{"severity":"high","value":910,"threshold":800,"query":"untrusted"}}))
        .unwrap()
    });
    let through = s
        .ingest_events_with_changes(&bridge, &events, t(23).as_jiff())
        .unwrap()
        .through
        .unwrap();
    let report = |s: &mut Store| {
        let scan = serde_json::from_value(json!({"scan_id":"one","scope":SCOPE,"status":"partial",
            "window":{"from":t(19),"to":t(24)},"events":1,
            "started_at":t(24),"finished_at":t(24),
            "error":{"code":"unavailable","message":"timeout"}}))
        .unwrap();
        let out = s.ingest_scans(&bridge, &[scan], t(24).as_jiff()).unwrap();
        assert!(out.response.rejected.is_empty());
    };
    if mapped {
        report(&mut s);
    }
    let write = TriageWrite {
        at: t(24),
        through,
        events: vec![],
        record: "{}".into(),
        decisions: vec![],
    };
    s.record_triage_with_incidents(
        &write,
        |_| false,
        |e| e.event.event.kind.as_str() == "alert.fired",
    )
    .unwrap();
    if !mapped {
        assert!(s.incident_work(None, 25).unwrap().keys.is_empty());
        report(&mut s);
    }
    let mut page = s.incident_work(None, 25).unwrap();
    assert_eq!(page.keys.len(), 1);
    (s, page.keys.remove(0))
}

pub(super) fn evidence(s: &Store, k: &IncidentKey) -> IncidentEvidence {
    s.incident_evidence(k, t(25).as_jiff()).unwrap().unwrap()
}

fn identity(e: &IncidentEvidence) -> (job::IncidentKey, job::Candidate) {
    (
        job::IncidentKey {
            bridge: e.key.bridge.clone(),
            subject: e.key.subject.clone(),
            generation: e.key.generation,
        },
        job::Candidate {
            session: SESSION.try_into().unwrap(),
            claude: armageddon_agents::SessionId::parse("00000000-0000-4000-8000-000000000001")
                .unwrap(),
            role: e
                .settings
                .roles
                .iter()
                .find(|r| r.role == AgentRole::Investigator)
                .unwrap()
                .clone(),
            at: t(25),
        },
    )
}

pub(super) fn owner(e: &IncidentEvidence) -> job::Claim {
    let (key, candidate) = identity(e);
    claim(key, candidate, e, t(25)).unwrap()
}

fn view(c: &job::Claim, e: IncidentEvidence) -> Option<job::Snapshot> {
    snapshot(
        c,
        &e,
        t(25),
        SESSION.try_into().unwrap(),
        REQUEST.try_into().unwrap(),
        t(28),
    )
}

/// The minute since the last scan is no gap: the next scan, every 5 minutes, isn't due.
#[test]
fn partial_scan_preserves_its_gap_and_no_mapping_is_observation_only() {
    let (s, k) = fixture(false, false, true);
    let e = evidence(&s, &k);
    assert_eq!(e.changes.len(), 1);
    let c = owner(&e);
    let v = view(&c, e).unwrap();
    assert!(c.matches(&v) && v.search.is_none() && c.mapping_revision.is_none());
    assert!(v.current.state() == &State::Observed);
    assert_eq!(v.current.as_of(), t(25));
    assert_eq!(v.current.alert().at, t(21));
    assert_eq!(v.current.alert().value, Some(910.into()));
    assert_eq!(v.current.alert().threshold, Some(800.into()));
    let spans: Vec<_> = v
        .current
        .scans()
        .iter()
        .map(|s| (s.window.from(), s.window.to(), s.status))
        .collect();
    assert_eq!(
        spans,
        [
            (t(10), t(19), None),
            (t(19), t(24), Some(ScanStatus::Partial)),
        ]
    );
    assert_eq!(s.open_requests(&k.bridge).unwrap(), 0);
    assert!(s.open_agent_sessions().unwrap().is_empty());
}

pub(super) fn plan(v: &job::Snapshot) -> Plan<'_> {
    let p = v.search.as_ref().unwrap();
    let unit = match p.unit {
        Unit::Milliseconds => "ms",
        Unit::Percent => "%",
    };
    Plan {
        workstream: &v.workstream,
        settings: &v.settings,
        deadline: p.deadline,
        series: SavedSeries {
            source: &p.source,
            revision: p.revision,
            unit: p.unit,
            spec: SeriesSpec {
                trigger: &v.current,
                session: &v.session,
                request: &p.request,
                query: &p.query,
                limit: 50,
                window: Window::new(t(19), t(24)).unwrap(),
                metric: &p.metric,
                unit,
                span_seconds: 60,
            },
        },
        route: p.channel.as_ref().map(|channel| ConfiguredRoute {
            source: &p.source,
            revision: p.revision,
            channel,
        }),
    }
}

/// The evidence lists the time since the last scan, at 11:24, as a gap. The scope is scanned
/// every 5 minutes, so that time is unscanned only from 11:29.
#[test]
fn the_time_since_the_last_scan_is_unscanned_only_once_the_next_scan_is_due() {
    let (s, k) = fixture(false, false, true);
    for (at, due) in [(t(28), false), (t(29), true)] {
        let e = s.incident_evidence(&k, at.as_jiff()).unwrap().unwrap();
        assert_eq!(
            e.coverage.gaps.last().map(|g| (g.from(), g.to())),
            Some((t(24), at))
        );
        let (key, _) = identity(&e);
        let i = current(&key, &e, at).unwrap();
        let spans: Vec<_> = i
            .scans()
            .iter()
            .map(|s| (s.window.from(), s.window.to(), s.status))
            .collect();
        let mut expected = vec![
            (t(10), t(19), None),
            (t(19), t(24), Some(ScanStatus::Partial)),
        ];
        if due {
            expected.push((t(24), at, None));
        }
        assert_eq!(spans, expected, "{at}");
    }
}

#[test]
fn configured_search_uses_exact_settings_route_and_permission() {
    for ask in [false, true] {
        let (s, k) = fixture(true, ask, ask);
        let e = evidence(&s, &k);
        let c = owner(&e);
        let mapping = e.mapping.as_ref().unwrap();
        assert_eq!(c.mapping_revision, Some(mapping.revision));
        assert_eq!(c.source.registration, e.registration);
        assert_eq!(c.workstream, e.workstream);
        assert_eq!(c.settings_revision, e.settings.revision);
        let registration = mapping.channel_registration;
        let v = view(&c, e).unwrap();
        let p = v.search.as_ref().unwrap();
        assert!(c.matches(&v) && p.source == c.source);
        assert!(p.query == QUERY && p.metric == "Latency");
        assert_eq!(p.request.as_str(), REQUEST);
        assert_eq!(p.deadline, t(28));
        assert_eq!(p.channel.is_some(), ask);
        if let Some(ch) = &p.channel {
            assert_eq!(ch.bridge.as_str(), "slack");
            assert_eq!(Some(ch.registration), registration);
            assert_eq!(ch.account.as_str(), "U12");
            assert_eq!(ch.scope.as_str(), "channel:C42");
            assert_eq!(ch.to.as_str(), "slack:channel:C42");
        }
        // Exercise the public plan against this fixture's known contiguous
        // window. Host owns window selection and any later authorization.

        assert!(matches!(
            (p.unit, ask),
            (Unit::Milliseconds, true) | (Unit::Percent, false)
        ));
        let plan = plan(&v);
        let id = || "ask_00000000000000000000000001".try_into().unwrap();
        assert!(plan.prepare((!ask).then(id)).is_err());
        let prepared = plan.prepare(ask.then(id)).unwrap();
        if ask {
            let Some(AskWhat::Permission(permission)) = prepared.permission() else {
                panic!()
            };
            let Call::Bridge {
                bridge,
                kind,
                params,
                why,
            } = &permission.call
            else {
                panic!()
            };
            assert_eq!(bridge, &k.bridge);
            assert_eq!(kind.as_str(), "search");
            assert!(
                *params
                    == armageddon_proto::jcs::to_string(
                        &json!({"query":QUERY,"scope":SCOPE,"limit":50})
                    )
                    .unwrap()
            );
            assert!(
                !why.is_cut() && why.text.contains(SUBJECT) && why.text.contains("Latency (ms)")
            );
            assert!(permission.always_allow.is_none());
        } else {
            assert!(prepared.permission().is_none());
        }
        assert_eq!(s.open_requests(&k.bridge).unwrap(), 0);
        assert!(s.open_agent_sessions().unwrap().is_empty());
    }
}

#[test]
fn changed_bindings_cannot_be_normalized_into_the_supplied_claim() {
    let (s, k) = fixture(true, true, false);
    let e = evidence(&s, &k);
    let original = owner(&e);
    let mut wrong = original.clone();
    wrong.key.generation += 1;
    assert!(view(&wrong, evidence(&s, &k)).is_none());
    let mut wrong = original.clone();
    wrong.source.registration[0] ^= 1;
    assert!(view(&wrong, evidence(&s, &k)).is_none());
    let (key, mut candidate) = identity(&e);
    candidate.role.at_once = 0;
    assert!(claim(key, candidate, &e, t(25)).is_none());
    for case in [
        "scope",
        "subject",
        "source",
        "workstream",
        "incomplete-settings",
        "mapping",
        "sender",
        "revision",
        "alert",
        "role",
    ] {
        let mut e = evidence(&s, &k);
        match case {
            "scope" => e.scope = "other".try_into().unwrap(),
            "subject" => e.key.subject = "splunk:search:other/p95".try_into().unwrap(),
            "source" => e.key.bridge = "another".try_into().unwrap(),
            "workstream" => e.workstream = "ws_00000000000000000000000001".try_into().unwrap(),
            "incomplete-settings" => e
                .settings
                .roles
                .retain(|r| r.role == AgentRole::Investigator),
            "mapping" => e.mapping = None,
            "sender" => e.mapping.as_mut().unwrap().channel_registration = None,
            "revision" => e.settings.revision += 1,
            "alert" => e.trigger.event.id = "splunk:fired:other".try_into().unwrap(),
            _ => e.settings.roles.clear(),
        }
        assert!(view(&original, e).is_none(), "{case}");
    }
    assert!(
        snapshot(
            &original,
            &e,
            t(25),
            "ses_00000000000000000000000002".try_into().unwrap(),
            REQUEST.try_into().unwrap(),
            t(28)
        )
        .is_none()
    );
}

#[test]
fn expired_or_malformed_evidence_never_becomes_an_unconfigured_observation() {
    let (s, k) = fixture(true, true, false);
    let original = owner(&evidence(&s, &k));
    assert!(s.incident_evidence(&k, t(51).as_jiff()).unwrap().is_none());
    for (at, deadline) in [(25, 25), (25, 24), (24, 28), (26, 28), (51, 52)] {
        assert!(
            snapshot(
                &original,
                &evidence(&s, &k),
                t(at),
                SESSION.try_into().unwrap(),
                REQUEST.try_into().unwrap(),
                t(deadline)
            )
            .is_none()
        );
    }
    for case in [
        "bridge",
        "gap",
        "failed",
        "end",
        "scope",
        "report",
        "watch",
        "future",
        "history",
        "duplicate",
        "resolved",
        "wrong-search",
        "wrong-scope",
        "invalid-subject",
        "masked-account",
        "route",
        "orphan",
    ] {
        let mut e = evidence(&s, &k);
        let m = e.mapping.as_mut().unwrap();
        match case {
            "bridge" => e.coverage.bridge = "other".try_into().unwrap(),
            "gap" => e.coverage.gaps.clear(),
            "failed" => e.coverage.timeline[0].status = ScanStatus::Failed,
            "end" => e.coverage.timeline[0].to = t(21),
            "scope" => e.coverage.scope = "unrelated".try_into().unwrap(),
            "report" => e.coverage.last_report = None,
            "watch" => e.watched_since = t(22),
            "future" => e.trigger.observed_at = t(26),
            "history" => e.changes[0].bridge = "another".try_into().unwrap(),
            "duplicate" => e.changes.push(e.trigger.clone()),
            "resolved" => e.changes[0].event.occurred_at = t(22),
            "wrong-search" => m.config.subject = "splunk:search:ops/other".try_into().unwrap(),
            "wrong-scope" => m.config.scope = "another".try_into().unwrap(),
            "invalid-subject" => {
                let subject: armageddon_proto::Ref =
                    "splunk:search:missing-app".try_into().unwrap();
                for row in e.changes.iter_mut().chain([&mut e.trigger]) {
                    row.event.subject = subject.clone();
                }
                e.key.subject = subject.clone();
                m.config.subject = subject;
            }
            "masked-account" => {
                m.config.channel.as_mut().unwrap().account = "armb_[redacted]".try_into().unwrap()
            }
            "route" => {
                m.config.channel.as_mut().unwrap().to = "slack:channel:C43".try_into().unwrap()
            }
            _ => m.config.channel = None,
        }
        let (key, candidate) = identity(&e);
        assert!(claim(key, candidate, &e, t(25)).is_none(), "{case}");
        assert!(view(&original, e).is_none(), "{case}");
    }
}

#[test]
fn fresh_evidence_advances_time_without_bridging_a_failed_scan() {
    let (mut s, k) = fixture(true, false, false);
    let c = owner(&evidence(&s, &k));
    for (id, from, to, status) in [
        ("failed", 24, 26, "failed"),
        ("recovered", 27, 28, "complete"),
    ] {
        let mut scan = json!({"scan_id":id,"scope":SCOPE,"status":status,
            "window":{"from":t(from),"to":t(to)},"events":0,
            "started_at":t(to),"finished_at":t(to)});
        if status == "failed" {
            scan["error"] = json!({"code":"unavailable","message":"timeout"});
        }
        let out = s
            .ingest_scans(
                &k.bridge,
                &[serde_json::from_value(scan).unwrap()],
                t(to).as_jiff(),
            )
            .unwrap();
        assert!(out.response.rejected.is_empty());
    }
    let at = t(48);
    let e = s.incident_evidence(&k, at.as_jiff()).unwrap().unwrap();
    assert_eq!(e.coverage_from, t(18));
    let v = snapshot(
        &c,
        &e,
        at,
        SESSION.try_into().unwrap(),
        REQUEST.try_into().unwrap(),
        t(50),
    )
    .unwrap();
    assert_eq!(v.current.as_of(), at);
    let spans: Vec<_> = v
        .current
        .scans()
        .iter()
        .map(|s| (s.window.from(), s.window.to(), s.status))
        .collect();
    assert_eq!(
        spans,
        [
            (t(18), t(19), None),
            (t(19), t(24), Some(ScanStatus::Partial)),
            (t(24), t(26), Some(ScanStatus::Failed)),
            (t(26), t(27), None),
            (t(27), t(28), Some(ScanStatus::Complete)),
            (t(28), at, None)
        ]
    );
}
