//! The daemon's own log, through `tracing` (plan §3.1). Every line goes through
//! [`mask_all`] before it is written, so no bridge's token reaches a log (SPEC §4, §19),
//! whichever field, message or span it came in, and whichever crate wrote it.
//!
//! It goes to stderr: the journal under systemd, a terminal by hand. Under launchd stderr is a
//! file (`logs/armageddond.log` in the data folder), which nothing rotates, so [`Stderr`] keeps
//! a file it is written to within [`CAP`].

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::os::fd::AsFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use std::borrow::Cow;

use armageddon_core::token::mask_all;
use armageddon_proto::text::is_escaped;
use tracing::Level;
use tracing::subscriber::SetGlobalDefaultError;
use tracing_subscriber::fmt::MakeWriter;

/// A bridge's free text as the daemon writes it anywhere, its own log and a bridge's: cleaned
/// as a status message (SPEC §8.5), every token in it then masked, so one split by a character
/// the cleaning drops is whole when masked, and cut again, since the marker can be longer than
/// a token the first cut left part of. A cut marker hides nothing.
pub fn masked_line(text: &str) -> String {
    use armageddon_proto::limits::MAX_MESSAGE_CHARS;
    use armageddon_proto::text::cleaned;
    cleaned(
        &mask_all(&cleaned(text, MAX_MESSAGE_CHARS)),
        MAX_MESSAGE_CHARS,
    )
}

/// The subscriber the daemon logs through: one line per event, at `level` and above, written to
/// `writer` with every token masked.
pub fn subscriber<W>(level: Level, writer: W) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_target(false)
        .with_writer(Redacting(writer))
        .finish()
}

/// Installs [`subscriber`] for the whole process. Fails if one is installed already.
pub fn init<W>(level: Level, writer: W) -> Result<(), SetGlobalDefaultError>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing::subscriber::set_global_default(subscriber(level, writer))
}

/// A [`MakeWriter`] that masks tokens: each event is gathered whole, masked, and written in one
/// call, so a token split across the formatter's writes is still found.
///
/// Before the mask, every character a status message's cleaning drops (proto's `ESCAPED`) goes,
/// written as itself or as the `\u{…}` a `&str` field's or a `?` value's Debug makes of it, so a
/// token split by one is whole when masked. Line breaks and tabs stay, as the bridge's log keeps
/// them: a token split by one isn't whole there either. The cost: a log line never shows such a
/// character, nor a `\u{…}` of one written as text. The subscriber writes no ANSI colours
/// (tracing-subscriber's `ansi` feature is off), whose escape character would go too.
///
/// It covers every field, whichever place writes it. Those that carry a bridge's, a socket
/// client's or the keyring's text: the executor's `?reply` and its store errors, ingest's
/// request path (decoded first, [`crate::ingest`]), a scan id, a hello's address in a client's
/// error, a schema locator's error, an API client's version and method, the keyring's words.
pub struct Redacting<W>(pub W);

impl<'a, W: MakeWriter<'a>> MakeWriter<'a> for Redacting<W> {
    type Writer = RedactingWriter<W::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.0.make_writer(),
            buffer: Vec::new(),
        }
    }
}

/// One event's text, held until it is complete.
pub struct RedactingWriter<W: Write> {
    inner: W,
    buffer: Vec<u8>,
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    /// Nothing goes out before the event is whole: a flush mid-event would let half a token
    /// through unmasked.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buffer);
        let text = without_escaped(&text);
        // A log that can't be written has nowhere to say so.
        let _ = self.inner.write_all(mask_all(&text).as_bytes());
        let _ = self.inner.flush();
    }
}

/// Whether a status message's cleaning drops `c` (proto's `ESCAPED`), but for line breaks and
/// tabs, which it makes a space of.
fn dropped(c: char) -> bool {
    is_escaped(c)
        && !matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
}

/// `text` without the characters [`dropped`] says go, nor the `\u{…}` or `\0` Debug writes
/// for them. The `\n`, `\t` and `\r` it writes for a line break or a tab stay.
pub(crate) fn without_escaped(text: &str) -> Cow<'_, str> {
    if !text.contains("\\u{") && !text.contains("\\0") && !text.chars().any(dropped) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        // NUL's Debug form: never text worth keeping, and `\0` would end a token's mask.
        if let Some(after) = rest.strip_prefix("\\0") {
            rest = after;
            continue;
        }
        if c == '\\'
            && let Some(after) = rest.strip_prefix("\\u{")
            && let Some(end) = after.find('}').filter(|&end| end <= 6)
            && let Some(code) = after.get(..end)
            && let Some(escaped) = u32::from_str_radix(code, 16).ok().and_then(char::from_u32)
            && dropped(escaped)
        {
            rest = after.get(end + 1..).unwrap_or_default();
            continue;
        }
        if !dropped(c) {
            out.push(c);
        }
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    Cow::Owned(out)
}

