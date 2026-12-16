//! Spike S3: a throwaway driver for Claude Code's stream-json protocol.
//!
//! Three pieces: [`clean_env`] (what a child may inherit), [`Claude`] (a
//! headless `claude -p` session over stream-json, logging both directions)
//! and [`Pty`] (an interactive `claude` on a pseudo-terminal, read through a
//! vt100 screen). The checks in `src/bin/s3.rs` are built on them.

use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn err<T>(msg: impl Into<String>) -> Res<T> {
    Err(msg.into().into())
}

/// Variables a child must not inherit: ours (we are a Claude Code agent under
/// Armada, and both leak session state into children) and credential-like ones.
pub fn is_stripped(name: &str) -> bool {
    const PREFIXES: [&str; 4] = ["CLAUDE", "OLO_ARMADA_", "ANTHROPIC_", "AWS_"];
    const NAMES: [&str; 5] = [
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GITLAB_TOKEN",
        "OPENAI_API_KEY",
        "SSH_AUTH_SOCK",
    ];
    // CLAUDE_CONFIG_DIR says where the sign-in lives, so it stays.
    name != "CLAUDE_CONFIG_DIR"
        && (PREFIXES.iter().any(|p| name.starts_with(p)) || NAMES.contains(&name))
}

/// The environment a `claude` child gets, as plan §3.5's env line has it: ours minus
/// [`is_stripped`], with Claude Code's non-essential traffic off, plus
/// `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` unless `memory_on` (the control run).
/// `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS` is left to each check (check 10 needs it off).
pub fn clean_env(memory_on: bool) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> =
        std::env::vars().filter(|(k, _)| !is_stripped(k)).collect();
    env.push((
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
        "1".into(),
    ));
    if !memory_on {
        env.push(("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into()));
    }
    env
}

pub fn command(program: &str, env: &[(String, String)]) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

/// The folder of the spike's own binaries (s3-mcp sits next to s3).
pub fn bin_dir() -> Res<PathBuf> {
    let exe = std::env::current_exe()?;
    match exe.parent() {
        Some(p) => Ok(p.to_path_buf()),
        None => err("no parent of current_exe"),
    }
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Answers a `can_use_tool` request: given its `request`, returns the inner
/// `response` object (`{"behavior": "allow", ...}` or `{"behavior": "deny", ...}`).
pub type PermissionHandler = Box<dyn FnMut(&Value) -> Value + Send>;

/// A headless `claude -p --input-format stream-json --output-format stream-json`.
pub struct Claude {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    stdin_log: File,
    pub seen: Vec<Value>,
    pub on_permission: PermissionHandler,
    pub permission_requests: Vec<Value>,
    next_id: u32,
}

impl Claude {
    /// Starts claude in `cwd` with `args` (after the stream-json flags), logging
    /// to `out/stdin.jsonl`, `out/stdout.jsonl` and `out/stderr.txt`.
    pub fn spawn(cwd: &Path, args: &[String], env: &[(String, String)], out: &Path) -> Res<Self> {
        fs::create_dir_all(out)?;
        let mut all: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        all.extend(args.iter().cloned());
        fs::write(out.join("argv.json"), serde_json::to_string_pretty(&all)?)?;
        let mut child = command("claude", env)
            .args(&all)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(out.join("stderr.txt"))?)
            .spawn()?;
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => return err("no stdout"),
        };
        let (tx, rx) = channel();
        let mut stdout_log = File::create(out.join("stdout.jsonl"))?;
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let _ = writeln!(stdout_log, "{line}");
                let v = serde_json::from_str(&line)
                    .unwrap_or_else(|_| json!({"type": "_unparsed", "line": line}));
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        Ok(Claude {
            stdin: child.stdin.take(),
            child,
            rx,
            stdin_log: File::create(out.join("stdin.jsonl"))?,
            seen: Vec::new(),
            on_permission: Box::new(
                |_| json!({"behavior": "deny", "message": "No handler in this check."}),
            ),
            permission_requests: Vec::new(),
            next_id: 0,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn send(&mut self, v: &Value) -> Res<()> {
        let line = serde_json::to_string(v)?;
        writeln!(self.stdin_log, "{line}")?;
        match self.stdin.as_mut() {
            Some(s) => {
                writeln!(s, "{line}")?;
                s.flush()?;
                Ok(())
            }
            None => err("stdin closed"),
        }
    }

    pub fn user(&mut self, text: &str) -> Res<()> {
        self.send(&json!({"type": "user", "message": {"role": "user", "content": text}}))
    }

    /// Sends a control request; returns its request_id.
    pub fn control(&mut self, request: Value) -> Res<String> {
        self.next_id += 1;
        let id = format!("host-{}", self.next_id);
        self.send(&json!({"type": "control_request", "request_id": id, "request": request}))?;
        Ok(id)
    }

    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// The next message, answering `can_use_tool` requests on the way.
    pub fn next(&mut self, timeout: Duration) -> Res<Option<Value>> {
        match self.rx.recv_timeout(timeout) {
            Ok(v) => {
                self.seen.push(v.clone());
                if v["type"] == "control_request" && v["request"]["subtype"] == "can_use_tool" {
                    self.permission_requests.push(v.clone());
                    let answer = (self.on_permission)(&v["request"]);
                    let rid = v["request_id"].clone();
                    self.send(&json!({
                        "type": "control_response",
                        "response": {"subtype": "success", "request_id": rid, "response": answer}
                    }))?;
                }
                Ok(Some(v))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => err("claude's stdout closed"),
        }
    }

    /// Reads until `pred` matches a message, within `timeout`.
    pub fn until(&mut self, timeout: Duration, mut pred: impl FnMut(&Value) -> bool) -> Res<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return err(format!("timed out after {timeout:?}"));
            }
            if let Some(v) = self.next(left)?
                && pred(&v)
            {
                return Ok(v);
            }
        }
    }

    /// Reads until the turn's `result` message.
    pub fn result(&mut self, timeout: Duration) -> Res<Value> {
        self.until(timeout, |v| v["type"] == "result")
    }

    pub fn init(&self) -> Option<&Value> {
        self.seen
            .iter()
            .find(|v| v["type"] == "system" && v["subtype"] == "init")
    }

    /// All `tool_use` blocks the assistant sent so far.
    pub fn tool_uses(&self) -> Vec<Value> {
        blocks(&self.seen, "assistant", "tool_use")
    }

    /// All `tool_result` blocks fed back to the model so far.
    pub fn tool_results(&self) -> Vec<Value> {
        blocks(&self.seen, "user", "tool_result")
    }

    /// The assistant's text so far, joined.
    pub fn text(&self) -> String {
        blocks(&self.seen, "assistant", "text")
            .iter()
            .filter_map(|b| b["text"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Closes stdin and waits up to `timeout` for exit; kills after that.
    pub fn finish(mut self, timeout: Duration) -> Res<(Option<i32>, Vec<Value>)> {
        self.close_stdin();
        let deadline = Instant::now() + timeout;
        loop {
            while let Ok(v) = self.rx.try_recv() {
                self.seen.push(v);
            }
            if let Some(status) = self.child.try_wait()? {
                while let Ok(v) = self.rx.recv_timeout(Duration::from_millis(200)) {
                    self.seen.push(v);
                }
                return Ok((status.code(), self.seen));
            }
            if Instant::now() > deadline {
                self.child.kill()?;
                self.child.wait()?;
                return Ok((None, self.seen));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Sends a signal to the child (by its PID, which we started).
    pub fn signal(&self, sig: &str) -> Res<()> {
        let st = Command::new("kill")
            .args([&format!("-{sig}"), &self.child.id().to_string()])
            .status()?;
        if st.success() {
            Ok(())
        } else {
            err(format!("kill -{sig} failed"))
        }
    }

    pub fn wait_exit(mut self, timeout: Duration) -> Res<(Option<i32>, Vec<Value>)> {
        let deadline = Instant::now() + timeout;
        loop {
            while let Ok(v) = self.rx.try_recv() {
                self.seen.push(v);
            }
            if let Some(status) = self.child.try_wait()? {
                return Ok((status.code(), self.seen));
            }
            if Instant::now() > deadline {
                self.child.kill()?;
                self.child.wait()?;
                return err("did not exit in time; killed");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn blocks(msgs: &[Value], role: &str, kind: &str) -> Vec<Value> {
    msgs.iter()
        .filter(|m| m["type"] == role)
        .filter_map(|m| m["message"]["content"].as_array())
        .flatten()
        .filter(|b| b["type"] == kind)
        .cloned()
        .collect()
}

/// An interactive `claude` on a pseudo-terminal, its output parsed into a
/// vt100 screen so checks can wait for what a person would see.
pub struct Pty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    raw_log: Arc<Mutex<File>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Pty {
    pub fn spawn(cwd: &Path, args: &[String], env: &[(String, String)], out: &Path) -> Res<Self> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        fs::create_dir_all(out)?;
        fs::write(
            out.join("pty-argv.json"),
            serde_json::to_string_pretty(args)?,
        )?;
        let size = PtySize {
            rows: 50,
            cols: 160,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size)?;
        let mut cmd = CommandBuilder::new("claude");
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env_clear();
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let (rows, cols) = match (
            std::num::NonZeroU16::new(50),
            std::num::NonZeroU16::new(160),
        ) {
            (Some(r), Some(c)) => (r, c),
            _ => return err("bad size"),
        };
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let raw_log = Arc::new(Mutex::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(out.join("pty-raw.log"))?,
        ));
        let (s2, l2) = (screen.clone(), raw_log.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let chunk = buf.get(..n).unwrap_or_default();
                if let Ok(mut p) = s2.lock() {
                    p.process(chunk);
                }
                if let Ok(mut f) = l2.lock() {
                    let _ = f.write_all(chunk);
                }
            }
        });
        Ok(Pty {
            child,
            writer,
            screen,
            raw_log,
            _master: pair.master,
        })
    }

    pub fn contents(&self) -> String {
        self.screen
            .lock()
            .map(|p| p.screen().contents())
            .unwrap_or_default()
    }

    pub fn wait_for(&self, timeout: Duration, needle: &str) -> Res<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let c = self.contents();
            if c.contains(needle) {
                return Ok(c);
            }
            if Instant::now() > deadline {
                return err(format!("screen never showed {needle:?}; it shows:\n{c}"));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn type_text(&mut self, text: &str) -> Res<()> {
        self.writer.write_all(text.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn snapshot(&self, out: &Path, name: &str) -> Res<()> {
        fs::write(out.join(format!("screen-{name}.txt")), self.contents())?;
        if let Ok(mut f) = self.raw_log.lock() {
            let _ = writeln!(f, "\n=== snapshot {name} ===");
        }
        Ok(())
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Res<Option<u32>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(st) = self.child.try_wait()? {
                return Ok(Some(st.exit_code()));
            }
            if Instant::now() > deadline {
                self.child.kill()?;
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}
