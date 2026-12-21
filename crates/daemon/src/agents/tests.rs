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
use crate::store::StoreThread;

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
        }],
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
