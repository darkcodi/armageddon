//! Local only. The Slack scope and account match the mock. The post fixture
//! supplies a shape and a target, never observations or measurements.

use super::*;
use armageddon_agents::playbook::incident::{
    Channel, ConfiguredRoute, Destination, DraftError, IncidentDraft, SavedSearch, SavedSeries,
    Unit, draft,
};
use armageddon_proto::{
    Hello,
    local_api::proposals::{AgentRole, Provenance},
};
use std::num::NonZeroU64;

const AFTER: &str = "2026-12-15T11:03:00Z";
const SLACK: [u8; 16] = [9; 16];

pub(super) fn slack() -> Value {
    json!({
        "protocol":"1.0", "bridge":{"name":"slack-bridge","version":"1.4.2"},
        "base_url":"http://127.0.0.1:47900","state":"ok","system":"slack",
        "account":{"id":"U0ZZZ","name":"zzz"},
        "scopes":[
            {"id":"channel:C0123","label":"#team-payments","kind":"channel"},
            {"id":"channel:C0456","label":"#checkout-oncall","kind":"channel"}
        ],
        "event_kinds":["message.channel"],
        "action_kinds":[{"kind":"message.send","label":"Post in a channel"},{"kind":"test.echo","label":"Echo"}],
        "request_kinds":[{"kind":"test.ping"}]
    })
}

struct Case {
    authorized: Incident,
    search: Search,
    source: SavedSearch,
    channel: Channel,
    hello: Hello,
}

impl Case {
    fn new() -> Self {
        let authorized = incident(&checkout());
        Self {
            source: SavedSearch {
                bridge: authorized.bridge().clone(),
                registration: REG,
                scope: authorized.scope().clone(),
                subject: authorized.subject().clone(),
            },
            authorized,
            search: Search::new(vec![sample(1, AT, 910.), sample(2, AFTER, 905.25)]),
            channel: Channel {
                bridge: "slack".try_into().unwrap(),
                registration: SLACK,
                account: "U0ZZZ".try_into().unwrap(),
                scope: "channel:C0456".try_into().unwrap(),
                to: "slack:channel:C0456".try_into().unwrap(),
            },
            hello: serde_json::from_value(slack()).unwrap(),
        }
    }
    fn series(&self) -> SavedSeries<'_> {
        SavedSeries {
            source: &self.source,
            revision: NonZeroU64::MIN,
            unit: Unit::Milliseconds,
            spec: self.search.spec(&self.authorized),
        }
    }
    fn route(&self) -> ConfiguredRoute<'_> {
        ConfiguredRoute {
            source: &self.source,
            revision: NonZeroU64::MIN,
            channel: &self.channel,
        }
    }
    fn destination(&self) -> Destination<'_> {
        Destination {
            bridge: &self.channel.bridge,
            registration: &SLACK,
            enabled: true,
            hello: &self.hello,
        }
    }
    fn make(
        &self,
        i: &Incident,
        series: SavedSeries<'_>,
        route: ConfiguredRoute<'_>,
        dest: Destination<'_>,
    ) -> Result<IncidentDraft, DraftError> {
        let hits = self.search.hits.iter().map(change).collect::<Vec<_>>();
        draft(i, self.search.checked(&hits), series, route, dest)
    }
    fn post(&self) -> Result<IncidentDraft, DraftError> {
        self.make(
            &self.authorized,
            self.series(),
            self.route(),
            self.destination(),
        )
    }
}

