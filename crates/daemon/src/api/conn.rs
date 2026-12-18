//! One client's connection (plan §3.3).
//!
//! - **Reading:** a line at a time, at most [`MAX_LINE`] bytes; a longer one closes the
//!   connection. After every line, and when the connection ends, the bytes it was read into
//!   are zeroed: `bridges.register`, `update` and `settings_put` lines carry secrets, and
//!   wiping all of them leaves nothing to decide.
//! - **Writing:** one writer task owns the socket's write half. Answers and pushes reach it
//!   through one bounded queue, so a client that doesn't read holds back its own answers and
//!   pushes, never the daemon. The writer and the forwarders are the connection's: they end
//!   with it.
//! - **Stop:** the stop is raced with all of a line's handling, not only its read, so a client
//!   that sends and never reads (its calls' slots full, its queue full) can't hold it. The
//!   server then ends the connection after the calls' grace.
//! - **Hello first:** anything else before it is `hello_required`.
//! - **Capabilities** were granted at accept, from the peer check: a method without its own is
//!   `forbidden`, naming it.
//! - **Calls run concurrently,** each a task, at most `calls` in flight; past that the reader
//!   waits. EOF can mean the client has only finished writing. Complete calls still
//!   answer by id. A failed writer can cancel a read-only palette scan.
//! - **`subscribe` and `unsubscribe`** run in order, in the reader. Subscribing again replaces
//!   the subscription, with a fresh snapshot.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_proto::local_api::bridges::{LOG_PAGE, LogPage};
use armageddon_proto::local_api::wire::{LineError, encode_line};
use armageddon_proto::local_api::{
    API_VERSION, ApiError, ApiErrorCode, Capability, ClientKind, DecideRefused, Empty, HelloResult,
    Lagged, LogLine, Method, Params, Push, PushData, Request, Response, Snapshot, Subscribed,
    Topic,
};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use zeroize::Zeroize as _;

use super::peer::{Peer, Verdict};
use super::permissions::PermissionView;
use super::topics::{Line, TOPIC_CAPACITY, Which};
use super::{Calls, Ctx, methods};
use crate::agents::handovers::App;

/// How many lines may wait for the writer.
const OUT_QUEUE: usize = 32;
/// The read buffer.
const CHUNK: usize = 64 * 1024;

/// A task that is aborted when this is dropped: a connection's writer and forwarders end with
/// it.
struct Owned(JoinHandle<()>);

impl Drop for Owned {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Concurrent local API connections allowed at once.
pub const DEFAULT_MAX_CONNECTIONS: usize = 128;
/// How long a half-closed connection gets to drain pending replies before closing.
pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

/// What a connection may do and hold.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The longest line read or written.
    pub max_line: usize,
    /// Calls in flight at once.
    pub calls: usize,
    /// Pushes a subscriber may be behind.
    pub topic_capacity: usize,
    /// Concurrent connections the local API server accepts at once.
    pub max_connections: usize,
    /// How long a half-closed connection gets to flush its remaining replies.
    pub drain_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_line: armageddon_proto::local_api::MAX_LINE,
            calls: 16,
            topic_capacity: TOPIC_CAPACITY,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
        }
    }
}

type Out = mpsc::Sender<Arc<[u8]>>;

