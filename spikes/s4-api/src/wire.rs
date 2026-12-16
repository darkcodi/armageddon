//! The frames: one JSON object per line, `\n`-terminated, at most [`MAX_LINE`] bytes.
//!
//! client → daemon: `{"id": 7, "method": "subscribe", "params": {...}}`
//! daemon → client: `{"id": 7, "result": ...}` or `{"id": 7, "error": {"code", "message"}}`,
//! and after `subscribe`, pushes: `{"topic": "events", "seq": 42, "data": ...}`.
//! A subscriber that falls too far behind gets `{"topic": "lagged", "seq": 0,
//! "data": {"topic": "events", "missed": n}}` and that subscription ends: the client
//! subscribes again and takes a fresh snapshot.

use std::io::{self, BufRead};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest line either side accepts. A longer one closes the connection.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

/// Any line the daemon sends. Parsed in one pass: a response has `id`, a push has `topic`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ServerLine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

pub const LAGGED_TOPIC: &str = "lagged";

#[derive(Debug)]
pub enum LineError {
    TooLong,
    Io(io::Error),
}

/// Reads one line into `buf` (without the `\n`), refusing lines over `cap`.
/// Returns `Ok(false)` at a clean end of stream.
pub fn read_line_capped<R: BufRead>(
    r: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> Result<bool, LineError> {
    buf.clear();
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(LineError::Io(e)),
        };
        if chunk.is_empty() {
            return if buf.is_empty() {
                Ok(false)
            } else {
                Err(LineError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "line cut off",
                )))
            };
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => {
                if buf.len() + i > cap {
                    return Err(LineError::TooLong);
                }
                buf.extend_from_slice(&chunk[..i]);
                r.consume(i + 1);
                return Ok(true);
            }
            None => {
                let n = chunk.len();
                if buf.len() + n > cap {
                    return Err(LineError::TooLong);
                }
                buf.extend_from_slice(chunk);
                r.consume(n);
            }
        }
    }
}
