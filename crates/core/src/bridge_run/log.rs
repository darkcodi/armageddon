//! A command-mode bridge's log (SPEC §7.2): its stdout and stderr, line by line, each with
//! the level it starts with, and the supervisor's own lines among them as typed events
//! (local_api's `LogLine`). The newest 10,000 lines or 5 MiB,
//! whichever is smaller.
//!
//! The log belongs to the bridge, not to one run of its process: it survives
//! restarts, and `seq` keeps rising across them, so a reader can follow it with
//! [`LogRing::since`] while the bridge runs.
//!
//! No secret reaches the ring: [`prepare`] masks the bridge's token in every line
//! before it is stored, even if the bridge prints it (SPEC §4, §19).

use std::collections::VecDeque;

pub use armageddon_proto::local_api::{BridgeLine, DaemonEvent, DaemonLine, Event, LogLine};
use jiff::Timestamp;

use super::level::read_level;
use crate::token::{PREFIX, REDACTED};

/// The most lines kept.
pub const MAX_LINES: usize = 10_000;
/// The most bytes of text kept.
pub const MAX_BYTES: usize = 5 * 1024 * 1024;
/// A longer line is cut to this many bytes and marked `cut`.
pub const MAX_LINE: usize = 16 * 1024;
/// What a daemon line counts toward [`MAX_BYTES`], besides its OS error's text.
pub const EVENT_BYTES: usize = 64;

/// Which of its streams a bridge wrote a line on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug)]
pub struct LogRing {
    lines: VecDeque<LogLine>,
    bytes: usize,
    next_seq: u64,
    max_lines: usize,
    max_bytes: usize,
}

impl Default for LogRing {
    fn default() -> Self {
        Self::with_limits(MAX_LINES, MAX_BYTES)
    }
}

/// What a line counts toward the byte limit.
fn size(line: &LogLine) -> usize {
    match line {
        LogLine::Stdout(l) | LogLine::Stderr(l) => l.text.len(),
        LogLine::Daemon(l) => match &l.event {
            Event::Known(DaemonEvent::SpawnFailed { os_error, .. }) => {
                EVENT_BYTES.saturating_add(os_error.len())
            }
            Event::Known(_) => EVENT_BYTES,
            Event::Other(kind) => EVENT_BYTES.saturating_add(kind.len()),
        },
    }
}

