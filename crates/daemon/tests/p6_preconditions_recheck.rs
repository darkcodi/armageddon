//! Integration tests for Wave 6D:
//! 1. `link_workstream_refs` in `apply_workstream_op` & `record_replay_decisions` in `triage.replay`
//! 2. Precondition provenance verification + live `POST /v1/check` fallback + `withdraw_proposal`
//! 3. Cross-bridge `POST /v1/check` right before acting (with `ignore_receipts`, fail-closed)
//! 4. Generic `proposals.recheck` on non-reply stale proposals (max 3, never Auto)

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing
)]

mod common;

use std::sync::Arc;

use armageddon_agents::McpTool;
use armageddon_agents::SessionId as ClaudeSessionId;
use armageddon_agents::fake::{FakeInference, FakeRuntime, Gate, HostAction, Record, Script, Step};
use armageddon_agents::governor::{GovernedInference, GovernedRuntime};
use armageddon_agents::host::memory::FakeLauncher;
use armageddon_agents::host::{
    Ends, HostStore, IntakeStore, SessionRecord, SessionSetup, Turn, TurnKind,
};
use armageddon_agents::mcp::{CallKey, DoneWords, Proposes, ToolError};
use armageddon_agents::model::Role;
use armageddon_agents::triage::WorkstreamOp;
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::triage::WorkstreamDecision;
use armageddond::agents::{Config, CoreStore, Drivers};
use armageddond::daemon::Daemon;
use common::api::{Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
use serde_json::{Value, json};

fn turns(record: &Record) -> Vec<String> {
    record
        .actions()
        .into_iter()
        .filter_map(|a| {
            if let HostAction::Sent(text) = a {
                Some(text)
            } else {
                None
            }
        })
        .collect()
}

fn make_hello(base_url: &str, system: &str, preconditions: Value) -> Value {
    json!({
        "protocol": "1.0",
        "bridge": { "name": format!("{system}-bridge"), "version": "0.1.0" },
        "base_url": base_url,
        "system": system,
        "state": "ok",
        "account": { "id": "acct-1", "name": "me" },
        "scopes": [{
            "id": "main",
            "label": "Main",
            "kind": "channel",
            "interval_seconds": 300
        }],
        "event_kinds": ["message.channel", "message.dm", "ticket.updated"],
        "action_kinds": [
            {
                "kind": "test.echo",
                "label": "Echo",
                "payload_schema": null,
                "preconditions": []
            },
            {
                "kind": "ticket.comment",
                "label": "Comment",
                "payload_schema": null,
                "preconditions": []
            }
        ],
        "request_kinds": [{ "kind": "test.ping" }],
        "preconditions": preconditions
    })
}

fn make_event(id: &str, subject: &str, refs: &[&str], text: &str) -> Value {
    json!({
        "id": id,
        "kind": "message.channel",
        "occurred_at": jiff::Timestamp::now().to_string(),
        "subject": subject,
        "scope": "main",
        "refs": refs,
        "actor": { "id": "peer", "name": "Peer" },
        "text": text
    })
}

async fn queue_any_session(h: &Harness, role: Role) -> armageddon_proto::local_api::ids::SessionId {
    let store = CoreStore::new(h.daemon().store().clone());
    let at = jiff::Timestamp::now().into();
    let first = Turn::of("investigate", TurnKind::First);
    let id = store.new_id().unwrap();
    store
        .save(
            SessionRecord {
                id: id.clone(),
                claude: ClaudeSessionId::random(),
                setup: SessionSetup {
                    role,
                    cwd: h.data.join("agents"),
                    model: None,
                    prompt: None,
                    budget_usd: None,
                    workstream: None,
                    first: first.clone(),
                    ends: Ends::Done,
                    proposes: Proposes::Any,
                    thread: None,
                    nonce: None,
                },
                model: "sonnet".into(),
                state: SessionState::Queued {
                    why: Held::AtOnce,
                    since: at,
                },
                started_at: at,
                ended_at: None,
                ran_ms: 0,
                running_since: None,
                cost_micros: None,
                claude_started: false,
                cut_mid_turn: false,
                resumed_after_restart: false,
                queued_turn: Some(first),
                bridge_waits: vec![],
                question: None,
                open_tools: vec![],
                given_through: None,
                pressed_through: None,
                pending_guides: Vec::new(),
            },
            at,
        )
        .await
        .unwrap();
    id
}

async fn restart_with_agents(
    h: &mut Harness,
    runtime: FakeRuntime,
    inference: FakeInference,
) -> Arc<FakeLauncher> {
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let launch = launcher.clone();
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
        inference: Arc::new(GovernedInference::new(inference, gov)),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    launcher
}

#[tokio::test]
async fn workstream_ref_linking_and_replay_persists_without_advancing_cursor() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("alpha", "Alpha", &fake.url))
        .await;
    let (status, body) = h
        .push(
            "alpha",
            "/v1/hello",
            &make_hello(&fake.url, "alpha", json!([])),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let e1 = make_event(
        "alpha:msg:1",
        "alpha:subj:1",
        &["alpha:ref:extra"],
        "Start tracking incident 1",
    );
    let e2 = make_event(
        "alpha:msg:2",
        "alpha:subj:2",
        &[],
        "Needs human decision on deploy",
    );
    let (status, res) = h
        .push("alpha", "/v1/events", &json!({"events": [e1, e2]}))
        .await;
    assert_eq!(status, 200, "{res}");
    drop(app);
    h.stop().await;

    let inference = FakeInference::new([FakeInference::value(json!({
        "verdicts": [
            {
                "event": "e1",
                "playbook": null,
                "workstream_action": "create",
                "workstream_id": null,
                "workstream_title": "Deploy rollout",
                "workstream_state": "doing",
                "needs_you": false,
                "why": "Track deploy rollout."
            },
            {
                "event": "e2",
                "playbook": null,
                "workstream_action": "none",
                "workstream_id": null,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": true,
                "why": "Human confirmation needed."
            }
        ]
    }))]);
    let _launcher = restart_with_agents(&mut h, FakeRuntime::new([]), inference).await;
    let mut app = h.app().await;

    let cursor_before = h
        .daemon()
        .store()
        .call(|s| s.intake_cursor())
        .await
        .unwrap();

    // Run triage.replay for real (`dry_run: false`).
    let replay = app
        .ok(
            "triage.replay",
            json!({
                "selection": {
                    "kind": "events",
                    "events": [
                        {"bridge": "alpha", "id": "alpha:msg:1"},
                        {"bridge": "alpha", "id": "alpha:msg:2"}
                    ]
                },
                "context": "now",
                "dry_run": false
            }),
        )
        .await;
    assert_eq!(replay["dry_run"], false);
    let items = replay["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    // 1. Created workstream has both subject and extra ref linked via `link_workstream_refs`.
    let created_ws_id = items[0]["new"]["workstream"]["workstream"]
        .as_str()
        .expect("expected created workstream id")
        .to_owned();
    // Ingest a follow-up event whose subject is `alpha:ref:extra` so we verify end-to-end
    // that `workstream_links` captured the extra ref from `e1.refs` too.
    let e_extra = make_event(
        "alpha:msg:extra",
        "alpha:ref:extra",
        &[],
        "Follow-up on extra ref",
    );
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [e_extra]}))
            .await
            .0,
        200
    );
    let ws = app
        .ok("workstreams.get", json!({"id": created_ws_id}))
        .await;
    let links: Vec<&str> = ws["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["ref"].as_str())
        .collect();
    assert!(
        links.contains(&"alpha:subj:1"),
        "missing subject link: {links:?}"
    );
    assert!(
        links.contains(&"alpha:ref:extra"),
        "missing extra ref link: {links:?}"
    );

    // Also test WorkstreamOp::Link directly via CoreStore::apply_workstream_op.
    let core_store = CoreStore::new(h.daemon().store().clone());
    let ws_id_typed: armageddon_proto::local_api::WorkstreamId =
        created_ws_id.as_str().try_into().unwrap();
    let linked = core_store
        .apply_workstream_op(
            "alpha".parse().unwrap(),
            "alpha:msg:2".parse().unwrap(),
            "alpha:subj:2".parse().unwrap(),
            vec!["alpha:ref:second".parse().unwrap()],
            WorkstreamOp::Link {
                workstream: ws_id_typed.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        linked,
        WorkstreamDecision::Linked {
            workstream: ws_id_typed
        }
    );
    let e_second = make_event(
        "alpha:msg:second",
        "alpha:ref:second",
        &[],
        "Follow-up on second ref",
    );
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [e_second]}))
            .await
            .0,
        200
    );
    let ws_after = app
        .ok("workstreams.get", json!({"id": created_ws_id}))
        .await;
    let links_after: Vec<&str> = ws_after["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["ref"].as_str())
        .collect();
    assert!(links_after.contains(&"alpha:subj:2"));
    assert!(links_after.contains(&"alpha:ref:second"));

    let missing_ws: armageddon_proto::local_api::WorkstreamId =
        "ws_01JFX000000000000000000000".try_into().unwrap();
    let not_linked = core_store
        .apply_workstream_op(
            "alpha".parse().unwrap(),
            "alpha:msg:2".parse().unwrap(),
            "alpha:subj:2".parse().unwrap(),
            vec![],
            WorkstreamOp::Link {
                workstream: missing_ws,
            },
        )
        .await
        .unwrap();
    assert_eq!(not_linked, WorkstreamDecision::None);

    // 2. Replay decisions were persisted into event_triage_decisions without advancing cursor.
    let cursor_after = h
        .daemon()
        .store()
        .call(|s| s.intake_cursor())
        .await
        .unwrap();
    assert_eq!(cursor_before, cursor_after);

    let audit = app
        .ok(
            "events.triage",
            json!({"bridge": "alpha", "id": "alpha:msg:2"}),
        )
        .await;
    let decisions = audit["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1, "{audit}");
    assert_eq!(decisions[0]["needs_you"], true);
    assert!(decisions[0].get("record_seq").is_none());

    // 3. Needs-you event surfaced into Inbox snapshot.
    let sub = app.ok("subscribe", json!({"topic": "inbox"})).await;
    let inbox_events = sub["snapshot"]["events"].as_array().unwrap();
    assert!(
        inbox_events
            .iter()
            .any(|ev| ev["event_id"] == "alpha:msg:2"),
        "expected alpha:msg:2 in inbox events: {inbox_events:?}"
    );

    h.stop_now().await;
}

#[tokio::test]
async fn provenance_verification_and_withdraw_proposal_mcp_tool() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("alpha", "Alpha", &fake.url))
        .await;
    let hello = make_hello(
        &fake.url,
        "alpha",
        json!([{"name": "alpha.head_sha", "about": "Head SHA"}]),
    );
    let (status, body) = h.push("alpha", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");

    let ev = make_event(
        "alpha:msg:10",
        "alpha:subj:10",
        &[],
        "Observed commit aaa1111 on branch main",
    );
    let (status, res) = h
        .push("alpha", "/v1/events", &json!({"events": [ev]}))
        .await;
    assert_eq!(status, 200, "{res}");

    let _session_id = queue_any_session(&h, Role::Assistant).await;
    drop(app);
    h.stop().await;

    let gate = Gate::new();
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone())]],
    }]);
    let record = runtime.record();
    let launcher = restart_with_agents(&mut h, runtime, FakeInference::new([])).await;

    until("session started", async || !turns(&record).is_empty()).await;
    let run = &launcher.launched()[0].0;

    // 1. Ungrounded precondition where live POST /v1/check returns Failed => Refused with `found`.
    fake.answer_check(ActionAnswer::Json(
        200,
        json!({
            "status": "failed",
            "precondition": "alpha.head_sha",
            "found": "live7777",
            "message": "head moved to live7777"
        }),
    ));
    let ungrounded_args = json!({
        "bridge": "alpha",
        "kind": "test.echo",
        "payload": {"text": "hello"},
        "why_now": "Echo after check",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:10"}],
        "preconditions": [
            {"name": "alpha.head_sha", "value": "bogus999"}
        ]
    });
    let key1 = CallKey::of(&run.run, McpTool::ProposeAction, &ungrounded_args).unwrap();
    let err = run
        .tools
        .propose_action(
            &run.run,
            key1,
            serde_json::from_value(ungrounded_args).unwrap(),
        )
        .await
        .unwrap_err();
    match err {
        ToolError::Refused(msg) => {
            let text = msg.value().as_str().unwrap_or_default();
            assert!(
                text.contains("live7777"),
                "refusal should cite live bridge `found`: {text}"
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert_eq!(fake.check_requests().len(), 1);
    assert_eq!(
        fake.check_requests()[0]["preconditions"]["alpha.head_sha"],
        "bogus999"
    );

    // 2. Grounded precondition (aaa1111 appeared in source event alpha:msg:10) => succeeds with 0 extra /v1/check calls.
    let grounded_args = json!({
        "bridge": "alpha",
        "kind": "test.echo",
        "payload": {"text": "grounded"},
        "why_now": "Grounded echo",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:10"}],
        "preconditions": [
            {"name": "alpha.head_sha", "value": "aaa1111"}
        ]
    });
    let key2 = CallKey::of(&run.run, McpTool::ProposeAction, &grounded_args).unwrap();
    let done = run
        .tools
        .propose_action(
            &run.run,
            key2,
            serde_json::from_value(grounded_args).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(done.words, DoneWords::ProposalSaved);
    assert_eq!(
        fake.check_requests().len(),
        1,
        "grounded value must not trigger live POST /v1/check"
    );
    let proposal_id = done.data.value()["proposal"].as_str().unwrap().to_owned();

    // 3. Ungrounded precondition where bridge live-confirms Ok => succeeds!
    fake.answer_check(ActionAnswer::Json(200, json!({"status": "ok"})));
    let live_ok_args = json!({
        "bridge": "alpha",
        "kind": "test.echo",
        "payload": {"text": "live-confirmed"},
        "why_now": "Live confirmed echo",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:10"}],
        "preconditions": [
            {"name": "alpha.head_sha", "value": "live7777"}
        ]
    });
    let key3 = CallKey::of(&run.run, McpTool::ProposeAction, &live_ok_args).unwrap();
    let done2 = run
        .tools
        .propose_action(
            &run.run,
            key3,
            serde_json::from_value(live_ok_args).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(done2.words, DoneWords::ProposalRevised);
    assert_eq!(fake.check_requests().len(), 2);

    // 4. `withdraw_proposal` MCP tool withdraws the pending proposal.
    let withdraw_args = json!({
        "proposal_id": proposal_id,
        "reason": "No longer needed after verification."
    });
    let key4 = CallKey::of(&run.run, McpTool::WithdrawProposal, &withdraw_args).unwrap();
    let withdrawn = run
        .tools
        .withdraw_proposal(
            &run.run,
            key4,
            serde_json::from_value(withdraw_args).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(withdrawn.words, DoneWords::ProposalWithdrawn);
    assert_eq!(withdrawn.data.value()["withdrawn"], true);

    let mut app = h.app().await;
    let card = app.ok("proposals.get", json!({"id": proposal_id})).await;
    assert_eq!(card["brief"]["state"]["state"], "withdrawn");

    gate.open();
    h.stop_now().await;
}

#[tokio::test]
async fn cross_bridge_check_before_acting_blocks_post_and_sets_not_sent_with_ignore_receipts() {
    let mut h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let fake_a = Fake::start().await;
    let fake_b = Fake::start().await;
    let mut app = h.app().await;

    app.ok("bridges.register", url("alpha", "Alpha", &fake_a.url))
        .await;
    app.ok("bridges.register", url("beta", "Beta", &fake_b.url))
        .await;
    let (s_a, b_a) = h
        .push(
            "alpha",
            "/v1/hello",
            &make_hello(&fake_a.url, "alpha", json!([])),
        )
        .await;
    assert_eq!(s_a, 200, "{b_a}");
    let (s_b, b_b) = h
        .push(
            "beta",
            "/v1/hello",
            &make_hello(
                &fake_b.url,
                "beta",
                json!([{"name": "beta.head_sha", "about": "Beta Head SHA"}]),
            ),
        )
        .await;
    assert_eq!(s_b, 200, "{b_b}");

    // Seed an event on alpha and an event on beta (carrying the SHA we'll ground against).
    let ev_a = make_event("alpha:msg:1", "alpha:subj:1", &[], "Post update on alpha");
    let ev_b = make_event("beta:msg:1", "beta:subj:1", &[], "Beta MR head is abc1234");
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [ev_a]}))
            .await
            .0,
        200
    );
    assert_eq!(
        h.push("beta", "/v1/events", &json!({"events": [ev_b]}))
            .await
            .0,
        200
    );

    // Execute one action on beta that succeeds with a receipt so `ignore_receipts` is populated.
    fake_b.answer_post(ActionAnswer::Json(
        200,
        json!({
            "status": "final",
            "outcome": {
                "idempotency_key": "$key",
                "status": "succeeded",
                "at": jiff::Timestamp::now().to_string(),
                "receipt": { "ref": "beta:rcpt:1" }
            }
        }),
    ));
    let seed = app
        .ok(
            "dev.propose",
            json!({
                "key": "seed-beta-rcpt",
                "workstream": {"target": "none"},
                "bridge": "beta",
                "kind": "test.echo",
                "payload": {"text": "seed"},
                "packet": {
                    "why_now": "Seed receipt",
                    "provenance": {"by": "dev"},
                    "prepared_at": jiff::Timestamp::now().to_string()
                }
            }),
        )
        .await;
    let seed_detail = app
        .ok("proposals.get", json!({"id": seed["proposal"]}))
        .await;
    app.ok(
        "proposals.approve",
        json!({
            "id": seed["proposal"],
            "revision": 1,
            "payload_hash": seed_detail["action"]["payload_hash"]
        }),
    )
    .await;
    h.daemon().executor().idle().await;
    assert_eq!(fake_b.action_calls().len(), 1);

    let _session_id = queue_any_session(&h, Role::Assistant).await;
    drop(app);
    h.stop().await;

    let gate = Gate::new();
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone())]],
    }]);
    let record = runtime.record();
    let launcher = restart_with_agents(&mut h, runtime, FakeInference::new([])).await;

    until("session started", async || !turns(&record).is_empty()).await;
    let run = &launcher.launched()[0].0;

    // Ground `abc1234` via `events_get` on beta.
    let get_args = json!({"events": [{"bridge": "beta", "id": "beta:msg:1"}]});
    run.tools
        .events_get(&run.run, serde_json::from_value(get_args).unwrap())
        .await
        .unwrap();

    // Propose an action on alpha with a cross-bridge precondition on beta.
    let propose_args = json!({
        "bridge": "alpha",
        "kind": "test.echo",
        "payload": {"text": "ship it"},
        "why_now": "Cross-bridge guarded send",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:1"}],
        "preconditions": [
            {"bridge": "beta", "name": "beta.head_sha", "value": "abc1234"}
        ]
    });
    let key = CallKey::of(&run.run, McpTool::ProposeAction, &propose_args).unwrap();
    let made = run
        .tools
        .propose_action(&run.run, key, serde_json::from_value(propose_args).unwrap())
        .await
        .unwrap();
    let proposal_id = made.data.value()["proposal"].as_str().unwrap().to_owned();

    // Let the session finish (Done) before approving so we cleanly isolate execution.
    gate.open();
    let mut app = h.app().await;
    let detail = app.ok("proposals.get", json!({"id": proposal_id})).await;

    // Bridge B will report Failed on POST /v1/check right before acting!
    fake_b.answer_check(ActionAnswer::Json(
        200,
        json!({
            "status": "failed",
            "precondition": "beta.head_sha",
            "found": "def5678",
            "message": "MR head moved"
        }),
    ));

    app.ok(
        "proposals.approve",
        json!({
            "id": proposal_id,
            "revision": 1,
            "payload_hash": detail["action"]["payload_hash"]
        }),
    )
    .await;
    h.daemon().executor().idle().await;

    // Bridge B received POST /v1/check with ignore_receipts = ["beta:rcpt:1"].
    let checks = fake_b.check_requests();
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0]["preconditions"]["beta.head_sha"], "abc1234");
    let ignored: Vec<&str> = checks[0]["ignore_receipts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        ignored.contains(&"beta:rcpt:1"),
        "expected beta:rcpt:1 in ignore_receipts: {ignored:?}"
    );

    // Bridge A received ZERO action posts!
    assert!(
        fake_a.action_calls().is_empty(),
        "bridge A must never receive a post after failed cross-bridge check: {:?}",
        fake_a.action_calls()
    );

    // Proposal moved to NotSent with recheck_requires_ask = true.
    let after = app.ok("proposals.get", json!({"id": proposal_id})).await;
    assert_eq!(after["brief"]["state"]["state"], "not_sent", "{after}");
    assert_eq!(after["brief"]["state"]["precondition"], "beta.head_sha");
    assert_eq!(after["action"]["recheck_requires_ask"], true);

    h.stop_now().await;
}

