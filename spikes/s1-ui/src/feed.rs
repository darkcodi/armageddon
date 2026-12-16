//! The GUI half of S4: newline-delimited JSON read on a thread of its own,
//! handed to GPUI through a bounded flume channel (as `spikes/s4-api` does).
//!
//! For the spike, a writer thread stands in for the daemon. It writes card
//! pushes at a set rate into one end of a Unix socket pair, and the reader
//! thread reads lines from the other end and parses each one, so the parsing
//! costs what it will cost.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

/// Room for a second of pushes at 1,000 a second before the reader waits.
pub const CHANNEL_BOUND: usize = 1024;

/// One push, as the local API frames it: `{topic, data}` (plan §3.3).
#[derive(Debug, Serialize, Deserialize)]
pub struct Push {
    pub topic: String,
    pub data: Card,
}

/// An Inbox card, about 1 KB as JSON, shaped like what the daemon will send.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub revision: u32,
    pub workstream: String,
    pub title: String,
    pub meta: String,
    pub source: String,
    pub place: String,
    pub as_user: String,
    pub waiting_since: String,
    pub preview: Vec<Message>,
    pub why_now: String,
    pub checked: Vec<String>,
    pub refs: Vec<String>,
    /// When the writer made it, in µs on the process's monotonic clock.
    pub sent_us: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub author: String,
    pub at: String,
    pub text: String,
}

/// Microseconds since the first call, shared by the writer and the app.
pub fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// What the reader saw.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReadStats {
    pub lines: u64,
    pub malformed: u64,
    /// Pushes the app had gone away for.
    pub undelivered: u64,
}

/// Reads lines until EOF, sending each parsed card. A malformed line is
/// counted and skipped; it never stops the reader.
pub fn read_lines(reader: impl BufRead, tx: &flume::Sender<Card>) -> std::io::Result<ReadStats> {
    let mut stats = ReadStats::default();
    for line in reader.lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        stats.lines += 1;
        match serde_json::from_str::<Push>(&line) {
            Ok(push) => {
                if tx.send(push.data).is_err() {
                    stats.undelivered += 1;
                }
            }
            Err(_) => stats.malformed += 1,
        }
    }
    Ok(stats)
}

/// Starts the writer and the reader. Pushes `rate` cards a second for
/// `duration`, then closes the socket, which ends the reader.
pub fn start(rate: u32, duration: Duration) -> Result<flume::Receiver<Card>> {
    let (mut writer, reader) = UnixStream::pair().context("socket pair")?;
    let (tx, rx) = flume::bounded(CHANNEL_BOUND);

    thread::Builder::new()
        .name("s1-feed-reader".into())
        .spawn(move || match read_lines(BufReader::new(reader), &tx) {
            Ok(stats) => eprintln!("s1: reader done: {stats:?}"),
            Err(e) => eprintln!("s1: reader failed: {e}"),
        })
        .context("reader thread")?;

    thread::Builder::new()
        .name("s1-feed-writer".into())
        .spawn(move || {
            let start = Instant::now();
            let total = u64::from(rate) * duration.as_secs();
            for i in 0..total {
                // Paced, not bursty: push i is due at i / rate seconds.
                let due = start + Duration::from_secs_f64(i as f64 / f64::from(rate.max(1)));
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    thread::sleep(wait);
                }
                let mut line = match serde_json::to_vec(&push(i)) {
                    Ok(line) => line,
                    Err(e) => {
                        eprintln!("s1: writer: {e}");
                        return;
                    }
                };
                line.push(b'\n');
                if writer.write_all(&line).is_err() {
                    return;
                }
            }
        })
        .context("writer thread")?;

    Ok(rx)
}

/// The `i`th made-up push: a reply card like the frames' "Reply to Dana".
pub fn push(i: u64) -> Push {
    let n = i % 97;
    Push {
        topic: "inbox.card".into(),
        data: Card {
            id: format!("01JF{i:022}"),
            revision: 1 + (i % 3) as u32,
            workstream: format!("PAY-{} Refund rounding", 40 + n % 7),
            title: format!("Reply to Dana ({i})"),
            meta: "#team-payments · Dana waiting 2 h".into(),
            source: "Slack".into(),
            place: "#team-payments".into(),
            as_user: "@zzz".into(),
            waiting_since: "2026-12-15T09:21:00-08:00".into(),
            preview: vec![
                Message {
                    author: "Sam Patel".into(),
                    at: "09:12".into(),
                    text: "Release is Thursday, anything blocking?".into(),
                },
                Message {
                    author: "Dana Kim".into(),
                    at: "09:21".into(),
                    text: "@zzz can you look at PAY-42 before the release?".into(),
                },
                Message {
                    author: "Zed Ward".into(),
                    at: "now".into(),
                    text: "Yes, I'm on PAY-42 now. The rounding fix is in pay/api!123 and \
                           I'll have it reviewed by Wednesday end of day."
                        .into(),
                },
            ],
            why_now: "Dana asked you directly 2 h ago and the release is Thursday; your MR \
                      pay/api!123 is the fix she is asking about."
                .into(),
            checked: vec![
                "pay/api!123 exists and is yours".into(),
                "Not checked: whether review is booked for Wednesday".into(),
            ],
            refs: vec![
                "PAY-42".into(),
                "pay/api!123".into(),
                "slack:C04TEAMPAY/1734283260.0042".into(),
            ],
            sent_us: now_us(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ndjson(pushes: impl IntoIterator<Item = Push>) -> Vec<u8> {
        let mut out = Vec::new();
        for p in pushes {
            out.extend(serde_json::to_vec(&p).unwrap());
            out.push(b'\n');
        }
        out
    }

    #[test]
    fn a_push_is_about_a_kilobyte() {
        let len = serde_json::to_vec(&push(1234)).unwrap().len();
        assert!((800..1400).contains(&len), "{len} bytes");
    }

    #[test]
    fn reads_every_line_in_order() {
        let (tx, rx) = flume::unbounded();
        let stats = read_lines(&ndjson((0..100).map(push))[..], &tx).unwrap();
        assert_eq!(
            stats,
            ReadStats {
                lines: 100,
                malformed: 0,
                undelivered: 0
            }
        );
        let titles: Vec<_> = rx.try_iter().map(|c| c.title).collect();
        assert_eq!(titles.len(), 100);
        assert_eq!(titles[0], "Reply to Dana (0)");
        assert_eq!(titles[99], "Reply to Dana (99)");
    }

    #[test]
    fn a_malformed_line_is_counted_and_skipped() {
        let mut bytes = ndjson([push(0)]);
        bytes.extend(b"{\"topic\": \"inbox.card\", \"data\": 7}\nnot json\n\n");
        bytes.extend(ndjson([push(1)]));
        let (tx, rx) = flume::unbounded();
        let stats = read_lines(&bytes[..], &tx).unwrap();
        assert_eq!(stats.lines, 4);
        assert_eq!(stats.malformed, 2);
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn the_reader_ends_at_eof_and_counts_what_nobody_took() {
        let (tx, rx) = flume::bounded(1);
        drop(rx);
        let stats = read_lines(&ndjson((0..3).map(push))[..], &tx).unwrap();
        assert_eq!(stats.undelivered, 3);
    }

    #[test]
    fn start_delivers_through_the_socket_pair() {
        let rx = start(200, Duration::from_secs(1)).unwrap();
        let cards: Vec<_> = rx.iter().collect();
        assert_eq!(cards.len(), 200);
        assert!(cards.windows(2).all(|w| w[0].sent_us <= w[1].sent_us));
    }
}
