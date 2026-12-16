//! The daemon's half, which the checker plays (SPEC §8): it answers a bridge's pushes as the
//! daemon does, keeps what came (bounded), and can be told to answer some pushes badly, for
//! check 14. Every answer carries a field the bridge doesn't know (check 11).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use armageddon_core::store::Mode;
use armageddon_proto::error::from_slice;
use armageddon_proto::limits::MAX_PUSH_BODY_BYTES;
use armageddon_proto::{Event, Hello, Outcome, ScanReport, ScanStatus};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// The most items (events, reports and outcomes, taken or refused) and pushes the checker
/// keeps: past either, a push is refused with `413` and the run fails. A run sends a few
/// thousand at most.
pub(crate) const MAX_ITEMS: usize = 50_000;
/// The most hellos it keeps, each up to SPEC §18's hello limit: past it, `413` too.
pub(crate) const MAX_HELLOS: usize = 100;
/// The most outcomes it keeps, each up to SPEC §18's result limit.
const MAX_OUTCOMES: usize = 200;
/// The most refusals of events it keeps the words of; the rest are counted.
const MAX_REFUSALS_KEPT: usize = 100;

/// A hello as it came, and the checker's answer.
#[derive(Clone, Debug)]
pub(crate) struct HelloSeen {
    pub(crate) at: Instant,
    /// The hello, when it was accepted; else each problem, `path: message`.
    pub(crate) outcome: Result<Hello, Vec<String>>,
}

/// One event as delivered.
#[derive(Clone, Debug)]
pub(crate) struct Delivery {
    pub(crate) seq: u64,
    pub(crate) id: String,
    pub(crate) scan_id: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) kind: String,
    pub(crate) subject: String,
    pub(crate) occurred_at: jiff::Timestamp,
    /// A hash of its `text`, `title` and `deleted`: what an edit changes (SPEC §10.3).
    pub(crate) content: u64,
}

/// A scan report the checker accepted.
#[derive(Clone, Debug)]
pub(crate) struct ReportSeen {
    pub(crate) seq: u64,
    pub(crate) report: ScanReport,
}

/// One push, and how it was answered.
#[derive(Clone, Debug)]
pub(crate) struct PushSeen {
    pub(crate) at: Instant,
    pub(crate) path: String,
    /// The ids of what it held: events' ids, reports' scan ids, outcomes' keys or request ids.
    pub(crate) ids: Vec<String>,
    pub(crate) status: u16,
}

/// Everything that came, in order: `seq` counts every push and hello.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    pub(crate) seq: u64,
    pub(crate) hellos: Vec<HelloSeen>,
    pub(crate) deliveries: Vec<Delivery>,
    /// The latest content of each event, by id.
    latest: HashMap<String, u64>,
    /// Items taken or refused, toward [`MAX_ITEMS`].
    items: usize,
    /// How many events were refused; the words of the first [`MAX_REFUSALS_KEPT`] are in
    /// `refused_events`.
    pub(crate) refused_count: usize,
    /// Events refused as invalid: `id: problem`.
    pub(crate) refused_events: Vec<String>,
    pub(crate) reports: Vec<ReportSeen>,
    /// Reports refused: when, and why, `scan_id (scope): why`.
    pub(crate) refused_reports: Vec<(Instant, String)>,
    /// Of those, the ones for a scope the current hello doesn't declare.
    pub(crate) undeclared: Vec<(Instant, String)>,
    pub(crate) outcomes: Vec<(u64, Value)>,
    pub(crate) pushes: Vec<PushSeen>,
    /// Pushes refused at the checker's own bound.
    pub(crate) over: bool,
}

/// A hash of what an edit changes: `text`, `title` and `deleted`.
pub(crate) fn content_hash(item: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    [&item["text"], &item["title"], &item["deleted"]]
        .iter()
        .for_each(|v| v.to_string().hash(&mut hasher));
    hasher.finish()
}

