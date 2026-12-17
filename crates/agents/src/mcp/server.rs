//! The MCP server for one run, over any byte stream (the daemon's per-run socket).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use super::catalogue::{self, Check, by_name, parse, tools_for};
use super::host::{CallKey, Data, Done, RunRecord, RunRef, ToolError, ToolHost, ToolResult};
use super::result::{DATA_NOTE, PERSON_NOTE, call_result, text};
use super::rpc::{self, Line, id_key};
use crate::model::McpTool;

/// The protocol versions served, newest first. 2.1.348 asks for 2025-11-25 (measured).
pub const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The sentences a result can carry besides a host's: none says a proposal is done.
pub const TOO_MANY: &str = "Too many calls at once: wait for one to finish.";
pub const TIMED_OUT: &str = "This call was stopped at its time limit and may not have \
                             finished. You may call it again.";
pub const TOO_LARGE: &str = "The answer is too large to show: ask for less.";
pub const UNSHOWABLE: &str = "Armageddon couldn't show this answer safely.";
pub const BAD_ARGUMENTS: &str = "The arguments don't fit this tool. The problem:";
pub const EVENTS_FOUND: &str = "Events that match your search.";
pub const EVENTS: &str = "The events you asked for.";
pub const WORKSTREAM: &str = "The workstream.";

/// A run's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// Calls in flight at once; one more gets [`TOO_MANY`].
    pub in_flight: usize,
    /// How long a call may take before it is dropped.
    pub call_time: Duration,
    /// The longest line read (proto's MAX_CALL_BODY_BYTES).
    pub line: usize,
    /// The longest result text.
    pub result: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            in_flight: 8,
            call_time: Duration::from_secs(30),
            line: armageddon_proto::limits::MAX_CALL_BODY_BYTES,
            result: armageddon_proto::limits::MAX_CALL_BODY_BYTES,
        }
    }
}

struct InFlight {
    tool: McpTool,
    key: Option<CallKey>,
    abort: AbortHandle,
}

type Calls = Arc<Mutex<HashMap<String, InFlight>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Aborting an endpoint (shutdown or process exit) drops the serve
/// future before EOF. Its writer and any outstanding calls must end too.
struct Connection<'a, H: ToolHost + ?Sized> {
    server: &'a Server<H>,
    calls: Calls,
    writer: AbortHandle,
}

impl<H: ToolHost + ?Sized> Connection<'_, H> {
    fn cancel(&self) {
        let left: Vec<_> = lock(&self.calls).drain().map(|(_, c)| c).collect();
        for c in left {
            c.abort.abort();
            self.server.host.dropped(&self.server.run, c.tool, c.key);
        }
    }
}

impl<H: ToolHost + ?Sized> Drop for Connection<'_, H> {
    fn drop(&mut self) {
        self.cancel();
        self.writer.abort();
    }
}

/// Serves one run's tools. The run's role and whether it is live are read from the host
/// for every list and call.
pub struct Server<H: ?Sized> {
    host: Arc<H>,
    run: RunRef,
    bounds: Bounds,
}

