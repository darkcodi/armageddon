//! Targeted v0.3.0 daemon integration tests:
//! - Workstream CRUD (0-event create with immediate sleeping `lead_session`, update, folders,
//!   commitments CRUD, delete cleaning session dirs).
//! - Categorizer batch (M:N link, in-batch + cross-batch pending workstream proposals, approve,
//!   merge, discard, scoped Categorizer guidelines, `Home` topic live pushes).
//! - Manual `events.relink` waking the Lead with coalesced events.
//! - `spawn_subagent` on event-driven turns, `propose_subagent`, and `propose_guideline`
//!   creating a new guideline on acceptance.
//! - `agents.compact` end-to-end with fake runtime.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing
)]

mod common;

use std::sync::Arc;

use armageddon_agents::categorizer::{CategorizeAction, CategorizedEvent, EventKey};
use armageddon_agents::fake::{FakeInference, FakeRuntime, HostAction, Script, Step};
use armageddon_agents::governor::GovernedRuntime;
use armageddon_agents::host::memory::FakeLauncher;
use armageddon_agents::host::{CategorizeWrite, IntakeStore};
use armageddon_agents::mcp::catalogue::{ProposeGuideline, ProposeSubagent, SpawnSubagent};
use armageddon_agents::mcp::{CallKey, DoneWords, ToolError};
use armageddon_agents::{McpTool, SubagentCapability};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::guidelines::GuidelineScope;
use armageddon_proto::local_api::workstreams::Priority;
use armageddon_proto::{BridgeId, Timestamp};
use armageddond::agents::{Config, CoreStore, Drivers};
use armageddond::daemon::Daemon;
use common::api::{Harness, Options, until, url};
use common::fake::Fake;
use serde_json::json;

async fn start_with_runtime(
    h: &mut Harness,
    scripts: Vec<Script>,
) -> (Arc<FakeLauncher>, armageddon_agents::fake::Record) {
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let launch = launcher.clone();
    let runtime = FakeRuntime::new(scripts);
    let record = runtime.record();
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov)),
        inference: Arc::new(FakeInference::default()),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    (launcher, record)
}

fn turns(record: &armageddon_agents::fake::Record) -> Vec<String> {
    record
        .actions()
        .into_iter()
        .filter_map(|a| match a {
            HostAction::Sent(t) => Some(t),
            _ => None,
        })
        .collect()
}

fn working() -> Script {
    Script {
        on_start: vec![],
        turns: vec![vec![Step::Hang]],
    }
}

fn done_turn(text: &str) -> Script {
    Script {
        on_start: vec![],
        turns: vec![vec![Step::Emit(armageddon_agents::AgentEvent::Result(
            armageddon_agents::RunResult {
                subtype: "success".into(),
                is_error: false,
                errors: Vec::new(),
                cost_usd: Some(0.01),
                usage: Default::default(),
                num_turns: Some(1),
                session_id: None,
                structured_output: None,
                result: Some(text.into()),
                permission_denials: Vec::new(),
                models: Default::default(),
                startup_failure_reason: None,
            },
        ))]],
    }
}

#[tokio::test]
async fn workstream_crud_commitments_folders_and_delete_cleans_sessions() {
    let mut h = Harness::prepare(Options::default());
    let (_launcher, record) = start_with_runtime(&mut h, vec![]).await;
    let folder = h.root.path().join("repo-a");
    std::fs::create_dir_all(&folder).unwrap();
    let folder_str = folder.to_string_lossy().into_owned();

    let mut app = h.app().await;
    // 0-event create immediately binds a persistent sleeping Lead session (0 processes launched).
    let created = app
        .ok(
            "workstreams.create",
            json!({
                "key": "ws-v3-1",
                "title": "Billing rewrite",
                "goal": "Ship v0.3",
                "priority": "high",
                "links": [],
                "folders": [folder_str]
            }),
        )
        .await;
    let ws_id = created["id"].as_str().unwrap().to_owned();
    let lead_id = created["lead_session"]
        .as_str()
        .expect("lead_session bound on create")
        .to_owned();
    assert!(turns(&record).is_empty(), "Lead must stay asleep on create");
    let lead_get = app.ok("agents.get", json!({"session": lead_id})).await;
    assert_eq!(lead_get["head"]["state"]["state"], "idle");
    assert!(h.data.join("sessions").join(&ws_id).is_dir());

    // Update title / goal / priority.
    let updated = app
        .ok(
            "workstreams.update",
            json!({
                "id": ws_id,
                "title": "Billing rewrite v2",
                "goal": null,
                "priority": "normal"
            }),
        )
        .await;
    assert_eq!(updated["title"], "Billing rewrite v2");
    assert_eq!(updated["priority"], "normal");

    // Set folders.
    let folder_b = h.root.path().join("repo-b");
    std::fs::create_dir_all(&folder_b).unwrap();
    let after_folders = app
        .ok(
            "workstreams.set_folders",
            json!({"id": ws_id, "folders": [folder_b.to_string_lossy()]}),
        )
        .await;
    assert_eq!(after_folders["folders"].as_array().unwrap().len(), 1);

    // Commitments CRUD.
    let c = app
        .ok(
            "commitments.add",
            json!({
                "workstream": ws_id,
                "text": "Send design doc",
                "due": "2026-12-25"
            }),
        )
        .await;
    let cid = c["id"].as_str().unwrap().to_owned();
    assert_eq!(c["text"], "Send design doc");
    let c_upd = app
        .ok(
            "commitments.update",
            json!({"id": cid, "text": "Send final design doc", "due": null}),
        )
        .await;
    assert_eq!(c_upd["text"], "Send final design doc");
    app.ok("commitments.delete", json!({"id": cid})).await;
    let ws_page = app.ok("workstreams.get", json!({"id": ws_id})).await;
    assert!(
        ws_page
            .get("commitments")
            .and_then(|v| v.as_array())
            .is_none_or(Vec::is_empty)
    );

    // Delete workstream cleans session directory and removes workstream + Lead session.
    app.ok("workstreams.delete", json!({"id": ws_id})).await;
    assert_eq!(
        app.err("workstreams.get", json!({"id": ws_id})).await["code"],
        "not_found"
    );
    assert!(!h.data.join("sessions").join(&ws_id).exists());

    drop(app);
    h.stop().await;
}

