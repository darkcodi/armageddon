//! The automatic Investigator can observe an alert or wait for a single
//! search permission. None of these paths may dispatch or run a model.
use super::*;
use crate::dana;
use armageddon_proto::local_api::{
    AgentList, AgentSession, Inbox, SessionBrief, SessionState,
    agents::{
        AgentPage,
        asks::{Answer, AskBrief, AskRow, AskState, AskWhat, Call, PermissionChoice},
        transcript::EntryWhat,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Unmapped,
    Deny,
    Expire,
}

impl Case {
    fn summary(self) -> &'static str {
        match self {
            Self::Unmapped => "Alert observed. No search configured.",
            Self::Deny => "Search declined.",
            Self::Expire => "Search permission expired.",
        }
    }
}

pub(super) async fn session(e: &E2e, waiting: bool) -> AgentSession {
    let state = if waiting {
        "one waiting Investigator"
    } else {
        "one completed Investigator"
    };
    let head = e
        .until("agents", state, async |api| {
            let snapshot = api.ok("subscribe", json!({"topic":"agents"})).await;
            let list: AgentList = serde_json::from_value(snapshot["snapshot"].clone()).unwrap();
            assert_eq!(list.current_more, 0);
            assert!(list.next.is_none());
            let current = !list.current.is_empty();
            let mut sessions = list.current.into_iter().chain(list.earlier);
            let head = sessions.next()?;
            assert!(sessions.next().is_none(), "only one investigation");
            assert_eq!(head.ended_at.is_none(), current);
            assert!(head.automatic_incident && !head.automatic_review);
            assert_eq!(head.role, AgentRole::Investigator);
            assert_eq!(head.started_at, END.parse().unwrap());
            match &head.state {
                SessionState::Queued { .. } | SessionState::Working { .. } => None,
                SessionState::NeedsYou { .. } if current => waiting.then_some(head),
                SessionState::Done { .. } if !waiting && !current => Some(head),
                other => panic!("unexpected investigation state {other:?}"),
            }
        })
        .await;
    // agents.list only pages ended sessions. Check the page independently
    // once the snapshot has reached the expected state.
    let mut api = e.api().await;
    let page: AgentPage = serde_json::from_value(api.ok("agents.list", json!({})).await).unwrap();
    assert!(page.next.is_none());
    if waiting {
        assert!(page.sessions.is_empty());
    } else {
        assert_eq!(page.sessions.as_slice(), std::slice::from_ref(&head));
    }
    let view: AgentSession =
        serde_json::from_value(api.ok("agents.get", json!({"session":head.id})).await).unwrap();
    assert_eq!(view.head, head);
    assert!(view.next.is_none());
    view
}

pub(super) async fn inbox(e: &E2e) -> Vec<AskRow> {
    let snapshot = e
        .api()
        .await
        .ok("subscribe", json!({"topic":"inbox"}))
        .await;
    let list: Inbox = serde_json::from_value(snapshot["snapshot"].clone()).unwrap();
    assert_eq!(list.asks_more, 0);
    list.asks
}

async fn no_generic_actions(api: &mut Api, head: &SessionBrief) {
    for (method, params) in [
        (
            "agents.message",
            json!({"session":head.id,"text":"Follow up"}),
        ),
        ("agents.retry", json!({"session":head.id})),
        ("agents.open_live", json!({"session":head.id})),
    ] {
        assert_eq!(
            api.call(method, params).await["error"]["code"],
            "conflict",
            "{method}"
        );
    }
}