pub async fn serve(
    stream: UnixStream,
    peer: Peer,
    ctx: Arc<Ctx>,
    calls: Arc<Calls>,
    limits: Limits,
    mut stop: watch::Receiver<bool>,
) {
    let (read, write) = stream.into_split();
    let (out, lines) = mpsc::channel(OUT_QUEUE);
    // The writer ends once every sender is gone (the reader's, its forwarders' and its calls'),
    // or with this connection.
    let mut writer = Owned(tokio::spawn(write_lines(write, lines)));
    let mut conn = Conn {
        verdict: peer.verdict,
        pid: peer.pid,
        app: None,
        stop: stop.clone(),
        ctx,
        calls,
        limits,
        out,
        hello: None,
        subscriptions: HashMap::new(),
        in_flight: Arc::new(Semaphore::new(limits.calls.max(1))),
    };
    let failed = conn.out.clone();
    let mut reader = LineReader::new(read, limits.max_line);
    loop {
        let read = tokio::select! {
            biased;
            _ = stop.wait_for(|s| *s) => break,
            _ = failed.closed() => break,
            read = reader.next() => read,
        };
        match read {
            Ok(true) => {}
            Ok(false) => break,
            Err(LineError::TooLong) => {
                tracing::warn!("a client sent a line over the limit; its connection is closed");
                break;
            }
            Err(LineError::Io(_)) => break,
        }
        let line = reader.take();
        let stopped = tokio::select! {
            biased;
            _ = stop.wait_for(|s| *s) => true,
            _ = failed.closed() => true,
            () = conn.line(&line) => false,
        };
        // Wiped.
        drop(line);
        if stopped {
            break;
        }
    }
    drop(reader);
    // Its forwarders end, and its own sender goes; the writer sends what its calls answer, then
    // ends. At stop, the server ends this after the calls' grace.
    drop(failed);
    let app = conn.app.take();
    drop(conn);
    // A half-close still receives its answers. A peer that stops reading
    // altogether must not hold the connection or writer task indefinitely.
    let _ = tokio::time::timeout(limits.drain_timeout, &mut writer.0).await;
    drop(app);
}

struct Conn {
    pid: i32,
    stop: watch::Receiver<bool>,
    app: Option<Arc<App>>,
    verdict: Verdict,
    ctx: Arc<Ctx>,
    calls: Arc<Calls>,
    limits: Limits,
    out: Out,
    /// Whether the latest accepted hello was from the authenticated app.
    /// This is independent of whether the agent host is running.
    hello: Option<bool>,
    subscriptions: HashMap<Topic, Owned>,
    in_flight: Arc<Semaphore>,
}

/// Just a request's id, to answer a line that isn't a request.
#[derive(Deserialize)]
struct IdOnly {
    #[serde(default)]
    id: u64,
}

fn authorize(method: Method, granted: &[Capability]) -> Result<(), ApiError> {
    let needed = method.capability();
    if granted.contains(&needed) {
        Ok(())
    } else {
        Err(ApiError::forbidden(method, needed))
    }
}

impl Conn {
    fn capabilities(&self) -> Vec<Capability> {
        let mut caps = vec![Capability::Read, Capability::Operate];
        if self.verdict == Verdict::App {
            caps.push(Capability::Decide);
        }
        caps
    }

