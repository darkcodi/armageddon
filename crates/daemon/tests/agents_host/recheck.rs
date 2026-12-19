//! Real intake, Done Drafter, edits over v1 and Recheck through the socket.
//! Hold either the permit or the model to put another write in the gap.
use super::*;
use armageddon_agents::fake::{Answer, Gate};
use armageddon_agents::governor::{Governor, Outcome};
use armageddon_agents::playbook::reply::AdmittedRedraft;
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::{Inference, InferenceError, InferenceRequest};
use common::api::Client;
use std::time::Duration;
use tokio::sync::Notify;

const METHOD: &str = "proposals.recheck";

#[derive(Clone)]
struct Model {
    triage: FakeInference,
    replies: FakeInference,
    release: Arc<Notify>,
}

impl Inference for Model {
    fn generate_json(&self, req: InferenceRequest, schema: Value) -> BoxFuture<'_, Answer> {
        self.triage.generate_json(req, schema)
    }

    fn admitted_redraft(&self, req: AdmittedRedraft) -> BoxFuture<'_, Answer> {
        let response = self.replies.admitted_redraft(req);
        Box::pin(async move {
            self.release.notified().await;
            response.await
        })
    }
}

fn answer() -> Answer {
    let mut result = FakeInference::value(
        json!({"text":"Only after the new review.", "why_now":"The review moved."}),
    )
    .unwrap();
    result.cost_usd = Some(0.125);
    Ok(result)
}

struct Card {
    h: Harness,
    fake: Fake,
    params: Value,
    model: Model,
    gov: Governor,
    edit: Value,
    original: Value,
}

async fn update(h: &Harness, event: &Value) {
    let (status, result) = h.push("b1", "/v1/events", &json!({"events":[event]})).await;
    assert_eq!(status, 200);
    assert_eq!(result["updated"], 1, "{result}");
}

async fn settings(app: &mut Client, model: &str) {
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    let role = settings["roles"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["role"] == "drafter")
        .unwrap();
    role["model"] = json!(model);
    role["at_once"] = json!(1);
    role["per_run_micros"] = json!(250_000);
    app.ok("agents.settings_put", json!({"settings":settings}))
        .await;
}

