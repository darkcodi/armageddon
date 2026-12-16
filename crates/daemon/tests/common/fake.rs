//! A bridge's SPEC §9 server, in-process on 127.0.0.1:0, that counts what it is sent and
//! answers as a test tells it to.

#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::sync::watch;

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
    /// `POST /v1/requests` answers `422 unknown_kind`.
    pub refuse_requests: AtomicBool,
    /// The `Authorization` headers it was sent.
    pub tokens: Mutex<Vec<String>>,
    /// While true, settings reads and requests wait.
    hold: watch::Sender<bool>,
}

impl Fake {
    pub async fn start() -> Self {
        let state = Arc::new(Inner {
            health_calls: AtomicUsize::new(0),
            healthy: AtomicBool::new(true),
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
            request_failures: AtomicUsize::new(0),
            final_outcome: Mutex::new(None),
            refuse_requests: AtomicBool::new(false),
            tokens: Mutex::new(Vec::new()),
            hold: watch::channel(false).0,
        });
        let app = Router::new()
            .route("/v1/health", get(health))
            .route("/v1/settings", get(settings).put(put_settings))
            .route("/v1/requests", post(requests))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    if let Some(mut outcome) = outcome {
        let call: Value = serde_json::from_slice(&body).unwrap();
        outcome["request_id"] = call["request_id"].clone();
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
