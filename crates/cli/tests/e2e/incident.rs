//! Private Splunk evidence with the agent host off. A scheduled scan observes
//! the alert. Only a completed search supplies points for the chart.
//!
//! For the Investigator integration, start the injected host before `start`
//! and wait for its authorized call on the relay instead of issuing a read
//! here. Check the actual session's first resolution and frozen membership
//! against these points. With Ask enabled, expect no call until permission.

use std::{num::NonZeroU64, sync::Arc, time::Duration};

use armageddon_agents::playbook::incident::{
    Change, Channel, CheckedSearch, ConfiguredRoute, Destination, DraftError, Error, Incident,
    IncidentDraft, Report, SavedSearch, SavedSeries, SeriesSpec, Trigger, Unit, draft, observe,
};
use armageddon_bridge::sdk::{Env, Log, Running, Sdk, Token};
use armageddon_bridge::testing::FakeClock;
use armageddon_core::store::RequestState;
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::{
    Hello, RequestCall, RequestOutcome, ScanStatus, Timestamp, Window,
    local_api::{
        coverage::CoverageReport,
        events::FoundEvent,
        proposals::{AgentRole, Context, Provenance},
    },
};
use armageddond::timer::ManualTimer;
use serde_json::json;

use crate::harness::{Api, E2e, free_port, history_played, register_url_at};
use crate::{relay::Relay, requests};

const STORY: &str = include_str!("../../../../fixtures/scenarios/splunk.toml");
const START: &str = "2026-12-15T11:00:00Z";
const SCOPE: &str = "saved:checkout-p95";
const SUBJECT: &str = "splunk:search:search/checkout-p95";
const QUERY: &str = "private checkout fixture";
const ALERT: &str =
    "splunk:fired:search/checkout-p95:scheduler__zzz__search__RMD5a71c_at_1765796520_4466";

fn scenario(at_alert: f64) -> Scenario {
    // End both scopes' histories at registration, before the 11:02 firing.
    // Keep the original alert and partial live scans.
    let mut story = STORY
        .replace("2026-12-15T11:24:00Z", START)
        .replace("until = \"11:23\"", "until = \"11:00\"")
        .replace("event_kinds = [", "event_kinds = [\"query.result\", ");
    // Vary only the synthetic point at the firing. Keep the bridge's
    // alert intact, including its own value and threshold.
    for (id, at, value) in [(1, "11:03", 701.5), (2, "11:02", at_alert)] {
        story.push_str(&format!(
            r#"
[[event]]
id = "splunk:sample:{id}"
kind = "query.result"
in = ["{SCOPE}"]
at = "{at}"
subject = "{SUBJECT}"
title = "{QUERY}"
fields = {{ metric = "Checkout p95", unit = "ms", span_seconds = 60, value = {value} }}
"#
        ));
    }
    let scenario = Scenario::parse(&story).unwrap();
    assert_eq!(scenario.now(), START.parse().unwrap());
    scenario
}

struct PrivateMock {
    bridge: Running,
    calls: Relay,
    pushes: Relay,
}

async fn start(e: &E2e, app: &mut Api, clock: FakeClock, id: &str, story: Scenario) -> PrivateMock {
    let port = free_port();
    let calls = Relay::start(port);
    let token = register_url_at(app, id, calls.port).await;
    let pushes = Relay::start(e.running().local_addr().port());
    pushes.rewrite(
        &format!("http://127.0.0.1:{port}"),
        &format!("http://127.0.0.1:{}", calls.port),
    );
    let env = Env {
        daemon: format!("http://127.0.0.1:{}", pushes.port)
            .as_str()
            .try_into()
            .unwrap(),
        bridge_id: id.try_into().unwrap(),
        token: Token::new(&token).unwrap(),
        state_dir: e.path(id),
        port,
    };
    std::fs::create_dir_all(&env.state_dir).unwrap();
    let bridge = Sdk::new(Mock::new(story), env)
        .clock(clock)
        .log(Log::to(|_, _| {}))
        .start()
        .await
        .unwrap();
    e.until("coverage", "the initial mock history", async |api| {
        history_played(api, id).await.then_some(())
    })
    .await;
    PrivateMock {
        bridge,
        calls,
        pushes,
    }
}

async fn event(api: &mut Api, id: &str) -> FoundEvent {
    serde_json::from_value(
        api.ok(
            "events.get",
            json!({"bridge":"splunk","id":id,"revision":1}),
        )
        .await,
    )
    .unwrap()
}

