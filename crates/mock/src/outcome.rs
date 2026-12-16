//! What an action comes to, set ahead: in the scenario, by a flag, or queued for the next call
//! while the mock runs. And the count of the mock's own executions per key, which tests read.
//!
//! On disk, under the state folder's `mock/`:
//! - `next/<kind>/<n>.json`: one queued outcome each. [`queue`] links a finished file into its
//!   name, which fails if the name is taken, so two writers never share a name and a reader
//!   never sees half a file; the mock takes them in name order, each with a remove.
//! - `executions.json`: `{key: count}`, written durably before each execution.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use armageddon_proto::ErrorCode;
use armageddon_proto::vocab::ActionKind;

use crate::files;
use crate::scenario::error_code;

/// How an action ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done, and the world changed.
    Succeeded,
    /// Not done: the world is as it was. `retryable` is the error's: whether a new attempt
    /// might work (SPEC §12.5).
    Failed {
        code: ErrorCode,
        message: String,
        retryable: bool,
    },
    /// Done, but the answer was lost: the world changed, and the outcome is `unknown`, as when
    /// a source's reply never comes back.
    Unknown { why: String },
    /// Waits `seconds` on the SDK's clock, then ends as `then`.
    Hold { seconds: u64, then: Box<Outcome> },
    /// Ends `unknown` at once; then, `seconds` later on the SDK's clock, the mock finds out and
    /// settles it as `then`, `succeeded` or `failed` (SPEC §12.5). The world changes as `then`
    /// says: a call that will settle as succeeded is in it from the start. The wait lives in
    /// the running mock alone: a settle still waiting when the mock stops is lost, and the
    /// call stays `unknown`.
    Settle { seconds: u64, then: Box<Outcome> },
}

/// `succeeded`, `failed:<code>[:<words>]` (not retryable), `retryable:<code>[:<words>]` (failed,
/// retryable), `unknown[:<words>]`, `hold:<seconds>[:<then>]` or `settle:<seconds>:<then>`, whose
/// `then` is `succeeded`, `failed:…` or `retryable:…`.
impl FromStr for Outcome {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (head, rest) = match text.split_once(':') {
            Some((head, rest)) => (head, Some(rest)),
            None => (text, None),
        };
        match (head, rest) {
            ("succeeded", None) => Ok(Self::Succeeded),
            (head @ ("failed" | "retryable"), Some(rest)) => {
                let (code, words) = rest.split_once(':').unwrap_or((rest, ""));
                let code = error_code(code)?;
                let message = if words.is_empty() {
                    format!("the mock failed this action ({})", code.as_str())
                } else {
                    words.to_owned()
                };
                Ok(Self::Failed {
                    code,
                    message,
                    retryable: head == "retryable",
                })
            }
            ("unknown", why) => Ok(Self::Unknown {
                why: why
                    .filter(|w| !w.is_empty())
                    .unwrap_or("the mock lost the answer")
                    .to_owned(),
            }),
            ("hold", Some(rest)) => {
                let (seconds, then) = match rest.split_once(':') {
                    Some((seconds, then)) => (seconds, then.parse()?),
                    None => (rest, Self::Succeeded),
                };
                let seconds = seconds
                    .parse()
                    .map_err(|_| format!("{seconds}: hold for a whole number of seconds"))?;
                Ok(Self::Hold {
                    seconds,
                    then: Box::new(then),
                })
            }
            ("settle", Some(rest)) => {
                let (seconds, then) = rest.split_once(':').ok_or_else(|| {
                    format!(
                        "{text}: settle:<seconds>:<then>, then succeeded, failed:<code> or \
                         retryable:<code>"
                    )
                })?;
                let seconds = seconds
                    .parse()
                    .map_err(|_| format!("{seconds}: settle after a whole number of seconds"))?;
                let then: Self = then.parse()?;
                if !matches!(then, Self::Succeeded | Self::Failed { .. }) {
                    return Err(format!(
                        "{text}: an unknown is settled only as succeeded, failed:<code> or \
                         retryable:<code>"
                    ));
                }
                Ok(Self::Settle {
                    seconds,
                    then: Box::new(then),
                })
            }
            _ => Err(format!(
                "{text}: succeeded, failed:<code>[:<words>], retryable:<code>[:<words>], \
                 unknown[:<words>], hold:<seconds>[:<then>] or settle:<seconds>:<then>"
            )),
        }
    }
}