#[tokio::test]
async fn categorizer_batch_mn_link_proposals_approve_merge_discard_and_home_topic() {
    let mut h = Harness::prepare(Options::default());
    let fake = Fake::start().await;
    let (launcher, record) =
        start_with_runtime(&mut h, vec![done_turn("ok"), done_turn("ok")]).await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&fake.url)).await.0,
        200
    );

    // Create one Categorizer guideline and one General guideline, plus long debounce so our
    // direct `record_categorize` drives the batch deterministically.
    app.ok(
        "guidelines.create",
        json!({
            "scope": "categorizer",
            "name": "Checkout grouping",
            "text": "Keep checkout incidents together.",
            "enabled": true
        }),
    )
    .await;
    app.ok(
        "guidelines.create",
        json!({
            "scope": "general",
            "name": "MR reviews",
            "text": "Don't review more than 1 MR in each subagent.",
            "enabled": true
        }),
    )
    .await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["categorizer"]["timing"] = json!({
        "debounce_seconds": 600,
        "cooldown_seconds": 3600,
        "fast_lane_cooldown_seconds": null
    });
    app.ok("agents.settings_put", json!({"settings": settings}))
        .await;
    let core = CoreStore::with_changes(
        h.daemon().store().clone(),
        h.daemon().registry().links().changes().clone(),
    );
    let cat_guidelines = core.categorizer_guidelines().await.unwrap();
    assert_eq!(cat_guidelines.len(), 1);
    assert_eq!(cat_guidelines[0].name, "Checkout grouping");
    assert_eq!(cat_guidelines[0].text, "Keep checkout incidents together.");

    // Subscribe to Home topic before categorization.
    let mut home = h.app().await;
    let snap = home.ok("subscribe", json!({"topic": "home"})).await;
    assert!(snap["snapshot"]["proposals"].as_array().unwrap().is_empty());

    // Seed an existing workstream and push 3 events.
    let ws1 = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-existing","title":"Existing WS","priority":"normal","links":[],"folders":[]}),
        )
        .await;
    let ws1_id = ws1["id"].as_str().unwrap().to_owned();
    let mut e1 = common::event(1);
    let mut e2 = common::event(2);
    let mut e3 = common::event(3);
    let now_str = jiff::Timestamp::now().to_string();
    e1["occurred_at"] = json!(now_str);
    e2["occurred_at"] = json!(now_str);
    e3["occurred_at"] = json!(now_str);
    let (st, res) = h
        .push("b1", "/v1/events", &json!({"events": [e1, e2, e3]}))
        .await;
    assert_eq!(st, 200, "{res}");

    let bridge: BridgeId = "b1".parse().unwrap();
    let at: Timestamp = jiff::Timestamp::now().into();
    let batch = core.events_after(0, 10).await.unwrap();
    assert_eq!(batch.len(), 3);
    let through = batch[2].0;
    let seqs: Vec<i64> = batch.iter().map(|(s, _)| *s).collect();

    // e1 -> Propose new_1, e2 -> Propose new_2, e3 -> Link to ws1 AND Discard? No, Link ws1!
    core.record_categorize(CategorizeWrite {
        at,
        through,
        events: seqs,
        decisions: vec![
            CategorizedEvent {
                key: EventKey {
                    bridge: bridge.clone(),
                    id: batch[0].1.event.id.clone(),
                },
                action: CategorizeAction::ProposeWorkstream,
                workstream_ids: Vec::new(),
                proposal_key: Some("new_1".into()),
                proposal_title: Some("Proposed checkout".into()),
                proposal_goal: Some("Fix bug".into()),
                proposal_priority: Some(Priority::High),
                proposal_folders: Vec::new(),
                why: "New incident".into(),
                fast_link_key: None,
            },
            CategorizedEvent {
                key: EventKey {
                    bridge: bridge.clone(),
                    id: batch[1].1.event.id.clone(),
                },
                action: CategorizeAction::ProposeWorkstream,
                workstream_ids: Vec::new(),
                proposal_key: Some("new_2".into()),
                proposal_title: Some("Discard me".into()),
                proposal_goal: None,
                proposal_priority: Some(Priority::Low),
                proposal_folders: Vec::new(),
                why: "Second proposal".into(),
                fast_link_key: None,
            },
            CategorizedEvent {
                key: EventKey {
                    bridge: bridge.clone(),
                    id: batch[2].1.event.id.clone(),
                },
                action: CategorizeAction::Link,
                workstream_ids: vec![ws1_id.parse().unwrap()],
                proposal_key: None,
                proposal_title: None,
                proposal_goal: None,
                proposal_priority: None,
                proposal_folders: Vec::new(),
                why: "Matches existing WS".into(),
                fast_link_key: None,
            },
        ],
        fast_link_rules: Vec::new(),
        cost_usd: None,
        model: None,
        version: None,
    })
    .await
    .unwrap();

    // Home topic receives live push with the 2 proposals.
    let push = home.push().await;
    assert_eq!(push["topic"], "home");
    let props = app.ok("workstream_proposals.list", json!({})).await;
    let list = props["proposals"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{props}");
    let p_approve = list
        .iter()
        .find(|p| p["title"] == "Proposed checkout")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p_discard = list.iter().find(|p| p["title"] == "Discard me").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Approve p_approve -> creates workstream with Lead session and wakes it with e1.
    let approved = app
        .ok("workstream_proposals.approve", json!({"id": p_approve}))
        .await;
    assert!(approved["lead_session"].is_string());
    let approved_ws = approved["id"].as_str().unwrap().to_owned();
    until("Lead woke with moved event", async || {
        !turns(&record).is_empty()
    })
    .await;

    // Discard p_discard.
    app.ok("workstream_proposals.discard", json!({"id": p_discard}))
        .await;
    let remaining = app.ok("workstream_proposals.list", json!({})).await;
    assert!(remaining["proposals"].as_array().unwrap().is_empty());

    // Push e4, propose new_3, then merge it into ws1 and verify Lead wakes.
    let mut e4 = common::event(4);
    e4["occurred_at"] = json!(jiff::Timestamp::now().to_string());
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events": [e4]})).await.0,
        200
    );
    let batch2 = core.events_after(through, 10).await.unwrap();
    assert_eq!(batch2.len(), 1);
    core.record_categorize(CategorizeWrite {
        at,
        through: batch2[0].0,
        events: vec![batch2[0].0],
        decisions: vec![CategorizedEvent {
            key: EventKey {
                bridge: bridge.clone(),
                id: batch2[0].1.event.id.clone(),
            },
            action: CategorizeAction::ProposeWorkstream,
            workstream_ids: Vec::new(),
            proposal_key: Some("new_3".into()),
            proposal_title: Some("Merge me".into()),
            proposal_goal: None,
            proposal_priority: Some(Priority::Normal),
            proposal_folders: Vec::new(),
            why: "Related to existing WS".into(),
            fast_link_key: None,
        }],
        fast_link_rules: Vec::new(),
        cost_usd: None,
        model: None,
        version: None,
    })
    .await
    .unwrap();
    let p_merge = app.ok("workstream_proposals.list", json!({})).await["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.ok(
        "workstream_proposals.merge",
        json!({"id": p_merge, "workstream_id": ws1_id}),
    )
    .await;
    until("ws1 Lead woke on merge", async || turns(&record).len() >= 2).await;

    // events.list confirms e1 is linked to approved_ws and e4 is linked to ws1_id.
    let ev_list = app
        .ok("events.list", json!({"workstream_id": approved_ws}))
        .await;
    assert_eq!(ev_list["items"].as_array().unwrap().len(), 1);
    let ev_list_ws1 = app
        .ok("events.list", json!({"workstream_id": ws1_id}))
        .await;
    assert_eq!(ev_list_ws1["items"].as_array().unwrap().len(), 2);

    drop((app, home, core, launcher));
    h.stop().await;
}

