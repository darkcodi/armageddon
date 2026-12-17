//! Bind the private mocks through the app socket before a fresh scheduled scan.
use super::*;
use armageddon_proto::{
    events::Severity,
    local_api::agents::{
        incident::{
            ApplyIncidentSettings, GetIncidentSettings, IncidentChange, IncidentConfig,
            IncidentSettings, IncidentSourceState, IncidentUnit,
        },
        settings::{AgentSettings, PutAgentSettings},
    },
};

mod intake;
mod search;
mod wait;

const END: &str = "2026-12-15T11:06:00Z";

async fn read_settings(api: &mut Api, get: &GetIncidentSettings) -> IncidentSettings {
    let settings =
        serde_json::from_value(api.ok("agents.incident_settings", json!(get)).await).unwrap();
    get.check_result(&settings).unwrap();
    settings
}

async fn configure(api: &mut Api, ask: bool) -> IncidentSettings {
    configure_route(api, ask, true).await
}

async fn configure_route(api: &mut Api, ask: bool, on_call: bool) -> IncidentSettings {
    let get = GetIncidentSettings {
        bridge: "splunk".try_into().unwrap(),
    };
    let mut settings: AgentSettings =
        serde_json::from_value(api.ok("agents.settings_get", json!({})).await).unwrap();
    assert!(settings.investigator_ask.is_empty());
    if ask {
        settings.investigator_ask.push(get.bridge.clone());
        let put = PutAgentSettings { settings };
        put.check().unwrap();
        let saved: AgentSettings =
            serde_json::from_value(api.ok("agents.settings_put", json!(put)).await).unwrap();
        assert_eq!(saved.investigator_ask, put.settings.investigator_ask);
    }

    let before = read_settings(api, &get).await;
    assert_eq!(before.source, IncidentSourceState::Ready);
    assert_eq!(before.ask, ask);
    assert!(before.saved.is_none());
    let channel = before
        .channels
        .iter()
        .find(|c| c.bridge.as_str() == "slack" && c.scope.as_str() == "channel:C0456")
        .expect("watched checkout on-call channel");
    assert_eq!(channel.account.as_str(), "U0ZZZ");
    assert_eq!(channel.to.as_str(), "slack:channel:C0456");
    let config = IncidentConfig {
        subject: SUBJECT.try_into().unwrap(),
        scope: SCOPE.try_into().unwrap(),
        query: QUERY.to_owned().try_into().unwrap(),
        metric: "Checkout p95".to_owned().try_into().unwrap(),
        unit: IncidentUnit::Milliseconds,
        channel: on_call.then(|| channel.clone()),
    };
    let apply = ApplyIncidentSettings {
        bridge: get.bridge.clone(),
        revision: before.revision.clone(),
        change: IncidentChange::Set {
            config,
            replace: None,
        },
    };
    before.check_change(&apply).unwrap();
    let after =
        serde_json::from_value(api.ok("agents.apply_incident_settings", json!(apply)).await)
            .unwrap();
    apply.check_result(&after).unwrap();
    assert_eq!(after.ask, ask);
    assert_eq!(read_settings(api, &get).await, after);
    after
}

async fn alert_mocks(e: &E2e, api: &mut Api, clock: &FakeClock) -> (PrivateMock, PrivateMock) {
    api.ok("first_run.done", json!({})).await;
    let destination = start(
        e,
        api,
        clock.clone(),
        "slack",
        Scenario::named("slack").unwrap(),
    )
    .await;
    // Only the serious firing is new. Sample rows would require a separate
    // triage decision and belong to the later search story.
    let story = STORY
        .replace("2026-12-15T11:24:00Z", START)
        .replace("until = \"11:23\"", "until = \"11:00\"");
    let mock = start(
        e,
        api,
        clock.clone(),
        "splunk",
        Scenario::parse(&story).unwrap(),
    )
    .await;
    (mock, destination)
}

async fn scheduled_alert(
    e: &E2e,
    api: &mut Api,
    timer: &ManualTimer,
    clock: &FakeClock,
) -> FoundEvent {
    let before = api
        .call(
            "events.get",
            json!({"bridge":"splunk","id":ALERT,"revision":1}),
        )
        .await;
    assert_eq!(before["error"]["code"], "not_found");
    // Whole minutes keep the two points on the 60-second sampling grid.
    let step = Duration::from_secs(360);
    timer.advance(step);
    clock.advance(step);
    let coverage = e
        .until("coverage", "the partial checkout scan", async |api| {
            let report: CoverageReport = serde_json::from_value(
                api.ok(
                    "coverage",
                    json!({"bridge":"splunk","scope":SCOPE,"from":START}),
                )
                .await,
            )
            .unwrap();
            let [scope] = report.scopes.as_slice() else {
                return None;
            };
            (scope.timeline.last()?.to == report.to).then_some(report)
        })
        .await;
    assert_eq!(coverage.from, START.parse().unwrap());
    assert_eq!(coverage.to, END.parse().unwrap());
    let scope = &coverage.scopes[0];
    assert_eq!(scope.bridge.as_str(), "splunk");
    assert_eq!(scope.scope.as_str(), SCOPE);
    let [segment] = scope.timeline.as_slice() else {
        panic!("one continuous partial scan")
    };
    assert_eq!((segment.from, segment.to), (coverage.from, coverage.to));
    assert_eq!(segment.status, ScanStatus::Partial);
    let scan = scope.last_report.as_ref().unwrap();
    assert_eq!(scan.status, ScanStatus::Partial);
    let trigger = event(api, ALERT).await;
    assert_eq!(trigger.bridge, scope.bridge);
    assert_eq!(trigger.revision, 1);
    let alert = &trigger.event;
    assert_eq!(alert.id.as_str(), ALERT);
    assert_eq!(alert.kind.as_str(), "alert.fired");
    assert_eq!(alert.subject.as_str(), SUBJECT);
    assert_eq!(alert.scope.as_ref(), Some(&scope.scope));
    assert_eq!(alert.scan_id.as_ref(), Some(&scan.scan_id));
    assert!(alert.request_id.is_none());
    assert_eq!(alert.occurred_at, "2026-12-15T11:02:00Z".parse().unwrap());
    let facts = alert.fields.operations().unwrap();
    assert_eq!(facts.severity, Some(Severity::High));
    assert_eq!(facts.value.unwrap().as_u64(), Some(910));
    assert_eq!(facts.threshold.unwrap().as_u64(), Some(800));
    assert_ne!(facts.query.unwrap().as_str(), QUERY);
    trigger
}