#[tokio::test]
async fn generic_proposals_recheck_sends_prompt_enforces_max_three_and_never_auto() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;

    app.ok("bridges.register", url("alpha", "Alpha", &fake.url))
        .await;
    let (status, body) = h
        .push(
            "alpha",
            "/v1/hello",
            &make_hello(&fake.url, "alpha", json!([])),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let ev = make_event("alpha:msg:1", "alpha:subj:1", &[], "Initial trigger");
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [ev]}))
            .await
            .0,
        200
    );

    let session_id = queue_any_session(&h, Role::Investigator).await;
    drop(app);
    h.stop().await;

    // 1 initial turn + 3 re-check resume turns (each gated so the test can invoke `propose_action`).
    let g0 = Gate::new();
    let g1 = Gate::new();
    let g2 = Gate::new();
    let g3 = Gate::new();
    let runtime = FakeRuntime::new([
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g0.clone())]],
        },
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g1.clone())]],
        },
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g2.clone())]],
        },
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g3.clone())]],
        },
    ]);
    let record = runtime.record();
    let launcher = restart_with_agents(&mut h, runtime, FakeInference::new([])).await;

    // Wait for initial turn, propose a non-reply `test.echo` action with `depends_on`.
    until("turn 1 started", async || !turns(&record).is_empty()).await;
    let run0 = launcher.launched()[0].0.clone();
    let initial_args = json!({
        "bridge": "alpha",
        "kind": "ticket.comment",
        "payload": {"ticket": "alpha:ticket:1", "text": "draft 1"},
        "why_now": "Initial proposal",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:1"}],
        "depends_on": ["alpha:dep:1"]
    });
    let k0 = CallKey::of(&run0.run, McpTool::ProposeAction, &initial_args).unwrap();
    let created = run0
        .tools
        .propose_action(&run0.run, k0, serde_json::from_value(initial_args).unwrap())
        .await
        .unwrap();
    let proposal_id = created.data.value()["proposal"]
        .as_str()
        .unwrap()
        .to_owned();
    g0.open();
    until("session done after turn 1", async || {
        matches!(
            h.daemon()
                .store()
                .call({
                    let sid = session_id.clone();
                    move |s| s.agent_session_record(&sid)
                })
                .await
                .unwrap()
                .unwrap()
                .record
                .state,
            armageddon_proto::local_api::agents::SessionState::Done { .. }
        )
    })
    .await;

    // Set autonomy for alpha/ticket.comment to Auto so we prove revised proposals NEVER auto-send!
    let mut app = h.app().await;
    app.apply_autonomy(json!({
        "op": "set",
        "bridge": "alpha",
        "kind": "ticket.comment",
        "level": "auto",
        "confirmed": true
    }))
    .await;

    let gates = [g1, g2, g3];
    for (idx, gate) in gates.into_iter().enumerate() {
        let round = idx + 1;
        // Mark NotSent directly on round 1? Actually test ingest staleness via `depends_on`!
        let dep_ev = make_event(
            &format!("alpha:dep_ev:{round}"),
            "alpha:dep:1",
            &[],
            &format!("Dependent object changed round {round}"),
        );
        assert_eq!(
            h.push("alpha", "/v1/events", &json!({"events": [dep_ev]}))
                .await
                .0,
            200
        );

        // Either the automatic background trigger OR explicit `proposals.recheck` sends the prompt
        // to the owning session. Wait until the owning session launches its resumed turn!
        until("recheck turn launched", async || {
            launcher.launched().len() > round
        })
        .await;
        until("recheck turn received prompt", async || {
            turns(&record).len() > round
        })
        .await;

        let prompt_text = turns(&record)[round].clone();
        assert!(
            prompt_text.contains(&proposal_id),
            "recheck prompt must name proposal id: {prompt_text}"
        );
        assert!(
            prompt_text.contains("withdraw_proposal"),
            "recheck prompt must explain withdraw_proposal: {prompt_text}"
        );
        assert!(
            prompt_text.contains("alpha:dep:1"),
            "recheck prompt must name changed ref: {prompt_text}"
        );

        // Resumed agent proposes a revised version.
        let run_r = launcher.launched()[round].0.clone();
        let rev_args = json!({
            "bridge": "alpha",
            "kind": "ticket.comment",
            "payload": {"ticket": "alpha:ticket:1", "text": format!("revised {round}")},
            "why_now": format!("Revised after round {round}"),
            "sources": [{"bridge": "alpha", "id": "alpha:msg:1"}],
            "depends_on": ["alpha:dep:1"]
        });
        let kr = CallKey::of(&run_r.run, McpTool::ProposeAction, &rev_args).unwrap();
        let revised = run_r
            .tools
            .propose_action(&run_r.run, kr, serde_json::from_value(rev_args).unwrap())
            .await
            .unwrap();
        assert_eq!(revised.words, DoneWords::ProposalRevised);
        gate.open();

        until("session done after recheck turn", async || {
            matches!(
                h.daemon()
                    .store()
                    .call({
                        let sid = session_id.clone();
                        move |s| s.agent_session_record(&sid)
                    })
                    .await
                    .unwrap()
                    .unwrap()
                    .record
                    .state,
                armageddon_proto::local_api::agents::SessionState::Done { .. }
            )
        })
        .await;

        // Revised proposal MUST stay Pending (never Auto!) with recheck_count == round.
        let card = app.ok("proposals.get", json!({"id": proposal_id})).await;
        assert_eq!(card["brief"]["state"]["state"], "pending", "{card}");
        assert_eq!(card["brief"]["recheck_count"], round);
        assert_eq!(card["action"]["recheck_requires_ask"], true);
        assert!(
            fake.action_calls().is_empty(),
            "rechecked proposal must never auto-send"
        );
    }

    // 4th staleness (recheck_count == 3): explicit `proposals.recheck` MUST refuse with Conflict!
    let dep_ev4 = make_event(
        "alpha:dep_ev:4",
        "alpha:dep:1",
        &[],
        "Dependent object changed round 4",
    );
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [dep_ev4]}))
            .await
            .0,
        200
    );
    let err = app
        .err("proposals.recheck", json!({"id": proposal_id}))
        .await;
    assert_eq!(err["code"], "conflict", "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap_or_default()
            .contains("changed 3 times"),
        "expected max-recheck conflict message: {err}"
    );
    // And no 4th agent turn was spawned.
    assert_eq!(launcher.launched().len(), 4);

    h.stop_now().await;
}

