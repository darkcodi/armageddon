//! The private sent-message queue, through v1, triage and the real governor.
//! The only scripted answer is a selection of opaque handles from the prompt.
use super::*;
use armageddon_agents::fake::Answer;
use armageddon_agents::governor::Outcome;
use armageddon_agents::playbook::commitments::AdmittedCommitments;
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::{Inference, InferenceRequest, Role};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::timeout;

const WORDS: &str = "I'll review PAY-42 by tomorrow.";

#[derive(Default, Clone)]
struct Scripted {
    calls: FakeInference,
    release: Arc<Notify>,
    answer: Arc<std::sync::Mutex<Option<Value>>>,
}

impl Inference for Scripted {
    fn generate_json(&self, _: InferenceRequest, _: Value) -> BoxFuture<'_, Answer> {
        panic!("a sent message should never reach generic inference")
    }

    fn admitted_commitments(&self, req: AdmittedCommitments) -> BoxFuture<'_, Answer> {
        Box::pin(async move {
            let _ = self.calls.admitted_commitments(req).await;
            let (request, _) = self.calls.requests().pop().unwrap();
            assert_eq!(request.role, Role::Summarize);
            let data: Value =
                serde_json::from_str(request.prompt.lines().find(|s| s.starts_with('[')).unwrap())
                    .unwrap();
            self.release.notified().await;
            FakeInference::value(
                self.answer
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap_or_else(|| json!({"commitments":data})),
            )
        })
    }
}

struct Case {
    h: Harness,
    fake: Fake,
    at: jiff::Timestamp,
    id: Value,
    script: Scripted,
}

impl Case {
    async fn seed() -> Self {
        let at = jiff::Timestamp::now();
        let h = Harness::start(Options {
            timer: Arc::new(ManualTimer::new(at)),
            dev: true,
            ..Default::default()
        })
        .await;
        let fake = Fake::start().await;
        let mut app = h.app().await;
        app.ok("bridges.register", url("b1", "Private", &fake.url))
            .await;
        hello(&h, &fake).await;
        let mut first = common::event(1);
        first["occurred_at"] = json!(at.to_string());
        first["actor"] = json!({"id":"Dana","name":"Dana"});
        first["url"] = json!("https://private.invalid/thread");
        push(&h, &[first]).await;
        let link = app.select_link("https://private.invalid/thread").await;
        let head = app
            .ok(
                "workstreams.create",
                json!({"key":"p","title":"Private","links":[link]}),
            )
            .await;
        Self {
            h,
            fake,
            at,
            id: head["id"].clone(),
            script: Scripted::default(),
        }
    }

    async fn start(&mut self, enabled: bool) -> Governor {
        self.h.stop().await;
        let mut config = self.h.config();
        let launcher = Arc::new(FakeLauncher::new(self.h.root.path()));
        let script = self.script.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let make = Box::new(move |gov: Governor| {
            tx.send(gov.clone()).ok();
            Drivers {
                runtime: Arc::new(GovernedRuntime::new(FakeRuntime::new([]), gov.clone())),
                inference: Arc::new(GovernedInference::new(script, gov)),
                launcher,
            }
        });
        config.tuning.agents = Some(if enabled {
            Config::InjectedCommitments(make)
        } else {
            Config::Injected(make)
        });
        self.h.running = Some(Daemon::start(config).await.unwrap());
        self.h.base = format!("http://{}", self.h.daemon().local_addr());
        hello(&self.h, &self.fake).await;
        rx.await.unwrap()
    }

    fn sent(&self, n: u32) -> Value {
        let mut e = common::event(n);
        e["occurred_at"] = json!(self.at.to_string());
        e["subject"] = json!("slack:msg:D1:1.0");
        e["kind"] = json!("message.thread_reply");
        e["actor"] = json!({"id":"me","name":"Me","is_me":true});
        e["text"] = json!(WORDS);
        e
    }