async fn stale(answers: impl IntoIterator<Item = Answer>) -> Card {
    let mut h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["action_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"message.reply","label":"Reply",
        "payload_schema":null,"preconditions":["exists","not_replied_since"]}));
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");

    let q = question(1);
    push(&h, std::slice::from_ref(&q)).await;
    // Queue a Role::Drafter session bound to q's thread so `proposals.recheck` owns it.
    let store = CoreStore::new(h.daemon().store().clone());
    let at = jiff::Timestamp::now().into();
    let first = Turn::of("draft reply", TurnKind::First);
    let drafter_id = store.new_id().unwrap();
    store
        .save(
            SessionRecord {
                id: drafter_id.clone(),
                claude: SessionId::random(),
                setup: SessionSetup {
                    role: Role::Drafter,
                    cwd: h.data.join("agents"),
                    model: None,
                    prompt: None,
                    budget_usd: None,
                    workstream: None,
                    first: first.clone(),
                    ends: Ends::Done,
                    proposes: Proposes::Reply {
                        bridge: "b1".parse().unwrap(),
                        r#in: q["id"].as_str().unwrap().parse().unwrap(),
                    },
                    thread: Some(armageddon_agents::host::ThreadKey {
                        bridge: "b1".parse().unwrap(),
                        subject: q["subject"].as_str().unwrap().parse().unwrap(),
                    }),
                    nonce: None,
                },
                model: "opus".into(),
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
                given_through: Some(1),
                pressed_through: None,
                pending_guides: Vec::new(),
            },
            at,
        )
        .await
        .unwrap();
    drop((store, app));
    h.stop().await;

    let gate = Gate::new();
    let runtime = FakeRuntime::new([Script {
        on_start: vec![],
        turns: vec![vec![Step::Gate(gate.clone())]],
    }]);
    let record = runtime.record();
    let model = Model {
        triage: FakeInference::new([FakeInference::value(json!({"verdicts":[
            {
                "event": "e1",
                "playbook": null,
                "workstream_action": "none",
                "workstream_id": null,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": false,
                "why": "Edited."
            }
        ]}))]),
        replies: FakeInference::new(answers),
        release: Arc::default(),
    };
    let launcher = Arc::new(FakeLauncher::new(h.root.path()));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (launch, infer) = (launcher.clone(), model.clone());
    let mut config = h.config();
    config.tuning.agents = Some(Config::Injected(Box::new(move |gov| {
        let _ = tx.send(gov.clone());
        Drivers {
            runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
            inference: Arc::new(GovernedInference::new(infer, gov)),
            launcher: launch,
        }
    })));
    h.running = Some(Daemon::start(config).await.unwrap());
    h.base = format!("http://{}", h.daemon().local_addr());
    let gov = rx.await.unwrap();
    let mut app = h.app().await;

    until("the original drafter", async || !turns(&record).is_empty()).await;
    let run = &launcher.launched()[0].0;
    let args = json!({"bridge":"b1","kind":"message.reply","payload":{"in":q["id"],"text":"original answer"},
        "why_now":"original packet","sources":[{"bridge":"b1","id":q["id"]}]});
    let key = CallKey::of(&run.run, McpTool::ProposeAction, &args).unwrap();
    let done = run
        .tools
        .propose_action(&run.run, key, serde_json::from_value(args).unwrap())
        .await
        .unwrap();
    let params = json!({"id":done.data.value()["proposal"]});
    gate.open();
    until("the drafter finished", async || {
        matches!(
            stored(&h, &run.session).await.state,
            SessionState::Done { .. }
        )
    })
    .await;
    settings(&mut app, "fresh-model").await;
    app.ok(
        "proposals.save_draft",
        json!({"id":params["id"],"base_revision":1,
        "payload":{"in":q["id"],"text":"my private edit"}}),
    )
    .await;
    let original = app.ok("proposals.get", params.clone()).await;
    let mut edit = q;
    edit["text"] = json!(format!(
        "When can we ship after review? {}",
        h.token("b1").expose()
    ));
    edit["occurred_at"] = json!(jiff::Timestamp::now().to_string());
    edit["raw"] = json!({"private":"raw evidence"});
    update(&h, &edit).await;
    let stale = app.ok("proposals.get", params.clone()).await;
    assert_eq!(stale["brief"]["state"]["state"], "stale");
    Card {
        h,
        fake,
        params,
        model,
        gov,
        edit,
        original,
    }
}

impl Card {
    async fn started(&self, count: usize) {
        until("the model received the evidence", async || {
            self.model.replies.requests().len() == count
        })
        .await;
    }

    fn release(&self) {
        self.model.release.notify_one();
    }

    async fn stop(self) {
        drop(self.gov);
        self.h.stop_now().await;
        assert!(self.fake.action_calls().is_empty());
    }
}

#[tokio::test]
async fn recheck_runs_once_at_auto_and_returns_a_fresh_pending_reply_with_the_persons_draft_intact()
{
    let c = stale([answer()]).await;
    let mut app = c.h.app().await;
    app.apply_autonomy(
        json!({"op": "set", "bridge":"b1","kind":"message.reply","level":"auto","confirmed":true}),
    )
    .await;
    app.ok("subscribe", json!({"topic":"inbox"})).await;
    let mut cli = c.h.client("armctl").await;
    let id = cli.send(METHOD, c.params.clone()).await;
    c.started(1).await;
    let (req, _) = &c.model.replies.requests()[0];
    assert_eq!(req.cwd, c.h.data.canonicalize().unwrap().join("agents"));
    assert_eq!(req.model(), "fresh-model");
    assert_eq!(req.budget.unwrap().as_usd(), 0.25);
    assert!(req.prompt.contains("after review?"));
    for private in [
        "original answer",
        "original packet",
        "my private edit",
        "raw evidence",
        "Can we ship version 1?",
        c.h.token("b1").expose(),
    ] {
        assert!(!req.prompt.contains(private));
    }
    assert_eq!(app.err(METHOD, c.params.clone()).await["code"], "conflict");
    c.release();
    let response = cli.reply(id).await;
    let brief = &response["result"];
    assert_eq!(brief["id"], c.params["id"], "{response}");
    assert_eq!(brief["state"]["state"], "pending");
    assert_eq!(brief["what"]["revision"], 2);
    let pushed = app
        .push_where("fresh card", |p| p["data"]["row"]["what"]["revision"] == 2)
        .await;
    assert_eq!(pushed["data"]["row"], *brief);
    let current = app.ok("proposals.get", c.params.clone()).await;
    let action = &current["action"];
    assert_eq!(action["payload"]["text"], "Only after the new review.");
    assert_eq!(action["payload"]["in"], c.edit["id"]);
    assert_eq!(action["packet"]["provenance"]["by"], "playbook");
    assert_eq!(action["packet"]["why_now"], "The review moved.");
    assert_eq!(action["draft"], c.original["action"]["draft"]);
    assert_eq!(action["draft"]["base_revision"], 1);
    assert_eq!(
        action["preconditions"]["not_replied_since"],
        c.edit["occurred_at"]
    );
    assert_ne!(action["payload_hash"], c.original["action"]["payload_hash"]);
    let old = json!({"id":c.params["id"], "revision":1, "payload_hash":c.original["action"]["payload_hash"]});
    assert_eq!(app.err("proposals.approve", old).await["code"], "conflict");
    assert_eq!(app.err(METHOD, c.params.clone()).await["code"], "conflict");
    assert_eq!(c.model.replies.requests().len(), 1);
    assert_eq!(c.gov.status().roles[&Role::Drafter].spent_usd, 0.125);
    c.stop().await;
}

