//! The bridge client against a fake bridge in the same process: axum on 127.0.0.1:0, scripted
//! per test, recording every call it gets.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// file's helpers are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use armageddon_bridge::client::{
    ActionDelivery, ActionSent, AttemptResult, Call, MAX_ANSWER_BYTES, ROUND_STARTS,
    RequestDelivery, RequestStep, UNREACHABLE_AFTER,
};
use armageddon_bridge::{
    BridgeClient, CallError, Pacer, PreparedAction, PreparedRequest, Timeouts,
};
use armageddon_proto::{
    ActionRequest, ActionStatus, BridgeState, ErrorCode, LoopbackUrl, RequestCall, SettingsPut,
    Timestamp,
};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

const TOKEN: &str = "armb_q8Hk2vSECRETSECRETSECRETSECRETSECRETSECR";
const KEY: &str = "act_01JFAX3K6Q0W8M9V2B7N4C5D1E";
const OTHER_KEY: &str = "act_99999999999999999999999999";
const REQUEST_ID: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q";
/// The time left before a request's deadline, in the request tests.
const MINUTE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------------------------
// SPEC's examples, by section, as proto's tests read them.

const SPEC: &str = include_str!("../../../protocol/v1/SPEC.md");

fn heading(line: &str) -> Option<String> {
    let rest = line
        .strip_prefix("### ")
        .or_else(|| line.strip_prefix("## "))?;
    let number = rest.split_whitespace().next()?.trim_end_matches('.');
    number
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        .then(|| number.to_owned())
}

/// The first ```json block of a section.
fn example(section: &str) -> Value {
    let mut current = String::new();
    let mut block: Option<String> = None;
    for line in SPEC.lines() {
        match &mut block {
            Some(text) if line.trim_start().starts_with("```") => {
                return serde_json::from_str(text).unwrap();
            }
            Some(text) => {
                text.push_str(line);
                text.push('\n');
            }
            None if line.trim_start() == "```json" && current == section => {
                block = Some(String::new());
            }
            None => {
                if let Some(next) = heading(line) {
                    current = next;
                }
            }
        }
    }
    panic!("no example in §{section}")
}

fn action() -> PreparedAction {
    let request: ActionRequest = serde_json::from_value(example("9.4")).unwrap();
    assert_eq!(request.idempotency_key.as_str(), KEY);
    PreparedAction::new(&request).unwrap()
}

fn request() -> PreparedRequest {
    let call: RequestCall = serde_json::from_value(example("9.6")).unwrap();
    assert_eq!(call.request_id.as_str(), REQUEST_ID);
    PreparedRequest::new(&call).unwrap()
}

/// §12.5's outcome, for `key`.
fn final_reply(key: &str) -> Value {
    let mut outcome = example("12.5");
    outcome["idempotency_key"] = json!(key);
    json!({ "status": "final", "outcome": outcome })
}

fn error(code: &str) -> Value {
    json!({ "error": { "code": code, "message": format!("the bridge says {code}") } })
}

// ---------------------------------------------------------------------------------------------
// The fake bridge.

/// One call the fake received.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    protocol: Option<String>,
    body: Vec<u8>,
}

