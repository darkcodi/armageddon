//! Offline observations from the checkout story. All metric samples below
//! are synthetic and do not come from the story or a running bridge.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::borrow::Cow;

use armageddon_agents::playbook::incident::{
    Change, CheckedSearch, Error, Incident, Report, SeriesSpec, State, Trigger, observe,
};
use armageddon_proto::{
    RequestCall, RequestOutcome, ScanStatus, Timestamp, Window,
    local_api::{
        coverage::{ScopeCoverage, ScopeHealth},
        events::FoundEvent,
        ids::SessionId,
    },
    requests::RequestStatus,
};
use serde_json::{Value, json};

const REG: [u8; 16] = [3; 16];
const REQUEST: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q";
const OTHER: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1R";
const QUERY: &str = "private checkout fixture";
const NOW: &str = "2026-12-15T11:24:00Z";
const FROM: &str = "2026-12-15T10:55:00Z";
const AT: &str = "2026-12-15T11:02:00Z";
const END: &str = "2026-12-15T11:15:00Z";
const RETURNED: &str = "2026-12-15T11:16:00Z";

fn time(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn mask(s: &str) -> Cow<'_, str> {
    if s.contains("PRIVATE") {
        Cow::Borrowed("***")
    } else {
        Cow::Borrowed(s)
    }
}

fn checkout() -> FoundEvent {
    let previews: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/objects/previews.json"
    ))
    .unwrap();
    serde_json::from_value(previews[3]["action"]["context"]["events"][0].clone()).unwrap()
}

fn coverage() -> ScopeCoverage {
    serde_json::from_value(json!({
        "bridge":"splunk","scope":"saved:checkout-p95",
        "health":{"state":"stale","since":"2026-12-15T11:14:00Z"},
        "complete_until":"2026-12-15T10:59:00Z",
        "timeline":[
            {"from":FROM,"to":"2026-12-15T10:59:00Z","status":"complete"},
            {"from":"2026-12-15T10:59:00Z","to":END,"status":"partial"}
        ], "gaps":[{"from":END,"to":NOW}], "events":1,"late":0,"failed_scans":0
    }))
    .unwrap()
}

fn change(row: &FoundEvent) -> Change<'_> {
    Change {
        registration: &REG,
        row,
    }
}

fn trigger(row: &FoundEvent) -> Trigger<'_> {
    Trigger {
        bridge: &row.bridge,
        registration: &REG,
        scope: row.event.scope.as_ref().unwrap(),
        subject: &row.event.subject,
        watched_since: time("2026-12-14T00:00:00Z"),
        coverage_from: time(FROM),
        answered: false,
        change: change(row),
    }
}

fn incident(row: &FoundEvent) -> Incident {
    observe(trigger(row), &[], &coverage(), time(NOW), mask).unwrap()
}

fn transition(id: &str, kind: &str, at: &str) -> FoundEvent {
    serde_json::from_value(json!({
        "bridge":"splunk","observed_at":at, "received_at":at,"revised_at":at,"revision":1,
        "event":{"id":format!("splunk:transition:{id}"),"subject":"splunk:search:search/checkout-p95",
            "scope":"saved:checkout-p95","kind":kind,"occurred_at":at,
            "fields":{"value":430,"severity":"info"}}
    })).unwrap()
}