impl Seen {
    fn refuse_event(&mut self, words: String) {
        self.refused_count += 1;
        if self.refused_events.len() < MAX_REFUSALS_KEPT {
            self.refused_events.push(words);
        }
    }

    /// The report each event belongs to, as an index into `reports`: the one with its
    /// `scan_id`, or, for an event without one, the next report of its scope to come.
    pub(crate) fn ties(&self) -> Vec<Option<usize>> {
        self.deliveries
            .iter()
            .map(|d| match &d.scan_id {
                Some(scan) => self
                    .reports
                    .iter()
                    .position(|r| r.report.scan_id.as_str() == scan),
                None => self.reports.iter().position(|r| {
                    r.seq > d.seq && d.scope.as_deref() == Some(r.report.scope.as_str())
                }),
            })
            .collect()
    }

    /// The hello accepted last.
    pub(crate) fn current(&self) -> Option<&Hello> {
        self.hellos
            .iter()
            .rev()
            .find_map(|h| h.outcome.as_ref().ok())
    }

    /// How many hellos were accepted.
    pub(crate) fn accepted(&self) -> usize {
        self.hellos.iter().filter(|h| h.outcome.is_ok()).count()
    }

    /// The outcome for an action key or a request id, if one came.
    pub(crate) fn outcome(&self, id: &str) -> Vec<Value> {
        self.outcomes
            .iter()
            .filter(|(_, o)| {
                o["idempotency_key"].as_str() == Some(id) || o["request_id"].as_str() == Some(id)
            })
            .map(|(_, o)| o.clone())
            .collect()
    }
}

/// How the next pushes to a path are answered: each a status (`503`, `429`) and its
/// `Retry-After`, then SPEC's success again.
pub(crate) type Script = HashMap<&'static str, VecDeque<(u16, Option<u64>)>>;

pub(crate) struct State {
    token: String,
    mode: Mode,
    seen: Mutex<Seen>,
    script: Mutex<Script>,
    changed: Notify,
}

impl State {
    pub(crate) fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn script(&self, path: &'static str, answers: &[(u16, Option<u64>)]) {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path, answers.iter().copied().collect());
    }

    /// Waits until `done` holds of what came, at most `within`. Whether it did.
    pub(crate) async fn wait_for(&self, within: Duration, done: impl Fn(&Seen) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if done(&self.seen()) {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return done(&self.seen());
            }
        }
    }
}

/// The checker's daemon, on a port of its own; it stops when dropped.
pub(crate) struct Served {
    pub(crate) url: String,
    pub(crate) state: Arc<State>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Served {
    pub(crate) async fn start(port: u16, token: String, mode: Mode) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(State {
            token,
            mode,
            seen: Mutex::default(),
            script: Mutex::default(),
            changed: Notify::new(),
        });
        let router = Router::new()
            .fallback(answer)
            .layer(DefaultBodyLimit::max(MAX_PUSH_BODY_BYTES))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self { url, state, task })
    }
}

fn reply(status: StatusCode, mut body: Value) -> Response {
    if let Some(object) = body.as_object_mut() {
        // A field no bridge knows, in every answer: SPEC §3's "unknown fields are ignored".
        object.insert("x_checker".to_owned(), json!({"ignore": "this field"}));
    }
    (
        status,
        [("content-type", "application/json")],
        serde_json::to_vec(&body).unwrap_or_default(),
    )
        .into_response()
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    reply(status, json!({"error": {"code": code, "message": message}}))
}

async fn answer(AxumState(state): AxumState<Arc<State>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let authorized = parts
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {}", state.token));
    if !authorized {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "not the checker's token",
        );
    }
    let bytes: Bytes = match axum::body::to_bytes(body, MAX_PUSH_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "over SPEC §18's limit",
            );
        }
    };
    let path = parts.uri.path().to_owned();
    let response = match (parts.method.as_str(), path.as_str()) {
        ("POST", "/v1/hello") => hello(&state, &bytes),
        ("POST", "/v1/events") => push(&state, "/v1/events", &bytes, events),
        ("POST", "/v1/scans") => push(&state, "/v1/scans", &bytes, scans),
        ("POST", "/v1/outcomes") => push(&state, "/v1/outcomes", &bytes, outcomes),
        ("POST", "/v1/status") => StatusCode::NO_CONTENT.into_response(),
        ("GET", "/v1/coverage") => coverage(&state),
        _ => error(StatusCode::NOT_FOUND, "not_found", "no such endpoint"),
    };
    state.changed.notify_waiters();
    response
}