    /// Handles one line.
    async fn line(&mut self, line: &[u8]) {
        let request: Request = match serde_json::from_slice(line) {
            Ok(request) => request,
            Err(e) => {
                let id = serde_json::from_slice::<IdOnly>(line).map_or(0, |i| i.id);
                // A bad id can itself contain private text. The envelope
                // failed before the settings parameter checks could run.
                #[derive(Deserialize)]
                struct MethodOnly {
                    method: String,
                }
                let message = match serde_json::from_slice::<MethodOnly>(line)
                    .ok()
                    .and_then(|m| Method::parse(&m.method))
                {
                    Some(Method::AgentsIncidentSettings | Method::AgentsApplyIncidentSettings) => {
                        "Check the investigation request.".into()
                    }
                    Some(
                        Method::BridgesRegister
                        | Method::BridgesUpdate
                        | Method::BridgesEditConnection
                        | Method::BridgesSettingsPut
                        | Method::AgentsSettingsPut,
                    ) => "Check the request parameters.".into(),
                    _ => format!("not a request: {e}"),
                };
                let error = ApiError::invalid_params(None, message);
                self.answer(Response::error(id, error)).await;
                return;
            }
        };
        let id = request.id;
        if request.method == Method::Hello.as_str() {
            let answer = self.hello(&request);
            self.answer(answer).await;
            return;
        }
        if self.hello.is_none() {
            self.answer(Response::error(id, ApiError::hello_required()))
                .await;
            return;
        }
        // The method, then the caller, and only then the params (`super::methods`).
        let Some(method) = Method::parse(&request.method)
            .filter(|method| super::methods::serves(*method, self.ctx.dev))
        else {
            // The name is the client's own text: a known one alone goes to the log.
            match Method::parse(&request.method) {
                Some(method) => tracing::info!(method = method.as_str(), "refused: not served"),
                None => tracing::info!("refused: unknown method"),
            }
            let error = ApiError::unknown_method(&request.method);
            self.answer(Response::error(id, error)).await;
            return;
        };
        if let Err(error) = authorize(method, &self.capabilities()) {
            tracing::info!(method = method.as_str(), "refused: forbidden");
            self.answer(Response::error(id, error)).await;
            return;
        }
        let params = match Params::parse(&request) {
            Ok(params) => params,
            Err(mut error) => {
                // A serde diagnostic can quote rejected credential input.
                match method {
                    Method::BridgesEditConnection => {
                        error.message = "Check the connection details.".into();
                    }
                    Method::BridgesRegister
                    | Method::BridgesUpdate
                    | Method::BridgesSettingsPut
                    | Method::AgentsSettingsPut => {
                        error.message = "Check the request parameters.".into();
                    }
                    Method::ProposalsPreviewDeferSuggestions
                    | Method::ProposalsDeferSuggestions
                    | Method::ProposalsSuggestionDeferral
                    | Method::ProposalsUndoDefer => {
                        error.message = "Check the suggestion deferral parameters.".into();
                    }
                    _ => {}
                }
                self.answer(Response::error(id, error)).await;
                return;
            }
        };
        if !super::agents::incident::unambiguous(line, &request, &params) {
            let error = ApiError::invalid_params(None, "Check the investigation settings.");
            self.answer(Response::error(id, error)).await;
            return;
        }
        drop(request);
        match params {
            Params::Subscribe(p) => {
                let answer = self.subscribe(id, p.topic).await;
                if let Some(answer) = answer {
                    self.answer(answer).await;
                }
            }
            Params::Unsubscribe(p) => {
                // Dropped: aborted.
                self.subscriptions.remove(&p.topic);
                self.answer(ok(id, &Empty {})).await;
            }
            params => self.call(id, params).await,
        }
    }

    fn hello(&mut self, request: &Request) -> Response {
        let hello = match Params::parse(request) {
            Ok(Params::Hello(hello)) => hello,
            Ok(_) => return Response::error(request.id, ApiError::hello_required()),
            Err(error) => return Response::error(request.id, error),
        };
        if let Err(error) = hello.check() {
            return Response::error(request.id, error);
        }
        tracing::info!(
            client = hello.client.as_str(),
            version = hello.client_version.as_str(),
            "a client said hello"
        );
        self.hello = Some(self.verdict == Verdict::App && hello.client == ClientKind::App);
        if self.app.is_none()
            && self.verdict == Verdict::App
            && hello.client == ClientKind::App
            && let Ok(pid) = u32::try_from(self.pid)
            && pid >= 2
            && let Some(commands) = &self.ctx.agents
        {
            self.app = Some(commands.handovers.connect(
                pid,
                commands.host.clone(),
                &self.calls,
                self.stop.clone(),
            ));
        }
        let decide_refused = match (hello.client, self.verdict) {
            (ClientKind::App, Verdict::BinaryChanged) => Some(DecideRefused::BinaryChanged),
            (ClientKind::App, Verdict::NotTheApp) => Some(DecideRefused::NotTheApp),
            _ => None,
        };
        ok(
            request.id,
            &HelloResult {
                daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
                api_version: API_VERSION,
                capabilities: self.capabilities(),
                decide_refused,
            },
        )
    }

