//! A stand-in for `claude`, for the driver's tests: it speaks stream-json (or, for an
//! inference call, prints one JSON result) from a script, and records what it was given.
//!
//! - `FAKE_CLAUDE_SCRIPT`: the script, JSON (see `Script`).
//! - `FAKE_CLAUDE_LOG`: a folder for the records: `argv.json`, `env.json`, `cwd.txt`,
//!   `stdin.jsonl` (stream mode, a line as it arrives) or `stdin.txt` (inference), `pid`
//!   (its own) and `child.pid` for a child it starts. The checked Ask script
//!   writes only a launch count and fingerprints of opaque identifiers.
//!   The checked review and promise scripts record starts and matching inputs only.
//!   These checked scripts skip the fake transcript.
//! - `CLAUDE_CONFIG_DIR`, when it names a folder that exists: a session writes its transcript where Claude Code does,
//!   `projects/<the cwd's slug>/<id>.jsonl`, and, with `flush_on_term_ms`, once more when
//!   it is sent SIGTERM. A slug over 200 characters is cut to 200 and given `-` and
//!   `FAKE_CLAUDE_SLUG_SUFFIX` (`abc123` by default), as Claude Code gives it 1 to 6
//!   characters of a hash.
//!
//! It writes nothing anywhere else, its working folder included. `--version` alone prints a
//! version.

use std::collections::VecDeque;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

type Res<T> = Result<T, Box<dyn Error>>;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Script {
    /// Ignore SIGTERM, as a stuck process would.
    ignore_term: bool,
    /// On SIGTERM, wait this long, add a line to the transcript, then exit: as Claude Code
    /// writes its transcript on the way out.
    flush_on_term_ms: Option<u64>,
    on_start: Vec<Step>,
    /// One list per user message.
    turns: Vec<Vec<Step>>,
    /// Substitute the current Ask tag and first evidence handle in Emit strings.
    panel: bool,
    /// Scripted Ask acceptance. Only record launch checks, never the prompt.
    checked_panel: Option<CheckedPanel>,
    /// GitLab !118. Get the nonce only from a real review turn.
    checked_review: Option<CheckedReview>,
    /// One private commitment selection, using only the incoming handle.
    checked_promise: Option<CheckedPromise>,
    /// One Coder turn through Claude Code's own launcher.
    checked_coder: Option<CheckedCoder>,
    /// What an inference call does (`--output-format json`).
    inference: Vec<Step>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    /// A JSON line on stdout; `$SESSION` in any string becomes the session id.
    Emit(Value),
    /// Exercise the actual armctl relay as a direct child (Dana e2e).
    Propose(Value),
    /// A search goes over the same relay, but only after an explicit grant.
    Search {
        id: String,
        input: Value,
        expect: Decision,
    },
    /// A line on stdout as it is.
    Raw(String),
    /// A line on stderr.
    Stderr(String),
    /// This many bytes on stderr, in 64-byte lines.
    StderrBytes(usize),
    SleepMs(u64),
    /// Waits for the next stdin message of this kind: `control_response` or `interrupt`.
    /// An interrupt is answered as Claude Code answers it.
    Await(String),
    /// Starts a child in the same process group that ignores SIGTERM and sleeps.
    SpawnChild,
    Exit(u8),
    /// Sleeps until killed.
    Hang,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Allow,
    Deny,
}

fn main() -> ExitCode {
    // A Coder's leftover: ignores SIGTERM, lives this long at most, so a
    // failing test leaves nothing for long.
    if let Some(ms) = std::env::var("FAKE_CLAUDE_CODER_CHILD")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        ignore_term();
        std::thread::sleep(Duration::from_millis(ms));
        return ExitCode::SUCCESS;
    }
    if std::env::var_os("FAKE_CLAUDE_CHILD").is_some() {
        ignore_term();
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("fake-claude: {e}");
            ExitCode::from(70)
        }
    }
}

#[allow(unsafe_code)]
fn ignore_term() {
    // SAFETY: signal(2) with SIG_IGN installs no handler code; nothing else in this
    // process has set up signal handling.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
}

static TERMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERMED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// On SIGTERM: after `ms`, one more line in `transcript`, then the default SIGTERM.
#[allow(unsafe_code)]
fn flush_on_term(ms: u64, transcript: PathBuf) {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            on_term as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
    std::thread::spawn(move || {
        while !TERMED.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(ms));
        if let Ok(mut t) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
        {
            let _ = writeln!(t, "{}", json!({"type": "fake", "on": "term"}));
        }
        // SAFETY: signal(2) restores the default action and raise(3) sends SIGTERM to this
        // process, which ends it; no pointers are involved.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::raise(libc::SIGTERM);
        }
    });
}

struct Fake {
    log: PathBuf,
    session: String,
    stdin: mpsc::Receiver<Value>,
    backlog: VecDeque<Value>,
    stdin_open: bool,
    relay: Option<Relay>,
}

fn run() -> Res<u8> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        // `FAKE_CLAUDE_VERSION_MS`: a `--version` that takes this long, its pid in
        // `version.pid` under the log folder.
        if let Some(ms) = std::env::var("FAKE_CLAUDE_VERSION_MS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            if let Some(log) = std::env::var_os("FAKE_CLAUDE_LOG") {
                fs::create_dir_all(&log)?;
                fs::write(
                    Path::new(&log).join("version.pid"),
                    std::process::id().to_string(),
                )?;
            }
            std::thread::sleep(Duration::from_millis(ms));
        }
        // Each `--version` adds a line to `version.log`, so a test can count them.
        if let Some(log) = std::env::var_os("FAKE_CLAUDE_LOG") {
            fs::create_dir_all(&log)?;
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(Path::new(&log).join("version.log"))?;
            writeln!(f, "{}", std::env::current_dir()?.display())?;
        }
        // `FAKE_CLAUDE_VERSION_TEXT`: printed in place of the version, then
        // `FAKE_CLAUDE_VERSION_PAD` bytes of `x`.
        let text = std::env::var("FAKE_CLAUDE_VERSION_TEXT")
            .unwrap_or_else(|_| "9.9.9 (Fake Claude)\n".into());
        let pad: usize = std::env::var("FAKE_CLAUDE_VERSION_PAD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut out = std::io::stdout().lock();
        out.write_all(text.as_bytes())?;
        let chunk = [b'x'; 8192];
        let mut left = pad;
        while left > 0 {
            let n = left.min(chunk.len());
            if out.write_all(&chunk[..n]).is_err() {
                // The reader stopped reading.
                return Ok(0);
            }
            left -= n;
        }
        out.flush()?;
        return Ok(0);
    }
    let log = PathBuf::from(std::env::var_os("FAKE_CLAUDE_LOG").ok_or("no FAKE_CLAUDE_LOG")?);
    fs::create_dir_all(&log)?;
    let script: Script = match std::env::var_os("FAKE_CLAUDE_SCRIPT") {
        Some(p) => serde_json::from_slice(&fs::read(p)?)?,
        None => Script::default(),
    };
    if let Some(review) = script.checked_review {
        return review.answer(&args, &log);
    }
    if let Some(coder) = script.checked_coder {
        return coder.answer(&args, &log);
    }
    if let Some(promise) = script.checked_promise {
        return promise.answer(&args, &log);
    }
    if let Some(panel) = script.checked_panel {
        return panel.answer(&args, &log);
    }
    fs::write(log.join("pid"), std::process::id().to_string())?;
    fs::write(log.join("argv.json"), serde_json::to_vec_pretty(&args)?)?;
    let env: serde_json::Map<String, Value> = std::env::vars()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    fs::write(log.join("env.json"), serde_json::to_vec_pretty(&env)?)?;
    fs::write(
        log.join("cwd.txt"),
        std::env::current_dir()?.display().to_string(),
    )?;
    if script.ignore_term {
        ignore_term();
    }
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let session = flag("--session-id")
        .or_else(|| flag("--resume"))
        .unwrap_or_default();

    if flag("--output-format").as_deref() == Some("json") {
        let mut prompt = String::new();
        std::io::stdin().read_to_string(&mut prompt)?;
        fs::write(log.join("stdin.txt"), prompt)?;
        let (_tx, rx) = mpsc::channel();
        let mut fake = Fake {
            log,
            session,
            stdin: rx,
            backlog: VecDeque::new(),
            stdin_open: false,
            relay: None,
        };
        return Ok(fake.steps(&script.inference)?.unwrap_or(0));
    }

    if let Some(home) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|h| Path::new(h).is_dir())
        && !session.is_empty()
    {
        let mut slug: String = fs::canonicalize(std::env::current_dir()?)?
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        // As Claude Code: past 200 characters, the first 200, `-` and 1 to 6 of a hash.
        if slug.len() > 200 {
            slug.truncate(200);
            let suffix =
                std::env::var("FAKE_CLAUDE_SLUG_SUFFIX").unwrap_or_else(|_| "abc123".into());
            slug = format!("{slug}-{suffix}");
        }
        let dir = PathBuf::from(home).join("projects").join(slug);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{session}.jsonl"));
        let mut t = OpenOptions::new().create(true).append(true).open(&path)?;
        writeln!(t, "{}", json!({"type": "fake", "sessionId": session}))?;
        if let Some(ms) = script.flush_on_term_ms {
            flush_on_term(ms, path);
        }
    }

    let (tx, rx) = mpsc::channel();
    let record = log.join("stdin.jsonl");
    std::thread::spawn(move || read_stdin(&record, &tx));
    let mut fake = Fake {
        log,
        session,
        stdin: rx,
        backlog: VecDeque::new(),
        stdin_open: true,
        relay: None,
    };
    if let Some(code) = fake.steps(&script.on_start)? {
        return Ok(code);
    }
    let mut turns = script.turns.iter();
    loop {
        let Some(msg) = fake.next_message() else {
            return Ok(0);
        };
        if msg.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        if script.panel {
            let text = msg["message"]["content"].as_str().ok_or("missing prompt")?;
            let data: Value = serde_json::from_str(text.lines().nth(2).ok_or("missing data")?)?;
            let tag = data["turn"].as_str().ok_or("missing turn")?;
            let source = data["evidence"]["source"].as_str().unwrap_or("");
            for step in script.turns.first().ok_or("missing script")? {
                if let Step::Emit(value) = step {
                    fake.raw(
                        &substitute(value, &fake.session)
                            .to_string()
                            .replace("$TURN", tag)
                            .replace("$SOURCE", source),
                    )?;
                } else if let Some(code) = fake.steps(std::slice::from_ref(step))? {
                    return Ok(code);
                }
            }
            continue;
        }
        let code = match turns.next() {
            Some(steps) => fake.steps(steps)?,
            None => {
                fake.emit(&json!({"type": "result", "subtype": "success", "is_error": false}))?;
                None
            }
        };
        if let Some(code) = code {
            return Ok(code);
        }
    }
}

