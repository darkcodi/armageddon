//! Focused unit tests for v0.3.0 `agents` daemon adapters (`CoreStore`, `record`, `errors`).
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use armageddon_agents::categorizer::{CategorizeAction, CategorizedEvent, EventKey};
use armageddon_agents::host::{
    CategorizeWrite, Ends, HostStore, IntakeStore, SessionRecord, SessionSetup, StoreError, Turn,
    TurnKind,
};
use armageddon_agents::mcp::{Proposes, TurnSource};
use armageddon_agents::model::{AgentKind, SessionId, SubagentCapability};
use armageddon_core::store::{AgentsError, Store};
use armageddon_proto::local_api::agents::asks::AskState;
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::workstreams::{CreateWorkstream, Priority};
use armageddon_proto::{BridgeId, Event, OpaqueId, Timestamp};
use serde_json::json;

use super::store::SandboxPaths;
use super::{CoreStore, errors, from_core, to_core};
use crate::changes::Changes;
use crate::store::{StoreHandle, StoreThread};

fn ts(hms: &str) -> Timestamp {
    format!("2026-12-15T{hms}Z").parse().unwrap()
}

fn setup(kind: AgentKind, capability: SubagentCapability) -> SessionSetup {
    SessionSetup {
        kind,
        capability,
        cwd: PathBuf::from("/tmp/empty-session"),
        write_dirs: Vec::new(),
        deny_read: Vec::new(),
        sandbox_dir: None,
        model: Some("sonnet".into()),
        prompt: None,
        budget_usd: Some(0.5),
        workstream: None,
        parent_session: None,
        label: Some("unit".into()),
        playbook_id: None,
        first: Turn::of("hello", TurnKind::First),
        ends: if kind == AgentKind::Lead {
            Ends::Idle
        } else {
            Ends::Done
        },
        proposes: Proposes::Any,
        nonce: None,
        tool_policy: Default::default(),
        active_mcps: Vec::new(),
    }
}

fn sample_record(
    id: armageddon_proto::local_api::ids::SessionId,
    kind: AgentKind,
) -> SessionRecord {
    SessionRecord {
        id,
        claude: SessionId::random(),
        setup: setup(kind, SubagentCapability::ReadOnly),
        model: "sonnet".into(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: ts("09:00:00"),
        },
        started_at: ts("09:00:00"),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        claude_started: false,
        cut_mid_turn: false,
        resumed_after_restart: false,
        queued_turn: None,
        turn_source: TurnSource::EventDriven,
        bridge_waits: Vec::new(),
        question: None,
        open_tools: Vec::new(),
        given_through: None,
        pressed_through: None,
    }
}

#[test]
fn errors_map_cleanly_to_host_store_errors() {
    assert_eq!(
        errors::agents(AgentsError::NotFound("session")),
        StoreError::NotFound("session".into())
    );
    assert_eq!(
        errors::agents(AgentsError::Conflict("busy".into())),
        StoreError::Conflict("busy".into())
    );
    assert_eq!(
        errors::agents(AgentsError::AskEnded {
            state: AskState::Withdrawn { at: ts("10:00:00") }
        }),
        StoreError::AskEnded {
            state: AskState::Withdrawn { at: ts("10:00:00") }
        }
    );
    assert!(matches!(
        errors::agents(AgentsError::Invalid {
            path: "cwd",
            message: "bad".into()
        }),
        StoreError::Failed(msg) if msg.contains("cwd")
    ));
}

#[test]
fn record_round_trips_through_core_and_catches_tampering() {
    let sid = armageddon_core::ids::session_id(jiff::Timestamp::now()).unwrap();
    let rec = sample_record(sid, AgentKind::Lead);
    let core = to_core(&rec).unwrap();
    assert_eq!(core.kind, AgentKind::Lead);
    assert_eq!(core.capability, SubagentCapability::ReadOnly);

    let stored = armageddon_core::store::StoredSession {
        record: core.clone(),
        live_pid: None,
        entries_n: 0,
        entries_dropped: 0,
    };
    let back = from_core(stored).unwrap();
    assert_eq!(back.id, rec.id);
    assert_eq!(back.setup.kind, AgentKind::Lead);

    let mut tampered = core;
    tampered.capability = SubagentCapability::WriteFolders;
    let err = from_core(armageddon_core::store::StoredSession {
        record: tampered,
        live_pid: None,
        entries_n: 0,
        entries_dropped: 0,
    })
    .unwrap_err();
    assert!(matches!(err, StoreError::Failed(_)));
}

