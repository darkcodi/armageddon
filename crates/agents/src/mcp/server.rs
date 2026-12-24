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
use super::host::{CallKey, Data, Done, RunRecord, RunRef, ToolError, ToolHost, ToolResult};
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
pub const RELATED: &str = "Stored events that may belong together. Nothing was changed.";
pub const REVIEW: &str = "The review as it is now. Its drafts are only suggestions.";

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
    let spec = RoleSpec::of(kind, capability);
    if !spec.reads_bridges() {
        return Vec::new();
    }
    let mut tools = host.dynamic_tools();
    tools.retain(|tool| spec.serves(&tool.kind));
    tools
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
        McpTool::WithdrawQuestion => writing!(catalogue::WithdrawQuestion, withdraw_question),
        McpTool::SpawnSubagent => writing!(catalogue::SpawnSubagent, spawn_subagent),
        McpTool::ProposeSubagent => writing!(catalogue::ProposeSubagent, propose_subagent),
        McpTool::ProposeAddFolder => writing!(catalogue::ProposeAddFolder, propose_add_folder),
        McpTool::ProposeGuideline => writing!(catalogue::ProposeGuideline, propose_guideline),
        McpTool::ProposePromise => writing!(catalogue::ProposePromise, propose_promise),
        McpTool::ProposeGitPush => writing!(catalogue::ProposeGitPush, propose_git_push),
        McpTool::ProposeArchiveWorkstream => writing!(
            catalogue::ProposeArchiveWorkstream,
            propose_archive_workstream
        ),
        McpTool::ProposeRenameWorkstream => writing!(
            catalogue::ProposeRenameWorkstream,
            propose_rename_workstream
        ),
        McpTool::ProposeWorkstreamGroup => {
            writing!(catalogue::ProposeWorkstreamGroup, propose_workstream_group)
        }
        McpTool::ProposeUnlinkEvents => {
            writing!(catalogue::ProposeUnlinkEvents, propose_unlink_events)
        }
        McpTool::ProposeRouting => writing!(catalogue::ProposeRouting, propose_routing),
        McpTool::UpdateWorkstreamProposal => writing!(
            catalogue::UpdateWorkstreamProposal,
            update_workstream_proposal
        ),
        McpTool::WithdrawWorkstreamProposal => writing!(
            catalogue::WithdrawWorkstreamProposal,
            withdraw_workstream_proposal
        ),
        McpTool::MergeWorkstreamProposals => writing!(
            catalogue::MergeWorkstreamProposals,
            merge_workstream_proposals
        ),
        McpTool::FindRelatedEvents => writing!(catalogue::FindRelatedEvents, find_related_events),
        McpTool::FindRelated => reading!(catalogue::FindRelated, find_related, RELATED),
        McpTool::ReviewGet => reading!(catalogue::ReviewGet, review_get, REVIEW),
        McpTool::ReviewEdit => writing!(catalogue::ReviewEdit, review_edit),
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
        RELATED,
        REVIEW,
        DATA_NOTE,
        PERSON_NOTE,
    ];
    v.extend(
        [
            W::NoteAdded,
            W::Pinned,
            W::ProposalSaved,
            W::ActionSending,
            W::ActionCountdown,
            W::ProposalOutdated,
            W::ProposalRevised,
            W::ProposalWithdrawn,
            W::Asked,
            W::AnswerCame,
            W::QuestionWithdrawn,
            W::RequestSent,
            W::SubagentSpawned,
            W::SubagentProposed,
            W::FolderProposed,
            W::GuidelineProposed,
            W::PromiseProposed,
            W::GitPushProposed,
            W::WorkstreamArchiveProposed,
            W::WorkstreamRenameProposed,
            W::WorkstreamGroupProposed,
            W::WorkstreamUnlinkEventsProposed,
            W::RoutingProposed,
            W::WorkstreamProposalUpdated,
            W::WorkstreamProposalsMerged,
            W::SearchStarted,
            W::ReviewEdited,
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
    use crate::mcp::host::TurnSource;

    struct StubHost {
        record: RunRecord,
    }

    impl ToolHost for StubHost {
        fn run(&self, _run: &RunRef) -> crate::runtime::BoxFuture<'_, Option<RunRecord>> {
            let r = self.record.clone();
            Box::pin(async move { Some(r) })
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
    async fn spawn_subagent_succeeds_on_event_and_user_driven_turns() {
        let run = RunRef("r1".into());
        let key = CallKey::of(&run, McpTool::SpawnSubagent, &json!({})).unwrap();

        for source in [TurnSource::EventDriven, TurnSource::UserDriven] {
            let host = StubHost {
                record: record(source),
            };
            for cap in ["read_only", "write_folders"] {
                let r = dispatch(
                    &host,
                    &run,
                    &host.record,
                    McpTool::SpawnSubagent,
                    &json!({"label": "Check logs", "task": "Inspect", "capability": cap}),
                    Some(key.clone()),
                    16 * 1024,
                )
                .await;
                assert_eq!(r["isError"], false, "{source:?} {cap}: {r}");
            }
        }
    }
}
