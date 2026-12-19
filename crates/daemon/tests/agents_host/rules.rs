//! Drafter rules and memories end-to-end: matching enabled `guide` rules and live memories
//! reach the drafter in `<<<GUIDANCE n>>>` (separate from `<<<DATA n>>>`), `applied` counts once
//! per launched draft run, and `more`, restarts, and failed launches never double-count or drift.

use super::*;
use armageddon_agents::fake::Gate;
use armageddon_proto::local_api::agents::SessionState;

fn verdict_ask(
    pb_id: &str,
) -> Result<armageddon_agents::Generated<Value>, armageddon_agents::InferenceError> {
    FakeInference::value(json!({"verdicts":[
        {
            "event": "e1",
            "playbook": pb_id,
            "workstream_action": "none",
            "workstream_id": null,
            "workstream_title": null,
            "workstream_state": null,
            "needs_you": true,
            "why": "Dana asked."
        }
    ]}))
}

#[tokio::test]
async fn drafter_gets_matching_guides_and_memories_and_counts_applied_once_across_more_restart_and_failure()
 {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    fast_triage(&mut app).await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["event_kinds"] = json!(["message.dm"]);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind":"message.reply","label":"Reply","payload_schema":null,"preconditions":[]}),
    );
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    let pb = app
        .ok(
            "playbooks.create",
            json!({
                "name": "Reply drafting",
                "enabled": true,
                "when": "Someone asks a direct question.",
                "do_instructions": "Draft a concise reply.",
                "model": "sonnet"
            }),
        )
        .await;
    let pb_id = pb["id"].as_str().unwrap().to_owned();

    // Seed rules and memories via the local API:
    // Matching: all-drafts guide, b1-scoped guide, b1+message.reply guide.
    // Excluded: other-bridge guide, other-kind guide, disabled guide, removed guide, hide rule.
    let r_all = app
        .ok(
            "rules.add",
            json!({"name":"Keep replies concise.","does":{"does":"guide"},"enabled":true}),
        )
        .await;
    let r_b1 = app
        .ok(
            "rules.add",
            json!({"name":"No exclamation marks on B1.","does":{"does":"guide","bridge":"b1"},"enabled":true}),
        )
        .await;
    let r_both = app
        .ok(
            "rules.add",
            json!({"name":"No sign-off on B1 replies.","does":{"does":"guide","bridge":"b1","kind":"message.reply"},"enabled":true}),
        )
        .await;
    let r_other_bridge = app
        .ok(
            "rules.add",
            json!({"name":"Other bridge formal.","does":{"does":"guide","bridge":"b2"},"enabled":true}),
        )
        .await;
    let r_other_kind = app
        .ok(
            "rules.add",
            json!({"name":"Cite lines in MR comments.","does":{"does":"guide","kind":"change.comment"},"enabled":true}),
        )
        .await;
    let r_disabled = app
        .ok(
            "rules.add",
            json!({"name":"Disabled guide.","does":{"does":"guide"},"enabled":false}),
        )
        .await;
    let r_removed = app
        .ok(
            "rules.add",
            json!({"name":"Removed guide.","does":{"does":"guide"},"enabled":true}),
        )
        .await;
    app.ok(
        "rules.remove",
        json!({"id": r_removed["id"], "version": r_removed["version"]}),
    )
    .await;
    let r_hide = app
        .ok(
            "rules.add",
            json!({"name":"Hide formatting.","does":{"does":"hide","kind":"change.comment","findings":["formatting"]},"enabled":true}),
        )
        .await;
    let _m_live = app
        .ok("memories.add", json!({"text":"I own checkout latency."}))
        .await;
    let m_removed = app
        .ok("memories.add", json!({"text":"Removed old fact."}))
        .await;
    app.ok(
        "memories.remove",
        json!({"id": m_removed["id"], "version": m_removed["version"]}),
    )
    .await;
    drop(app);
    h.stop().await;

    // Start daemon with ONE working playbook script (second thread's launch will fail at start).
    let gate = Gate::default();
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let model = FakeInference::new([
        verdict_ask(&pb_id),
        verdict_ask(&pb_id),
        verdict_ask(&pb_id),
    ]);
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone())]],
    }]);
    let record = runtime.record();
    let mut config = h.config();
    let (infer, launch) = (model.clone(), launcher.clone());
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| Drivers {
        runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
        inference: Arc::new(GovernedInference::new(infer, gov)),
        launcher: launch,
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());

    // 1) First asking message on thread D1 -> launches drafter with matching guidance.
    let q1 = question(1);
    let thread_subject = q1["subject"].clone();
    push(&h, &[q1]).await;
    until("first drafter turn sent", async || {
        cursor(&h).await == Some(1) && !turns(&record).is_empty()
    })
    .await;

    let first_turn = &turns(&record)[0];
    let lines: Vec<&str> = first_turn.lines().collect();
    assert_eq!(lines.len(), 7, "{first_turn}");
    assert!(lines[1].starts_with("<<<GUIDANCE "));
    assert!(lines[3].starts_with("<<<END GUIDANCE "));
    assert!(lines[4].starts_with("<<<DATA "));
    assert!(lines[6].starts_with("<<<END DATA "));
    let g_json: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(
        g_json["rules"],
        json!([
            "Keep replies concise.",
            "No exclamation marks on B1.",
            "No sign-off on B1 replies.",
        ])
    );
    assert_eq!(g_json["memories"], json!(["I own checkout latency."]));
    // Strict separation: guidance never enters DATA, event text never enters GUIDANCE.
    assert!(!lines[5].contains("Keep replies concise."));
    assert!(!lines[5].contains("I own checkout latency."));
    assert!(!lines[2].contains("Can we ship version 1?"));

    // Verify applied == 1 on the 3 matching enabled guide rules, 0 on all others, version == 1.
    let mut app = h.app().await;
    let applied_map =
        async |app: &mut common::api::Client| -> std::collections::BTreeMap<String, (u64, u64)> {
            let book = app.ok("rules.list", json!({})).await;
            book["rules"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        r["id"].as_str().unwrap().to_owned(),
                        (
                            r["applied"].as_u64().unwrap(),
                            r["version"].as_u64().unwrap(),
                        ),
                    )
                })
                .collect()
        };
    let counts = applied_map(&mut app).await;
    for r in [&r_all, &r_b1, &r_both] {
        assert_eq!(counts[r["id"].as_str().unwrap()], (1, 1));
    }
    for r in [&r_other_bridge, &r_other_kind, &r_disabled, &r_hide] {
        assert_eq!(counts[r["id"].as_str().unwrap()], (0, 1));
    }

    // 2) Follow-up asking message in the SAME thread hits max_open_per_subject=1 while the first
    //    run is open -> blocked by budget, no second launch, no double-count.
    let mut q2 = question(2);
    q2["subject"] = thread_subject;
    push(&h, &[q2]).await;
    until("second ask triaged under budget", async || {
        cursor(&h).await == Some(2)
    })
    .await;
    assert_eq!(launcher.launched().len(), 1);
    let counts = applied_map(&mut app).await;
    for r in [&r_all, &r_b1, &r_both] {
        assert_eq!(counts[r["id"].as_str().unwrap()], (1, 1));
    }
    gate.open();

    // 3) Asking message in a DIFFERENT thread whose drafter fails to launch (no script left) ->
    // `applied` does NOT increment!
    let mut q3 = question(3);
    q3["subject"] = json!("slack:dm:D2");
    q3["id"] = json!("slack:msg:D2:3.0");
    push(&h, &[q3]).await;
    until("second thread drafter failed to launch", async || {
        if cursor(&h).await != Some(3) {
            return false;
        }
        let list = h
            .daemon()
            .store()
            .call(|s| s.agents_snapshot())
            .await
            .unwrap();
        list.earlier
            .iter()
            .any(|b| matches!(b.state, SessionState::Failed { .. }))
    })
    .await;
    let counts = applied_map(&mut app).await;
    for r in [&r_all, &r_b1, &r_both] {
        assert_eq!(
            counts[r["id"].as_str().unwrap()],
            (1, 1),
            "failed launch must not increment applied"
        );
    }

    // 4) Restart daemon (replaying open drafter with no new script -> interrupts/resumes) ->
    // `applied` stays 1, never double-counted.
    drop(app);
    drop(launcher);
    h.restart().await;
    let mut app = h.app().await;
    let counts = applied_map(&mut app).await;
    for r in [&r_all, &r_b1, &r_both] {
        assert_eq!(counts[r["id"].as_str().unwrap()], (1, 1));
    }
    drop(app);
    h.stop().await;
}
