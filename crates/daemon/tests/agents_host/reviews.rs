//! Automatic acquisition stops at the private evidence record.
use super::*;
use armageddon_core::clock::Clock;
use armageddon_core::store::ReviewStep;
use armageddond::links::LinksConfig;
use armageddond::timer::{Sleep, Timer};
use std::time::Duration;

const MR: &str = "gitlab:mr:pay/api!118";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn hello(h: &Harness, fake: &Fake) {
    let mut body = common::hello(&fake.url);
    body["system"] = json!("gitlab");
    body["limits"] = json!({"max_in_flight":1});
    body["scopes"] =
        json!([{"id":"project:pay/api","label":"API","kind":"project","interval_seconds":300}]);
    body["event_kinds"] = json!(["change.review_requested", "change.updated"]);
    body["request_kinds"] = json!([{"kind":"object"},{"kind":"change.diff"},{"kind":"test.ping"}]);
    body["action_kinds"] = json!([{"kind":"change.comment","label":"Comment","preconditions":["change_head_sha"]},{"kind":"test.echo","label":"Test","preconditions":[]}]);
    let (code, reply) = h.push("b1", "/v1/hello", &body).await;
    assert_eq!(code, 200, "{reply}");
}

async fn setup(max: u32) -> (Harness, Fake, Arc<ManualTimer>, Record) {
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, fake, record) = setup_with(max, timer.clone()).await;
    (h, fake, timer, record)
}

async fn setup_with(max: u32, timer: Arc<dyn Timer>) -> (Harness, Fake, Record) {
    let mut h = Harness::prepare(Options {
        timer,
        links: LinksConfig {
            max_open_requests: max,
            ..Default::default()
        },
        ..Default::default()
    });
    let (_, record) = start_injected(&mut h, vec![]).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "GitLab", &fake.url))
        .await;
    hello(&h, &fake).await;
    let dir = h
        .root
        .path()
        .canonicalize()
        .unwrap()
        .join("private-review-source");
    for path in ["objects", "refs"] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(dir.join("config"), "[core]\nbare=true\n").unwrap();
    let view = app
        .ok("agents.review_projects", json!({"bridge":"b1"}))
        .await;
    app.ok(
        "agents.apply_review_project",
        json!({"bridge":"b1","revision":view["revision"],
      "change":{"op":"connect","project":"gitlab:project:pay/api","directory":dir}}),
    )
    .await;
    (h, fake, record)
}

fn event(timer: &ManualTimer, n: u32) -> Value {
    json!({"id":format!("gitlab:note:pay/api!{n}:88101"),"scope":"project:pay/api",
        "subject":format!("gitlab:mr:pay/api!{n}"),"kind":"change.review_requested",
        "occurred_at":timer.now().to_string(),"actor":{"id":"sam","name":"Sam"}})
}

fn object_result() -> Value {
    json!({"ref":MR,"fields":{"state":"opened","head_sha":HEAD}})
}
fn diff_result() -> Value {
    json!({"base_sha":BASE,"head_sha":HEAD,"files":[]})
}

async fn call(fake: &Fake, index: usize, kind: &str) -> Value {
    until("a committed request", async || {
        fake.requests().len() > index
    })
    .await;
    let request: Value = serde_json::from_slice(&fake.requests()[index]).unwrap();
    assert_eq!(request["kind"], kind);
    if kind != "test.ping" {
        assert_eq!(request["params"], json!({"ref":MR}));
    }
    assert!(!request.to_string().contains("private-review-source"));
    request["request_id"].clone()
}

async fn ready(h: &Harness) {
    until("both reads verified", async || {
        h.daemon()
            .store()
            .call(|s| Ok(s.ready_reviews(None, 50).unwrap().len() == 1))
            .await
            .unwrap()
    })
    .await;
}

async fn quiet(h: Harness, fake: &Fake, record: &Record) {
    assert!(record.actions().is_empty());
    assert!(fake.action_calls().is_empty() && fake.puts().is_empty());
    assert_eq!(
        h.app().await.ok("agents.list", json!({})).await,
        json!({"sessions":[]})
    );
    h.stop_now().await;
}

