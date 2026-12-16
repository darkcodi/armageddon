//! A relay between the daemon and a URL bridge, or between a bridge and the daemon's ingest:
//! it records each request it is given (its method, path and body, byte for byte) and passes it
//! on, unless a rule set for the next request it matches says otherwise:
//! - [`Rule::Cut`]: read, then the connection closed; nothing reaches the other side;
//! - [`Rule::Swallow`]: passed on, its answer read, then the connection closed with none;
//! - [`Rule::Hold`]: passed on once the test lets it go ([`Relay::release`]);
//! - [`Rule::Answer`]: answered by the relay with that status, never passed on.
//!
//! It speaks just enough HTTP/1.1 for the daemon's and the SDK's requests: a body by
//! `content-length`. Each request it passes on goes on a connection of its own, closed after
//! its answer, so an answer is read to its end.

use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::harness::DEADLINE;

/// What happens to the next request a rule matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    Cut,
    Swallow,
    Hold,
    Answer(u16),
}

/// A request the relay was given.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

#[derive(Default)]
struct State {
    seen: Vec<Seen>,
    /// `(method, path prefix, rule)`, the first that matches taken once.
    rules: VecDeque<(String, String, Rule)>,
    /// `(method, path prefix)`: matched requests answered this way until removed.
    always: Vec<(String, String, Rule)>,
    /// How many held requests may go.
    released: usize,
    /// Text replaced in each body passed on: `(from, to)`.
    rewrite: Option<(String, String)>,
}

#[derive(Clone)]
pub struct Relay {
    pub port: u16,
    state: Arc<(Mutex<State>, Condvar)>,
}

impl Relay {
    /// A relay on a port of its own to `to` (`127.0.0.1:port`).
    pub fn start(to: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let relay = Self {
            port,
            state: Arc::default(),
        };
        let serving = relay.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let relay = serving.clone();
                std::thread::spawn(move || relay.serve(stream, to));
            }
        });
        relay
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next `method` request whose path starts with `path` gets `rule`.
    pub fn next(&self, method: &str, path: &str, rule: Rule) {
        self.lock()
            .rules
            .push_back((method.to_owned(), path.to_owned(), rule));
    }

    /// Every `method` request whose path starts with `path` gets `rule`, until [`Self::clear`].
    pub fn always(&self, method: &str, path: &str, rule: Rule) {
        self.lock()
            .always
            .push((method.to_owned(), path.to_owned(), rule));
    }

    /// Each body passed on has `from` replaced by `to`: a hello's `base_url` made the relay's
    /// that stands before the bridge. What [`Self::seen`] gives is the body as it came.
    pub fn rewrite(&self, from: &str, to: &str) {
        self.lock().rewrite = Some((from.to_owned(), to.to_owned()));
    }

    pub fn clear(&self) {
        self.lock().always.clear();
    }

    /// Lets one held request go.
    pub fn release(&self) {
        self.lock().released += 1;
        self.state.1.notify_all();
    }

    /// Every request so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.lock().seen.clone()
    }

    /// The requests so far of `method` whose path starts with `path`.
    pub fn of(&self, method: &str, path: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| s.method == method && s.path.starts_with(path))
            .collect()
    }

    /// Waits until `done` holds of the requests seen, within the deadline; they are returned.
    pub fn until(&self, what: &str, done: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        let end = Instant::now() + DEADLINE;
        let (lock, changed) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if done(&state.seen) {
                return state.seen.clone();
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "{what}: not within {DEADLINE:?}");
            state = changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn rule(&self, method: &str, path: &str) -> Option<Rule> {
        let mut state = self.lock();
        let matches = |(m, p, _): &(String, String, Rule)| m == method && path.starts_with(p);
        if let Some(i) = state.rules.iter().position(matches) {
            return state.rules.remove(i).map(|(_, _, rule)| rule);
        }
        state
            .always
            .iter()
            .find(|r| matches(r))
            .map(|(_, _, rule)| rule.clone())
    }

    fn serve(&self, stream: TcpStream, to: u16) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut stream = stream;
        loop {
            let Some((head, body)) = read_message(&mut reader) else {
                return;
            };
            let mut words = head.split(' ');
            let method = words.next().unwrap_or_default().to_owned();
            let path = words.next().unwrap_or_default().to_owned();
            let rule = self.rule(&method, &path);
            {
                let (lock, changed) = &*self.state;
                let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                state.seen.push(Seen {
                    method,
                    path,
                    body: body.clone(),
                });
                changed.notify_all();
            }
            match rule {
                Some(Rule::Cut) => {
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
                Some(Rule::Answer(status)) => {
                    let reply = format!(
                        "HTTP/1.1 {status} Refused\r\ncontent-type: application/json\r\n\
                         content-length: 2\r\n\r\n{{}}"
                    );
                    if stream.write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                    continue;
                }
                Some(Rule::Hold) => self.wait_release(),
                Some(Rule::Swallow) | None => {}
            }
            let rewrite = self.lock().rewrite.clone();
            let (head, body) = match rewrite {
                Some((from, with)) => {
                    let text = String::from_utf8_lossy(&body).replace(&from, &with);
                    let head: Vec<String> = head
                        .split("\r\n")
                        .map(|line| match line.split_once(':') {
                            Some((name, _)) if name.eq_ignore_ascii_case("content-length") => {
                                format!("{name}: {}", text.len())
                            }
                            _ => line.to_owned(),
                        })
                        .collect();
                    (head.join("\r\n"), text.into_bytes())
                }
                None => (head, body),
            };
            let answer = forward(to, &head, &body);
            if rule == Some(Rule::Swallow) {
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            let Some(answer) = answer else {
                let _ = stream.shutdown(Shutdown::Both);
                return;
            };
            if stream.write_all(&answer).is_err() {
                return;
            }
        }
    }

    fn wait_release(&self) {
        let (lock, changed) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let end = Instant::now() + DEADLINE * 4;
        while state.released == 0 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state.released = state.released.saturating_sub(1);
    }
}

/// One HTTP/1.1 message's head (its first line, then its headers as read but `connection`)
/// and body.
fn read_message(reader: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut head = first.trim_end().to_owned();
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().ok()?;
            }
            assert!(
                !(name.eq_ignore_ascii_case("transfer-encoding") && value.contains("chunked")),
                "the relay reads bodies by content-length only: {first}"
            );
            if name.eq_ignore_ascii_case("connection") {
                continue;
            }
        }
        head.push_str("\r\n");
        head.push_str(header);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((head, body))
}

/// `head` and `body` sent to `127.0.0.1:to` on a connection of their own; the whole answer, or
/// `None` if none came.
fn forward(to: u16, head: &str, body: &[u8]) -> Option<Vec<u8>> {
    let mut upstream = TcpStream::connect(("127.0.0.1", to)).ok()?;
    upstream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .ok()?;
    let mut request = format!("{head}\r\nconnection: close\r\n\r\n").into_bytes();
    request.extend_from_slice(body);
    upstream.write_all(&request).ok()?;
    let mut reader = BufReader::new(upstream);
    let (head, body) = read_message(&mut reader)?;
    let mut answer = format!("{head}\r\n\r\n").into_bytes();
    answer.extend_from_slice(&body);
    Some(answer)
}