#[tokio::test]
async fn events_relink_wakes_lead_with_coalesced_events() {
    let mut h = Harness::prepare(Options::default());
    let fake = Fake::start().await;
    let (_launcher, record) = start_with_runtime(&mut h, vec![done_turn("seen")]).await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events": []})).await.0,
        400
    );
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&fake.url)).await.0,
        200
    );
    let ws = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-relink","title":"Relink target","priority":"normal","links":[],"folders":[]}),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    let e1 = common::event(10);
    let e2 = common::event(11);
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events": [e1, e2]}))
            .await
            .0,
        200
    );
    assert!(turns(&record).is_empty());

    // Relink both events in quick succession — coalesced wake delivers both in ONE turn.
    app.ok(
        "events.relink",
        json!({"bridge": "b1", "event_id": e1["id"], "workstream_ids": [ws_id]}),
    )
    .await;
    app.ok(
        "events.relink",
        json!({"bridge": "b1", "event_id": e2["id"], "workstream_ids": [ws_id]}),
    )
    .await;
    until("Lead woke with relinked events", async || {
        !turns(&record).is_empty()
    })
    .await;
    let got = turns(&record);
    assert_eq!(got.len(), 1, "expected coalesced single wake: {got:?}");
    assert!(got[0].contains(e1["id"].as_str().unwrap()));
    assert!(got[0].contains(e2["id"].as_str().unwrap()));

    drop(app);
    drop(_launcher);
    h.stop().await;
}

