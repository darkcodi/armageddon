//! The deterministic alert rule and its scan can open an investigation
//! without starting a session or running a search.
use super::*;
use crate::dana;
use armageddon_agents::triage::{EventKey, Playbook, Rule, Ruled, TriageRecord, Why};
use armageddon_core::store::IncidentKey;
use armageddon_proto::local_api::{
    Workstream, WorkstreamId, WorkstreamList, WorkstreamState,
    workstreams::{Priority, TimelineItem, TimelinePage},
};

async fn committed(e: &E2e, trigger: &FoundEvent) -> IncidentKey {
    let seq: i64 = read_db(e)
        .query_row(
            "SELECT change_seq FROM events WHERE bridge_id=?1 AND id=?2",
            [trigger.bridge.as_str(), trigger.event.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    e.until(
        "workstreams",
        "triage through the checkout alert",
        async |_| {
            let cursor = e
                .running()
                .store()
                .call(|s| s.intake_cursor())
                .await
                .unwrap()?;
            (cursor >= seq).then_some(())
        },
    )
    .await;
    let (at, record, expires, stage): (i64, String, i64, String) = read_db(e)
        .query_row(
            "SELECT t.at,t.record,i.expires,i.stage FROM triage_records t JOIN incident_intake i
           ON t.after<i.seq AND i.seq<=t.through WHERE i.seq=?1",
            [seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let record: TriageRecord = serde_json::from_str(&record).unwrap();
    assert!(record.calls.is_empty());
    let key = EventKey::Stored {
        bridge: trigger.bridge.clone(),
        id: trigger.event.id.clone(),
    };
    let verdict = record.events.iter().find(|ev| ev.id == key).unwrap();
    let Ruled::Decided(v) = &verdict.ruled else {
        panic!("expected the deterministic alert rule")
    };
    assert_eq!(v.playbook, Some(Playbook::Investigate));
    assert_eq!(v.why, Why::Rule { rule: Rule::Alert });
    let stamp = |ns: i64| jiff::Timestamp::from_nanosecond(i128::from(ns)).unwrap();
    assert_eq!(
        stage,
        "ready",
        "triage {}, expires {}, daemon {}",
        stamp(at),
        stamp(expires),
        e.timer.now()
    );
    assert_eq!(stamp(at), e.timer.now());
    assert_eq!(record.at.as_jiff(), stamp(at));
    assert_eq!(
        stamp(expires),
        trigger.event.occurred_at.as_jiff() + jiff::SignedDuration::from_mins(30)
    );
    IncidentKey {
        bridge: trigger.bridge.clone(),
        subject: trigger.event.subject.clone(),
        generation: seq.try_into().unwrap(),
    }
}

async fn evidence(
    e: &E2e,
    trigger: &FoundEvent,
    key: &IncidentKey,
    settings: &IncidentSettings,
) -> WorkstreamId {
    let store = e.running().store();
    let page = store
        .call(|s| Ok(s.incident_work(None, 2)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.scanned, 1);
    assert_eq!(page.keys.as_slice(), std::slice::from_ref(key));
    let now = e.timer.now();
    let ready = store
        .call(move |s| Ok(s.incident_evidence(&page.keys[0], now)))
        .await
        .unwrap()
        .unwrap()
        .expect("the partial report confirms the firing");
    assert_eq!(ready.key, *key);
    assert_eq!(&ready.trigger, trigger);
    assert!(ready.changes.is_empty());
    assert_eq!(ready.registration, source(e, trigger));
    assert_eq!(ready.scope.as_str(), SCOPE);
    assert_eq!(ready.watched_since, START.parse().unwrap());
    assert_eq!(ready.coverage_from, ready.watched_since);
    let report = &ready.coverage;
    assert_eq!(report.bridge, key.bridge);
    assert_eq!(report.scope, ready.scope);
    assert_eq!(report.events, 1);
    let scan = report.last_report.as_ref().unwrap();
    assert_eq!(Some(&scan.scan_id), trigger.event.scan_id.as_ref());
    assert_eq!(scan.status, ScanStatus::Partial);
    let [span] = report.timeline.as_slice() else {
        panic!("one partial interval")
    };
    assert_eq!(span.status, ScanStatus::Partial);
    assert_eq!(span.from, ready.coverage_from);
    assert_eq!(span.to, END.parse().unwrap());
    assert!(report.gaps.is_empty());
    let mapping = ready.mapping.unwrap();
    let saved = settings.saved.as_ref().unwrap();
    assert_eq!(mapping.id, saved.id);
    assert_eq!(mapping.config, saved.config);
    assert_eq!(mapping.channel_registration, Some(slack(e).0));
    assert_eq!(
        ready.settings.investigator_ask.as_slice(),
        std::slice::from_ref(&trigger.bridge)
    );
    ready.workstream
}

async fn list(api: &mut Api) -> WorkstreamList {
    let list: WorkstreamList = serde_json::from_value(
        api.ok("workstreams.list", json!({"include_done":true}))
            .await,
    )
    .unwrap();
    assert_eq!(list.more, 0);
    list
}

async fn investigation(api: &mut Api, id: &WorkstreamId, trigger: &FoundEvent) {
    let page: Workstream =
        serde_json::from_value(api.ok("workstreams.get", json!({"id":id})).await).unwrap();
    assert_eq!(
        list(api).await.workstreams.as_slice(),
        std::slice::from_ref(&page.head)
    );
    assert_eq!(&page.head.id, id);
    assert_eq!(page.head.title, "Investigate search/checkout-p95");
    assert_eq!(page.head.state, WorkstreamState::Next);
    assert_eq!(page.head.priority, Some(Priority::Normal));
    assert!(page.decisions.is_empty());
    let [link] = page.links.as_slice() else {
        panic!("one watched search")
    };
    assert_eq!(link.bridge, trigger.bridge);
    assert_eq!(link.r#ref, trigger.event.subject);
    let history: TimelinePage =
        serde_json::from_value(api.ok("workstreams.timeline", json!({"id":id})).await).unwrap();
    assert!(history.next.is_none() && !page.timeline_more);
    assert_eq!(history.items, page.timeline);
    // The prior day's resolution and firing remain visible but never
    // create work or become evidence about today's incident.
    let [
        TimelineItem::Event { event: fresh },
        TimelineItem::Event { event: resolved },
        TimelineItem::Event { event: old },
    ] = page.timeline.as_slice()
    else {
        panic!("expected the new firing and two historical events")
    };
    assert_eq!(fresh, trigger);
    for (row, kind, at) in [
        (resolved, "alert.resolved", "2026-12-14T16:45:00Z"),
        (old, "alert.fired", "2026-12-14T16:20:00Z"),
    ] {
        assert_eq!(row.bridge, trigger.bridge);
        assert_eq!(row.event.subject, trigger.event.subject);
        assert_eq!(row.event.kind.as_str(), kind);
        assert_eq!(row.event.occurred_at, at.parse().unwrap());
    }
}

fn intake_only(e: &E2e) {
    let db = read_db(e);
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, u32>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM incident_intake"), 1);
    assert_eq!(count("SELECT count(*) FROM agent_sessions"), 0);
    assert_eq!(count("SELECT count(*) FROM agent_asks"), 0);
    assert_eq!(count("SELECT count(*) FROM requests"), 0);
    assert_eq!(count("SELECT count(*) FROM actions"), 0);
    assert_eq!(
        count("SELECT count(*) FROM proposals WHERE kind IS NOT NULL"),
        0
    );
    assert!(!e.path("log").exists(), "no inference or session process");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_confirmed_investigation_before_any_search() {
    let at = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let clock = FakeClock::manual_at(at.into());
    let mut e = E2e::prepare(timer.clone());
    let config = dana::scripted_incidents(&e);
    e.boot_with_agents(config(&e)).await;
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
    // Only the serious firing is new. Sample rows would require a separate
    // triage decision and belong to the later search story.
    let story = STORY
        .replace("2026-12-15T11:24:00Z", START)
        .replace("until = \"11:23\"", "until = \"11:00\"");
    let mock = start(
        &e,
        &mut api,
        clock.clone(),
        "splunk",
        Scenario::parse(&story).unwrap(),
    )
    .await;
    let saved = configure(&mut api, true).await;
    assert!(list(&mut api).await.workstreams.is_empty());
    let trigger = scheduled_alert(&e, &mut api, &timer, &clock).await;
    let key = committed(&e, &trigger).await;
    let id = evidence(&e, &trigger, &key, &saved).await;
    investigation(&mut api, &id, &trigger).await;
    intake_only(&e);

    let (status, response) = e
        .push(
            &e.token("splunk"),
            "/v1/events",
            &json!({"events":[trigger.event]}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(response["duplicates"], 1);
    assert_eq!(evidence(&e, &trigger, &key, &saved).await, id);
    investigation(&mut api, &id, &trigger).await;
    drop(api);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    let mut api = e.api().await;
    assert_eq!(evidence(&e, &trigger, &key, &saved).await, id);
    investigation(&mut api, &id, &trigger).await;
    drop(api);
    e.stop().await;
    intake_only(&e);
    for bridge in [mock, destination] {
        assert!(bridge.calls.of("POST", "/v1/requests").is_empty());
        assert!(bridge.calls.of("POST", "/v1/actions").is_empty());
        bridge.bridge.stop(Duration::from_secs(5)).await;
    }
}