#[tokio::test]
async fn explicit_proposals_recheck_api_resumes_owning_session_for_non_reply_proposal() {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;

    app.ok("bridges.register", url("alpha", "Alpha", &fake.url))
        .await;
    let (status, body) = h
        .push(
            "alpha",
            "/v1/hello",
            &make_hello(
                &fake.url,
                "alpha",
                json!([{"name": "alpha.head_sha", "about": "Head SHA"}]),
            ),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let ev = make_event("alpha:msg:50", "alpha:subj:50", &[], "Commit sha111");
    assert_eq!(
        h.push("alpha", "/v1/events", &json!({"events": [ev]}))
            .await
            .0,
        200
    );

    let session_id = queue_any_session(&h, Role::Investigator).await;
    drop(app);
    h.stop().await;

    let g0 = Gate::new();
    let g1 = Gate::new();
    let runtime = FakeRuntime::new([
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g0.clone())]],
        },
        Script {
            on_start: vec![],
            turns: vec![vec![Step::Gate(g1.clone())]],
        },
    ]);
    let record = runtime.record();
    let launcher = restart_with_agents(&mut h, runtime, FakeInference::new([])).await;

    until("turn 1 started", async || !turns(&record).is_empty()).await;
    let run0 = launcher.launched()[0].0.clone();
    let args = json!({
        "bridge": "alpha",
        "kind": "test.echo",
        "payload": {"text": "manual recheck"},
        "why_now": "Manual recheck test",
        "sources": [{"bridge": "alpha", "id": "alpha:msg:50"}],
        "preconditions": [{"name": "alpha.head_sha", "value": "sha111"}]
    });
    let key = CallKey::of(&run0.run, McpTool::ProposeAction, &args).unwrap();
    let created = run0
        .tools
        .propose_action(&run0.run, key, serde_json::from_value(args).unwrap())
        .await
        .unwrap();
    let proposal_id = created.data.value()["proposal"]
        .as_str()
        .unwrap()
        .to_owned();
    g0.open();
    until("session done", async || {
        matches!(
            h.daemon()
                .store()
                .call({
                    let sid = session_id.clone();
                    move |s| s.agent_session_record(&sid)
                })
                .await
                .unwrap()
                .unwrap()
                .record
                .state,
            armageddon_proto::local_api::agents::SessionState::Done { .. }
        )
    })
    .await;

    // Mark the proposal NotSent directly in the store (bypassing the background channel) so we
    // specifically exercise the explicit `proposals.recheck` JSON-RPC endpoint!
    let pid_typed: armageddon_proto::local_api::ProposalId =
        proposal_id.as_str().try_into().unwrap();
    h.daemon()
        .store()
        .call(move |s| {
            s.mark_proposal_not_sent_from_check(
                &pid_typed,
                &"alpha.head_sha".try_into().unwrap(),
                "sha999",
                jiff::Timestamp::now().into(),
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();

    let mut app = h.app().await;
    let brief = app
        .ok("proposals.recheck", json!({"id": proposal_id}))
        .await;
    assert_eq!(brief["id"], proposal_id);
    assert_eq!(brief["state"]["state"], "not_sent");

    until("explicit recheck resumed session", async || {
        turns(&record).len() >= 2
    })
    .await;
    let prompt = turns(&record)[1].clone();
    assert!(prompt.contains(&proposal_id), "{prompt}");
    assert!(prompt.contains("alpha.head_sha"), "{prompt}");
    assert!(prompt.contains("sha999"), "{prompt}");

    g1.open();
    h.stop_now().await;
}
