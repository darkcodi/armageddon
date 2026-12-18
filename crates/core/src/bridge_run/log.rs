//! A command-mode bridge's log (SPEC §7.2): its stdout and stderr, line by line, each with
//! the level it starts with, and the supervisor's own lines among them as typed events
//! (local_api's `LogLine`). The newest 10,000 lines or 5 MiB,
//! whichever is smaller.
//!
//! The log belongs to the bridge, not to one run of its process: it survives
//! restarts, and `seq` keeps rising across them, so a reader can follow it with
//! [`LogRing::since`] while the bridge runs.
//!
//! No secret reaches the ring: [`prepare`] masks the bridge's token and its secret
//! variables' values ([`Masked`]) in every line before it is stored, even if the bridge
//! prints them (SPEC §4, §19).

use std::collections::VecDeque;

pub use armageddon_proto::local_api::{BridgeLine, DaemonEvent, DaemonLine, Event, LogLine};
use jiff::Timestamp;

use super::level::read_level;
use crate::token::{PREFIX, REDACTED};
use zeroize::Zeroize as _;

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

/// The least bytes a secret variable's value must have to be masked. A shorter one (`true`,
/// `8080`, `prod`) is an ordinary word too: masking it would hide more of the log than of the
/// secret.
pub const MIN_MASKED: usize = 8;

/// The most of a secret's bytes a reader keeps past [`MAX_LINE`] to see one straddling the
/// cut whole. A longer value (a key file's, say) straddling the cut isn't marked: its start
/// before the cut goes, as any start of a secret at a cut does, and its rest was never kept.
pub const MAX_STRADDLE: usize = 4 * 1024;

/// What is masked in a bridge's lines: its token, and each line of its secret variables'
/// values of [`MIN_MASKED`] bytes or more (a trailing `\r` left out), longest first. Never
/// prints them.
#[derive(Clone, Default)]
pub struct Masked {
    secrets: Vec<Secret>,
}

#[derive(Clone)]
struct Secret {
    value: String,
    /// How much of its start may show: the token's `armb_`, nothing of a value.
    public: usize,
    /// KMP's table: for each length `n + 1`, the longest proper start of the value that its
    /// first `n + 1` bytes end with. Finds the start a text ends with in one pass.
    starts: Vec<usize>,
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl Secret {
    fn new(value: &str, public: usize) -> Self {
        let bytes = value.as_bytes();
        let mut starts = vec![0; bytes.len()];
        let mut k = 0;
        for i in 1..bytes.len() {
            while k > 0 && bytes.get(i) != bytes.get(k) {
                k = starts.get(k - 1).copied().unwrap_or(0);
            }
            if bytes.get(i) == bytes.get(k) {
                k += 1;
            }
            if let Some(slot) = starts.get_mut(i) {
                *slot = k;
            }
        }
        Self {
            value: value.to_owned(),
            public,
            starts,
        }
    }

    /// The length of the longest start of the value, shorter than all of it, that `text`
    /// ends with.
    fn start_at_end(&self, text: &[u8]) -> usize {
        let bytes = self.value.as_bytes();
        let from = text.len().saturating_sub(bytes.len().saturating_sub(1));
        let mut k = 0;
        for &b in text.get(from..).unwrap_or_default() {
            loop {
                if k < bytes.len() && bytes.get(k) == Some(&b) {
                    k += 1;
                    break;
                }
                if k == 0 {
                    break;
                }
                k = self.starts.get(k - 1).copied().unwrap_or(0);
            }
        }
        if k == bytes.len() {
            k = self.starts.get(k.saturating_sub(1)).copied().unwrap_or(0);
        }
        k
    }
}

impl std::fmt::Debug for Masked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Masked({} secrets)", self.secrets.len())
    }
}

