//! Noninteractive Claude Code transport. No workspace content goes on
//! argv. A Lead also gets its app-generated session UUID.
use serde_json::Value;
use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const MAX_INPUT: usize = 512 * 1024;
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
const MAX_STDERR: usize = 32 * 1024;
const IO_ERROR: &str = "Lost communication with Claude Code. Check the installation and retry.";
const FAILED: &str = "Claude Code failed. Check your Claude login, CLI version and usage limits.";
const INVALID: &str = "Claude Code returned an invalid or incomplete result. Retry this turn.";
pub(crate) const NOT_STARTED: &str =
    "Could not start claude. Install Claude Code on PATH and sign in.";
pub(crate) const TIMED_OUT: &str = "Claude Code timed out. Retry this turn.";
pub(crate) const MISSING_SESSION: &str = "Claude Code could not find the Lead transcript.";

/// Use only for a child started with CommandExt::process_group(0).
pub(crate) struct Managed(pub(crate) Child);

impl Drop for Managed {
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Terminate the child's whole process group")]
        // SAFETY: kill accepts integer arguments. process_group(0) made the
        // child the leader, so its negated PID targets that process group.
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL)
        };
        let _ = self.0.wait();
    }
}

pub(crate) fn nonblocking(pipe: &impl AsRawFd) -> Result<(), String> {
    let fd = pipe.as_raw_fd();
    #[expect(unsafe_code, reason = "Set nonblocking mode on a child pipe")]
    // SAFETY: the borrowed pipe keeps fd live. F_GETFL takes no third
    // argument and F_SETFL takes the modified flags as a C int.
    let failed = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
    };
    if failed {
        return Err(IO_ERROR.into());
    }
    Ok(())
}

pub(crate) fn pending(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

pub(super) struct Session {
    pub id: uuid::Uuid,
    pub resume_after: Option<crate::domain::Id>,
    pub directory: std::path::PathBuf,
}

pub(super) struct Turn<'a> {
    pub session: Option<&'a Session>,
    pub files: Option<&'a super::files::Snapshot>,
    pub executable: &'a OsStr,
    pub system: &'a str,
    pub schema: &'a Value,
    pub input: &'a [u8],
    pub timeout: Duration,
}

