//! `armctl hook`: the `PreToolUse` hook the daemon writes into every session's
//! `--settings`. It reads one call on stdin and denies it, or says nothing (agents'
//! `mcp::hook`).

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use armageddon_agents::mcp::hook::{self, Fence, MAX_INPUT, Unreadable, Verdict};
use armageddon_agents::{AgentKind, SubagentCapability, canonical_existing};

/// How long the call may take to arrive on stdin.
const READ_TIME: Duration = Duration::from_secs(10);

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The agent's kind (`lead` or `subagent`), as the daemon recorded it.
    #[arg(long)]
    kind: String,
    /// The subagent's capability (`read_only` or `write_folders`).
    #[arg(long, default_value = "read_only")]
    capability: String,
    /// A granted writable folder, as the daemon recorded it. Repeatable.
    #[arg(long = "write-dir")]
    write_dirs: Vec<PathBuf>,
    /// A path that may never be read or touched. Repeatable.
    #[arg(long = "deny-read")]
    deny_read: Vec<PathBuf>,
    /// The daemon's API socket, which Bash and read tools may not name.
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
    let kind = match args.kind.as_str() {
        "lead" => AgentKind::Lead,
        "subagent" => AgentKind::Subagent,
        _ => {
            return Verdict::Deny(
                "Armageddon's hook doesn't know this agent's kind, so it is refused.".into(),
            );
        }
    };
    let capability = match args.capability.as_str() {
        "read_only" => SubagentCapability::ReadOnly,
        "write_folders" => SubagentCapability::WriteFolders,
        _ => {
            return Verdict::Deny(
                "Armageddon's hook doesn't know this subagent capability, so it is refused.".into(),
            );
        }
    };
    // Only canonicalize existing absolute write directories so a missing or relative
    // path can never fail open or widen permissions relative to cwd.
    let abs_write_dirs: Vec<PathBuf> = args
        .write_dirs
        .iter()
        .filter(|p| p.is_absolute())
        .cloned()
        .collect();
    let write_dirs = canonical_existing(&abs_write_dirs);
    match read_input() {
        Err(why) => why.verdict(),
        Ok(input) => hook::judge(
            &Fence {
                kind,
                capability,
                write_dirs,
                deny_read: args.deny_read.clone(),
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
