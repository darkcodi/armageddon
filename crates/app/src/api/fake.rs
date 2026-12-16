//! A fake daemon on a Unix socket, answering from the local API's examples in
//! `fixtures/local_api/`, for the client's tests and for pictures (`examples/fake_daemon.rs`).
//! It isn't the daemon: it checks nothing, keeps no state, and each test steers it.
//!
//! Each request gets its method's example answer, its id rewritten; `subscribe` gets its topic's
//! example snapshot (a log topic with no example gets an empty page at seq 0). Everything
//! received is kept, in order, for the test to read. The test sends pushes and anything else
//! itself, on the open connection.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufReader, Write as _};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use armageddon_proto::local_api::topics::Subscribe;
use armageddon_proto::local_api::wire::{
    MAX_LINE, Request, Response, encode_line, read_line_capped,
};
use armageddon_proto::local_api::{Params, Subscribed, Topic};
use serde_json::Value;

/// The examples: each method's answer, and each topic's snapshot and pushes.
#[derive(Clone, Debug, Default)]
pub struct Goldens {
    answers: HashMap<String, Response>,
    snapshots: HashMap<String, Subscribed>,
    pushes: HashMap<String, Vec<Value>>,
}

impl Goldens {
    /// The repository's `fixtures/local_api/`.
    pub fn dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api")
    }

    pub fn load(dir: &Path) -> io::Result<Self> {
        let read = |path: PathBuf| -> io::Result<Value> {
            serde_json::from_slice(&fs::read(&path)?)
                .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
        };
        let mut goldens = Goldens::default();
        for entry in fs::read_dir(dir.join("methods"))? {
            let file = read(entry?.path())?;
            let method = file["request"]["method"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let answer =
                serde_json::from_value(file["response"].clone()).map_err(io::Error::other)?;
            goldens.answers.insert(method, answer);
        }
        for entry in fs::read_dir(dir.join("topics"))? {
            let file = read(entry?.path())?;
            let Some(result) = file["response"].get("result") else {
                continue;
            };
            let subscribed: Subscribed =
                serde_json::from_value(result.clone()).map_err(io::Error::other)?;
            let topic = subscribed.topic.to_string();
            let pushes = file["pushes"].as_array().cloned().unwrap_or_default();
            goldens.pushes.insert(topic.clone(), pushes);
            goldens.snapshots.insert(topic, subscribed);
        }
        Ok(goldens)
    }

    /// The repository's examples.
    pub fn repo() -> io::Result<Self> {
        Self::load(&Self::dir())
    }

    /// Topic `topic`'s example pushes, as lines.
    pub fn pushes(&self, topic: &str) -> Vec<Vec<u8>> {
        self.pushes
            .get(topic)
            .into_iter()
            .flatten()
            .filter_map(|push| encode_line(push).ok())
            .collect()
    }

    /// Topic `topic`'s example `subscribe` answer.
    pub fn snapshot(&self, topic: &str) -> Option<&Subscribed> {
        self.snapshots.get(topic)
    }

    fn answer(&self, request: &Request) -> Response {
        let mut answer = match Params::parse(request) {
            Ok(Params::Subscribe(Subscribe { topic })) => {
                let subscribed = self
                    .snapshots
                    .get(&topic.to_string())
                    .cloned()
                    .unwrap_or_else(|| empty(&topic));
                Response::ok(0, &subscribed).unwrap_or_else(|e| internal(e.to_string()))
            }
            Ok(_) => self
                .answers
                .get(&request.method)
                .cloned()
                .unwrap_or_else(|| internal(format!("no example for {}", request.method))),
            Err(error) => Response::error(0, error),
        };
        answer.id = request.id;
        answer
    }
}

fn empty(topic: &Topic) -> Subscribed {
    Subscribed {
        topic: topic.clone(),
        seq: 0,
        snapshot: match topic {
            Topic::BridgeLog(_) => serde_json::json!({"lines": [], "more": false}),
            Topic::Inbox => serde_json::json!({
                "needs_you": 0,
                "counts": {"deferred": 0, "hidden": 0, "decided_today": 0},
                "watching": {"bridges": 0}
            }),
            Topic::Workstreams => serde_json::json!({"workstreams": []}),
            _ => serde_json::json!([]),
        },
    }
}

fn internal(message: String) -> Response {
    use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode};
    Response::error(0, ApiError::new(ApiErrorCode::Internal, message))
}

