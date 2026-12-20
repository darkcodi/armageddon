//! A bridge's SPEC §9 server, in-process on 127.0.0.1:0, that counts what it is sent and
//! answers as a test tells it to.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::sync::watch;

/// How `POST /v1/actions` or `GET /v1/actions/{key}` answers. An outcome in a body whose
/// `idempotency_key` is `$key` is given the call's key.
#[derive(Clone, Debug)]
pub enum ActionAnswer {
    /// This status, with this JSON body.
    Json(u16, Value),
    /// This status, with no body.
    Bare(u16),
    /// No answer: the connection is closed once the request is read (the handler's task ends
    /// by a panic, which ends its connection).
    Reset,
    /// Waits until `release_actions`, then answers as the inner answer says.
    Held(Box<ActionAnswer>),
}

/// How `PUT /v1/settings` answers when its `base_revision` is current.
#[derive(Clone, Copy, Debug)]
pub enum PutAnswer {
    Saved { restart_required: bool },
    Invalid,
}

pub struct Fake {
    pub url: String,
    pub state: Arc<Inner>,
    task: tokio::task::JoinHandle<()>,
}

pub struct Inner {
    pub health_calls: AtomicUsize,
    pub healthy: AtomicBool,
    /// Set: the only token `GET /v1/health` takes; any other is answered `401`, as a bridge
    /// that holds another token answers.
    pub accepts: Mutex<Option<String>>,
    /// What `GET /v1/health` answers while healthy.
    pub health_body: Mutex<Value>,
    /// What `GET /v1/settings` answers, its revision replaced by the current one.
    pub settings_body: Mutex<Value>,
    pub settings_calls: AtomicUsize,
    pub revision: Mutex<String>,
    pub puts: Mutex<Vec<Vec<u8>>>,
    pub put_answer: Mutex<PutAnswer>,
    pub requests: Mutex<Vec<Vec<u8>>>,
    /// `POST /v1/requests` answers `503` this many times first.
    pub request_failures: AtomicUsize,
    /// `POST /v1/requests` answers with this outcome as final, its `request_id` the call's.
    pub final_outcome: Mutex<Option<Value>>,
    /// Answers per read, by the `ref` its params name: each outcome's `request_id` is the
    /// call's. Absent refs fall back to `final_outcome`.
    pub outcomes: Mutex<std::collections::BTreeMap<String, Value>>,
    /// `POST /v1/requests` answers `422 unknown_kind`.
    pub refuse_requests: AtomicBool,
    /// The `Authorization` headers it was sent.
    pub tokens: Mutex<Vec<String>>,
    /// Every action call, in order: `POST <key>` or `GET <key>`.
    pub action_calls: Mutex<Vec<String>>,
    /// Every `POST /v1/actions` body, as it came.
    pub action_bodies: Mutex<Vec<Vec<u8>>>,
    /// The next POSTs' answers, in order; then `202 accepted`.
    pub post_answers: Mutex<VecDeque<ActionAnswer>>,
    /// The next GETs' answers, in order; then `404 not_found`.
    pub get_answers: Mutex<VecDeque<ActionAnswer>>,
    /// Every `POST /v1/check` JSON body, as it came.
    pub check_requests: Mutex<Vec<Value>>,
    /// The next `POST /v1/check` answers, in order; then `200 {"status":"ok"}`.
    pub check_answers: Mutex<VecDeque<ActionAnswer>>,
    /// Calls held by `ActionAnswer::Held` wait while this is false.
    released: watch::Sender<bool>,
    /// How many action calls have come.
    action_count: watch::Sender<usize>,
    /// While true, health, settings reads and requests wait.
    hold: watch::Sender<bool>,
}

impl Fake {
    pub async fn start() -> Self {
        Self::listen("127.0.0.1:0").await
    }

    /// Stop serving and bind a fresh bridge at exactly the old address.
    pub async fn replace(mut self) -> Self {
        self.task.abort();
        let _ = (&mut self.task).await;
        Self::listen(self.url.strip_prefix("http://").unwrap()).await
    }

    async fn listen(address: &str) -> Self {
        let state = Arc::new(Inner {
            health_calls: AtomicUsize::new(0),
            healthy: AtomicBool::new(true),
            accepts: Mutex::new(None),
            health_body: Mutex::new(json!({"state": "ok", "message": null, "version": "0.1.0"})),
            settings_body: Mutex::new(
                json!({"values": {"channel": "C0123"}, "secrets_set": ["api_token"]}),
            ),
            settings_calls: AtomicUsize::new(0),
            revision: Mutex::new("r1".into()),
            puts: Mutex::new(Vec::new()),
            put_answer: Mutex::new(PutAnswer::Saved {
                restart_required: false,
            }),
            requests: Mutex::new(Vec::new()),
            outcomes: Mutex::new(std::collections::BTreeMap::new()),
            request_failures: AtomicUsize::new(0),
            final_outcome: Mutex::new(None),
            refuse_requests: AtomicBool::new(false),
            tokens: Mutex::new(Vec::new()),
            action_calls: Mutex::new(Vec::new()),
            action_bodies: Mutex::new(Vec::new()),
            post_answers: Mutex::new(VecDeque::new()),
            get_answers: Mutex::new(VecDeque::new()),
            check_requests: Mutex::new(Vec::new()),
            check_answers: Mutex::new(VecDeque::new()),
            released: watch::channel(false).0,
            action_count: watch::channel(0).0,
            hold: watch::channel(false).0,
        });
        let app = Router::new()
            .route("/v1/health", get(health))
            .route("/v1/settings", get(settings).put(put_settings))
            .route("/v1/requests", post(requests))
            .route("/v1/actions", post(post_action))
            .route("/v1/actions/{key}", get(get_action))
            .route("/v1/check", post(check_preconditions))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { url, state, task }
    }