/// Records each stdin line as it comes, then hands it on.
fn read_stdin(record: &Path, tx: &mpsc::Sender<Value>) {
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(record) else {
        return;
    };
    for line in BufReader::new(std::io::stdin()).lines() {
        let Ok(line) = line else { return };
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
        let v = serde_json::from_str(&line).unwrap_or(Value::String(line));
        if tx.send(v).is_err() {
            return;
        }
    }
}

fn substitute(v: &Value, session: &str) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace("$SESSION", session)),
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, session)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| (k.clone(), substitute(x, session)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Fake {
    fn emit(&self, v: &Value) -> Res<()> {
        self.raw(&substitute(v, &self.session).to_string())
    }

    fn raw(&self, line: &str) -> Res<()> {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}")?;
        out.flush()?;
        Ok(())
    }

    fn next_message(&mut self) -> Option<Value> {
        if let Some(m) = self.backlog.pop_front() {
            return Some(m);
        }
        if !self.stdin_open {
            return None;
        }
        match self.stdin.recv() {
            Ok(m) => Some(m),
            Err(_) => {
                self.stdin_open = false;
                None
            }
        }
    }

    /// Waits for a message of `kind`; others wait their turn in the backlog.
    fn wait_for(&mut self, kind: &str) -> Res<Option<Value>> {
        loop {
            if !self.stdin_open {
                return Ok(None);
            }
            let Ok(m) = self.stdin.recv() else {
                self.stdin_open = false;
                return Ok(None);
            };
            let ty = m.get("type").and_then(Value::as_str);
            let sub = m
                .get("request")
                .and_then(|r| r.get("subtype"))
                .and_then(Value::as_str);
            let hit = match kind {
                "control_response" => ty == Some("control_response"),
                "interrupt" => ty == Some("control_request") && sub == Some("interrupt"),
                other => return Err(format!("unknown await {other:?}").into()),
            };
            if hit {
                return Ok(Some(m));
            }
            self.backlog.push_back(m);
        }
    }

    fn relay(&mut self) -> Res<&mut Relay> {
        if self.relay.is_none() {
            self.relay = Some(connect(&self.log)?);
        }
        self.relay.as_mut().ok_or_else(|| "missing relay".into())
    }

    fn search(&mut self, id: &str, input: &Value, expect: &Decision) -> Res<()> {
        if input["kind"] != "search" {
            return Err("expected search input".into());
        }
        self.relay()?;
        self.emit(&json!({
            "type":"control_request", "request_id":id,
            "request":{"subtype":"can_use_tool","tool_use_id":id,
                "tool_name":"mcp__armageddon__bridge_request","input":input}
        }))?;
        let reply = self
            .wait_for("control_response")?
            .ok_or("no permission answer")?;
        let envelope = &reply["response"];
        if envelope["subtype"] != "success" || envelope["request_id"] != id {
            return Err("unexpected permission response".into());
        }
        let answer = &envelope["response"];
        match (expect, answer["behavior"].as_str()) {
            (Decision::Deny, Some("deny")) => Ok(()),
            (Decision::Allow, Some("allow")) if answer["updatedInput"] == *input => {
                self.relay()?.exchange(json!({
                    "jsonrpc":"2.0","id":id,"method":"tools/call",
                    "params":{"name":"bridge_request","arguments":input}
                }))
            }
            _ => Err("unexpected search decision or input".into()),
        }
    }

    /// Plays steps; `Some(code)` when the process is to exit.
    fn steps(&mut self, steps: &[Step]) -> Res<Option<u8>> {
        for step in steps {
            match step {
                Step::Emit(v) => self.emit(v)?,
                Step::Propose(v) => self.relay()?.exchange(json!({
                    "jsonrpc":"2.0","id":2,"method":"tools/call",
                    "params":{"name":"propose_action","arguments":v}
                }))?,
                Step::Search { id, input, expect } => self.search(id, input, expect)?,
                Step::Raw(s) => self.raw(s)?,
                Step::Stderr(s) => eprintln!("{s}"),
                Step::StderrBytes(n) => {
                    let line = format!("{}\n", "e".repeat(63));
                    let mut err = std::io::stderr().lock();
                    for _ in 0..n.div_ceil(64) {
                        err.write_all(line.as_bytes())?;
                    }
                    err.flush()?;
                }
                Step::SleepMs(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                Step::Await(kind) => {
                    let Some(m) = self.wait_for(kind)? else {
                        // Stdin closed while waiting: as Claude Code, give up.
                        return Ok(Some(1));
                    };
                    if kind == "interrupt" {
                        let id = m.get("request_id").cloned().unwrap_or(Value::Null);
                        self.emit(&json!({"type": "control_response", "response": {
                            "subtype": "success", "request_id": id,
                            "response": {"still_queued": []}}}))?;
                    }
                }
                Step::SpawnChild => {
                    let me = std::env::current_exe()?;
                    let child = std::process::Command::new(me)
                        .env("FAKE_CLAUDE_CHILD", "1")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()?;
                    let mut f = File::create(self.log.join("child.pid"))?;
                    write!(f, "{}", child.id())?;
                }
                Step::Exit(code) => return Ok(Some(*code)),
                Step::Hang => loop {
                    std::thread::sleep(Duration::from_secs(3600));
                },
            }
        }
        Ok(None)
    }
}

// Keep the MCP connection until Claude's own stdin closes. A relay exiting
// while Claude is running is a tools-lost failure in the real host.
struct Relay {
    child: std::process::Child,
    out: BufReader<std::process::ChildStdout>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn connect(log: &Path) -> Res<Relay> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    let args: Vec<_> = std::env::args().collect();
    let flag = |name: &str| {
        args.windows(2)
            .find(|a| a[0] == name)
            .map(|a| Path::new(&a[1]))
    };
    let mcp = flag("--mcp-config").ok_or("no mcp config")?;
    let settings = flag("--settings").ok_or("no settings")?;
    for (file, dir_mode, file_mode) in [(mcp, 0o700, 0o600), (settings, 0o500, 0o400)] {
        let dir = file.parent().ok_or("missing parent")?;
        if !file.is_absolute()
            || dir.metadata()?.permissions().mode() & 0o777 != dir_mode
            || file.metadata()?.permissions().mode() & 0o777 != file_mode
        {
            return Err("launch file was not private".into());
        }
    }
    let config: Value = serde_json::from_slice(&fs::read(mcp)?)?;
    let server = &config["mcpServers"]["armageddon"];
    let secret = server["env"]["ARMAGEDDON_MCP_SECRET"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing secret")?;
    let command = Path::new(server["command"].as_str().ok_or("missing armctl")?);
    let relay_args: Vec<String> = serde_json::from_value(server["args"].clone())?;
    if !command.is_absolute()
        || command.file_name() != Some("armctl".as_ref())
        || relay_args.len() != 3
        || relay_args[0] != "mcp"
        || relay_args[1] != "--socket"
        || args.iter().chain(&relay_args).any(|a| a.contains(secret))
        || std::env::vars().any(|(_, v)| v.contains(secret))
    {
        return Err("unexpected launch".into());
    }
    let mut child = Command::new(command)
        .args(relay_args)
        .env_clear()
        .env("ARMAGEDDON_MCP_SECRET", secret)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut relay = Relay {
        out: BufReader::new(child.stdout.take().ok_or("no relay output")?),
        child,
    };
    #[cfg(target_os = "linux")]
    let relay_pid = relay.child.id();
    relay.exchange(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    )?;
    #[cfg(target_os = "linux")]
    for pid in [std::process::id(), relay_pid] {
        let cmdline = fs::read(format!("/proc/{pid}/cmdline"))?;
        if cmdline.is_empty()
            || cmdline
                .windows(secret.len())
                .any(|s| s == secret.as_bytes())
        {
            return Err("unsafe process arguments".into());
        }
    }
    if mcp.try_exists()? || !settings.is_file() || fs::read_to_string(settings)?.contains(secret) {
        return Err("incorrect config lifetime".into());
    }
    relay.exchange(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    fs::write(log.join("checked"), settings.as_os_str().as_encoded_bytes())?;
    Ok(relay)
}

impl Relay {
    fn exchange(&mut self, request: Value) -> Res<()> {
        let input = self.child.stdin.as_mut().ok_or("no relay input")?;
        writeln!(input, "{request}")?;
        if let Some(id) = request.get("id") {
            let mut line = String::new();
            self.out.read_line(&mut line)?;
            let answer: Value = serde_json::from_str(&line)?;
            if answer["id"] != *id
                || answer["result"].is_null()
                || answer["result"]["isError"] == true
            {
                return Err("relay refused request".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckedPromise {
    quote: String,
    date: String,
    accept: bool,
}

impl CheckedPromise {
    fn answer(self, args: &[String], log: &Path) -> Res<u8> {
        let mut trace = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log.join("promise"))?;
        writeln!(trace, "start")?;
        let arg = |name: &str| {
            args.windows(2)
                .find(|pair| pair[0] == name)
                .map(|pair| pair[1].as_str())
        };
        if arg("--output-format") != Some("json")
            || arg("--tools") != Some("")
            || !arg("--json-schema").is_some_and(|s| s.contains("commitments"))
            || !args.iter().any(|s| s == "--no-session-persistence")
            || args
                .iter()
                .any(|s| matches!(s.as_str(), "--mcp-config" | "--resume" | "--session-id"))
        {
            return Err("expected one tool-free commitment call".into());
        }
        let mut prompt = String::new();
        std::io::stdin()
            .lock()
            .take(64 * 1024)
            .read_to_string(&mut prompt)?;
        let (_, data) = Checked::data_block(
            arg("--system-prompt").ok_or("missing system prompt")?,
            &prompt,
        )?;
        let handle = data
            .pointer("/0/handle")
            .and_then(Value::as_str)
            .filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("missing commitment handle")?;
        if data != json!([{"handle":handle,"quote":self.quote,"date":self.date}]) {
            return Err("unexpected commitment evidence".into());
        }
        writeln!(trace, "checked")?;
        let picks = if self.accept { data } else { json!([]) };
        println!(
            "{}",
            json!({"type":"result","subtype":"success","is_error":false,
            "total_cost_usd":0.001,"structured_output":{"commitments":picks}})
        );
        Ok(0)
    }
}

/// A single question answered from the current user line. The script
/// describes facts and JSON pointers, never local IDs or citation handles.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckedPanel {
    resume: bool,
    waits: usize,
    facts: std::collections::BTreeMap<String, Value>,
    sources: Vec<String>,
    text: String,
}

impl CheckedPanel {
    fn answer(self, args: &[String], log: &Path) -> Res<u8> {
        let mut starts = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log.join("starts"))?;
        writeln!(starts, "launch")?;
        let (session, model, system) = Checked::Ask {
            resume: self.resume,
        }
        .launch(args)?;
        println!(
            "{}",
            json!({"type":"system","subtype":"init","session_id":session,
            "tools":[],"mcp_servers":[],"model":model})
        );
        let (_, data) = Checked::read_turn(system)?;
        self.respond(&data, session, log)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckedReview {
    diff: Value,
    items: Vec<Value>,
}

impl CheckedReview {
    fn answer(self, args: &[String], log: &Path) -> Res<u8> {
        let mut trace = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log.join("reader"))?;
        writeln!(trace, "start")?;
        let (session, model, system) = Checked::Review.launch(args)?;
        println!(
            "{}",
            json!({"type":"system","subtype":"init","session_id":session,
            "tools":["Read","Grep","Glob"],"mcp_servers":[],"model":model})
        );
        let (nonce, data) = Checked::read_turn(system)?;
        // Read the one known fixture path. No path from the prompt is opened.
        let mut source = String::new();
        File::open("src/client.rs")?
            .take(8192)
            .read_to_string(&mut source)?;
        let row = source.lines().nth(117).ok_or("missing retry loop")?;
        let file = &data["diff"]["files"][0];
        if data["change"] != "gitlab:mr:pay/api!118"
            || data["diff"] != self.diff
            || file["path"] != "src/client.rs"
            || !row.contains("self.budget.take()")
            || !file["diff"]
                .as_str()
                .is_some_and(|d| d.lines().any(|s| s.strip_prefix('+') == Some(row)))
            || Path::new(".git").try_exists()?
        {
            return Err("unexpected review evidence or checkout".into());
        }
        writeln!(trace, "checked")?;
        let result = json!({"review":nonce,"items":self.items}).to_string();
        println!(
            "{}",
            json!({"type":"result","subtype":"success","is_error":false,
            "session_id":session,"result":result,"total_cost_usd":0.02})
        );
        Ok(0)
    }
}

enum Checked {
    Ask { resume: bool },
    Review,
}

impl Checked {
    // Check the whole argv. Even an extra tool flag after an empty
    // --tools, or a hook in the settings file, must fail this script.
    fn launch<'a>(&self, args: &'a [String]) -> Res<(&'a str, &'a str, &'a str)> {
        let mode = if matches!(self, Self::Ask { resume: true }) {
            "--resume"
        } else {
            "--session-id"
        };
        let mut args = args.iter().map(String::as_str);
        for expected in [
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            mode,
        ] {
            if args.next() != Some(expected) {
                return Err("wrong invocation".into());
            }
        }
        let session = args
            .next()
            .filter(|s| !s.is_empty())
            .ok_or("missing session")?;
        for expected in [
            "--restricted",
            "--disable-slash-commands",
            "--tools",
            match self {
                Self::Ask { .. } => "",
                Self::Review => "Read,Grep,Glob",
            },
            "--strict-mcp-config",
            "--permission-prompt-tool",
            "stdio",
        ] {
            if args.next() != Some(expected) {
                return Err("unexpected tools or mode".into());
            }
        }
        if matches!(self, Self::Ask { .. }) && args.next() != Some("--include-partial-messages") {
            return Err("missing Ask streaming flag".into());
        }
        if args.next() != Some("--settings") {
            return Err("missing settings flag".into());
        }
        let settings = args.next().ok_or("missing settings")?;
        let settings: Value =
            serde_json::from_slice(&fs::read(settings)?).map_err(|_| "bad settings")?;
        if settings
            != json!({"autoMemoryEnabled":false,"includeGitInstructions":false,"permissions":{"allow":[]}})
            || args.next() != Some("--model")
        {
            return Err("unexpected settings".into());
        }
        let model = args.next().ok_or("no model")?;
        if args.next() != Some("--system-prompt") {
            return Err("missing system prompt".into());
        }
        let system = args.next().ok_or("missing system prompt")?;
        if let Some(extra) = args.next()
            && (extra != "--max-budget-usd"
                || args.next().and_then(|s| s.parse::<f64>().ok()).is_none()
                || args.next().is_some())
        {
            return Err("unexpected extra arguments".into());
        }
        Ok((session, model, system))
    }

    fn read_turn(system: &str) -> Res<(String, Value)> {
        let mut input = std::io::stdin().lock().take(1024 * 1024);
        let mut line = String::new();
        input.read_line(&mut line)?;
        let msg: Value = serde_json::from_str(&line).map_err(|_| "invalid user line")?;
        let text = msg["message"]["content"]
            .as_str()
            .ok_or("missing user content")?;
        if msg["type"] != "user" || msg["message"]["role"] != "user" {
            return Err("invalid turn framing".into());
        }
        Self::data_block(system, text)
    }

    fn data_block(system: &str, text: &str) -> Res<(String, Value)> {
        let mut lines = text.lines().skip(1);
        let nonce = lines
            .next()
            .and_then(|s| s.strip_prefix("<<<DATA "))
            .and_then(|s| s.strip_suffix(">>>"))
            .ok_or("missing data")?;
        let data: Value =
            serde_json::from_str(lines.next().ok_or("missing facts")?).map_err(|_| "bad facts")?;
        if nonce.len() != 32
            || !system.contains(nonce)
            || lines.next() != Some(format!("<<<END DATA {nonce}>>>").as_str())
            || lines.next().is_some()
        {
            return Err("invalid turn framing".into());
        }
        Ok((nonce.to_owned(), data))
    }
}

impl CheckedPanel {
    fn respond(self, data: &Value, session: &str, log: &Path) -> Res<u8> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        if data["evidence"]["waits"].as_array().map(Vec::len) != Some(self.waits) {
            return Err("wrong number of Ask waits".into());
        }
        for (index, (path, expected)) in self.facts.into_iter().enumerate() {
            if data.pointer(&path) != Some(&expected) {
                return Err(format!("missing or changed Ask fact {index}").into());
            }
        }
        let handle = |path: &str| {
            data.pointer(path)
                .and_then(Value::as_str)
                .filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("missing Ask handle")
        };
        let tag = handle("/turn")?;
        let citations = self
            .sources
            .iter()
            .map(|path| handle(path))
            .collect::<Result<Vec<_>, _>>()?;
        let mut trace = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log.join("turns"))?;
        // Compare native session, turn and source freshness without recording inputs.
        for word in [session, tag].into_iter().chain(citations.iter().copied()) {
            let mut hash = DefaultHasher::new();
            word.hash(&mut hash);
            write!(trace, "{:x} ", hash.finish())?;
        }
        writeln!(trace)?;
        let words = json!({"text":self.text}).to_string() + "\n";
        println!(
            "{}",
            json!({"type":"stream_event","event":{"type":"content_block_delta",
            "delta":{"type":"text_delta","text":words}}})
        );
        let result = words + &json!({"turn":tag,"citations":citations}).to_string();
        println!(
            "{}",
            json!({"type":"result","subtype":"success","session_id":session,
            "result":result,"total_cost_usd":0.01})
        );
        Ok(0)
    }
}

/// A Coder turn as Claude Code's launcher drives it: records how it was
/// started, asks what it is told to ask, edits, leaves what it is told to
/// leave, and reports with the prompt's nonce.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CheckedCoder {
    /// can_use_tool requests, sent in order; `$CWD` in a string becomes the
    /// cwd. Each answer goes to `answers.jsonl`.
    asks: Vec<Value>,
    /// Written to `plain` in the cwd.
    write: Option<String>,
    /// Children in its group that ignore SIGTERM and live this long (ms).
    /// Their identities go to `children.jsonl`.
    children: Vec<u64>,
    /// A child in a session of its own, carrying the environment and no
    /// pipes, that lives this long (ms). Its identity goes to
    /// `straggler.json`.
    straggler_ms: Option<u64>,
    /// A result with this startup_failure_reason instead of a turn.
    startup_failure: Option<String>,
    /// The report's change.
    change: Option<String>,
}

impl CheckedCoder {
    fn answer(self, args: &[String], log: &Path) -> Res<u8> {
        use armageddon_agents::host::coder::Editor;
        fs::write(log.join("pid"), std::process::id().to_string())?;
        fs::write(log.join("argv.json"), serde_json::to_vec_pretty(args)?)?;
        let env: serde_json::Map<String, Value> = std::env::vars()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        fs::write(log.join("env.json"), serde_json::to_vec_pretty(&env)?)?;
        let cwd = std::env::current_dir()?;
        fs::write(log.join("cwd.txt"), cwd.display().to_string())?;
        let flag = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
                .ok_or(format!("no {name}"))
        };
        fs::copy(flag("--settings")?, log.join("settings.json"))?;
        let session = flag("--session-id")?;
        if let Some(reason) = self.startup_failure {
            println!(
                "{}",
                json!({"type":"result","subtype":"success","is_error":false,"session_id":session,
                    "startup_failure_reason":reason,"result":"","total_cost_usd":0.0})
            );
            return Ok(1);
        }
        println!(
            "{}",
            json!({"type":"system","subtype":"init","session_id":session,"model":flag("--model")?,
                "tools":["Bash","Edit","Glob","Grep","Read","Write"],"mcp_servers":[]})
        );
        let mut stdin = BufReader::new(std::io::stdin().lock());
        let mut line = String::new();
        stdin.read_line(&mut line)?;
        let turn: Value = serde_json::from_str(&line)?;
        let text = turn["message"]["content"].as_str().ok_or("no prompt")?;
        let nonce = text
            .lines()
            .find_map(|l| l.strip_prefix("<<<DATA ")?.strip_suffix(">>>"))
            .ok_or("no nonce")?
            .to_owned();
        let mut denials = Vec::new();
        let here = cwd.display().to_string();
        for (i, ask) in self.asks.iter().enumerate() {
            let ask: Value = serde_json::from_str(&ask.to_string().replace("$CWD", &here))?;
            let id = format!("ask-{i}");
            let mut request = ask.as_object().cloned().ok_or("an ask is an object")?;
            request.insert("subtype".into(), json!("can_use_tool"));
            request
                .entry("tool_use_id")
                .or_insert_with(|| json!(format!("toolu_{i}")));
            println!(
                "{}",
                json!({"type":"control_request","request_id":id,"request":request})
            );
            let answer = loop {
                line.clear();
                if stdin.read_line(&mut line)? == 0 {
                    return Err("stdin closed while asking".into());
                }
                let v: Value = serde_json::from_str(&line)?;
                if v["type"] == "control_response" && v["response"]["request_id"] == id {
                    break v["response"]["response"].clone();
                }
            };
            if answer["behavior"] != "allow" {
                denials.push(
                    json!({"tool_name":ask["tool_name"],"tool_use_id":format!("toolu_{i}"),
                    "tool_input":ask["input"]}),
                );
            }
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(log.join("answers.jsonl"))?;
            writeln!(f, "{answer}")?;
        }
        if let Some(w) = &self.write {
            fs::write(cwd.join("plain"), w)?;
        }
        let me = std::env::current_exe()?;
        for ms in &self.children {
            let child = std::process::Command::new(&me)
                .env("FAKE_CLAUDE_CODER_CHILD", ms.to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(log.join("children.jsonl"))?;
            writeln!(
                f,
                "{}",
                serde_json::to_string(&Editor::observe(child.id())?)?
            )?;
        }
        if let Some(ms) = self.straggler_ms {
            use std::os::unix::process::CommandExt;
            let mut c = std::process::Command::new(&me);
            c.env("FAKE_CLAUDE_CODER_CHILD", ms.to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // SAFETY: setsid is async-signal-safe and touches no memory.
            #[allow(unsafe_code)]
            unsafe {
                c.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = c.spawn()?;
            fs::write(
                log.join("straggler.json"),
                serde_json::to_vec(&Editor::observe(child.id())?)?,
            )?;
        }
        let report = json!({"task":nonce,"change":self.change.unwrap_or_default(),
            "summary":"A local edit.","checks":[{"kind":"tests","outcome":"passed"}]})
        .to_string();
        println!(
            "{}",
            json!({"type":"result","subtype":"success","is_error":false,"session_id":session,
                "result":report,"total_cost_usd":0.01,"permission_denials":denials})
        );
        // Until the driver closes the input.
        while stdin.read_line(&mut line)? > 0 {
            line.clear();
        }
        Ok(0)
    }
}