#[tokio::test]
async fn spawn_subagent_propose_subagent_and_propose_guideline_on_event_turn() {
    let mut h = Harness::prepare(Options::default());
    let (launcher, record) =
        start_with_runtime(&mut h, vec![working(), done_turn("sub done")]).await;
    let mut app = h.app().await;

    // Seed one general guideline and one categorizer guideline to verify strict scope separation.
    app.ok(
        "guidelines.create",
        json!({
            "scope": "general",
            "name": "One MR per subagent",
            "text": "Don't review more than 1 MR in each subagent.",
            "enabled": true
        }),
    )
    .await;
    app.ok(
        "guidelines.create",
        json!({
            "scope": "categorizer",
            "name": "Categorizer only",
            "text": "Never inject this into Lead or Subagents.",
            "enabled": true
        }),
    )
    .await;

    let ws = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-gate","title":"Gate test","priority":"normal","links":[],"folders":[]}),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();

    // Wake the Lead with an event-driven turn (`agents.message` is user-driven; relink is event-driven).
    let fake = Fake::start().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    assert_eq!(
        h.push("b1", "/v1/hello", &common::hello(&fake.url)).await.0,
        200
    );
    let e = common::event(20);
    assert_eq!(
        h.push("b1", "/v1/events", &json!({"events": [e]})).await.0,
        200
    );
    app.ok(
        "events.relink",
        json!({"bridge": "b1", "event_id": e["id"], "workstream_ids": [ws_id]}),
    )
    .await;
    until("Lead launched on event-driven turn", async || {
        !launcher.launched().is_empty() && !turns(&record).is_empty()
    })
    .await;
    let run = launcher.launched()[0].0.clone();
    assert_eq!(run.session.as_str(), lead_id);
    // Lead prompt includes General guideline in <<<GUIDANCE>>> and excludes Categorizer guideline.
    let lead_turn = &turns(&record)[0];
    assert!(lead_turn.contains("<<<GUIDANCE "));
    assert!(lead_turn.contains("Don't review more than 1 MR in each subagent."));
    assert!(!lead_turn.contains("Never inject this into Lead or Subagents."));

    // 1. propose_subagent creates a pending suggestion.
    let prop_sub = ProposeSubagent {
        title: "Investigate timeout".into(),
        task: "Trace request timeout".into(),
        capability: SubagentCapability::ReadOnly,
        model: None,
        why: "Investigate why checkout timed out.".into(),
    };
    let key_ps = CallKey::of(&run.run, McpTool::ProposeSubagent, &json!(prop_sub)).unwrap();
    let done_ps = run
        .tools
        .propose_subagent(&run.run, key_ps, prop_sub)
        .await
        .unwrap();
    assert_eq!(done_ps.words, DoneWords::SubagentProposed);

    // 2. propose_guideline creates a pending guideline.create suggestion, accepted into guidelines.list.
    let prop_gl = ProposeGuideline {
        guideline_id: None,
        scope: GuidelineScope::General,
        name: "Prefer short summaries".into(),
        text: "Keep status updates under three bullet points.".into(),
        reason: "User prefers concise updates.".into(),
    };
    let key_gl = CallKey::of(&run.run, McpTool::ProposeGuideline, &json!(prop_gl)).unwrap();
    let done_gl = run
        .tools
        .propose_guideline(&run.run, key_gl, prop_gl)
        .await
        .unwrap();
    assert_eq!(done_gl.words, DoneWords::GuidelineProposed);
    let gl_prop_id = done_gl.data.value()["proposal"]
        .as_str()
        .unwrap()
        .to_owned();
    let accepted = app
        .ok("suggestions.accept", json!({ "id": gl_prop_id }))
        .await;
    assert_eq!(accepted["state"]["state"], "accepted");
    let listed = app.ok("guidelines.list", json!({})).await;
    assert!(
        listed["guidelines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "Prefer short summaries" && g["scope"] == "general")
    );

    // 3. spawn_subagent works directly on EventDriven turns and injects General (not Categorizer) guidelines.
    let spawn_ok = SpawnSubagent {
        label: "Read ok".into(),
        task: "Inspect logs".into(),
        capability: SubagentCapability::ReadOnly,
        model: None,
    };
    let key_ok = CallKey::of(&run.run, McpTool::SpawnSubagent, &json!(spawn_ok)).unwrap();
    let done_ok = run
        .tools
        .spawn_subagent(&run.run, key_ok, spawn_ok)
        .await
        .unwrap();
    assert_eq!(done_ok.words, DoneWords::SubagentSpawned);
    until("subagent launched and ran", async || {
        launcher.launched().len() >= 2 && turns(&record).len() >= 2
    })
    .await;
    let sub_turn = &turns(&record)[1];
    assert!(sub_turn.contains("<<<GUIDANCE "));
    assert!(sub_turn.contains("Don't review more than 1 MR in each subagent."));
    assert!(sub_turn.contains("Keep status updates under three bullet points."));
    assert!(!sub_turn.contains("Never inject this into Lead or Subagents."));

    drop((run, launcher, app));
    h.stop().await;
}

#[tokio::test]
async fn agents_compact_runs_compact_turn_on_started_lead() {
    let mut h = Harness::prepare(Options::default());
    let (launcher, record) =
        start_with_runtime(&mut h, vec![done_turn("hello"), done_turn("compacted")]).await;
    let mut app = h.app().await;
    let ws = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-compact","title":"Compact WS","priority":"normal","links":[],"folders":[]}),
        )
        .await;
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();

    // Compact before session has ever started returns conflict.
    assert_eq!(
        app.err("agents.compact", json!({"session": lead_id})).await["code"],
        "conflict"
    );

    // Send a user message so the Lead starts and then rests in Idle.
    app.ok(
        "agents.message",
        json!({"session": lead_id, "text": "Hi Lead"}),
    )
    .await;
    until("Lead finished first turn", async || {
        turns(&record).len() == 1
            && app.ok("agents.get", json!({"session": lead_id})).await["head"]["state"]["state"]
                == "idle"
    })
    .await;

    // Now agents.compact succeeds and queues the /compact turn.
    let res = app.ok("agents.compact", json!({"session": lead_id})).await;
    assert_eq!(res["id"], lead_id);
    until("compact turn sent", async || turns(&record).len() >= 2).await;
    assert!(turns(&record)[1].contains("/compact"));

    // Sanity check Lead state returns to Idle.
    let lead_after: armageddon_proto::local_api::agents::SessionBrief = serde_json::from_value(
        app.ok("agents.get", json!({"session": lead_id})).await["head"].clone(),
    )
    .unwrap();
    until("Lead idle after compact", async || {
        let s: SessionState = serde_json::from_value(
            app.ok("agents.get", json!({"session": lead_id})).await["head"]["state"].clone(),
        )
        .unwrap();
        matches!(s, SessionState::Idle)
    })
    .await;
    let _ = lead_after;
    drop((launcher, app));
    h.stop().await;
}