#[tokio::test]
async fn core_store_live_config_reads_current_workstream_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_canon = repo.canonicalize().unwrap();

    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
    let changes = Arc::new(Changes::new());
    let cs = CoreStore::with_changes(handle.clone(), changes).with_sandbox(SandboxPaths {
        home: Some(tmp.path().join("home")),
        data_dir: Some(tmp.path().join("data")),
        runtime_dir: Some(tmp.path().join("rt")),
        api_socket: Some(tmp.path().join("sock/api.sock")),
        claude_json: None,
    });

    let ws = handle
        .call(move |s| {
            Ok(s.create_workstream(
                &CreateWorkstream {
                    key: OpaqueId::try_from("ws-live-cfg").unwrap(),
                    title: "Live cfg".into(),
                    goal: None,
                    priority: Priority::Normal,
                    links: Vec::new(),
                    folders: vec![repo.to_string_lossy().into_owned()],
                },
                ts("09:00:00").as_jiff(),
            )
            .unwrap()
            .0)
        })
        .await
        .unwrap();

    let sid = cs.new_id().unwrap();
    let mut rec = sample_record(sid.clone(), AgentKind::Subagent);
    rec.setup.capability = SubagentCapability::WriteFolders;
    rec.setup.workstream = Some(ws.id.clone());
    cs.save(rec, ts("09:00:00")).await.unwrap();

    let live = cs.live_session_config(sid).await.unwrap().unwrap();
    assert_eq!(live.write_dirs, vec![repo_canon]);
    assert!(live.deny_read.contains(&tmp.path().join("data")));
    assert!(live.deny_read.contains(&tmp.path().join("sock")));
    assert_eq!(live.sandbox_dir, Some(tmp.path().join("data/run")));

    drop(cs);
    drop(handle);
    thread.join();
}

#[tokio::test]
async fn core_store_records_categorizer_batch_and_notifies_home() {
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
    let changes = Arc::new(Changes::new());
    let cs = CoreStore::with_changes(handle.clone(), changes.clone());
    let cursor = cs.begin_intake().await.unwrap();
    assert_eq!(cursor, 0);

    let bridge = BridgeId::try_from("slack").unwrap();
    let ev: Event = serde_json::from_value(json!({
        "id": "slack:msg:C1:1",
        "kind": "message.mention",
        "occurred_at": "2026-12-15T09:00:00Z",
        "scope": "channel:C1",
        "subject": "slack:thread:C1:1",
        "title": "New bug",
        "text": "Checkout fails",
        "mentions_me": true
    }))
    .unwrap();
    let ev_id = ev.id.clone();
    let bridge_c = bridge.clone();
    let through = handle
        .call(move |s| {
            let reg = armageddon_core::store::Registration {
                id: bridge_c.clone(),
                name: "Slack".into(),
                mode: armageddon_core::store::Mode::Url("http://127.0.0.1:47899".parse().unwrap()),
                enabled: true,
                created_at: ts("08:00:00"),
                removing: false,
            };
            s.insert_bridge(&reg).unwrap();
            let item: armageddon_proto::PerItem<Event> =
                serde_json::from_value(serde_json::to_value(&ev).unwrap()).unwrap();
            let receipt = s
                .ingest_events_with_changes(&bridge_c, &[item], ts("09:00:00").as_jiff())
                .unwrap();
            Ok(receipt.through.unwrap())
        })
        .await
        .unwrap();

    cs.record_categorize(CategorizeWrite {
        at: ts("09:01:00"),
        through,
        events: vec![through],
        decisions: vec![CategorizedEvent {
            key: EventKey { bridge, id: ev_id },
            action: CategorizeAction::ProposeWorkstream,
            workstream_ids: Vec::new(),
            proposal_key: Some("new_1".into()),
            proposal_title: Some("Checkout bug".into()),
            proposal_goal: Some("Fix checkout".into()),
            proposal_priority: Some(Priority::High),
            proposal_folders: Vec::new(),
            why: "User mentioned in checkout failure".into(),
            fast_link_key: None,
        }],
        fast_link_rules: Vec::new(),
        cost_usd: None,
        model: None,
        version: None,
    })
    .await
    .unwrap();

    assert!(changes.take().home);
    let props = cs.pending_proposals().await.unwrap();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].title, "Checkout bug");

    drop(cs);
    drop(handle);
    thread.join();
}