#[test]
fn story_keeps_the_observation_and_scan_uncertainty_separate() {
    let row = checkout();
    let yesterday = transition("previous", "alert.resolved", "2026-12-14T16:45:00Z");
    let i = observe(
        trigger(&row),
        &[change(&yesterday)],
        &coverage(),
        time(NOW),
        mask,
    )
    .unwrap();
    let o = i.alert();
    assert_eq!(o.event, row.event.id);
    assert_eq!(o.at, time(AT));
    assert_eq!(o.value, Some(910.into()));
    assert_eq!(o.threshold, Some(800.into()));
    assert!(o.reported.as_ref().unwrap().contains("from 420 ms"));
    assert!(matches!(i.state(), State::Observed));
    assert_eq!(i.scope().as_str(), "saved:checkout-p95");
    assert_eq!(i.subject().as_str(), "splunk:search:search/checkout-p95");
    assert_eq!(i.registration(), &REG);
    assert_eq!(i.as_of(), time(NOW));
    assert!(matches!(i.health(), ScopeHealth::Stale { .. }));
    assert_eq!(i.complete_until(), Some(time("2026-12-15T10:59:00Z")));
    assert_eq!(
        i.scans().iter().map(|s| s.status).collect::<Vec<_>>(),
        [Some(ScanStatus::Complete), Some(ScanStatus::Partial), None]
    );
    assert!(i.scans()[1].window.contains(o.at));
    assert_eq!(
        i.scans()[2].window,
        Window::new(time(END), time(NOW)).unwrap()
    );
    for hits in [
        vec![],
        vec![row, yesterday]
            .into_iter()
            .map(|mut e| {
                e.event.request_id = Some(REQUEST.try_into().unwrap());
                e
            })
            .collect(),
    ] {
        let read = Search::new(hits);
        let report = read.report(&i).unwrap();
        assert!(report.chart.is_none() && report.samples.is_empty());
        assert!(matches!(report.incident.state(), State::Observed));
    }
}