impl Masked {
    /// `token`, if any and not empty, and each of `values` long enough, once each.
    pub fn new<'a>(token: Option<&str>, values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut secrets: Vec<Secret> = Vec::new();
        if let Some(token) = token.filter(|t| !t.is_empty()) {
            secrets.push(Secret::new(token, PREFIX.len()));
        }
        // A line is the most a log line holds of a value: each line of a multi-line value (a
        // key, a certificate) is a secret of its own, so nothing of it shows, printed across
        // lines or with its breaks escaped on one.
        let lines = values
            .into_iter()
            .flat_map(|value| value.split('\n'))
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        for line in lines {
            if line.len() >= MIN_MASKED && !secrets.iter().any(|s| s.value == line) {
                secrets.push(Secret::new(line, 0));
            }
        }
        // Longest first: a secret inside another is masked as part of the whole.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.value.len()));
        Self { secrets }
    }

    /// Each secret in `text` replaced by [`REDACTED`], in one pass: at each place, the longest
    /// secret that starts there, and a mask is never searched again.
    fn mask(&self, text: &str) -> Option<String> {
        if !self.secrets.iter().any(|s| text.contains(&s.value)) {
            return None;
        }
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let (mut at, mut kept) = (0, 0);
        while at < bytes.len() {
            let rest = bytes.get(at..).unwrap_or_default();
            match self
                .secrets
                .iter()
                .find(|s| rest.starts_with(s.value.as_bytes()))
            {
                // A secret starts on a character boundary: its first byte is no continuation.
                Some(secret) => {
                    out.push_str(text.get(kept..at).unwrap_or_default());
                    out.push_str(REDACTED);
                    at += secret.value.len();
                    kept = at;
                }
                None => at += 1,
            }
        }
        out.push_str(text.get(kept..).unwrap_or_default());
        Some(out)
    }

    /// Removes the longest start of a secret the text ends with, longer than its public part.
    fn strip_start(&self, text: &mut String) {
        for secret in &self.secrets {
            let k = secret.start_at_end(text.as_bytes());
            let end = text.len() - k;
            // A secret's start begins on a character boundary, as the secret does.
            if k > secret.public && text.is_char_boundary(end) {
                text.truncate(end);
            }
        }
    }
}

/// How many bytes of a line a reader keeps for [`prepare`] to mask a secret that straddles
/// the [`MAX_LINE`] cut: past it, the longest secret's length, up to [`MAX_STRADDLE`].
pub fn keep_bytes(masked: &Masked) -> usize {
    let longest = masked.secrets.first().map_or(0, |s| s.value.len());
    MAX_LINE + longest.min(MAX_STRADDLE)
}