    async fn calls(&self, n: usize) {
        until("a claimed batch", async || {
            self.script.calls.requests().len() >= n
        })
        .await;
        assert_eq!(self.script.calls.requests().len(), n);
    }

    fn answer(&self, value: Value) {
        *self.script.answer.lock().unwrap() = Some(value);
        self.script.release.notify_one();
    }

    async fn queue_empty(&self) -> bool {
        self.h
            .daemon()
            .store()
            .call(|s| Ok(s.commitment_work(None, 1).unwrap().is_none()))
            .await
            .unwrap()
    }

    async fn detail(&self) -> Value {
        self.h
            .app()
            .await
            .ok("workstreams.get", json!({"id":self.id}))
            .await
    }

    async fn quiet(self) {
        assert!(self.fake.requests().is_empty() && self.fake.action_calls().is_empty());
        assert_eq!(
            self.h.app().await.ok("agents.list", json!({})).await,
            json!({"sessions":[]})
        );
        self.h.stop_now().await;
    }
}

async fn hello(h: &Harness, fake: &Fake) {
    let mut hello = common::hello(&fake.url);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind":"message.reply","label":"Reply","payload_schema":null,"preconditions":[]}),
    );
    hello["account"] = json!({"id":"me"});
    hello["event_kinds"] = json!(["message.dm", "message.thread_reply"]);
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn mine_crosses_the_cursor_once_and_settlement_refreshes_the_unchanged_head() {
    let mut c = Case::seed().await;
    c.start(true).await;
    let mut filtered = c.sent(2);
    filtered["text"] = json!("Maybe I'll review by tomorrow.");
    push(&c.h, &[filtered, c.sent(3)]).await;
    until("the committed range", async || {
        cursor(&c.h).await == Some(3)
    })
    .await;
    c.calls(1).await;
    let prompt = &c.script.calls.requests()[0].0.prompt;
    assert!(prompt.contains(WORDS) && !prompt.contains("Maybe") && !prompt.contains("Dana"));
    let before = c.detail().await;
    assert!(before.get("commitments").is_none());
    let mut sub = c.h.app().await;
    sub.ok("subscribe", json!({"topic":"workstreams"})).await;
    c.script.release.notify_one();
    let change = timeout(Duration::from_secs(5), sub.push()).await.unwrap();
    assert_eq!(change["data"]["workstream"], before["head"]);
    let after = c.detail().await;
    assert_eq!(after["head"], before["head"]);
    assert_eq!(after["commitments"].as_array().unwrap().len(), 1);
    let row = &after["commitments"][0];
    assert_eq!(row["text"], WORDS);
    assert!(row.get("to").is_none());
    let due =
        c.at.to_zoned_datetime(jiff::tz::TimeZone::system())
            .date()
            .tomorrow()
            .unwrap();
    assert_eq!(row["due"], due.to_string());
    let ledger =
        c.h.daemon()
            .store()
            .call(|s| s.ledger_since(jiff::Timestamp::UNIX_EPOCH.into()))
            .await
            .unwrap();
    assert_eq!(ledger.len(), 1);
    assert!(ledger[0].reservation.session.is_none());
    assert!(!ledger[0].charge.unwrap().failed);
    drop(sub);
    c.start(true).await;
    let (status, _) =
        c.h.push("b1", "/v1/events", &json!({"events":[c.sent(3)]}))
            .await;
    assert_eq!(status, 200);
    push(&c.h, &[c.sent(4)]).await;
    c.calls(2).await;
    assert_eq!(c.detail().await["commitments"], after["commitments"]);

    // Reopening before the held call finishes cannot revive its claim.
    // The previously published promise remains part of the history.
    for state in ["archived", "next"] {
        c.h.app()
            .await
            .ok("workstreams.set_state", json!({"id":c.id,"state":state}))
            .await;
    }
    c.script.release.notify_one();
    push(&c.h, &[c.sent(5)]).await;
    c.calls(3).await;
    assert_eq!(c.detail().await["commitments"], after["commitments"]);
    c.quiet().await;
}

