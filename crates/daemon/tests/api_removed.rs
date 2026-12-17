//! A removed bridge's proposals (M4-removed): withdrawn from the Inbox when it goes, or at the
//! next start when it went before; a send that may have reached it keeps its road to
//! "Did it post?" (I3); and a send that can't reach its bridge is logged once.
//!
//! Each daemon is in-process with `--dev`, and one URL bridge `b1` played by a fake. The tests
//! that count log lines, and those that write such a line, hold [`COUNTING`]: the binary has
//! one log.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
use common::topics::{Sub, fresh};
use serde_json::{Value, json};

static COUNTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const UNREACHED: &str = "an action's call can't reach its bridge";
const REACHED: &str = "an action's call reaches its bridge again";

/// A daemon with `--dev` and the other options as given, and `b1`, having said hello.
async fn setup(options: Options) -> (Harness, Client, Fake) {
    let h = Harness::start(Options {
        dev: true,
        ..options
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let (status, body) = h.push("b1", "/v1/hello", &common::hello(&fake.url)).await;
    assert_eq!(status, 200, "{body}");
    (h, app, fake)
}

/// test.echo on b1 under `key`, proposed at `at`.
async fn propose(app: &mut Client, key: &str, at: jiff::Timestamp) -> String {
    let proposed = app
        .ok(
            "dev.propose",
            json!({
                "key": key, "workstream": {"target": "none"}, "bridge": "b1",
                "kind": "test.echo", "payload": {"text": format!("echo {key}")},
                "packet": {"why_now": "a test", "provenance": {"by": "dev"},
                           "prepared_at": at.to_string()}
            }),
        )
        .await;
    proposed["proposal"].as_str().unwrap().to_owned()
}

/// What `proposals.approve` takes for `id` now.
async fn approval(app: &mut Client, id: &str) -> Value {
    let proposal: armageddon_proto::local_api::proposals::Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id": id})).await).unwrap();
    let armageddon_proto::local_api::proposals::What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let hash = proposal.payload_hash().unwrap().unwrap();
    json!({"id": id, "revision": brief.revision, "payload_hash": hash})
}

async fn state(app: &mut Client, id: &str) -> String {
    let proposal = app.ok("proposals.get", json!({"id": id})).await;
    proposal["brief"]["state"]["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn until_state(app: &mut Client, id: &str, want: &str) {
    until(&format!("{id} {want}"), async || {
        state(app, id).await == want
    })
    .await;
}

/// The log since `start`, as its lines matching `what`.
fn lines(start: usize, what: &str) -> usize {
    common::api::log()
        .get(start..)
        .unwrap()
        .matches(what)
        .count()
}

/// Approves `id` with the bridge's Post answered by a closed connection: `no_answer`, so the
/// action may have reached it, and waits for its Post.
async fn approved_without_answer(app: &mut Client, fake: &Fake, id: &str) {
    fake.answer_post(ActionAnswer::Reset);
    let params = approval(app, id).await;
    app.ok("proposals.approve", params).await;
    fake.action_calls_reach(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_bridges_pending_proposal_is_withdrawn_and_cant_be_approved() {
    let (h, mut app, _fake) = setup(Options::default()).await;
    let id = propose(&mut app, "qa-09", jiff::Timestamp::now()).await;
    let mut inbox = Sub::new(&h, "inbox").await;
    assert!(inbox.model.items.contains_key(&id));
    let params = approval(&mut app, &id).await;

    app.ok("bridges.remove", json!({"id": "b1"})).await;
    until("the row withdrawn", async || {
        !fresh(&h, "inbox").await.1.items.contains_key(&id)
    })
    .await;
    inbox.check(&h, "the removal").await;
    assert!(!inbox.model.items.contains_key(&id));
    assert_eq!(state(&mut app, &id).await, "withdrawn");
    let refused = app.err("proposals.approve", params).await;
    assert_eq!(refused["code"], "conflict", "{refused}");
    assert_eq!(refused["conflicts"][0]["state"], "withdrawn", "{refused}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_that_may_have_reached_a_removed_bridge_goes_on_to_did_it_post() {
    let _counting = COUNTING.lock().await;
    let start = common::api::log().len();
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let id = propose(&mut app, "maybe", clock.now()).await;
    fake.answer_get(ActionAnswer::Reset);
    approved_without_answer(&mut app, &fake, &id).await;
    idle(&h).await;
    until_state(&mut app, &id, "sending").await;

    // Removed: it may have reached the bridge, so it stays, and its Gets can't be made.
    app.ok("bridges.remove", json!({"id": "b1"})).await;
    assert_eq!(state(&mut app, &id).await, "sending");
    let mut steps = 0;
    while state(&mut app, &id).await == "sending" {
        assert!(steps < 80, "still sending after {steps} steps");
        clock.advance(Duration::from_secs(30));
        steps += 1;
    }
    assert_eq!(state(&mut app, &id).await, "unknown");
    assert_eq!(lines(start, UNREACHED), 0, "no attempt after removal");

    // "Did it post?" answered with no bridge.
    app.ok(
        "proposals.answer_unknown",
        json!({"id": id, "posted": false}),
    )
    .await;
    assert_eq!(state(&mut app, &id).await, "failed");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_whose_bridge_cant_be_called_is_logged_once_until_it_can() {
    let _counting = COUNTING.lock().await;
    let start = common::api::log().len();
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, fake) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let id = propose(&mut app, "off", clock.now()).await;
    fake.answer_get(ActionAnswer::Reset);
    approved_without_answer(&mut app, &fake, &id).await;
    idle(&h).await;
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": false}))
        .await;
    // Several Gets come due while it is off: one line.
    for _ in 0..6 {
        clock.advance(Duration::from_secs(30));
        state(&mut app, &id).await;
    }
    until("the line", async || lines(start, UNREACHED) == 1).await;
    // Turned on again: the next Get reaches it, and that is said once.
    fake.answer_get(ActionAnswer::Bare(404));
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": true}))
        .await;
    let calls = fake.action_calls().len();
    let mut steps = 0;
    while fake.action_calls().len() == calls {
        assert!(steps < 20, "no Get after {steps} steps");
        clock.advance(Duration::from_secs(30));
        state(&mut app, &id).await;
        steps += 1;
    }
    until("reaches again", async || lines(start, REACHED) == 1).await;
    assert_eq!(lines(start, UNREACHED), 1);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn proposals_of_a_bridge_removed_before_are_withdrawn_at_start() {
    let (mut h, mut app, fake) = setup(Options::default()).await;
    let pending = propose(&mut app, "pending", jiff::Timestamp::now()).await;
    let maybe = propose(&mut app, "maybe", jiff::Timestamp::now()).await;
    approved_without_answer(&mut app, &fake, &maybe).await;
    until_state(&mut app, &maybe, "sending").await;
    drop(app);

    // As a removal before M4-removed left it: the bridge's rows gone, its proposals as they
    // were.
    h.stop().await;
    let conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    for table in ["bridges", "hellos", "scopes"] {
        conn.execute(&format!("DELETE FROM {table} WHERE bridge_id = 'b1'"), [])
            .unwrap();
    }
    drop(conn);
    h.restart().await;

    let mut app = h.app().await;
    assert_eq!(state(&mut app, &pending).await, "withdrawn");
    assert_ne!(state(&mut app, &maybe).await, "withdrawn");
    let (_, inbox) = fresh(&h, "inbox").await;
    assert!(
        !inbox.items.contains_key(&pending),
        "{:?}",
        inbox.items.keys()
    );
    h.stop_now().await;
}

async fn idle(h: &Harness) {
    tokio::time::timeout(Duration::from_secs(20), h.daemon().executor().idle())
        .await
        .expect("the executor's calls didn't end");
}

/// The first bridge loses both connections. Its replacement has an empty outbox
/// (the fake's default Get answers 404).
async fn readd(after_unknown: bool) {
    let _counting = COUNTING.lock().await;
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let (h, mut app, old) = setup(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let id = propose(&mut app, "old", clock.now()).await;
    old.answer_get(ActionAnswer::Reset);
    approved_without_answer(&mut app, &old, &id).await;
    idle(&h).await;
    let calls = old.action_calls();
    let key = calls[0].strip_prefix("POST ").unwrap();
    assert_eq!(calls[1], format!("GET {key}"));
    app.ok("bridges.remove", json!({"id":"b1"})).await;

    if after_unknown {
        clock.advance(Duration::from_secs(16 * 60));
        h.daemon().executor().wake().await.unwrap();
        idle(&h).await;
        assert_eq!(state(&mut app, &id).await, "unknown");
    }
    let new = Fake::start().await;
    new.answer_post(ActionAnswer::Bare(404));
    app.ok("bridges.register", url("b1", "Replacement", &new.url))
        .await;
    let (status, body) = h.push("b1", "/v1/hello", &common::hello(&new.url)).await;
    assert_eq!(status, 200, "{body}");
    idle(&h).await;
    assert!(new.action_calls().is_empty(), "{:?}", new.action_calls());
    if !after_unknown {
        for _ in 0..16 {
            clock.advance(Duration::from_secs(60));
            h.daemon().executor().wake().await.unwrap();
            idle(&h).await;
            assert!(new.action_calls().is_empty(), "{:?}", new.action_calls());
        }
    }
    assert_eq!(state(&mut app, &id).await, "unknown");
    let item = app
        .ok(
            "bridges.check_action",
            json!({"bridge":"b1","idempotency_key":key}),
        )
        .await;
    assert_eq!(item["call"]["status"], "unknown", "{item}");
    assert!(new.action_calls().is_empty());
    app.ok("proposals.answer_unknown", json!({"id":id, "posted":false}))
        .await;
    assert_eq!(state(&mut app, &id).await, "failed");

    // The new registration can still take a new approval and answer its Get.
    new.state.post_answers.lock().unwrap().clear();
    new.answer_get(ActionAnswer::Json(200, json!({"status": "pending"})));
    let next = propose(&mut app, "new", clock.now()).await;
    approved_without_answer(&mut app, &new, &next).await;
    idle(&h).await;
    let calls = new.action_calls();
    let next_key = calls[0].strip_prefix("POST ").unwrap();
    assert_ne!(next_key, key);
    assert_eq!(calls[1], format!("GET {next_key}"));
    assert_eq!(calls.len(), 2);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readd_before_the_deadline_neither_retries_nor_settles_the_old_send() {
    readd(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readd_after_unknown_does_not_settle_it_at_hello() {
    readd(true).await;
}