fn hello(state: &State, bytes: &[u8]) -> Response {
    let outcome = match from_slice::<Hello>(bytes) {
        Err(e) => Err(vec![format!(
            "{}: {}",
            e.field.as_deref().unwrap_or("hello"),
            e.message
        )]),
        Ok(hello) => match armageddond::ingest::hello::check(&hello, &state.mode) {
            Ok(_) => Ok(hello),
            Err(problems) => Err(problems
                .iter()
                .map(|p| format!("{}: {}", p.path, p.message))
                .collect()),
        },
    };
    let response = match &outcome {
        Ok(hello) => {
            let warnings: Vec<Value> = armageddond::ingest::hello::warnings(hello)
                .iter()
                .map(|w| json!({"code": w.code.as_str(), "message": w.message}))
                .collect();
            reply(
                StatusCode::OK,
                json!({"protocol": "1.0", "daemon": {"version": "check"},
                    "bridge_id": "check", "warnings": warnings}),
            )
        }
        Err(problems) => {
            let problems: Vec<Value> = problems
                .iter()
                .map(|p| {
                    let (path, message) = p.split_once(": ").unwrap_or(("hello", p));
                    json!({"path": path, "message": message})
                })
                .collect();
            reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": {"code": "invalid_hello", "message": "the hello is invalid",
                    "problems": problems}}),
            )
        }
    };
    let mut seen = state.seen();
    if seen.hellos.len() >= MAX_HELLOS {
        seen.over = true;
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "the checker keeps at most 100 hellos",
        );
    }
    seen.seq += 1;
    seen.hellos.push(HelloSeen {
        at: Instant::now(),
        outcome,
    });
    response
}

/// What a push's items came to: its answer's body, and the ids it held.
type Taken = (Value, Vec<String>);

fn push(
    state: &State,
    path: &'static str,
    bytes: &[u8],
    take: fn(&mut Seen, &[Value]) -> Result<Taken, Response>,
) -> Response {
    let body: Value = match serde_json::from_slice(bytes) {
        Ok(body) => body,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                &format!("not JSON: {e}"),
            );
        }
    };
    let field = path.trim_start_matches("/v1/");
    let items = body[field].as_array().cloned().unwrap_or_default();
    let ids: Vec<String> = items.iter().map(id_of).collect();
    let scripted = state
        .script
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_mut(path)
        .and_then(VecDeque::pop_front);
    let mut seen = state.seen();
    if seen.items + items.len() > MAX_ITEMS
        || seen.pushes.len() >= MAX_ITEMS
        || (path == "/v1/outcomes" && seen.outcomes.len() + items.len() > MAX_OUTCOMES)
    {
        seen.over = true;
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "past what the checker keeps: a run sends a few thousand items",
        );
    }
    seen.items += items.len();
    seen.seq += 1;
    let at = Instant::now();
    if let Some((status, retry_after)) = scripted {
        seen.pushes.push(PushSeen {
            at,
            path: path.to_owned(),
            ids,
            status,
        });
        let code = if status == 429 {
            "rate_limited"
        } else {
            "unavailable"
        };
        let mut response = error(
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            code,
            "the checker answers this push badly on purpose (check 14)",
        );
        if let Some(seconds) = retry_after
            && let Ok(value) = seconds.to_string().parse()
        {
            response.headers_mut().insert("retry-after", value);
        }
        return response;
    }
    match take(&mut seen, &items) {
        Ok((answer, _)) => {
            seen.pushes.push(PushSeen {
                at,
                path: path.to_owned(),
                ids,
                status: 200,
            });
            reply(StatusCode::OK, answer)
        }
        Err(response) => {
            seen.pushes.push(PushSeen {
                at,
                path: path.to_owned(),
                ids,
                status: response.status().as_u16(),
            });
            response
        }
    }
}