#[test]
fn resolution_must_follow_this_episode_on_the_same_registered_source() {
    let row = checkout();
    let end = transition("end", "alert.resolved", END);
    let again = transition("new", "alert.fired", "2026-12-15T11:11:00Z");
    let check =
        |history: &[Change<'_>]| observe(trigger(&row), history, &coverage(), time(NOW), mask);
    assert!(
        matches!(check(&[change(&end)]).unwrap().state(),State::Resolved(o) if o.at==time(END) && o.event==end.event.id)
    );
    assert!(
        matches!(check(&[change(&end),change(&again)]).unwrap().state(),State::Superseded(o) if o.event==again.event.id)
    );
    assert!(matches!(
        check(&[Change {
            registration: &[4; 16],
            row: &end
        }]),
        Err(Error::History)
    ));
    assert!(matches!(check(&[change(&end); 2]), Err(Error::History)));
    assert!(matches!(check(&[change(&end); 101]), Err(Error::Limit)));
    for (k, v) in [
        ("occurred_at", json!(AT)),
        ("occurred_at", json!("2026-12-15T11:25:00Z")),
        ("deleted", json!(true)),
        ("scope", json!("saved:payments-5xx")),
        ("subject", json!("splunk:search:search/payments-5xx")),
        ("id", json!(row.event.id)),
        ("request_id", json!(REQUEST)),
    ] {
        let mut other = serde_json::to_value(&end).unwrap();
        other["event"][k] = v;
        assert!(
            matches!(
                check(&[change(&serde_json::from_value(other).unwrap())]),
                Err(Error::History)
            ),
            "{k}"
        );
    }
}

#[test]
fn the_same_triage_and_source_gates_apply_to_payments() {
    let mut row = transition(
        "payments",
        "query.threshold_breached",
        "2026-12-15T07:58:00Z",
    );
    row.event.scope = Some("saved:payments-5xx".try_into().unwrap());
    row.event.subject = "splunk:search:search/payments-5xx".try_into().unwrap();
    let mut c = coverage();
    c.scope = row.event.scope.clone().unwrap();
    let check = |t| observe(t, &[], &c, time(NOW), mask);
    let fields = |severity: &str| {
        serde_json::from_value(json!({"severity":severity,"value":1.4,"threshold":1.0})).unwrap()
    };
    row.event.fields = fields("low");
    let payment = |row| Trigger {
        coverage_from: time("2026-12-15T07:00:00Z"),
        ..trigger(row)
    };
    assert!(matches!(check(payment(&row)), Err(Error::Trigger)));
    let mut high = row.clone();
    high.event.fields = fields("high");
    assert!(check(payment(&high)).is_ok());
    for t in [
        Trigger {
            answered: true,
            ..payment(&high)
        },
        Trigger {
            watched_since: time(AT),
            ..payment(&high)
        },
        Trigger {
            registration: &[5; 16],
            ..payment(&high)
        },
    ] {
        assert!(matches!(check(t), Err(Error::Trigger)));
    }
}

#[test]
fn unsafe_words_are_omitted_and_unknown_coverage_stays_unknown() {
    let mut row = checkout();
    row.event.text = Some("PRIVATE".try_into().unwrap());
    let mut c = coverage();
    c.timeline.clear();
    c.gaps.clear();
    c.complete_until = None;
    c.health = ScopeHealth::Fresh;
    let check = |c: &ScopeCoverage| observe(trigger(&row), &[], c, time(NOW), mask);
    let i = check(&c).unwrap();
    assert!(i.alert().reported.is_none());
    assert_eq!(i.scans().len(), 1);
    assert_eq!(i.scans()[0].status, None);
    c.health = ScopeHealth::Archived;
    assert!(matches!(check(&c), Err(Error::Coverage)));
    let mut c = coverage();
    c.timeline[1].from = time(FROM);
    assert!(matches!(check(&c), Err(Error::Coverage)));
    let mut c = coverage();
    c.gaps[0] = Window::new(time(AT), time(NOW)).unwrap();
    assert!(matches!(check(&c), Err(Error::Coverage)));
    let mut c = coverage();
    c.scope = "saved:other".try_into().unwrap();
    assert!(matches!(check(&c), Err(Error::Coverage)));
}

fn sample(id: u32, at: &str, value: f64) -> FoundEvent {
    serde_json::from_value(json!({
        "bridge":"splunk","observed_at":RETURNED,"received_at":RETURNED,"revised_at":RETURNED,"revision":1,
        "event":{"id":format!("splunk:sample:{id}"),"subject":"splunk:search:search/checkout-p95",
            "scope":"saved:checkout-p95","request_id":REQUEST,"kind":"query.result","occurred_at":at,
            "fields":{"metric":"Checkout p95","unit":"ms","span_seconds":60,"value":value}}
    })).unwrap()
}

struct Search {
    bridge: armageddon_proto::BridgeId,
    session: SessionId,
    call: RequestCall,
    outcome: RequestOutcome,
    hits: Vec<FoundEvent>,
}

impl Search {
    fn new(hits: Vec<FoundEvent>) -> Self {
        let call: RequestCall = serde_json::from_value(json!({
            "request_id":REQUEST,"kind":"search","deadline":NOW,
            "params":{"scope":"saved:checkout-p95","query":QUERY,"limit":50}
        }))
        .unwrap();
        assert!(call.standard_params().unwrap().is_ok());
        let outcome = serde_json::from_value(json!({
            "request_id": REQUEST, "at": RETURNED, "status": "completed", "events": hits.len()
        }))
        .unwrap();
        Self {
            bridge: "splunk".try_into().unwrap(),
            session: "ses_00000000000000000000000001".try_into().unwrap(),
            call,
            outcome,
            hits,
        }
    }

    fn spec<'a>(&'a self, i: &'a Incident) -> SeriesSpec<'a> {
        SeriesSpec {
            trigger: i,
            session: &self.session,
            request: &self.call.request_id,
            query: QUERY,
            limit: 50,
            window: Window::new(time(FROM), time(END)).unwrap(),
            metric: "Checkout p95",
            unit: "ms",
            span_seconds: 60,
        }
    }

    fn checked<'a>(&'a self, hits: &'a [Change<'a>]) -> CheckedSearch<'a> {
        CheckedSearch {
            bridge: &self.bridge,
            registration: &REG,
            session: &self.session,
            call: &self.call,
            outcome: &self.outcome,
            started_at: time(END),
            received_at: time(RETURNED),
            hits,
        }
    }

    fn report<'a>(&self, i: &'a Incident) -> Result<Report<'a>, Error> {
        let hits = self.hits.iter().map(change).collect::<Vec<_>>();
        i.with_search(self.checked(&hits), self.spec(i))
    }
}