pub(super) fn invoke(
    turn: Turn<'_>,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(&str),
) -> Result<Value, String> {
    let Turn {
        session,
        files,
        executable,
        system,
        schema,
        input,
        timeout,
    } = turn;
    if input.len() > MAX_INPUT {
        return Err("This turn exceeds the Claude Code input limit of 512 KiB.".into());
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let work =
        tempfile::tempdir().map_err(|_| "Could not create an isolated working directory.")?;
    let mut command = super::cli::signed_in(executable, work.path())?;
    let tools = files.map_or(&[][..], |f| f.tools);
    let tool_list = tools.join(",");
    command
        .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
        .current_dir(work.path())
        .args([
            "--print",
            "--restricted",
            "--safe-mode",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-chrome",
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--tools",
            &tool_list,
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--system-prompt",
            system,
            "--json-schema",
            &schema.to_string(),
        ]);
    if let Some(files) = files {
        command.args(["--allowedTools", &tool_list]);
        if session.is_some() {
            // A Lead must retain its stable transcript directory across turns.
            command.arg("--add-dir").arg(&files.root);
        } else {
            command.current_dir(&files.root);
        }
    }
    let session_id = if let Some(s) = session {
        let id = s.id.to_string();
        // Claude indexes transcripts by project directory. Keep a private,
        // stable cwd for this stream, with a disposable TMPDIR on every turn.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&s.directory)
            .map_err(|_| "Could not create the Lead session directory.")?;
        command
            .current_dir(&s.directory)
            .args([
                "--autocompact",
                "auto",
                "--settings",
                r#"{"autoMemoryEnabled":false}"#,
            ])
            .arg(if s.resume_after.is_some() {
                "--resume"
            } else {
                "--session-id"
            })
            .arg(&id);
        Some(id)
    } else {
        command.arg("--no-session-persistence");
        None
    };
    let mut line = Vec::new();
    let mut result = None;
    exchange(
        &mut command,
        input,
        cancelled,
        timeout,
        MAX_OUTPUT,
        true,
        |chunk| {
            for bytes in chunk.split_inclusive(|b| *b == b'\n') {
                line.extend_from_slice(bytes);
                if bytes.ends_with(b"\n") {
                    record(
                        &line,
                        session_id.as_deref(),
                        tools,
                        &mut result,
                        &mut progress,
                    )?;
                    line.clear();
                }
            }
            Ok(())
        },
    )?;
    record(
        &line,
        session_id.as_deref(),
        tools,
        &mut result,
        &mut progress,
    )?;
    result.ok_or_else(|| INVALID.into())
}

// Shared by Git plumbing. The caller builds the exact argv and allowlist of
// inherited variables and supplies its own output and elapsed-time limits.
pub(crate) fn pump(
    command: &mut Command,
    input: &[u8],
    cancelled: &AtomicBool,
    timeout: Duration,
    limit: usize,
    consume: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    exchange(command, input, cancelled, timeout, limit, false, consume)
}

// With `explain`, a failed exit is told by what the child wrote to stderr.
fn exchange(
    command: &mut Command,
    mut input: &[u8],
    cancelled: &AtomicBool,
    timeout: Duration,
    limit: usize,
    explain: bool,
    mut consume: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let start = Instant::now();
    let child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if explain {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .map_err(|_| NOT_STARTED)?;
    let mut child = Managed(child);
    let mut stdin = child.0.stdin.take();
    let mut stdout = child.0.stdout.take().ok_or(IO_ERROR)?;
    let mut stderr = child.0.stderr.take();
    nonblocking(stdin.as_ref().ok_or(IO_ERROR)?)?;
    nonblocking(&stdout)?;
    if let Some(pipe) = &stderr {
        nonblocking(pipe)?;
    }

    // Pump both pipes without blocking, including when a hung child never
    // reads the prompt. Poll cancellation even during a flood of output.
    let mut count = 0;
    let mut buf = [0; 16384];
    let mut eof = false;
    let mut said = Vec::new();
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        if start.elapsed() >= timeout {
            return Err(TIMED_OUT.into());
        }
        if let Some(pipe) = &mut stdin {
            match pipe.write(input) {
                Ok(n) => input = &input[n..],
                Err(e) if pending(&e) => (),
                // It ends without reading on. Its output still says why.
                Err(_) if explain => drop(stdin.take()),
                Err(_) => return Err(FAILED.into()),
            }
            if input.is_empty() {
                stdin.take();
            }
        }
        match stdout.read(&mut buf) {
            Ok(0) => eof = true,
            Ok(n) => {
                count += n;
                if count > limit {
                    return Err("Claude Code exceeded the output limit.".into());
                }
                consume(&buf[..n])?;
                continue;
            }
            Err(e) if pending(&e) => (),
            Err(_) => return Err(IO_ERROR.into()),
        }
        let ended = if eof {
            child.0.try_wait().map_err(|_| IO_ERROR)?
        } else {
            None
        };
        if let Some(pipe) = &mut stderr {
            // Bounded, for a process left behind that goes on writing.
            for _ in 0..8 {
                let Ok(n @ 1..) = pipe.read(&mut buf) else {
                    break;
                };
                said.extend_from_slice(&buf[..n]);
                let old = said.len().saturating_sub(MAX_STDERR);
                said.drain(..old);
            }
        }
        if let Some(status) = ended {
            if status.success() && input.is_empty() {
                return Ok(());
            }
            return Err(if explain {
                let said = String::from_utf8_lossy(&said);
                super::failure::exited(status.code(), status.signal(), &said)
            } else {
                FAILED.into()
            });
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn record(
    line: &[u8],
    session_id: Option<&str>,
    tools: &[&str],
    result: &mut Option<Value>,
    progress: &mut impl FnMut(&str),
) -> Result<(), String> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    let mut event: Value = serde_json::from_slice(line).map_err(|_| INVALID)?;
    match event["type"].as_str() {
        Some("system") if event["subtype"] == "init" => {
            if session_id.is_some_and(|id| event["session_id"] != id) {
                return Err(INVALID.into());
            }
            let announced = event["tools"].as_array().ok_or(INVALID)?;
            if announced.len() != tools.len() + 1
                || !tools
                    .iter()
                    .chain(&["StructuredOutput"])
                    .all(|name| announced.iter().any(|item| item == name))
                || event["mcp_servers"] != serde_json::json!([])
            {
                return Err(
                    "Claude Code reported unexpected tools. Update the CLI and retry.".into(),
                );
            }
        }
        Some("stream_event") => {
            let delta = &event["event"]["delta"];
            if let Some(text) = delta["text"]
                .as_str()
                .or_else(|| delta["partial_json"].as_str())
            {
                progress(text);
            }
        }
        Some("result") => {
            if result.is_some() {
                return Err(INVALID.into());
            }
            if event["startup_failure_reason"] == "resume_target_not_found"
                && event["is_error"] == true
                && event["num_turns"] == 0
                && session_id.is_some_and(|id| event["session_id"] == id)
            {
                return Err(MISSING_SESSION.into());
            }
            if event["subtype"] != "success" || event["is_error"] != false {
                let errors = event["errors"].as_array().into_iter().flatten();
                let said: Vec<_> = std::iter::once(&event["result"])
                    .chain(errors)
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect();
                let subtype = event["subtype"].as_str().unwrap_or_default();
                return Err(super::failure::turn(&said, subtype));
            }
            if session_id.is_some_and(|id| event["session_id"] != id) {
                return Err(INVALID.into());
            }
            let value = event["structured_output"].take();
            if !value.is_object() {
                return Err(INVALID.into());
            }
            *result = Some(value);
        }
        Some(_) => (),
        None => return Err(INVALID.into()),
    }
    Ok(())
}
