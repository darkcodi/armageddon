//! The daemon calling its bridges (SPEC §9, §13), against fake bridges on 127.0.0.1:0, with
//! the health loop and the deadlines on a clock moved by hand.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddon_core::secrets::Secrets;
use armageddon_core::store::{RequestState, StoredRequest};
use armageddon_core::token::Token;
use armageddon_proto::local_api::bridges::TestResult;
use armageddon_proto::local_api::{ApiErrorCode, BridgeStatus, CallFailure};
use armageddon_proto::requests::RequestStatus;
use armageddon_proto::vocab::RequestKind;
use armageddon_proto::{RequestId, Revision, ScopeId, SettingsPut};
use armageddond::links::LinksConfig;
use armageddond::registry::RegistryError;
use armageddond::supervisor::RunState;
use armageddond::timer::ManualTimer;
use common::fake::{Fake, PutAnswer};
use common::{Daemon, config, event, hello, id, start_with};
use serde_json::{Map, Value, json};

const MINUTE: Duration = Duration::from_secs(60);

struct Setup {
    _data: tempfile::TempDir,
    d: Daemon,
    timer: Arc<ManualTimer>,
    fake: Fake,
}

async fn setup() -> Setup {
    setup_with(LinksConfig::default()).await
}

async fn setup_with(links: LinksConfig) -> Setup {
    let data = tempfile::tempdir().unwrap();
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let d = start_with(data.path(), Arc::default(), config(), timer.clone(), links).await;
    let fake = Fake::start().await;
    Setup {
        _data: data,
        d,
        timer,
        fake,
    }
}

/// A hello for `url` that declares settings, `object`, `scan`, a vendor kind and `extra`. Its
/// scopes are scanned on events only: on a timer, the executor's would wait for their time to
/// go stale beside the sweeper and the bridge's loop, which these tests count.
fn full_hello(url: &str, extra: impl FnOnce(&mut Value)) -> Value {
    let mut h = hello(url);
    for scope in h["scopes"].as_array_mut().unwrap() {
        scope["interval_seconds"] = Value::Null;
    }
    h["settings_schema"] = json!({"type": "object", "properties": {
        "channel": {"type": "string"},
        "api_token": {"type": "string", "format": "secret"}
    }});
    h["request_kinds"] = json!([
        {"kind": "test.ping"},
        {"kind": "object"},
        {"kind": "scan"},
        {"kind": "x.slack.lookup",
         "params_schema": {"type": "object", "required": ["q"],
                           "properties": {"q": {"type": "string", "pattern": "^[a-z]+$"}}},
         "result_schema": {"type": "object", "required": ["found"]}}
    ]);
    extra(&mut h);
    h
}

/// A URL bridge `slack` at the fake, enabled, with its hello accepted.
async fn url_bridge(s: &Setup, extra: impl FnOnce(&mut Value)) -> Token {
    let token = s.d.register_url("slack", &s.fake.url).await;
    let answer =
        s.d.post("/v1/hello", &token, &full_hello(&s.fake.url, extra))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    token
}

/// Polls `f` every 10 ms for up to 10 s.
async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// One health round: once the sweeper and the bridge's loop are both waiting, a minute passes,
/// and the round is over when both wait again.
async fn round(s: &Setup) {
    until("both waits", || s.timer.sleepers() == 2).await;
    s.timer.advance(MINUTE);
    until("both waits again", || s.timer.sleepers() == 2).await;
}

fn status(s: &Setup) -> BridgeStatus {
    s.d.registry.status(&id("slack")).unwrap().status
}

async fn request(d: &Daemon, rid: &RequestId) -> StoredRequest {
    let rid = rid.clone();
    d.store
        .call(move |s| s.request(&rid))
        .await
        .unwrap()
        .unwrap()
}