#[tokio::test]
async fn end_to_end_splunk_drain_collapse_fast_link_relink_and_lead_rollup() {
    use std::time::{Duration, Instant};

    use armageddon_agents::categorizer::{CategorizerConfig, CollectorTiming};
    use armageddon_agents::fake::FakeInference;
    use armageddon_agents::governor::SystemWall;
    use armageddon_agents::host::{FastLinkTarget, Intake, IntakeParts, MAX_QUEUED_TURN_BYTES};
    use armageddon_agents::lead::{
        LeadWakeThrottle, MAX_LEAD_BATCH_BYTES, MAX_SAMPLES_PER_TEMPLATE,
    };
    use armageddon_proto::PerItem;
    use armageddon_proto::local_api::events::RelinkEvent;

    use super::lead_ops::{EventWakeEnv, PreparedEventWake, prepare_event_wake};
    use crate::changes::LeadWake;

    let tmp = tempfile::tempdir().unwrap();
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 64).unwrap();
    let changes = Arc::new(Changes::new());
    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();
    changes.lead_wakes.set(wake_tx).unwrap();

    let cs = Arc::new(CoreStore::with_changes(handle.clone(), changes.clone()));
    assert_eq!(cs.begin_intake().await.unwrap(), 0);

    let now = jiff::Timestamp::now();
    let bridge_created = now - jiff::SignedDuration::from_hours(1);
    let splunk = BridgeId::try_from("splunk").unwrap();

    let (ws_1, ws_2) = {
        let splunk_c = splunk.clone();
        handle
            .call(move |s| {
                let reg = armageddon_core::store::Registration {
                    id: splunk_c,
                    name: "Splunk".into(),
                    mode: armageddon_core::store::Mode::Url(
                        "http://127.0.0.1:47895".parse().unwrap(),
                    ),
                    enabled: true,
                    created_at: bridge_created.into(),
                    removing: false,
                };
                s.insert_bridge(&reg).unwrap();
                let ws_1 = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-e2e-splunk-1").unwrap(),
                            title: "Gateway DB shard timeouts".into(),
                            goal: Some("Resolve prod db timeouts".into()),
                            priority: Priority::High,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        bridge_created,
                    )
                    .unwrap()
                    .0
                    .id;
                let ws_2 = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-e2e-splunk-2").unwrap(),
                            title: "Escalated DB incidents".into(),
                            goal: Some("Handle reassigned shard errors".into()),
                            priority: Priority::Urgent,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        bridge_created,
                    )
                    .unwrap()
                    .0
                    .id;
                Ok((ws_1, ws_2))
            })
            .await
            .unwrap()
    };

    // Only ONE scripted Categorizer verdict: any second LLM call will fail immediately.
    let fake = Arc::new(FakeInference::new(vec![FakeInference::value(json!({
        "verdicts": [{
            "event": "e1",
            "action": "link",
            "workstream_ids": [ws_1.as_str()],
            "proposal_key": null,
            "proposal_title": null,
            "proposal_goal": null,
            "proposal_priority": null,
            "proposal_folders": [],
            "why": "Gateway DB shard timeout errors belong to ws_1."
        }]
    }))]));

    let (_timing_tx, timing_rx) = tokio::sync::watch::channel(CollectorTiming {
        debounce: Duration::from_millis(20),
        cooldown: Duration::from_millis(20),
        fast_lane_cooldown: Some(Duration::from_millis(20)),
    });
    let intake = Intake::start_with_timing(
        IntakeParts {
            store: cs.clone(),
            inference: fake.clone(),
            categorizer: CategorizerConfig::new(tmp.path().to_path_buf()),
            wall: Arc::new(SystemWall::new(jiff::tz::TimeZone::UTC)),
        },
        Some(timing_rx),
    );

    let make_splunk_event = |seq: usize, tenant: &str, host: &str| -> Event {
        let occurred = now - jiff::SignedDuration::from_secs(600)
            + jiff::SignedDuration::from_secs(i64::try_from(seq).unwrap());
        let at_str = occurred.to_string();
        serde_json::from_value(json!({
            "id": format!("splunk:event:app~8~4E1F:8:{seq}@1797328500{seq:04}"),
            "kind": "query.result",
            "occurred_at": at_str,
            "scope": "query:gw-errors",
            "subject": "splunk:search:armageddon/gw-errors",
            "text": format!(
                "{at_str} ERROR req=a9f3c12b tenant={tenant} timeout connecting to db shard {seq} (10.0.1.8:5432)"
            ),
            "fields": {"index": "prod", "sourcetype": "gw:log", "host": host},
        }))
        .unwrap()
    };

    let wait_cursor = |handle: StoreHandle, target: i64| async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let cur = handle.call(|s| s.intake_cursor()).await.unwrap();
            if cur == Some(target) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for intake cursor {target}, currently {cur:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };

    // Wave 1: 300 matching Splunk events with varying tenant slugs (`acme_0..299`) and hosts (`gw-1..5`).
    let wave1: Vec<Event> = (0..300)
        .map(|i| {
            let tenant = format!("acme_{i}");
            let host = format!("gw-{}", (i % 5) + 1);
            make_splunk_event(i, &tenant, &host)
        })
        .collect();
    let first_event_id = wave1[0].id.clone();
    let through1 = {
        let bridge_c = splunk.clone();
        handle
            .call(move |s| {
                let items: Vec<PerItem<Event>> = wave1.into_iter().map(PerItem::Valid).collect();
                let receipt = s.ingest_events_with_changes(&bridge_c, &items, now)?;
                assert!(receipt.response.rejected.is_empty());
                assert_eq!(receipt.response.accepted, 300);
                Ok(receipt.through.unwrap())
            })
            .await
            .unwrap()
    };
    intake.stored(through1);
    wait_cursor(handle.clone(), through1).await;

    assert_eq!(fake.requests().len(), 1);
    let ws1_c = ws_1.clone();
    let undelivered1 = handle
        .call(move |s| s.undelivered_workstream_events(&ws1_c))
        .await
        .unwrap();
    assert_eq!(undelivered1.len(), 300);

    let rules = cs
        .active_fast_link_rules(jiff::Timestamp::now().into())
        .await
        .unwrap();
    assert_eq!(rules.len(), 1);
    assert!(
        rules[0].template.contains("tenant=<*>"),
        "expected generalized tenant wildcard in template, got: {}",
        rules[0].template
    );
    assert_eq!(
        rules[0].target,
        FastLinkTarget::Workstreams(vec![ws_1.clone()])
    );

    let wake1 = tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wake1, LeadWake::Events(ws_1.clone()));

    // Wave 2: 200 MORE matching Splunk events with brand-new tenant slugs (`globex_0..199`).
    let wave2: Vec<Event> = (0..200)
        .map(|i| {
            let tenant = format!("globex_{i}");
            let host = format!("gw-{}", (i % 5) + 1);
            make_splunk_event(300 + i, &tenant, &host)
        })
        .collect();
    let through2 = {
        let bridge_c = splunk.clone();
        handle
            .call(move |s| {
                let items: Vec<PerItem<Event>> = wave2.into_iter().map(PerItem::Valid).collect();
                let receipt = s.ingest_events_with_changes(&bridge_c, &items, now)?;
                assert!(receipt.response.rejected.is_empty());
                assert_eq!(receipt.response.accepted, 200);
                Ok(receipt.through.unwrap())
            })
            .await
            .unwrap()
    };
    intake.stored(through2);
    wait_cursor(handle.clone(), through2).await;

    // 0 additional Categorizer LLM calls (still 1 total); all 200 fast-linked directly to ws_1.
    assert_eq!(fake.requests().len(), 1);
    let ws1_c = ws_1.clone();
    let undelivered2 = handle
        .call(move |s| s.undelivered_workstream_events(&ws1_c))
        .await
        .unwrap();
    assert_eq!(undelivered2.len(), 500);

    let wake2 = tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wake2, LeadWake::Events(ws_1.clone()));

    // Manual override: relink one Splunk event to ws_2, then ingest 10 more matching events.
    {
        let bridge_c = splunk.clone();
        let ws2_c = ws_2.clone();
        let relink_at = jiff::Timestamp::now();
        handle
            .call(move |s| {
                s.relink_event(
                    &RelinkEvent {
                        bridge: bridge_c,
                        event_id: first_event_id,
                        workstream_ids: vec![ws2_c],
                    },
                    relink_at,
                )
                .unwrap();
                Ok(())
            })
            .await
            .unwrap();
    }

    let wave3: Vec<Event> = (0..10)
        .map(|i| {
            let tenant = format!("initech_{i}");
            let host = format!("gw-{}", (i % 5) + 1);
            make_splunk_event(500 + i, &tenant, &host)
        })
        .collect();
    let through3 = {
        let bridge_c = splunk.clone();
        handle
            .call(move |s| {
                let items: Vec<PerItem<Event>> = wave3.into_iter().map(PerItem::Valid).collect();
                let receipt = s.ingest_events_with_changes(&bridge_c, &items, now)?;
                assert!(receipt.response.rejected.is_empty());
                assert_eq!(receipt.response.accepted, 10);
                Ok(receipt.through.unwrap())
            })
            .await
            .unwrap()
    };
    intake.stored(through3);
    wait_cursor(handle.clone(), through3).await;

    // Still 1 total LLM call: all 10 fast-linked into ws_2 after manual override!
    assert_eq!(fake.requests().len(), 1);
    let ws2_c = ws_2.clone();
    let ws2_undelivered = handle
        .call(move |s| s.undelivered_workstream_events(&ws2_c))
        .await
        .unwrap();
    assert_eq!(ws2_undelivered.len(), 11);

    let wake3 = tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wake3, LeadWake::Events(ws_2.clone()));

    // Verify prepare_event_wake rolls up ws_1's 499 undelivered Splunk errors cleanly under budget.
    let mut throttle = LeadWakeThrottle::new(Duration::from_millis(50), 10, 50);
    let prepared = prepare_event_wake(
        EventWakeEnv {
            store: &handle,
            changes: &changes,
            data_dir: tmp.path(),
            sandbox: &SandboxPaths::default(),
            available_bridge_tools: Vec::new(),
        },
        &ws_1,
        &mut throttle,
        Instant::now(),
    )
    .await
    .unwrap();
    let PreparedEventWake::DeliverNow(ready) = prepared else {
        panic!("expected DeliverNow for ws_1 rollup, got {prepared:?}");
    };
    assert_eq!(ready.event_keys.len(), 499);
    assert!(
        ready.turn.text.len() < MAX_QUEUED_TURN_BYTES,
        "rendered turn {} exceeded MAX_QUEUED_TURN_BYTES",
        ready.turn.text.len()
    );
    assert!(
        ready.turn.text.len() <= MAX_LEAD_BATCH_BYTES + 16 * 1024,
        "rendered turn {} exceeded rolled-up batch budget",
        ready.turn.text.len()
    );

    let (_, after_open) = ready.turn.text.split_once("<<<DATA ").unwrap();
    let (_, after_header) = after_open.split_once(">>>\n").unwrap();
    let (json_body, _) = after_header.split_once("\n<<<END DATA ").unwrap();
    let payload: serde_json::Value = serde_json::from_str(json_body).unwrap();
    assert_eq!(
        payload["trigger"]["events"].as_array().unwrap().len(),
        MAX_SAMPLES_PER_TEMPLATE
    );
    let rolled_up = payload["trigger"]["rolled_up"].as_array().unwrap();
    assert_eq!(rolled_up.len(), 1);
    assert_eq!(rolled_up[0]["total_count"], 499);
    assert_eq!(rolled_up[0]["omitted_count"], 496);

    intake.close().await;
    drop(cs);
    drop(handle);
    thread.join();
}