/// How the fake answers one call.
enum Reply {
    Json(u16, Value),
    /// With extra headers.
    JsonWith(u16, Vec<(&'static str, String)>, Value),
    /// Never answers.
    Hang,
    /// Sends the status line and headers, then breaks the connection.
    Break(u16),
    /// A body with no `Content-Length` that never ends.
    Endless,
    /// A body of `n` bytes with its `Content-Length`.
    Sized(usize),
    /// A body that isn't JSON.
    Text(u16, &'static str),
    /// A `Content-Length` of `n`, and a body that never comes.
    Declared(usize),
}

/// What the fake did: every call, and every action it executed.
#[derive(Default)]
struct Record {
    seen: Mutex<Vec<Seen>>,
    executed: Mutex<BTreeMap<String, u32>>,
    /// Bytes handed to an endless body.
    streamed: AtomicUsize,
}

impl Record {
    /// The bridge performs an action: at most once per key, or the test fails.
    fn execute(&self, key: &str) {
        *self
            .executed
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default() += 1;
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<String> {
        self.seen()
            .iter()
            .map(|s| format!("{} {}", s.method, s.path))
            .collect()
    }

    fn assert_executed_at_most_once(&self) {
        for (key, times) in self.executed.lock().unwrap().iter() {
            assert!(*times <= 1, "{key} executed {times} times");
        }
    }
}

type Script = dyn Fn(usize, &Seen, &Record) -> Reply + Send + Sync;

struct Fake {
    addr: SocketAddr,
    record: Arc<Record>,
}

impl Fake {
    /// A bridge that answers the `n`th call it gets (from 0) as `script` says.
    async fn start(
        script: impl Fn(usize, &Seen, &Record) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let record = Arc::new(Record::default());
        let state: (Arc<Record>, Arc<Script>) = (record.clone(), Arc::new(script));
        let app = axum::Router::new().fallback(handle).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { addr, record }
    }

    fn url(&self) -> LoopbackUrl {
        LoopbackUrl::try_from(format!("http://127.0.0.1:{}", self.addr.port()).as_str()).unwrap()
    }

    fn client(&self) -> BridgeClient {
        BridgeClient::new(self.url(), TOKEN).unwrap()
    }

    fn client_with(&self, call: Duration, health: Duration) -> BridgeClient {
        let timeouts = Timeouts {
            call,
            health,
            ..Timeouts::default()
        };
        BridgeClient::with_timeouts(self.url(), TOKEN, timeouts).unwrap()
    }
}

async fn handle(
    State((record, script)): State<(Arc<Record>, Arc<Script>)>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap()
        .to_vec();
    let seen = Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        authorization: parts
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_owned()),
        protocol: parts
            .headers
            .get("armageddon-protocol")
            .map(|v| v.to_str().unwrap().to_owned()),
        body,
    };
    let index = {
        let mut all = record.seen.lock().unwrap();
        all.push(seen.clone());
        all.len() - 1
    };
    let reply = script(index, &seen, &record);
    let response = |status: u16, body: Body| {
        Response::builder()
            .status(StatusCode::from_u16(status).unwrap())
            .body(body)
            .unwrap()
    };
    match reply {
        Reply::Json(status, value) => {
            let mut r = response(status, Body::from(value.to_string()));
            r.headers_mut()
                .insert("content-type", HeaderValue::from_static("application/json"));
            r
        }
        Reply::JsonWith(status, headers, value) => {
            let mut r = response(status, Body::from(value.to_string()));
            for (name, value) in headers {
                r.headers_mut()
                    .insert(name, HeaderValue::from_str(&value).unwrap());
            }
            r
        }
        Reply::Hang => {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            response(500, Body::empty())
        }
        Reply::Break(status) => response(status, Body::from_stream(Broken)),
        Reply::Endless => response(200, Body::from_stream(Endless(record.clone()))),
        Reply::Sized(n) => response(200, Body::from(vec![b' '; n])),
        Reply::Text(status, text) => response(status, Body::from(text)),
        Reply::Declared(n) => {
            let mut r = response(200, Body::from_stream(Never));
            r.headers_mut().insert(
                "content-length",
                HeaderValue::from_str(&n.to_string()).unwrap(),
            );
            r
        }
    }
}

/// A body that never sends a byte.
struct Never;

impl futures_core::Stream for Never {
    type Item = Result<Vec<u8>, std::io::Error>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

/// A body that fails at once, so the connection breaks after the headers.
struct Broken;

impl futures_core::Stream for Broken {
    type Item = Result<Vec<u8>, std::io::Error>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(Some(Err(std::io::Error::other(
            "the bridge broke the connection",
        ))))
    }
}

/// A body of spaces that never ends, counting what it hands out.
struct Endless(Arc<Record>);

impl futures_core::Stream for Endless {
    type Item = Result<Vec<u8>, std::io::Error>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        const CHUNK: usize = 64 * 1024;
        self.0.streamed.fetch_add(CHUNK, Ordering::SeqCst);
        Poll::Ready(Some(Ok(vec![b' '; CHUNK])))
    }
}

// ---------------------------------------------------------------------------------------------
// Virtual time for the retries.

/// Time that moves only when slept, recording every sleep.
#[derive(Default)]
struct VirtualTime {
    now: Mutex<Duration>,
    sleeps: Mutex<Vec<Duration>>,
}

impl Pacer for VirtualTime {
    fn elapsed(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) -> impl std::future::Future<Output = ()> + Send {
        *self.now.lock().unwrap() += duration;
        self.sleeps.lock().unwrap().push(duration);
        std::future::ready(())
    }
}

impl VirtualTime {
    fn sleeps(&self) -> Vec<u64> {
        self.sleeps
            .lock()
            .unwrap()
            .iter()
            .map(Duration::as_secs)
            .collect()
    }
}

fn calls_of(sent: &ActionSent) -> Vec<(usize, Call)> {
    sent.trace.iter().map(|a| (a.round, a.call)).collect()
}

// ---------------------------------------------------------------------------------------------
// Every endpoint, with SPEC's examples.

#[tokio::test]
async fn every_endpoint_round_trips_spec_examples() {
    let settings = example("9.2");
    let put = example("9.3");
    let action_body = example("9.4");
    let request_body = example("9.6");
    let (settings_reply, put_expected) = (settings.clone(), put.clone());
    let fake = Fake::start(
        move |_, seen, _| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/v1/health") => Reply::Json(
                200,
                json!({ "state": "ok", "message": null, "version": "0.3.1" }),
            ),
            ("GET", "/v1/settings") => Reply::Json(200, settings_reply.clone()),
            ("PUT", "/v1/settings") => {
                let got: Value = serde_json::from_slice(&seen.body).unwrap();
                assert_eq!(got, put_expected);
                Reply::Json(200, json!({ "revision": "r18", "restart_required": false }))
            }
            ("POST", "/v1/actions") => Reply::Json(202, json!({ "status": "accepted" })),
            ("GET", path) if path == format!("/v1/actions/{KEY}") => {
                Reply::Json(200, final_reply(KEY))
            }
            ("POST", "/v1/requests") => Reply::Json(202, json!({ "status": "accepted" })),
            ("DELETE", path) if path == format!("/v1/requests/{REQUEST_ID}") => {
                Reply::Text(204, "")
            }
            _ => Reply::Json(404, error("not_found")),
        },
    )
    .await;
    let client = fake.client();

    let health = client.health().await;
    assert_eq!(health.result.unwrap().state, BridgeState::Ok);
    assert_eq!(
        serde_json::to_value(client.settings().await.unwrap()).unwrap()["revision"],
        settings["revision"]
    );
    let put: SettingsPut = serde_json::from_value(put).unwrap();
    let reply = client.put_settings(&put).await.unwrap();
    assert_eq!(reply.revision.as_str(), "r18");
    assert!(!reply.restart_required);

    let action = action();
    assert_eq!(
        serde_json::from_slice::<Value>(action.body()).unwrap(),
        action_body
    );
    assert!(matches!(
        client.post_action(&action).await.unwrap(),
        armageddon_proto::ActionReply::Accepted
    ));
    let Some(armageddon_proto::ActionReply::Final { outcome }) =
        client.get_action(action.key()).await.unwrap()
    else {
        panic!("final")
    };
    assert_eq!(outcome.status, ActionStatus::Succeeded);

    let request = request();
    assert_eq!(
        serde_json::from_slice::<Value>(request.body()).unwrap(),
        request_body
    );
    assert!(matches!(
        client.post_request(&request).await.unwrap(),
        armageddon_proto::RequestReply::Accepted
    ));
    assert!(client.cancel_request(request.id()).await.unwrap());

    // The action and the request went out exactly as built.
    let seen = fake.record.seen();
    assert_eq!(seen[3].body, action.body());
    assert_eq!(seen[5].body, request.body());
    // Every call carried the token and the protocol version (SPEC §4, §5).
    assert_eq!(seen.len(), 7);
    for call in &seen {
        assert_eq!(
            call.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert_eq!(call.protocol.as_deref(), Some("1.0"), "{call:?}");
    }
}