#[tokio::test]
async fn ordinary_injection_does_not_queue_or_backfill_sent_messages() {
    let mut c = Case::seed().await;
    c.start(false).await;
    push(&c.h, &[c.sent(2)]).await;
    until("ordinary cursor", async || cursor(&c.h).await == Some(2)).await;
    assert!(c.queue_empty().await);
    assert!(c.script.calls.requests().is_empty());
    c.start(true).await;
    let mut fresh = c.sent(3);
    fresh["text"] = json!("I'll deliver the report tomorrow.");
    push(&c.h, &[fresh]).await;
    c.calls(1).await;
    let prompt = &c.script.calls.requests()[0].0.prompt;
    assert!(prompt.contains("deliver the report") && !prompt.contains(WORDS));
    c.quiet().await;
}

#[tokio::test]
async fn shutdown_resumes_unclaimed_work_only_and_never_repeats_a_claim() {
    let mut c = Case::seed().await;
    let gov = c.start(true).await;
    let permit = gov.permit(Role::Summarize, None).await.unwrap();
    push(&c.h, &[c.sent(2)]).await;
    until("selection waiting for a permit", async || {
        gov.status().roles[&Role::Summarize].queued == 1
    })
    .await;
    assert!(!c.queue_empty().await);
    // Our test governor holds a ledger handle. Release it as soon as
    // shutdown cancels the queue, so the writer can join normally.
    timeout(Duration::from_secs(5), async {
        tokio::join!(c.h.stop(), async move {
            until("cancelled admission", async || {
                gov.status().roles[&Role::Summarize].queued == 0
            })
            .await;
            drop(permit);
            drop(gov);
        });
    })
    .await
    .unwrap();
    assert!(c.script.calls.requests().is_empty());
    c.start(true).await;
    c.calls(1).await;
    assert!(c.queue_empty().await);
    let mut later = c.sent(3);
    later["text"] = json!("I will write the report tomorrow.");
    push(&c.h, &[later]).await;
    until("second durable work item", async || !c.queue_empty().await).await;
    timeout(Duration::from_secs(5), c.h.stop()).await.unwrap();
    c.start(true).await;
    c.calls(2).await;
    let prompt = &c.script.calls.requests()[1].0.prompt;
    assert!(prompt.contains("write the report") && !prompt.contains(WORDS));
    assert!(c.detail().await.get("commitments").is_none());
    c.quiet().await;
}

#[tokio::test]
async fn after_capacity_a_settings_change_or_closed_workstream_refuses_the_call() {
    for close in [false, true] {
        let mut c = Case::seed().await;
        let gov = c.start(true).await;
        let permit = gov.permit(Role::Summarize, None).await.unwrap();
        push(&c.h, &[c.sent(2)]).await;
        until("a waiting reservation", async || {
            gov.status().roles[&Role::Summarize].queued == 1
        })
        .await;
        let mut app = c.h.app().await;
        if close {
            app.ok("workstreams.set_state", json!({"id":c.id,"state":"done"}))
                .await;
        } else {
            let mut settings = app.ok("agents.settings_get", json!({})).await;
            let role = settings["roles"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|r| r["role"] == "summarize")
                .unwrap();
            role["model"] = json!("changed-model");
            app.ok("agents.settings_put", json!({"settings":settings}))
                .await;
        }
        permit.finish(Outcome::NothingRan).await.unwrap();
        until("a retired batch", async || {
            c.queue_empty().await
                && gov.status().roles[&Role::Summarize].queued == 0
                && gov.status().roles[&Role::Summarize].running == 0
        })
        .await;
        drop(gov);
        assert!(c.script.calls.requests().is_empty());
        assert!(c.detail().await.get("commitments").is_none());
        c.quiet().await;
    }
}

