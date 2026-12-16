//! `armctl hook`: the `PreToolUse` hook the daemon writes into every session's
//! `--settings`. It reads one call on stdin and denies it, or says nothing (agents'
//! `mcp::hook`).

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use armageddon_agents::Role;
use armageddon_agents::mcp::hook::{self, Fence, MAX_INPUT, Unreadable, Verdict};

/// How long the call may take to arrive on stdin.
const READ_TIME: Duration = Duration::from_secs(10);

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The run's role, as the daemon recorded it.
    #[arg(long)]
    role: String,
    /// The coder's worktree, as the daemon made it.
    #[arg(long)]
    worktree: Option<PathBuf>,
    /// The daemon's API socket, which Bash may not name.
    #[arg(long)]
    api_socket: Option<PathBuf>,
}

/// stdin, up to one byte past the bound, within [`READ_TIME`].
fn read_input() -> Result<Vec<u8>, Unreadable> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let r = io::stdin()
            .lock()
            .take(MAX_INPUT as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(r.map(|_| buf));
    });
    match rx.recv_timeout(READ_TIME) {
        Ok(Ok(buf)) if buf.len() > MAX_INPUT => Err(Unreadable::TooLarge),
        Ok(Ok(buf)) => Ok(buf),
        Ok(Err(_)) => Err(Unreadable::NotJson),
        Err(_) => Err(Unreadable::NotSent),
    }
}

fn verdict(args: &Args) -> Verdict {
    let Ok(role) = serde_json::from_value::<Role>(serde_json::Value::String(args.role.clone()))
    else {
        return Verdict::Deny(
            "Armageddon's hook doesn't know this run's role, so it is refused.".into(),
        );
    };
    let worktree = match &args.worktree {
        None => None,
        Some(w) => match std::fs::canonicalize(w) {
            Ok(w) => Some(w),
            Err(_) => {
                return Verdict::Deny(
                    "The run's worktree can't be found, so this call is refused.".into(),
                );
            }
        },
    };
    match read_input() {
        Err(why) => why.verdict(),
        Ok(input) => hook::judge(
            &Fence {
                role,
                worktree,
                api_socket: args.api_socket.clone(),
            },
            &input,
        ),
    }
}

pub fn run(args: Args) -> ExitCode {
    let Some(out) = verdict(&args).output() else {
        return ExitCode::SUCCESS;
    };
    let mut stdout = io::stdout().lock();
    if writeln!(stdout, "{out}")
        .and_then(|()| stdout.flush())
        .is_err()
    {
        // Exit 2 blocks the call too; its reason goes on stderr.
        let reason = out
            .pointer("/hookSpecificOutput/permissionDecisionReason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("refused");
        eprintln!("{reason}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}