// Prove the scheduled observation independently of the settings writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_six_minute_scan_observes_the_alert_before_any_search() {
    let at = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let clock = FakeClock::manual_at(at.into());
    let mut e = E2e::start_on(timer.clone()).await;
    let mut api = e.api().await;
    let mock = start(&e, &mut api, clock.clone(), "splunk", scenario(910.0)).await;
    let trigger = scheduled_alert(&e, &mut api, &timer, &clock).await;
    for (id, time) in [("splunk:sample:2", "11:02"), ("splunk:sample:1", "11:03")] {
        let point = event(&mut api, id).await;
        assert_eq!(source(&e, &point), source(&e, &trigger));
        assert_eq!(point.event.scan_id, trigger.event.scan_id);
        assert!(point.event.request_id.is_none());
        assert_eq!(
            point.event.occurred_at,
            format!("2026-12-15T{time}:00Z").parse().unwrap()
        );
    }
    assert!(mock.calls.of("POST", "/v1/requests").is_empty());
    assert!(mock.calls.of("POST", "/v1/actions").is_empty());
    mock.bridge.stop(Duration::from_secs(5)).await;
    e.stop().await;
}

async fn failed_replacement(e: &E2e, api: &mut Api, saved: &IncidentSettings) {
    let current = saved.saved.as_ref().unwrap();
    let mut config = current.config.clone();
    config.query = "private replacement".to_owned().try_into().unwrap();
    config.channel = None;
    let replacement = ApplyIncidentSettings {
        bridge: saved.bridge.clone(),
        revision: saved.revision.clone(),
        change: IncidentChange::Set {
            config,
            replace: Some(current.id.clone()),
        },
    };
    saved.check_change(&replacement).unwrap();

    // Interrupt the real writer after it removed the old row and inserted
    // its replacement. Only this test's database has the trigger.
    rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap()
    .execute_batch(
        "CREATE TRIGGER fail_replacement AFTER INSERT ON incident_searches
         BEGIN SELECT RAISE(ABORT,'private fixture failure'); END;",
    )
    .unwrap();
    let response = api
        .call("agents.apply_incident_settings", json!(replacement))
        .await;
    assert_eq!(response["error"]["code"], "internal");
    assert!(!response.to_string().contains("private"));
    let get = GetIncidentSettings {
        bridge: saved.bridge.clone(),
    };
    assert_eq!(&read_settings(api, &get).await, saved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_replacement_preserves_the_saved_source_and_channel_at_the_fresh_scan() {
    let at = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let clock = FakeClock::manual_at(at.into());
    let mut e = E2e::start_on(timer.clone()).await;
    let mut api = e.api().await;
    api.ok("first_run.done", json!({})).await;
    let destination = start(
        &e,
        &mut api,
        clock.clone(),
        "slack",
        Scenario::named("slack").unwrap(),
    )
    .await;
    let mock = start(&e, &mut api, clock.clone(), "splunk", scenario(910.0)).await;
    let saved = configure(&mut api, true).await;
    failed_replacement(&e, &mut api, &saved).await;
    let mapping = saved.saved.as_ref().unwrap();
    let (registration, sender): ([u8; 16], [u8; 16]) = read_db(&e)
        .query_row(
            "SELECT registration,channel_registration FROM incident_searches
             WHERE bridge_id='splunk' AND id=?1 AND retired IS NULL",
            [mapping.id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let (actual_sender, enabled, hello) = slack(&e);
    assert!(enabled);
    assert_eq!(sender, actual_sender);
    let config = &mapping.config;
    assert_eq!(
        config.channel.as_ref().unwrap().account,
        hello.account.unwrap().id
    );
    assert!(mock.calls.of("POST", "/v1/requests").is_empty());
    let trigger = scheduled_alert(&e, &mut api, &timer, &clock).await;
    assert_eq!(trigger.event.subject, config.subject);
    assert_eq!(trigger.event.scope.as_ref(), Some(&config.scope));
    assert_eq!(source(&e, &trigger), registration);
    let get = GetIncidentSettings {
        bridge: saved.bridge.clone(),
    };
    assert_eq!(read_settings(&mut api, &get).await, saved);
    for bridge in [mock, destination] {
        assert!(bridge.calls.of("POST", "/v1/requests").is_empty());
        assert!(bridge.calls.of("POST", "/v1/actions").is_empty());
        bridge.bridge.stop(Duration::from_secs(5)).await;
    }
    e.stop().await;
}