impl Outcome {
    /// How a call ends, in words: "fails with upstream_error".
    pub fn describe(&self) -> String {
        match self {
            Self::Succeeded => "succeeds".to_owned(),
            Self::Failed {
                code,
                retryable: false,
                ..
            } => format!("fails with {}", code.as_str()),
            Self::Failed {
                code,
                retryable: true,
                ..
            } => format!("fails with {}, retryable", code.as_str()),
            Self::Unknown { .. } => "ends unknown".to_owned(),
            Self::Hold { seconds, then } => format!("waits {seconds} s, then {}", then.describe()),
            Self::Settle { seconds, then } => format!(
                "ends unknown, then {} after {seconds} s if the mock still runs",
                then.describe()
            ),
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Succeeded => f.write_str("succeeded"),
            Self::Failed {
                code,
                message,
                retryable,
            } => {
                let head = if *retryable { "retryable" } else { "failed" };
                write!(f, "{head}:{}:{message}", code.as_str())
            }
            Self::Unknown { why } => write!(f, "unknown:{why}"),
            Self::Hold { seconds, then } => write!(f, "hold:{seconds}:{then}"),
            Self::Settle { seconds, then } => write!(f, "settle:{seconds}:{then}"),
        }
    }
}

fn mock_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("mock")
}

fn next_dir(state_dir: &Path, kind: &str) -> PathBuf {
    mock_dir(state_dir).join("next").join(kind)
}

/// Queues `outcome` for the next call of action `kind` to the mock keeping its state in
/// `state_dir`, after those already queued. Safe while the mock runs, and from several
/// processes at once.
pub fn queue(state_dir: &Path, kind: &str, outcome: &Outcome) -> io::Result<()> {
    // An action kind's grammar, as the loader checks it: no `.`, `..` or `/`, so the
    // file stays under `next/`.
    if let Err(e) = ActionKind::try_from(kind) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, e.to_string()));
    }
    if kind == "test.echo" {
        // The SDK performs it: it never reaches the mock.
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "test.echo always succeeds: the SDK performs it, not the mock",
        ));
    }
    let dir = next_dir(state_dir, kind);
    files::create_dir(&dir)?;
    let text = serde_json::to_vec(&outcome.to_string()).map_err(io::Error::other)?;
    // A name of this writer's own: its process, its count in the process, and the time, for
    // what a crashed writer left behind under the same process id.
    static STAGED: AtomicU64 = AtomicU64::new(0);
    let staged = stage(&text, || {
        dir.join(format!(
            "staged-{}-{}-{}",
            std::process::id(),
            STAGED.fetch_add(1, Ordering::Relaxed),
            jiff::Timestamp::now().as_nanosecond()
        ))
    })?;
    let mut n = taken_names(&dir)?.last().map_or(1, |(n, _)| n + 1);
    let linked = loop {
        // A hard link fails when the name is taken: whoever links first has it.
        match std::fs::hard_link(&staged, dir.join(format!("{n:012}.json"))) {
            Ok(()) => break Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => break Err(e),
        }
    };
    let removed = std::fs::remove_file(&staged);
    linked?;
    removed?;
    files::sync_dir(&dir)
}