#[test]
fn synthetic_chart_uses_only_sorted_matching_samples() {
    let i = incident(&checkout());
    let mut s = Search::new(vec![
        sample(1, "2026-12-15T11:03:00Z", 701.5),
        sample(2, AT, 917.5),
    ]);
    s.call.params.insert("limit".into(), json!(2));
    let hits = s.hits.iter().map(change).collect::<Vec<_>>();
    let r = i
        .with_search(
            s.checked(&hits),
            SeriesSpec {
                limit: 2,
                ..s.spec(&i)
            },
        )
        .unwrap();
    assert_eq!(r.session, s.session);
    assert_eq!(r.request, s.call.request_id);
    assert_eq!(r.searched_at, time(END));
    assert_eq!(r.outcome_at, s.outcome.at);
    assert_eq!(r.received_at, time(RETURNED));
    assert!(r.at_limit);
    assert_eq!(r.samples[0].event, s.hits[1].event.id);
    assert_eq!(r.samples[0].revision, 1);
    let c = r.chart.unwrap();
    assert_eq!(&c.bridge, i.bridge());
    assert_eq!((c.from, c.to), (time(FROM), time(END)));
    assert_eq!(c.title, "Checkout p95");
    assert_eq!(c.unit.as_deref(), Some("ms"));
    assert!(c.threshold.is_none() && c.marks.is_empty());
    assert_eq!(c.points.len(), 2);
    assert_eq!(c.points[0].at, time(AT));
    assert_eq!(c.points[0].value.as_f64(), Some(917.5));
    assert_eq!(c.points[1].value.as_f64(), Some(701.5));
    assert_eq!(i.alert().value, Some(910.into()));
    assert_eq!(i.scans()[1].status, Some(ScanStatus::Partial));
}

#[test]
fn missing_intervals_never_draw_a_line_and_conflicting_points_fail_closed() {
    let i = incident(&checkout());
    let a = sample(1, AT, 100.);
    for hits in [
        vec![a.clone()],
        vec![a.clone(), sample(2, "2026-12-15T11:04:00Z", 180.)],
    ] {
        let s = Search::new(hits);
        let r = s.report(&i).unwrap();
        assert_eq!(r.samples.len(), s.hits.len());
        assert!(r.chart.is_none());
    }
    for b in [sample(2, AT, 180.), sample(1, "2026-12-15T11:03:00Z", 180.)] {
        assert!(matches!(
            Search::new(vec![a.clone(), b]).report(&i),
            Err(Error::Sample)
        ));
    }
    assert!(matches!(
        Search::new(vec![a; 101]).report(&i),
        Err(Error::Limit)
    ));
}

#[test]
fn future_out_of_window_and_untyped_samples_are_refused() {
    let i = incident(&checkout());
    for at in [
        "2026-12-15T10:54:00Z",
        END,
        "2026-12-15T11:25:00Z",
        "2026-12-15T11:02:00.000001Z",
    ] {
        assert!(
            matches!(
                Search::new(vec![sample(1, at, 910.)]).report(&i),
                Err(Error::Sample)
            ),
            "{at}"
        );
    }
    for (k, v) in [
        ("value", json!("910")),
        ("unit", json!("s")),
        ("unit", Value::Null),
        ("metric", json!("Payments")),
        ("span_seconds", json!(300)),
        ("span_seconds", json!("60")),
    ] {
        let mut sample = serde_json::to_value(sample(1, AT, 910.)).unwrap();
        let fields = sample["event"]["fields"].as_object_mut().unwrap();
        if v.is_null() {
            fields.remove(k);
        } else {
            fields.insert(k.into(), v);
        }
        let s = Search::new(vec![serde_json::from_value(sample).unwrap()]);
        assert!(matches!(s.report(&i), Err(Error::Sample)), "{k}");
    }
}

