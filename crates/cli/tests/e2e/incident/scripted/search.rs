//! The host owns the search. These tests only save settings, grant a
//! permission when required, and observe the real private relay and store.
use super::*;
use crate::dana;
use armageddon_proto::local_api::{
    AgentSession,
    agents::{
        asks::{Answer, AskRow, AskState, PermissionChoice},
        transcript::{EntryWhat, ToolCall},
    },
};
use serde_json::Value;

mod on_call;
mod peer;

fn triage() -> Value {
    // The mock also delivers the two measured points in its scheduled
    // scan. Only the alert should trigger an investigation.
    let verdicts = ["e1", "e2"].map(|event| {
        json!({"event":event,"kind":"update","needs_you":false,
        "playbook":"none","why_now":"A measured latency sample."})
    });
    json!({"inference":[{"emit":{"type":"result","subtype":"success",
        "is_error":false,"total_cost_usd":0.001,"structured_output":{"verdicts":verdicts}}}]})
}

async fn allow(
    e: &E2e,
    api: &mut Api,
    saved: &IncidentSettings,
    alert: &FoundEvent,
    mock: &PrivateMock,
) -> AskRow {
    let mut row = wait::permission(e, api, saved, alert).await;
    peer::verify(e, row.session.as_str(), Some(row.id.as_str()), false).await;
    assert!(mock.calls.of("POST", "/v1/requests").is_empty());
    assert_eq!(
        read_db(e)
            .query_row("SELECT count(*) FROM requests", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    let answer = json!({"ask":row.id,"choice":{"choice":"allow_once"}});
    row.needs_you = false;
    row.state = AskState::Answered {
        answer: Answer::Permission(PermissionChoice::AllowOnce),
        at: e.timer.now().into(),
    };
    assert_eq!(
        api.ok("agents.answer_permission", answer.clone()).await,
        json!(row)
    );
    assert_eq!(
        api.call("agents.answer_permission", answer).await["error"]["code"],
        "conflict"
    );
    row
}

async fn receive(e: &E2e, api: &mut Api, mock: &PrivateMock) -> Search {
    mock.calls.until("one automatic Splunk request", |seen| {
        seen.iter()
            .any(|s| s.method == "POST" && s.path == "/v1/requests")
    });
    let calls = mock.calls.of("POST", "/v1/requests");
    let [wire] = calls.as_slice() else {
        panic!("one search")
    };
    let call: RequestCall = serde_json::from_value(wire.json()).unwrap();
    assert_eq!(call.deadline, "2026-12-15T11:11:00Z".parse().unwrap());
    let result = mock
        .receipt(
            e,
            api,
            call.request_id,
            json!({"scope":SCOPE,"query":QUERY,"limit":50}),
        )
        .await;
    assert_eq!(result.started, END.parse().unwrap());
    assert_eq!(result.received, result.started);
    assert_eq!(result.outcome.at, result.started);
    assert_eq!(result.outcome.events, 2);
    assert!(result.outcome.result.is_none() && result.outcome.error.is_none());
    result
}

fn frozen(
    e: &E2e,
    saved: &IncidentSettings,
    trigger: &FoundEvent,
    permission: Option<&AskRow>,
    result: &Search,
) -> (String, String) {
    let db = read_db(e);
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, u32>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM requests"), 1);
    assert_eq!(count("SELECT count(*) FROM incident_reads"), 1);
    assert_eq!(count("SELECT count(*) FROM agent_sessions"), 1);
    assert_eq!(count("SELECT count(*) FROM agent_runs"), 1);
    assert_eq!(
        count("SELECT count(*) FROM agent_asks"),
        u32::from(permission.is_some())
    );
    assert_eq!(count("SELECT count(*) FROM agent_rules"), 0);
    if saved.saved.as_ref().unwrap().config.channel.is_none() {
        assert_eq!(count("SELECT count(*) FROM actions"), 0);
        assert_eq!(
            count("SELECT count(*) FROM proposals WHERE kind IS NOT NULL"),
            0
        );
    }
    let id = result.call.request_id.as_str();
    let ns = |at: Timestamp| i64::try_from(at.as_jiff().as_nanosecond()).unwrap();
    let (session, stream, outcome): (String, String, String) = db
        .query_row(
            "SELECT s.session_id,i.workstream,r.outcome FROM incident_sessions s
         JOIN incident_intake i ON s.generation=i.seq
         JOIN incident_searches m ON m.id=i.mapping AND m.generation=i.generation
         JOIN incident_reads r ON s.session_id=r.session_id AND s.request=r.request
         WHERE r.request=?1 AND r.state='ready' AND r.attempts=1
         AND r.started=?2 AND r.received=?2 AND s.as_of=?2 AND s.window_to=?2
         AND s.window_from=?3 AND s.deadline=?4 AND s.ask IS ?5
         AND i.bridge_id='splunk' AND i.registration=?6 AND i.mapping=?7
         AND i.subject=?8 AND i.scope=?9 AND i.event_id=?10 AND i.revision=1 AND i.scan_id=?11",
            rusqlite::params![
                id,
                ns(result.started),
                ns(START.parse().unwrap()),
                ns(result.call.deadline),
                permission.map(|p| p.id.as_str()),
                source(e, trigger),
                saved.saved.as_ref().unwrap().id.as_str(),
                SUBJECT,
                SCOPE,
                ALERT,
                trigger.event.scan_id.as_ref().unwrap().as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("one frozen receipt for the reviewed search");
    assert_eq!(
        serde_json::from_str::<RequestOutcome>(&outcome).unwrap(),
        result.outcome
    );
    assert_eq!(count("SELECT count(*) FROM incident_hits"), 2);
    for (event, at, value) in [
        ("splunk:sample:2", "2026-12-15T11:02:00Z", 910.0),
        ("splunk:sample:1", "2026-12-15T11:03:00Z", 701.5),
    ] {
        let body: String = db
            .query_row(
                "SELECT body FROM incident_hits
             WHERE request=?1 AND event_id=?2 AND pending_row IS NULL",
                [id, event],
                |row| row.get(0),
            )
            .unwrap();
        let hit: FoundEvent = serde_json::from_str(&body).unwrap();
        assert_eq!(hit.event.id.as_str(), event);
        assert!(result.hits.contains(&hit));
        assert_eq!(hit.bridge, trigger.bridge);
        assert_eq!(source(e, &hit), source(e, trigger));
        assert_eq!(hit.event.kind.as_str(), "query.result");
        assert_eq!(hit.event.subject, trigger.event.subject);
        assert_eq!(hit.event.scope, trigger.event.scope);
        assert_eq!(hit.event.occurred_at, at.parse().unwrap());
        let fields = json!(hit.event.fields);
        assert_eq!(fields["metric"], "Checkout p95");
        assert_eq!(fields["span_seconds"], 60);
        assert_eq!(fields["unit"], "ms");
        assert_eq!(fields["value"].as_f64(), Some(value));
    }
    (session, stream)
}

// V42 reports the count, unit and latest point. The full series remains
// in the frozen receipt and, with a destination, in review context only.
const REPORT: &str = concat!(
    "Splunk reported an alert at 2026-12-15 11:02 UTC. Current status is unknown. ",
    "Observed 2 samples for Checkout p95 (ms). Latest sample was 701.5 at ",
    "2026-12-15 11:03 UTC. Partial scan coverage."
);

async fn completed(
    e: &E2e,
    binding: &(String, String),
    permission: Option<&AskRow>,
    post: Option<&armageddon_proto::local_api::ProposalId>,
) -> AgentSession {
    let view = wait::session(e, false).await;
    assert_eq!(view.head.id.as_str(), binding.0);
    assert_eq!(
        view.head.workstream.as_ref().unwrap().id.as_str(),
        binding.1
    );
    assert_eq!(
        view.head.state,
        armageddon_proto::local_api::SessionState::Done {
            summary: Some("Search completed.".into())
        }
    );
    assert_eq!(view.head.cost_micros, Some(0));
    assert_eq!(view.head.ended_at, Some(END.parse().unwrap()));
    assert!(wait::inbox(e).await.is_empty());
    assert!(!json!(view).to_string().contains(QUERY));
    // agents.get returns newest first.
    let mut entries = view.entries.iter().rev().map(|entry| &entry.what);
    if let Some(row) = permission {
        assert_eq!(row.session, view.head.id);
        assert_eq!(entries.next(), Some(&wait::closed(e, row)));
    }
    assert_eq!(
        entries.next(),
        Some(&EntryWhat::Words {
            text: REPORT.into()
        })
    );
    if let Some(id) = post {
        assert_eq!(
            entries.next(),
            Some(&EntryWhat::Tool {
                call: ToolCall::ProposeAction {
                    proposal: Some(id.clone())
                },
                outcome: Some(Default::default()),
                took_ms: None,
            })
        );
    }
    assert!(entries.next().is_none());
    view
}

struct Fixture {
    timer: Arc<ManualTimer>,
    clock: FakeClock,
    splunk: PrivateMock,
    slack: PrivateMock,
    saved: IncidentSettings,
    trigger: FoundEvent,
    permission: Option<AskRow>,
    result: Search,
}

impl Fixture {
    async fn start(
        ask: bool,
        on_call: bool,
    ) -> (Self, E2e, impl Fn(&E2e) -> armageddond::agents::Config) {
        let at = START.parse().unwrap();
        let timer = Arc::new(ManualTimer::new(at));
        let clock = FakeClock::manual_at(at.into());
        let mut e = E2e::prepare(timer.clone());
        let config = dana::scripted_investigators(&e, &triage());
        e.boot_with_agents(config(&e)).await;
        let mut api = e.api().await;
        api.ok("first_run.done", json!({})).await;
        let slack = start(
            &e,
            &mut api,
            clock.clone(),
            "slack",
            Scenario::named("slack").unwrap(),
        )
        .await;
        let mock = start(&e, &mut api, clock.clone(), "splunk", scenario(910.0)).await;
        let saved = configure_route(&mut api, ask, on_call).await;
        assert_eq!(
            saved.saved.as_ref().unwrap().config.channel.is_some(),
            on_call
        );
        let trigger = scheduled_alert(&e, &mut api, &timer, &clock).await;
        let permission = if ask {
            Some(allow(&e, &mut api, &saved, &trigger, &mock).await)
        } else {
            None
        };
        let result = receive(&e, &mut api, &mock).await;
        assert!(slack.calls.of("POST", "/v1/requests").is_empty());
        for bridge in [&mock, &slack] {
            assert!(bridge.calls.of("POST", "/v1/actions").is_empty());
        }

        (
            Self {
                timer,
                clock,
                splunk: mock,
                slack,
                saved,
                trigger,
                permission,
                result,
            },
            e,
            config,
        )
    }

    fn binding(&self, e: &E2e) -> (String, String) {
        frozen(
            e,
            &self.saved,
            &self.trigger,
            self.permission.as_ref(),
            &self.result,
        )
    }
}

async fn story(ask: bool) {
    let (f, mut e, config) = Fixture::start(ask, false).await;
    let binding = f.binding(&e);
    // Redeliver the real bridge's accepted final, with its original id.
    let outcomes = f.splunk.pushes.of("POST", "/v1/outcomes");
    let [batch] = outcomes.as_slice() else {
        panic!("one delivery")
    };
    let (status, reply) = e
        .push(&e.token("splunk"), "/v1/outcomes", &batch.json())
        .await;
    assert_eq!(status, 200);
    assert_eq!(reply["accepted"], 1);
    assert_eq!(reply["rejected"], json!([]));
    assert_eq!(f.binding(&e), binding);
    let before = completed(&e, &binding, f.permission.as_ref(), None).await;
    peer::verify(
        &e,
        &binding.0,
        f.permission.as_ref().map(|p| p.id.as_str()),
        true,
    )
    .await;
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    assert_eq!(
        completed(&e, &binding, f.permission.as_ref(), None).await,
        before
    );
    assert_eq!(f.binding(&e), binding);
    e.stop().await;
    assert!(f.slack.calls.of("POST", "/v1/requests").is_empty());
    assert_eq!(f.splunk.calls.of("POST", "/v1/requests").len(), 1);
    for m in [f.slack, f.splunk] {
        assert!(m.calls.of("POST", "/v1/actions").is_empty());
        m.bridge.stop(Duration::from_secs(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allowing_once_runs_only_the_saved_search() {
    story(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_search_needs_no_permission_or_rule() {
    story(false).await;
}