#[derive(Default)]
struct State {
    received: Vec<Request>,
    /// Requests read and not yet in `received`: being answered.
    answering: usize,
    /// How long each request waits between its answer and `received`, to show that a test
    /// reading `received` doesn't race the fake.
    #[cfg(test)]
    record_late: Duration,
    /// The open connection's writing half.
    conn: Option<UnixStream>,
    connections: usize,
    /// Hello's answer, when a test sets one; else the example.
    hello: Option<Response>,
    /// Requests left unanswered (a slow daemon), by method.
    silent: Vec<String>,
    /// Answers a test sets in place of the examples, by method.
    answers: HashMap<String, Response>,
    /// Answers worked out from each request, by method, before the rest.
    handlers: HashMap<String, Handler>,
}

/// Works out the answer to a request, and lines to push after it; `None` leaves the request to
/// the other answers.
pub type Handler = Arc<dyn Fn(&Request) -> Option<(Response, Vec<Vec<u8>>)> + Send + Sync>;

struct Shared {
    goldens: Goldens,
    state: Mutex<State>,
    /// Held for each whole line written, so the test's lines and the answers never interleave.
    writing: Mutex<()>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The fake daemon, listening at its path until dropped.
pub struct FakeDaemon {
    path: PathBuf,
    shared: Arc<Shared>,
    accept: Option<thread::JoinHandle<()>>,
}

/// How long a test waits for the fake to see something.
pub const PATIENCE: Duration = Duration::from_secs(10);

impl FakeDaemon {
    /// Listens at `path` (its folder must exist) with the repository's examples.
    pub fn serve(path: &Path) -> io::Result<Self> {
        Self::serve_with(path, Goldens::repo()?)
    }