#[tokio::test]
async fn headless_request_acquires_one_exact_pair_and_no_session() {
    let (h, fake, timer, record) = setup(1).await;
    let e = event(&timer, 118);
    push(&h, std::slice::from_ref(&e)).await;
    until("cursor commit", async || cursor(&h).await == Some(1)).await;
    let object = call(&fake, 0, "object").await;
    assert_eq!(stage(&h), "waiting");
    outcome(&h, &object, object_result()).await;
    let diff = call(&fake, 1, "change.diff").await;
    assert_ne!(object, diff);
    outcome(&h, &diff, diff_result()).await;
    ready(&h).await;
    let now = timer.now();
    h.daemon()
        .store()
        .call(move |s| {
            let id = s.ready_reviews(None, 1).unwrap()[0];
            let ReviewStep::Ready(data) = s.advance_review(id, now, now, 1).unwrap() else {
                panic!()
            };
            assert_eq!(data.head.as_str(), HEAD);
            assert_eq!(data.change.as_str(), MR);
            assert_eq!(data.bridge.as_str(), "b1");
            assert_eq!(json!(data.object.call.request_id), object);
            assert_eq!(json!(data.diff.call.request_id), diff);
            Ok(())
        })
        .await
        .unwrap();
    let (code, body) = h.push("b1", "/v1/events", &json!({"events":[e]})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["duplicates"], 1);
    assert_eq!(fake.requests().len(), 2);
    quiet(h, &fake, &record).await;
}