#[tokio::test]
async fn an_error_answer_comes_back_with_its_spec_error_body() {
    let body = example("16.1");
    let reply = body.clone();
    let fake = Fake::start(move |_, _, _| Reply::Json(422, reply.clone())).await;
    let put: SettingsPut = serde_json::from_value(example("9.3")).unwrap();
    let error = fake.client().put_settings(&put).await.unwrap_err();
    let CallError::Status {
        status: 422,
        error: Some(detail),
        ..
    } = &error
    else {
        panic!("{error:?}")
    };
    assert_eq!(serde_json::to_value(detail).unwrap(), body["error"]);
    assert!(!error.is_retryable());
    // Settings are never retried (SPEC §17.2).
    assert_eq!(fake.record.calls(), ["PUT /v1/settings"]);
}

#[tokio::test]
async fn an_answer_that_isnt_the_shape_is_malformed_with_its_path() {
    let fake = Fake::start(|_, _, _| Reply::Json(200, json!({ "revision": 5 }))).await;
    let error = fake.client().settings().await.unwrap_err();
    let CallError::Malformed { status: 200, error } = error else {
        panic!("{error:?}")
    };
    assert_eq!(error.field.as_deref(), Some("revision"));
}

// ---------------------------------------------------------------------------------------------
// The action dance (SPEC §17.2), in virtual time.

#[tokio::test]
async fn a_connection_broken_after_the_bridge_executed_is_recovered_by_get_not_a_second_post() {
    let fake = Fake::start(|_, seen, record| match seen.method.as_str() {
        "POST" => {
            record.execute(KEY);
            Reply::Break(202)
        }
        _ => Reply::Json(200, final_reply(KEY)),
    })
    .await;
    let time = VirtualTime::default();
    let sent = fake.client().send_action(&action(), &time).await;
    let ActionDelivery::Final(outcome) = &sent.delivery else {
        panic!("{sent:?}")
    };
    assert_eq!(outcome.status, ActionStatus::Succeeded);
    assert_eq!(
        fake.record.calls(),
        ["POST /v1/actions", &format!("GET /v1/actions/{KEY}")]
    );
    assert_eq!(calls_of(&sent), [(1, Call::Post), (2, Call::Get)]);
    assert_eq!(time.sleeps(), [30]);
    fake.record.assert_executed_at_most_once();
}

#[tokio::test]
async fn a_post_that_times_out_is_followed_by_get() {
    let fake = Fake::start(|_, seen, record| match seen.method.as_str() {
        "POST" => {
            record.execute(KEY);
            Reply::Hang
        }
        _ => Reply::Json(200, json!({ "status": "pending" })),
    })
    .await;
    let client = fake.client_with(Duration::from_millis(200), Duration::from_millis(100));
    let sent = client.send_action(&action(), &VirtualTime::default()).await;
    assert_eq!(sent.delivery, ActionDelivery::Accepted);
    let AttemptResult::Uncertain(CallError::Timeout { after }) = &sent.trace[0].result else {
        panic!("{sent:?}")
    };
    assert_eq!(*after, Duration::from_millis(200));
    assert_eq!(calls_of(&sent), [(1, Call::Post), (2, Call::Get)]);
    fake.record.assert_executed_at_most_once();
}