    /// Runs a call as a task of its own, once one of the connection's slots is free.
    async fn call(&mut self, id: u64, params: Params) {
        let Ok(permit) = self.in_flight.clone().acquire_owned().await else {
            return;
        };
        let ctx = self.ctx.clone();
        let out = self.out.clone();
        let max_line = self.limits.max_line;
        let readers = self.calls.readers.clone();
        let peer = self.verdict;
        let caller = super::agents::Caller::prepare(self.app.as_ref(), &params, id, max_line);
        // Capture identity and wall time at dispatch. A later hello, disconnect,
        // or a slower earlier call must not change the morning's boundary.
        let action = (self.hello == Some(true)
            // Reading private settings needs Decide but is passive.
            && !matches!(params.method(), Method::AgentsReviewProjects | Method::AgentsIncidentSettings)
            && matches!(
                params.method().capability(),
                Capability::Operate | Capability::Decide
            ))
        .then(|| ctx.timer.now());
        self.calls.spawn(async move {
            let _permit = permit;
            let method = params.method();
            let started = Instant::now();
            let result = match (params, caller) {
                (_, Err(e)) => Err(e),
                (Params::Search(query), Ok(_)) => {
                    let path = ctx.info.data_dir.join("armageddon.db");
                    tokio::select! {
                        biased;
                        _ = out.closed() => return,
                        result = readers.query(path, id, query, max_line) => result,
                    }
                }
                (params, Ok(caller)) => {
                    methods::call(&ctx, params, caller, peer)
                        .await
                        .map(|value| {
                            encode(
                                &Response {
                                    id,
                                    outcome: Ok(value),
                                },
                                max_line,
                            )
                        })
                }
            };
            // Some params are checked inside the method. A valid call still
            // counts if it found a conflict or the item had already gone.
            if let Some(at) = action
                && result.as_ref().err().is_none_or(|e| {
                    !matches!(
                        e.code,
                        ApiErrorCode::InvalidParams | ApiErrorCode::Forbidden
                    )
                })
                && let Err(e) = ctx.store.call(move |s| s.record_app_action(at)).await
            {
                // Never turn an executed action into a retry.
                tracing::error!(error=%e, "couldn't record the app action");
            }
            let code = result.as_ref().err().map(|e| e.code.to_string());
            tracing::info!(
                method = method.as_str(),
                error = code.as_deref().unwrap_or("-"),
                took_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "call"
            );
            let line = result.unwrap_or_else(|error| encode(&Response::error(id, error), max_line));
            // A client that has gone gets no answer: the call has done its work.
            let _ = out.send(line).await;
        });
    }

    async fn subscribe(&mut self, id: u64, topic: Topic) -> Option<Response> {
        // The old one, dropped, is aborted.
        self.subscriptions.remove(&topic);
        let ctx = self.ctx.clone();
        let (subscribed, forwarder): (Subscribed, Forwarder) = match &topic {
            Topic::Bridges
            | Topic::Coverage
            | Topic::Inbox
            | Topic::Briefings
            | Topic::Workstreams
            | Topic::Notifications
            | Topic::Agents
            | Topic::Agent(_)
            | Topic::Activity
            | Topic::Pins => {
                let which = match Which::of(&topic) {
                    Some(which) => which,
                    None => return Some(Response::error(id, internal("not the task's topic"))),
                };
                let subscription = match ctx.topics.subscribe(which).await {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => return Some(Response::error(id, e)),
                    Err(e) => {
                        return Some(Response::error(
                            id,
                            ApiError::new(ApiErrorCode::Unavailable, e.to_string()),
                        ));
                    }
                };
                let hub = subscription.hub;
                let lease = subscription.lease;
                let last = subscription.seq;
                let snapshot = subscription.snapshot.for_peer(self.verdict);
                let subscribed = match Subscribed::new(last, &snapshot) {
                    Ok(s) => s,
                    Err(e) => return Some(Response::error(id, internal(e.to_string()))),
                };
                (
                    subscribed,
                    Forwarder::Topic {
                        peer: self.verdict,
                        lines: subscription.lines,
                        last,
                        seq: Box::new(move || {
                            let _keep = &lease;
                            hub.seq()
                        }),
                    },
                )
            }
            Topic::BridgeLog(bridge) => {
                if ctx.registry.get(bridge).is_none() {
                    return Some(Response::error(
                        id,
                        ApiError::new(ApiErrorCode::NotFound, format!("no bridge {bridge}")),
                    ));
                }
                let page = usize::try_from(LOG_PAGE).unwrap_or(usize::MAX);
                let log = ctx
                    .supervisor
                    .subscribe_log(bridge, page, self.limits.topic_capacity);
                let snapshot = Snapshot::BridgeLog(
                    bridge.clone(),
                    LogPage {
                        lines: log.lines,
                        more: log.more,
                    },
                );
                let subscribed = match Subscribed::new(log.seq, &snapshot) {
                    Ok(s) => s,
                    Err(e) => return Some(Response::error(id, internal(e.to_string()))),
                };
                let supervisor = ctx.supervisor.clone();
                let of = bridge.clone();
                (
                    subscribed,
                    Forwarder::Log {
                        bridge: bridge.clone(),
                        lines: log.lines_after,
                        last: log.seq,
                        seq: Box::new(move || supervisor.log_seq(&of)),
                    },
                )
            }
        };
        // The answer goes into the queue before the first push can.
        let answer = encode(&ok(id, &subscribed), self.limits.max_line);
        if self.out.send(answer).await.is_err() {
            return None;
        }
        let out = self.out.clone();
        let max_line = self.limits.max_line;
        self.subscriptions.insert(
            topic.clone(),
            Owned(tokio::spawn(forwarder.run(topic, out, max_line))),
        );
        None
    }