#[tokio::test]
async fn edited_claim_malformed_answer_and_decline_leave_manual_entries_alone() {
    let mut c = Case::seed().await;
    c.start(true).await;
    let mut app = c.h.app().await;
    app.ok(
        "commitments.add",
        json!({"workstream":c.id,"text":"Hand written"}),
    )
    .await;
    let manual = c.detail().await["commitments"].clone();
    push(&c.h, &[c.sent(2)]).await;
    c.calls(1).await;
    let mut edited = c.sent(2);
    edited["text"] = json!("I'll review PAY-42 today.");
    let (status, result) =
        c.h.push("b1", "/v1/events", &json!({"events":[edited]}))
            .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["updated"], 1);
    c.script.release.notify_one();
    for (n, answer) in [
        (3, json!({"commitments":[{"handle":"invented"}]})),
        (4, json!({"commitments":[]})),
    ] {
        let mut e = c.sent(n);
        e["text"] = json!(format!("I'll review item {n} tomorrow."));
        push(&c.h, &[e]).await;
        c.calls(n as usize - 1).await;
        let prompt = c.script.calls.requests().pop().unwrap().0.prompt;
        assert!(prompt.contains(&format!("item {n}")) && !prompt.contains("PAY-42"));
        c.answer(answer);
    }
    // A new reservation proves the earlier decisions have left the serial worker.
    push(&c.h, &[c.sent(5)]).await;
    c.calls(4).await;
    assert_eq!(c.detail().await["commitments"], manual);
    c.quiet().await;
}

// The fixture explicitly approves one reply to the private fake. Extraction
// must neither post another nor ask for recipient evidence over the bridge.
async fn approved_reply(c: &Case, late: bool, posted: &str) {
    use armageddon_proto::local_api::proposals::{Proposal, What};
    use common::fake::ActionAnswer;
    let answer = ActionAnswer::Json(
        200,
        json!({"status":"final","outcome":{
            "type":"action","idempotency_key":"$key","status":"succeeded",
            "at":c.at.to_string(),"receipt":{"ref":posted},"error":null
        }}),
    );
    c.fake.answer_post(if late {
        ActionAnswer::Held(Box::new(answer))
    } else {
        answer
    });
    let mut app = c.h.app().await;
    let result = app.ok("dev.propose",json!({
        "context":{"events":["slack:msg:D1:1.0"]},
        "key":"reply", "workstream":{"target":"existing","id":c.id},
        "bridge":"b1","kind":"message.reply","payload":{"in":"slack:msg:D1:1.0","text":WORDS},
        "packet":{"why_now":"A fixture","provenance":{"by":"dev"},"prepared_at":c.at.to_string()}
    })).await;
    let id = &result["proposal"];
    let proposal: Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id":id})).await).unwrap();
    let What::Action(brief) = &proposal.brief.what else {
        panic!("expected a reply")
    };
    app.ok("proposals.approve",json!({"id":id,"revision":brief.revision,"payload_hash":proposal.payload_hash().unwrap().unwrap()})).await;
    until("one approved fixture reply", async || {
        if late {
            c.fake.action_calls().len() == 1
        } else {
            app.ok("proposals.get", json!({"id":id})).await["brief"]["state"]["state"] == "sent"
        }
    })
    .await;
}