pub(super) async fn permission(
    e: &E2e,
    api: &mut Api,
    saved: &IncidentSettings,
    trigger: &FoundEvent,
) -> AskRow {
    let view = session(e, true).await;
    let SessionState::NeedsYou { ask } = &view.head.state else {
        panic!("expected permission")
    };
    assert!(view.entries.is_empty() && view.head.ended_at.is_none());
    let lookup = json!({"session":view.head.id,"ask":ask.id});
    let row: AskRow =
        serde_json::from_value(api.ok("agents.waiting", lookup.clone()).await).unwrap();
    assert_eq!(row.session, view.head.id);
    assert_eq!(row.workstream, view.head.workstream);
    assert_eq!(row.role, AgentRole::Investigator);
    assert_eq!(row.asked_at, END.parse().unwrap());
    assert!(row.needs_you && row.state == AskState::Waiting);
    assert_eq!(**ask, AskBrief::of(&row));
    assert_eq!(inbox(e).await.as_slice(), std::slice::from_ref(&row));
    let AskWhat::Permission(p) = &row.what else {
        panic!("expected a search permission")
    };
    assert!(p.always_allow.is_none() && !p.tool.is_cut());
    assert_eq!(p.tool.text, "mcp__armageddon__bridge_request");
    let Call::Bridge {
        bridge,
        kind,
        params,
        why,
    } = &p.call
    else {
        panic!("expected a bridge call")
    };
    assert_eq!(bridge, &trigger.bridge);
    assert_eq!(kind.as_str(), "search");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(params).unwrap(),
        json!({"query":QUERY,"scope":SCOPE,"limit":50})
    );
    // The displayed search revision is the mapping generation, not the
    // opaque guard returned by the settings API.
    let revision: i64 = read_db(e).query_row(
        "SELECT generation FROM incident_searches WHERE id=?1 AND bridge_id=?2 AND retired IS NULL",
        [saved.saved.as_ref().unwrap().id.as_str(), bridge.as_str()], |r| r.get(0)
    ).unwrap();
    assert!(!why.is_cut());
    assert_eq!(
        why.text,
        format!(
            "Check {SUBJECT} for Checkout p95 (ms), every 60 seconds from {START} up to but excluding {END}. Saved search revision {revision}."
        )
    );

    no_generic_actions(api, &view.head).await;
    let refused = api
        .call(
            "agents.answer_permission",
            json!({"ask":row.id,"choice":{"choice":"always_allow"}}),
        )
        .await;
    assert_eq!(refused["error"]["code"], "conflict");
    assert_eq!(api.ok("agents.waiting", lookup).await, json!(row));
    row
}

