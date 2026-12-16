//! Reading one of a bridge's streams into its log, line by line.

use std::sync::{Arc, Mutex, PoisonError};

use armageddon_core::bridge_run::log::{Masked, Stream, keep_bytes, prepare};
use armageddon_core::clock::Clock;

use super::log::Log;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// Reads `from` until it closes. Each line is masked (the token and the secret variables'
/// values), cut if too long, stamped with the clock and kept; a last line without a newline
/// is kept too.
pub async fn lines<R: AsyncRead + Unpin>(
    from: R,
    stream: Stream,
    masked: Masked,
    log: Arc<Mutex<Log>>,
    clock: Arc<dyn Clock>,
) {
    let mut r = BufReader::with_capacity(64 * 1024, from);
    let keep = keep_bytes(&masked);
    let mut line: Vec<u8> = Vec::with_capacity(1024);
    let mut dropped = false;
    while let Ok(chunk) = r.fill_buf().await {
        if chunk.is_empty() {
            break;
        }
        let (take, ends_line) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        let room = keep.saturating_sub(line.len());
        match chunk.get(..take.min(room)) {
            Some(part) => line.extend_from_slice(part),
            None => break,
        }
        dropped |= take > room;
        r.consume(if ends_line { take + 1 } else { take });
        if ends_line {
            keep_line(&line, dropped, stream, &masked, &log, clock.as_ref());
            line.clear();
            dropped = false;
        }
    }
    if !line.is_empty() || dropped {
        keep_line(&line, dropped, stream, &masked, &log, clock.as_ref());
    }
}

fn keep_line(
    raw: &[u8],
    dropped: bool,
    stream: Stream,
    masked: &Masked,
    log: &Mutex<Log>,
    clock: &dyn Clock,
) {
    let (text, cut) = prepare(raw, dropped, masked);
    let at = clock.now();
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push_bridge(at, stream, text, cut);
}