fn stage(h: &Harness) -> String {
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row(
            "SELECT stage FROM review_intake ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default()
}

async fn manual(h: &Harness, timer: &ManualTimer) -> Value {
    let id = h
        .daemon()
        .registry()
        .links()
        .request(
            &"b1".try_into().unwrap(),
            "test.ping".try_into().unwrap(),
            serde_json::Map::new(),
            timer
                .now()
                .checked_add(jiff::SignedDuration::from_secs(30))
                .unwrap(),
        )
        .await
        .unwrap();
    json!(id)
}

#[tokio::test]
async fn review_retry_keeps_the_reserved_id_deadline_and_bytes() {
    let (h, fake, clock, record) = waiting_to_retry().await;
    let object = reserved(&h).await;
    assert_eq!(call(&fake, 0, "object").await, object);
    let first: armageddon_proto::RequestCall = serde_json::from_slice(&fake.requests()[0]).unwrap();
    assert_eq!(
        first.deadline.as_jiff(),
        clock.now().checked_add(Duration::from_secs(600)).unwrap()
    );
    clock.time.advance(Duration::from_secs(1));
    assert_eq!(call(&fake, 1, "object").await, object);
    let calls = fake.requests();
    assert_eq!(calls[0], calls[1]);
    outcome(&h, &object, object_result()).await;
    let diff = call(&fake, 2, "change.diff").await;
    assert_ne!(object, diff);
    outcome(&h, &diff, diff_result()).await;
    ready(&h).await;
    assert_eq!(fake.requests().len(), 3);
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn review_retry_rechecks_the_reservation_after_the_wait() {
    let (h, fake, clock, record) = waiting_to_retry().await;
    // The same caller and permit are still live, but the grant is gone.
    reviewer(&h, 0).await;
    reviewer(&h, 1).await;
    clock.time.advance(Duration::from_secs(1));
    no_open(&h).await;
    assert_eq!(stage(&h), "stale");
    assert_eq!(fake.requests().len(), 1);
    quiet(h, &fake, &record).await;
}

// The fake records bytes before the client receives its 503. Wait for the
// actual retry sleep to be armed before changing settings or moving time.
struct RetryClock {
    time: ManualTimer,
    sleeping: tokio::sync::Notify,
}

impl Clock for RetryClock {
    fn now(&self) -> jiff::Timestamp {
        self.time.now()
    }
}

impl Timer for RetryClock {
    fn sleep_until(&self, at: jiff::Timestamp) -> Sleep {
        self.time.sleep_until(at)
    }

    fn sleep(&self, period: Duration) -> Sleep {
        let sleep = self.time.sleep(period);
        if period == Duration::from_secs(1) {
            self.sleeping.notify_one();
        }
        sleep
    }
}

async fn waiting_to_retry() -> (Harness, Fake, Arc<RetryClock>, Record) {
    let clock = Arc::new(RetryClock {
        time: ManualTimer::new(jiff::Timestamp::now()),
        sleeping: tokio::sync::Notify::new(),
    });
    let (h, fake, record) = setup_with(1, clock.clone()).await;
    fake.state
        .request_failures
        .store(1, std::sync::atomic::Ordering::SeqCst);
    push(&h, &[event(&clock.time, 118)]).await;
    tokio::time::timeout(Duration::from_secs(20), clock.sleeping.notified())
        .await
        .unwrap();
    assert_eq!(fake.requests().len(), 1);
    (h, fake, clock, record)
}

#[tokio::test]
async fn manual_expiry_releases_open_capacity_and_late_success_cannot_revive_a_review() {
    let (h, fake, timer, record) = setup(1).await;
    let id = manual(&h, &timer).await;
    assert_eq!(call(&fake, 0, "test.ping").await, id);
    push(&h, &[event(&timer, 118)]).await;
    until("review busy", async || stage(&h) == "work").await;
    assert_eq!(fake.requests().len(), 1);
    timer.advance(Duration::from_secs(31));
    let object = call(&fake, 1, "object").await;
    timer.advance(Duration::from_secs(601));
    until("review expired", async || stage(&h) == "expired").await;
    outcome(&h, &object, object_result()).await;
    assert_eq!(stage(&h), "expired");
    assert_eq!(fake.requests().len(), 2);
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn a_settled_object_at_startup_only_dispatches_the_diff() {
    let (mut h, fake, timer, record) = setup(2).await;
    push(&h, &[event(&timer, 118)]).await;
    let object = call(&fake, 0, "object").await;
    assert!(record.actions().is_empty());
    h.restart().await;
    hello(&h, &fake).await;
    outcome(&h, &object, object_result()).await;
    assert_eq!(stage(&h), "work");
    let (_, record) = start_injected(&mut h, vec![]).await;
    hello(&h, &fake).await;
    let diff = call(&fake, 1, "change.diff").await;
    outcome(&h, &diff, diff_result()).await;
    ready(&h).await;
    assert_eq!(fake.requests().len(), 2);
    quiet(h, &fake, &record).await;
}

async fn permit(h: &Harness) -> tokio::sync::OwnedSemaphorePermit {
    h.daemon()
        .registry()
        .links()
        .action_caller(&"b1".try_into().unwrap())
        .unwrap()
        .permits
        .acquire_owned()
        .await
        .unwrap()
}

async fn reserved(h: &Harness) -> Value {
    until("one reservation", async || stage(h) == "waiting").await;
    let request: String = rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row("SELECT waiting FROM review_intake", [], |r| r.get(0))
        .unwrap();
    json!(request)
}

async fn reviewer(h: &Harness, n: u32) {
    let mut app = h.app().await;
    let mut settings = app.ok("agents.settings_get", json!({})).await;
    settings["roles"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["role"] == "reviewer")
        .unwrap()["at_once"] = json!(n);
    app.ok("agents.settings_put", json!({"settings":settings}))
        .await;
}

async fn no_open(h: &Harness) {
    until("requests resolved", async || {
        h.daemon()
            .store()
            .call(|s| s.open_requests(&"b1".try_into().unwrap()))
            .await
            .unwrap()
            == 0
    })
    .await;
}

#[tokio::test]
async fn turning_reviewer_off_while_queued_is_final_even_if_enabled_again() {
    let (h, fake, timer, record) = setup(1).await;
    let held = permit(&h).await;
    push(&h, &[event(&timer, 118)]).await;
    reserved(&h).await;
    reviewer(&h, 0).await;
    push(&h, &[event(&timer, 119)]).await;
    reviewer(&h, 1).await;
    drop(held);
    no_open(&h).await;
    until("second cursor commit", async || cursor(&h).await == Some(2)).await;
    assert_eq!(stage(&h), "stale");
    assert!(fake.requests().is_empty());
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn a_push_settling_the_reservation_before_capacity_prevents_the_original_post() {
    let (h, fake, timer, record) = setup(1).await;
    let held = permit(&h).await;
    push(&h, &[event(&timer, 118)]).await;
    let object = reserved(&h).await;
    outcome(&h, &object, object_result()).await;
    let diff = reserved(&h).await;
    assert_ne!(object, diff);
    drop(held);
    assert_eq!(call(&fake, 0, "change.diff").await, diff);
    let mut wrong = diff_result();
    wrong["head_sha"] = json!(BASE);
    outcome(&h, &diff, wrong).await;
    until("mismatched diff", async || stage(&h) == "stale").await;
    assert_eq!(fake.requests().len(), 1);
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn a_new_head_on_another_event_fences_the_reserved_diff() {
    let (h, fake, timer, record) = setup(1).await;
    push(&h, &[event(&timer, 118)]).await;
    let object = call(&fake, 0, "object").await;
    let held = permit(&h).await;
    outcome(&h, &object, object_result()).await;
    reserved(&h).await;
    timer.advance(Duration::from_secs(1));
    let mut updated = event(&timer, 118);
    updated["id"] = json!("gitlab:note:pay/api!118:88102");
    updated["kind"] = json!("change.updated");
    updated["fields"] = json!({"head_sha":BASE});
    push(&h, &[updated]).await;
    drop(held);
    no_open(&h).await;
    assert_eq!(stage(&h), "stale");
    assert_eq!(fake.requests().len(), 1);
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn shutdown_during_capacity_wait_never_reposts_a_created_request() {
    let (mut h, fake, timer, _) = setup(1).await;
    let held = permit(&h).await;
    push(&h, &[event(&timer, 118)]).await;
    let request = reserved(&h).await;
    h.stop().await;
    drop(held);
    let (_, record) = start_injected(&mut h, vec![]).await;
    hello(&h, &fake).await;
    // The stored wait survives startup. The operation may have reached the
    // bridge before a crash, so even a created request cannot be replayed.
    assert_eq!(reserved(&h).await, request);
    timer.advance(Duration::from_secs(601));
    until("expiry after restart", async || stage(&h) == "expired").await;
    assert!(fake.requests().is_empty());
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn immediate_wrong_object_never_makes_a_diff() {
    let (h, fake, timer, record) = setup(1).await;
    let mut wrong = object_result();
    wrong["ref"] = json!("gitlab:mr:pay/api!1180");
    *fake.state.final_outcome.lock().unwrap() = Some(json!({
        "at":timer.now().to_string(),"status":"completed","result":wrong
    }));
    push(&h, &[event(&timer, 118)]).await;
    call(&fake, 0, "object").await;
    until("wrong object rejected", async || stage(&h) == "stale").await;
    assert_eq!(fake.requests().len(), 1);
    quiet(h, &fake, &record).await;
}

#[tokio::test]
async fn a_full_page_of_busy_reviews_cannot_hide_the_next_page_after_restart() {
    let (mut h, fake, timer, _) = setup(1).await;
    let id = manual(&h, &timer).await;
    assert_eq!(call(&fake, 0, "test.ping").await, id);
    let batch: Vec<_> = (100..151).map(|n| event(&timer, n)).collect();
    push(&h, &batch).await;
    until("all candidates", async || cursor(&h).await == Some(51)).await;
    assert_eq!(fake.requests().len(), 1);
    h.stop().await;
    fake.state
        .refuse_requests
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (_, record) = start_injected(&mut h, vec![]).await;
    hello(&h, &fake).await;
    timer.advance(Duration::from_secs(31));
    until("fifty-one refusals", async || fake.requests().len() >= 52).await;
    no_open(&h).await;
    let calls = fake.requests();
    assert_eq!(calls.len(), 52);
    let mut refs = std::collections::HashSet::new();
    for bytes in calls.iter().skip(1) {
        let row: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(row["kind"], "object");
        assert!(refs.insert(row["params"]["ref"].as_str().unwrap().to_owned()));
    }
    assert_eq!(refs.len(), 51);
    assert!(refs.contains("gitlab:mr:pay/api!150"));
    quiet(h, &fake, &record).await;
}