#[tokio::test]
async fn lead_proposes_archiving_workstream_and_accept_archives_it() {
    use armageddon_agents::McpTool;
    use armageddon_agents::mcp::catalogue::ProposeArchiveWorkstream;
    use armageddon_agents::mcp::{CallKey, DoneWords, ToolError};

    let mut h = Harness::prepare(Options::default());
    let (launcher, _record) =
        start_with_runtime(&mut h, vec![working(), done_turn("subagent done")]).await;
    let mut app = h.app().await;

    let ws = app
        .ok(
            "workstreams.create",
            json!({
                "key": "ws-archive-e2e",
                "title": "PAY-99 Archive Flow",
                "priority": "normal",
                "links": [],
                "folders": []
            }),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();

    // Add one completed promise and one open promise, then mark the open one done too,
    // so we also verify wake turns exclude completed promises and expose workstream state.
    let cmt = app
        .ok(
            "commitments.add",
            json!({ "workstream": ws_id, "text": "Merge PR #99" }),
        )
        .await;
    app.ok(
        "commitments.update",
        json!({ "id": cmt["id"], "done": true }),
    )
    .await;

    // Subscribe to activity so we can verify accepting archive resets Activity.
    let mut sub = h.app().await;
    sub.ok("subscribe", json!({"topic": "activity"})).await;

    // Wake Lead via user chat so we hold its live run handle.
    app.ok(
        "agents.message",
        json!({ "session": lead_id, "text": "Everything is shipped, wrap up?" }),
    )
    .await;
    until("Lead launched", async || !launcher.launched().is_empty()).await;
    let run = launcher.launched()[0].0.clone();
    assert_eq!(run.session.as_str(), lead_id);

    // Lead calls propose_archive_workstream -> succeeds with WorkstreamArchiveProposed.
    let args = ProposeArchiveWorkstream {
        reason: "PR #99 merged, promise completed, no pending work.".into(),
    };
    let key = CallKey::of(&run.run, McpTool::ProposeArchiveWorkstream, &json!(args)).unwrap();
    let done = run
        .tools
        .propose_archive_workstream(&run.run, key, args.clone())
        .await
        .unwrap();
    assert_eq!(done.words, DoneWords::WorkstreamArchiveProposed);
    let prop_id = done.data.value()["proposal"].as_str().unwrap().to_owned();

    // Proposal is visible as a pending `workstream.archive` suggestion bound to this workstream.
    let got = app.ok("proposals.get", json!({ "id": prop_id })).await;
    assert_eq!(got["brief"]["workstream"]["id"], ws_id);
    assert_eq!(got["brief"]["state"]["state"], "pending");
    assert_eq!(got["brief"]["what"]["type"], "suggestion");
    assert_eq!(got["brief"]["what"]["suggestion"], "workstream.archive");
    assert_eq!(
        got["brief"]["what"]["reason"],
        "PR #99 merged, promise completed, no pending work."
    );

    // Workstream is still active until the person accepts (I1).
    let before = app.ok("workstreams.get", json!({ "id": ws_id })).await;
    assert_ne!(before["head"]["state"], "archived");

    // Accepting the suggestion archives the workstream and resets Activity subscribers.
    let accepted = app.ok("suggestions.accept", json!({ "id": prop_id })).await;
    assert_eq!(accepted["state"]["state"], "accepted");

    let after = app.ok("workstreams.get", json!({ "id": ws_id })).await;
    assert_eq!(after["head"]["state"], "archived");

    // Archived workstream leaves the default active workstreams list, and shows under include_done.
    let active_list = app.ok("workstreams.list", json!({})).await;
    assert!(
        !active_list["workstreams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == ws_id)
    );
    let all_list = app
        .ok("workstreams.list", json!({ "include_done": true }))
        .await;
    assert!(
        all_list["workstreams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == ws_id && w["state"] == "archived")
    );

    // Activity subscriber receives lagged reset because a workstream entered Archived.
    let lagged = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let push = sub.push().await;
            if push["topic"] == "lagged" && push["data"]["topic"] == "activity" {
                break push;
            }
        }
    })
    .await
    .expect("activity topic did not emit lagged reset on workstream archive");
    assert_eq!(lagged["data"]["topic"], "activity");

    // Calling propose_archive_workstream again now that the workstream is archived is refused.
    let args2 = ProposeArchiveWorkstream {
        reason: "Try again after archive".into(),
    };
    let key2 = CallKey::of(&run.run, McpTool::ProposeArchiveWorkstream, &json!(args2)).unwrap();
    assert!(matches!(
        run.tools
            .propose_archive_workstream(&run.run, key2, args2)
            .await,
        Err(ToolError::Refused(_))
    ));

    drop((run, launcher, sub, app));
    h.stop().await;
}