#[tokio::test]
async fn a_404_on_get_resends_the_same_bytes_with_the_same_key() {
    let fake = Fake::start(|index, seen, record| match (index, seen.method.as_str()) {
        // The bridge was down: the POST never got to it.
        (0, _) => Reply::Json(503, error("unavailable")),
        (_, "GET") => Reply::Json(404, error("not_found")),
        (_, _) => {
            record.execute(KEY);
            Reply::Json(202, json!({ "status": "accepted" }))
        }
    })
    .await;
    let action = action();
    let sent = fake
        .client()
        .send_action(&action, &VirtualTime::default())
        .await;
    assert_eq!(sent.delivery, ActionDelivery::Accepted);
    assert_eq!(
        calls_of(&sent),
        [(1, Call::Post), (2, Call::Get), (2, Call::Post)]
    );
    assert_eq!(sent.trace[1].result, AttemptResult::NotReceived);
    let posts: Vec<Vec<u8>> = fake
        .record
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .map(|s| s.body)
        .collect();
    assert_eq!(posts, [action.body().to_vec(), action.body().to_vec()]);
    fake.record.assert_executed_at_most_once();
}

/// Only §9.5's `404` with the error `not_found` means "never received". A 404 from anything
/// else on the port (a default route, another service that took the port) is uncertain.
#[tokio::test]
async fn a_404_without_not_found_never_leads_to_a_second_post() {
    let answers: [fn() -> Reply; 3] = [
        || Reply::Text(404, ""),
        || Reply::Text(404, "<html>Not Found</html>"),
        || Reply::Json(404, error("unknown_kind")),
    ];
    for answer in answers {
        let fake = Fake::start(
            move |index, seen, record| match (index, seen.method.as_str()) {
                (0, _) => Reply::Json(503, error("unavailable")),
                (_, "GET") => answer(),
                (_, _) => {
                    record.execute(KEY);
                    Reply::Json(202, json!({ "status": "accepted" }))
                }
            },
        )
        .await;
        let client = fake.client();
        let sent = client.send_action(&action(), &VirtualTime::default()).await;
        assert!(
            matches!(
                sent.delivery,
                ActionDelivery::Unknown(CallError::Status { status: 404, .. })
            ),
            "{sent:?}"
        );
        let posts = fake
            .record
            .calls()
            .iter()
            .filter(|c| c.starts_with("POST"))
            .count();
        assert_eq!(posts, 1, "{:?}", fake.record.calls());
        assert!(
            sent.trace
                .iter()
                .all(|a| a.result != AttemptResult::NotReceived)
        );
        // The single GET says the same.
        let got = client.get_action(action().key()).await;
        assert!(
            matches!(got, Err(CallError::Status { status: 404, .. })),
            "{got:?}"
        );
    }
}