fn truncate_utf8(text: &mut String, max_bytes: usize) {
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// Turns the bytes a bridge wrote on one line into the text the ring keeps.
///
/// `raw` is the line without its newline, at most [`keep_bytes`] long; `dropped`
/// says the bridge wrote more that the reader didn't keep. Invalid UTF-8 becomes
/// U+FFFD, every secret of `masked` and any `armb_*` bridge token becomes [`REDACTED`],
/// and the text is cut to [`MAX_LINE`] bytes on a character boundary. A cut can leave the
/// start of a secret at the end of the text (its rest was dropped); that part goes too,
/// beyond the token's public `armb_`. Returns the text and whether it was cut.
pub fn prepare(raw: &[u8], dropped: bool, masked: &Masked) -> (String, bool) {
    let mut text = String::from_utf8_lossy(raw).into_owned();
    if let Some(done) = masked.mask(&text) {
        text = done;
    }
    let mut cut = dropped;
    if text.len() > MAX_LINE {
        truncate_utf8(&mut text, MAX_LINE);
        cut = true;
    }
    if cut {
        masked.strip_start(&mut text);
    }
    if let std::borrow::Cow::Owned(done) = crate::token::mask_all(&text) {
        text = done;
        if text.len() > MAX_LINE {
            truncate_utf8(&mut text, MAX_LINE);
            cut = true;
        }
    }
    (text, cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "armb_q8Hk2vXyZ0123456789abcdefghijklmnopqrstuv";

    fn token() -> Masked {
        Masked::new(Some(TOKEN), [])
    }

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
        let (text, cut) = prepare(raw.as_bytes(), false, &token());
        assert_eq!(text, "token=armb_[redacted] again armb_[redacted].");
        assert!(!cut);
    }

    #[test]
    fn without_the_token_nothing_changes() {
        let (text, cut) = prepare(b"armb_ is the prefix", false, &token());
        assert_eq!(text, "armb_ is the prefix");
        assert!(!cut);
        assert_eq!(prepare(b"x", false, &Masked::new(Some(""), [])).0, "x");
    }

    #[test]
    fn a_long_line_is_cut_and_marked() {
        let raw = "é".repeat(MAX_LINE); // 2 bytes each: the cut must land on a boundary
        let (text, cut) = prepare(raw.as_bytes(), false, &Masked::default());
        assert!(cut);
        assert_eq!(text.len(), MAX_LINE);
        let (_, cut) = prepare(
            b"short, but the reader dropped the rest",
            true,
            &Masked::default(),
        );
        assert!(cut);
    }

    #[test]
    fn invalid_utf8_becomes_replacement_characters() {
        assert_eq!(
            prepare(b"ok \xff\xfe end", false, &Masked::default()).0,
            "ok \u{fffd}\u{fffd} end"
        );
    }

    #[test]
    fn a_token_straddling_the_cut_is_masked() {
        // The token starts 10 bytes before the cut; the reader kept it whole.
        let mut raw = "x".repeat(MAX_LINE - 10);
        raw.push_str(TOKEN);
        raw.push_str("tail");
        let (text, cut) = prepare(raw.as_bytes(), true, &token());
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
        let (text, cut) = prepare(raw.as_bytes(), true, &token());
        assert!(cut);
        assert_eq!(text, "x".repeat(MAX_LINE - 40));

        // Earlier masks shorten the line, so a partial token can end up well inside
        // the cut: it still goes.
        let mut raw = format!("{TOKEN} ").repeat(400);
        raw.push_str(TOKEN.get(..20).unwrap());
        let (text, cut) = prepare(raw.as_bytes(), true, &token());
        assert!(cut);
        assert!(text.ends_with("armb_[redacted] "));
        assert!(!text.contains("q8Hk"));
    }

    #[test]
    fn the_public_prefix_alone_stays() {
        let (text, _) = prepare(b"see armb_", true, &token());
        assert_eq!(text, "see armb_");
    }

    const VALUE: &str = "xoxb-secret-variable-value";

    fn both() -> Masked {
        Masked::new(Some(TOKEN), [VALUE, "short", VALUE])
    }

    #[test]
    fn a_secret_variable_s_value_is_masked_each_time() {
        let raw = format!("a={VALUE} b={VALUE} t={TOKEN}");
        let (text, _) = prepare(raw.as_bytes(), false, &both());
        assert_eq!(
            text,
            "a=armb_[redacted] b=armb_[redacted] t=armb_[redacted]"
        );
    }

    #[test]
    fn a_value_under_eight_bytes_is_left_alone() {
        let masked = Masked::new(None, ["short", "8_bytes!"]);
        let (text, _) = prepare(b"short 8_bytes! x", false, &masked);
        assert_eq!(text, "short armb_[redacted] x");
        assert_eq!(Masked::new(None, ["7_bytes"]).secrets.len(), 0);
    }

    #[test]
    fn a_value_inside_another_is_masked_as_part_of_the_whole() {
        // Shortest given first: the order of the variables doesn't matter. Inside, at its end,
        // and at its start, where only longest first masks the whole.
        let masked = Masked::new(
            None,
            [
                "inner-secret",
                "outer-inner-secret-end",
                "inner-secret-and-more",
            ],
        );
        let (text, _) = prepare(
            b"[outer-inner-secret-end] [inner-secret] [inner-secret-and-more]",
            false,
            &masked,
        );
        assert_eq!(
            text,
            "[armb_[redacted]] [armb_[redacted]] [armb_[redacted]]"
        );
    }

    #[test]
    fn a_value_straddling_the_cut_is_masked_whole() {
        let mut raw = "x".repeat(MAX_LINE - 3);
        raw.push_str(VALUE);
        raw.push_str(" tail");
        let (text, cut) = prepare(raw.as_bytes(), true, &both());
        assert!(cut);
        assert!(
            !text.contains("xoxb"),
            "{}",
            text.get(MAX_LINE - 10..).unwrap()
        );
        assert_eq!(text.len(), MAX_LINE);
    }

    #[test]
    fn a_value_s_start_left_at_the_cut_goes_from_its_first_byte() {
        let mut raw = "x".repeat(MAX_LINE - 10);
        raw.push(' ');
        raw.push_str(VALUE.get(..1).unwrap());
        let (text, cut) = prepare(raw.as_bytes(), true, &both());
        assert!(cut);
        assert!(
            text.ends_with("x "),
            "{}",
            text.get(MAX_LINE - 20..).unwrap()
        );
    }

    #[test]
    fn a_value_longer_than_the_reader_keeps_past_the_cut_is_never_kept() {
        let long = "k".repeat(MAX_STRADDLE * 2) + "-the-key-file";
        let masked = Masked::new(Some(TOKEN), [long.as_str()]);
        assert_eq!(keep_bytes(&masked), MAX_LINE + MAX_STRADDLE);
        // Starting 100 bytes before the cut, it runs well past what a reader keeps.
        let mut line = "x ".repeat((MAX_LINE - 100) / 2);
        line.push_str(&long);
        let kept = line.get(..keep_bytes(&masked)).unwrap();
        let (text, cut) = prepare(kept.as_bytes(), true, &masked);
        assert!(cut);
        assert!(
            !text.contains('k'),
            "{}",
            text.get(text.len() - 20..).unwrap()
        );
        assert!(text.ends_with("x "));
    }

    #[test]
    fn masked_never_prints_a_secret() {
        let shown = format!("{:?}", both());
        assert_eq!(shown, "Masked(2 secrets)");
    }

    #[test]
    fn the_start_at_the_end_is_the_longest_one() {
        let naive = |value: &str, text: &str| {
            (1..value.len())
                .rev()
                .find(|&k| text.ends_with(value.get(..k).unwrap()))
                .unwrap_or(0)
        };
        let cases = [
            ("abcabd", "xxabcab"),
            // A mismatch after a start that ends with a shorter start: KMP's table at work.
            ("aaba", "aaa"),
            ("aaba", "abaaa"),
            ("abacabx", "abacabacab"),
            ("aaaa", "baaa"),
            ("aaaa", "aaaaaaa"),
            ("abab", "ababab"),
            ("abcd", "abcdx"),
            ("abcd", ""),
            ("a", "a"),
            ("xoxb-secret", "see xoxb-sec"),
        ];
        for (value, text) in cases {
            let secret = Secret::new(value, 0);
            assert_eq!(
                secret.start_at_end(text.as_bytes()),
                naive(value, text),
                "{value} in {text}"
            );
        }
    }

    #[test]
    fn each_line_of_a_multi_line_value_is_masked() {
        let key =
            "-----BEGIN KEY-----\r\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END KEY-----\nshort";
        let masked = Masked::new(None, [key]);
        for line in [
            "-----BEGIN KEY-----",
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC",
            "-----END KEY-----",
        ] {
            assert_eq!(
                prepare(line.as_bytes(), false, &masked).0,
                "armb_[redacted]"
            );
        }
        // Debug-printed on one line, its breaks escaped.
        let escaped = format!("{key:?}");
        let (text, _) = prepare(escaped.as_bytes(), false, &masked);
        assert_eq!(
            text,
            "\"armb_[redacted]\\r\\narmb_[redacted]\\narmb_[redacted]\\nshort\""
        );
        // A line under 8 bytes is left alone, as a short value is.
        assert_eq!(prepare(b"short", false, &masked).0, "short");
    }

    #[test]
    fn cross_bridge_tokens_are_masked_in_prepared_lines() {
        let other = "armb_OTHERBRIDGESECRET0123456789abcdefghijklm";
        // Plain cross-bridge token even with empty Masked.
        let (text, cut) = prepare(
            format!("Authorization: Bearer {other} ok").as_bytes(),
            false,
            &Masked::default(),
        );
        assert!(!cut);
        assert_eq!(text, "Authorization: Bearer armb_[redacted] ok");
        assert!(!text.contains("OTHERBRIDGE"));

        // Cross-bridge token split by invisible ESCAPED characters.
        let split = "arm\u{200b}b_OTHER\u{202e}SECRET123";
        let (text, _) = prepare(split.as_bytes(), false, &token());
        assert_eq!(text, "armb_[redacted]");
        assert!(!text.contains("OTHER"));

        // Cross-bridge token near MAX_LINE never leaks secret bytes and stays within MAX_LINE.
        let mut raw = "x".repeat(MAX_LINE - 10);
        raw.push_str(other);
        let (text, cut) = prepare(raw.as_bytes(), false, &Masked::default());
        assert!(cut);
        assert!(text.len() <= MAX_LINE);
        assert!(!text.contains("OTHER"));
    }
}