#[tokio::test]
async fn recheck_discards_an_answer_after_another_edit_delete_or_removal() {
    for change in ["edit", "delete", "remove"] {
        let c = stale([answer()]).await;
        let mut app = c.h.app().await;
        let id = app.send(METHOD, c.params.clone()).await;
        c.started(1).await;
        if change == "remove" {
            let mut other = c.h.app().await;
            other.ok("bridges.remove", json!({"id":"b1"})).await;
            other
                .ok("bridges.register", url("b1", "B1", &c.fake.url))
                .await;
        } else {
            let mut again = c.edit.clone();
            again["text"] = json!("Another change.");
            if change == "delete" {
                again["deleted"] = json!(true);
            }
            update(&c.h, &again).await;
            if change == "edit" {
                // Back to the very same body. Its change sequence still moved.
                update(&c.h, &c.edit).await;
            }
        }
        c.release();
        let result = app.reply(id).await;
        assert_eq!(result["error"]["code"], "conflict", "{change} {result}");
        let after = app.ok("proposals.get", c.params.clone()).await;
        assert_eq!(after["brief"]["what"]["revision"], 1);
        if change != "edit" {
            assert_eq!(app.err(METHOD, c.params.clone()).await["code"], "conflict");
        }
        assert_eq!(c.model.replies.requests().len(), 1);
        assert_eq!(c.gov.status().roles[&Role::Drafter].spent_usd, 0.125);
        c.stop().await;
    }
}

#[tokio::test]
async fn recheck_checks_settings_and_evidence_after_admission_before_spending() {
    let c = stale([answer()]).await;
    let mut app = c.h.app().await;
    for change_settings in [true, false] {
        let permit = c.gov.permit(Role::Drafter, None).await.unwrap();
        let id = app.send(METHOD, c.params.clone()).await;
        until("waiting for admission", async || {
            c.gov.status().roles[&Role::Drafter].queued == 1
        })
        .await;
        if change_settings {
            settings(&mut c.h.app().await, "different-model").await;
        } else {
            let mut again = c.edit.clone();
            again["text"] = json!("Is next week better?");
            update(&c.h, &again).await;
        }
        permit.finish(Outcome::NothingRan).await.unwrap();
        let result = app.reply(id).await;
        assert_eq!(result["error"]["code"], "conflict", "{result}");
        assert!(c.model.replies.requests().is_empty());
        assert_eq!(c.gov.status().roles[&Role::Drafter].spent_usd, 0.0);
    }
    c.release();
    let brief = app.ok(METHOD, c.params.clone()).await;
    assert_eq!(brief["what"]["revision"], 2);
    let (req, _) = &c.model.replies.requests()[0];
    assert_eq!(req.model(), "different-model");
    assert!(req.prompt.contains("Is next week better?"));
    c.stop().await;
}