struct Search {
    call: RequestCall,
    outcome: RequestOutcome,
    started: Timestamp,
    received: Timestamp,
    hits: Vec<FoundEvent>,
}

fn read_db(e: &E2e) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

// Read the registration actually stamped on this delivery. Neither the
// public event id nor a matching bridge name proves sender identity.
fn source(e: &E2e, row: &FoundEvent) -> [u8; 16] {
    read_db(e)
        .query_row(
            "SELECT e.link_source FROM events e JOIN bridges b USING (bridge_id)
         WHERE e.bridge_id=?1 AND e.id=?2 AND e.link_source=b.link_source",
            [row.bridge.as_str(), row.event.id.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

// The fixture explicitly selects the channel before the alert. Read the
// accepted hello and registration together, again just before drafting.
fn slack(e: &E2e) -> ([u8; 16], bool, Hello) {
    let (registration, enabled, hello): (_, _, String) = read_db(e)
        .query_row(
            "SELECT b.link_source, b.enabled, h.hello
             FROM bridges b JOIN hellos h USING (bridge_id)
             WHERE b.bridge_id='slack' AND b.removing=0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    (registration, enabled, serde_json::from_str(&hello).unwrap())
}

impl Search {
    fn check<'a>(&self, e: &E2e, incident: &'a Incident, query: &str) -> Result<Report<'a>, Error> {
        self.with_evidence(e, incident, query, |read, spec| {
            incident.with_search(read, spec)
        })
    }

    fn with_evidence<T>(
        &self,
        e: &E2e,
        incident: &Incident,
        query: &str,
        check: impl FnOnce(CheckedSearch<'_>, SeriesSpec<'_>) -> T,
    ) -> T {
        // Only the session is a stand-in for the later Investigator run.
        let session = "ses_00000000000000000000000001".try_into().unwrap();
        let sources: Vec<_> = self.hits.iter().map(|row| source(e, row)).collect();
        let hits: Vec<_> = self
            .hits
            .iter()
            .zip(&sources)
            .map(|(row, registration)| Change { registration, row })
            .collect();
        check(
            CheckedSearch {
                bridge: incident.bridge(),
                registration: incident.registration(),
                session: &session,
                call: &self.call,
                outcome: &self.outcome,
                started_at: self.started,
                received_at: self.received,
                hits: &hits,
            },
            SeriesSpec {
                trigger: incident,
                session: &session,
                request: &self.call.request_id,
                query,
                limit: 50,
                window: Window::new(START.parse().unwrap(), incident.as_of()).unwrap(),
                metric: "Checkout p95",
                unit: "ms",
                span_seconds: 60,
            },
        )
    }

    fn post(
        &self,
        e: &E2e,
        incident: &Incident,
        channel: &Channel,
    ) -> Result<IncidentDraft, DraftError> {
        let source = SavedSearch {
            bridge: incident.bridge().clone(),
            registration: *incident.registration(),
            subject: SUBJECT.try_into().unwrap(),
            scope: SCOPE.try_into().unwrap(),
        };
        let (registration, enabled, hello) = slack(e);
        let revision = NonZeroU64::MIN;
        self.with_evidence(e, incident, QUERY, |read, spec| {
            draft(
                incident,
                read,
                SavedSeries {
                    source: &source,
                    revision,
                    unit: Unit::Milliseconds,
                    spec,
                },
                ConfiguredRoute {
                    source: &source,
                    revision,
                    channel,
                },
                Destination {
                    bridge: &"slack".try_into().unwrap(),
                    registration: &registration,
                    enabled,
                    hello: &hello,
                },
            )
        })
    }
}

impl PrivateMock {
    async fn search(&self, e: &E2e, api: &mut Api, scope: &str, query: &str) -> Search {
        let bridge = "splunk".try_into().unwrap();
        let params = json!({"scope":scope,"query":query,"limit":50});
        let id = e
            .running()
            .registry()
            .links()
            .request(
                &bridge,
                "search".try_into().unwrap(),
                params.as_object().unwrap().clone(),
                e.timer.now() + jiff::SignedDuration::from_mins(1),
            )
            .await
            .unwrap();
        let stored = requests::finished(e, &id).await;
        assert_eq!(stored.state, RequestState::Completed);
        assert_eq!(stored.bridge, bridge);
        let call: RequestCall =
            serde_json::from_value(self.calls.of("POST", "/v1/requests").last().unwrap().json())
                .unwrap();
        assert_eq!(call.request_id, id);
        assert_eq!(call.kind.as_str(), "search");
        assert_eq!(call.params, *params.as_object().unwrap());
        let batch = self
            .pushes
            .of("POST", "/v1/outcomes")
            .last()
            .unwrap()
            .json();
        let [outcome] =
            serde_json::from_value::<[RequestOutcome; 1]>(batch["outcomes"].clone()).unwrap();
        assert_eq!(outcome.request_id, id);
        assert_eq!(stored.outcome.unwrap().events, outcome.events);

        // A later scan or request can refresh these tags even at revision 1.
        // Keep the clock still and read membership before the next call.
        let ids = e
            .running()
            .store()
            .call(move |s| s.request_event_ids(&bridge, &id, 51))
            .await
            .unwrap();
        assert_eq!(ids.len(), outcome.events as usize);
        let mut hits = Vec::new();
        for id in ids {
            let hit = event(api, id.as_str()).await;
            assert_eq!(hit.event.id, id);
            assert_eq!(hit.event.request_id.as_ref(), Some(&call.request_id));
            assert!(hit.event.scan_id.is_none());
            hits.push(hit);
        }
        Search {
            call,
            outcome,
            started: stored.created_at,
            received: stored.finished_at.unwrap(),
            hits,
        }
    }
}

async fn checkout(at_alert: f64) -> Result<IncidentDraft, DraftError> {
    let at = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let clock = FakeClock::manual_at(at.into());
    let mut e = E2e::start_on(timer.clone()).await;
    let mut api = e.api().await;
    let destination = start(
        &e,
        &mut api,
        clock.clone(),
        "slack",
        Scenario::named("slack").unwrap(),
    )
    .await;
    let (registration, enabled, hello) = slack(&e);
    assert!(enabled);
    let channel = Channel {
        bridge: "slack".try_into().unwrap(),
        registration,
        account: hello.account.unwrap().id,
        scope: "channel:C0456".try_into().unwrap(),
        to: "slack:channel:C0456".try_into().unwrap(),
    };
    assert_eq!(channel.account.as_str(), "U0ZZZ");
    let mock = start(&e, &mut api, clock.clone(), "splunk", scenario(at_alert)).await;
    let before = api
        .call(
            "events.get",
            json!({"bridge":"splunk","id":ALERT,"revision":1}),
        )
        .await;
    assert_eq!(before["error"]["code"], "not_found");
    let interval = Duration::from_secs(301);
    timer.advance(interval);
    clock.advance(interval);
    let coverage = e
        .until("coverage", "the scheduled checkout scan", async |api| {
            let report: CoverageReport = serde_json::from_value(
                api.ok(
                    "coverage",
                    json!({"bridge":"splunk","scope":SCOPE,"from":START}),
                )
                .await,
            )
            .unwrap();
            let scope = report.scopes.into_iter().next()?;
            (scope.timeline.last()?.to == report.to).then_some(scope)
        })
        .await;
    let trigger = event(&mut api, ALERT).await;
    assert_eq!(trigger.event.subject.as_str(), SUBJECT);
    let scan = coverage.last_report.as_ref().unwrap();
    assert_eq!(trigger.event.scan_id.as_ref(), Some(&scan.scan_id));
    assert!(trigger.event.request_id.is_none());
    assert_eq!(scan.status, ScanStatus::Partial);
    let registration = source(&e, &trigger);
    let incident = observe(
        Trigger {
            bridge: &coverage.bridge,
            registration: &registration,
            scope: &coverage.scope,
            subject: &SUBJECT.try_into().unwrap(),
            watched_since: at.into(),
            coverage_from: at.into(),
            answered: false,
            change: Change {
                registration: &registration,
                row: &trigger,
            },
        },
        &[],
        &coverage,
        e.timer.now().into(),
        |s| std::borrow::Cow::Borrowed(s),
    )
    .unwrap();
    assert_eq!(incident.alert().event.as_str(), ALERT);
    assert_eq!(incident.alert().at, "2026-12-15T11:02:00Z".parse().unwrap());
    assert_eq!(incident.alert().value.as_ref().unwrap().as_u64(), Some(910));
    assert!(mock.calls.of("POST", "/v1/requests").is_empty());
    for id in ["splunk:sample:2", "splunk:sample:1"] {
        let point = event(&mut api, id).await.event;
        assert_eq!(point.scan_id, trigger.event.scan_id);
        assert!(point.request_id.is_none());
    }
    let result = mock.search(&e, &mut api, SCOPE, QUERY).await;
    assert_eq!(
        result.hits.len(),
        2,
        "the completed search must supply both points"
    );
    let report = result.check(&e, &incident, QUERY).unwrap();
    assert!(!report.at_limit);
    assert_eq!(
        report
            .samples
            .iter()
            .map(|s| s.event.as_str())
            .collect::<Vec<_>>(),
        ["splunk:sample:2", "splunk:sample:1"]
    );
    let chart = report.chart.unwrap();
    assert_eq!(chart.title, "Checkout p95");
    assert_eq!(chart.unit.as_deref(), Some("ms"));
    assert_eq!(chart.points.len(), 2);
    assert_eq!(chart.points[0].at, trigger.event.occurred_at);
    assert_eq!(chart.points[0].value.as_f64(), Some(at_alert));
    assert_eq!(chart.points[1].at, "2026-12-15T11:03:00Z".parse().unwrap());
    assert_eq!(chart.points[1].value.as_f64(), Some(701.5));
    assert!(chart.threshold.is_none() && chart.marks.is_empty());
    let post = result.post(&e, &incident, &channel);
    if let Ok(d) = &post {
        assert!(d.basis.channel == channel);
        assert_eq!(d.basis.request, result.call.request_id);
        assert_eq!(d.basis.trigger, trigger.event.id);
        assert_eq!(d.basis.revision, trigger.revision);
        assert_eq!(
            d.context,
            Context {
                charts: vec![chart],
                ..Context::default()
            }
        );
        assert_eq!(
            d.packet.provenance,
            Provenance::Agent {
                role: AgentRole::Investigator,
                session: report.session
            }
        );
        assert_eq!(d.packet.prepared_at, incident.as_of());
        assert_eq!(d.packet.sources.len(), 2);
        for source in &d.packet.sources {
            assert_eq!(source.bridge.as_ref(), Some(incident.bridge()));
            assert_eq!(source.r#ref.as_ref(), Some(incident.subject()));
        }
        assert_eq!(d.packet.sources[0].at, Some(trigger.event.occurred_at));
        assert_eq!(d.packet.sources[1].at, Some(result.outcome.at));
    }

    let other = mock.search(&e, &mut api, "saved:payments-5xx", QUERY).await;
    assert!(other.hits.is_empty());
    assert!(matches!(
        other.check(&e, &incident, QUERY),
        Err(Error::Search)
    ));
    let absent = "private missing series";
    let empty = mock.search(&e, &mut api, SCOPE, absent).await;
    let report = empty.check(&e, &incident, absent).unwrap();
    assert!(report.samples.is_empty() && report.chart.is_none());
    assert_eq!(event(&mut api, ALERT).await, trigger);
    assert_eq!(mock.calls.of("POST", "/v1/requests").len(), 3);
    assert!(mock.calls.of("POST", "/v1/actions").is_empty());
    assert!(destination.calls.of("POST", "/v1/actions").is_empty());
    assert!(destination.calls.of("POST", "/v1/requests").is_empty());
    let proposals: i64 = read_db(&e)
        .query_row("SELECT count(*) FROM proposals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(proposals, 0);
    mock.bridge.stop(Duration::from_secs(5)).await;
    destination.bridge.stop(Duration::from_secs(5)).await;
    e.stop().await;
    post
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkout_search_yields_only_its_measured_points() {
    // A valid chart alone cannot justify a post contradicting the alert.
    assert!(matches!(checkout(917.5).await, Err(DraftError::Series)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn matching_checkout_samples_make_only_a_local_draft() {
    let post = checkout(910.0).await.unwrap();
    assert_eq!(
        serde_json::to_value(&post.payload).unwrap(),
        json!({
            "to":"slack:channel:C0456",
            "text":concat!(
                "Splunk reported an alert at 2026-12-15 11:02 UTC (value 910, threshold 800). Current status is unknown. ",
                "Samples for Checkout p95 measured 910 ms at 11:02 UTC and 701.5 ms at 11:03 UTC. ",
                "Partial scan coverage from 11:00 UTC to 11:05:01 UTC."
            )
        })
    );
    assert_eq!(
        post.packet.risk.as_deref(),
        Some(
            "Current status is unknown. Partial scan coverage from 2026-12-15 11:00 UTC to 2026-12-15 11:05:01 UTC."
        )
    );
    assert_eq!(
        post.packet.sources[1].note.as_deref(),
        Some("2 samples from 2026-12-15 11:02 UTC to 2026-12-15 11:03 UTC")
    );
}