    pub fn health_calls(&self) -> usize {
        self.state.health_calls.load(Ordering::SeqCst)
    }

    pub fn settings_calls(&self) -> usize {
        self.state.settings_calls.load(Ordering::SeqCst)
    }

    pub fn set_healthy(&self, healthy: bool) {
        self.state.healthy.store(healthy, Ordering::SeqCst);
    }

    /// Health takes only `token` from now on (any, with `None`); another is answered `401`.
    pub fn accept_only(&self, token: Option<&str>) {
        *self.state.accepts.lock().unwrap() = token.map(|t| format!("Bearer {t}"));
    }

    pub fn set_health(&self, body: Value) {
        *self.state.health_body.lock().unwrap() = body;
    }

    pub fn set_settings(&self, body: Value) {
        *self.state.settings_body.lock().unwrap() = body;
    }

    pub fn hold(&self, held: bool) {
        self.state.hold.send_replace(held);
    }

    pub fn requests(&self) -> Vec<Vec<u8>> {
        self.state.requests.lock().unwrap().clone()
    }

    pub fn puts(&self) -> Vec<Vec<u8>> {
        self.state.puts.lock().unwrap().clone()
    }

    /// The next POST answers so.
    pub fn answer_post(&self, answer: ActionAnswer) {
        self.state.post_answers.lock().unwrap().push_back(answer);
    }

    /// The next GET answers so.
    pub fn answer_get(&self, answer: ActionAnswer) {
        self.state.get_answers.lock().unwrap().push_back(answer);
    }

    /// The next `POST /v1/check` answers so.
    pub fn answer_check(&self, answer: ActionAnswer) {
        self.state.check_answers.lock().unwrap().push_back(answer);
    }

    pub fn check_requests(&self) -> Vec<Value> {
        self.state.check_requests.lock().unwrap().clone()
    }

    /// Lets every held action call answer.
    pub fn release_actions(&self) {
        self.state.released.send_replace(true);
    }

    /// Returns once `n` action calls have come; fails the test after 20 s.
    pub async fn action_calls_reach(&self, n: usize) {
        let mut count = self.state.action_count.subscribe();
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            count.wait_for(|c| *c >= n),
        )
        .await
        .unwrap_or_else(|_| panic!("{n} action calls: {:?}", self.action_calls()))
        .unwrap();
    }

    pub fn action_calls(&self) -> Vec<String> {
        self.state.action_calls.lock().unwrap().clone()
    }

    pub fn action_bodies(&self) -> Vec<Vec<u8>> {
        self.state.action_bodies.lock().unwrap().clone()
    }

    pub fn answer_puts(&self, answer: PutAnswer) {
        *self.state.put_answer.lock().unwrap() = answer;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Inner {
    async fn wait_while_held(&self) {
        let mut held = self.hold.subscribe();
        let _ = held.wait_for(|h| !*h).await;
    }

    fn saw(&self, headers: &HeaderMap) {
        if let Some(value) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
            self.tokens.lock().unwrap().push(value.to_owned());
        }
    }
}

fn reply(status: StatusCode, value: &Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        serde_json::to_vec(value).unwrap(),
    )
        .into_response()
}

fn error(status: StatusCode, code: &str, message: &str, extra: Value) -> Response {
    let mut error = json!({"code": code, "message": message});
    if let (Some(error), Some(extra)) = (error.as_object_mut(), extra.as_object()) {
        error.extend(extra.clone());
    }
    reply(status, &json!({ "error": error }))
}

async fn health(State(s): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    s.saw(&headers);
    s.health_calls.fetch_add(1, Ordering::SeqCst);
    s.wait_while_held().await;
    let accepts = s.accepts.lock().unwrap().clone();
    let given = headers.get("authorization").and_then(|v| v.to_str().ok());
    if accepts.is_some_and(|a| given != Some(a.as_str())) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "not my token",
            json!({}),
        );
    }
    if s.healthy.load(Ordering::SeqCst) {
        let body = s.health_body.lock().unwrap().clone();
        reply(StatusCode::OK, &body)
    } else {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "down",
            json!({}),
        )
    }
}