#[tokio::test]
async fn recheck_never_retries_invalid_output_or_failure_and_a_half_close_receives_the_explicit_retry()
 {
    let c = stale([
        FakeInference::value(json!({"text":"bogus","why_now":"bogus","broadcast":true})),
        Err(InferenceError::Spawn("private diagnostic".into())),
        FakeInference::value(json!({"decline":true})),
        answer(),
    ])
    .await;
    let mut app = c.h.app().await;
    let missing = json!({"id":"prop_01JFP000000000000000000003"});
    let missing = app.err(METHOD, missing).await;
    assert_eq!(missing["code"], "not_found", "{missing}");
    for n in 1..=3 {
        c.release();
        let err = app.err(METHOD, c.params.clone()).await;
        assert_eq!(err["code"], "unavailable", "{err}");
        assert!(!err.to_string().contains("private diagnostic"));
        assert_eq!(c.model.replies.requests().len(), n);
        let after = app.ok("proposals.get", c.params.clone()).await;
        assert_eq!(after["brief"]["state"]["state"], "stale");
        assert_eq!(after["action"], c.original["action"]);
    }
    let id = app.send(METHOD, c.params.clone()).await;
    app.half_close().await;
    c.started(4).await;
    c.release();
    assert_eq!(app.reply(id).await["result"]["what"]["revision"], 2);
    c.stop().await;
}

#[tokio::test]
async fn recheck_cannot_duplicate_a_lost_reply_and_preserves_pending_across_restart() {
    let mut c = stale([answer()]).await;
    let mut app = c.h.app().await;
    app.apply_autonomy(
        json!({"op": "set", "bridge":"b1","kind":"message.reply","level":"countdown","seconds":60}),
    )
    .await;
    app.send(METHOD, c.params.clone()).await;
    c.started(1).await;
    drop(app);
    let mut observer = c.h.client("armctl").await;
    observer.ok("subscribe", json!({"topic":"inbox"})).await;
    assert_eq!(
        observer.err(METHOD, c.params.clone()).await["code"],
        "conflict"
    );
    c.release();
    observer
        .push_where("committed after disconnect", |p| {
            p["data"]["row"]["what"]["revision"] == 2
        })
        .await;
    assert_eq!(
        observer.err(METHOD, c.params.clone()).await["code"],
        "conflict"
    );
    assert_eq!(c.model.replies.requests().len(), 1);
    drop((observer, c.gov));
    c.h.restart().await;
    let saved = c.h.app().await.ok("proposals.get", c.params).await;
    assert_eq!(saved["brief"]["what"]["revision"], 2);
    assert_eq!(saved["brief"]["state"]["state"], "pending");
    assert!(c.fake.action_calls().is_empty());
    c.h.stop().await;
}

#[tokio::test]
async fn recheck_timeout_releases_admission_and_cannot_write_late() {
    let c = stale([answer(), answer()]).await;
    let mut app = c.h.app().await;
    let id = app.send(METHOD, c.params.clone()).await;
    c.started(1).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    let result = app.reply(id).await;
    assert_eq!(result["error"]["code"], "unavailable", "{result}");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    let current = app.ok("proposals.get", c.params.clone()).await;
    assert_eq!(current["brief"]["state"]["state"], "stale");
    c.release();
    assert_eq!(
        app.ok(METHOD, c.params.clone()).await["what"]["revision"],
        2
    );
    assert_eq!(c.model.replies.requests().len(), 2);
    c.stop().await;
}

#[tokio::test]
async fn recheck_shutdown_cancels_generation_and_recovers_the_charge_without_a_revision() {
    let mut c = stale([answer()]).await;
    let mut app = c.h.app().await;
    let id = app.send(METHOD, c.params.clone()).await;
    c.started(1).await;
    drop(c.gov);
    tokio::time::timeout(Duration::from_secs(4), c.h.stop())
        .await
        .unwrap();
    assert_eq!(app.reply(id).await["error"]["code"], "unavailable");
    c.model.release.notify_one();
    c.h.restart().await;
    let saved = c.h.app().await.ok("proposals.get", c.params).await;
    assert_eq!(saved["brief"]["state"]["state"], "stale");
    let ledger =
        c.h.daemon()
            .store()
            .call(|s| s.ledger_since(jiff::Timestamp::UNIX_EPOCH.into()))
            .await
            .unwrap();
    let row = ledger
        .iter()
        .find(|r| r.reservation.most == Some(250_000))
        .unwrap();
    let charge = row.charge.unwrap();
    assert!(charge.failed && charge.estimated);
    assert_eq!(charge.usd, 250_000);
    assert!(c.fake.action_calls().is_empty());
    c.h.stop().await;
}