    pub fn serve_with(path: &Path, goldens: Goldens) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        let shared = Arc::new(Shared {
            goldens,
            state: Mutex::default(),
            writing: Mutex::default(),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let accepting = shared.clone();
        let accept = thread::Builder::new()
            .name("fake-daemon".into())
            .spawn(move || accept_loop(listener, accepting))?;
        Ok(Self {
            path: path.to_owned(),
            shared,
            accept: Some(accept),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn goldens(&self) -> &Goldens {
        &self.shared.goldens
    }

    /// Everything received, in order. A request is kept once answered (see `serve`), so this
    /// first waits, for up to [`PATIENCE`], until no request is still being answered: a test
    /// that has an answer finds its request here.
    pub fn received(&self) -> Vec<Request> {
        let deadline = Instant::now() + PATIENCE;
        let mut state = self.shared.state();
        while state.answering > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.received.clone()
    }

    /// How many connections it has accepted.
    pub fn connections(&self) -> usize {
        self.shared.state().connections
    }

    /// Waits until `until` holds of what was received, for up to [`PATIENCE`].
    pub fn wait(&self, until: impl Fn(&[Request]) -> bool) -> bool {
        let deadline = Instant::now() + PATIENCE;
        let mut state = self.shared.state();
        loop {
            if until(&state.received) {
                return true;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits until `n` requests of `method` have come.
    pub fn wait_for(&self, method: &str, n: usize) -> bool {
        self.wait(|received| received.iter().filter(|r| r.method == method).count() >= n)
    }

    /// Answers hello with `answer` (its id is rewritten) from now on.
    pub fn set_hello(&self, answer: Response) {
        self.shared.state().hello = Some(answer);
    }

    /// Answers requests of `method` with `answer` (its id is rewritten) from now on, and no
    /// longer leaves them unanswered.
    pub fn answer_with(&self, method: &str, answer: Response) {
        let mut state = self.shared.state();
        state.silent.retain(|m| m != method);
        state.answers.insert(method.to_owned(), answer);
    }

    /// Answers requests of `method` with what `handler` works out from each, and pushes the
    /// lines it gives after the answer; one it gives `None` for is answered as before.
    pub fn handle(
        &self,
        method: &str,
        handler: impl Fn(&Request) -> Option<(Response, Vec<Vec<u8>>)> + Send + Sync + 'static,
    ) {
        let handler: Handler = Arc::new(handler);
        self.shared
            .state()
            .handlers
            .insert(method.to_owned(), handler);
    }

    /// Leaves requests of `method` unanswered from now on.
    pub fn silence(&self, method: &str) {
        self.shared.state().silent.push(method.to_owned());
    }

    /// Answers requests of `method` again, as before [`FakeDaemon::silence`]: a hung daemon,
    /// resumed.
    pub fn speak(&self, method: &str) {
        self.shared.state().silent.retain(|m| m != method);
    }

    /// Writes `line` as it is on the open connection.
    pub fn send(&self, line: &[u8]) -> io::Result<()> {
        let conn = self
            .shared
            .state()
            .conn
            .as_ref()
            .map(UnixStream::try_clone)
            .transpose()?;
        let _whole = self
            .shared
            .writing
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match conn {
            Some(mut conn) => conn.write_all(line),
            None => Err(io::Error::other("no connection")),
        }
    }

    /// Closes the open connection; it listens on.
    pub fn hang_up(&self) {
        if let Some(conn) = self.shared.state().conn.take() {
            let _ = conn.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.hang_up();
        // Wakes the accept loop, which sees the stop. With its socket gone (its folder removed
        // first), nothing can wake it: it is left to end with the process.
        let woken = UnixStream::connect(&self.path).is_ok();
        if let Some(accept) = self.accept.take()
            && woken
        {
            let _ = accept.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

fn accept_loop(listener: UnixListener, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let Ok(writer) = stream.try_clone() else {
            continue;
        };
        {
            let mut state = shared.state();
            if let Some(old) = state.conn.replace(writer) {
                let _ = old.shutdown(Shutdown::Both);
            }
            state.connections += 1;
        }
        shared.changed.notify_all();
        let serving = shared.clone();
        let _ = thread::Builder::new()
            .name("fake-daemon-conn".into())
            .spawn(move || serve(stream, serving));
    }
}

fn serve(stream: UnixStream, shared: Arc<Shared>) {
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    let mut writer = writer;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    while let Ok(true) = read_line_capped(&mut reader, &mut buf, MAX_LINE) {
        let Ok(request) = serde_json::from_slice::<Request>(&buf) else {
            return;
        };
        let _answering = Answering::new(&shared);
        let handler = shared.state().handlers.get(&request.method).cloned();
        let handled = handler.and_then(|handle| handle(&request));
        let (handled, pushes) = match handled {
            Some((mut answer, pushes)) => {
                answer.id = request.id;
                (Some(answer), pushes)
            }
            None => (None, Vec::new()),
        };
        let answer = if handled.is_some() {
            handled
        } else {
            let state = shared.state();
            if state.silent.contains(&request.method) {
                None
            } else if request.method == "hello"
                && let Some(hello) = &state.hello
            {
                let mut hello = hello.clone();
                hello.id = request.id;
                Some(hello)
            } else if let Some(set) = state.answers.get(&request.method) {
                let mut set = set.clone();
                set.id = request.id;
                Some(set)
            } else {
                Some(shared.goldens.answer(&request))
            }
        };
        if let Some(answer) = answer
            && let Ok(line) = encode_line(&answer)
        {
            let _whole = shared.writing.lock().unwrap_or_else(|e| e.into_inner());
            if writer.write_all(&line).is_err() {
                return;
            }
            for push in &pushes {
                if writer.write_all(push).is_err() {
                    return;
                }
            }
        }
        #[cfg(test)]
        {
            let late = shared.state().record_late;
            thread::sleep(late);
        }
        // Seen once answered: a test that waits for a request then pushes, pushes after it.
        shared.state().received.push(request);
        shared.changed.notify_all();
    }
}

/// Counts a request as being answered until it is dropped, on every way out of `serve`.
struct Answering<'a>(&'a Shared);

impl<'a> Answering<'a> {
    fn new(shared: &'a Shared) -> Self {
        shared.state().answering += 1;
        Self(shared)
    }
}

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.0.state().answering -= 1;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead as _;

    use super::*;

    /// The fake keeps a request once its answer is written; a test reading `received` as soon
    /// as it has the answer finds the request all the same (it raced, 2 runs in CI on 63bb2d8).
    #[test]
    fn a_request_is_received_by_the_time_its_answer_is() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        fake.shared.state().record_late = Duration::from_millis(300);
        let mut conn = UnixStream::connect(fake.path()).unwrap();
        conn.write_all(b"{\"id\":7,\"method\":\"status\"}\n")
            .unwrap();
        let mut answer = String::new();
        BufReader::new(&conn).read_line(&mut answer).unwrap();
        assert!(answer.contains("\"id\":7"), "{answer}");
        let received = fake.received();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].method, "status");
    }
}
