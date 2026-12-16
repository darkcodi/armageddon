//! Open live and Hand back (plan §3.5): you drive a session in a terminal of the app's own while
//! the agent pauses, then hand it back.
//!
//! 1. `agents.open_live`: the daemon parks its driver (interrupt, then stop), marks the
//!    session `live` and answers a [`LiveHandover`]: what to run to resume the session.
//! 2. The app runs `program` itself, directly and with no shell, so the pid it gets is
//!    claude's. It clears its environment and gives the process exactly `env`, plus its
//!    terminal's own `TERM` and `COLORTERM`, in `cwd`.
//! 3. `agents.live_started` at once, with that pid: the daemon gives it to the run's MCP
//!    endpoint, which takes a connection only from a child of that pid (M6-mcp's parent
//!    check). No pid within the endpoint's deadline closes the endpoint.
//! 4. Hand back: the app ends its claude (SIGTERM, then SIGKILL after a grace) and calls
//!    `agents.hand_back`. The daemon resumes the session headless only once the live run's
//!    endpoint connection has closed, so a session never has two drivers. The app's
//!    connection closing is a Hand back for every session it holds live.
//! 5. After the daemon restarts, a live session stays live: the daemon can't tell whether the
//!    app's claude still runs. The app's next connection holds every live session. It hands
//!    back at once each one whose terminal it no longer holds, naming the `live` in its state,
//!    and keeps the rest. Their MCP tools are gone until Hand back, which then resumes
//!    headless at once, since no live endpoint is left to wait for. Its connection closing
//!    hands back the rest, as above.
//!
//! The first time a worktree is opened live, Claude Code asks the person whether they trust it,
//! in the terminal. The daemon never writes `~/.claude.json`.

use serde::{Deserialize, Serialize};

use crate::error::Problem;

use crate::local_api::ids::{LiveId, SessionId};
use crate::local_api::proposals::done;

/// A handover's arguments.
pub const MAX_ARGS: usize = 64;
/// A handover's arguments in all, in bytes.
pub const MAX_ARGS_BYTES: usize = 256 * 1024;
/// A handover's environment, in variables.
pub const MAX_ENV: usize = 512;
/// A handover's environment, its names and values together, in bytes.
pub const MAX_ENV_BYTES: usize = 1024 * 1024;
/// A path in a handover, in bytes.
pub const MAX_PATH_BYTES: usize = 4_096;

/// `agents.open_live`: `conflict` while it is live already (one driver at a time) or queued;
/// `unavailable` when its driver didn't stop in time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenLive {
    pub session: SessionId,
}

/// What the app runs to resume a session in its terminal: `claude --resume <its id>` with the
/// role's flags again and `--permission-mode default`.
///
/// **No secret is in it.** The run's MCP endpoint secret is in a file the daemon wrote for
/// this run alone, 0600 in a 0700 folder, named in `args` by its path (`--mcp-config <path>`);
/// the daemon deletes it once `armctl mcp` connects, or when the endpoint's deadline passes.
/// The run's settings (`--settings <path>`) hold no secret: their hooks are the coder's fence,
/// so that file stays for the run's whole life and goes when the run ends, since Claude Code
/// may read it again mid-run.
///
/// **The environment** is exactly what the session's headless runs get, by the agents' env
/// rule: the daemon's own, less every `CLAUDE*` but `CLAUDE_CONFIG_DIR`, less the daemon's
/// and Armada's own, less whatever is credential-like (`*_TOKEN`, `*_SECRET`, `*_PASSWORD`,
/// `*_API_KEY`, `SSH_AUTH_SOCK`, …), plus the `CLAUDE_CODE_DISABLE_*` it sets. So a session
/// runs live as it runs headless: the same `LANG`, `USER`, `TMPDIR`, `CARGO_HOME`. The app
/// adds only its terminal's `TERM` and `COLORTERM`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveHandover {
    /// This time live: `agents.live_started` and `agents.hand_back` name it.
    pub live: LiveId,
    /// The claude the daemon runs, as an absolute path.
    pub program: String,
    pub args: Vec<String>,
    /// The session's folder: the coder's and the reviewer's worktree, or its run folder.
    pub cwd: String,
    /// `[name, value]` pairs.
    pub env: Vec<(String, String)>,
}

impl LiveHandover {
    /// Within its bounds, with no NUL anywhere, each name a variable's name, and absolute
    /// paths: what the daemon checks before it answers, and the app before it runs it.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        path(&mut problems, "program", &self.program);
        path(&mut problems, "cwd", &self.cwd);
        if self.args.len() > MAX_ARGS {
            problems.push(Problem::new(
                "args",
                format!("at most {MAX_ARGS} arguments"),
            ));
        }
        if self.args.iter().map(String::len).sum::<usize>() > MAX_ARGS_BYTES {
            problems.push(Problem::new(
                "args",
                format!("at most {MAX_ARGS_BYTES} bytes in all"),
            ));
        }
        for (i, arg) in self.args.iter().enumerate() {
            if arg.contains('\0') {
                problems.push(Problem::new(format!("args.{i}"), "no NUL"));
            }
        }
        if self.env.len() > MAX_ENV {
            problems.push(Problem::new("env", format!("at most {MAX_ENV} variables")));
        }
        if self
            .env
            .iter()
            .map(|(n, v)| n.len() + v.len())
            .sum::<usize>()
            > MAX_ENV_BYTES
        {
            problems.push(Problem::new(
                "env",
                format!("at most {MAX_ENV_BYTES} bytes in all"),
            ));
        }
        for (i, (name, value)) in self.env.iter().enumerate() {
            if !variable(name) {
                problems.push(Problem::new(
                    format!("env.{i}.0"),
                    "a name of letters, digits and `_`, not starting with a digit",
                ));
            }
            if value.contains('\0') {
                problems.push(Problem::new(format!("env.{i}.1"), "no NUL"));
            }
        }
        done(problems)
    }
}

fn path(problems: &mut Vec<Problem>, at: &str, path: &str) {
    if !path.starts_with('/') {
        problems.push(Problem::new(at, "an absolute path"));
    }
    if path.len() > MAX_PATH_BYTES {
        problems.push(Problem::new(at, format!("at most {MAX_PATH_BYTES} bytes")));
    }
    if path.contains('\0') {
        problems.push(Problem::new(at, "no NUL"));
    }
}

fn variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `agents.live_started`: the pid of the claude the app started for `live`. `conflict` for a
/// `live` that isn't the session's current one, or once a pid was given; answers `{}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveStarted {
    pub session: SessionId,
    pub live: LiveId,
    /// Never 0 or 1.
    pub pid: u32,
}

impl LiveStarted {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.pid < 2 {
            problems.push(Problem::new("pid", "a process's pid, 2 or more"));
        }
        done(problems)
    }
}

/// `agents.hand_back`: the session goes back to the daemon, which resumes it headless once
/// the live claude has ended. `conflict` for a `live` that isn't the session's current one.
/// Answers the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandBack {
    pub session: SessionId,
    pub live: LiveId,
}