#[tokio::test]
async fn recheck_shutdown_cancels_a_queued_request_before_it_can_spend() {
    let mut c = stale([answer()]).await;
    let permit = c.gov.permit(Role::Drafter, None).await.unwrap();
    let mut app = c.h.app().await;
    let id = app.send(METHOD, c.params.clone()).await;
    until("waiting for admission", async || {
        c.gov.status().roles[&Role::Drafter].queued == 1
    })
    .await;
    let observe = async {
        assert_eq!(app.reply(id).await["error"]["code"], "unavailable");
        assert_eq!(c.gov.status().roles[&Role::Drafter].queued, 0);
        permit.finish(Outcome::NothingRan).await.unwrap();
        drop(c.gov);
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(c.h.stop(), observe);
    })
    .await
    .unwrap();
    assert!(c.model.replies.requests().is_empty());
}

#[tokio::test]
async fn recheck_sends_matching_guidance_checks_rule_changes_at_preflight_and_counts_applied_on_commit()
 {
    let c = stale([FakeInference::value(json!({"decline": true})), answer()]).await;
    let mut app = c.h.app().await;

    let r_match = app
        .ok(
            "rules.add",
            json!({"name":"Keep replies short.","does":{"does":"guide","bridge":"b1"},"enabled":true}),
        )
        .await;
    let r_other = app
        .ok(
            "rules.add",
            json!({"name":"Other bridge rule.","does":{"does":"guide","bridge":"b2"},"enabled":true}),
        )
        .await;
    app.ok("memories.add", json!({"text":"I lead payments."}))
        .await;

    let applied_of = async |app: &mut common::api::Client, id: &str| -> u64 {
        let book = app.ok("rules.list", json!({})).await;
        book["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()["applied"]
            .as_u64()
            .unwrap()
    };

    // 1) A declined redraft never commits and never increments applied.
    c.release();
    assert_eq!(
        app.err(METHOD, c.params.clone()).await["code"],
        "unavailable"
    );
    assert_eq!(
        applied_of(&mut app, r_match["id"].as_str().unwrap()).await,
        0
    );
    assert_eq!(
        applied_of(&mut app, r_other["id"].as_str().unwrap()).await,
        0
    );

    // 2) Changing a guide rule while queued for admission triggers preflight conflict before spend.
    let permit = c.gov.permit(Role::Drafter, None).await.unwrap();
    let req_id = app.send(METHOD, c.params.clone()).await;
    until("waiting for admission", async || {
        c.gov.status().roles[&Role::Drafter].queued == 1
    })
    .await;
    let mut other = c.h.app().await;
    let r_all = other
        .ok(
            "rules.add",
            json!({"name":"No emoji in replies.","does":{"does":"guide"},"enabled":true}),
        )
        .await;
    drop(other);
    permit.finish(Outcome::NothingRan).await.unwrap();
    let res = app.reply(req_id).await;
    assert_eq!(res["error"]["code"], "conflict", "{res}");
    assert_eq!(c.model.replies.requests().len(), 1);
    assert_eq!(
        applied_of(&mut app, r_match["id"].as_str().unwrap()).await,
        0
    );
    assert_eq!(applied_of(&mut app, r_all["id"].as_str().unwrap()).await, 0);

    // 3) Succeeding redraft delivers GUIDANCE before DATA and increments applied once atomically.
    c.release();
    let brief = app.ok(METHOD, c.params.clone()).await;
    assert_eq!(brief["what"]["revision"], 2);
    let (req, _) = &c.model.replies.requests()[1];
    assert!(req.system_prompt.contains("GUIDANCE"));
    let lines: Vec<&str> = req.prompt.lines().collect();
    assert_eq!(lines.len(), 7, "{}", req.prompt);
    assert!(lines[1].starts_with("<<<GUIDANCE "));
    assert!(lines[4].starts_with("<<<DATA "));
    let g_json: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(
        g_json["rules"],
        json!(["Keep replies short.", "No emoji in replies."])
    );
    assert_eq!(g_json["memories"], json!(["I lead payments."]));
    assert!(!lines[5].contains("Keep replies short."));
    assert!(!lines[5].contains("I lead payments."));

    assert_eq!(
        applied_of(&mut app, r_match["id"].as_str().unwrap()).await,
        1
    );
    assert_eq!(applied_of(&mut app, r_all["id"].as_str().unwrap()).await, 1);
    assert_eq!(
        applied_of(&mut app, r_other["id"].as_str().unwrap()).await,
        0
    );
    c.stop().await;
}