async fn until_state(d: &Daemon, rid: &RequestId, state: RequestState) -> StoredRequest {
    for _ in 0..1000 {
        let r = request(d, rid).await;
        if r.state == state {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{rid} never became {state:?}: {:?}", request(d, rid).await);
}

fn kind(k: &str) -> RequestKind {
    RequestKind::try_from(k).unwrap()
}

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn in_(timer: &ManualTimer, d: Duration) -> jiff::Timestamp {
    timer
        .now()
        .checked_add(jiff::SignedDuration::try_from(d).unwrap())
        .unwrap()
}

// Last heard from ---------------------------------------------------------------

async fn heard(d: &Daemon) -> Vec<(armageddon_proto::BridgeId, armageddon_proto::Timestamp)> {
    d.store.call(|s| s.heard()).await.unwrap()
}

/// What the keeper hadn't written yet when the daemon stops is written as it stops. On one
/// thread, nothing runs between `heard` and the stop, so only the stop can write it.
#[tokio::test]
async fn the_last_time_heard_is_kept_as_the_daemon_stops() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    // The hello is heard on the ingest's clock (the system's here), then kept by the keeper.
    for _ in 0..1000 {
        if !heard(&s.d).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let kept = heard(&s.d).await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    let later = kept[0].1.as_jiff() + jiff::SignedDuration::from_mins(1);
    s.d.links.heard(&id("slack"), later);
    s.d.links.shutdown().await;
    assert_eq!(heard(&s.d).await, [(id("slack"), later.into())]);
}

// Health ------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn three_failed_checks_make_a_bridge_unreachable_and_one_answer_clears_it() {
    let s = setup().await;
    let token = s.d.register_url("slack", &s.fake.url).await;
    assert!(
        matches!(status(&s), BridgeStatus::Starting { .. }),
        "{:?}",
        status(&s)
    );
    let answer =
        s.d.post("/v1/hello", &token, &full_hello(&s.fake.url, |_| {}))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert!(
        matches!(status(&s), BridgeStatus::Ok { .. }),
        "{:?}",
        status(&s)
    );

    round(&s).await;
    assert_eq!(s.fake.health_calls(), 1);
    // The bridge is called with its own token.
    assert!(
        s.fake
            .state
            .tokens
            .lock()
            .unwrap()
            .iter()
            .all(|t| *t == format!("Bearer {}", token.expose()))
    );

    s.fake.set_healthy(false);
    for n in 1..=2 {
        round(&s).await;
        assert_eq!(s.fake.health_calls(), 1 + n);
        assert!(
            matches!(status(&s), BridgeStatus::Ok { .. }),
            "{:?}",
            status(&s)
        );
    }
    round(&s).await;
    let BridgeStatus::Unreachable {
        failures: 3,
        since: first,
        ..
    } = status(&s)
    else {
        panic!("{:?}", status(&s));
    };

    s.fake.set_healthy(true);
    round(&s).await;
    assert!(
        matches!(status(&s), BridgeStatus::Ok { .. }),
        "{:?}",
        status(&s)
    );

    // Unreachable again: since the third failure of this run, not the last one's.
    s.fake.set_healthy(false);
    for _ in 0..3 {
        round(&s).await;
    }
    let BridgeStatus::Unreachable {
        failures: 3,
        since: again,
        ..
    } = status(&s)
    else {
        panic!("{:?}", status(&s));
    };
    assert_eq!(again, s.timer.now().into());
    assert!(again > first);
    s.d.close().await;
}

/// Three health checks answered `401`: unreachable by a refused token, not "not answering";
/// three answered `500`: the status says that instead.
#[tokio::test(flavor = "multi_thread")]
async fn checks_answered_401_are_a_token_refused() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    s.fake.accept_only(Some("another token"));
    for _ in 0..3 {
        round(&s).await;
    }
    let BridgeStatus::Unreachable {
        failures: 3,
        failure,
        ..
    } = status(&s)
    else {
        panic!("{:?}", status(&s));
    };
    assert_eq!(failure, Some(CallFailure::Unauthorized));

    s.fake.accept_only(None);
    s.fake.set_healthy(false);
    round(&s).await;
    let BridgeStatus::Unreachable { failure, .. } = status(&s) else {
        panic!("{:?}", status(&s));
    };
    assert_eq!(failure, Some(CallFailure::Status { status: 500 }));
    s.d.close().await;
}

/// Regenerated, a URL bridge is waiting to connect at once, the clock unmoved, and stays so
/// while it answers the new token `401`; its hello with the new token brings it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_url_bridge_regenerated_waits_to_connect_until_its_hello_with_the_new_token() {
    let s = setup().await;
    let old = url_bridge(&s, |_| {}).await;
    round(&s).await;
    assert!(
        matches!(status(&s), BridgeStatus::Ok { .. }),
        "{:?}",
        status(&s)
    );
    // The bridge holds the old token until it is given the new one.
    s.fake.accept_only(Some(old.expose()));

    let at = s.timer.now();
    let new =
        s.d.registry
            .regenerate(&id("slack"))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        status(&s),
        BridgeStatus::Starting {
            since: at.into(),
            hello_refused: None
        }
    );
    for _ in 0..3 {
        round(&s).await;
    }
    assert!(
        matches!(status(&s), BridgeStatus::Starting { .. }),
        "{:?}",
        status(&s)
    );

    // Given the new token, it says hello with it: connected, checked at once.
    s.fake.accept_only(Some(new.expose()));
    let calls = s.fake.health_calls();
    let answer =
        s.d.post("/v1/hello", &new, &full_hello(&s.fake.url, |_| {}))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    until("ok at once", || {
        matches!(status(&s), BridgeStatus::Ok { .. })
    })
    .await;
    assert_eq!(s.fake.health_calls(), calls + 1);
    s.d.close().await;
}