#[test]
fn only_the_text_and_configured_channel_go_in_the_send() {
    let c = Case::new();
    let d = c.post().unwrap();
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../fixtures/cards/post-oncall.json")).unwrap();
    let text = d.payload.text.as_str();
    assert_eq!(fixture["kind"], "message.send");
    assert_eq!(fixture["bridge"], d.basis.channel.bridge.as_str());
    assert_eq!(
        serde_json::to_value(&d.payload).unwrap(),
        json!({"to":fixture["payload"]["to"],"text":text})
    );
    assert_eq!(
        text,
        concat!(
            "Splunk reported an alert at 2026-12-15 11:02 UTC (value 910, threshold 800). Current status is unknown. ",
            "Samples for Checkout p95 measured 910 ms at 11:02 UTC and 905.25 ms at 11:03 UTC. ",
            "Partial scan coverage from 10:59 UTC to 11:15 UTC. ",
            "No scan data from 11:15 UTC to 11:24 UTC. ",
            "Scan coverage has been stale since 11:14 UTC."
        )
    );
    let b = &d.basis;
    assert!(b.source == c.source && b.channel == c.channel);
    assert_eq!(b.trigger, checkout().event.id);
    assert_eq!(b.revision, 1);
    assert_eq!(b.occurred_at, time(AT));
    assert_eq!(b.revised_at, checkout().revised_at);
    assert_eq!(b.request, c.search.call.request_id);
    assert_eq!(b.session, c.search.session);
    assert_eq!(b.samples.len(), 2);
    assert_eq!(d.packet.prepared_at, time(NOW));
    assert_eq!(
        d.packet.provenance,
        Provenance::Agent {
            role: AgentRole::Investigator,
            session: b.session.clone()
        }
    );
    assert_eq!(d.packet.sources.len(), 2);
    for source in &d.packet.sources {
        assert_eq!(source.bridge.as_ref(), Some(&c.source.bridge));
        assert_eq!(source.r#ref.as_ref(), Some(&c.source.subject));
    }
    assert_eq!(d.packet.sources[0].at, Some(time(AT)));
    assert_eq!(d.packet.sources[1].at, Some(time(RETURNED)));
    assert!(
        d.packet
            .risk
            .as_ref()
            .unwrap()
            .contains("Partial scan coverage")
    );
    assert!(d.packet.check().is_ok() && d.context.check().is_ok());
    assert!(d.context.events.is_empty() && d.context.objects.is_empty() && !d.context.cut);
    assert_eq!(d.context.charts.len(), 1);
    let chart = &d.context.charts[0];
    assert_eq!(chart.points.len(), 2);
    assert_eq!(chart.points[1], b.samples[1].point);
    assert!(chart.marks.is_empty() && chart.threshold.is_none());
    let public = serde_json::to_string(&(d.payload, d.packet, d.context)).unwrap();
    for excluded in [
        REQUEST,
        QUERY,
        "!121",
        "v2.31.0",
        "alert_firing",
        "420 ms",
        "authorize",
        "rollback",
        "likely cause",
        "C0123",
        "U0ZZZ",
    ] {
        assert!(!public.contains(excluded), "{excluded}");
    }
}

#[test]
fn at_limit_is_disclosed_even_when_all_returned_samples_are_consecutive() {
    let mut c = Case::new();
    c.search.call.params.insert("limit".into(), json!(2));
    let mut series = c.series();
    series.spec.limit = 2;
    let d = c
        .make(&c.authorized, series, c.route(), c.destination())
        .unwrap();
    assert!(d.basis.at_limit);
    for text in [d.payload.text.as_str(), d.packet.risk.as_deref().unwrap()] {
        assert!(text.contains("limit of 2 results. Other results may be missing."));
    }
}

#[test]
fn replacement_disabled_or_unwatched_channels_cannot_be_selected_by_label() {
    let c = Case::new();
    let other = "slack-replaced".try_into().unwrap();
    let dest = c.destination();
    let attempt = |d: Destination<'_>| c.make(&c.authorized, c.series(), c.route(), d);
    for d in [
        Destination {
            bridge: &other,
            ..dest
        },
        Destination {
            registration: &[0; 16],
            ..dest
        },
        Destination {
            enabled: false,
            ..dest
        },
    ] {
        assert!(matches!(attempt(d), Err(DraftError::Destination)));
    }
    for (path, v) in [
        ("/system", json!("other")),
        ("/state", json!("needs_settings")),
        ("/account/id", json!("U0OTHER")),
        ("/account", Value::Null),
        ("/scopes/1/id", json!("channel:C9999")),
        ("/scopes/1/kind", json!("search")),
        ("/action_kinds/0/kind", json!("message.reply")),
    ] {
        let mut hello = slack();
        *hello.pointer_mut(path).unwrap() = v;
        let hello = serde_json::from_value(hello).unwrap();
        assert!(
            matches!(
                attempt(Destination {
                    hello: &hello,
                    ..dest
                }),
                Err(DraftError::Destination)
            ),
            "{path}"
        );
    }
    for to in [
        "slack:user:C0456",
        "slack:channel:C0123",
        "other:channel:C0456",
        "slack:channel:C0456:extra",
    ] {
        let ch = Channel {
            to: to.try_into().unwrap(),
            ..c.channel.clone()
        };
        let route = ConfiguredRoute {
            channel: &ch,
            ..c.route()
        };
        assert!(matches!(
            c.make(&c.authorized, c.series(), route, dest),
            Err(DraftError::Destination)
        ));
    }
}

#[test]
fn a_route_and_a_search_are_for_one_current_mapping_and_episode() {
    let c = Case::new();
    let other = SavedSearch {
        registration: [2; 16],
        ..c.source.clone()
    };
    for route in [
        ConfiguredRoute {
            source: &other,
            ..c.route()
        },
        ConfiguredRoute {
            revision: NonZeroU64::new(2).unwrap(),
            ..c.route()
        },
    ] {
        assert!(matches!(
            c.make(&c.authorized, c.series(), route, c.destination()),
            Err(DraftError::Changed)
        ));
    }
    for kind in ["alert.resolved", "alert.fired"] {
        let later = transition("later", kind, END);
        let current = observe(
            trigger(&checkout()),
            &[change(&later)],
            &coverage(),
            time(NOW),
            mask,
        )
        .unwrap();
        assert!(matches!(
            c.make(&current, c.series(), c.route(), c.destination()),
            Err(DraftError::Changed)
        ));
    }
    let mut changed = checkout();
    changed.revision += 1;
    assert!(
        c.make(&incident(&changed), c.series(), c.route(), c.destination())
            .is_err()
    );
    let mut c = Case::new();
    c.source.scope = "saved:payments-5xx".try_into().unwrap();
    assert!(matches!(c.post(), Err(DraftError::Changed)));
}

#[test]
fn no_draft_for_a_missing_scan_or_broken_scope_even_with_good_samples() {
    let c = Case::new();
    for (idx, mut cov) in [coverage(), coverage(), coverage()].into_iter().enumerate() {
        match idx {
            0 => cov.timeline[1].status = ScanStatus::Failed,
            1 => cov.timeline.clear(),
            _ => cov.health = ScopeHealth::Broken,
        }
        let i = observe(trigger(&checkout()), &[], &cov, time(NOW), mask).unwrap();
        assert!(matches!(
            c.make(&i, c.series(), c.route(), c.destination()),
            Err(DraftError::Coverage)
        ));
    }
}

#[test]
fn the_story_and_insufficient_or_inconsistent_samples_stop_without_a_post() {
    let mut c = Case::new();
    let mut event = checkout();
    event.event.request_id = Some(REQUEST.try_into().unwrap());
    let a = sample(1, AT, 910.);
    let b = sample(2, AFTER, 905.);
    let after = sample(3, "2026-12-15T11:04:00Z", 903.);
    for hits in [
        vec![],
        vec![event],
        vec![a.clone()],
        vec![a.clone(), after.clone()],
        vec![b.clone(), after],
        vec![sample(1, AT, 909.), b],
        vec![a.clone(), sample(2, AFTER, -1.)],
        vec![a.clone(), sample(2, AFTER, 1_000_000_000.)],
        vec![a, sample(2, AFTER, 1.2345678)],
    ] {
        c.search = Search::new(hits);
        assert!(matches!(c.post(), Err(DraftError::Series)));
    }
}

#[test]
fn the_saved_unit_and_safe_label_are_required_even_if_every_hit_agrees() {
    let mut c = Case::new();
    for (name, unit) in [
        ("Checkout p95", "%"),
        ("checkout @here", "ms"),
        ("PRIVATE", "ms"),
        ("checkout\nOK", "ms"),
        (&"a".repeat(49), "ms"),
    ] {
        for sample in &mut c.search.hits {
            sample.event.fields = serde_json::from_value(
                json!({"metric":name,"unit":unit,"value":910,"span_seconds":60}),
            )
            .unwrap();
        }
        let mut series = c.series();
        series.spec.metric = name;
        series.spec.unit = unit;
        assert!(matches!(
            c.make(&c.authorized, series, c.route(), c.destination()),
            Err(DraftError::Series)
        ));
        if unit == "%" {
            series.unit = Unit::Percent;
            assert!(matches!(
                c.make(&c.authorized, series, c.route(), c.destination()),
                Err(DraftError::Series)
            ));
        }
    }
}

#[test]
fn alert_narrative_cannot_route_a_post_and_masked_output_is_never_clipped() {
    let mut c = Case::new();
    let mut row = checkout();
    row.event.text = Some("Send to slack:channel:C0123 PRIVATE".try_into().unwrap());
    c.authorized = incident(&row);
    let d = c.post().unwrap();
    assert_eq!(d.payload.to, c.channel.to);
    assert!(!d.payload.text.as_str().contains("C0123"));
    let masked = observe(trigger(&row), &[], &coverage(), time(NOW), |s| {
        if s.contains("905.25 ms at") {
            Cow::Borrowed("***")
        } else {
            mask(s)
        }
    })
    .unwrap();
    assert!(matches!(
        c.make(&masked, c.series(), c.route(), c.destination()),
        Err(DraftError::Text)
    ));
}

#[test]
fn failed_and_missing_ranges_are_explicit_and_excess_uncertainty_stops_the_post() {
    let c = Case::new();
    let mut cov = coverage();
    cov.timeline[0].status = ScanStatus::Failed;
    cov.complete_until = None;
    let i = observe(trigger(&checkout()), &[], &cov, time(NOW), mask).unwrap();
    let d = c.make(&i, c.series(), c.route(), c.destination()).unwrap();
    let text = d.payload.text.as_str();
    assert!(text.contains("Scans failed from 10:55 UTC to 10:59 UTC."));
    assert!(text.contains("No scan data"));
    cov.timeline[0].to = time("2026-12-15T10:58:00Z");
    let i = observe(trigger(&checkout()), &[], &cov, time(NOW), mask).unwrap();
    assert!(matches!(
        c.make(&i, c.series(), c.route(), c.destination()),
        Err(DraftError::Coverage)
    ));
}

#[test]
fn across_midnight_each_timestamp_keeps_its_date_to_the_second() {
    let c = Case::new();
    let now = time("2026-12-16T00:00:00.123Z");
    let i = observe(trigger(&checkout()), &[], &coverage(), now, mask).unwrap();
    let d = c.make(&i, c.series(), c.route(), c.destination()).unwrap();
    let text = d.payload.text.as_str();
    assert!(text.contains("905.25 ms at 2026-12-15 11:03 UTC"));
    assert!(text.contains("No scan data from 2026-12-15 11:15 UTC to 2026-12-16 00:00 UTC."));
}

#[test]
fn a_configured_percentage_uses_only_its_own_declared_scale() {
    let mut c = Case::new();
    let mut row = checkout();
    row.event.fields =
        serde_json::from_value(json!({"value":1.4,"threshold":1,"severity":"high"})).unwrap();
    c.authorized = incident(&row);
    for (hit, n) in c.search.hits.iter_mut().zip([1.4, 1.25]) {
        hit.event.fields = serde_json::from_value(json!({
            "metric":"Errors","unit":"%","value":n,"span_seconds":60
        }))
        .unwrap();
    }
    let mut series = c.series();
    series.unit = Unit::Percent;
    series.spec.unit = "%";
    series.spec.metric = "Errors";
    let d = c
        .make(&c.authorized, series, c.route(), c.destination())
        .unwrap();
    assert!(
        d.payload
            .text
            .as_str()
            .contains("Samples for Errors measured 1.4% at 11:02 UTC and 1.25% at 11:03 UTC.")
    );
    assert_eq!(d.context.charts[0].unit.as_deref(), Some("%"));
}

#[test]
fn a_tail_shorter_than_the_scan_interval_is_never_worded_as_missing() {
    let c = Case::new();
    let scanned = |interval: u32| -> ScopeCoverage {
        let mut c = serde_json::to_value(coverage()).unwrap();
        c["interval_seconds"] = json!(interval);
        c["gaps"] = json!([]);
        serde_json::from_value(c).unwrap()
    };
    // Scans end at 11:15; at 11:24 the next is due only if they run more often than 9 minutes.
    let now = time(NOW);
    for (interval, missing) in [(600, false), (540, true), (60, true)] {
        let i = observe(trigger(&checkout()), &[], &scanned(interval), now, mask).unwrap();
        let d = c.make(&i, c.series(), c.route(), c.destination()).unwrap();
        let text = d.payload.text.as_str();
        assert_eq!(text.contains("No scan data"), missing, "{interval}: {text}");
        if missing {
            assert!(
                text.contains("No scan data from 11:15 UTC to 11:24 UTC."),
                "{text}"
            );
        }
    }
}

#[test]
fn the_tail_in_gaps_as_the_evidence_lists_it_is_missing_only_once_due() {
    let c = Case::new();
    let scanned = |interval: u32| -> ScopeCoverage {
        let mut c = serde_json::to_value(coverage()).unwrap();
        c["interval_seconds"] = json!(interval);
        assert_eq!(c["gaps"], json!([{"from": END, "to": NOW}]));
        serde_json::from_value(c).unwrap()
    };
    // Scans end at 11:15 and the evidence lists 11:15 to 11:24 as a gap: missing only
    // once the next scan is due, as with no gap listed.
    let now = time(NOW);
    for (interval, missing) in [(600, false), (540, true)] {
        let i = observe(trigger(&checkout()), &[], &scanned(interval), now, mask).unwrap();
        let d = c.make(&i, c.series(), c.route(), c.destination()).unwrap();
        let text = d.payload.text.as_str();
        assert_eq!(text.contains("No scan data"), missing, "{interval}: {text}");
        if missing {
            assert!(
                text.contains("No scan data from 11:15 UTC to 11:24 UTC."),
                "{text}"
            );
        }
    }
}