    async fn answer(&self, response: Response) {
        let _ = self.out.send(encode(&response, self.limits.max_line)).await;
    }
}

/// Moves a subscription's pushes into the connection's queue, until the subscriber falls more
/// than the topic's capacity behind, or the topic is reset (its set changed in a way its pushes
/// can't say): then it is told `lagged`, with how many pushes it missed (the topic's `seq`
/// minus the last it was sent), and the subscription ends.
enum Forwarder {
    Topic {
        peer: Verdict,
        lines: broadcast::Receiver<Line>,
        last: u64,
        seq: Box<dyn Fn() -> u64 + Send>,
    },
    Log {
        bridge: armageddon_proto::BridgeId,
        lines: broadcast::Receiver<LogLine>,
        last: u64,
        seq: Box<dyn Fn() -> u64 + Send>,
    },
}

impl Forwarder {
    async fn run(self, topic: Topic, out: Out, max_line: usize) {
        let (last, seq) = match self {
            Self::Topic {
                peer,
                mut lines,
                mut last,
                seq,
            } => loop {
                match lines.recv().await {
                    Ok(line) if line.reset => break (last, seq),
                    Ok(line) => {
                        if line.seq <= last {
                            continue;
                        }
                        last = line.seq;
                        if out.send(line.for_peer(peer)).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => break (last, seq),
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            },
            Self::Log {
                bridge,
                mut lines,
                mut last,
                seq,
            } => loop {
                match lines.recv().await {
                    Ok(line) => {
                        if line.seq() <= last {
                            continue;
                        }
                        last = line.seq();
                        let push = Push::new(last, &PushData::BridgeLog(bridge.clone(), line));
                        let bytes = match push {
                            Ok(push) => encode(&push, max_line),
                            Err(_) => continue,
                        };
                        if out.send(bytes).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => break (last, seq),
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            },
        };
        let missed = seq().saturating_sub(last);
        tracing::info!(topic = %topic, missed, "a subscriber fell behind: lagged");
        let _ = out.send(encode(&Lagged { topic, missed }, max_line)).await;
    }
}

fn ok<T: serde::Serialize>(id: u64, result: &T) -> Response {
    Response::ok(id, result).unwrap_or_else(|e| Response::error(id, internal(e.to_string())))
}

fn internal(message: impl Into<String>) -> ApiError {
    ApiError::new(ApiErrorCode::Internal, message)
}

/// A line to send. One over the limit is never sent (the client would close on it): an answer
/// says `internal` in its place.
fn encode<T: serde::Serialize>(value: &T, max_line: usize) -> Arc<[u8]> {
    match armageddon_proto::local_api::wire::encode_line_capped(value, max_line) {
        Ok(line) => line.into(),
        Err(e) => {
            tracing::error!(error = %e, "an answer over the line limit");
            let id = serde_json::to_value(value)
                .ok()
                .and_then(|v| v.get("id").and_then(serde_json::Value::as_u64))
                .unwrap_or(0);
            let fallback = Response::error(id, internal("the answer is over the line limit"));
            encode_line(&fallback).map_or_else(|_| Arc::from(&b"\n"[..]), Into::into)
        }
    }
}

async fn write_lines(mut write: OwnedWriteHalf, mut lines: mpsc::Receiver<Arc<[u8]>>) {
    while let Some(line) = lines.recv().await {
        if write.write_all(&line).await.is_err() {
            return;
        }
    }
    let _ = write.shutdown().await;
}

/// Lines read from a stream into buffers this owns, so the bytes of a line that carried secrets
/// can be zeroed ([`LineReader::wipe`]).
struct LineReader<R> {
    read: R,
    chunk: Box<[u8]>,
    start: usize,
    end: usize,
    /// How far reads have filled the chunk since the last wipe: past `end`, older bytes stay.
    high: usize,
    line: Vec<u8>,
    cap: usize,
}

impl<R> Drop for LineReader<R> {
    fn drop(&mut self) {
        self.wipe_all();
    }
}

/// A line read: every line is wiped from the reader's buffers when this is dropped, since any
/// may carry secrets (`bridges.register`, `update` and `settings_put` do), and wiping all of
/// them leaves nothing to decide.
struct Taken<'a, R>(&'a mut LineReader<R>);

impl<R> std::ops::Deref for Taken<'_, R> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0.line
    }
}

impl<R> Drop for Taken<'_, R> {
    fn drop(&mut self) {
        self.0.wipe();
        self.0.shrink();
    }
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    fn new(read: R, cap: usize) -> Self {
        Self {
            read,
            chunk: vec![0; CHUNK].into_boxed_slice(),
            start: 0,
            end: 0,
            high: 0,
            line: Vec::new(),
            cap,
        }
    }