/// Writes `text` to a new file, synced, under the first of `names` not taken.
fn stage(text: &[u8], mut names: impl FnMut() -> PathBuf) -> io::Result<PathBuf> {
    loop {
        let staged = names();
        match files::write_synced(&staged, text) {
            Ok(()) => return Ok(staged),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// The queued files in `dir`, by number.
fn taken_names(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let n = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(|n| n.parse::<u64>().ok());
        if let Some(n) = n {
            names.push((n, path));
        }
    }
    names.sort();
    Ok(names)
}

/// The first outcome queued for `kind`, taken off the queue. One the mock can't read is
/// dropped, with why.
pub(crate) fn take(state_dir: &Path, kind: &str) -> io::Result<Option<Result<Outcome, String>>> {
    let dir = next_dir(state_dir, kind);
    let names = match taken_names(&dir) {
        Ok(names) => names,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for (_, path) in names {
        let read = std::fs::read(&path);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        let outcome = read
            .map_err(|e| e.to_string())
            .and_then(|bytes| serde_json::from_slice::<String>(&bytes).map_err(|e| e.to_string()))
            .and_then(|text| text.parse());
        return Ok(Some(outcome));
    }
    Ok(None)
}

fn executions_file(state_dir: &Path) -> PathBuf {
    mock_dir(state_dir).join("executions.json")
}

/// How many times the mock has executed each key: calls to its own `act`, so an execution the
/// SDK let through twice shows as 2.
pub fn executions(state_dir: &Path) -> io::Result<BTreeMap<String, u32>> {
    match std::fs::read(executions_file(state_dir)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// Counts one execution of `key`, durably. The caller holds the mock's lock on the file.
pub(crate) fn count_execution(state_dir: &Path, key: &str) -> io::Result<()> {
    let mut counts = executions(state_dir)?;
    *counts.entry(key.to_owned()).or_default() += 1;
    let bytes = serde_json::to_vec_pretty(&counts).map_err(io::Error::other)?;
    files::write_durably(&executions_file(state_dir), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code that isn't one lists those there are; an empty one is named so.
    #[test]
    fn a_code_that_isnt_one_lists_the_codes() {
        let said = "failed:x".parse::<Outcome>().unwrap_err();
        assert!(
            said.starts_with("x isn't a SPEC §16 code: it is one of invalid_json, unauthorized, "),
            "{said}"
        );
        assert!(said.ends_with(", upstream_error, internal"), "{said}");
        let said = "failed:".parse::<Outcome>().unwrap_err();
        assert!(
            said.starts_with("the SPEC §16 code is missing: it is one of invalid_json, "),
            "{said}"
        );
    }

    #[test]
    fn outcomes_say_how_the_call_ends() {
        for (text, words) in [
            ("succeeded", "succeeds"),
            ("failed:upstream_error:boom", "fails with upstream_error"),
            (
                "retryable:upstream_error",
                "fails with upstream_error, retryable",
            ),
            ("unknown", "ends unknown"),
            (
                "hold:30:failed:expired",
                "waits 30 s, then fails with expired",
            ),
            (
                "settle:30:succeeded",
                "ends unknown, then succeeds after 30 s if the mock still runs",
            ),
        ] {
            assert_eq!(text.parse::<Outcome>().unwrap().describe(), words);
        }
    }

    #[test]
    fn outcomes_read_as_written_and_write_as_read() {
        for (text, outcome) in [
            ("succeeded", Outcome::Succeeded),
            (
                "failed:upstream_error:Slack answered 500",
                Outcome::Failed {
                    code: ErrorCode::UpstreamError,
                    message: "Slack answered 500".into(),
                    retryable: false,
                },
            ),
            (
                "retryable:upstream_error:Slack answered 503",
                Outcome::Failed {
                    code: ErrorCode::UpstreamError,
                    message: "Slack answered 503".into(),
                    retryable: true,
                },
            ),
            (
                "unknown:the connection dropped",
                Outcome::Unknown {
                    why: "the connection dropped".into(),
                },
            ),
            (
                "hold:30:unknown:late",
                Outcome::Hold {
                    seconds: 30,
                    then: Box::new(Outcome::Unknown { why: "late".into() }),
                },
            ),
            (
                "settle:30:failed:not_found:the thread is gone",
                Outcome::Settle {
                    seconds: 30,
                    then: Box::new(Outcome::Failed {
                        code: ErrorCode::NotFound,
                        message: "the thread is gone".into(),
                        retryable: false,
                    }),
                },
            ),
            (
                "settle:30:retryable:rate_limited:slow down",
                Outcome::Settle {
                    seconds: 30,
                    then: Box::new(Outcome::Failed {
                        code: ErrorCode::RateLimited,
                        message: "slow down".into(),
                        retryable: true,
                    }),
                },
            ),
        ] {
            assert_eq!(text.parse::<Outcome>().unwrap(), outcome);
            assert_eq!(outcome.to_string(), text);
        }
        assert_eq!(
            "hold:5".parse::<Outcome>().unwrap(),
            Outcome::Hold {
                seconds: 5,
                then: Box::new(Outcome::Succeeded)
            }
        );
        for bad in [
            "",
            "ok",
            "failed",
            "failed:nope",
            "hold:x",
            "succeeded:x",
            "settle",
            "settle:x",
            "settle:30",
            "settle:x:succeeded",
            "settle:30:unknown",
            "settle:30:hold:5",
            "settle:30:settle:5:succeeded",
        ] {
            assert!(bad.parse::<Outcome>().is_err(), "{bad}");
        }
    }

    /// One writer queues while the mock takes: every outcome is taken once, in order.
    #[test]
    fn queueing_while_the_mock_takes_loses_none() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().to_owned();
        let writer = {
            let state = state.clone();
            std::thread::spawn(move || {
                for n in 0..200 {
                    let outcome = format!("failed:upstream_error:{n}").parse().unwrap();
                    queue(&state, "message.reply", &outcome).unwrap();
                }
            })
        };
        let mut taken = Vec::new();
        while taken.len() < 200 {
            match take(&state, "message.reply").unwrap() {
                Some(outcome) => taken.push(outcome.unwrap().to_string()),
                None => std::thread::yield_now(),
            }
        }
        writer.join().unwrap();
        let expected: Vec<String> = (0..200)
            .map(|n| format!("failed:upstream_error:{n}"))
            .collect();
        assert_eq!(taken, expected);
        assert!(take(&state, "message.reply").unwrap().is_none());
    }

    /// A kind that isn't an action kind is refused, and nothing is written outside `next/`.
    #[test]
    fn a_kind_that_isnt_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for kind in ["..", ".", "", "a/b", "../x", "Message.reply"] {
            let refused = queue(dir.path(), kind, &Outcome::Succeeded).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{kind}");
        }
        let mut written = Vec::new();
        let mut folders = vec![dir.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry.path().is_dir() {
                    folders.push(entry.path());
                } else {
                    written.push(entry.path());
                }
            }
        }
        assert!(written.is_empty(), "{written:?}");
    }

    /// Outcomes queued before the mock takes any are taken in the order they were queued.
    #[test]
    fn queued_outcomes_are_taken_in_order() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..20 {
            let outcome = format!("unknown:{n}").parse().unwrap();
            queue(dir.path(), "message.reply", &outcome).unwrap();
        }
        let mut taken = Vec::new();
        while let Some(outcome) = take(dir.path(), "message.reply").unwrap() {
            taken.push(outcome.unwrap().to_string());
        }
        let expected: Vec<String> = (0..20).map(|n| format!("unknown:{n}")).collect();
        assert_eq!(taken, expected);
    }

    /// A staged name another writer holds is left alone, and the next is tried.
    #[test]
    fn a_taken_staged_name_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("staged-1");
        std::fs::write(&taken, "theirs").unwrap();
        let mut names = [taken.clone(), dir.path().join("staged-2")].into_iter();
        let staged = stage(b"mine", || names.next().unwrap()).unwrap();
        assert_eq!(staged, dir.path().join("staged-2"));
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "theirs");
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), "mine");
    }

    /// Eight writers at once, in one process, as fast as they can: each outcome is queued
    /// once, under a name of its own.
    #[test]
    fn writers_at_once_never_share_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let writers: Vec<_> = (0..8)
            .map(|w| {
                let state = dir.path().to_owned();
                std::thread::spawn(move || {
                    for n in 0..50 {
                        let outcome = format!("unknown:{w}-{n}").parse().unwrap();
                        queue(&state, "message.reply", &outcome).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let mut taken = Vec::new();
        while let Some(outcome) = take(dir.path(), "message.reply").unwrap() {
            taken.push(outcome.unwrap().to_string());
        }
        assert_eq!(taken.len(), 400);
        taken.sort();
        taken.dedup();
        assert_eq!(taken.len(), 400);
    }
}