fn id_of(item: &Value) -> String {
    ["id", "scan_id", "idempotency_key", "request_id"]
        .iter()
        .find_map(|k| item[*k].as_str())
        .unwrap_or("?")
        .to_owned()
}

fn rejected(index: usize, id: &str, message: &str) -> Value {
    json!({"index": index, "id": id,
        "error": {"code": "invalid_field", "message": message}})
}

fn events(seen: &mut Seen, items: &[Value]) -> Result<Taken, Response> {
    let (mut accepted, mut duplicates, mut updated) = (0, 0, 0);
    let mut refused = Vec::new();
    let seq = seen.seq;
    for (index, item) in items.iter().enumerate() {
        let id = id_of(item);
        let event = match serde_json::from_value::<Event>(item.clone()) {
            Ok(event) => event,
            Err(e) => {
                seen.refuse_event(format!("{id}: {e}"));
                refused.push(rejected(index, &id, &e.to_string()));
                continue;
            }
        };
        if let Some(problem) = event.check().first() {
            let message = format!("{}: {}", problem.path, problem.message);
            seen.refuse_event(format!("{id}: {message}"));
            refused.push(rejected(index, &id, &message));
            continue;
        }
        let content = content_hash(item);
        match seen.latest.insert(id.clone(), content) {
            None => accepted += 1,
            Some(before) if before == content => duplicates += 1,
            Some(_) => updated += 1,
        }
        seen.deliveries.push(Delivery {
            seq,
            id,
            scan_id: item["scan_id"].as_str().map(str::to_owned),
            scope: item["scope"].as_str().map(str::to_owned),
            kind: event.kind.to_string(),
            subject: event.subject.to_string(),
            occurred_at: event.occurred_at.as_jiff(),
            content,
        });
    }
    Ok((
        json!({"accepted": accepted, "duplicates": duplicates, "updated": updated,
            "rejected": refused}),
        Vec::new(),
    ))
}

pub(crate) fn scans(seen: &mut Seen, items: &[Value]) -> Result<Taken, Response> {
    let mut accepted = 0;
    let mut refused = Vec::new();
    let declared: Vec<String> = seen
        .current()
        .map(|h| h.scopes.iter().map(|s| s.id.to_string()).collect())
        .unwrap_or_default();
    let (seq, at) = (seen.seq, Instant::now());
    for (index, item) in items.iter().enumerate() {
        let id = id_of(item);
        let report = match serde_json::from_value::<ScanReport>(item.clone()) {
            Ok(report) => report,
            Err(e) => {
                seen.refused_reports.push((at, format!("{id}: {e}")));
                refused.push(rejected(index, &id, &e.to_string()));
                continue;
            }
        };
        let why = match report.check().first() {
            Some(problem) => Some(format!("{}: {}", problem.path, problem.message)),
            None if !declared.contains(&report.scope.to_string()) => Some(format!(
                "{} is not a scope of the current hello; it won't be sent again",
                report.scope
            )),
            None => None,
        };
        if let Some(why) = why {
            let refusal = (at, format!("{id} ({}): {why}", report.scope));
            if report.check().is_empty() {
                seen.undeclared.push(refusal.clone());
            }
            seen.refused_reports.push(refusal);
            refused.push(rejected(index, &id, &why));
            continue;
        }
        accepted += 1;
        seen.reports.push(ReportSeen { seq, report });
    }
    Ok((
        json!({"accepted": accepted, "rejected": refused}),
        Vec::new(),
    ))
}