    /// Reads the next line, without its newline: `false` at the end of the stream. A line over
    /// the cap is [`LineError::TooLong`] as soon as its cap + 1st byte arrives.
    async fn next(&mut self) -> Result<bool, LineError> {
        self.line.clear();
        loop {
            let pending = self.chunk.get(self.start..self.end).unwrap_or_default();
            if !pending.is_empty() {
                let (take, newline) = match pending.iter().position(|&b| b == b'\n') {
                    Some(at) => (at, true),
                    None => (pending.len(), false),
                };
                if self.line.len().saturating_add(take) > self.cap {
                    return Err(LineError::TooLong);
                }
                let bytes = pending.get(..take).unwrap_or_default();
                drop(grow_wiped(&mut self.line, bytes.len()));
                self.line.extend_from_slice(bytes);
                self.start += take + usize::from(newline);
                if newline {
                    return Ok(true);
                }
            }
            let n = self.read.read(&mut self.chunk).await?;
            self.start = 0;
            self.end = n;
            self.high = self.high.max(n);
            if n == 0 {
                return if self.line.is_empty() {
                    Ok(false)
                } else {
                    Err(LineError::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the stream ended in the middle of a line",
                    )))
                };
            }
        }
    }
}

/// Makes room for `more` bytes in `line` without leaving a copy behind: a `Vec` that grows
/// frees its old buffer as it was, so this moves the bytes to a bigger one itself and gives
/// back the old, zeroed, to be dropped.
fn grow_wiped(line: &mut Vec<u8>, more: usize) -> Vec<u8> {
    let needed = line.len().saturating_add(more);
    if needed <= line.capacity() {
        return Vec::new();
    }
    let mut bigger = Vec::with_capacity(needed.max(line.capacity().saturating_mul(2)));
    bigger.extend_from_slice(line);
    line.as_mut_slice().zeroize();
    std::mem::replace(line, bigger)
}

