//! The SDK's own log lines: one line on stderr each, `<level> <text>`, which the daemon's log
//! reads as a level word followed by the text (SPEC §7.2 captures stderr line by line).
//!
//! No secret reaches a line: the SDK never formats a token or a setting's secret, and both
//! print as redacted in `Debug`.

use std::fmt;
use std::io::Write;
use std::sync::Arc;

/// How much a line matters, as the daemon's log reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

type Sink = dyn Fn(Level, &str) + Send + Sync;

/// Where log lines go: stderr, or a sink of the caller's (tests read the lines back).
#[derive(Clone)]
pub struct Log(Arc<Sink>);

impl Log {
    /// Each line to stderr as `<level> <text>`.
    pub fn stderr() -> Self {
        Self(Arc::new(|level, text| {
            let mut err = std::io::stderr().lock();
            // A log line that can't be written has nowhere else to go.
            let _ = writeln!(err, "{level} {text}");
        }))
    }

    /// Each line to `sink`, already made one line.
    pub fn to(sink: impl Fn(Level, &str) + Send + Sync + 'static) -> Self {
        Self(Arc::new(sink))
    }

    /// Writes `text` as one line: a line break or other control character in it becomes a space,
    /// so a line can't pass for another (with a level of its own).
    pub fn line(&self, level: Level, text: impl AsRef<str>) {
        let text = text.as_ref();
        if text.chars().any(char::is_control) {
            let flat: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            (self.0)(level, &flat);
        } else {
            (self.0)(level, text);
        }
    }

    pub fn info(&self, text: impl AsRef<str>) {
        self.line(Level::Info, text);
    }

    pub fn warn(&self, text: impl AsRef<str>) {
        self.line(Level::Warn, text);
    }

    pub fn error(&self, text: impl AsRef<str>) {
        self.line(Level::Error, text);
    }
}

impl Default for Log {
    fn default() -> Self {
        Self::stderr()
    }
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Log")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_line_break_never_starts_a_line_of_its_own() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        let log = Log::to(move |level, text| seen.lock().unwrap().push(format!("{level} {text}")));
        log.warn("first\nerror forged\r\tline");
        assert_eq!(*lines.lock().unwrap(), ["warn first error forged  line"]);
    }
}
