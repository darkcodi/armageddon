//! The level a bridge's log line starts with, if any (local_api's `BridgeLine::level`).
//!
//! A line may start with an RFC 3339 time, then a level: a word in any case (`WARNING` is warn),
//! bracketed or not, ending at a space, a `:` or the end; or `level=<word>`, quoted or not. The
//! recognised prefix comes off the text, so the app shows the level once. The time the line was
//! captured is what the log keeps as `at`; a time the bridge wrote goes with the prefix.

use armageddon_proto::local_api::LogLevel;
use jiff::Timestamp;

/// The line's level and its text without the recognised prefix; `(None, text)` unchanged when
/// it starts with no level.
pub fn read_level(text: &str) -> (Option<LogLevel>, &str) {
    let rest = text.trim_start();
    let rest = skip_time(rest).unwrap_or(rest);
    match level_token(rest) {
        Some((level, after)) => (Some(level), after),
        None => (None, text),
    }
}

/// The text after a leading RFC 3339 time and the spaces after it, if it starts with one.
fn skip_time(text: &str) -> Option<&str> {
    let (first, rest) = text.split_once(char::is_whitespace)?;
    first.parse::<Timestamp>().ok()?;
    Some(rest.trim_start())
}

/// A level at the start of `text`, and what follows it.
fn level_token(text: &str) -> Option<(LogLevel, &str)> {
    if let Some(value) = text.strip_prefix("level=") {
        let (word, rest) = split_word(value.strip_prefix('"').unwrap_or(value));
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        let level = word_level(word)?;
        return ends_token(rest).then(|| (level, clean(rest)));
    }
    let (inner, bracketed) = match text.strip_prefix('[') {
        Some(inner) => (inner, true),
        None => (text, false),
    };
    let (word, rest) = split_word(inner);
    let level = word_level(word)?;
    let rest = if bracketed {
        rest.strip_prefix(']')?
    } else {
        rest
    };
    ends_token(rest).then(|| (level, clean(rest)))
}

/// The leading ASCII letters of `text`, and the rest.
fn split_word(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    (
        text.get(..end).unwrap_or_default(),
        text.get(end..).unwrap_or_default(),
    )
}

/// A level word ends at the end of the line, a space or a `:`; `warn_count` is no level.
fn ends_token(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with(':')
}

/// The text after the level: one `:` and the spaces around it go.
fn clean(rest: &str) -> &str {
    let rest = rest.trim_start();
    rest.strip_prefix(':').unwrap_or(rest).trim_start()
}

fn word_level(word: &str) -> Option<LogLevel> {
    Some(match word.to_ascii_lowercase().as_str() {
        "trace" => LogLevel::Trace,
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warn" | "warning" => LogLevel::Warn,
        "error" | "err" | "fatal" | "critical" => LogLevel::Error,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_read_off_the_start_of_a_line() {
        use LogLevel::{Debug, Error, Info, Trace, Warn};
        let rows: &[(&str, Option<LogLevel>, &str)] = &[
            ("WARN rate-limited", Some(Warn), "rate-limited"),
            ("warning: rate-limited", Some(Warn), "rate-limited"),
            ("WARNING rate-limited", Some(Warn), "rate-limited"),
            ("Warn:x", Some(Warn), "x"),
            ("[error] boom", Some(Error), "boom"),
            ("[ERROR]: boom", Some(Error), "boom"),
            ("ERR boom", Some(Error), "boom"),
            ("fatal: boom", Some(Error), "boom"),
            ("CRITICAL boom", Some(Error), "boom"),
            ("info", Some(Info), ""),
            ("  INFO   started", Some(Info), "started"),
            ("debug x", Some(Debug), "x"),
            ("TRACE x", Some(Trace), "x"),
            ("2026-12-15T10:00:00Z WARN slow", Some(Warn), "slow"),
            (
                "2026-12-15T10:00:00.123456Z  INFO scan: done",
                Some(Info),
                "scan: done",
            ),
            ("2026-12-15T11:00:00+01:00 error x", Some(Error), "x"),
            ("level=info msg=started", Some(Info), "msg=started"),
            ("level=\"warn\" msg=slow", Some(Warn), "msg=slow"),
            ("2026-12-15T10:00:00Z level=error x", Some(Error), "x"),
            (
                "Error: the token was refused",
                Some(Error),
                "the token was refused",
            ),
            // No level: the text stays as written, a time included.
            ("information x", None, "information x"),
            ("warn_count=3", None, "warn_count=3"),
            ("warnings: 3", None, "warnings: 3"),
            ("[warn x", None, "[warn x"),
            ("level=loud x", None, "level=loud x"),
            ("level=info_x", None, "level=info_x"),
            (
                "2026-12-15T10:00:00Z started",
                None,
                "2026-12-15T10:00:00Z started",
            ),
            (
                "2026-13-45T10:00:00Z WARN x",
                None,
                "2026-13-45T10:00:00Z WARN x",
            ),
            ("scan finished", None, "scan finished"),
            ("", None, ""),
            ("é WARN", None, "é WARN"),
        ];
        for (text, level, rest) in rows {
            assert_eq!(read_level(text), (*level, *rest), "{text:?}");
        }
    }
}
