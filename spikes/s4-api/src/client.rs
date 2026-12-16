//! The API client, with no async runtime: one reader thread feeds a bounded flume
//! channel.
//!
//! From GPUI, a task awaits `incoming.recv_async()` and then drains whatever else is
//! queued with `incoming.try_iter()`, once per wake-up:
//!
//! ```ignore
//! let (client, incoming) = Client::connect(&socket, 4096)?;
//! cx.spawn(async move |cx| {
//!     while let Ok(first) = incoming.recv_async().await {
//!         let batch: Vec<Incoming> = std::iter::once(first).chain(incoming.try_iter()).collect();
//!         // apply the batch to the store, notify once
//!     }
//! });
//! let hello = client.request("hello", json!({}))?; // a flume receiver: .recv_async().await
//! ```
//!
//! Backpressure: when `incoming` is full the reader thread blocks, the socket fills,
//! and the daemon ends the subscription with `Incoming::Lagged`. Nothing here grows
//! without bound.

use std::collections::HashMap;
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;

use crate::wire::{
    LAGGED_TOPIC, LineError, MAX_LINE, Request, RpcError, ServerLine, read_line_capped,
};

/// What the reader thread delivers, in the order the daemon sent it.
#[derive(Debug)]
pub enum Incoming {
    /// A push on a topic you subscribed to. `seq` rises by one per push on that topic.
    Push {
        topic: String,
        seq: u64,
        data: Value,
    },
    /// You fell `missed` pushes behind on `topic` and that subscription ended.
    /// Subscribe again: the reply carries a fresh snapshot and its `seq`.
    Lagged { topic: String, missed: u64 },
    /// The connection ended. Every pending request has failed. Reconnect.
    Disconnected(String),
}

/// The answer to one request.
pub type Reply = Result<Value, RpcError>;

type Pending = Arc<Mutex<HashMap<u64, flume::Sender<Reply>>>>;

/// A connection to the daemon. Cheap to share behind an `Arc`; requests may be sent
/// from any thread. Dropping it closes the connection and ends the reader thread.
pub struct Client {
    writer: Mutex<UnixStream>,
    pending: Pending,
    next_id: AtomicU64,
}

impl Client {
    /// Connects and starts the reader thread. `capacity` bounds the pushes queued
    /// for you; a few seconds' worth is plenty.
    pub fn connect(path: &Path, capacity: usize) -> io::Result<(Self, flume::Receiver<Incoming>)> {
        Self::from_stream(UnixStream::connect(path)?, capacity)
    }

    /// As [`Client::connect`], on a stream you already have.
    pub fn from_stream(
        stream: UnixStream,
        capacity: usize,
    ) -> io::Result<(Self, flume::Receiver<Incoming>)> {
        let reader = stream.try_clone()?;
        let pending: Pending = Arc::default();
        let (tx, rx) = flume::bounded(capacity);
        let p = pending.clone();
        thread::Builder::new()
            .name("api-reader".into())
            .spawn(move || read_loop(reader, p, tx))?;
        Ok((
            Self {
                writer: Mutex::new(stream),
                pending,
                next_id: AtomicU64::new(1),
            },
            rx,
        ))
    }

    /// Sends a request. The receiver yields exactly one reply, or disconnects if
    /// the connection ends first. Await it with `recv_async`, or block with
    /// `recv_timeout` off the UI thread.
    pub fn request(&self, method: &str, params: Value) -> io::Result<flume::Receiver<Reply>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = flume::bounded(1);
        self.pending
            .lock()
            .map_err(|_| io::Error::other("poisoned"))?
            .insert(id, tx);
        let mut line = serde_json::to_vec(&Request {
            id,
            method: method.into(),
            params,
        })?;
        line.push(b'\n');
        let sent = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("poisoned"))?
            .write_all(&line);
        if let Err(e) = sent {
            if let Ok(mut p) = self.pending.lock() {
                p.remove(&id);
            }
            return Err(e);
        }
        Ok(rx)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Ok(w) = self.writer.lock() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn read_loop(stream: UnixStream, pending: Pending, tx: flume::Sender<Incoming>) {
    let mut r = BufReader::with_capacity(64 * 1024, stream);
    let mut buf = Vec::with_capacity(64 * 1024);
    let why = loop {
        match read_line_capped(&mut r, &mut buf, MAX_LINE) {
            Ok(true) => {}
            Ok(false) => break "closed by the daemon".to_owned(),
            Err(LineError::TooLong) => break "a line over 16 MiB".to_owned(),
            Err(LineError::Io(e)) => break e.to_string(),
        }
        let msg: ServerLine = match serde_json::from_slice(&buf) {
            Ok(m) => m,
            Err(e) => break format!("bad line: {e}"),
        };
        if let Some(id) = msg.id {
            let reply = match msg.error {
                Some(e) => Err(e),
                None => Ok(msg.result.unwrap_or(Value::Null)),
            };
            let waiter = pending.lock().ok().and_then(|mut p| p.remove(&id));
            if let Some(w) = waiter {
                let _ = w.send(reply);
            }
            continue;
        }
        let Some(topic) = msg.topic else { continue };
        let data = msg.data.unwrap_or(Value::Null);
        let item = if topic == LAGGED_TOPIC {
            Incoming::Lagged {
                topic: data
                    .get("topic")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                missed: data.get("missed").and_then(Value::as_u64).unwrap_or(0),
            }
        } else {
            Incoming::Push {
                topic,
                seq: msg.seq.unwrap_or(0),
                data,
            }
        };
        if tx.send(item).is_err() {
            return; // nobody is listening any more
        }
    };
    // Fail every pending request by dropping its sender.
    if let Ok(mut p) = pending.lock() {
        p.clear();
    }
    let _ = tx.send(Incoming::Disconnected(why));
}