#[tokio::test]
async fn exact_receipt_in_either_order_names_the_recipient_without_another_call() {
    for (late, exact) in [(false, true), (true, true), (false, false)] {
        let mut c = Case::seed().await;
        c.start(true).await;
        approved_reply(
            &c,
            late,
            if exact {
                "slack:msg:D1:2.0"
            } else {
                "slack:msg:D1:8.0"
            },
        )
        .await;
        push(&c.h, &[c.sent(2)]).await;
        c.calls(1).await;
        assert!(!c.script.calls.requests()[0].0.prompt.contains("Dana"));
        c.script.release.notify_one();
        until("one promise", async || {
            c.detail().await["commitments"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1)
        })
        .await;
        let before = c.detail().await;
        if late {
            assert!(before["commitments"][0].get("to").is_none());
            let mut sub = c.h.app().await;
            sub.ok("subscribe", json!({"topic":"workstreams"})).await;
            c.fake.release_actions();
            let change = timeout(Duration::from_secs(5), sub.push()).await.unwrap();
            assert_eq!(change["data"]["workstream"]["id"], c.id);
        }
        let after = c.detail().await;
        assert_eq!(after["commitments"].as_array().unwrap().len(), 1);
        let row = &after["commitments"][0];
        assert_eq!(row["id"], before["commitments"][0]["id"]);
        if exact {
            assert_eq!(row["to"]["id"], "Dana");
        } else {
            assert!(row.get("to").is_none());
        }
        assert_eq!(c.script.calls.requests().len(), 1);
        assert!(c.fake.requests().is_empty());
        assert_eq!(c.fake.action_calls().len(), 1);
        c.h.stop_now().await;
    }
}

#[tokio::test]
async fn a_filtered_page_cannot_hide_a_jira_comment_or_mix_it_with_slack() {
    let mut c = Case::seed().await;
    let jira = Fake::start().await;
    let mut app = c.h.app().await;
    app.ok("bridges.register", url("b2", "Issues", &jira.url))
        .await;
    let mut declaration = common::hello(&jira.url);
    declaration["system"] = json!("jira");
    declaration["account"] = json!({"id":"jira-me"});
    declaration["event_kinds"] = json!(["ticket.commented"]);
    let push_jira = async |h: &Harness, path: &str, data: &Value| {
        let (status, body) = h.push("b2", path, data).await;
        assert_eq!(status, 200, "{body}");
    };
    push_jira(&c.h, "/v1/hello", &declaration).await;
    let mut comment = json!({"id":"jira:comment:1","kind":"ticket.commented",
        "scope":"dms","occurred_at":c.at.to_string(),"subject":"jira:issue:PAY-3",
        "url":"https://private.invalid/PAY-3","text":"A private issue"});
    push_jira(&c.h, "/v1/events", &json!({"events":[comment]})).await;
    let link = app.select_link("https://private.invalid/PAY-3").await;
    let issue = app
        .ok(
            "workstreams.create",
            json!({"key":"issue","title":"Issue","links":[link]}),
        )
        .await;
    drop(app);
    c.start(true).await;
    push_jira(&c.h, "/v1/hello", &declaration).await;
    push(&c.h, &[c.sent(2)]).await;
    c.calls(1).await;
    let filtered: Vec<_> = (3..28)
        .map(|n| {
            let mut e = c.sent(n);
            e["text"] = json!("A question about tomorrow?");
            e
        })
        .collect();
    push(&c.h, &filtered).await;
    comment["id"] = json!("jira:comment:2");
    comment["actor"] = json!({"id":"jira-me","name":"Me","is_me":true});
    comment["text"] = json!("I will update the issue tomorrow.");
    push_jira(&c.h, "/v1/events", &json!({"events":[comment]})).await;
    push(&c.h, &[c.sent(28)]).await;
    until("the whole backlog durably queued", async || {
        cursor(&c.h).await == Some(30)
    })
    .await;
    c.answer(json!({"commitments":[]}));
    c.calls(2).await;
    let prompt = &c.script.calls.requests()[1].0.prompt;
    assert!(
        prompt.contains("update the issue")
            && !prompt.contains(WORDS)
            && !prompt.contains("question")
    );
    c.script.release.notify_one();
    c.calls(3).await;
    assert!(c.script.calls.requests()[2].0.prompt.contains(WORDS));
    let detail =
        c.h.app()
            .await
            .ok("workstreams.get", json!({"id":issue["id"]}))
            .await;
    assert_eq!(detail["commitments"][0]["text"], comment["text"]);
    assert!(detail["commitments"][0].get("to").is_none());
    assert!(c.detail().await.get("commitments").is_none());
    assert!(jira.action_calls().is_empty() && jira.requests().is_empty());
    c.quiet().await;
}
