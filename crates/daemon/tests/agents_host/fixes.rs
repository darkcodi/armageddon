//! Two local loopback bridges. Only a committed, linked pipeline can reserve
//! the two reads. Only InjectedMoves also proposes the move.

#[path = "fixes/publish.rs"]
mod publish;
use super::*;
use armageddon_core::clock::Clock;
use armageddond::links::LinksConfig;
use std::time::Duration;
use tokio::sync::OwnedSemaphorePermit;

const MR: &str = "gitlab:mr:pay/api!123";
const TICKET: &str = "jira:issue:PAY-42";
const SHA: &str = "9f2e1b7c4d8a0e3f6b1c5d9a2e7f4b0c8d3a6e15";

fn change() -> Value {
    json!({"ref":MR,"text":"Closes PAY-42.","fields":{
        "state":"opened","author":"zzz","source_branch":"fix/refund-rounding",
        "head_sha":SHA,"pipeline_status":"success"}})
}

fn issue() -> Value {
    json!({"ref":TICKET,"fields":{"status":"In Progress","assignee":"zed"}})
}

fn database(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        h.data.join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn proposals(h: &Harness) -> i64 {
    database(h)
        .query_row("SELECT count(*) FROM proposals", [], |r| r.get(0))
        .unwrap()
}

struct Case {
    before: i64,
    h: Harness,
    git: Fake,
    jira: Fake,
    timer: Arc<ManualTimer>,
    model: FakeInference,
    record: Record,
}

fn declaration(fake: &Fake, id: &str) -> Value {
    let mut body = common::hello(&fake.url);
    body["limits"] = json!({"max_in_flight":1});
    body["request_kinds"] = json!([{"kind":"object"},{"kind":"test.ping"}]);
    let project = if id == "b1" {
        body["system"] = json!("gitlab");
        body["account"] = json!({"id":"U0ZZZ","name":"zzz"});
        body["event_kinds"] = json!([
            "change.opened",
            "change.updated",
            "pipeline.succeeded",
            "pipeline.failed"
        ]);
        "project:pay/api"
    } else {
        body["system"] = json!("jira");
        body["account"] = json!({"id":"557058:zed","name":"zed"});
        body["event_kinds"] = json!(["ticket.assigned", "ticket.transitioned"]);
        body["action_kinds"].as_array_mut().unwrap().push(
            json!({"kind":"ticket.transition","label":"Move","preconditions":["exists","ticket_status"]})
        );
        "project:PAY"
    };
    body["scopes"] =
        json!([{"id":project,"label":"Project","kind":"project","interval_seconds":300}]);
    body
}

async fn hello(h: &Harness, fake: &Fake, id: &str) {
    let body = declaration(fake, id);
    let (code, reply) = h.push(id, "/v1/hello", &body).await;
    assert_eq!(code, 200, "{reply}");
}

impl Case {
    async fn seed() -> Self {
        let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
        let h = Harness::start(Options {
            timer: timer.clone(),
            links: LinksConfig {
                max_open_requests: 1,
                ..Default::default()
            },
            ..Default::default()
        })
        .await;
        let git = Fake::start().await;
        let jira = Fake::start().await;
        let mut app = h.app().await;
        for (id, fake) in [("b1", &git), ("b2", &jira)] {
            app.ok("bridges.register", url(id, id, &fake.url)).await;
            hello(&h, fake, id).await;
        }
        let at = timer.now().to_string();
        let opening = json!({
            "id":MR,"subject":MR,"kind":"change.opened","scope":"project:pay/api",
            "occurred_at":at,"refs":[TICKET],"actor":{"id":"U0ZZZ","name":"zzz","is_me":true},
            "url":"https://private.invalid/mr","fields":{"head_sha":SHA}
        });
        push(&h, &[opening]).await;
        let ticket = json!({
            "id":"jira:changelog:PAY-42:40210","subject":TICKET,"kind":"ticket.assigned",
            "scope":"project:PAY","occurred_at":at,"fields":{"assignee":"zed"},
            "url":"https://private.invalid/ticket"
        });
        let (status, reply) = h
            .push("b2", "/v1/events", &json!({"events":[ticket]}))
            .await;
        assert_eq!(status, 200, "{reply}");
        let links = [
            app.select_link("https://private.invalid/mr").await,
            app.select_link("https://private.invalid/ticket").await,
        ];
        app.ok(
            "workstreams.create",
            json!({"title":"Refunds","key":"fix","links":links}),
        )
        .await;
        timer.advance(Duration::from_secs(1));
        Self {
            before: proposals(&h),
            h,
            git,
            jira,
            timer,
            model: FakeInference::default(),
            record: Record::default(),
        }
    }

    async fn start(&mut self) {
        self.start_with(Config::InjectedFixes).await;
    }

    async fn start_with(
        &mut self,
        wrap: fn(Box<dyn FnOnce(Governor) -> Drivers + Send>) -> Config,
    ) {
        self.h.stop().await;
        let mut config = self.h.config();
        let launcher = Arc::new(FakeLauncher::new(self.h.root.path()));
        let model = self.model.clone();
        let runtime = FakeRuntime::new([]);
        self.record = runtime.record();
        config.tuning.agents = Some(wrap(Box::new(move |gov| Drivers {
            runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
            inference: Arc::new(GovernedInference::new(model, gov)),
            launcher,
        })));
        self.h.running = Some(Daemon::start(config).await.unwrap());
        self.h.base = format!("http://{}", self.h.daemon().local_addr());
    }

    async fn running() -> Self {
        let mut c = Self::seed().await;
        c.start().await;
        hello(&c.h, &c.git, "b1").await;
        hello(&c.h, &c.jira, "b2").await;
        c
    }

    fn pipeline(&self) -> Value {
        let id = "gitlab:pipeline:pay/api#5531";
        json!({"id":id,"subject":id,"kind":"pipeline.succeeded","scope":"project:pay/api",
            "actor":{"id":"U0ZZZ","name":"zzz","is_me":true},"refs":[MR],
            "occurred_at":self.timer.now().to_string(),
            "fields":{"status":"success","ref":"fix/refund-rounding","sha":SHA}})
    }

    async fn trigger(&self) {
        push(&self.h, &[self.pipeline()]).await;
        until("the pipeline cursor", async || {
            cursor(&self.h).await == Some(3)
        })
        .await;
    }

    fn stage(&self) -> (String, Option<String>) {
        database(&self.h)
            .query_row(
                "SELECT stage,waiting FROM fix_intake ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn assert_no_intake(&self) {
        let count: i64 = database(&self.h)
            .query_row("SELECT count(*) FROM fix_intake", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    async fn wait(&self, stage: &str) {
        until(stage, async || self.stage().0 == stage).await;
    }

    async fn hold(&self, bridge: &str) -> OwnedSemaphorePermit {
        self.h
            .daemon()
            .registry()
            .links()
            .action_caller(&bridge.try_into().unwrap())
            .unwrap()
            .permits
            .acquire_owned()
            .await
            .unwrap()
    }

    async fn outcome(&self, bridge: &str, id: &Value, result: Value) {
        let (status, body) = self
            .h
            .push(
                bridge,
                "/v1/outcomes",
                &json!({"outcomes":[{
                    "type":"request","request_id":id,"status":"completed",
                    "at":self.timer.now().to_string(),"result":result
                }]}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }

    async fn ask(&self, bridge: Option<&str>) {
        let mut app = self.h.app().await;
        let mut settings = app.ok("agents.settings_get", json!({})).await;
        settings["investigator_ask"] = json!(bridge.into_iter().collect::<Vec<_>>());
        app.ok("agents.settings_put", json!({"settings":settings}))
            .await;
    }

    async fn finish(self, git: usize, jira: usize) {
        self.finish_with(git, jira, 0, 0).await;
    }

    async fn finish_with(self, git: usize, jira: usize, cards: i64, posts: usize) {
        assert_eq!(self.git.requests().len(), git);
        assert_eq!(self.jira.requests().len(), jira);
        assert!(self.git.action_calls().is_empty());
        assert_eq!(self.jira.action_calls().len(), posts);
        assert!(self.git.puts().is_empty() && self.jira.puts().is_empty());
        assert!(self.record.actions().is_empty() && self.model.requests().is_empty());
        assert_eq!(proposals(&self.h), self.before + cards);
        assert_eq!(
            self.h.app().await.ok("agents.list", json!({})).await,
            json!({"sessions":[]})
        );
        self.h.stop_now().await;
    }
}

async fn object(fake: &Fake, target: &str) -> Value {
    until("one exact read", async || !fake.requests().is_empty()).await;
    let q: Value = serde_json::from_slice(fake.requests().last().unwrap()).unwrap();
    assert_eq!(q["kind"], "object");
    assert_eq!(q["params"], json!({"ref":target}));
    q["request_id"].clone()
}

#[tokio::test]
async fn both_checked_objects_follow_the_committed_pipeline_once_and_stop_at_ready() {
    let c = Case::running().await;
    c.trigger().await;
    let first = object(&c.git, MR).await;
    assert!(c.jira.requests().is_empty());
    assert_eq!(json!(c.stage().1), first);
    c.outcome("b1", &first, change()).await;
    let second = object(&c.jira, TICKET).await;
    assert_ne!(first, second);
    assert_eq!(json!(c.stage().1), second);
    c.outcome("b2", &second, issue()).await;
    c.wait("ready").await;
    let ready =
        c.h.daemon()
            .store()
            .call(|s| s.ready_fixes(None, 2))
            .await
            .unwrap();
    assert_eq!(ready.len(), 1);
    c.outcome("b1", &first, change()).await;
    c.outcome("b2", &second, issue()).await;
    let (status, body) =
        c.h.push("b1", "/v1/events", &json!({"events":[c.pipeline()]}))
            .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["duplicates"], 1);
    assert_eq!(c.stage().0, "ready");
    c.finish(1, 1).await;
}

#[tokio::test]
async fn a_result_cannot_redirect_the_jira_read() {
    let c = Case::running().await;
    let mut wrong = change();
    wrong["text"] = json!("Closes PAY-41.");
    *c.git.state.final_outcome.lock().unwrap() = Some(json!({
        "status":"completed","at":c.timer.now().to_string(),"result":wrong
    }));
    c.trigger().await;
    c.wait("stale").await;
    c.finish(1, 0).await;
}

#[tokio::test]
async fn inline_settlement_uses_writer_time_after_the_result_check() {
    let c = Case::running().await;
    // Keep the inline answer waiting for its check after HTTP has
    // released the only permit. Only then move the local clock.
    let id = "b1".try_into().unwrap();
    let check =
        c.h.daemon()
            .registry()
            .links()
            .check_turn(&id)
            .await
            .unwrap();
    c.git.hold(true);
    *c.git.state.final_outcome.lock().unwrap() = Some(json!({
        "status":"completed","at":c.timer.now().to_string(),"result":change()
    }));
    c.trigger().await;
    let first = object(&c.git, MR).await;
    c.git.hold(false);
    let _released = tokio::time::timeout(Duration::from_secs(5), c.hold("b1"))
        .await
        .unwrap();
    c.timer.advance(Duration::from_secs(1));
    let settled = c.timer.now();
    drop(check);
    object(&c.jira, TICKET).await;
    let request = serde_json::from_value(first).unwrap();
    let row =
        c.h.daemon()
            .store()
            .call(move |s| s.request(&request))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.finished_at.unwrap().as_jiff(), settled);
    c.finish(1, 1).await;
}

#[tokio::test]
async fn either_ask_gate_invalidates_a_queued_read_even_after_regrant() {
    for (bridge, second) in [("b2", false), ("b1", true)] {
        let c = Case::running().await;
        let target = if second { "b2" } else { "b1" };
        let held = c.hold(target).await;
        c.trigger().await;
        if second {
            let first = object(&c.git, MR).await;
            c.outcome("b1", &first, change()).await;
        }
        c.wait("waiting").await;
        c.ask(Some(bridge)).await;
        c.ask(None).await;
        c.wait("stale").await;
        // Revocation drains the old reservation without needing a permit.
        until("withdrawn reservation", async || {
            c.h.daemon()
                .store()
                .call(move |s| s.open_requests(&target.try_into().unwrap()))
                .await
                .unwrap()
                == 0
        })
        .await;
        drop(held);
        c.finish(usize::from(second), 0).await;
    }
}

#[tokio::test]
async fn a_push_winning_before_the_permit_cannot_post_the_old_request() {
    let c = Case::running().await;
    let held = c.hold("b1").await;
    c.trigger().await;
    c.wait("waiting").await;
    let first = json!(c.stage().1.unwrap());
    c.outcome("b1", &first, change()).await;
    let second = object(&c.jira, TICKET).await;
    drop(held);
    c.outcome("b2", &second, issue()).await;
    c.wait("ready").await;
    c.finish(0, 1).await;
}

#[tokio::test]
async fn ordinary_expiry_releases_capacity_and_a_late_object_cannot_reopen_a_fix() {
    let c = Case::running().await;
    c.h.daemon()
        .registry()
        .links()
        .request(
            &"b1".try_into().unwrap(),
            "test.ping".try_into().unwrap(),
            serde_json::Map::new(),
            c.timer
                .now()
                .checked_add(jiff::SignedDuration::from_secs(30))
                .unwrap(),
        )
        .await
        .unwrap();
    until("manual request", async || c.git.requests().len() == 1).await;
    c.trigger().await;
    c.wait("work").await;
    c.timer.advance(Duration::from_secs(31));
    until("second call", async || c.git.requests().len() == 2).await;
    let first = object(&c.git, MR).await;
    c.timer.advance(Duration::from_secs(601));
    c.wait("expired").await;
    c.outcome("b1", &first, change()).await;
    assert_eq!(c.stage().0, "expired");
    c.finish(2, 0).await;
}

#[tokio::test]
async fn shutdown_cancels_the_permit_wait_and_startup_never_reposts_a_reservation() {
    let mut c = Case::running().await;
    let held = c.hold("b1").await;
    c.trigger().await;
    c.wait("waiting").await;
    let reserved = c.stage();
    tokio::time::timeout(Duration::from_secs(5), c.h.stop())
        .await
        .unwrap();
    drop(held);
    c.start().await;
    hello(&c.h, &c.git, "b1").await;
    assert_eq!(c.stage(), reserved);
    c.timer.advance(Duration::from_secs(601));
    c.wait("expired").await;
    c.finish(0, 0).await;
}

#[tokio::test]
async fn startup_resumes_only_the_ticket_after_settlement_while_agents_are_off() {
    let mut c = Case::running().await;
    c.trigger().await;
    let first = object(&c.git, MR).await;
    c.h.restart().await;
    hello(&c.h, &c.git, "b1").await;
    hello(&c.h, &c.jira, "b2").await;
    c.outcome("b1", &first, change()).await;
    assert_eq!(c.stage().0, "work");
    assert!(c.jira.requests().is_empty());
    c.start().await;
    c.wait("waiting").await;
    assert!(
        c.jira.requests().is_empty(),
        "cached hello cannot authorize a post"
    );
    hello(&c.h, &c.git, "b1").await;
    hello(&c.h, &c.jira, "b2").await;
    let second = object(&c.jira, TICKET).await;
    c.outcome("b2", &second, issue()).await;
    c.wait("ready").await;
    c.start().await;
    hello(&c.h, &c.git, "b1").await;
    hello(&c.h, &c.jira, "b2").await;
    assert_eq!(c.stage().0, "ready");
    c.finish(1, 1).await;
}

#[tokio::test]
async fn investigator_ask_at_ingestion_cannot_be_backfilled_by_a_later_grant() {
    for blocked in ["b1", "b2"] {
        let c = Case::running().await;
        c.ask(Some(blocked)).await;
        c.trigger().await;
        c.ask(None).await;
        c.assert_no_intake();
        c.finish(0, 0).await;
    }
}

#[tokio::test]
async fn a_new_change_head_cancels_the_queued_ticket_on_the_other_bridge() {
    let c = Case::running().await;
    let held = c.hold("b2").await;
    c.trigger().await;
    let first = object(&c.git, MR).await;
    c.outcome("b1", &first, change()).await;
    c.wait("waiting").await;
    c.timer.advance(Duration::from_secs(1));
    let updated = json!({
        "id":"gitlab:note:another","subject":MR,"kind":"change.updated",
        "scope":"project:pay/api","occurred_at":c.timer.now().to_string(),
        "actor":{"id":"U0ZZZ","name":"zzz","is_me":true},
        "fields":{"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
    });
    push(&c.h, &[updated]).await;
    c.wait("stale").await;
    until("cancelled ticket", async || {
        c.h.daemon()
            .store()
            .call(|s| s.open_requests(&"b2".try_into().unwrap()))
            .await
            .unwrap()
            == 0
    })
    .await;
    drop(held);
    c.finish(1, 0).await;
}

#[tokio::test]
async fn disabled_intake_never_leaves_a_candidate_for_a_later_enabled_start() {
    for commitments in [false, true] {
        // Leave a durable cursor behind. Both disabled modes must still
        // invalidate old evidence, but cannot create new work.
        let mut c = Case::running().await;
        if commitments {
            c.start_with(Config::InjectedCommitments).await;
        } else {
            c.h.restart().await;
        }
        hello(&c.h, &c.git, "b1").await;
        hello(&c.h, &c.jira, "b2").await;
        if commitments {
            c.trigger().await;
        } else {
            push(&c.h, &[c.pipeline()]).await;
            assert_eq!(cursor(&c.h).await, Some(2));
        }
        c.assert_no_intake();
        c.start().await;
        hello(&c.h, &c.git, "b1").await;
        hello(&c.h, &c.jira, "b2").await;
        until("cross the disabled interval", async || {
            cursor(&c.h).await == Some(3)
        })
        .await;
        c.assert_no_intake();
        c.finish(0, 0).await;
    }
}

#[tokio::test]
async fn a_refused_first_read_stays_failed_after_a_late_answer_and_restart() {
    let mut c = Case::running().await;
    c.git
        .state
        .refuse_requests
        .store(true, std::sync::atomic::Ordering::SeqCst);
    c.trigger().await;
    let first = object(&c.git, MR).await;
    c.wait("failed").await;
    c.outcome("b1", &first, change()).await;
    c.start().await;
    hello(&c.h, &c.git, "b1").await;
    hello(&c.h, &c.jira, "b2").await;
    assert_eq!(c.stage().0, "failed");
    c.finish(1, 0).await;
}