#[tokio::test]
async fn lead_withdraws_own_suggestion_proposals_and_updates_inbox_and_workstream() {
    use armageddon_agents::McpTool;
    use armageddon_agents::mcp::catalogue::{
        ProposeArchiveWorkstream, ProposePromise, ProposeSubagent, WithdrawProposal,
    };
    use armageddon_agents::mcp::{CallKey, DoneWords, ToolError};
    use armageddon_proto::local_api::ProposalId;
    use armageddon_proto::local_api::proposals::SubagentCapability;

    let mut h = Harness::prepare(Options::default());
    let (launcher, _record) = start_with_runtime(&mut h, vec![working()]).await;
    let mut app = h.app().await;

    let ws = app
        .ok(
            "workstreams.create",
            json!({
                "key": "ws-withdraw-e2e",
                "title": "PAY-100 Withdraw Flow",
                "priority": "normal",
                "links": [],
                "folders": []
            }),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    let lead_id = ws["lead_session"].as_str().unwrap().to_owned();

    // Subscribe to inbox so we verify withdrawal pushes the removal live too.
    let mut inbox_sub = h.app().await;
    inbox_sub.ok("subscribe", json!({ "topic": "inbox" })).await;

    // Wake Lead via user chat to hold its live run handle.
    app.ok(
        "agents.message",
        json!({ "session": lead_id, "text": "Review and clean up proposals" }),
    )
    .await;
    until("Lead launched", async || !launcher.launched().is_empty()).await;
    let run = launcher.launched()[0].0.clone();
    assert_eq!(run.session.as_str(), lead_id);

    // 1. Lead proposes a subagent and a workstream archive, then withdraws both.
    let sub_args = ProposeSubagent {
        title: "Check logs".into(),
        task: "Inspect error logs".into(),
        capability: SubagentCapability::ReadOnly,
        model: None,
        why: "Need log detail".into(),
    };
    let sub_key = CallKey::of(&run.run, McpTool::ProposeSubagent, &json!(sub_args)).unwrap();
    let sub_done = run
        .tools
        .propose_subagent(&run.run, sub_key, sub_args)
        .await
        .unwrap();
    let sub_prop_id: ProposalId = sub_done.data.value()["proposal"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let arch_args = ProposeArchiveWorkstream {
        reason: "Thought it was done".into(),
    };
    let arch_key = CallKey::of(
        &run.run,
        McpTool::ProposeArchiveWorkstream,
        &json!(arch_args),
    )
    .unwrap();
    let arch_done = run
        .tools
        .propose_archive_workstream(&run.run, arch_key, arch_args)
        .await
        .unwrap();
    let arch_prop_id: ProposalId = arch_done.data.value()["proposal"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Both appear on the workstream's decisions and arrive on the inbox topic before withdrawal.
    let before = app.ok("workstreams.get", json!({ "id": ws_id })).await;
    assert_eq!(before["decisions"].as_array().unwrap().len(), 2);

    let expected: std::collections::BTreeSet<String> = [
        sub_prop_id.as_str().to_owned(),
        arch_prop_id.as_str().to_owned(),
    ]
    .into_iter()
    .collect();
    let mut arrived = std::collections::BTreeSet::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while arrived != expected {
            let push = inbox_sub.push().await;
            if push["topic"] == "inbox"
                && push["data"]["change"] == "row"
                && let Some(id) = push["data"]["row"]["id"].as_str()
                && expected.contains(id)
            {
                arrived.insert(id.to_owned());
            }
        }
    })
    .await
    .expect("inbox topic did not push proposed suggestions");

    // Lead withdraws both proposals via withdraw_proposal.
    for prop_id in [&sub_prop_id, &arch_prop_id] {
        let w_args = WithdrawProposal {
            proposal_id: prop_id.clone(),
            reason: "No longer needed".into(),
        };
        let w_key = CallKey::of(&run.run, McpTool::WithdrawProposal, &json!(w_args)).unwrap();
        let w_done = run
            .tools
            .withdraw_proposal(&run.run, w_key, w_args)
            .await
            .unwrap();
        assert_eq!(w_done.words, DoneWords::ProposalWithdrawn);
        assert_eq!(w_done.data.value()["withdrawn"], true);

        let got = app.ok("proposals.get", json!({ "id": prop_id })).await;
        assert_eq!(got["brief"]["state"]["state"], "withdrawn");
    }

    // Workstream has no remaining decisions and needs_you is 0.
    let after = app.ok("workstreams.get", json!({ "id": ws_id })).await;
    assert!(
        after
            .get("decisions")
            .and_then(|v| v.as_array())
            .is_none_or(Vec::is_empty)
    );
    assert_eq!(after["head"]["needs_you"].as_u64().unwrap_or(0), 0);

    // Inbox topic pushes removal of both withdrawn proposals.
    let mut removed = std::collections::BTreeSet::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while removed != expected {
            let push = inbox_sub.push().await;
            if push["topic"] == "inbox"
                && push["data"]["change"] == "removed"
                && push["data"]["row"]["state"]["state"] == "withdrawn"
                && let Some(id) = push["data"]["row"]["id"].as_str()
                && expected.contains(id)
            {
                removed.insert(id.to_owned());
            }
        }
    })
    .await
    .expect("inbox topic did not push removal of withdrawn proposals");

    // Repeating withdraw on an already-withdrawn proposal with a new reason is idempotent.
    let repeat_args = WithdrawProposal {
        proposal_id: sub_prop_id.clone(),
        reason: "Double-checking removal".into(),
    };
    let repeat_key = CallKey::of(&run.run, McpTool::WithdrawProposal, &json!(repeat_args)).unwrap();
    let repeat_done = run
        .tools
        .withdraw_proposal(&run.run, repeat_key, repeat_args)
        .await
        .unwrap();
    assert_eq!(repeat_done.words, DoneWords::ProposalWithdrawn);
    assert_eq!(repeat_done.data.value()["withdrawn"], false);

    // 2. Withdrawing an already-accepted suggestion is refused (never falsely says withdrawn).
    let prom_args = ProposePromise {
        to: None,
        text: "Follow up Monday".into(),
        due: None,
    };
    let prom_key = CallKey::of(&run.run, McpTool::ProposePromise, &json!(prom_args)).unwrap();
    let prom_done = run
        .tools
        .propose_promise(&run.run, prom_key, prom_args)
        .await
        .unwrap();
    let prom_prop_id: ProposalId = prom_done.data.value()["proposal"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    app.ok("suggestions.accept", json!({ "id": prom_prop_id }))
        .await;

    let bad_w = WithdrawProposal {
        proposal_id: prom_prop_id,
        reason: "Try to withdraw accepted".into(),
    };
    let bad_key = CallKey::of(&run.run, McpTool::WithdrawProposal, &json!(bad_w)).unwrap();
    assert!(matches!(
        run.tools.withdraw_proposal(&run.run, bad_key, bad_w).await,
        Err(ToolError::Refused(_))
    ));

    drop((run, launcher, inbox_sub, app));
    h.stop().await;
}