async fn settings(State(s): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    s.saw(&headers);
    s.settings_calls.fetch_add(1, Ordering::SeqCst);
    s.wait_while_held().await;
    let revision = s.revision.lock().unwrap().clone();
    let mut body = s.settings_body.lock().unwrap().clone();
    body["revision"] = json!(revision);
    reply(StatusCode::OK, &body)
}

async fn put_settings(State(s): State<Arc<Inner>>, headers: HeaderMap, body: Bytes) -> Response {
    s.saw(&headers);
    s.puts.lock().unwrap().push(body.to_vec());
    let put: Value = serde_json::from_slice(&body).unwrap();
    let mut revision = s.revision.lock().unwrap();
    if put["base_revision"] != json!(*revision) {
        return error(
            StatusCode::CONFLICT,
            "conflict",
            "the settings changed",
            json!({}),
        );
    }
    match *s.put_answer.lock().unwrap() {
        PutAnswer::Invalid => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_settings",
            "a setting is wrong",
            json!({"problems": [{"path": "channel", "message": "no such channel"}]}),
        ),
        PutAnswer::Saved { restart_required } => {
            *revision = "r2".into();
            reply(
                StatusCode::OK,
                &json!({"revision": "r2", "restart_required": restart_required}),
            )
        }
    }
}

async fn requests(State(s): State<Arc<Inner>>, headers: HeaderMap, body: Bytes) -> Response {
    s.saw(&headers);
    s.requests.lock().unwrap().push(body.to_vec());
    s.wait_while_held().await;
    let failing = s
        .request_failures
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok();
    if s.refuse_requests.load(Ordering::SeqCst) {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_kind",
            "not this one",
            json!({}),
        );
    }
    let outcome = s.final_outcome.lock().unwrap().clone();
    let call: Value = serde_json::from_slice(&body).unwrap();
    if let Some(mut outcome) = s
        .outcomes
        .lock()
        .unwrap()
        .get(call["params"]["ref"].as_str().unwrap_or_default())
        .cloned()
        .or(outcome)
    {
        outcome["request_id"] = call["request_id"].clone();
        // A read's answer stamped when it is served, for tests on the real clock.
        if outcome["at"].is_null() {
            outcome["at"] = json!(jiff::Timestamp::now().to_string());
        }
        return reply(
            StatusCode::OK,
            &json!({"status": "final", "outcome": outcome}),
        );
    }
    if failing {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "busy",
            json!({}),
        );
    }
    reply(StatusCode::ACCEPTED, &json!({"status": "accepted"}))
}

async fn post_action(State(s): State<Arc<Inner>>, headers: HeaderMap, body: Bytes) -> Response {
    s.saw(&headers);
    let call: Value = serde_json::from_slice(&body).unwrap_or_default();
    let key = call["idempotency_key"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    s.action_calls.lock().unwrap().push(format!("POST {key}"));
    s.action_bodies.lock().unwrap().push(body.to_vec());
    s.action_count.send_modify(|n| *n += 1);
    let answer = s.post_answers.lock().unwrap().pop_front();
    let answer = answer.unwrap_or_else(|| ActionAnswer::Json(202, json!({"status": "accepted"})));
    s.action(answer, &key).await
}

async fn get_action(
    State(s): State<Arc<Inner>>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Response {
    s.saw(&headers);
    s.action_calls.lock().unwrap().push(format!("GET {key}"));
    s.action_count.send_modify(|n| *n += 1);
    let answer = s.get_answers.lock().unwrap().pop_front();
    let answer = answer.unwrap_or_else(|| {
        ActionAnswer::Json(
            404,
            json!({"error": {"code": "not_found", "message": "never received"}}),
        )
    });
    s.action(answer, &key).await
}

async fn check_preconditions(
    State(s): State<Arc<Inner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    s.saw(&headers);
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    s.check_requests.lock().unwrap().push(parsed);
    let answer = s.check_answers.lock().unwrap().pop_front();
    let answer = answer.unwrap_or_else(|| ActionAnswer::Json(200, json!({"status": "ok"})));
    s.action(answer, "check").await
}

impl Inner {
    /// Answers so; an outcome whose `idempotency_key` is `$key` gets the call's key.
    async fn action(&self, mut answer: ActionAnswer, key: &str) -> Response {
        loop {
            match answer {
                ActionAnswer::Json(status, mut body) => {
                    if let Some(k) = body.pointer_mut("/outcome/idempotency_key")
                        && k == "$key"
                    {
                        *k = json!(key);
                    }
                    return reply(StatusCode::from_u16(status).unwrap(), &body);
                }
                ActionAnswer::Bare(status) => {
                    return StatusCode::from_u16(status).unwrap().into_response();
                }
                ActionAnswer::Reset => panic!("the played bridge drops this connection"),
                ActionAnswer::Held(then) => {
                    let mut released = self.released.subscribe();
                    let _ = released.wait_for(|r| *r).await;
                    answer = *then;
                }
            }
        }
    }
}
