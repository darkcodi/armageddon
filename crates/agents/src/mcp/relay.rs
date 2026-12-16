//! What `armctl mcp` does: sends the run's secret, then relays newline-delimited JSON
//! between claude (stdin, stdout) and the run's endpoint, deciding nothing.
//!
//! It keeps the ids of the requests it relayed and not yet answered. When the endpoint goes,
//! it answers each one itself, so claude never waits for a call that can't finish. A
//! request the client cancels is forgotten: no answer is owed to it.

use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use super::rpc;

/// The longest line from claude (proto's MAX_CALL_BODY_BYTES).
pub const MAX_UP: usize = armageddon_proto::limits::MAX_CALL_BODY_BYTES;
/// The longest line from the endpoint: a result of 1 MiB, written as JSON.
pub const MAX_DOWN: usize = 8 * 1024 * 1024;

/// The answer to a call the endpoint can't finish.
pub const GONE_MESSAGE: &str = "Armageddon's daemon closed the connection; the call didn't finish";

type Pending = Arc<Mutex<HashSet<String>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads one line of at most `max` bytes; a longer one is read to its end and dropped.
fn read_line<R: BufRead>(r: &mut R, max: usize) -> io::Result<rpc::Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(match (too_long, line.is_empty()) {
                (true, _) => rpc::Line::TooLong,
                (false, true) => rpc::Line::Eof,
                (false, false) => rpc::Line::Text(line),
            });
        }
        let (chunk, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (buf.get(..i).unwrap_or_default(), Some(i + 1)),
            None => (buf, None),
        };
        if !too_long {
            if line.len() + chunk.len() > max {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let used = done.unwrap_or(buf.len());
        r.consume(used);
        if done.is_some() {
            return Ok(if too_long {
                rpc::Line::TooLong
            } else {
                rpc::Line::Text(line)
            });
        }
    }
}

fn write_line<W: Write>(out: &Mutex<W>, line: &[u8]) -> io::Result<()> {
    let mut o = lock(out);
    o.write_all(line)?;
    o.write_all(b"\n")?;
    o.flush()
}

/// Connects to the endpoint at `socket`, sends `secret`, and relays until the endpoint
/// closes.
pub fn connect(
    socket: &Path,
    secret: &str,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "couldn't reach the run's endpoint at {}: {e}",
                socket.display()
            ),
        )
    })?;
    stream.write_all(secret.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    relay(stream, input, output)
}

/// Relays between claude and a connected endpoint. Returns when the endpoint closes; a
/// request still unanswered then is answered with [`rpc::GONE`].
pub fn relay(
    stream: UnixStream,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    let pending: Pending = Arc::default();
    let out = Arc::new(Mutex::new(output));
    let up_stream = stream.try_clone()?;
    {
        let (pending, out) = (Arc::clone(&pending), Arc::clone(&out));
        std::thread::spawn(move || up(input, up_stream, &pending, &out));
    }
    let down = down(&stream, &pending, &out);
    let unanswered: Vec<String> = lock(&pending).drain().collect();
    for id in unanswered {
        if let Ok(id) = serde_json::from_str::<Value>(&id) {
            let reply = rpc::error(id, rpc::GONE, GONE_MESSAGE).to_string();
            let _ = write_line(&out, reply.as_bytes());
        }
    }
    down
}

/// claude → endpoint, noting each request's id.
fn up<W: Write>(
    mut input: impl BufRead,
    mut stream: UnixStream,
    pending: &Pending,
    out: &Mutex<W>,
) {
    loop {
        match read_line(&mut input, MAX_UP) {
            Ok(rpc::Line::Text(line)) => {
                note_up(&line, pending);
                if stream
                    .write_all(&line)
                    .and_then(|()| stream.write_all(b"\n"))
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    return;
                }
            }
            Ok(rpc::Line::TooLong) => {
                let reply = rpc::error(
                    Value::Null,
                    rpc::INVALID_REQUEST,
                    "the line is longer than the limit (1 MiB)",
                );
                let _ = write_line(out, reply.to_string().as_bytes());
            }
            Ok(rpc::Line::Eof) | Err(_) => {
                // claude has gone: the endpoint sees the end and closes.
                let _ = stream.shutdown(std::net::Shutdown::Write);
                return;
            }
        }
    }
}

fn note_up(line: &[u8], pending: &Pending) {
    let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    let method = m.get("method").and_then(Value::as_str);
    match (method, m.get("id")) {
        (Some(_), Some(id)) => {
            lock(pending).insert(rpc::id_key(id));
        }
        (Some("notifications/cancelled"), None) => {
            if let Some(id) = m.get("params").and_then(|p| p.get("requestId")) {
                lock(pending).remove(&rpc::id_key(id));
            }
        }
        _ => {}
    }
}

/// endpoint → claude, crossing off each answered id. Returns at the endpoint's end.
fn down<W: Write>(stream: &UnixStream, pending: &Pending, out: &Mutex<W>) -> io::Result<()> {
    let mut r = BufReader::new(stream);
    loop {
        match read_line(&mut r, MAX_DOWN)? {
            rpc::Line::Text(line) => {
                if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&line)
                    && !m.contains_key("method")
                    && let Some(id) = m.get("id")
                {
                    lock(pending).remove(&rpc::id_key(id));
                }
                write_line(out, &line)?;
            }
            // A line we can't pass on whole: treat the endpoint as gone.
            rpc::Line::TooLong | rpc::Line::Eof => return Ok(()),
        }
    }
}
