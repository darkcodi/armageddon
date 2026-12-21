//! The MCP server for one run, over any byte stream (the daemon's per-run socket).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::{
    MAX_PACKET_TEXT_CHARS, MAX_SOURCES, MAX_WHY_NOW_CHARS, Provenance,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use super::catalogue::{self, Check, EventRef, MAX_OBJECT_BYTES, by_name, parse, tools_for};
use super::dynamic::{DynamicToolKind, DynamicToolSpec};
use super::host::{
    CallKey, Data, Done, RunRecord, RunRef, SPAWN_PLAYBOOK_NOT_PERMITTED, SPAWN_PLAYBOOK_REQUIRED,
    ToolError, ToolHost, ToolResult, TurnSource,
};
use super::result::{DATA_NOTE, PERSON_NOTE, call_result, text};
use super::rpc::{self, Line, id_key};
use crate::model::{AgentKind, McpTool, SubagentCapability};
use crate::roles::RoleSpec;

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
                Some(r) => {
                    let mut tools = catalogue::list(r.kind, r.capability);
                    tools.extend(
                        role_dynamic_tools(self.host.as_ref(), r.kind, r.capability)
                            .into_iter()
                            .map(|spec| spec.to_mcp_tool()),
                    );
                    rpc::result(id, json!({"tools": tools}))
                }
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
        let resolved = if let Some(tool) =
            by_name(name).filter(|t| tools_for(record.kind, record.capability).contains(t))
        {
            ResolvedTool::Core(tool)
        } else if let Some(spec) =
            role_dynamic_tools(self.host.as_ref(), record.kind, record.capability)
                .into_iter()
                .find(|spec| spec.mcp_name == name)
        {
            ResolvedTool::Dynamic(spec)
        } else {
            let shown: String = name.chars().take(64).collect();
            return Some(rpc::error(
                id,
                rpc::INVALID_PARAMS,
                &format!("no tool {shown:?} for this role"),
            ));
        };
        let idk = id_key(&id);
        let key = CallKey::of_named(&self.run, resolved.name(), &args);
        let backing_tool = resolved.backing_tool();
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
                    dispatch_resolved(
                        &*host,
                        &run,
                        &record,
                        &resolved,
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
                        host.dropped(&run, backing_tool, key2);
                        call_result(TIMED_OUT.to_owned(), true)
                    }
                };
                let _ = tx2.send(rpc::result(id, reply)).await;
            });
            c.insert(
                idk,
                InFlight {
                    tool: backing_tool,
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

enum ResolvedTool {
    Core(McpTool),
    Dynamic(DynamicToolSpec),
}

impl ResolvedTool {
    fn backing_tool(&self) -> McpTool {
        match self {
            Self::Core(t) => *t,
            Self::Dynamic(spec) => match spec.kind {
                DynamicToolKind::Read(_) => McpTool::BridgeRequest,
                DynamicToolKind::Write(_) => McpTool::ProposeAction,
            },
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Core(t) => t.name(),
            Self::Dynamic(spec) => &spec.mcp_name,
        }
    }
}

fn role_dynamic_tools<H: ToolHost + ?Sized>(
    host: &H,
    kind: AgentKind,
    capability: SubagentCapability,
) -> Vec<DynamicToolSpec> {
    if !RoleSpec::of(kind, capability).allows_dynamic_tools() {
        return Vec::new();
    }
    host.dynamic_tools()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DynamicReadArgs {
    #[serde(default)]
    params: Map<String, Value>,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DynamicProposeArgs {
    payload: Map<String, Value>,
    why_now: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    sources: Vec<EventRef>,
    #[serde(default)]
    preconditions: Vec<catalogue::AgentPrecondition>,
    #[serde(default)]
    depends_on: Vec<armageddon_proto::ids::Ref>,
    #[serde(default)]
    playbook_id: Option<armageddon_proto::local_api::ids::PlaybookId>,
}

async fn dispatch_resolved<H: ToolHost + ?Sized>(
    host: &H,
    run: &RunRef,
    record: &RunRecord,
    resolved: &ResolvedTool,
    args: &Value,
    key: Option<CallKey>,
    max: usize,
) -> Value {
    match resolved {
        ResolvedTool::Core(tool) => dispatch(host, run, record, *tool, args, key, max).await,
        ResolvedTool::Dynamic(spec) => {
            dispatch_dynamic(host, run, record, spec, args, key, max).await
        }
    }
}

async fn dispatch_dynamic<H: ToolHost + ?Sized>(
    host: &H,
    run: &RunRef,
    record: &RunRecord,
    spec: &DynamicToolSpec,
    args: &Value,
    key: Option<CallKey>,
    max: usize,
) -> Value {
    match &spec.kind {
        DynamicToolKind::Read(kind) => {
            let parsed: DynamicReadArgs = match serde_json::from_value(args.clone()) {
                Ok(a) => a,
                Err(e) => return bad(e.to_string(), max),
            };
            let req = catalogue::BridgeRequest {
                bridge: spec.bridge.clone(),
                kind: kind.clone(),
                params: parsed.params,
                why: parsed.why,
            };
            if let Err(e) = req.check() {
                return bad(e, max);
            }
            match key {
                None => bad("the arguments have no canonical form".into(), max),
                Some(k) => wrote(host.bridge_request(run, k, req).await, max),
            }
        }
        DynamicToolKind::Write(kind) => {
            let parsed: DynamicProposeArgs = match serde_json::from_value(args.clone()) {
                Ok(a) => a,
                Err(e) => return bad(e.to_string(), max),
            };
            let payload_bytes = serde_json::to_vec(&parsed.payload).map_or(usize::MAX, |v| v.len());
            if payload_bytes > MAX_OBJECT_BYTES {
                return bad(
                    format!("payload: larger than {MAX_OBJECT_BYTES} bytes"),
                    max,
                );
            }
            if parsed.sources.len() > MAX_SOURCES {
                return bad(
                    format!(
                        "sources: must have at most {MAX_SOURCES} items, not {}",
                        parsed.sources.len()
                    ),
                    max,
                );
            }
            let why_len = parsed.why_now.chars().count();
            if why_len == 0 || why_len > MAX_WHY_NOW_CHARS {
                return bad(
                    format!("why_now: must be 1 to {MAX_WHY_NOW_CHARS} characters, not {why_len}"),
                    max,
                );
            }
            if let Some(target) = &parsed.target {
                let target_len = target.chars().count();
                if target_len > 500 {
                    return bad(
                        format!("target: must be at most 500 characters, not {target_len}"),
                        max,
                    );
                }
            }
            let summary = match (parsed.summary, parsed.target) {
                (Some(s), _) => {
                    let n = s.chars().count();
                    if n == 0 || n > MAX_PACKET_TEXT_CHARS {
                        return bad(
                            format!(
                                "summary: must be 1 to {MAX_PACKET_TEXT_CHARS} characters, not {n}"
                            ),
                            max,
                        );
                    }
                    Some(s)
                }
                (None, Some(t)) if !t.trim().is_empty() => {
                    let s: String = t.trim().chars().take(MAX_PACKET_TEXT_CHARS).collect();
                    Some(s)
                }
                (None, _) => None,
            };
            if let Err(e) = catalogue::check_preconditions_and_depends(
                &parsed.preconditions,
                &parsed.depends_on,
            ) {
                return bad(e, max);
            }
            let action = catalogue::ProposeAction {
                bridge: spec.bridge.clone(),
                kind: kind.clone(),
                payload: parsed.payload,
                why_now: parsed.why_now,
                sources: parsed.sources,
                objects: Vec::new(),
                summary,
                checked: Vec::new(),
                risk: None,
                alternatives: Vec::new(),
                workstream: record.workstream.as_ref().map(|w| w.as_str().to_owned()),
                preconditions: parsed.preconditions,
                depends_on: parsed.depends_on,
                playbook_id: parsed.playbook_id,
            };
            let packet = action.packet(
                Provenance::Dev,
                Timestamp::from(jiff::Timestamp::UNIX_EPOCH),
            );
            if let Err(problems) = packet.check() {
                let msg = problems
                    .iter()
                    .map(|p| {
                        let path = p.path.strip_prefix("packet.").unwrap_or(&p.path);
                        format!("{path}: {}", p.message)
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                return bad(msg, max);
            }
            match (record.proposes.allows(record.kind, &action), key) {
                (Err(words), _) => shown(words, None, true, max),
                (Ok(()), None) => bad("the arguments have no canonical form".into(), max),
                (Ok(()), Some(k)) => wrote(host.propose_action(run, k, action).await, max),
            }
        }
    }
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
            Ok(a) => match (record.proposes.allows(record.kind, &a), key) {
                (Err(words), _) => shown(words, None, true, max),
                (Ok(()), None) => bad("the arguments have no canonical form".into(), max),
                (Ok(()), Some(k)) => wrote(host.propose_action(run, k, a).await, max),
            },
            Err(e) => bad(e, max),
        },
        McpTool::WithdrawProposal => writing!(catalogue::WithdrawProposal, withdraw_proposal),
        McpTool::AskUser => writing!(catalogue::AskUser, ask_user),
        McpTool::SpawnSubagent => match args_of::<catalogue::SpawnSubagent>(args) {
            Err(e) => bad(e, max),
            Ok(a) => {
                if record.turn_source == TurnSource::EventDriven {
                    let Some(pb_id) = a.playbook_id.clone() else {
                        return shown(SPAWN_PLAYBOOK_REQUIRED, None, true, max);
                    };
                    let permitted = host
                        .playbook_permission(pb_id)
                        .await
                        .is_some_and(|p| p.permits(a.capability));
                    if !permitted {
                        return shown(SPAWN_PLAYBOOK_NOT_PERMITTED, None, true, max);
                    }
                }
                match key {
                    None => bad("the arguments have no canonical form".into(), max),
                    Some(k) => wrote(host.spawn_subagent(run, k, a).await, max),
                }
            }
        },
        McpTool::ProposeSubagent => writing!(catalogue::ProposeSubagent, propose_subagent),
        McpTool::ProposeAddFolder => writing!(catalogue::ProposeAddFolder, propose_add_folder),
        McpTool::ProposePlaybook => writing!(catalogue::ProposePlaybook, propose_playbook),
        McpTool::ProposePromise => writing!(catalogue::ProposePromise, propose_promise),
        McpTool::ProposeGitPush => writing!(catalogue::ProposeGitPush, propose_git_push),
        McpTool::ProposeArchiveWorkstream => writing!(
            catalogue::ProposeArchiveWorkstream,
            propose_archive_workstream
        ),
        McpTool::ProposeUnlinkEvents => {
            writing!(catalogue::ProposeUnlinkEvents, propose_unlink_events)
        }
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
        SPAWN_PLAYBOOK_REQUIRED,
        SPAWN_PLAYBOOK_NOT_PERMITTED,
    ];
    v.extend(
        [
            W::NoteAdded,
            W::Pinned,
            W::ProposalSaved,
            W::ProposalRevised,
            W::ProposalWithdrawn,
            W::Asked,
            W::AnswerCame,
            W::RequestSent,
            W::SubagentSpawned,
            W::SubagentProposed,
            W::FolderProposed,
            W::PlaybookProposed,
            W::PromiseProposed,
            W::GitPushProposed,
            W::WorkstreamArchiveProposed,
            W::WorkstreamUnlinkEventsProposed,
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::mcp::catalogue::{
        AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, SpawnSubagent,
        WorkstreamGet, WorkstreamNote,
    };
    use crate::mcp::host::PlaybookPermission;
    use armageddon_proto::local_api::ids::PlaybookId;
    use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
    use std::collections::BTreeMap;

    struct StubHost {
        record: RunRecord,
        playbooks: BTreeMap<PlaybookId, PlaybookPermission>,
    }

    impl ToolHost for StubHost {
        fn run(&self, _run: &RunRef) -> crate::runtime::BoxFuture<'_, Option<RunRecord>> {
            let r = self.record.clone();
            Box::pin(async move { Some(r) })
        }
        fn playbook_permission(
            &self,
            id: PlaybookId,
        ) -> crate::runtime::BoxFuture<'_, Option<PlaybookPermission>> {
            let p = self.playbooks.get(&id).copied();
            Box::pin(async move { p })
        }
        fn events_search(
            &self,
            _run: &RunRef,
            _a: EventsSearch,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Data>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn events_get(
            &self,
            _run: &RunRef,
            _a: EventsGet,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Data>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn workstream_get(
            &self,
            _run: &RunRef,
            _a: WorkstreamGet,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Data>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn workstream_note(
            &self,
            _run: &RunRef,
            _key: CallKey,
            _a: WorkstreamNote,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn bridge_request(
            &self,
            _run: &RunRef,
            _key: CallKey,
            _a: BridgeRequest,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn pin_set(
            &self,
            _run: &RunRef,
            _key: CallKey,
            _a: PinSet,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn propose_action(
            &self,
            _run: &RunRef,
            _key: CallKey,
            _a: ProposeAction,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn ask_user(
            &self,
            _run: &RunRef,
            _key: CallKey,
            _a: AskUser,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async { Err(ToolError::Unavailable) })
        }
        fn spawn_subagent(
            &self,
            _run: &RunRef,
            _key: CallKey,
            a: SpawnSubagent,
        ) -> crate::runtime::BoxFuture<'_, ToolResult<Done>> {
            Box::pin(async move {
                Ok(Done {
                    words: super::super::host::DoneWords::SubagentSpawned,
                    data: Data::from(json!({"label": a.label})),
                })
            })
        }
        fn dropped(&self, _run: &RunRef, _tool: McpTool, _key: Option<CallKey>) {}
    }

    fn record(turn_source: TurnSource) -> RunRecord {
        RunRecord {
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            turn_source,
            live: true,
            write_dirs: Vec::new(),
            proposes: super::super::host::Proposes::Any,
            workstream: None,
        }
    }

    #[tokio::test]
    async fn spawn_subagent_enforces_playbook_autonomy_on_event_driven_turns() {
        let pb_read: PlaybookId = "pb_01JFW000000000000000READ01".parse().unwrap();
        let pb_write: PlaybookId = "pb_01JFW000000000000000WRITE1".parse().unwrap();
        let pb_propose: PlaybookId = "pb_01JFW000000000000000PROP01".parse().unwrap();
        let pb_off: PlaybookId = "pb_01JFW000000000000000OFF001".parse().unwrap();

        let mut playbooks = BTreeMap::new();
        playbooks.insert(
            pb_read.clone(),
            PlaybookPermission {
                enabled: true,
                autonomy: PlaybookAutonomy::AutonomousReadSubagents,
            },
        );
        playbooks.insert(
            pb_write.clone(),
            PlaybookPermission {
                enabled: true,
                autonomy: PlaybookAutonomy::AutonomousWriteSubagents,
            },
        );
        playbooks.insert(
            pb_propose.clone(),
            PlaybookPermission {
                enabled: true,
                autonomy: PlaybookAutonomy::ProposeOnly,
            },
        );
        playbooks.insert(
            pb_off.clone(),
            PlaybookPermission {
                enabled: false,
                autonomy: PlaybookAutonomy::AutonomousWriteSubagents,
            },
        );

        let host = StubHost {
            record: record(TurnSource::EventDriven),
            playbooks: playbooks.clone(),
        };
        let run = RunRef("r1".into());
        let key = CallKey::of(&run, McpTool::SpawnSubagent, &json!({})).unwrap();

        // 1. EventDriven without playbook_id -> REFUSED (directs to propose_subagent)
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Check logs", "task": "Inspect", "capability": "read_only"}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], true);
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("propose_subagent"), "{text}");

        // 2. EventDriven with propose_only playbook -> REFUSED
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Check logs", "task": "Inspect", "capability": "read_only", "playbook_id": pb_propose}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], true);

        // 3. EventDriven with disabled playbook -> REFUSED
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Fix", "task": "Edit", "capability": "write_folders", "playbook_id": pb_off}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], true);

        // 4. EventDriven with read-only playbook asking for write_folders -> REFUSED
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Fix", "task": "Edit", "capability": "write_folders", "playbook_id": pb_read}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], true);

        // 5. EventDriven with read-only playbook asking for read_only -> ALLOWED
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Check logs", "task": "Inspect", "capability": "read_only", "playbook_id": pb_read}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], false, "{r}");

        // 6. EventDriven with write playbook asking for write_folders -> ALLOWED
        let r = dispatch(
            &host,
            &run,
            &host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Fix", "task": "Edit", "capability": "write_folders", "playbook_id": pb_write}),
            Some(key.clone()),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], false, "{r}");

        // 7. UserDriven without playbook_id -> ALLOWED even for write_folders
        let user_host = StubHost {
            record: record(TurnSource::UserDriven),
            playbooks,
        };
        let r = dispatch(
            &user_host,
            &run,
            &user_host.record,
            McpTool::SpawnSubagent,
            &json!({"label": "Fix", "task": "Edit", "capability": "write_folders"}),
            Some(key),
            16 * 1024,
        )
        .await;
        assert_eq!(r["isError"], false, "{r}");
    }
}
