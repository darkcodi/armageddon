//! The bridge under check, when the checker starts it (`--command`): its environment, its
//! folder, its log, and its end.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::process::{Child, Command};

/// How much of a log's end is read for its last line.
const TAIL_BYTES: u64 = 64 * 1024;
/// The most characters of a log line a report shows.
pub(crate) const TAIL_CHARS: usize = 200;

/// The bridge's log as it grows, a whole line at a time: what the checker waits on beside a
/// hello and the bridge's end.
pub(crate) struct LogWatch {
    path: PathBuf,
    read: u64,
    /// The end of what was read that isn't a whole line yet.
    partial: Vec<u8>,
}

impl LogWatch {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            read: 0,
            partial: Vec::new(),
        }
    }

    /// The SDK's refusal of the bridge's own hello, if a whole line of it came since the last
    /// look: the line's message, as [`log_tail`] gives a line. Reads at most [`TAIL_BYTES`] a
    /// look.
    pub(crate) fn refused_hello(&mut self) -> Option<String> {
        let mut file = std::fs::File::open(&self.path).ok()?;
        file.seek(SeekFrom::Start(self.read)).ok()?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
        self.read += bytes.len() as u64;
        self.partial.extend_from_slice(&bytes);
        let mut found = None;
        while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            if found.is_none() {
                found = refusal(&line);
            }
        }
        // A line that long without its end is no line of the SDK's.
        if self.partial.len() as u64 > TAIL_BYTES {
            self.partial.clear();
        }
        found
    }
}

/// `line`'s message, if it is the SDK's refusal of its own hello: an `error` line whose message
/// begins with [`armageddon_bridge::HELLO_REFUSED`], never one that quotes the words later on.
fn refusal(line: &[u8]) -> Option<String> {
    let text = armageddon_proto::text::cleaned(
        &without_sequences(&String::from_utf8_lossy(line)),
        usize::MAX,
    );
    let message = text.strip_prefix("error ")?;
    message
        .starts_with(armageddon_bridge::HELLO_REFUSED)
        .then(|| armageddon_proto::text::cleaned(message, TAIL_CHARS))
}

/// The bridge's process. It is ended when dropped, if the checker hasn't ended it.
pub(crate) struct Started {
    child: Option<Child>,
    log: PathBuf,
}

impl Started {
    /// Starts `command` (a program and its arguments) as the daemon would (SPEC §7.2): from an
    /// empty environment, with what the daemon passes of its own and then SPEC's five
    /// `ARMAGEDDON_*` (`env`), in its state folder, its output in `log` (0600, as the daemon's
    /// files).
    pub(crate) fn start(
        command: &[String],
        env: &[(&'static str, String)],
        state_dir: &Path,
        log: &Path,
    ) -> std::io::Result<Self> {
        let Some((program, args)) = command.split_first() else {
            return Err(std::io::Error::other("--command is empty"));
        };
        let out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(log)?;
        let err = out.try_clone()?;
        // The daemon's own rule. A variable that isn't text is passed by no one.
        let inherited = armageddon_core::bridge_run::env::inherited(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .envs(inherited)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            // As the daemon starts a bridge with no folder of its own (supervisor/run.rs).
            .current_dir(state_dir)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            child: Some(child),
            log: log.to_owned(),
        })
    }

    /// Where its output goes.
    pub(crate) fn log(&self) -> &Path {
        &self.log
    }

    /// When it ends by itself, how. Never, if that can't be known.
    pub(crate) async fn exited(&mut self) -> ExitStatus {
        match self.child.as_mut() {
            Some(child) => match child.wait().await {
                Ok(status) => status,
                Err(_) => std::future::pending().await,
            },
            None => std::future::pending().await,
        }
    }

    /// `SIGTERM`, then `SIGKILL` after 5 s (SPEC §7.2's grace is 10 s; the checker has no
    /// state of the bridge's to keep).
    pub(crate) async fn stop(mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            terminate(pid);
        }
        if tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

/// How a process ended, in words: "exit status 78", "killed by signal 9".
pub(crate) fn said(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit status {code}"),
        (None, Some(signal)) => format!("killed by signal {signal}"),
        (None, None) => status.to_string(),
    }
}

/// The last line of the log at `path` with something in it, without its level word, its
/// escape sequences and control characters, cut to [`TAIL_CHARS`]: a bridge's own text, made
/// safe for a terminal. `None` when the log is empty or can't be read.
pub(crate) fn log_tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text
        .split('\n')
        .map(|l| armageddon_proto::text::cleaned(&without_sequences(l), usize::MAX))
        .rfind(|l| !l.is_empty())?;
    let line = ["error ", "warn ", "info ", "debug ", "trace "]
        .iter()
        .find_map(|level| line.strip_prefix(level))
        .unwrap_or(&line);
    Some(armageddon_proto::text::cleaned(line, TAIL_CHARS))
}

/// `line` without terminal escape sequences: CSI (`ESC [ … final`), OSC (`ESC ] … BEL` or
/// `ESC \`) and the two-character ones. What is left of control characters, `cleaned` drops.
fn without_sequences(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                // Parameters and intermediates, up to the final byte.
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[allow(unsafe_code)]
fn terminate(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: kill(2) takes no pointers; the pid is of the child this checker started and
    // still holds, so it can't have been reused.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_logs_last_line_comes_without_its_level_escapes_or_controls_and_cut() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("bridge.log");
        std::fs::write(&log, "").unwrap();
        assert_eq!(log_tail(&log), None);
        std::fs::write(
            &log,
            "info listening\n\u{1b}[31merror\u{1b}[0m hello is \u{1b}]0;title\u{7}invalid:\u{1b}[2J \
             scopes[0].label\u{7}\u{8}: holds U+202E\r\n\n  \n",
        )
        .unwrap();
        assert_eq!(
            log_tail(&log).unwrap(),
            "hello is invalid: scopes[0].label: holds U+202E"
        );
        std::fs::write(&log, format!("warn {}\n", "x".repeat(500))).unwrap();
        let cut = log_tail(&log).unwrap();
        assert_eq!(cut.chars().count(), TAIL_CHARS);
        assert!(cut.ends_with('…'));
        // A long log: only its end is read.
        let mut long = "y".repeat(200_000);
        long.push_str("\nerror the end\n");
        std::fs::write(&log, long).unwrap();
        assert_eq!(log_tail(&log).unwrap(), "the end");
    }

    /// The SDK's refusal of its own hello ends the wait, a whole line at a time; an error that
    /// quotes the words, or another level, doesn't.
    #[test]
    fn the_watch_finds_the_sdks_refusal_of_its_own_hello_only() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bridge.log");
        std::fs::write(&path, "").unwrap();
        let mut watch = LogWatch::new(&path);
        assert_eq!(watch.refused_hello(), None);
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        log.write_all(
            b"info listening on http://127.0.0.1:1\n\
              error the daemon said: hello is invalid: no\n\
              warn hello is invalid: scopes[0].label: not an error\n",
        )
        .unwrap();
        assert_eq!(watch.refused_hello(), None);
        log.write_all(b"error hello is invalid: scopes[0].la")
            .unwrap();
        assert_eq!(watch.refused_hello(), None, "half a line");
        log.write_all(
            b"bel: holds U+202E, which hides or reorders what is shown\r\n\
              error hello is invalid: scopes[1].label: second\n",
        )
        .unwrap();
        assert_eq!(
            watch.refused_hello().unwrap(),
            "hello is invalid: scopes[0].label: holds U+202E, which hides or reorders what is shown"
        );
        assert_eq!(watch.refused_hello(), None, "each line once");
    }
}