/// How large a log file may grow, and what is kept when it passes that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cap {
    /// Past this many bytes, the file is cut.
    pub limit: u64,
    /// How much of its end is kept, from its first whole line.
    pub keep: u64,
    /// The size is looked at once every this many events, and once at start.
    pub every: u32,
}

const MIB: u64 = 1024 * 1024;

/// The daemon's: past 8 MiB, the newest 1 MiB is kept.
pub const CAP: Cap = Cap {
    limit: 8 * MIB,
    keep: MIB,
    every: 256,
};

/// Where a launchd agent's stderr goes, under the default data folder.
pub const AGENT_LOG: &str = "logs/armageddond.log";

/// The daemon's stderr, as its log writes to it. When stderr is a regular file the daemon can
/// read back, it's kept within a [`Cap`]: the newest part kept, from a whole line, then a line
/// saying it was cut. A terminal, a pipe or the journal is written as it is.
pub struct Stderr(Option<Mutex<LogFile>>);

impl Stderr {
    /// This process's stderr. `known` lists where its file may be, for a system without
    /// `/proc/self/fd` (macOS): the file is read back only when it is the same file as stderr.
    pub fn new(known: &[PathBuf]) -> Self {
        let file = io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .ok()
            .and_then(|fd| LogFile::open(File::from(fd), known, CAP));
        Self(file.map(Mutex::new))
    }
}

impl<'a> MakeWriter<'a> for Stderr {
    type Writer = StderrWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        StderrWriter(self.0.as_ref())
    }
}

/// One event's way out: stderr, or its file.
pub struct StderrWriter<'a>(Option<&'a Mutex<LogFile>>);

impl Write for StderrWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0 {
            None => io::stderr().write(buf),
            Some(file) => {
                let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
                file.writer.write_all(buf)?;
                file.events += 1;
                if file.events >= file.cap.every {
                    // A log that can't be cut is still written; it has nowhere to say so.
                    let _ = file.check();
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.0 {
            None => io::stderr().flush(),
            Some(_) => Ok(()),
        }
    }
}

/// A log file: written through stderr's own descriptor, read back through another.
struct LogFile {
    writer: File,
    reader: File,
    cap: Cap,
    events: u32,
}

impl LogFile {
    /// `writer` kept within `cap`, if it's a regular file found again at `/proc/self/fd/2` or
    /// one of `known`, to read back. It's cut at once if it's past the limit already.
    fn open(writer: File, known: &[PathBuf], cap: Cap) -> Option<Self> {
        let meta = writer.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let same = |reader: &File| {
            reader
                .metadata()
                .is_ok_and(|m| m.dev() == meta.dev() && m.ino() == meta.ino())
        };
        let reader = std::iter::once(PathBuf::from("/proc/self/fd/2"))
            .chain(known.iter().cloned())
            .filter_map(|path| File::open(path).ok())
            .find(same)?;
        let mut file = Self {
            writer,
            reader,
            cap,
            events: 0,
        };
        let _ = file.check();
        Some(file)
    }

