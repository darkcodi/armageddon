//! The executor, carried out against a URL bridge the test plays: every row of the wire table
//! end to end, the guard's answer at stop, the one timer, resume at start, the answers to
//! pushed outcomes, and an anomaly in the bridge's log.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

#[path = "executor/account.rs"]
mod account;
mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_bridge::Timeouts;
use armageddon_core::clock::Clock;
use armageddon_core::secrets::MemorySecrets;
use armageddon_core::store::PayloadCheck;
use armageddon_core::token::Token;
use armageddon_proto::local_api::ProposalId;
use armageddon_proto::local_api::bridges::{DaemonEvent, Event, LogLevel, LogLine, SpawnFailure};
use armageddon_proto::local_api::dev::DevPropose;
use armageddon_proto::local_api::proposals::{Approve, Author, GetProposal, StateName, What};
use armageddon_proto::local_api::recent::{
    ActionState as RecentActionState, CheckAction, RecentCall, RecentItem,
};
use armageddon_proto::vocab::ActionKind;
use armageddon_proto::{BridgeId, IdempotencyKey, Problem};
use armageddond::executor::ExecutorConfig;
use armageddond::links::LinksConfig;
use armageddond::timer::ManualTimer;
use common::fake::{ActionAnswer, Fake};
use common::{Daemon, config, hello, id, start_executing};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);
/// A bridge's time to answer, short so that the timeout row is quick.
const CALL: Duration = Duration::from_millis(800);
/// SPEC §17.3's.
const SPEC_CALL: Duration = Duration::from_secs(10);
const HOUR: Duration = Duration::from_secs(3600);

struct Accept;

impl PayloadCheck for Accept {
    fn check(&self, _: &BridgeId, _: &ActionKind, _: &Value) -> Result<(), Vec<Problem>> {
        Ok(())
    }
}

struct Setup {
    data: tempfile::TempDir,
    secrets: Arc<MemorySecrets>,
    d: Daemon,
    /// The executor's own clock: its waits are the only ones on it.
    clock: Arc<ManualTimer>,
    fake: Fake,
    token: Token,
}

/// The client's limits, with a bridge's time to answer of `call`.
fn links(call: Duration) -> LinksConfig {
    LinksConfig {
        timeouts: Timeouts {
            call,
            ..Timeouts::default()
        },
        ..LinksConfig::default()
    }
}

async fn daemon(
    data: &Path,
    secrets: Arc<MemorySecrets>,
    clock: Arc<ManualTimer>,
    executing: ExecutorConfig,
    call: Duration,
) -> Daemon {
    let timer = Arc::new(ManualTimer::new(clock.now()));
    start_executing(
        data,
        secrets,
        config(),
        timer,
        links(call),
        executing,
        clock,
    )
    .await
}

async fn setup() -> Setup {
    setup_with(ExecutorConfig::default(), SPEC_CALL, |_| {}).await
}

/// A daemon with the URL bridge `b1`, played by the test, its hello changed by `edit`.
async fn setup_with(
    executing: ExecutorConfig,
    call: Duration,
    edit: impl FnOnce(&mut Value),
) -> Setup {
    let data = tempfile::tempdir().unwrap();
    let secrets: Arc<MemorySecrets> = Arc::default();
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let d = daemon(data.path(), secrets.clone(), clock.clone(), executing, call).await;
    let fake = Fake::start().await;
    let token = d.register_url("b1", &fake.url).await;
    let mut h = hello(&fake.url);
    edit(&mut h);
    let answer = d.post("/v1/hello", &token, &h).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    Setup {
        data,
        secrets,
        d,
        clock,
        fake,
        token,
    }
}

/// A URL bridge `name` that nobody listens on: a port bound, then let go.
async fn unheard(d: &Daemon, name: &str) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let token = d.register_url(name, &url).await;
    d.hello(&token, &url).await;
}

/// A test.echo proposed on `bridge`, key `n`.
async fn propose(d: &Daemon, clock: &ManualTimer, bridge: &str, n: u32) -> ProposalId {
    let params = json!({
        "key": format!("k{n}"),
        "workstream": {"target": "none"},
        "bridge": bridge,
        "kind": "test.echo",
        "payload": {"text": format!("echo {n}")},
        "packet": {"why_now": "a test", "provenance": {"by": "dev"},
            "prepared_at": armageddon_proto::Timestamp::from(clock.now())}
    });
    proposed(d, clock, params).await
}

/// The proposal `params` (`dev.propose`'s) make.
async fn proposed(d: &Daemon, clock: &ManualTimer, params: Value) -> ProposalId {
    let params: DevPropose = serde_json::from_value(params).unwrap();
    let now = clock.now();
    let executor = d.executor.clone();
    d.store
        .call(move |s| {
            Ok(s.propose(&params, &Author::Dev, &Accept, now)
                .map(|(proposed, executed)| {
                    executor.carry(executed);
                    proposed
                }))
        })
        .await
        .unwrap()
        .unwrap()
        .proposal
}

/// A test.echo proposed on `bridge` and approved through the executor: its key.
async fn approved(
    d: &Daemon,
    clock: &ManualTimer,
    data: &Path,
    bridge: &str,
    n: u32,
) -> IdempotencyKey {
    let id = propose(d, clock, bridge, n).await;
    approve(d, data, &id).await
}