impl LogRing {
    pub fn with_limits(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            bytes: 0,
            next_seq: 1,
            max_lines,
            max_bytes,
        }
    }

    /// Appends a line the bridge wrote (already [`prepare`]d), with the level it starts with
    /// read off it (local_api's `BridgeLine::level`). Returns its `seq`.
    pub fn push_bridge(&mut self, at: Timestamp, stream: Stream, text: String, cut: bool) -> u64 {
        let seq = self.next_seq;
        let (level, rest) = read_level(&text);
        let text = if level.is_some() {
            rest.to_owned()
        } else {
            text
        };
        let line = BridgeLine {
            seq,
            at: at.into(),
            level,
            text,
            cut,
        };
        self.push(match stream {
            Stream::Stdout => LogLine::Stdout(line),
            Stream::Stderr => LogLine::Stderr(line),
        })
    }

    /// Appends the daemon's own line about the bridge: an event, which the app words.
    pub fn push_event(&mut self, at: Timestamp, event: DaemonEvent) -> u64 {
        let seq = self.next_seq;
        self.push(LogLine::Daemon(DaemonLine {
            seq,
            at: at.into(),
            event: Event::Known(event),
        }))
    }

    /// Appends a line whose `seq` is `next_seq`, and drops the oldest past either limit.
    fn push(&mut self, line: LogLine) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.bytes += size(&line);
        self.lines.push_back(line);
        while self.lines.len() > self.max_lines || self.bytes > self.max_bytes {
            match self.lines.pop_front() {
                Some(old) => self.bytes -= size(&old),
                None => break,
            }
        }
        seq
    }

    /// Up to `limit` lines with `seq` greater than `after`, oldest first. `after = 0`
    /// starts from the oldest line kept.
    pub fn since(&self, after: u64, limit: usize) -> Vec<LogLine> {
        let start = self.lines.partition_point(|l| l.seq() <= after);
        self.lines.iter().skip(start).take(limit).cloned().collect()
    }

    /// Up to `limit` of the newest lines with `seq` less than `before` (`None`: the newest of
    /// all), oldest first, and whether older lines are kept.
    pub fn before(&self, before: Option<u64>, limit: usize) -> (Vec<LogLine>, bool) {
        let end = match before {
            Some(before) => self.lines.partition_point(|l| l.seq() < before),
            None => self.lines.len(),
        };
        let start = end.saturating_sub(limit);
        let lines = self.lines.range(start..end).cloned().collect();
        (lines, start > 0)
    }

    /// The line appended last.
    pub fn newest(&self) -> Option<&LogLine> {
        self.lines.back()
    }

    /// The `seq` of the line appended last, kept or not; 0 before the first.
    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// The newest `n` lines, oldest first.
    pub fn tail(&self, n: usize) -> Vec<LogLine> {
        self.lines
            .iter()
            .skip(self.lines.len().saturating_sub(n))
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Bytes counted toward the limit.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// How many bytes of a line a reader must keep for [`prepare`] to mask a token that
/// straddles the [`MAX_LINE`] cut.
pub fn keep_bytes(token: &str) -> usize {
    MAX_LINE + token.len()
}

/// Turns the bytes a bridge wrote on one line into the text the ring keeps.
///
/// `raw` is the line without its newline, at most [`keep_bytes`] long; `dropped`
/// says the bridge wrote more that the reader didn't keep. Invalid UTF-8 becomes
/// U+FFFD, every occurrence of `token` becomes [`REDACTED`], and the text is cut to
/// [`MAX_LINE`] bytes on a character boundary. A cut can leave the start of a token
/// at the end of the text (its rest was dropped); that part goes too, beyond the
/// public `armb_`. Returns the text and whether it was cut.
pub fn prepare(raw: &[u8], dropped: bool, token: Option<&str>) -> (String, bool) {
    let mut text = String::from_utf8_lossy(raw).into_owned();
    let token = token.filter(|t| !t.is_empty());
    if let Some(t) = token
        && text.contains(t)
    {
        text = text.replace(t, REDACTED);
    }
    let mut cut = dropped;
    if text.len() > MAX_LINE {
        let mut end = MAX_LINE;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        cut = true;
    }
    if cut && let Some(t) = token {
        strip_token_start(&mut text, t);
    }
    (text, cut)
}

/// Removes a trailing start of `token` longer than its public prefix.
fn strip_token_start(text: &mut String, token: &str) {
    let longest = token.len().saturating_sub(1);
    for k in (PREFIX.len() + 1..=longest).rev() {
        if let Some(start) = token.get(..k)
            && text.ends_with(start)
        {
            text.truncate(text.len() - k);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "armb_q8Hk2vXyZ0123456789abcdefghijklmnopqrstuv";

    fn at() -> Timestamp {
        "2026-12-15T11:24:00Z".parse().unwrap()
    }

    fn text(line: &LogLine) -> &str {
        match line {
            LogLine::Stdout(l) | LogLine::Stderr(l) => &l.text,
            LogLine::Daemon(_) => panic!("a daemon line: {line:?}"),
        }
    }

    #[test]
    fn it_keeps_the_newest_lines_within_the_line_limit() {
        let mut r = LogRing::with_limits(3, 1000);
        for i in 1..=5 {
            r.push_bridge(at(), Stream::Stdout, format!("line {i}"), false);
        }
        let texts: Vec<_> = r.tail(10).iter().map(|l| text(l).to_owned()).collect();
        assert_eq!(texts, ["line 3", "line 4", "line 5"]);
        assert_eq!(r.bytes(), 18);
    }

    #[test]
    fn it_keeps_the_newest_lines_within_the_byte_limit() {
        let mut r = LogRing::with_limits(100, 10);
        r.push_bridge(at(), Stream::Stdout, "aaaa".into(), false);
        r.push_bridge(at(), Stream::Stdout, "bbbb".into(), false);
        r.push_bridge(at(), Stream::Stdout, "cccc".into(), false);
        assert_eq!(r.len(), 2);
        assert_eq!(r.bytes(), 8);
        assert_eq!(text(&r.tail(1)[0]), "cccc");
    }

    #[test]
    fn the_spec_limits_bind_whichever_comes_first() {
        let mut r = LogRing::default();
        for i in 0..12_000 {
            r.push_bridge(at(), Stream::Stdout, format!("{i}"), false);
        }
        assert_eq!(r.len(), MAX_LINES);
        assert_eq!(text(&r.tail(1)[0]), "11999");
        assert_eq!(text(&r.since(0, 1)[0]), "2000");

        let mut r = LogRing::default();
        let kib = "x".repeat(1024);
        for _ in 0..6 * 1024 {
            r.push_bridge(at(), Stream::Stdout, kib.clone(), false);
        }
        assert_eq!(r.bytes(), MAX_BYTES);
        assert_eq!(r.len(), 5 * 1024);
    }

    #[test]
    fn before_pages_back_from_the_newest() {
        let mut r = LogRing::with_limits(5, 1000);
        assert_eq!((r.before(None, 3), r.last_seq()), ((vec![], false), 0));
        for i in 0..8 {
            r.push_bridge(at(), Stream::Stdout, i.to_string(), false);
        }
        // 4 to 8 are kept.
        let seqs = |(lines, more): (Vec<LogLine>, bool)| {
            (lines.iter().map(LogLine::seq).collect::<Vec<_>>(), more)
        };
        assert_eq!(seqs(r.before(None, 3)), (vec![6, 7, 8], true));
        assert_eq!(seqs(r.before(Some(6), 3)), (vec![4, 5], false));
        assert_eq!(seqs(r.before(Some(6), 2)), (vec![4, 5], false));
        assert_eq!(seqs(r.before(Some(7), 2)), (vec![5, 6], true));
        assert_eq!(seqs(r.before(Some(4), 2)), (vec![], false));
        assert_eq!(seqs(r.before(Some(100), 10)), (vec![4, 5, 6, 7, 8], false));
        assert_eq!(r.newest().map(LogLine::seq), Some(8));
        assert_eq!(r.last_seq(), 8);
    }

    #[test]
    fn since_follows_seq() {
        let mut r = LogRing::with_limits(3, 1000);
        let seqs: Vec<u64> = (0..5)
            .map(|i| r.push_bridge(at(), Stream::Stderr, i.to_string(), false))
            .collect();
        assert_eq!(seqs, [1, 2, 3, 4, 5]);
        let after_3: Vec<u64> = r.since(3, 10).iter().map(LogLine::seq).collect();
        assert_eq!(after_3, [4, 5]);
        // Asking from a seq already dropped starts at the oldest kept.
        assert_eq!(r.since(1, 10)[0].seq(), 3);
        assert_eq!(r.since(5, 10), []);
        assert_eq!(r.since(0, 2).len(), 2);
    }

    #[test]
    fn a_line_keeps_its_level_once_and_events_share_the_seq() {
        let mut r = LogRing::with_limits(10, 1000);
        r.push_bridge(at(), Stream::Stderr, "WARN slow".into(), false);
        r.push_event(at(), DaemonEvent::Started);
        r.push_bridge(at(), Stream::Stdout, "plain".into(), false);
        let lines = r.tail(10);
        let LogLine::Stderr(warn) = &lines[0] else {
            panic!("{lines:?}")
        };
        assert_eq!(
            (warn.level, warn.text.as_str()),
            (Some(armageddon_proto::local_api::LogLevel::Warn), "slow")
        );
        let LogLine::Daemon(started) = &lines[1] else {
            panic!("{lines:?}")
        };
        assert_eq!(
            (started.seq, &started.event),
            (2, &Event::Known(DaemonEvent::Started))
        );
        let LogLine::Stdout(plain) = &lines[2] else {
            panic!("{lines:?}")
        };
        assert_eq!((plain.level, plain.text.as_str()), (None, "plain"));
        // An event counts 64 bytes; a failed spawn's OS words count too.
        assert_eq!(r.bytes(), 4 + EVENT_BYTES + 5);
        r.push_event(
            at(),
            DaemonEvent::SpawnFailed {
                failure: armageddon_proto::local_api::bridges::SpawnFailure::NotFound,
                os_error: "No such file".into(),
            },
        );
        assert_eq!(r.bytes(), 4 + EVENT_BYTES + 5 + EVENT_BYTES + 12);
    }

    #[test]
    fn a_line_is_masked() {
        let raw = format!("token={TOKEN} again {TOKEN}.");
        let (text, cut) = prepare(raw.as_bytes(), false, Some(TOKEN));
        assert_eq!(text, "token=armb_[redacted] again armb_[redacted].");
        assert!(!cut);
    }

    #[test]
    fn without_the_token_nothing_changes() {
        let (text, cut) = prepare(b"armb_ is the prefix", false, Some(TOKEN));
        assert_eq!(text, "armb_ is the prefix");
        assert!(!cut);
        assert_eq!(prepare(b"x", false, Some("")).0, "x");
    }

    #[test]
    fn a_long_line_is_cut_and_marked() {
        let raw = "é".repeat(MAX_LINE); // 2 bytes each: the cut must land on a boundary
        let (text, cut) = prepare(raw.as_bytes(), false, None);
        assert!(cut);
        assert_eq!(text.len(), MAX_LINE);
        let (_, cut) = prepare(b"short, but the reader dropped the rest", true, None);
        assert!(cut);
    }

    #[test]
    fn invalid_utf8_becomes_replacement_characters() {
        assert_eq!(
            prepare(b"ok \xff\xfe end", false, None).0,
            "ok \u{fffd}\u{fffd} end"
        );
    }

    #[test]
    fn a_token_straddling_the_cut_is_masked() {
        // The token starts 10 bytes before the cut; the reader kept it whole.
        let mut raw = "x".repeat(MAX_LINE - 10);
        raw.push_str(TOKEN);
        raw.push_str("tail");
        let (text, cut) = prepare(raw.as_bytes(), true, Some(TOKEN));
        assert!(cut);
        assert!(!text.contains("q8Hk"));
        // The cut falls inside the mask, which hides nothing.
        assert_eq!(text.len(), MAX_LINE);
        assert!(text.ends_with("armb_[reda"));
    }

    #[test]
    fn the_start_of_a_token_whose_rest_was_dropped_goes_too() {
        // Only the token's first 30 bytes made it into what the reader kept.
        let mut raw = "x".repeat(MAX_LINE - 40);
        raw.push_str(TOKEN.get(..30).unwrap());
        let (text, cut) = prepare(raw.as_bytes(), true, Some(TOKEN));
        assert!(cut);
        assert_eq!(text, "x".repeat(MAX_LINE - 40));

        // Earlier masks shorten the line, so a partial token can end up well inside
        // the cut: it still goes.
        let mut raw = format!("{TOKEN} ").repeat(400);
        raw.push_str(TOKEN.get(..20).unwrap());
        let (text, cut) = prepare(raw.as_bytes(), true, Some(TOKEN));
        assert!(cut);
        assert!(text.ends_with("armb_[redacted] "));
        assert!(!text.contains("q8Hk"));
    }

    #[test]
    fn the_public_prefix_alone_stays() {
        let (text, _) = prepare(b"see armb_", true, Some(TOKEN));
        assert_eq!(text, "see armb_");
    }
}