    /// Past the limit, the file becomes its newest `keep` bytes from their first whole line,
    /// then a line saying so.
    fn check(&mut self) -> io::Result<()> {
        self.events = 0;
        let len = self.writer.metadata()?.len();
        if len <= self.cap.limit {
            return Ok(());
        }
        // One byte before the kept part, to tell whether it starts a line.
        let from = len.saturating_sub(self.cap.keep.saturating_add(1));
        self.reader.seek(SeekFrom::Start(from))?;
        let mut tail = Vec::new();
        (&mut self.reader)
            .take(self.cap.keep.saturating_add(1))
            .read_to_end(&mut tail)?;
        let kept = tail
            .iter()
            .position(|b| *b == b'\n')
            .and_then(|end| tail.get(end + 1..))
            .unwrap_or_default();
        self.writer.set_len(0)?;
        // For a descriptor not in append mode (`2>file` by hand), so what follows starts here.
        self.writer.seek(SeekFrom::Start(0))?;
        self.writer.write_all(kept)?;
        let note = format!(
            // Microseconds, as the formatter's own lines have.
            "{:.6}  INFO the log passed {}: what's above is its newest {}, and the rest was removed\n",
            jiff::Timestamp::now(),
            size(self.cap.limit),
            size(self.cap.keep),
        );
        self.writer.write_all(note.as_bytes())
    }
}

fn size(bytes: u64) -> String {
    if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_token_split_across_writes_is_masked() {
        let capture = Capture::default();
        let make = Redacting(move || capture.clone());
        let token = armageddon_core::token::Token::generate().unwrap();
        let (a, b) = token.expose().split_at(20);
        {
            let mut writer = make.make_writer();
            writer.write_all(b"token=").unwrap();
            writer.write_all(a.as_bytes()).unwrap();
            writer.flush().unwrap();
            writer.write_all(b.as_bytes()).unwrap();
            writer.write_all(b" end\n").unwrap();
        }
        let Redacting(make) = make;
        let written = String::from_utf8(make().0.lock().unwrap().clone()).unwrap();
        assert_eq!(written, "token=armb_[redacted] end\n");
    }

    #[test]
    fn every_field_message_and_span_is_masked() {
        let capture = Capture::default();
        let sink = capture.clone();
        let token = armageddon_core::token::Token::generate().unwrap();
        let t = token.expose();
        tracing::subscriber::with_default(subscriber(Level::INFO, move || sink.clone()), || {
            let span = tracing::info_span!("push", header = t);
            let _entered = span.enter();
            tracing::info!(path = %format!("/v1/{t}"), "got {t}");
            tracing::warn!(?token, debug = ?t, "debug");
        });
        let written = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(written.contains("armb_[redacted]"), "{written}");
        assert!(!written.contains(t.get(5..).unwrap()), "{written}");
        assert_eq!(written.lines().count(), 2, "{written}");
    }

    /// What the subscriber writes of `log`, which logs a token split by U+200B after its
    /// `armb_` and three more characters; and the token's tail past the split.
    fn split_token_logged(log: impl FnOnce(&str)) -> (String, String) {
        let capture = Capture::default();
        let sink = capture.clone();
        let token = armageddon_core::token::Token::generate().unwrap();
        let (head, tail) = token.expose().split_at(8);
        let split = format!("{head}\u{200B}{tail}");
        tracing::subscriber::with_default(subscriber(Level::INFO, move || sink.clone()), || {
            log(&split);
        });
        let written = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        (written, tail.to_owned())
    }

    fn assert_masked_whole((written, tail): (String, String)) {
        assert!(!written.contains(&tail), "{written}");
        assert!(written.contains("armb_[redacted]"), "{written}");
        assert_eq!(written.lines().count(), 1, "{written}");
    }

    #[test]
    fn a_token_split_in_the_message_is_masked_whole() {
        assert_masked_whole(split_token_logged(|t| tracing::info!("got {t}")));
    }

    #[test]
    fn a_token_split_in_a_str_field_is_masked_whole() {
        // Written with Debug: the U+200B arrives as `\u{200b}`.
        assert_masked_whole(split_token_logged(|t| tracing::info!(what = t, "got")));
    }

    #[test]
    fn a_token_split_in_a_display_field_is_masked_whole() {
        assert_masked_whole(split_token_logged(|t| tracing::info!(what = %t, "got")));
    }

    #[test]
    fn a_token_split_in_a_debug_value_is_masked_whole() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Reply {
            message: String,
        }
        assert_masked_whole(split_token_logged(|t| {
            let reply = Reply {
                message: format!("held under {t}"),
            };
            tracing::info!(?reply, "got");
        }));
    }

    #[test]
    fn a_token_split_in_a_span_s_field_is_masked_whole() {
        assert_masked_whole(split_token_logged(|t| {
            let span = tracing::info_span!("push", header = t);
            let _entered = span.enter();
            tracing::info!("got");
        }));
    }

    #[test]
    fn a_token_split_by_a_nul_in_a_str_field_is_masked_whole() {
        let capture = Capture::default();
        let sink = capture.clone();
        let token = armageddon_core::token::Token::generate().unwrap();
        let (head, tail) = token.expose().split_at(8);
        let split = format!("{head}\0{tail}");
        tracing::subscriber::with_default(subscriber(Level::INFO, move || sink.clone()), || {
            tracing::info!(path = split.as_str(), "got");
        });
        let written = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert_masked_whole((written, tail.to_owned()));
    }

    #[test]
    fn line_breaks_and_tabs_stay_and_other_escapes_go() {
        assert_eq!(without_escaped("a\tb\nc"), "a\tb\nc");
        assert_eq!(without_escaped("a\u{200B}b\u{7}c"), "abc");
        assert_eq!(
            without_escaped("x \\u{200b} \\u{9} \\u{41} \\u{zz}"),
            "x  \\u{9} \\u{41} \\u{zz}"
        );
        assert_eq!(without_escaped("a\\0b \\n \\t \\r"), "ab \\n \\t \\r");
        assert!(matches!(without_escaped("plain"), Cow::Borrowed(_)));
    }