// The transcript keeps the decision but discards the query. Verify that
// the durable permission still describes exactly the call that was shown.
pub(super) fn closed(e: &E2e, row: &AskRow) -> EntryWhat {
    let what: String = read_db(e)
        .query_row(
            "SELECT what FROM agent_asks WHERE id=?1 AND NOT needs_you AND rule IS NULL",
            [row.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(serde_json::from_str::<AskWhat>(&what).unwrap(), row.what);
    let mut ask = Box::new(row.clone());
    let AskWhat::Permission(p) = &mut ask.what else {
        panic!("expected a permission")
    };
    let Call::Bridge { params, .. } = &mut p.call else {
        panic!("expected Splunk")
    };
    *params = "{}".into();
    EntryWhat::Ask { ask }
}

async fn settled(
    e: &E2e,
    case: Case,
    trigger: &FoundEvent,
    expected: Option<&AskRow>,
) -> AgentSession {
    let view = session(e, false).await;
    let mut api = e.api().await;
    let stream = view.head.workstream.as_ref().unwrap();
    intake::investigation(&mut api, &stream.id, trigger).await;
    assert_eq!(
        view.head.state,
        SessionState::Done {
            summary: Some(case.summary().into())
        }
    );
    assert_eq!(view.head.ended_at, Some(e.timer.now().into()));
    assert_eq!(view.head.cost_micros, Some(0));
    assert!(view.head.running_since.is_none());
    assert!(inbox(e).await.is_empty());
    if let Some(row) = expected {
        assert_eq!(row.session, view.head.id);
        let [entry] = view.entries.as_slice() else {
            panic!("one closed permission")
        };
        assert_eq!(entry.at, row.asked_at);
        assert_eq!(entry.what, closed(e, row));
        let lookup = json!({"session":row.session,"ask":row.id});
        assert_eq!(
            api.call("agents.waiting", lookup).await["error"]["code"],
            "not_found"
        );
        let late = api
            .call(
                "agents.answer_permission",
                json!({"ask":row.id,"choice":{"choice":"allow_once"}}),
            )
            .await;
        assert_eq!(late["error"]["code"], "conflict");
    } else {
        assert!(view.entries.is_empty());
    }
    no_generic_actions(&mut api, &view.head).await;
    view
}

fn quiet(e: &E2e, bridges: &[PrivateMock; 2]) {
    let db = read_db(e);
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, u32>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM requests"), 0);
    assert_eq!(count("SELECT count(*) FROM actions"), 0);
    assert_eq!(
        count("SELECT count(*) FROM proposals WHERE kind IS NOT NULL"),
        0
    );
    assert_eq!(count("SELECT count(*) FROM agent_rules"), 0);
    assert!(!e.path("log").exists(), "no inference or session process");
    for bridge in bridges {
        assert!(bridge.calls.of("POST", "/v1/requests").is_empty());
        assert!(bridge.calls.of("POST", "/v1/actions").is_empty());
    }
}

async fn story(case: Case) {
    let at = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at));
    let clock = FakeClock::manual_at(at.into());
    let mut e = E2e::prepare(timer.clone());
    let config = dana::scripted_investigators(&e, &json!({}));
    e.boot_with_agents(config(&e)).await;
    let mut api = e.api().await;
    let (mock, destination) = alert_mocks(&e, &mut api, &clock).await;
    let bridges = [mock, destination];
    let saved = if case == Case::Unmapped {
        let get = GetIncidentSettings {
            bridge: "splunk".try_into().unwrap(),
        };
        let settings = read_settings(&mut api, &get).await;
        assert_eq!(settings.source, IncidentSourceState::Ready);
        assert!(settings.saved.is_none());
        settings
    } else {
        configure(&mut api, true).await
    };
    let trigger = scheduled_alert(&e, &mut api, &timer, &clock).await;
    let mut expected = None;
    if case != Case::Unmapped {
        // Hold at 11:06 until the same frozen permission is visible in
        // the session, Inbox and direct lookup.
        let mut row = permission(&e, &mut api, &saved, &trigger).await;
        intake::investigation(&mut api, &row.workstream.as_ref().unwrap().id, &trigger).await;
        quiet(&e, &bridges);
        row.needs_you = false;
        if case == Case::Deny {
            row.state = AskState::Answered {
                answer: Answer::Permission(PermissionChoice::Deny),
                at: e.timer.now().into(),
            };
            let reply = api
                .ok(
                    "agents.answer_permission",
                    json!({"ask":row.id,"choice":{"choice":"deny"}}),
                )
                .await;
            assert_eq!(reply, json!(row));
        } else {
            // Expire the daemon's wait without scheduling another mock
            // scan that could replace the original observation metadata.
            timer.advance(Duration::from_secs(300));
            row.state = AskState::Expired {
                at: "2026-12-15T11:11:00Z".parse().unwrap(),
            };
        }
        expected = Some(row);
    }
    drop(api);
    let before = settled(&e, case, &trigger, expected.as_ref()).await;
    quiet(&e, &bridges);
    e.stop().await;
    e.boot_with_agents(config(&e)).await;
    assert_eq!(settled(&e, case, &trigger, expected.as_ref()).await, before);
    e.stop().await;
    quiet(&e, &bridges);
    let db = read_db(&e);
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, u32>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM agent_sessions"), 1);
    assert_eq!(count("SELECT count(*) FROM agent_runs"), 1);
    assert_eq!(
        count("SELECT count(*) FROM agent_runs WHERE ended_at IS NULL"),
        0
    );
    assert_eq!(
        count("SELECT count(*) FROM agent_asks"),
        u32::from(expected.is_some())
    );
    assert_eq!(count("SELECT count(*) FROM agent_asks WHERE needs_you"), 0);
    for mock in bridges {
        mock.bridge.stop(Duration::from_secs(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_mapping_only_observes_the_checkout_alert() {
    story(Case::Unmapped).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declining_the_saved_search_ends_the_investigation() {
    story(Case::Deny).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_closes_the_permission_without_a_search() {
    story(Case::Expire).await;
}