#[test]
fn request_and_every_hit_belong_to_this_session_and_registration() {
    let i = incident(&checkout());
    let s = Search::new(vec![sample(1, AT, 910.)]);
    let hits = [change(&s.hits[0])];
    let spec = s.spec(&i);
    let read = s.checked(&hits);
    let other = "ses_00000000000000000000000002".try_into().unwrap();
    let other_bridge = "splunk-other".try_into().unwrap();
    for read in [
        CheckedSearch {
            registration: &[4; 16],
            ..read
        },
        CheckedSearch {
            session: &other,
            ..read
        },
        CheckedSearch {
            bridge: &other_bridge,
            ..read
        },
        CheckedSearch { hits: &[], ..read },
        CheckedSearch {
            started_at: time(AT),
            ..read
        },
        CheckedSearch {
            received_at: time(END),
            ..read
        },
    ] {
        assert!(matches!(i.with_search(read, spec), Err(Error::Search)));
    }
    let wrong = [Change {
        registration: &[4; 16],
        ..hits[0]
    }];
    assert!(matches!(
        i.with_search(
            CheckedSearch {
                hits: &wrong,
                ..read
            },
            spec
        ),
        Err(Error::Sample)
    ));
    for (k, v) in [
        ("request_id", json!(OTHER)),
        ("scope", json!("saved:other")),
        ("subject", json!("splunk:search:search/other")),
        ("truncated", json!(true)),
    ] {
        let mut value = serde_json::to_value(&s.hits[0]).unwrap();
        value["event"][k] = v;
        let s = Search::new(vec![serde_json::from_value(value).unwrap()]);
        assert!(matches!(s.report(&i), Err(Error::Sample)), "{k}");
    }
}

#[test]
fn changed_facts_or_a_different_call_cannot_reuse_the_authorized_search() {
    let i = incident(&checkout());
    let s = Search::new(vec![sample(1, AT, 910.)]);
    let hits = [change(&s.hits[0])];
    let spec = s.spec(&i);
    let read = s.checked(&hits);
    let mut row = checkout();
    row.event.fields =
        serde_json::from_value(json!({"severity":"high","value":701,"threshold":800})).unwrap();
    assert!(matches!(
        incident(&row).with_search(read, spec),
        Err(Error::Search)
    ));
    let other = OTHER.try_into().unwrap();
    for spec in [
        SeriesSpec {
            request: &other,
            ..spec
        },
        SeriesSpec {
            query: "PRIVATE",
            ..spec
        },
        SeriesSpec { limit: 51, ..spec },
        SeriesSpec {
            span_seconds: 0,
            ..spec
        },
        SeriesSpec {
            window: Window::new(time(AT), time(RETURNED)).unwrap(),
            ..spec
        },
    ] {
        assert!(matches!(i.with_search(read, spec), Err(Error::Search)));
    }
    for (k, v) in [
        ("scope", json!("saved:other")),
        ("query", json!("PRIVATE")),
        ("unexpected", json!(true)),
    ] {
        let mut call = s.call.clone();
        call.params.insert(k.into(), v);
        assert!(matches!(
            i.with_search(
                CheckedSearch {
                    call: &call,
                    ..read
                },
                spec
            ),
            Err(Error::Search)
        ));
    }
    let mut expired = s.call.clone();
    expired.deadline = time(RETURNED);
    assert!(matches!(
        i.with_search(
            CheckedSearch {
                call: &expired,
                ..read
            },
            spec
        ),
        Err(Error::Search)
    ));
    for outcome in [
        RequestOutcome {
            request_id: other,
            ..s.outcome.clone()
        },
        RequestOutcome {
            status: RequestStatus::Failed,
            ..s.outcome.clone()
        },
    ] {
        assert!(matches!(
            i.with_search(
                CheckedSearch {
                    outcome: &outcome,
                    ..read
                },
                spec
            ),
            Err(Error::Search)
        ));
    }
}

#[path = "incident/draft.rs"]
mod draft;
#[path = "incident/host.rs"]
mod host;
#[path = "incident/search.rs"]
mod search;