    const SMALL: Cap = Cap {
        limit: 1000,
        keep: 300,
        every: 1,
    };

    fn line(n: usize) -> String {
        format!("line {n:04} {}\n", "x".repeat(20 + n % 7))
    }

    /// A log file as launchd opens one (append) or as `2>file` does (not), with its reader.
    fn log_file(append: bool) -> (tempfile::TempDir, PathBuf, LogFile) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("armageddond.log");
        let writer = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&path)
            .unwrap();
        let file = LogFile::open(writer, std::slice::from_ref(&path), SMALL).unwrap();
        (folder, path, file)
    }

    fn write_lines(file: LogFile, lines: std::ops::Range<usize>) -> Mutex<LogFile> {
        let file = Mutex::new(file);
        for n in lines {
            StderrWriter(Some(&file))
                .write_all(line(n).as_bytes())
                .unwrap();
        }
        file
    }

    #[test]
    fn past_its_limit_a_file_keeps_its_newest_lines_then_says_so() {
        for append in [true, false] {
            let (_folder, path, file) = log_file(append);
            let _file = write_lines(file, 0..60);
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains('\0'), "append {append}: {text:?}");
            let lines: Vec<&str> = text.lines().collect();
            let note = lines
                .iter()
                .position(|l| l.contains("the log passed"))
                .unwrap();
            assert!(
                lines.get(note).unwrap().ends_with(
                    "INFO the log passed 1000 bytes: what's above is its newest 300 bytes, and the rest was removed"
                ),
                "{text}"
            );
            // Its time to the microsecond, as the formatter's lines have: 2026-12-16T10:00:00.123456Z.
            let time = lines.get(note).unwrap().split_whitespace().next().unwrap();
            let fraction = time.split_once('.').unwrap().1;
            assert_eq!(fraction.len(), 7, "{time}");
            assert!(
                fraction.ends_with('Z') && time.parse::<jiff::Timestamp>().is_ok(),
                "{time}"
            );
            // What came before the note: whole lines, the newest, in order, at most 300 bytes.
            let kept: Vec<&str> = lines.get(..note).unwrap().to_vec();
            assert!(!kept.is_empty(), "{text}");
            let numbers: Vec<usize> = kept
                .iter()
                .map(|l| {
                    let n = l.get(5..9).unwrap().parse().unwrap();
                    assert_eq!(format!("{l}\n"), line(n), "a whole line");
                    n
                })
                .collect();
            let first = *numbers.first().unwrap();
            assert_eq!(
                numbers,
                (first..first + numbers.len()).collect::<Vec<_>>(),
                "{text}"
            );
            assert!(
                kept.iter().map(|l| l.len() + 1).sum::<usize>() <= 300,
                "{text}"
            );
            // The lines after the note are the ones written since; the file stays bounded.
            for after in lines.get(note + 1..).unwrap() {
                assert!(after.starts_with("line "), "{text}");
            }
            assert!(text.len() < 1000 + line(99).len() + 1, "{}", text.len());
            assert_eq!(*lines.last().unwrap(), line(59).trim_end(), "{text}");
        }
    }

    #[test]
    fn a_file_already_past_its_limit_is_cut_at_start() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("armageddond.log");
        let old: String = (0..100).map(line).collect();
        std::fs::write(&path, &old).unwrap();
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let _file = LogFile::open(writer, std::slice::from_ref(&path), SMALL).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() < 300 + 200, "{text}");
        assert!(text.lines().next().unwrap().starts_with("line "), "{text}");
        assert!(text.contains(line(99).as_str()), "{text}");
        assert!(
            text.lines().last().unwrap().contains("the log passed"),
            "{text}"
        );
    }

    #[test]
    fn what_isn_t_a_regular_file_is_written_as_it_is() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let writer = File::from(std::os::fd::OwnedFd::from(a));
        assert!(LogFile::open(writer, &[], SMALL).is_none());
    }

    #[test]
    fn a_file_it_can_t_find_again_isn_t_cut() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("armageddond.log");
        let elsewhere = folder.path().join("other.log");
        std::fs::write(&elsewhere, "").unwrap();
        let writer = File::create(&path).unwrap();
        assert!(LogFile::open(writer, &[elsewhere], SMALL).is_none());
    }
}