fn outcomes(seen: &mut Seen, items: &[Value]) -> Result<Taken, Response> {
    let mut accepted = 0;
    let mut refused = Vec::new();
    let seq = seen.seq;
    for (index, item) in items.iter().enumerate() {
        match serde_json::from_value::<Outcome>(item.clone()) {
            Ok(_) => {
                accepted += 1;
                seen.outcomes.push((seq, item.clone()));
            }
            Err(e) => refused.push(rejected(index, &id_of(item), &e.to_string())),
        }
    }
    Ok((
        json!({"accepted": accepted, "rejected": refused}),
        Vec::new(),
    ))
}

fn coverage(state: &State) -> Response {
    let seen = state.seen();
    let mut until: BTreeMap<String, Value> = BTreeMap::new();
    for r in &seen.reports {
        if r.report.status == ScanStatus::Complete {
            until.insert(
                r.report.scope.to_string(),
                json!(r.report.window.to().to_string()),
            );
        }
    }
    let scopes: Vec<Value> = until
        .into_iter()
        .map(|(scope, to)| json!({"scope": scope, "complete_until": to}))
        .collect();
    reply(StatusCode::OK, json!({"scopes": scopes}))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn state() -> State {
        State {
            token: "t".to_owned(),
            mode: Mode::Url("http://127.0.0.1:9".try_into().unwrap()),
            seen: Mutex::default(),
            script: Mutex::default(),
            changed: Notify::new(),
        }
    }

    fn outcome(_: usize) -> Value {
        json!({"type": "request", "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q",
            "status": "completed", "at": "2026-12-15T11:00:00Z"})
    }

    #[test]
    fn past_what_it_keeps_a_push_is_refused_and_the_run_marked() {
        let state = state();
        let body = |items: Vec<Value>| serde_json::to_vec(&json!({"outcomes": items})).unwrap();
        let first = push(
            &state,
            "/v1/outcomes",
            &body((0..MAX_OUTCOMES).map(outcome).collect()),
            outcomes,
        );
        assert_eq!(first.status(), 200);
        assert!(!state.seen().over);
        let past = push(&state, "/v1/outcomes", &body(vec![outcome(0)]), outcomes);
        assert_eq!(past.status(), 413);
        assert!(state.seen().over);
        assert_eq!(state.seen().outcomes.len(), MAX_OUTCOMES);

        let state2 = self::state();
        state2.seen().items = MAX_ITEMS - 1;
        let events = serde_json::to_vec(&json!({"events": [{}, {}]})).unwrap();
        assert_eq!(
            push(&state2, "/v1/events", &events, super::events).status(),
            413
        );
        assert!(state2.seen().deliveries.is_empty() && state2.seen().refused_count == 0);
    }

    #[test]
    fn past_a_hundred_hellos_the_next_is_refused() {
        let state = state();
        for _ in 0..MAX_HELLOS {
            assert_eq!(hello(&state, b"{}").status(), 422);
        }
        assert_eq!(hello(&state, b"{}").status(), 413);
        assert_eq!(state.seen().hellos.len(), MAX_HELLOS);
        assert!(state.seen().over);
    }

    #[test]
    fn only_the_first_refusals_words_are_kept_and_all_are_counted() {
        let mut seen = Seen::default();
        for n in 0..MAX_REFUSALS_KEPT + 5 {
            seen.refuse_event(format!("e{n}: bad"));
        }
        assert_eq!(seen.refused_events.len(), MAX_REFUSALS_KEPT);
        assert_eq!(seen.refused_count, MAX_REFUSALS_KEPT + 5);
    }

    #[test]
    fn an_edit_changes_the_hash_and_other_fields_dont() {
        let a = json!({"id": "x", "text": "hi", "observed_at": "2026-12-15T11:00:00Z"});
        let b = json!({"id": "x", "text": "hi", "observed_at": "2026-12-15T11:05:00Z"});
        assert_eq!(content_hash(&a), content_hash(&b));
        for edit in [
            json!({"text": "hi!"}),
            json!({"text": "hi", "title": "t"}),
            json!({"text": "hi", "deleted": true}),
        ] {
            assert_ne!(content_hash(&a), content_hash(&edit), "{edit}");
        }
    }
}