/// `id` approved through the executor: its key.
async fn approve(d: &Daemon, data: &Path, id: &ProposalId) -> IdempotencyKey {
    let get = GetProposal { id: id.clone() };
    let proposal = d
        .store
        .call(move |s| Ok(s.proposal(&get)))
        .await
        .unwrap()
        .unwrap();
    let What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let params = Approve {
        id: id.clone(),
        revision: brief.revision,
        payload_hash: proposal.payload_hash().unwrap().unwrap(),
    };
    d.executor.approve(params).await.unwrap();
    key_of(data, id)
}

fn db(data: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        data.join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn key_of(data: &Path, proposal: &ProposalId) -> IdempotencyKey {
    let key: String = db(data)
        .query_row(
            "SELECT idempotency_key FROM actions WHERE proposal_id = ?1",
            [proposal.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    IdempotencyKey::try_from(key.as_str()).unwrap()
}

/// The action's state, as core keeps it.
fn state(data: &Path, key: &IdempotencyKey) -> String {
    db(data)
        .query_row(
            "SELECT state FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

/// Each call of the action, in order: `post` or `get`, and its answer.
fn calls(data: &Path, key: &IdempotencyKey) -> Vec<(String, Option<String>)> {
    let conn = db(data);
    let mut statement = conn
        .prepare("SELECT call, answer FROM action_calls WHERE idempotency_key = ?1 ORDER BY n")
        .unwrap();
    statement
        .query_map([key.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn body(data: &Path, key: &IdempotencyKey) -> Vec<u8> {
    db(data)
        .query_row(
            "SELECT body FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

async fn idle(d: &Daemon) {
    tokio::time::timeout(WAIT, d.executor.idle())
        .await
        .expect("the executor's calls didn't end");
}

fn error(code: &str) -> Value {
    json!({"error": {"code": code, "message": "the bridge's words"}})
}

fn pending() -> ActionAnswer {
    ActionAnswer::Json(200, json!({"status": "pending"}))
}

fn succeeded() -> ActionAnswer {
    ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": null
        }}),
    )
}

fn calls_of(answers: &[&str]) -> Vec<(String, Option<String>)> {
    answers
        .iter()
        .map(|a| {
            let (call, answer) = a.split_once(' ').unwrap();
            (call.to_owned(), Some(answer.to_owned()))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_row_of_the_wire_table_leaves_the_action_as_core_says() {
    let s = setup_with(ExecutorConfig::default(), CALL, |_| {}).await;
    let data = s.data.path();
    type Row = (
        &'static str,
        Vec<ActionAnswer>,
        Vec<ActionAnswer>,
        &'static [&'static str],
        &'static str,
    );
    let bare = ActionAnswer::Bare;
    let rows: Vec<Row> = vec![
        (
            "202",
            vec![ActionAnswer::Json(202, json!({"status": "accepted"}))],
            vec![],
            &["post accepted"],
            "accepted",
        ),
        (
            "200 pending",
            vec![pending()],
            vec![],
            &["post accepted"],
            "accepted",
        ),
        (
            "200 final",
            vec![succeeded()],
            vec![],
            &["post final"],
            "succeeded",
        ),
        (
            "409",
            vec![ActionAnswer::Json(409, error("conflict"))],
            vec![],
            &["post conflict"],
            "unknown",
        ),
        (
            "409, no body",
            vec![bare(409)],
            vec![],
            &["post conflict"],
            "unknown",
        ),
        (
            "422",
            vec![ActionAnswer::Json(422, error("invalid_payload"))],
            vec![],
            &["post refused"],
            "rejected",
        ),
        (
            "422, no body",
            vec![bare(422)],
            vec![],
            &["post refused"],
            "rejected",
        ),
        (
            "418",
            vec![bare(418)],
            vec![],
            &["post refused"],
            "rejected",
        ),
        (
            "401",
            vec![bare(401)],
            vec![],
            &["post refused"],
            "rejected",
        ),
        // Connected, then no answer to go by: a Get follows at once.
        (
            "500",
            vec![bare(500)],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "503",
            vec![ActionAnswer::Json(503, error("unavailable"))],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "408",
            vec![bare(408)],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "429",
            vec![bare(429)],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "302",
            vec![bare(302)],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "not an answer",
            vec![ActionAnswer::Json(200, json!({"status": "maybe"}))],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "reset",
            vec![ActionAnswer::Reset],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        (
            "timeout",
            vec![ActionAnswer::Held(Box::new(pending()))],
            vec![pending()],
            &["post no_answer", "get pending"],
            "accepted",
        ),
        // Get's rows.
        (
            "get final",
            vec![bare(500)],
            vec![succeeded()],
            &["post no_answer", "get final"],
            "succeeded",
        ),
        (
            "get 404",
            vec![bare(500)],
            vec![],
            &["post no_answer", "get not_found", "post accepted"],
            "accepted",
        ),
        (
            "get 500",
            vec![bare(500)],
            vec![bare(500)],
            &["post no_answer", "get no_answer"],
            "sent",
        ),
        (
            "get 401",
            vec![bare(500)],
            vec![bare(401)],
            &["post no_answer", "get no_answer"],
            "sent",
        ),
        (
            "get reset",
            vec![bare(500)],
            vec![ActionAnswer::Reset],
            &["post no_answer", "get no_answer"],
            "sent",
        ),
    ];
    for (n, (name, posts, gets, answers, end)) in (1..).zip(rows) {
        for post in posts {
            s.fake.answer_post(post);
        }
        for get in gets {
            s.fake.answer_get(get);
        }
        let key = approved(&s.d, &s.clock, data, "b1", n).await;
        idle(&s.d).await;
        assert_eq!(calls(data, &key), calls_of(answers), "{name}");
        assert_eq!(state(data, &key), end, "{name}");
    }
    // Every POST sent exactly the bytes stored, with the bridge's own token.
    let stored: Vec<Vec<u8>> = {
        let conn = db(data);
        let mut statement = conn
            .prepare(
                "SELECT a.body FROM action_calls c JOIN actions a USING (idempotency_key)
                 WHERE c.call = 'post' ORDER BY c.at, c.idempotency_key, c.n",
            )
            .unwrap();
        statement
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let mut sent = s.fake.action_bodies();
    let mut stored = stored;
    sent.sort();
    stored.sort();
    assert_eq!(sent, stored);
    let tokens = s.fake.state.tokens.lock().unwrap().clone();
    assert!(!tokens.is_empty());
    assert!(
        tokens
            .iter()
            .all(|t| *t == format!("Bearer {}", s.token.expose())),
        "{} calls with another token",
        tokens.len()
    );
    s.fake.release_actions();
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_to_a_bridge_nobody_listens_on_was_not_delivered() {
    let s = setup().await;
    let data = s.data.path();
    unheard(&s.d, "b2").await;
    let key = approved(&s.d, &s.clock, data, "b2", 1).await;
    idle(&s.d).await;
    assert_eq!(calls(data, &key), calls_of(&["post not_delivered"]));
    // Core's: still open, to be sent again at its next wake.
    assert_eq!(state(data, &key), "sent");
    assert!(s.d.store.call(|s| s.next_wake()).await.unwrap().is_some());
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn at_stop_a_call_cut_has_no_answer_and_one_waiting_for_a_permit_was_not_delivered() {
    let s = setup_with(ExecutorConfig::default(), SPEC_CALL, |h| {
        h["limits"] = json!({"max_in_flight": 1});
    })
    .await;
    let data = s.data.path().to_owned();
    s.fake.answer_post(ActionAnswer::Held(Box::new(pending())));
    let cut = approved(&s.d, &s.clock, &data, "b1", 1).await;
    s.fake.action_calls_reach(1).await;
    // Its only permit is held by the first call.
    let waiting = approved(&s.d, &s.clock, &data, "b1", 2).await;
    s.d.close().await;
    assert_eq!(s.fake.action_calls(), [format!("POST {cut}")]);
    // The Get core asked for after the cut call is left open, for the next start's resume.
    assert_eq!(
        calls(&data, &cut),
        [
            ("post".into(), Some("no_answer".into())),
            ("get".into(), None)
        ]
    );
    assert_eq!(calls(&data, &waiting), calls_of(&["post not_delivered"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_timer_follows_the_next_wake_across_calls() {
    let s = setup().await;
    let data = s.data.path();
    unheard(&s.d, "b2").await;
    // With no action yet, the one timer is set for when the bridges' scopes, scanned every 5
    // minutes, go stale with no complete scan (core opens their lapses then).
    let stale = s.d.store.call(|s| s.next_wake()).await.unwrap().unwrap();
    assert_eq!(
        armed(&s.d, |at| at == Some(stale.as_jiff())).await,
        Some(stale.as_jiff())
    );
    one_timer(&s.clock).await;

    let first = approved(&s.d, &s.clock, data, "b2", 1).await;
    idle(&s.d).await;
    let next = s.d.store.call(|s| s.next_wake()).await.unwrap().unwrap();
    assert_eq!(armed(&s.d, |_| true).await, Some(next.as_jiff()));
    one_timer(&s.clock).await;

    // A second action waits too, from a later time: still one timer, at the earlier wake.
    s.clock.advance(Duration::from_millis(100));
    let second = approved(&s.d, &s.clock, data, "b2", 2).await;
    idle(&s.d).await;
    assert_eq!(armed(&s.d, |_| true).await, Some(next.as_jiff()));
    one_timer(&s.clock).await;

    // Half a second past the first wake, so past the second's, 100 ms later, and well within
    // their deadline: each is sent again, and the one timer moves on to their next wakes.
    s.clock.set(
        next.as_jiff()
            .checked_add(jiff::SignedDuration::from_millis(500))
            .unwrap(),
    );
    let now = s.clock.now();
    let later = armed(&s.d, |at| at.is_some_and(|at| at > now)).await;
    idle(&s.d).await;
    for key in [&first, &second] {
        assert_eq!(
            calls(data, key),
            calls_of(&["post not_delivered", "post not_delivered"])
        );
    }
    let next = s.d.store.call(|s| s.next_wake()).await.unwrap().unwrap();
    assert!(later.is_some());
    // While their calls are in flight the timer may stand at the scopes' time to go stale;
    // once they are answered, it is at their next wakes.
    assert_eq!(
        armed(&s.d, |at| at == Some(next.as_jiff())).await,
        Some(next.as_jiff())
    );
    one_timer(&s.clock).await;
    s.d.close().await;
}

/// Returns once the executor's waker sleeps on its one timer; never two. A poke the waker read
/// before it armed can still leave its notice behind: the waker wakes once more, drops its sleep
/// and arms again at once, so for a moment there is none.
async fn one_timer(clock: &ManualTimer) {
    common::api::until("the one timer", async || {
        let sleepers = clock.sleepers();
        assert!(sleepers <= 1, "{sleepers} timers");
        sleepers == 1
    })
    .await;
}

/// What the executor's one timer is set to, once it is one `wanted` takes.
async fn armed(
    d: &Daemon,
    wanted: impl Fn(Option<jiff::Timestamp>) -> bool,
) -> Option<jiff::Timestamp> {
    tokio::time::timeout(WAIT, d.executor.armed_when(wanted))
        .await
        .expect("the timer wasn't set as expected")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wake_already_past_runs_at_once() {
    let s = setup_with(
        ExecutorConfig {
            permit_wait: Duration::from_millis(300),
            ..ExecutorConfig::default()
        },
        SPEC_CALL,
        |h| h["limits"] = json!({"max_in_flight": 1}),
    )
    .await;
    let data = s.data.path();
    let mut changes = s.d.executor.changes();
    s.fake.answer_post(ActionAnswer::Held(Box::new(pending())));
    approved(&s.d, &s.clock, data, "b1", 1).await;
    s.fake.action_calls_reach(1).await;
    let late = approved(&s.d, &s.clock, data, "b1", 2).await;
    // Past its deadline while it waits for a permit: once it gives up, its next send is due at
    // its deadline, already past, and the timer runs it at once.
    s.clock.advance(HOUR);
    let changed = tokio::time::timeout(WAIT, async {
        loop {
            let change = changes.recv().await.unwrap();
            if change.key == late && change.to != StateName::Sending {
                break change;
            }
        }
    })
    .await
    .expect("the late action's wake didn't run");
    assert_eq!(changed.to, StateName::Expired);
    assert_eq!(state(data, &late), "expired");
    s.fake.release_actions();
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn at_start_an_action_left_sent_is_asked_first_and_a_404_posts_the_same_bytes() {
    let s = setup().await;
    let data = s.data.path().to_owned();
    s.fake.answer_post(ActionAnswer::Held(Box::new(pending())));
    let key = approved(&s.d, &s.clock, &data, "b1", 1).await;
    s.fake.action_calls_reach(1).await;
    s.d.close().await;
    assert_eq!(state(&data, &key), "sent");

    // The bridge never got it (the played one answers 404 by default).
    let d = daemon(
        &data,
        s.secrets.clone(),
        s.clock.clone(),
        ExecutorConfig::default(),
        SPEC_CALL,
    )
    .await;
    s.fake.action_calls_reach(3).await;
    idle(&d).await;
    assert_eq!(
        s.fake.action_calls(),
        [
            format!("POST {key}"),
            format!("GET {key}"),
            format!("POST {key}")
        ]
    );
    let bodies = s.fake.action_bodies();
    assert_eq!(bodies[0], bodies[1]);
    assert_eq!(bodies[1], body(&data, &key));
    assert_eq!(state(&data, &key), "accepted");
    d.close().await;
}

/// `POST /v1/outcomes` with one action outcome: `(accepted, the rejection's code and field)`.
async fn push(s: &Setup, outcome: Value) -> (u64, Option<(String, Option<String>)>) {
    let answer =
        s.d.post("/v1/outcomes", &s.token, &json!({"outcomes": [outcome]}))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let body = &answer.json;
    let rejected = body["rejected"].as_array().unwrap();
    (
        body["accepted"].as_u64().unwrap(),
        rejected.first().map(|r| {
            (
                r["error"]["code"].as_str().unwrap().to_owned(),
                r["error"]["field"].as_str().map(str::to_owned),
            )
        }),
    )
}

fn outcome(key: &str, status: &str) -> Value {
    let mut o = json!({"type": "action", "idempotency_key": key, "status": status,
        "at": "2026-12-15T10:05:14Z"});
    if status == "failed" {
        o["error"] = json!({"code": "upstream_error", "message": "no"});
    }
    o
}

#[tokio::test(flavor = "multi_thread")]
async fn each_pushed_outcome_gets_its_answer() {
    let s = setup().await;
    let data = s.data.path();
    let key = approved(&s.d, &s.clock, data, "b1", 1).await;
    idle(&s.d).await;
    assert_eq!(state(data, &key), "accepted");
    let key = key.as_str();

    // Recorded.
    assert_eq!(push(&s, outcome(key, "succeeded")).await, (1, None));
    assert_eq!(
        state(data, &IdempotencyKey::try_from(key).unwrap()),
        "succeeded"
    );
    // Duplicate: accepted, and nothing changes.
    assert_eq!(push(&s, outcome(key, "succeeded")).await, (1, None));
    // Conflict: an outcome is final.
    assert_eq!(
        push(&s, outcome(key, "failed")).await,
        (0, Some(("conflict".into(), None)))
    );
    assert_eq!(
        state(data, &IdempotencyKey::try_from(key).unwrap()),
        "succeeded"
    );
    // NotFound: no action of this bridge has the key.
    assert_eq!(
        push(&s, outcome("act_01JFAX3K6Q0W8M9V2B7N4C5D1E", "succeeded")).await,
        (0, Some(("not_found".into(), None)))
    );
    // Invalid: a failed outcome that doesn't say why.
    let mut failed = outcome(key, "failed");
    failed["error"] = Value::Null;
    let (accepted, rejection) = push(&s, failed).await;
    assert_eq!(accepted, 0);
    let (code, field) = rejection.unwrap();
    assert_eq!(field.as_deref(), Some("error"), "{code}");
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_anomaly_reaches_the_bridge_s_log_at_error_level() {
    let s = setup().await;
    let data = s.data.path();
    s.fake
        .answer_post(ActionAnswer::Json(409, error("conflict")));
    let key = approved(&s.d, &s.clock, data, "b1", 1).await;
    idle(&s.d).await;
    let anomalies = anomalies(&s.d);
    assert_eq!(anomalies.len(), 1, "{anomalies:?}");
    let DaemonEvent::Anomaly { key: logged, what } = &anomalies[0] else {
        panic!("not an anomaly")
    };
    assert_eq!(logged, &key);
    assert!(what.contains("another body"), "{what}");
    assert_eq!(anomalies[0].level(), LogLevel::Error);
    s.d.close().await;
}

/// The daemon's log at debug level, captured through its own subscriber (`log::init`, its
/// token-masking writer included): this binary's one, installed by the first test that reads
/// it, and kept for every test after.
fn daemon_log() -> &'static Capture {
    static LOG: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let capture = Capture::default();
        let writer = capture.clone();
        armageddond::log::init(tracing::Level::DEBUG, move || writer.clone()).unwrap();
        capture
    })
}

#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
    fn count(&self, text: &str) -> usize {
        self.text().matches(text).count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wake_that_fails_every_time_is_tried_once_per_recheck() {
    const FAILED: &str = "the executor's wake failed";
    let capture = daemon_log();
    let s = setup().await;
    let data = s.data.path();
    unheard(&s.d, "b2").await;
    let key = approved(&s.d, &s.clock, data, "b2", 1).await;
    idle(&s.d).await;
    let next = s.d.store.call(|s| s.next_wake()).await.unwrap().unwrap();
    assert_eq!(armed(&s.d, |_| true).await, Some(next.as_jiff()));

    // A row core can't read: every wake fails from now on, and its time stays past.
    rusqlite::Connection::open(data.join("armageddon.db"))
        .unwrap()
        .execute(
            "UPDATE actions SET finding = 'not json' WHERE idempotency_key = ?1",
            [key.as_str()],
        )
        .unwrap();
    s.clock.set(
        next.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(1))
            .unwrap(),
    );
    let recheck = jiff::SignedDuration::from_secs(60);
    for tries in 1..=5 {
        if tries > 1 {
            s.clock.advance(Duration::from_secs(60));
        }
        let held = s.clock.now().checked_add(recheck).unwrap();
        assert_eq!(armed(&s.d, |at| at == Some(held)).await, Some(held));
        assert_eq!(capture.count(FAILED), tries, "over {} minutes", tries - 1);
        one_timer(&s.clock).await;
    }
    // New work may succeed: a poke tries again at once, within the hold, and holds again after.
    let held = s.clock.now().checked_add(recheck).unwrap();
    s.d.executor.bridge_hello(id("b1")).await.unwrap();
    assert_eq!(armed(&s.d, |at| at == Some(held)).await, Some(held));
    assert_eq!(capture.count(FAILED), 6);
    s.d.close().await;
}

/// The anomalies in bridge `b1`'s log.
fn anomalies(d: &Daemon) -> Vec<DaemonEvent> {
    d.sup
        .tail(&id("b1"), 100)
        .into_iter()
        .filter_map(|line| match line {
            LogLine::Daemon(line) => match line.event {
                Event::Known(event @ DaemonEvent::Anomaly { .. }) => Some(event),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// An anomaly quoting a 409 whose message holds the bridge's own token, as `quote` writes it:
/// what the bridge's log keeps.
async fn anomaly_quoting(quote: impl Fn(&str) -> String) -> (String, String) {
    daemon_log();
    let s = setup().await;
    let token = s.token.expose().to_owned();
    s.fake.answer_post(ActionAnswer::Json(
        409,
        json!({"error": {"code": "conflict", "message": format!("held under {}", quote(&token))}}),
    ));
    approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    idle(&s.d).await;
    let anomalies = anomalies(&s.d);
    s.d.close().await;
    let [DaemonEvent::Anomaly { what, .. }] = anomalies.as_slice() else {
        panic!("not one anomaly: {anomalies:?}")
    };
    (token, what.clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_anomaly_quoting_the_bridge_s_token_keeps_it_masked() {
    let (token, what) = anomaly_quoting(str::to_owned).await;
    assert!(!what.contains(&token), "{what}");
    assert!(what.contains("held under armb_[redacted]"), "{what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_split_by_a_character_the_cleaning_drops_is_masked_whole() {
    let (token, what) = anomaly_quoting(|token| {
        let (prefix, rest) = token.split_at("armb_".len() + 3);
        format!("{prefix}\u{200B}{rest}")
    })
    .await;
    let tail = token.strip_prefix("armb_").unwrap().get(3..).unwrap();
    assert!(!what.contains(tail), "{what}");
    assert!(what.contains("held under armb_[redacted]"), "{what}");
    // The daemon's own line too, whose field is written escaped (`\u{200b}`).
    let log = daemon_log().text();
    let line = log
        .lines()
        .find(|line| line.contains("an action's anomaly") && line.contains("held under"))
        .unwrap_or_else(|| panic!("no anomaly line in {log}"));
    assert!(!log.contains(tail), "{line}");
    assert!(line.contains("held under armb_[redacted]"), "{line}");
    // And the call's own line, whose `?reply` is the bridge's error as it came (M2-mask-env).
    let call = log
        .lines()
        .find(|line| line.contains("an action call") && line.contains("held under"))
        .unwrap_or_else(|| panic!("no call line in {log}"));
    assert!(call.contains("held under armb_[redacted]"), "{call}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_cut_at_the_line_s_end_is_masked_within_its_length() {
    let s = setup().await;
    let token = s.token.expose().to_owned();
    // The first cut keeps `armb_` and three characters of it: masked, the line would be longer.
    let what = format!("{} {token}", "x".repeat(290));
    let key = IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
    s.d.sup
        .log_event(&id("b1"), DaemonEvent::Anomaly { key, what });
    let anomalies = anomalies(&s.d);
    s.d.close().await;
    let [DaemonEvent::Anomaly { what, .. }] = anomalies.as_slice() else {
        panic!("not one anomaly: {anomalies:?}")
    };
    assert!(!what.contains(token.get(..8).unwrap()), "{what}");
    assert_eq!(what.chars().count(), 300, "{what}");
    assert!(what.ends_with('…'), "{what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn log_event_masks_every_line_it_is_given_uncleaned_too() {
    let s = setup().await;
    let token = s.token.expose().to_owned();
    let (prefix, rest) = token.split_at("armb_".len() + 3);
    let key = IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
    let what = format!("held under {prefix}\u{200B}{rest}");
    s.d.sup
        .log_event(&id("b1"), DaemonEvent::Anomaly { key, what });
    s.d.sup.log_event(
        &id("b1"),
        DaemonEvent::SpawnFailed {
            failure: SpawnFailure::Other,
            os_error: format!("no such file: /run/{token}"),
        },
    );
    let anomalies = anomalies(&s.d);
    let os_errors: Vec<String> =
        s.d.sup
            .tail(&id("b1"), 100)
            .into_iter()
            .filter_map(|line| match line {
                LogLine::Daemon(line) => match line.event {
                    Event::Known(DaemonEvent::SpawnFailed { os_error, .. }) => Some(os_error),
                    _ => None,
                },
                _ => None,
            })
            .collect();
    assert_eq!(os_errors, ["no such file: /run/armb_[redacted]"]);
    s.d.close().await;
    let [DaemonEvent::Anomaly { what, .. }] = anomalies.as_slice() else {
        panic!("not one anomaly: {anomalies:?}")
    };
    assert!(!what.contains(rest), "{what}");
    assert_eq!(what, "held under armb_[redacted]");
}

// Check ------------------------------------------------------------------------------------------

fn check(key: &IdempotencyKey) -> CheckAction {
    CheckAction {
        bridge: id("b1"),
        idempotency_key: key.clone(),
    }
}

fn status_of(item: &RecentItem) -> RecentActionState {
    match &item.call {
        RecentCall::Action { status, .. } => *status,
        RecentCall::Request { .. } => panic!("a request: {item:?}"),
    }
}

/// An action whose Post b1 left pending, approved and taken by b1, with Check waiting at most
/// `check_wait` for an answer.
async fn pending_action(check_wait: Duration) -> (Setup, IdempotencyKey) {
    let s = setup_with(
        ExecutorConfig {
            check_wait,
            ..ExecutorConfig::default()
        },
        SPEC_CALL,
        |_| {},
    )
    .await;
    s.fake.answer_post(pending());
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    idle(&s.d).await;
    (s, key)
}

/// A check asks once, never posts again, and answers the action once its Get's answer is
/// recorded, long before its deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_answers_once_its_answer_is_recorded() {
    let (s, key) = pending_action(HOUR).await;
    s.fake.answer_get(succeeded());
    let item = tokio::time::timeout(WAIT, s.d.executor.check_action(check(&key)))
        .await
        .expect("the check waited past its answer")
        .unwrap()
        .unwrap();
    assert_eq!(status_of(&item), RecentActionState::Succeeded);
    assert_eq!(s.d.executor.checks_waiting(), 0);
    idle(&s.d).await;
    assert_eq!(
        s.fake.action_calls(),
        [format!("POST {key}"), format!("GET {key}")]
    );
    s.d.close().await;
}

/// Past its deadline, a check answers the action as it stands, and leaves no wait behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_past_its_deadline_answers_the_action_as_it_stands() {
    let (s, key) = pending_action(Duration::from_millis(300)).await;
    s.fake.answer_get(ActionAnswer::Held(Box::new(succeeded())));
    let item =
        s.d.executor
            .check_action(check(&key))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(status_of(&item), RecentActionState::Pending);
    assert_eq!(s.d.executor.checks_waiting(), 0);
    s.fake.release_actions();
    idle(&s.d).await;
    assert_eq!(
        s.fake.action_calls(),
        [format!("POST {key}"), format!("GET {key}")]
    );
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_waiting_ends_when_the_daemon_stops() {
    let (s, key) = pending_action(HOUR).await;
    s.fake.answer_get(ActionAnswer::Held(Box::new(pending())));
    let executor = s.d.executor.clone();
    let checking = tokio::spawn(async move { executor.check_action(check(&key)).await });
    s.fake.action_calls_reach(2).await;
    s.d.close().await;
    // Answered, or refused for the store gone: either way, not an hour later.
    let _ = tokio::time::timeout(WAIT, checking)
        .await
        .expect("the check still waits after the daemon stopped")
        .unwrap();
}

/// QA 02a7a2a/02: a comment refused because its ticket moved on read "the ticket is
/// ticket_status: found In Progress now". The bridge answers with the error the mock's Jira
/// sends (crates/mock/tests/sources.rs pins it), and the card has what was found: the status
/// alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_bridges_refusal_puts_what_it_found_on_the_card() {
    let s = setup_with(ExecutorConfig::default(), SPEC_CALL, |h| {
        h["system"] = json!("jira");
        h["action_kinds"].as_array_mut().unwrap().push(json!({
            "kind": "ticket.comment", "label": "Comment",
            "preconditions": ["ticket_status", "exists"]
        }));
    })
    .await;
    let refused = json!({
        "code": "precondition_failed",
        "message": "ticket_status: found In Progress",
        "field": "preconditions.ticket_status",
        "found": "In Progress"
    });
    s.fake.answer_post(ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "rejected",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": refused
        }}),
    ));
    let prepared = armageddon_proto::Timestamp::from(s.clock.now());
    let id = proposed(
        &s.d,
        &s.clock,
        json!({
            "key": "comment",
            "workstream": {"target": "none"},
            "bridge": "b1",
            "kind": "ticket.comment",
            "payload": {"ticket": "jira:issue:PAY-42", "text": "Fix in pay/api!123.",
                "text_format": "plain"},
            "packet": {"why_now": "a test", "provenance": {"by": "dev"}, "prepared_at": prepared},
            "context": {"objects": [{"bridge": "b1", "fetched_at": prepared, "object": {
                "ref": "jira:issue:PAY-42", "title": "PAY-42 Refund rounding",
                "fields": {"status": "In Review"}
            }}]}
        }),
    )
    .await;
    let key = approve(&s.d, s.data.path(), &id).await;
    idle(&s.d).await;
    assert_eq!(state(s.data.path(), &key), "rejected");
    let sent: Value = serde_json::from_slice(&s.fake.action_bodies()[0]).unwrap();
    assert_eq!(
        sent["preconditions"]["ticket_status"], "In Review",
        "{sent}"
    );
    let get = GetProposal { id };
    let proposal =
        s.d.store
            .call(move |st| Ok(st.proposal(&get)))
            .await
            .unwrap()
            .unwrap();
    let state = serde_json::to_value(&proposal.brief.state).unwrap();
    assert_eq!(state["state"], "not_sent", "{state}");
    assert_eq!(state["precondition"], "ticket_status", "{state}");
    assert_eq!(state["found"], "In Progress", "{state}");
    assert_eq!(state["by"], "bridge", "{state}");
}

/// On one thread the spawned call can't run until we yield. Between carry and that
/// first poll, a replacement bridge has said hello at a different address.
#[tokio::test]
async fn readd_cannot_redirect_a_queued_call() {
    use armageddon_core::effects::{Effect, Executed};

    let s = setup().await;
    let replacement = Fake::start().await;
    let bridge = id("b1");
    let key = IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap();
    s.d.executor.carry(Executed {
        effects: vec![Effect::Get {
            bridge: bridge.clone(),
            key: key.clone(),
            call: 1,
        }],
        ..Executed::default()
    });
    s.d.links.hello_accepted(
        &bridge,
        &serde_json::from_value(hello(&replacement.url)).unwrap(),
        Default::default(),
        s.clock.now(),
    );
    idle(&s.d).await;
    assert!(replacement.action_calls().is_empty());
    assert!(s.fake.action_calls().is_empty());
    s.d.close().await;
}

#[tokio::test]
async fn readd_at_the_same_url_cannot_take_a_post_waiting_for_a_permit() {
    let s = setup_with(ExecutorConfig::default(), SPEC_CALL, |h| {
        h["limits"] = json!({"max_in_flight": 1});
    })
    .await;
    let bridge = id("b1");
    let caller = s.d.links.action_caller(&bridge).unwrap();
    let held = caller.permits.try_acquire().unwrap();
    let key = approved(&s.d, &s.clock, s.data.path(), "b1", 1).await;
    // This runtime has one thread. Let the queued Post run to its permit wait.
    tokio::task::yield_now().await;
    assert!(s.fake.action_calls().is_empty());
    s.d.registry.remove(&bridge).await.unwrap();
    let replacement = s.fake.replace().await;
    let token = s.d.register_url("b1", &replacement.url).await;
    s.d.hello(&token, &replacement.url).await;
    drop(held);
    idle(&s.d).await;
    assert!(
        replacement.action_calls().is_empty(),
        "{:?}",
        replacement.action_calls()
    );
    assert_eq!(
        calls(s.data.path(), &key),
        calls_of(&["post not_delivered"])
    );
    s.d.close().await;
}

#[tokio::test]
async fn create_carries_the_withdrawal_in_the_writer_even_if_its_waiter_is_dropped() {
    use armageddon_proto::local_api::search::{SearchQuery, Section};
    use armageddon_proto::local_api::workstreams::CreateWorkstream;

    let Setup { d, clock, .. } = setup().await;
    let now = clock.now();
    let (suggestion, link) = d
        .store
        .call(move |s| {
            let mut assigned = common::event(1);
            assigned["kind"] = json!("ticket.assigned");
            assigned["subject"] = json!("slack:ticket:PAY-57");
            assigned["subject_title"] = json!("PAY-57 refunds");
            let event = armageddon_proto::PerItem::Valid(serde_json::from_value(assigned).unwrap());
            let (_, out) = s.ingest_events(&id("b1"), &[event], now)?;
            let hits = s
                .search_query(&SearchQuery {
                    text: "PAY-57".into(),
                    section: Some(Section::Refs),
                    ..SearchQuery::default()
                })
                .unwrap();
            Ok((
                out.suggested.into_iter().next().unwrap(),
                hits.refs.first().unwrap().workstream_link().unwrap(),
            ))
        })
        .await
        .unwrap();
    let params: CreateWorkstream = serde_json::from_value(json!({
        "key":"lost-waiter","title":"Refunds","links":[link]
    }))
    .unwrap();

    // The writer has room to queue the call but cannot commit until released.
    let (release, gate) = common::hold_writer(d.store.clone()).await;
    let changes = &d.executor_changes;
    changes.take();
    changes.take_activity();
    tokio::select! {
        biased;
        result = d.executor.create_workstream(params.clone()) => panic!("writer held: {result:?}"),
        () = std::future::ready(()) => {}
    }
    release.send(()).unwrap();
    gate.await.unwrap();
    d.store.call(|_| Ok(())).await.unwrap();
    let dirty = changes.take();
    assert!(
        dirty.proposals && dirty.workstreams && dirty.activity,
        "{dirty:?}"
    );
    assert_eq!(changes.take_activity().of, [suggestion]);
    assert!(changes.take_notices().is_empty());
    d.executor.create_workstream(params).await.unwrap();
    let replay = changes.take();
    assert!(replay.is_empty(), "replay marked {replay:?}");
    assert!(changes.take_activity().of.is_empty());
    assert!(changes.take_notices().is_empty());
    d.close().await;
}

#[tokio::test]
async fn undo_and_defer_publish_and_rearm_inside_the_writer_after_the_waiter_leaves() {
    use armageddon_proto::local_api::proposals::{DeferSuggestions, DeferralStatus, UndoDefer};

    async fn abandon(d: &Daemon, call: impl Future) {
        let (release, gate) = common::hold_writer(d.store.clone()).await;
        tokio::select! {
            biased;
            _ = call => panic!("writer held"),
            () = std::future::ready(()) => {}
        }
        release.send(()).unwrap();
        gate.await.unwrap();
        d.store.call(|_| Ok(())).await.unwrap();
    }

    let Setup { d, clock, fake, .. } = setup().await;
    // Let the fake bridge's scopes go stale first. The single timer can
    // then show the deferral's own wake and its cancellation on Undo.
    clock.advance(HOUR);
    armed(&d, |at| at.is_none()).await;
    let now = clock.now();
    let review = d
        .store
        .call(move |s| {
            let events = [1, 2].map(|n| {
                armageddon_proto::PerItem::Valid(
                    serde_json::from_value(common::assigned(n)).unwrap(),
                )
            });
            s.ingest_events(&id("b1"), &events, now)?;
            Ok(
                s.preview_defer_suggestions(now, &jiff::tz::TimeZone::system())
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let command = DeferSuggestions {
        key: "disconnected".try_into().unwrap(),
        revision: review.revision,
        until: review.until,
    };
    let changes = &d.executor_changes;
    changes.take();
    changes.take_activity();
    let quiet = || {
        let dirty = changes.take();
        assert!(dirty.is_empty(), "{dirty:?}");
        assert_eq!(changes.take_activity(), Default::default());
        assert!(changes.take_notices().is_empty());
    };
    abandon(&d, d.executor.defer_suggestions(command.clone())).await;
    let dirty = changes.take();
    assert!(
        dirty.proposals && dirty.activity && !dirty.agents,
        "{dirty:?}"
    );
    assert_eq!(changes.take_activity().named.len(), 2);
    assert!(changes.take_notices().is_empty());
    assert_eq!(armed(&d, |_| true).await, Some(command.until.as_jiff()));
    let receipt = d.executor.defer_suggestions(command.clone()).await.unwrap();
    assert_eq!(receipt.status, DeferralStatus::Active);
    assert_eq!(receipt.items, review.items);
    quiet();

    let undo = UndoDefer { id: receipt.id };
    abandon(&d, d.executor.undo_defer(undo.clone())).await;
    let dirty = changes.take();
    assert!(
        dirty.proposals && dirty.activity && !dirty.agents,
        "{dirty:?}"
    );
    let ids = review
        .items
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
    assert_eq!(changes.take_activity().of, ids);
    assert!(changes.take_notices().is_empty());
    assert_eq!(armed(&d, |_| true).await, None);
    let undone = d.executor.undo_defer(undo).await.unwrap();
    assert_eq!(undone.status, DeferralStatus::Undone);
    assert_eq!(d.executor.defer_suggestions(command).await.unwrap(), undone);
    quiet();
    assert!(fake.action_calls().is_empty() && fake.requests().is_empty());
    d.close().await;
}