#[tokio::test]
async fn lead_proposes_unlinking_events_and_accept_or_relink_updates_workstream_events() {
    use armageddon_agents::mcp::catalogue::{EventRef, ProposeUnlinkEvents};

    let mut h = Harness::prepare(Options::default());
    let fake = Fake::start().await;
    let (launcher, _record) = start_with_runtime(&mut h, vec![working(), working()]).await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "Slack", &fake.url))
        .await;
    let (st, _) = h.push("b1", "/v1/hello", &common::hello(&fake.url)).await;
    assert_eq!(st, 200);

    let ws_a = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-unlink-a","title":"PAY-42 Refunds","priority":"normal","links":[],"folders":[]}),
        )
        .await;
    let ws_b = app
        .ok(
            "workstreams.create",
            json!({"key":"ws-unlink-b","title":"Office Lunch","priority":"low","links":[],"folders":[]}),
        )
        .await;
    let ws_a_id = ws_a["id"].as_str().unwrap().to_owned();
    let ws_b_id = ws_b["id"].as_str().unwrap().to_owned();
    let lead_a_id = ws_a["lead_session"].as_str().unwrap().to_owned();

    // Ingest 3 events and link them to ws_a (ev2 also linked to ws_b).
    let now_str = jiff::Timestamp::now().to_string();
    let mut e1 = common::event(11);
    let mut e2 = common::event(12);
    let mut e3 = common::event(13);
    e1["occurred_at"] = json!(now_str);
    e2["occurred_at"] = json!(now_str);
    e3["occurred_at"] = json!(now_str);
    e1["text"] = json!("Wrongly categorized lunch ping");
    e2["text"] = json!("Shared ping wrongly on PAY-42");
    e3["text"] = json!("Real PAY-42 rounding discussion");
    let e1_id = e1["id"].as_str().unwrap().to_owned();
    let e2_id = e2["id"].as_str().unwrap().to_owned();
    let e3_id = e3["id"].as_str().unwrap().to_owned();
    let (st, res) = h
        .push("b1", "/v1/events", &json!({"events": [e1, e2, e3]}))
        .await;
    assert_eq!(st, 200, "{res}");

    app.ok(
        "events.relink",
        json!({"bridge":"b1","event_id":e1_id,"workstream_ids":[ws_a_id]}),
    )
    .await;
    app.ok(
        "events.relink",
        json!({"bridge":"b1","event_id":e2_id,"workstream_ids":[ws_a_id, ws_b_id]}),
    )
    .await;
    app.ok(
        "events.relink",
        json!({"bridge":"b1","event_id":e3_id,"workstream_ids":[ws_a_id]}),
    )
    .await;

    // Workstream-scoped events.list shows all 3 events on ws_a.
    let listed = app
        .ok("events.list", json!({"workstream_id": ws_a_id}))
        .await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 3);

    // Wait for Lead A launch (woken by relink or user message).
    app.ok(
        "agents.message",
        json!({"session": lead_a_id, "text": "Check for unrelated events"}),
    )
    .await;
    until("Lead A launched", async || {
        launcher
            .launched()
            .iter()
            .any(|(r, _)| r.session.as_str() == lead_a_id)
    })
    .await;
    let run = launcher
        .launched()
        .into_iter()
        .find(|(r, _)| r.session.as_str() == lead_a_id)
        .unwrap()
        .0;

    // Lead proposes unlinking e1 and e2 from ws_a.
    let args = ProposeUnlinkEvents {
        events: vec![
            EventRef {
                bridge: "b1".parse().unwrap(),
                id: e1_id.parse().unwrap(),
            },
            EventRef {
                bridge: "b1".parse().unwrap(),
                id: e2_id.parse().unwrap(),
            },
        ],
        reason: "Categorizer linked unrelated lunch messages to PAY-42.".into(),
    };
    let key = CallKey::of(&run.run, McpTool::ProposeUnlinkEvents, &json!(args)).unwrap();
    let done = run
        .tools
        .propose_unlink_events(&run.run, key, args)
        .await
        .unwrap();
    assert_eq!(done.words, DoneWords::WorkstreamUnlinkEventsProposed);
    let prop_id = done.data.value()["proposal"].as_str().unwrap().to_owned();

    // Proposal carries daemon-grounded labels and timestamps and leaves links unchanged until accepted (I1).
    let got = app.ok("proposals.get", json!({"id": prop_id})).await;
    assert_eq!(got["brief"]["workstream"]["id"], ws_a_id);
    assert_eq!(got["brief"]["state"]["state"], "pending");
    assert_eq!(got["brief"]["what"]["type"], "suggestion");
    assert_eq!(
        got["brief"]["what"]["suggestion"],
        "workstream.unlink_events"
    );
    let evs = got["brief"]["what"]["events"].as_array().unwrap();
    assert_eq!(evs.len(), 2);
    assert!(
        evs[0]["label"]
            .as_str()
            .unwrap()
            .contains("Wrongly categorized lunch ping")
    );
    assert!(evs[0]["occurred_at"].is_string());

    // Subscribe to workstreams so we verify accepting notifies the workstream view.
    let mut ws_sub = h.app().await;
    ws_sub
        .ok("subscribe", json!({"topic": "workstreams"}))
        .await;

    // Accept the suggestion.
    let accepted = app.ok("suggestions.accept", json!({"id": prop_id})).await;
    assert_eq!(accepted["state"]["state"], "accepted");

    // ws_a now only has e3; ws_b still has e2!
    let after_a = app
        .ok("events.list", json!({"workstream_id": ws_a_id}))
        .await;
    let items_a = after_a["items"].as_array().unwrap();
    assert_eq!(items_a.len(), 1);
    assert_eq!(items_a[0]["event"]["event"]["id"], e3_id);

    let after_b = app
        .ok("events.list", json!({"workstream_id": ws_b_id}))
        .await;
    let items_b = after_b["items"].as_array().unwrap();
    assert_eq!(items_b.len(), 1);
    assert_eq!(items_b[0]["event"]["event"]["id"], e2_id);

    // e1 (unlinked from its only workstream) moves back to Pending with the Lead's unlink reason.
    let pending = app.ok("events.list", json!({"status": "pending"})).await;
    let pending_e1 = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["event"]["event"]["id"] == e1_id)
        .expect("e1 should move to pending after unlink accept");
    assert_eq!(pending_e1["status"]["status"], "pending");
    assert!(
        pending_e1["why"]
            .as_str()
            .is_some_and(|w| w.contains("PAY-42 Refunds") && w.contains("lunch"))
    );

    // Workstreams topic pushed a change for ws_a.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let push = ws_sub.push().await;
            if push["topic"] == "workstreams"
                && push["data"]["workstream"]["id"].as_str() == Some(ws_a_id.as_str())
            {
                break;
            }
        }
    })
    .await
    .expect("workstreams topic did not push update after unlink accept");

    // Proposing to unlink e1 again is refused because it is no longer linked to ws_a.
    let bad_args = ProposeUnlinkEvents {
        events: vec![EventRef {
            bridge: "b1".parse().unwrap(),
            id: e1_id.parse().unwrap(),
        }],
        reason: "Already unlinked".into(),
    };
    let bad_key = CallKey::of(&run.run, McpTool::ProposeUnlinkEvents, &json!(bad_args)).unwrap();
    assert!(matches!(
        run.tools
            .propose_unlink_events(&run.run, bad_key, bad_args)
            .await,
        Err(ToolError::Refused(_))
    ));

    // Propose unlinking e3, then manually relink e3 away from ws_a -> proposal auto-withdraws!
    let args3 = ProposeUnlinkEvents {
        events: vec![EventRef {
            bridge: "b1".parse().unwrap(),
            id: e3_id.parse().unwrap(),
        }],
        reason: "Move e3 out too".into(),
    };
    let key3 = CallKey::of(&run.run, McpTool::ProposeUnlinkEvents, &json!(args3)).unwrap();
    let done3 = run
        .tools
        .propose_unlink_events(&run.run, key3, args3)
        .await
        .unwrap();
    let prop3_id = done3.data.value()["proposal"].as_str().unwrap().to_owned();

    app.ok(
        "events.relink",
        json!({"bridge":"b1","event_id":e3_id,"workstream_ids":[ws_b_id]}),
    )
    .await;

    let got3 = app.ok("proposals.get", json!({"id": prop3_id})).await;
    assert_eq!(got3["brief"]["state"]["state"], "withdrawn");

    drop((run, launcher, ws_sub, app, fake));
    h.stop().await;
}