#[tokio::test]
async fn five_rounds_over_ten_minutes_then_unknown() {
    let fake = Fake::start(|_, _, _| Reply::Json(500, error("internal"))).await;
    let time = VirtualTime::default();
    let sent = fake.client().send_action(&action(), &time).await;
    let ActionDelivery::Unknown(CallError::Status { status: 500, .. }) = &sent.delivery else {
        panic!("{sent:?}")
    };
    assert_eq!(
        calls_of(&sent),
        [
            (1, Call::Post),
            (2, Call::Get),
            (3, Call::Get),
            (4, Call::Get),
            (5, Call::Get)
        ]
    );
    assert_eq!(time.sleeps(), [30, 60, 120, 240]);
    let starts: Vec<Duration> = sent.trace.iter().map(|a| a.at).collect();
    assert_eq!(starts, ROUND_STARTS);
    assert!(starts.iter().all(|at| *at <= Duration::from_secs(600)));
    assert_eq!(
        fake.record
            .calls()
            .iter()
            .filter(|c| c.starts_with("POST"))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_409_is_a_conflict_and_nothing_more_is_sent() {
    let fake = Fake::start(|_, _, _| Reply::Json(409, error("conflict"))).await;
    let sent = fake
        .client()
        .send_action(&action(), &VirtualTime::default())
        .await;
    let ActionDelivery::Conflict(detail) = &sent.delivery else {
        panic!("{sent:?}")
    };
    assert_eq!(detail.code, ErrorCode::Conflict);
    assert_eq!(fake.record.calls(), ["POST /v1/actions"]);
}

#[tokio::test]
async fn a_422_is_the_outcome_rejected() {
    for code in [
        "expired",
        "invalid_payload",
        "unsupported_precondition",
        "unknown_kind",
    ] {
        let fake = Fake::start(move |_, _, _| Reply::Json(422, error(code))).await;
        let action = action();
        let sent = fake
            .client()
            .send_action(&action, &VirtualTime::default())
            .await;
        let ActionDelivery::Rejected(detail) = &sent.delivery else {
            panic!("{sent:?}")
        };
        assert_eq!(detail.code.as_str(), code);
        let at = Timestamp::parse("2026-12-15T10:05:12Z").unwrap();
        let outcome = sent.delivery.rejected_outcome(action.key(), at).unwrap();
        assert_eq!(outcome.status, ActionStatus::Rejected);
        assert_eq!(outcome.idempotency_key, *action.key());
        assert_eq!(outcome.at, at);
        assert!(outcome.check().is_empty());
        assert_eq!(fake.record.calls(), ["POST /v1/actions"]);
    }
}

#[tokio::test]
async fn a_401_is_refused_with_no_get() {
    let fake = Fake::start(|_, _, _| Reply::Json(401, error("unauthorized"))).await;
    let sent = fake
        .client()
        .send_action(&action(), &VirtualTime::default())
        .await;
    assert!(matches!(
        sent.delivery,
        ActionDelivery::Refused(CallError::Unauthorized(Some(_)))
    ));
    assert_eq!(fake.record.calls(), ["POST /v1/actions"]);
}

#[tokio::test]
async fn a_redirect_on_post_is_uncertain_and_never_followed() {
    let elsewhere = Fake::start(|_, _, _| Reply::Json(202, json!({ "status": "accepted" }))).await;
    let target = format!("http://127.0.0.1:{}/v1/actions", elsewhere.addr.port());
    let fake = Fake::start(move |_, seen, _| match seen.method.as_str() {
        "POST" => Reply::JsonWith(302, vec![("location", target.clone())], json!({})),
        _ => Reply::Json(200, json!({ "status": "pending" })),
    })
    .await;
    let sent = fake
        .client()
        .send_action(&action(), &VirtualTime::default())
        .await;
    assert_eq!(sent.delivery, ActionDelivery::Accepted);
    let AttemptResult::Uncertain(CallError::Status { status: 302, .. }) = &sent.trace[0].result
    else {
        panic!("{sent:?}")
    };
    assert_eq!(calls_of(&sent), [(1, Call::Post), (2, Call::Get)]);
    assert!(
        elsewhere.record.seen().is_empty(),
        "the redirect was followed"
    );
}

#[tokio::test]
async fn a_final_outcome_for_another_key_is_uncertain() {
    // On the POST, then on the first GET; the second GET answers.
    let fake = Fake::start(|index, _, _| match index {
        0 | 1 => Reply::Json(200, final_reply(OTHER_KEY)),
        _ => Reply::Json(200, final_reply(KEY)),
    })
    .await;
    let sent = fake
        .client()
        .send_action(&action(), &VirtualTime::default())
        .await;
    let ActionDelivery::Final(outcome) = &sent.delivery else {
        panic!("{sent:?}")
    };
    assert_eq!(outcome.idempotency_key.as_str(), KEY);
    assert_eq!(
        calls_of(&sent),
        [(1, Call::Post), (2, Call::Get), (3, Call::Get)]
    );
    for attempt in &sent.trace[..2] {
        let AttemptResult::Uncertain(CallError::Malformed { error, .. }) = &attempt.result else {
            panic!("{attempt:?}")
        };
        assert_eq!(error.field.as_deref(), Some("outcome.idempotency_key"));
    }
}

#[tokio::test]
async fn an_unexpected_2xx_or_a_bad_body_is_uncertain() {
    for first in [
        Reply::Json(201, json!({ "status": "accepted" })),
        Reply::Json(204, json!({})),
        Reply::Json(202, json!({ "status": "maybe" })),
    ] {
        let first = Mutex::new(Some(first));
        let fake = Fake::start(move |index, _, _| match index {
            0 => first.lock().unwrap().take().unwrap(),
            _ => Reply::Json(200, json!({ "status": "pending" })),
        })
        .await;
        let sent = fake
            .client()
            .send_action(&action(), &VirtualTime::default())
            .await;
        assert_eq!(sent.delivery, ActionDelivery::Accepted);
        assert_eq!(calls_of(&sent), [(1, Call::Post), (2, Call::Get)]);
    }
}

#[tokio::test]
async fn retry_after_delays_the_next_round_within_the_ten_minutes() {
    let fake = Fake::start(|index, _, _| match index {
        0 => Reply::JsonWith(
            503,
            vec![("retry-after", "100".to_owned())],
            error("unavailable"),
        ),
        _ => Reply::Json(200, json!({ "status": "pending" })),
    })
    .await;
    let time = VirtualTime::default();
    let sent = fake.client().send_action(&action(), &time).await;
    assert_eq!(sent.delivery, ActionDelivery::Accepted);
    assert_eq!(time.sleeps(), [100]);
    assert_eq!(sent.trace[1].at, Duration::from_secs(100));
}

#[tokio::test]
async fn a_retry_after_that_leaves_no_round_is_unknown() {
    let fake = Fake::start(|_, _, _| {
        Reply::JsonWith(
            429,
            vec![("retry-after", "700".to_owned())],
            error("rate_limited"),
        )
    })
    .await;
    let time = VirtualTime::default();
    let sent = fake.client().send_action(&action(), &time).await;
    assert!(matches!(
        sent.delivery,
        ActionDelivery::Unknown(CallError::Status { status: 429, .. })
    ));
    assert_eq!(fake.record.calls(), ["POST /v1/actions"]);
    assert!(time.sleeps().is_empty());
}

#[tokio::test]
async fn a_connect_error_is_uncertain_too() {
    // Nothing listens: every call fails to connect, and the dance still never POSTs twice.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = LoopbackUrl::try_from(format!("http://127.0.0.1:{port}").as_str()).unwrap();
    let client = BridgeClient::new(url, TOKEN).unwrap();
    let sent = client.send_action(&action(), &VirtualTime::default()).await;
    assert!(matches!(
        sent.delivery,
        ActionDelivery::Unknown(CallError::Connect(_))
    ));
    let posts = sent.trace.iter().filter(|a| a.call == Call::Post).count();
    assert_eq!(posts, 1);
}

// ---------------------------------------------------------------------------------------------
// Requests (SPEC §17.2): 1 call and 3 retries.

#[tokio::test]
async fn a_request_is_retried_with_the_same_id_and_bytes() {
    let fake = Fake::start(|index, _, _| match index {
        0..=2 => Reply::Json(503, error("unavailable")),
        _ => Reply::Json(202, json!({ "status": "accepted" })),
    })
    .await;
    let time = VirtualTime::default();
    let request = request();
    let sent = fake.client().send_request(&request, MINUTE, &time).await;
    assert_eq!(sent.delivery, RequestDelivery::Accepted);
    assert_eq!(time.sleeps(), [1, 2, 4]);
    let bodies: Vec<Vec<u8>> = fake.record.seen().into_iter().map(|s| s.body).collect();
    assert_eq!(bodies, vec![request.body().to_vec(); 4]);
}

#[tokio::test]
async fn four_failed_calls_fail_the_request() {
    let fake = Fake::start(|_, _, _| Reply::Json(503, error("unavailable"))).await;
    let sent = fake
        .client()
        .send_request(&request(), MINUTE, &VirtualTime::default())
        .await;
    assert!(matches!(
        sent.delivery,
        RequestDelivery::Failed(CallError::Status { status: 503, .. })
    ));
    assert_eq!(fake.record.calls().len(), 4);
    assert_eq!(sent.trace.len(), 4);
}

#[tokio::test]
async fn a_429_waits_as_long_as_retry_after_says() {
    let fake = Fake::start(|index, _, _| match index {
        0 => Reply::JsonWith(
            429,
            vec![("retry-after", "7".to_owned())],
            error("rate_limited"),
        ),
        _ => Reply::Json(202, json!({ "status": "accepted" })),
    })
    .await;
    let time = VirtualTime::default();
    let sent = fake.client().send_request(&request(), MINUTE, &time).await;
    assert_eq!(sent.delivery, RequestDelivery::Accepted);
    assert_eq!(time.sleeps(), [7]);
}

#[tokio::test]
async fn retry_after_never_carries_a_request_past_its_deadline() {
    let fake = Fake::start(|_, _, _| {
        Reply::JsonWith(
            429,
            vec![("retry-after", "86400".to_owned())],
            error("rate_limited"),
        )
    })
    .await;
    let time = VirtualTime::default();
    let sent = fake.client().send_request(&request(), MINUTE, &time).await;
    assert!(
        matches!(
            sent.delivery,
            RequestDelivery::Failed(CallError::Status { status: 429, .. })
        ),
        "{sent:?}"
    );
    assert_eq!(fake.record.calls().len(), 1);
    assert!(time.sleeps().is_empty());
    assert_eq!(
        sent.trace.last(),
        Some(&RequestStep::DeadlineReached {
            next: Duration::from_secs(86400),
            deadline: MINUTE
        })
    );
}

#[tokio::test]
async fn the_backoff_fits_inside_the_deadline_and_stops_at_it() {
    // 1 + 2 + 4 s fit in a minute; in 5 s, the third wait (4 s, ending at 7 s) doesn't.
    let fake = Fake::start(|_, _, _| Reply::Json(503, error("unavailable"))).await;
    let time = VirtualTime::default();
    let sent = fake
        .client()
        .send_request(&request(), Duration::from_secs(5), &time)
        .await;
    assert!(matches!(
        sent.delivery,
        RequestDelivery::Failed(CallError::Status { status: 503, .. })
    ));
    assert_eq!(time.sleeps(), [1, 2]);
    assert_eq!(fake.record.calls().len(), 3);
    assert_eq!(
        sent.trace.last(),
        Some(&RequestStep::DeadlineReached {
            next: Duration::from_secs(7),
            deadline: Duration::from_secs(5)
        })
    );
}

#[tokio::test]
async fn a_request_past_its_deadline_is_never_sent() {
    let fake = Fake::start(|_, _, _| Reply::Json(202, json!({ "status": "accepted" }))).await;
    let sent = fake
        .client()
        .send_request(&request(), Duration::ZERO, &VirtualTime::default())
        .await;
    assert_eq!(sent.delivery, RequestDelivery::Failed(CallError::Expired));
    assert!(fake.record.calls().is_empty());
}

#[tokio::test]
async fn a_refused_request_is_not_retried() {
    let fake = Fake::start(|_, _, _| Reply::Json(422, error("invalid_params"))).await;
    let sent = fake
        .client()
        .send_request(&request(), MINUTE, &VirtualTime::default())
        .await;
    assert!(matches!(
        sent.delivery,
        RequestDelivery::Refused(CallError::Status { status: 422, .. })
    ));
    assert_eq!(fake.record.calls().len(), 1);
}

/// Only §9.8's `404` with the error `not_found` says that there is nothing to cancel. Anything
/// else is an error, and nothing is sent twice.
#[tokio::test]
async fn cancelling_an_unknown_request_is_no_error_and_any_other_answer_is() {
    let fake = Fake::start(|index, _, _| match index {
        0 => Reply::Json(404, error("not_found")),
        1 => Reply::Text(404, "nothing here"),
        2 => Reply::Json(405, error("not_found")),
        3 => Reply::Json(500, error("internal")),
        _ => Reply::Json(200, json!({})),
    })
    .await;
    let client = fake.client();
    let request = request();
    assert!(!client.cancel_request(request.id()).await.unwrap());
    for status in [404, 405, 500, 200] {
        let error = client.cancel_request(request.id()).await.unwrap_err();
        assert!(matches!(error, CallError::Status { .. }), "{error:?}");
        assert_eq!(error.status(), Some(status));
    }
    let seen = fake.record.seen();
    assert_eq!(seen.len(), 5);
    assert!(
        seen.iter()
            .all(|s| s.method == "DELETE" && s.body.is_empty())
    );
}

#[tokio::test]
async fn a_request_answer_may_carry_a_result_of_four_mib() {
    let mut outcome = example("13.3");
    outcome["result"] = json!({ "text": "x".repeat(4 * 1024 * 1024 - 100) });
    let reply = json!({ "status": "final", "outcome": outcome });
    let fake = Fake::start(move |_, _, _| Reply::Json(200, reply.clone())).await;
    let sent = fake
        .client()
        .send_request(&request(), MINUTE, &VirtualTime::default())
        .await;
    assert!(
        matches!(sent.delivery, RequestDelivery::Final(_)),
        "{:?}",
        sent.trace
    );
}

// ---------------------------------------------------------------------------------------------
// Timeouts (SPEC §17.3), with shortened limits and the real clock: tokio's paused clock jumps
// ahead whenever the runtime waits on a socket, which would fire them early.

#[tokio::test]
async fn a_bridge_that_never_answers_times_out_at_the_call_limit() {
    let fake = Fake::start(|_, _, _| Reply::Hang).await;
    let client = fake.client_with(Duration::from_millis(300), Duration::from_millis(100));

    let started = Instant::now();
    let error = client.settings().await.unwrap_err();
    let took = started.elapsed();
    assert_eq!(
        error,
        CallError::Timeout {
            after: Duration::from_millis(300)
        }
    );
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(2),
        "{took:?}"
    );

    let started = Instant::now();
    let health = client.health().await;
    let took = started.elapsed();
    assert_eq!(
        health.result.unwrap_err(),
        CallError::Timeout {
            after: Duration::from_millis(100)
        }
    );
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(300),
        "{took:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Answer limits (SPEC §18).

#[tokio::test]
async fn an_endless_answer_is_refused_without_being_read() {
    let fake = Fake::start(|_, _, _| Reply::Endless).await;
    let started = Instant::now();
    let error = fake.client().health().await.result.unwrap_err();
    assert_eq!(
        error,
        CallError::TooLarge {
            limit: MAX_ANSWER_BYTES
        }
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    // Some of it sits in socket buffers; far from all of it was produced.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let streamed = fake.record.streamed.load(Ordering::SeqCst);
    assert!(
        streamed < 64 * MAX_ANSWER_BYTES,
        "{streamed} bytes were produced"
    );
}

#[tokio::test]
async fn a_declared_length_over_the_limit_is_refused_before_any_of_it_comes() {
    // The body never comes, so only its Content-Length can refuse it before the call times out.
    let fake = Fake::start(|_, _, _| Reply::Declared(MAX_ANSWER_BYTES + 1)).await;
    let client = fake.client_with(Duration::from_secs(5), Duration::from_secs(5));
    let started = Instant::now();
    let error = client.settings().await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        error,
        CallError::TooLarge {
            limit: MAX_ANSWER_BYTES
        }
    );
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let fake = Fake::start(|_, _, _| Reply::Sized(MAX_ANSWER_BYTES + 1)).await;
    let error = fake.client().settings().await.unwrap_err();
    assert_eq!(
        error,
        CallError::TooLarge {
            limit: MAX_ANSWER_BYTES
        }
    );
}

#[tokio::test]
async fn an_answer_at_the_limit_is_read() {
    // 1 MiB of spaces is not a settings body, but it is read whole: the error is its shape.
    let fake = Fake::start(|_, _, _| Reply::Sized(MAX_ANSWER_BYTES)).await;
    let error = fake.client().settings().await.unwrap_err();
    assert!(matches!(error, CallError::Malformed { .. }), "{error:?}");
}

// ---------------------------------------------------------------------------------------------
// The token, redirects and proxies.

#[tokio::test]
async fn the_token_is_in_no_error_and_no_trace() {
    let fake = Fake::start(|index, _, _| match index {
        0 => Reply::Json(401, error("unauthorized")),
        1 => Reply::Json(500, error("internal")),
        2 => Reply::Json(200, json!({ "state": 5 })),
        3 => Reply::Endless,
        4 => Reply::Break(200),
        _ => Reply::Hang,
    })
    .await;
    let client = fake.client_with(Duration::from_millis(200), Duration::from_millis(200));
    let mut errors = Vec::new();
    for _ in 0..6 {
        errors.push(client.health().await.result.unwrap_err());
    }
    errors.push(
        BridgeClient::new(LoopbackUrl::try_from("http://127.0.0.1:1").unwrap(), TOKEN)
            .unwrap()
            .health()
            .await
            .result
            .unwrap_err(),
    );
    let kinds: Vec<&str> = errors
        .iter()
        .map(|e| match e {
            CallError::Unauthorized(_) => "unauthorized",
            CallError::Status { .. } => "status",
            CallError::Malformed { .. } => "malformed",
            CallError::TooLarge { .. } => "too large",
            CallError::Network(_) => "network",
            CallError::Timeout { .. } => "timeout",
            CallError::Connect(_) => "connect",
            CallError::Expired => "expired",
            CallError::Build(_) => "build",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "unauthorized",
            "status",
            "malformed",
            "too large",
            "network",
            "timeout",
            "connect"
        ]
    );
    for error in &errors {
        let text = format!("{error} {error:?}");
        assert!(!text.contains("SECRET"), "{text}");
    }

    let fake = Fake::start(|_, _, _| Reply::Json(500, error("internal"))).await;
    let sent = fake
        .client()
        .send_action(&action(), &VirtualTime::default())
        .await;
    let trace = format!("{sent:?}");
    assert!(!trace.contains("SECRET"), "{trace}");
    assert!(!format!("{:?}", fake.client()).contains("SECRET"));
}

#[tokio::test]
async fn a_redirect_is_never_followed() {
    let elsewhere = Fake::start(|_, _, _| {
        Reply::Json(
            200,
            json!({ "state": "ok", "message": null, "version": "1" }),
        )
    })
    .await;
    let target = format!("http://127.0.0.1:{}/v1/health", elsewhere.addr.port());
    let fake = Fake::start(move |_, _, _| {
        Reply::JsonWith(302, vec![("location", target.clone())], json!({}))
    })
    .await;
    let error = fake.client().health().await.result.unwrap_err();
    assert!(
        matches!(error, CallError::Status { status: 302, .. }),
        "{error:?}"
    );
    assert!(elsewhere.record.seen().is_empty());
}

const PROXY_CHILD: &str = "ARMAGEDDON_TEST_PROXY_CHILD";

/// A proxy in the environment is ignored, so the token never goes through one. The variables
/// must be set before the client is built, and setting them in this process is `unsafe`: the
/// test runs itself again as a child with them set, and a listener stands in for the proxy.
#[test]
fn a_proxy_in_the_environment_is_ignored() {
    if std::env::var_os(PROXY_CHILD).is_some() {
        return;
    }
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    proxy.set_nonblocking(true).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "proxy_child_calls_a_bridge",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PROXY_CHILD, "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("1 passed"),
        "the child didn't run its test: {text}"
    );
    assert!(proxy.accept().is_err(), "the client went through the proxy");
}

/// The child's half of `a_proxy_in_the_environment_is_ignored`; passes trivially otherwise.
#[tokio::test]
async fn proxy_child_calls_a_bridge() {
    if std::env::var_os(PROXY_CHILD).is_none() {
        return;
    }
    assert!(std::env::var_os("HTTP_PROXY").is_some());
    let fake = Fake::start(|_, _, _| {
        Reply::Json(
            200,
            json!({ "state": "ok", "message": null, "version": "1" }),
        )
    })
    .await;
    let health = fake.client().health().await;
    assert!(health.result.is_ok(), "{health:?}");
    assert_eq!(fake.record.calls(), ["GET /v1/health"]);
}

// ---------------------------------------------------------------------------------------------
// Health (SPEC §9.1).

/// Health's message and version are the bridge's report: cut and cleaned, never refused, so a
/// working bridge with a long or odd message still answers (SPEC §9.1).
#[tokio::test]
async fn a_health_message_is_kept_cut_and_cleaned() {
    let fake = Fake::start(|_, _, _| {
        Reply::Json(
            200,
            json!({
                "state": "degraded",
                "message": format!("Upstream \u{202e}vsc.exe\u{2028}{}", "q".repeat(400)),
                "version": format!("2.{}", "0".repeat(200))
            }),
        )
    })
    .await;
    let health = fake.client().health().await.result.unwrap();
    assert_eq!(health.state, BridgeState::Degraded);
    let message = health.message.unwrap();
    assert_eq!(message.chars().count(), 300);
    assert!(message.starts_with("Upstream vsc.exe qqq"), "{message}");
    assert!(message.ends_with("q…"), "{message}");
    assert_eq!(health.version.unwrap().chars().count(), 100);
}

#[tokio::test]
async fn three_failed_health_checks_in_a_row_are_unreachable() {
    let fake = Fake::start(|index, _, _| match index {
        2 => Reply::Json(
            200,
            json!({ "state": "ok", "message": null, "version": "1" }),
        ),
        _ => Reply::Json(503, error("unavailable")),
    })
    .await;
    let client = fake.client();
    let mut seen = Vec::new();
    for _ in 0..6 {
        let check = client.health().await;
        seen.push((check.consecutive_failures, check.unreachable));
    }
    assert_eq!(
        seen,
        [
            (1, false),
            (2, false),
            (0, false),
            (1, false),
            (2, false),
            (3, true)
        ]
    );
    assert_eq!(UNREACHABLE_AFTER, 3);
}