#[tokio::test]
async fn core_store_live_config_resolves_tool_policy_mcps_and_lead_write_dirs() {
    use armageddon_proto::local_api::tools::{
        BuiltinToolSetting, ConfigurableTool, McpServerSetting, PutToolSettings,
        SetWorkstreamTools, ToolMode, ToolPolicy, ToolPolicyOverride,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_canon = repo.canonicalize().unwrap();
    let claude_json = tmp.path().join(".claude.json");
    std::fs::write(
        &claude_json,
        serde_json::to_vec(&json!({
            "mcpServers": {
                "linear": { "type": "http", "url": "https://mcp.linear.app/sse" },
                "github": { "command": "mcp-github" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
    let changes = Arc::new(Changes::new());
    let cs = CoreStore::with_changes(handle.clone(), changes).with_sandbox(SandboxPaths {
        home: Some(tmp.path().join("home")),
        data_dir: Some(tmp.path().join("data")),
        runtime_dir: Some(tmp.path().join("rt")),
        api_socket: Some(tmp.path().join("sock/api.sock")),
        claude_json: Some(claude_json),
    });

    let ws = handle
        .call(move |s| {
            let ws = s
                .create_workstream(
                    &CreateWorkstream {
                        key: OpaqueId::try_from("ws-tools-live").unwrap(),
                        title: "Tools live".into(),
                        goal: None,
                        priority: Priority::Normal,
                        links: Vec::new(),
                        folders: vec![repo.to_string_lossy().into_owned()],
                    },
                    ts("09:00:00").as_jiff(),
                )
                .unwrap()
                .0;
            // Global: Bash = Ask, linear = Allow, stale = Allow (not in .claude.json).
            s.put_tool_settings(&PutToolSettings {
                revision: 0,
                policy: ToolPolicy {
                    builtins: vec![BuiltinToolSetting {
                        tool: ConfigurableTool::Bash,
                        mode: ToolMode::Ask,
                    }],
                    mcps: vec![
                        McpServerSetting {
                            server: "linear".into(),
                            mode: ToolMode::Allow,
                        },
                        McpServerSetting {
                            server: "stale".into(),
                            mode: ToolMode::Allow,
                        },
                    ],
                },
            })
            .unwrap();
            Ok(ws)
        })
        .await
        .unwrap();

    // Lead gets write_dirs when Bash is enabled, plus only verified active_mcps (`linear`).
    let lead_sid = cs.new_id().unwrap();
    let mut lead_rec = sample_record(lead_sid.clone(), AgentKind::Lead);
    lead_rec.setup.workstream = Some(ws.id.clone());
    cs.save(lead_rec, ts("09:00:00")).await.unwrap();

    let lead_live = cs
        .live_session_config(lead_sid.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lead_live.write_dirs, vec![repo_canon]);
    assert_eq!(lead_live.active_mcps, vec!["linear".to_owned()]);
    assert_eq!(
        lead_live.tool_policy.builtin_mode(ConfigurableTool::Bash),
        ToolMode::Ask
    );

    // ReadOnly subagent NEVER receives write_dirs even when Bash is enabled.
    let ro_sid = cs.new_id().unwrap();
    let mut ro_rec = sample_record(ro_sid.clone(), AgentKind::Subagent);
    ro_rec.setup.capability = SubagentCapability::ReadOnly;
    ro_rec.setup.workstream = Some(ws.id.clone());
    cs.save(ro_rec, ts("09:00:00")).await.unwrap();

    let ro_live = cs.live_session_config(ro_sid).await.unwrap().unwrap();
    assert!(ro_live.write_dirs.is_empty());
    assert_eq!(ro_live.active_mcps, vec!["linear".to_owned()]);

    // Per-workstream override turning Bash Off removes Lead's write_dirs on next wake.
    let ws_id_for_set = ws.id.clone();
    handle
        .call(move |s| {
            s.set_workstream_tool_overrides(
                &SetWorkstreamTools {
                    id: ws_id_for_set,
                    overrides: ToolPolicyOverride {
                        builtins: vec![BuiltinToolSetting {
                            tool: ConfigurableTool::Bash,
                            mode: ToolMode::Off,
                        }],
                        mcps: vec![McpServerSetting {
                            server: "github".into(),
                            mode: ToolMode::Ask,
                        }],
                    },
                },
                ts("09:01:00").as_jiff(),
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();

    let lead_live_after = cs.live_session_config(lead_sid).await.unwrap().unwrap();
    assert!(lead_live_after.write_dirs.is_empty());
    assert_eq!(
        lead_live_after.active_mcps,
        vec!["github".to_owned(), "linear".to_owned()]
    );

    drop(cs);
    drop(handle);
    thread.join();
}

#[tokio::test]
async fn accepted_unlink_moves_event_to_pending_and_recategorizes_with_lead_reason() {
    use std::time::Duration;

    use armageddon_agents::categorizer::{CategorizerConfig, CollectorTiming};
    use armageddon_agents::fake::FakeInference;
    use armageddon_agents::governor::SystemWall;
    use armageddon_agents::host::{Intake, IntakeParts};
    use armageddon_proto::PerItem;
    use armageddon_proto::local_api::events::{EventCatStatus, ListEvents};
    use armageddon_proto::local_api::proposals::{
        AcceptSuggestion, ProposalOrigin, Suggestion, UnlinkEvent,
    };

    use crate::changes::LeadWake;

    let tmp = tempfile::tempdir().unwrap();
    let (thread, handle) = StoreThread::spawn(Store::open_in_memory().unwrap(), 64).unwrap();
    let changes = Arc::new(Changes::new());
    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();
    changes.lead_wakes.set(wake_tx).unwrap();

    let cs = Arc::new(CoreStore::with_changes(handle.clone(), changes.clone()));
    assert_eq!(cs.begin_intake().await.unwrap(), 0);

    let now = jiff::Timestamp::now();
    let bridge_created = now - jiff::SignedDuration::from_hours(1);
    let slack = BridgeId::try_from("slack").unwrap();

    let (ws_1, ws_2) = {
        let slack_c = slack.clone();
        handle
            .call(move |s| {
                let reg = armageddon_core::store::Registration {
                    id: slack_c,
                    name: "Slack".into(),
                    mode: armageddon_core::store::Mode::Url(
                        "http://127.0.0.1:47896".parse().unwrap(),
                    ),
                    enabled: true,
                    created_at: bridge_created.into(),
                    removing: false,
                };
                s.insert_bridge(&reg).unwrap();
                let ws_1 = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-unlink-requeue-1").unwrap(),
                            title: "PAY-42 Refunds".into(),
                            goal: Some("Fix refund rounding".into()),
                            priority: Priority::High,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        bridge_created,
                    )
                    .unwrap()
                    .0
                    .id;
                let ws_2 = s
                    .create_workstream(
                        &CreateWorkstream {
                            key: OpaqueId::try_from("ws-unlink-requeue-2").unwrap(),
                            title: "Auth Token Expiry".into(),
                            goal: Some("Investigate JWT refresh failures".into()),
                            priority: Priority::High,
                            links: Vec::new(),
                            folders: Vec::new(),
                        },
                        bridge_created,
                    )
                    .unwrap()
                    .0
                    .id;
                Ok((ws_1, ws_2))
            })
            .await
            .unwrap()
    };

    let fake = Arc::new(FakeInference::new(vec![
        // Pass 1: Categorizer mistakenly links event to ws_1.
        FakeInference::value(json!({
            "verdicts": [{
                "event": "e1",
                "action": "link",
                "workstream_ids": [ws_1.as_str()],
                "proposal_key": null,
                "proposal_title": null,
                "proposal_goal": null,
                "proposal_priority": null,
                "proposal_folders": [],
                "why": "Initial guess: billing issue."
            }]
        })),
        // Pass 2: after Lead unlink with reason, Categorizer routes cleanly to ws_2.
        FakeInference::value(json!({
            "verdicts": [{
                "event": "e1",
                "action": "link",
                "workstream_ids": [ws_2.as_str()],
                "proposal_key": null,
                "proposal_title": null,
                "proposal_goal": null,
                "proposal_priority": null,
                "proposal_folders": [],
                "why": "Re-routed to Auth Token Expiry per Lead unlink note."
            }]
        })),
    ]));

    let timing = CollectorTiming {
        debounce: Duration::from_millis(10),
        cooldown: Duration::from_millis(10),
        fast_lane_cooldown: Some(Duration::from_millis(10)),
    };
    let (_timing_tx, timing_rx) = tokio::sync::watch::channel(timing);
    let intake = Arc::new(Intake::start_with_timing(
        IntakeParts {
            store: cs.clone(),
            inference: fake.clone(),
            categorizer: CategorizerConfig::new(tmp.path().to_path_buf()),
            wall: Arc::new(SystemWall::new(jiff::tz::TimeZone::UTC)),
        },
        Some(timing_rx),
    ));

    let wait_cursor = |handle: StoreHandle, target: i64| async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let cur = handle.call(|s| s.intake_cursor()).await.unwrap();
            if cur == Some(target) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for intake cursor {target}, currently {cur:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };

    let ev: Event = serde_json::from_value(json!({
        "id": "slack:msg:C1:1734259000.000777",
        "kind": "message.channel",
        "occurred_at": now.to_string(),
        "scope": "channel:C1",
        "subject": "slack:thread:C1:jwt-401",
        "text": "Users are hitting 401 token expired errors on checkout."
    }))
    .unwrap();
    let ev_id = ev.id.clone();

    let through1 = {
        let slack_c = slack.clone();
        handle
            .call(move |s| {
                let receipt = s.ingest_events_with_changes(&slack_c, &[PerItem::Valid(ev)], now)?;
                Ok(receipt.through.unwrap())
            })
            .await
            .unwrap()
    };
    intake.stored(through1);
    wait_cursor(handle.clone(), through1).await;

    let wake1 = tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wake1, LeadWake::Events(ws_1.clone()));

    // Lead proposes unlinking the event from ws_1 with a clear reason, and the person accepts.
    let unlink_reason = "Checkout 401 is an auth JWT expiry issue, not PAY-42 refund rounding.";
    let bumped_seq = {
        let ws1_c = ws_1.clone();
        let slack_c = slack.clone();
        let ev_id_c = ev_id.clone();
        let reason_c = unlink_reason.to_owned();
        handle
            .call(move |s| {
                let (prop_id, _) = s
                    .propose_suggestion(
                        Some(&ws1_c),
                        &Suggestion::WorkstreamUnlinkEvents {
                            events: vec![UnlinkEvent {
                                bridge: slack_c,
                                event_id: ev_id_c.clone(),
                                label: None,
                                occurred_at: None,
                            }],
                            reason: reason_c,
                        },
                        ProposalOrigin::Proactive,
                        None,
                        None,
                        now + jiff::SignedDuration::from_secs(10),
                    )
                    .unwrap();
                let (_brief, out) = s
                    .accept_suggestion(
                        &AcceptSuggestion { id: prop_id },
                        now + jiff::SignedDuration::from_secs(20),
                    )
                    .unwrap();
                // Immediately after accept (before Categorizer re-runs), event is Pending with reason.
                let page = s.list_events(&ListEvents::default()).unwrap();
                let row = page
                    .items
                    .iter()
                    .find(|r| r.event.event.id == ev_id_c)
                    .unwrap();
                assert_eq!(row.status, EventCatStatus::Pending);
                assert!(
                    row.why
                        .as_deref()
                        .is_some_and(|w| w.contains("PAY-42 Refunds") && w.contains("JWT expiry"))
                );
                Ok(out
                    .intake_through
                    .expect("unlink must return intake_through"))
            })
            .await
            .unwrap()
    };
    assert!(bumped_seq > through1);

    // Wake intake just as Executor::carry_at does and wait for Pass 2 to complete.
    intake.stored(bumped_seq);
    wait_cursor(handle.clone(), bumped_seq).await;

    let wake2 = tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wake2, LeadWake::Events(ws_2.clone()));

    // Verify Pass 2 prompt carried structured unlinked_from feedback inside <<<DATA>>>.
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 2);
    let (_, after_open) = reqs[1].0.prompt.split_once("<<<DATA ").unwrap();
    let (_, after_header) = after_open.split_once(">>>\n").unwrap();
    let (json_body, _) = after_header.split_once("\n<<<END DATA ").unwrap();
    let payload: serde_json::Value = serde_json::from_str(json_body).unwrap();
    let unlinked = payload["events"][0]["unlinked_from"].as_array().unwrap();
    assert_eq!(unlinked.len(), 1);
    assert_eq!(unlinked[0]["workstream_id"], ws_1.as_str());
    assert_eq!(unlinked[0]["workstream_title"], "PAY-42 Refunds");
    assert_eq!(unlinked[0]["reason"], unlink_reason);

    // Event is now Linked to ws_2 (not ws_1) with Categorizer's updated why.
    let ev_id_c = ev_id.clone();
    let ws2_c = ws_2.clone();
    handle
        .call(move |s| {
            let page = s.list_events(&ListEvents::default()).unwrap();
            let row = page
                .items
                .iter()
                .find(|r| r.event.event.id == ev_id_c)
                .unwrap();
            match &row.status {
                EventCatStatus::Linked { workstreams } => {
                    assert_eq!(workstreams.len(), 1);
                    assert_eq!(workstreams[0].id, ws2_c);
                }
                other => panic!("expected Linked to ws_2, got {other:?}"),
            }
            assert!(
                row.why
                    .as_deref()
                    .is_some_and(|w| w.contains("Auth Token Expiry"))
            );
            Ok(())
        })
        .await
        .unwrap();

    intake.close().await;
    drop(cs);
    drop(handle);
    thread.join();
}