impl<R> LineReader<R> {
    /// The line read last, wiped from the buffers when what this gives is dropped.
    fn take(&mut self) -> Taken<'_, R> {
        Taken(self)
    }

    /// Zeroes the last line and every byte of the read buffer but those not read yet: what
    /// came before them, and what older reads left past them.
    fn wipe(&mut self) {
        self.line.as_mut_slice().zeroize();
        let (start, end, high) = (self.start, self.end, self.high);
        if let Some(read) = self.chunk.get_mut(..start) {
            read.zeroize();
        }
        if let Some(stale) = self.chunk.get_mut(end..high) {
            stale.zeroize();
        }
        self.high = end;
    }

    /// Zeroes everything it holds.
    fn wipe_all(&mut self) {
        self.line.as_mut_slice().zeroize();
        self.chunk.zeroize();
    }

    /// Gives back what a long line took.
    fn shrink(&mut self) {
        if self.line.capacity() > CHUNK {
            self.line.clear();
            self.line.shrink_to(CHUNK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_grant_can_search_and_inspect_but_cannot_create_a_workstream() {
        let read = &[Capability::Read];
        assert!(authorize(Method::Search, read).is_ok());
        assert!(authorize(Method::WorkstreamsGet, read).is_ok());
        let denied = authorize(Method::WorkstreamsCreate, read).unwrap_err();
        assert_eq!(denied.code, ApiErrorCode::Forbidden);
        assert_eq!(denied.details.capability, Some(Capability::Operate));
    }

    #[test]
    fn a_read_grant_can_review_suggestions_and_receipts_but_cannot_defer_or_undo() {
        let read = &[Capability::Read];
        assert!(authorize(Method::ProposalsPreviewDeferSuggestions, read).is_ok());
        assert!(authorize(Method::ProposalsSuggestionDeferral, read).is_ok());
        for method in [
            Method::ProposalsDeferSuggestions,
            Method::ProposalsUndoDefer,
        ] {
            let denied = authorize(method, read).unwrap_err();
            assert_eq!(denied.code, ApiErrorCode::Forbidden);
            assert_eq!(denied.details.capability, Some(Capability::Operate));
        }
    }

    fn holds(bytes: &[u8], what: &[u8]) -> bool {
        bytes.windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn a_line_that_grows_leaves_no_copy_in_its_old_buffer() {
        let mut line = Vec::with_capacity(8);
        line.extend_from_slice(b"secret!!");
        let old = grow_wiped(&mut line, 1);
        assert_eq!(line, b"secret!!");
        assert!(line.capacity() >= 16);
        assert_eq!(old, [0; 8], "the old buffer, zeroed before it is freed");
        assert!(
            grow_wiped(&mut line, 1).is_empty(),
            "room enough: nothing moves"
        );
    }

    #[tokio::test]
    async fn every_line_is_wiped_once_its_handling_is_done_and_all_at_the_end() {
        let input = b"{\"method\":\"bridges.register\",\"value\":\"hunter2\"}\nnext\n".to_vec();
        let mut reader = LineReader::new(&input[..], 1 << 20);
        assert!(reader.next().await.unwrap());
        {
            let line = reader.take();
            assert!(holds(&line, b"hunter2"));
        }
        assert!(!holds(&reader.line, b"hunter2"));
        assert!(!holds(&reader.chunk, b"hunter2"));
        assert!(holds(&reader.chunk, b"next"), "the next line is kept");
        reader.wipe_all();
        assert!(reader.chunk.iter().all(|&b| b == 0));
    }

    #[tokio::test]
    async fn a_wipe_leaves_none_of_a_line_and_keeps_the_next() {
        // A line over two chunks: the last read leaves the one before's bytes past its end.
        let mut input = b"secret-".repeat(20_000);
        input.extend_from_slice(b"\nnext\n");
        let mut reader = LineReader::new(&input[..], 1 << 20);
        assert!(reader.next().await.unwrap());
        assert!(
            holds(&reader.chunk, b"secret-"),
            "the test reads over two chunks"
        );
        reader.wipe();
        assert!(!holds(&reader.line, b"secret"));
        assert!(!holds(&reader.chunk, b"secret"));
        assert!(reader.next().await.unwrap());
        assert_eq!(&*reader.take(), b"next");
        reader.wipe();
        assert!(reader.chunk.iter().all(|&b| b == 0));
    }
}