impl<H: ToolHost + ?Sized + 'static> Server<H> {
    pub fn new(host: Arc<H>, run: RunRef, bounds: Bounds) -> Self {
        Self { host, run, bounds }
    }

    /// Serves until `read` ends. A call still in flight then is dropped, and the host told.
    pub async fn serve<R, W>(self, read: R, write: W) -> std::io::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<Value>(64);
        let writer = tokio::spawn(async move {
            let mut w = write;
            while let Some(v) = rx.recv().await {
                let mut line = v.to_string().into_bytes();
                line.push(b'\n');
                w.write_all(&line).await?;
                w.flush().await?;
            }
            Ok::<(), std::io::Error>(())
        });
        let connection = Connection {
            server: &self,
            calls: Arc::default(),
            writer: writer.abort_handle(),
        };
        let mut reader = BufReader::new(read);
        let mut initialized = false;
        let read = loop {
            match rpc::read_line(&mut reader, self.bounds.line).await {
                Ok(Line::Eof) => break Ok(()),
                Err(e) => break Err(e),
                Ok(Line::TooLong) => {
                    let msg = "the line is longer than the limit (1 MiB)";
                    let _ = tx
                        .send(rpc::error(Value::Null, rpc::INVALID_REQUEST, msg))
                        .await;
                }
                Ok(Line::Text(b)) => {
                    if let Some(reply) = self
                        .handle(&b, &mut initialized, &tx, &connection.calls)
                        .await
                    {
                        let _ = tx.send(reply).await;
                    }
                }
            }
        };
        connection.cancel();
        drop(tx);
        let written = writer.await.map_err(std::io::Error::other)?;
        read.and(written)
    }

    async fn record(&self) -> Option<RunRecord> {
        self.host.run(&self.run).await.filter(|r| r.live)
    }

    /// The reply to one line, if it gets one now.
    async fn handle(
        &self,
        bytes: &[u8],
        initialized: &mut bool,
        tx: &mpsc::Sender<Value>,
        calls: &Calls,
    ) -> Option<Value> {
        let Ok(msg) = serde_json::from_slice::<Value>(bytes) else {
            return Some(rpc::error(Value::Null, rpc::PARSE_ERROR, "not JSON"));
        };
        let Some(obj) = msg.as_object() else {
            return Some(rpc::error(
                Value::Null,
                rpc::INVALID_REQUEST,
                "not a request object (batches aren't served)",
            ));
        };
        let id = obj.get("id").cloned();
        if let Some(id) = &id
            && !(id.is_string() || id.is_i64() || id.is_u64())
        {
            return Some(rpc::error(Value::Null, rpc::INVALID_REQUEST, "a bad id"));
        }
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(rpc::error(
                id.unwrap_or(Value::Null),
                rpc::INVALID_REQUEST,
                "not JSON-RPC 2.0",
            ));
        }
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // An answer from the client: none is ever asked for.
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(rpc::error(
                id.unwrap_or(Value::Null),
                rpc::INVALID_REQUEST,
                "no method",
            ));
        };
        let Some(id) = id else {
            self.notification(method, &params, calls);
            return None;
        };
        match method {
            "ping" => Some(rpc::result(id, json!({}))),
            "initialize" => Some(if *initialized {
                rpc::error(id, rpc::INVALID_REQUEST, "already initialized")
            } else {
                *initialized = true;
                rpc::result(id, initialize(&params))
            }),
            "tools/list" | "tools/call" if !*initialized => {
                Some(rpc::error(id, rpc::NOT_INITIALIZED, "initialize first"))
            }
            "tools/list" => Some(match self.record().await {
                None => rpc::error(id, rpc::RUN_ENDED, "this run has ended"),
                Some(r) => rpc::result(id, json!({"tools": catalogue::list(r.role)})),
            }),
            "tools/call" => self.call(id, &params, tx, calls).await,
            _ => Some(rpc::error(id, rpc::METHOD_NOT_FOUND, "no such method")),
        }
    }

    fn notification(&self, method: &str, params: &Value, calls: &Calls) {
        if method != "notifications/cancelled" {
            return;
        }
        let Some(request) = params.get("requestId") else {
            return;
        };
        let gone = lock(calls).remove(&id_key(request));
        if let Some(c) = gone {
            c.abort.abort();
            self.host.dropped(&self.run, c.tool, c.key);
        }
    }

    async fn call(
        &self,
        id: Value,
        params: &Value,
        tx: &mpsc::Sender<Value>,
        calls: &Calls,
    ) -> Option<Value> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Some(rpc::error(id, rpc::INVALID_PARAMS, "a call needs a name"));
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(a @ Value::Object(_)) => a.clone(),
            Some(_) => {
                return Some(rpc::error(
                    id,
                    rpc::INVALID_PARAMS,
                    "arguments must be an object",
                ));
            }
        };
        let Some(record) = self.record().await else {
            return Some(rpc::error(id, rpc::RUN_ENDED, "this run has ended"));
        };
        // The role's list, from the daemon's record: whatever tools/list showed.
        let Some(tool) = by_name(name).filter(|t| tools_for(record.role).contains(t)) else {
            let shown: String = name.chars().take(64).collect();
            return Some(rpc::error(
                id,
                rpc::INVALID_PARAMS,
                &format!("no tool {shown:?} for this role"),
            ));
        };
        let idk = id_key(&id);
        let key = CallKey::of(&self.run, tool, &args);
        let (start, started) = oneshot::channel::<()>();
        {
            let mut c = lock(calls);
            if c.contains_key(&idk) {
                return Some(rpc::error(id, rpc::INVALID_REQUEST, "this id is in flight"));
            }
            if c.len() >= self.bounds.in_flight {
                return Some(rpc::result(id, call_result(TOO_MANY.to_owned(), true)));
            }
            let (host, run, bounds) = (Arc::clone(&self.host), self.run.clone(), self.bounds);
            let record = record.clone();
            let (calls2, tx2, key2, idk2) =
                (Arc::clone(calls), tx.clone(), key.clone(), idk.clone());
            let task = tokio::spawn(async move {
                if started.await.is_err() {
                    return;
                }
                let answer = tokio::time::timeout(
                    bounds.call_time,
                    dispatch(
                        &*host,
                        &run,
                        &record,
                        tool,
                        &args,
                        key2.clone(),
                        bounds.result,
                    ),
                )
                .await;
                // Whoever takes the call out of the map answers for it.
                if lock(&calls2).remove(&idk2).is_none() {
                    return;
                }
                let reply = match answer {
                    Ok(r) => r,
                    Err(_) => {
                        host.dropped(&run, tool, key2);
                        call_result(TIMED_OUT.to_owned(), true)
                    }
                };
                let _ = tx2.send(rpc::result(id, reply)).await;
            });
            c.insert(
                idk,
                InFlight {
                    tool,
                    key,
                    abort: task.abort_handle(),
                },
            );
        }
        let _ = start.send(());
        None
    }
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .and_then(|a| VERSIONS.iter().find(|v| **v == a))
        .copied()
        .unwrap_or(VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "armageddon", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// What others wrote, under [`DATA_NOTE`].
fn shown(words: &'static str, data: Option<&Data>, is_error: bool, max: usize) -> Value {
    shown_under(words, DATA_NOTE, data, is_error, max)
}

fn shown_under(
    words: &'static str,
    note: &'static str,
    data: Option<&Data>,
    is_error: bool,
    max: usize,
) -> Value {
    match text(words, note, data) {
        Ok(t) if t.len() <= max => call_result(t, is_error),
        Ok(_) => call_result(TOO_LARGE.to_owned(), true),
        Err(_) => call_result(UNSHOWABLE.to_owned(), true),
    }
}

fn read(r: ToolResult<Data>, words: &'static str, max: usize) -> Value {
    match r {
        Ok(d) => shown(words, Some(&d), false, max),
        Err(e) => failed(&e, max),
    }
}

fn wrote(r: ToolResult<Done>, max: usize) -> Value {
    match r {
        Ok(d) => shown_under(d.words.text(), d.words.note(), Some(&d.data), false, max),
        Err(e) => failed(&e, max),
    }
}

fn failed(e: &ToolError, max: usize) -> Value {
    shown(e.words(), e.data(), true, max)
}

fn bad(problem: String, max: usize) -> Value {
    shown(
        BAD_ARGUMENTS,
        Some(&Data::from(json!({ "problem": problem }))),
        true,
        max,
    )
}

/// Reads the arguments as the tool's type, then calls the host. A proposal the run's record
/// doesn't allow is refused here, and the host never hears of it.
async fn dispatch<H: ToolHost + ?Sized>(
    host: &H,
    run: &RunRef,
    record: &RunRecord,
    tool: McpTool,
    args: &Value,
    key: Option<CallKey>,
    max: usize,
) -> Value {
    fn args_of<T: serde::de::DeserializeOwned + Check>(args: &Value) -> Result<T, String> {
        parse(args)
    }
    macro_rules! reading {
        ($t:ty, $method:ident, $words:expr) => {
            match args_of::<$t>(args) {
                Err(e) => bad(e, max),
                Ok(a) => read(host.$method(run, a).await, $words, max),
            }
        };
    }
    macro_rules! writing {
        ($t:ty, $method:ident) => {
            match (args_of::<$t>(args), key) {
                (Err(e), _) => bad(e, max),
                (Ok(_), None) => bad("the arguments have no canonical form".into(), max),
                (Ok(a), Some(k)) => wrote(host.$method(run, k, a).await, max),
            }
        };
    }
    match tool {
        McpTool::EventsSearch => reading!(catalogue::EventsSearch, events_search, EVENTS_FOUND),
        McpTool::EventsGet => reading!(catalogue::EventsGet, events_get, EVENTS),
        McpTool::WorkstreamGet => reading!(catalogue::WorkstreamGet, workstream_get, WORKSTREAM),
        McpTool::WorkstreamNote => writing!(catalogue::WorkstreamNote, workstream_note),
        McpTool::BridgeRequest => writing!(catalogue::BridgeRequest, bridge_request),
        McpTool::PinSet => writing!(catalogue::PinSet, pin_set),
        McpTool::ProposeAction => match args_of::<catalogue::ProposeAction>(args) {
            Ok(a) => match (record.proposes.allows(record.role, &a), key) {
                (Err(words), _) => shown(words, None, true, max),
                (Ok(()), None) => bad("the arguments have no canonical form".into(), max),
                (Ok(()), Some(k)) => wrote(host.propose_action(run, k, a).await, max),
            },
            Err(e) => bad(e, max),
        },
        McpTool::AskUser => writing!(catalogue::AskUser, ask_user),
    }
}

/// Every fixed sentence a result can carry, for the word test.
pub fn sentences() -> Vec<&'static str> {
    use super::host::DoneWords as W;
    let mut v = vec![
        TOO_MANY,
        TIMED_OUT,
        TOO_LARGE,
        UNSHOWABLE,
        BAD_ARGUMENTS,
        EVENTS_FOUND,
        EVENTS,
        WORKSTREAM,
        DATA_NOTE,
        PERSON_NOTE,
        super::host::ONLY_THIS_REPLY,
        super::host::REPLY_KEYS_ONLY,
    ];
    v.extend(
        [
            W::NoteAdded,
            W::Pinned,
            W::ProposalSaved,
            W::ProposalRevised,
            W::Asked,
            W::AnswerCame,
            W::RequestSent,
        ]
        .map(W::text),
    );
    let d = || Data::from(Value::Null);
    v.extend(
        [
            ToolError::NotFound(d()),
            ToolError::Invalid(d()),
            ToolError::Refused(d()),
            ToolError::Unavailable,
        ]
        .iter()
        .map(ToolError::words),
    );
    v
}