/// A hello taken while the checks fail: the bridge is checked at once, not at the next round.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_taken_while_checks_fail_is_checked_at_once() {
    let s = setup().await;
    let token = url_bridge(&s, |_| {}).await;
    s.fake.set_healthy(false);
    for _ in 0..3 {
        round(&s).await;
    }
    assert!(
        matches!(status(&s), BridgeStatus::Unreachable { .. }),
        "{:?}",
        status(&s)
    );
    s.fake.set_healthy(true);
    let calls = s.fake.health_calls();
    let answer =
        s.d.post("/v1/hello", &token, &full_hello(&s.fake.url, |_| {}))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    until("ok at once", || {
        matches!(status(&s), BridgeStatus::Ok { .. })
    })
    .await;
    assert_eq!(s.fake.health_calls(), calls + 1);
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_counts_with_the_loop() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    s.fake.set_healthy(false);
    round(&s).await;
    round(&s).await;
    assert!(matches!(status(&s), BridgeStatus::Ok { .. }));
    let result = s.d.links.test(&id("slack")).await.unwrap();
    assert!(matches!(result, TestResult::Failed { .. }), "{result:?}");
    assert!(
        matches!(status(&s), BridgeStatus::Unreachable { failures: 3, .. }),
        "{:?}",
        status(&s)
    );
    s.fake.set_healthy(true);
    let result = s.d.links.test(&id("slack")).await.unwrap();
    assert!(matches!(result, TestResult::Answered { .. }), "{result:?}");
    assert!(matches!(status(&s), BridgeStatus::Ok { .. }));
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_bridge_is_not_checked_and_a_removed_one_ends_its_loop() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    assert_eq!(s.d.links.tasks(), 1);

    s.d.registry.set_enabled(&id("slack"), false).await.unwrap();
    assert_eq!(s.d.links.tasks(), 0);
    let stopped = s.d.links.settings(&id("slack")).await.unwrap_err();
    assert_eq!(stopped.code, ApiErrorCode::Unavailable);
    assert_eq!(s.fake.settings_calls(), 0);
    assert!(matches!(status(&s), BridgeStatus::Stopped { .. }));
    for _ in 0..5 {
        until("the sweeper's wait", || s.timer.sleepers() == 1).await;
        s.timer.advance(MINUTE);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.fake.health_calls(), 0);

    // Enabled again, it is called by its stored hello.
    s.d.registry.set_enabled(&id("slack"), true).await.unwrap();
    assert_eq!(s.d.links.tasks(), 1);
    round(&s).await;
    assert_eq!(s.fake.health_calls(), 1);

    s.d.registry.remove(&id("slack")).await.unwrap();
    assert_eq!(s.d.links.tasks(), 0);
    for _ in 0..3 {
        until("the sweeper's wait", || s.timer.sleepers() == 1).await;
        s.timer.advance(MINUTE);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.fake.health_calls(), 1);
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn past_max_in_flight_a_call_waits_and_a_health_check_is_skipped() {
    let s = setup().await;
    url_bridge(&s, |h| h["limits"] = json!({"max_in_flight": 2})).await;
    s.fake.hold(true);
    let links = s.d.links.clone();
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let links = links.clone();
            tokio::spawn(async move { links.settings(&id("slack")).await })
        })
        .collect();
    until("two calls held", || s.fake.settings_calls() == 2).await;
    let third = tokio::spawn({
        let links = links.clone();
        async move { links.settings(&id("slack")).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        s.fake.settings_calls(),
        2,
        "a third call went past the limit"
    );

    // Health finds no permit free: no check, and nothing counted against the bridge.
    round(&s).await;
    assert_eq!(s.fake.health_calls(), 0);
    assert!(matches!(status(&s), BridgeStatus::Ok { .. }));

    s.fake.hold(false);
    for call in calls {
        call.await.unwrap().unwrap();
    }
    third.await.unwrap().unwrap();
    assert_eq!(s.fake.settings_calls(), 3);
    // Links holds the store's handle, as the registry does: every copy goes before it closes.
    drop(links);
    s.d.close().await;
}

// Settings ----------------------------------------------------------------------

fn put(base: &str) -> SettingsPut {
    serde_json::from_value(json!({
        "base_revision": base,
        "values": {"channel": "C0456"},
        "secrets": {}
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_read_and_written_through_the_bridge() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    let links = &s.d.links;
    let got = links.settings(&id("slack")).await.unwrap();
    assert_eq!(got.settings.revision.as_str(), "r1");
    assert_eq!(got.settings.values["channel"], json!("C0123"));
    assert_eq!(
        got.schema.unwrap()["properties"]["api_token"]["format"],
        json!("secret")
    );

    let conflict = links
        .put_settings(&id("slack"), &put("r0"))
        .await
        .unwrap_err();
    assert_eq!(conflict.code, ApiErrorCode::Conflict);
    assert_eq!(
        conflict.details.revision,
        Some(Revision::try_from("r1").unwrap())
    );

    s.fake.answer_puts(PutAnswer::Invalid);
    let invalid = links
        .put_settings(&id("slack"), &put("r1"))
        .await
        .unwrap_err();
    assert_eq!(invalid.code, ApiErrorCode::InvalidSettings);
    assert_eq!(invalid.details.problems[0].path, "channel");

    s.fake.answer_puts(PutAnswer::Saved {
        restart_required: true,
    });
    let saved = links.put_settings(&id("slack"), &put("r1")).await.unwrap();
    assert_eq!(saved.revision.as_str(), "r2");
    assert!(saved.restart_required);
    // A URL bridge keeps nothing of it: whoever runs it restarts it.
    assert!(!links.restart_required(&id("slack")));
    assert!(!s.d.registry.status(&id("slack")).unwrap().restart_required);
    assert!(matches!(
        s.d.registry.restart(&id("slack")).await,
        Err(RegistryError::NotCommand(_))
    ));
    s.d.close().await;
}

/// A command bridge `jira` running `sleep`, its calls answered by `fake`, with its hello sent
/// once its process runs. Gives its pid.
async fn command_bridge(s: &Setup, fake: &Fake) -> u32 {
    let token = s.d.register_command("jira").await;
    let pid = running(s).await;
    let answer =
        s.d.post("/v1/hello", &token, &full_hello(&fake.url, |_| {}))
            .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    pid
}

async fn running(s: &Setup) -> u32 {
    for _ in 0..1000 {
        if let Some(RunState::Running { pid, .. }) = s.d.sup.status(&id("jira")) {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("jira never ran");
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_required_holds_until_the_process_starts_again_and_nothing_restarts_it() {
    let s = setup().await;
    let pid = command_bridge(&s, &s.fake).await;
    let jira = id("jira");
    s.fake.answer_puts(PutAnswer::Saved {
        restart_required: true,
    });
    s.d.links.put_settings(&jira, &put("r1")).await.unwrap();
    assert!(s.d.registry.status(&jira).unwrap().restart_required);

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        matches!(s.d.sup.status(&jira), Some(RunState::Running { pid: p, .. }) if p == pid),
        "the daemon restarted it by itself"
    );
    assert!(s.d.links.restart_required(&jira));

    s.d.registry.restart(&jira).await.unwrap();
    let again = running(&s).await;
    assert_ne!(again, pid);
    assert!(!s.d.links.restart_required(&jira));
    // The new process hasn't said hello: the hello on record is the last one's, whose port
    // may be gone, so nothing calls it.
    let early = s.d.links.settings(&jira).await.unwrap_err();
    assert_eq!(early.code, ApiErrorCode::Unavailable, "{early:?}");
    assert_eq!(s.fake.settings_calls(), 0);
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_hello_moves_the_calls_to_its_base_url() {
    let s = setup().await;
    let other = Fake::start().await;
    command_bridge(&s, &s.fake).await;
    s.d.links.settings(&id("jira")).await.unwrap();
    assert_eq!((s.fake.settings_calls(), other.settings_calls()), (1, 0));

    let json = s.d.secrets.get("bridge/jira").unwrap().unwrap();
    let token = armageddon_core::secrets::BridgeSecrets::from_json(&json)
        .unwrap()
        .token;
    s.d.hello(&token, &other.url).await;
    s.d.links.settings(&id("jira")).await.unwrap();
    assert_eq!((s.fake.settings_calls(), other.settings_calls()), (1, 1));
    s.d.close().await;
}

// Requests ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_retried_with_the_same_id_and_bytes() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    s.fake
        .state
        .request_failures
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let rid =
        s.d.links
            .request(
                &id("slack"),
                kind("test.ping"),
                Map::new(),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    until_state(&s.d, &rid, RequestState::Sent).await;
    let sent = s.fake.requests();
    assert_eq!(sent.len(), 3);
    assert!(sent.windows(2).all(|w| w[0] == w[1]));
    let body: Value = serde_json::from_slice(&sent[0]).unwrap();
    assert_eq!(body["request_id"], json!(rid.as_str()));
    assert_eq!(body["kind"], json!("test.ping"));
    // The send task sets `Sent` itself, then returns and is counted out: wait for the count.
    until("only the health loop: the send has ended", || {
        s.d.links.tasks() == 1
    })
    .await;
    s.d.close().await;
}

fn outcome(rid: &RequestId, status: &str, at: &str, result: Value) -> Value {
    json!({"outcomes": [{
        "type": "request",
        "request_id": rid.as_str(),
        "status": status,
        "at": at,
        "events": 2,
        "result": result,
        "error": if status == "failed" { json!({"code": "upstream_error", "message": "gone"}) } else { Value::Null },
    }]})
}

const REF: &str = "slack:msg:C0123:1734259000.000050";

#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_completes_a_request_once_and_its_events_are_found_by_its_id() {
    let s = setup().await;
    let token = url_bridge(&s, |_| {}).await;
    let rid =
        s.d.links
            .request(
                &id("slack"),
                kind("object"),
                params(json!({"ref": REF})),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    until_state(&s.d, &rid, RequestState::Sent).await;

    let mut found = json!({"events": [event(1), event(2)]});
    for e in found["events"].as_array_mut().unwrap() {
        e["request_id"] = json!(rid.as_str());
    }
    assert_eq!(s.d.post("/v1/events", &token, &found).await.status, 200);
    let done = outcome(
        &rid,
        "completed",
        "2026-12-15T10:00:00Z",
        json!({"ref": REF, "title": "Deploy"}),
    );
    let answer = s.d.post("/v1/outcomes", &token, &done).await;
    assert_eq!(answer.json["accepted"], json!(1), "{answer:?}");

    let stored = request(&s.d, &rid).await;
    assert_eq!(stored.state, RequestState::Completed);
    let outcome_stored = stored.outcome.clone().unwrap();
    assert_eq!(outcome_stored.status, RequestStatus::Completed);
    assert_eq!(outcome_stored.result.unwrap()["title"], json!("Deploy"));
    let bridge = id("slack");
    let events = {
        let rid = rid.clone();
        s.d.store
            .call(move |st| st.request_events(&bridge, &rid))
            .await
            .unwrap()
    };
    assert_eq!(events.len(), 2);

    // The same outcome again changes nothing; another one is a conflict.
    let answer = s.d.post("/v1/outcomes", &token, &done).await;
    assert_eq!(answer.json["accepted"], json!(1), "{answer:?}");
    assert_eq!(request(&s.d, &rid).await, stored);
    let other = outcome(&rid, "failed", "2026-12-15T10:01:00Z", Value::Null);
    let answer = s.d.post("/v1/outcomes", &token, &other).await;
    assert_eq!(answer.json["accepted"], json!(0), "{answer:?}");
    assert_eq!(
        answer.json["rejected"][0]["error"]["code"],
        json!("conflict")
    );
    assert_eq!(request(&s.d, &rid).await, stored);

    // An id nobody asked for.
    let unknown = armageddon_core::ids::request_id(jiff::Timestamp::now()).unwrap();
    let answer =
        s.d.post(
            "/v1/outcomes",
            &token,
            &outcome(&unknown, "completed", "2026-12-15T10:00:00Z", Value::Null),
        )
        .await;
    assert_eq!(
        answer.json["rejected"][0]["error"]["code"],
        json!("not_found")
    );
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_its_kind_refuses_is_stored_marked() {
    let s = setup().await;
    let token = url_bridge(&s, |_| {}).await;
    let object =
        s.d.links
            .request(
                &id("slack"),
                kind("object"),
                params(json!({"ref": REF})),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    let lookup =
        s.d.links
            .request(
                &id("slack"),
                kind("x.slack.lookup"),
                params(json!({"q": "deploy"})),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    for (rid, result, problem) in [
        (&object, json!({"ref": "not a ref"}), "ref"),
        (&lookup, json!({"lost": true}), "found"),
    ] {
        until_state(&s.d, rid, RequestState::Sent).await;
        let answer =
            s.d.post(
                "/v1/outcomes",
                &token,
                &outcome(rid, "completed", "2026-12-15T10:00:00Z", result),
            )
            .await;
        assert_eq!(answer.json["accepted"], json!(1), "{answer:?}");
        let stored = request(&s.d, rid).await.outcome.unwrap();
        assert_eq!(stored.result, None);
        let why = stored.invalid_result.unwrap();
        assert!(why.contains(problem), "{why}");
    }
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn params_are_checked_before_anything_is_sent() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    let links = &s.d.links;
    let deadline = in_(&s.timer, MINUTE);
    for (k, p, path) in [
        ("x.slack.lookup", json!({}), "params"),
        ("x.slack.lookup", json!({"q": "(?=x)"}), "params"),
        ("object", json!({"ref": 5}), "params.ref"),
        ("thread", json!({"ref": REF}), "kind"),
    ] {
        let e = links
            .request(&id("slack"), kind(k), params(p.clone()), deadline)
            .await
            .unwrap_err();
        assert_eq!(e.code, ApiErrorCode::InvalidParams, "{k} {p}");
        assert_eq!(e.details.path.as_deref(), Some(path), "{k} {p}: {e:?}");
    }
    let past = links
        .request(&id("slack"), kind("test.ping"), Map::new(), s.timer.now())
        .await
        .unwrap_err();
    assert_eq!(past.details.path.as_deref(), Some("deadline"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(s.fake.requests().is_empty());
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn past_its_deadline_a_request_expires_and_a_late_outcome_still_decides_it() {
    let s = setup().await;
    let token = url_bridge(&s, |_| {}).await;
    let deadline = in_(&s.timer, 2 * MINUTE);
    let rid =
        s.d.links
            .request(&id("slack"), kind("test.ping"), Map::new(), deadline)
            .await
            .unwrap();
    until_state(&s.d, &rid, RequestState::Sent).await;
    s.timer.advance(3 * MINUTE);
    until_state(&s.d, &rid, RequestState::Expired).await;

    let late = deadline
        .checked_add(jiff::SignedDuration::from_secs(30))
        .unwrap()
        .to_string();
    let answer =
        s.d.post(
            "/v1/outcomes",
            &token,
            &outcome(&rid, "completed", &late, json!({"pong": true})),
        )
        .await;
    assert_eq!(answer.json["accepted"], json!(1), "{answer:?}");
    let stored = request(&s.d, &rid).await;
    assert_eq!(stored.state, RequestState::Completed);
    assert_eq!(stored.outcome.unwrap().result, Some(json!({"pong": true})));
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deadline_sooner_than_the_sweeper_s_minute_is_kept() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    // The sweeper sleeps for its minute; the new request wakes it to sleep until 10 s.
    until("the sweeper's wait", || s.timer.sleepers() == 2).await;
    let rid =
        s.d.links
            .request(
                &id("slack"),
                kind("test.ping"),
                Map::new(),
                in_(&s.timer, Duration::from_secs(10)),
            )
            .await
            .unwrap();
    until_state(&s.d, &rid, RequestState::Sent).await;
    until("the sweeper's new wait", || s.timer.sleepers() == 2).await;
    s.timer.advance(Duration::from_secs(11));
    until_state(&s.d, &rid, RequestState::Expired).await;
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_final_answer_is_recorded_and_a_refusal_fails_the_request() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    *s.fake.state.final_outcome.lock().unwrap() = Some(json!({
        "request_id": "req_00000000000000000000000000",
        "status": "completed",
        "at": "2026-12-15T10:00:00Z",
        "result": {"ref": "not a ref"}
    }));
    let rid =
        s.d.links
            .request(
                &id("slack"),
                kind("object"),
                params(json!({"ref": REF})),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    let done = until_state(&s.d, &rid, RequestState::Completed).await;
    // Checked as a pushed one is.
    assert!(
        done.outcome
            .unwrap()
            .invalid_result
            .unwrap()
            .contains("ref")
    );

    *s.fake.state.final_outcome.lock().unwrap() = None;
    s.fake
        .state
        .refuse_requests
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let rid =
        s.d.links
            .request(
                &id("slack"),
                kind("test.ping"),
                Map::new(),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    let failed = until_state(&s.d, &rid, RequestState::Failed).await;
    assert_eq!(failed.error.unwrap().code.as_str(), "unknown_kind");
    // Refused: not tried again.
    assert_eq!(s.fake.requests().len(), 2);
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_request_expires_at_its_deadline_after_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let secrets: Arc<armageddon_core::secrets::MemorySecrets> = Arc::default();
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let fake = Fake::start().await;
    let d = start_with(
        data.path(),
        secrets.clone(),
        config(),
        timer.clone(),
        LinksConfig::default(),
    )
    .await;
    let token = d.register_url("slack", &fake.url).await;
    d.hello(&token, &fake.url).await;
    // The bridge holds the request: it is still `created` when the daemon stops.
    fake.hold(true);
    let deadline = in_(&timer, 2 * MINUTE);
    let rid = d
        .links
        .request(&id("slack"), kind("test.ping"), Map::new(), deadline)
        .await
        .unwrap();
    until("the request at the bridge", || fake.requests().len() == 1).await;
    d.close().await;

    let d = start_with(
        data.path(),
        secrets,
        config(),
        timer.clone(),
        LinksConfig::default(),
    )
    .await;
    assert_eq!(request(&d, &rid).await.state, RequestState::Created);
    timer.advance(3 * MINUTE);
    until_state(&d, &rid, RequestState::Expired).await;
    // Not sent again: its caller is gone.
    assert_eq!(fake.requests().len(), 1);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_bridge_is_not_checked_after_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let secrets: Arc<armageddon_core::secrets::MemorySecrets> = Arc::default();
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let fake = Fake::start().await;
    let open = || {
        start_with(
            data.path(),
            secrets.clone(),
            config(),
            timer.clone(),
            LinksConfig::default(),
        )
    };
    let d = open().await;
    let token = d.register_url("slack", &fake.url).await;
    d.hello(&token, &fake.url).await;
    d.registry.set_enabled(&id("slack"), false).await.unwrap();
    d.close().await;

    let d = open().await;
    assert_eq!(d.links.tasks(), 0);
    d.registry.set_enabled(&id("slack"), true).await.unwrap();
    assert_eq!(d.links.tasks(), 1);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn past_its_open_requests_a_bridge_is_unavailable() {
    let s = setup_with(LinksConfig {
        max_open_requests: 2,
        ..LinksConfig::default()
    })
    .await;
    url_bridge(&s, |_| {}).await;
    s.fake.hold(true);
    let deadline = in_(&s.timer, MINUTE);
    for _ in 0..2 {
        s.d.links
            .request(&id("slack"), kind("test.ping"), Map::new(), deadline)
            .await
            .unwrap();
    }
    let third =
        s.d.links
            .request(&id("slack"), kind("test.ping"), Map::new(), deadline)
            .await
            .unwrap_err();
    assert_eq!(third.code, ApiErrorCode::Unavailable);
    s.fake.hold(false);
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_now_asks_for_a_scan_of_its_scopes_due_in_five_minutes() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    let dms = ScopeId::try_from("dms").unwrap();
    let rid =
        s.d.links
            .scan_now(&id("slack"), vec![dms.clone()])
            .await
            .unwrap();
    until_state(&s.d, &rid, RequestState::Sent).await;
    let body: Value = serde_json::from_slice(&s.fake.requests()[0]).unwrap();
    assert_eq!(body["kind"], json!("scan"));
    assert_eq!(body["params"], json!({"scopes": ["dms"]}));
    let stored = request(&s.d, &rid).await;
    assert_eq!(stored.deadline.as_jiff(), in_(&s.timer, 5 * MINUTE));

    let all = s.d.links.scan_now(&id("slack"), Vec::new()).await.unwrap();
    until_state(&s.d, &all, RequestState::Sent).await;
    let body: Value = serde_json::from_slice(&s.fake.requests()[1]).unwrap();
    assert_eq!(body["params"], json!({}));

    let unknown =
        s.d.links
            .scan_now(&id("slack"), vec![dms, ScopeId::try_from("nope").unwrap()])
            .await
            .unwrap_err();
    assert_eq!(unknown.details.path.as_deref(), Some("scopes[1]"));
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_s_checks_take_turns() {
    let s = setup().await;
    let token = url_bridge(&s, |_| {}).await;
    let slack = id("slack");
    let mut rids = Vec::new();
    for q in ["a", "b", "c", "d"] {
        let rid =
            s.d.links
                .request(
                    &slack,
                    kind("x.slack.lookup"),
                    params(json!({"q": q})),
                    in_(&s.timer, MINUTE),
                )
                .await
                .unwrap();
        until_state(&s.d, &rid, RequestState::Sent).await;
        rids.push(rid);
    }

    // One turn: while it is held, no other is given.
    let turn = s.d.links.check_turn(&slack).await.unwrap();
    let another = tokio::time::timeout(Duration::from_millis(50), s.d.links.check_turn(&slack));
    assert!(another.await.is_err());

    // Four outcomes pushed at once, a request's params and a hello all wait for it.
    let post = |path: &str, body: Value| {
        let request = reqwest::Client::new()
            .post(format!("{}{path}", s.d.base))
            .header("authorization", format!("Bearer {}", token.expose()))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body).unwrap());
        async move { request.send().await.unwrap().status().as_u16() }
    };
    let mut waiting = tokio::task::JoinSet::new();
    for rid in &rids {
        let body = outcome(
            rid,
            "completed",
            "2026-12-15T10:00:00Z",
            json!({"found": 1}),
        );
        waiting.spawn(post("/v1/outcomes", body));
    }
    let (links, deadline) = (s.d.links.clone(), in_(&s.timer, MINUTE));
    waiting.spawn(async move {
        let asked = links
            .request(
                &id("slack"),
                kind("x.slack.lookup"),
                params(json!({"q": "e"})),
                deadline,
            )
            .await;
        if asked.is_ok() { 200 } else { 500 }
    });
    waiting.spawn(post("/v1/hello", full_hello(&s.fake.url, |_| {})));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(waiting.len(), 6);
    assert!(waiting.try_join_next().is_none());
    for rid in &rids {
        assert_eq!(request(&s.d, rid).await.state, RequestState::Sent);
    }

    drop(turn);
    while let Some(status) = waiting.join_next().await {
        assert_eq!(status.unwrap(), 200);
    }
    for rid in &rids {
        assert_eq!(request(&s.d, rid).await.state, RequestState::Completed);
    }

    // A final answer the bridge gives as it is sent waits for the turn too.
    s.fake.hold(true);
    *s.fake.state.final_outcome.lock().unwrap() = Some(json!({
        "status": "completed", "at": "2026-12-15T10:00:00Z", "result": {"found": 1}
    }));
    let sent = s.fake.requests().len();
    let rid =
        s.d.links
            .request(
                &slack,
                kind("x.slack.lookup"),
                params(json!({"q": "f"})),
                in_(&s.timer, MINUTE),
            )
            .await
            .unwrap();
    until("the request at the bridge", || {
        s.fake.requests().len() > sent
    })
    .await;
    let turn = s.d.links.check_turn(&slack).await.unwrap();
    s.fake.hold(false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(request(&s.d, &rid).await.state, RequestState::Created);
    drop(turn);
    until_state(&s.d, &rid, RequestState::Completed).await;
    s.d.close().await;
}

/// A vendor kind whose params take a few hundred milliseconds to check: 63 subschemas over each
/// of two million numbers.
fn slow_params(h: &mut Value) {
    h["request_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind": "x.slack.bulk",
                     "params_schema": {"properties": {"n": numbers_63()}}}));
}

fn numbers_63() -> Value {
    let all: Vec<Value> = (0..63)
        .map(|i| json!({"type": "number", "minimum": -i - 1}))
        .collect();
    json!({"items": {"allOf": all}})
}

#[tokio::test(flavor = "current_thread")]
async fn params_are_checked_off_the_runtime() {
    let s = setup().await;
    url_bridge(&s, slow_params).await;
    let n = Value::Array(vec![json!(1); 2_000_000]);
    // What the check takes, here, alone.
    let schema = armageddond::schema::compile(&numbers_63()).unwrap();
    let t = std::time::Instant::now();
    assert_eq!(armageddond::schema::first_problem(&schema, &n), None);
    let check = t.elapsed();
    assert!(check > Duration::from_millis(100), "{check:?}");

    // On this one thread, a task that ticks: the longest it waits between ticks while the
    // request is asked is what the runtime was kept from.
    let gap = Arc::new(std::sync::Mutex::new(Duration::ZERO));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ticker = {
        let (gap, stop) = (gap.clone(), stop.clone());
        tokio::spawn(async move {
            let mut last = std::time::Instant::now();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(1)).await;
                let now = std::time::Instant::now();
                let mut gap = gap.lock().unwrap();
                *gap = (*gap).max(now - last);
                last = now;
            }
        })
    };
    tokio::task::yield_now().await;
    let asked =
        s.d.links
            .request(
                &id("slack"),
                kind("x.slack.bulk"),
                params(json!({"n": n})),
                in_(&s.timer, MINUTE),
            )
            .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    ticker.await.unwrap();
    // Checked, whatever came of it after.
    if let Err(e) = &asked {
        assert_ne!(e.details.path.as_deref(), Some("params.n"), "{e:?}");
    }
    let gap = *gap.lock().unwrap();
    assert!(
        gap < check / 2,
        "the runtime waited {gap:?}; the check takes {check:?}"
    );
    s.d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_hello_whose_schema_is_now_refused_is_not_restored() {
    let data = tempfile::tempdir().unwrap();
    let secrets: Arc<armageddon_core::secrets::MemorySecrets> = Arc::default();
    let timer = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let fake = Fake::start().await;
    let open = || {
        start_with(
            data.path(),
            secrets.clone(),
            config(),
            timer.clone(),
            LinksConfig::default(),
        )
    };
    let d = open().await;
    let token = d.register_url("slack", &fake.url).await;
    d.hello(&token, &fake.url).await;
    // A hello kept before the daemon bounded what a check costs: its settings' schema applies
    // itself to one value without end.
    let mut kept = hello(&fake.url);
    kept["settings_schema"] =
        json!({"$defs": {"a": {"allOf": [{"$ref": "#/$defs/a"}]}}, "$ref": "#/$defs/a"});
    let kept: armageddon_proto::Hello = serde_json::from_value(kept).unwrap();
    let now = timer.now();
    d.store
        .call(move |s| s.set_hello(&id("slack"), &kept, now))
        .await
        .unwrap();
    d.close().await;

    let d = open().await;
    let e = d
        .links
        .request(
            &id("slack"),
            kind("test.ping"),
            Map::new(),
            in_(&timer, MINUTE),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ApiErrorCode::Unavailable, "{e:?}");
    assert!(e.message.contains("hello"), "{e:?}");
    let status = d.registry.status(&id("slack")).unwrap().status;
    assert!(
        matches!(status, BridgeStatus::Starting { .. }),
        "{status:?}"
    );
    // Its next hello, with a schema the daemon accepts, makes it callable again.
    d.hello(&token, &fake.url).await;
    d.links
        .request(
            &id("slack"),
            kind("test.ping"),
            Map::new(),
            in_(&timer, MINUTE),
        )
        .await
        .unwrap();
    d.close().await;
}

#[tokio::test]
async fn a_health_answer_from_a_removed_client_does_not_touch_last_seen() {
    let s = setup().await;
    url_bridge(&s, |_| {}).await;
    s.fake.hold(true);
    let links = s.d.links.clone();
    let check = tokio::spawn(async move { links.test(&id("slack")).await });
    until("health request", || s.fake.health_calls() == 1).await;
    let bridge = id("slack");
    s.d.registry.remove(&bridge).await.unwrap();
    s.d.register_url("slack", &s.fake.url).await;
    s.fake.hold(false);
    assert!(matches!(
        check.await.unwrap().unwrap(),
        TestResult::Answered { .. }
    ));
    assert!(s.d.registry.status(&bridge).unwrap().last_seen_at.is_none());
    s.d.links.shutdown().await;
    assert!(heard(&s.d).await.is_empty());
    s.d.close().await;
}
