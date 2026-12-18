//! `ClaudeRuntime`: Claude Code sessions over stream-json (plan §3.5).
//!
//! One task drives each session. It reads `claude`'s stdout through a reader task of its
//! own, so a consumer that falls behind slows the reading, never the commands: a stop or
//! an answer always gets through. Stderr has a reader of its own that never waits, so a
//! chatty stderr can't stall stdout or a prompt. Stdin has a writer task, so a `claude`
//! that stops reading can't stall the driver.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as Process};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until};

use crate::claude::argv::{self, LaunchSpec, Start};
use crate::claude::env::clean_env;
use crate::claude::group;
use crate::claude::leftovers;
use crate::claude::strays::{self, Mark};
use crate::claude::wire::{self, Inbound};
use crate::mcp::hook;
use crate::model::{AgentEvent, PermissionAnswer, RequestId, Role, RuntimeCaps};
use crate::permissions::{RunFacts, builtin::unattended};
use crate::playbook::coder::gate::Gate;
use crate::runtime::{
    AdmittedCoder, AgentRuntime, BoxFuture, Command, DropHook, RuntimeError, SessionHandle,
};
use crate::spec::{McpConfigFile, SessionSpec, SpecError};

/// How long a stopped `claude` has between SIGTERM and SIGKILL.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(5);
/// Events held for a consumer that is behind, before stdout is no longer read.
const QUEUE: usize = 256;
/// Diagnostics beyond that are dropped rather than held.
const DIAGNOSTICS: usize = 64;
/// The longest stdout line read (a Read of a big file comes back in one line).
const MAX_LINE: usize = 32 << 20;
/// The longest stderr line kept.
const MAX_STDERR_LINE: usize = 16 << 10;
/// How often a group whose leader has exited is looked at.
const POLL: Duration = Duration::from_millis(50);
/// How long a guarded session looks for its group's end after KILL, before
/// it reports the end unproven.
const KILLED: Duration = Duration::from_secs(5);
/// How long stdout and stderr may stay open once `claude` has exited (a child holding
/// them). Until then both are read to the end: the last stderr line says why it died.
const PIPES_AFTER_EXIT: Duration = Duration::from_secs(2);

/// Runs Claude Code sessions.
#[derive(Debug, Clone)]
pub struct ClaudeRuntime {
    program: PathBuf,
    parent_env: Vec<(OsString, OsString)>,
    grace: Duration,
    /// Where each session's raw wire goes, for the probe's evidence. Never the run's cwd.
    wire_log: Option<PathBuf>,
    /// Where each session's group is listed until the session sees it end (the probe's).
    started: Option<group::Started>,
    /// The Coder's hook program and the daemon's API socket. No Coder starts without them.
    coder_fence: Option<CoderFence>,
}

#[derive(Debug, Clone)]
struct CoderFence {
    armctl: PathBuf,
    api_socket: PathBuf,
}

impl ClaudeRuntime {
    /// `program` is the `claude` to run; `parent_env` the environment to clean for it
    /// (the daemon's own, usually `std::env::vars_os()`).
    pub fn new<I>(program: impl Into<PathBuf>, parent_env: I) -> Self
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        Self {
            program: program.into(),
            parent_env: parent_env.into_iter().collect(),
            grace: DEFAULT_GRACE,
            wire_log: None,
            started: None,
            coder_fence: None,
        }
    }

    /// Lets this runtime start an admitted Coder: `armctl` is its PreToolUse
    /// hook (`armctl hook --role coder`), and Bash may not name `api_socket`.
    /// Both absolute.
    pub fn with_coder_fence(
        mut self,
        armctl: impl Into<PathBuf>,
        api_socket: impl Into<PathBuf>,
    ) -> Self {
        self.coder_fence = Some(CoderFence {
            armctl: armctl.into(),
            api_socket: api_socket.into(),
        });
        self
    }

    /// The environment of an admitted run: the clean one, without `GIT_*`
    /// (never resolve a helper relative to untrusted checkout contents), a
    /// `PATH` of absolute folders only, and `CLAUDE_CODE_TMPDIR` at `tmp`, a
    /// folder of the run's own that this makes (0700, in `<data>/claude-tmp`)
    /// and cleanup removes ([`leftovers`]). Claude Code's scratch for the run,
    /// background tasks' whole output among it, then stays out of the shared
    /// `/tmp/claude-<uid>`. The Coder's sandboxed Bash may write there, as it
    /// could in `/tmp` before.
    fn admitted_env(&self, tmp: &Path) -> Result<Vec<(OsString, OsString)>, RuntimeError> {
        leftovers::make_tmp(tmp).map_err(RuntimeError::Spawn)?;
        let mut env = clean_env(self.parent_env.iter().cloned());
        env.push(("CLAUDE_CODE_TMPDIR".into(), tmp.into()));
        Ok(env)
    }

    fn coder(&self, mut spec: AdmittedCoder) -> Option<SessionHandle> {
        let fence = self.coder_fence.as_ref()?;
        if !self.program.is_absolute()
            || !fence.armctl.is_absolute()
            || !fence.api_socket.is_absolute()
        {
            return None;
        }
        let worktree = spec.cwd.canonicalize().ok()?;
        let gate = spec.take_gate()?;
        let hook = hook::command(
            fence.armctl.to_str()?,
            Role::Coder,
            Some(&worktree),
            Some(&fence.api_socket),
        );
        let nonce = Mark::nonce().ok()?;
        let mut env = self.admitted_env(&spec.tmp).ok()?;
        env.push((strays::VAR.into(), nonce.clone().into()));
        let launch = LaunchSpec {
            program: self.program.clone(),
            args: argv::coder_args(&spec, &hook).ok()?,
            env,
            cwd: worktree.clone(),
        };
        let settings_dir = admitted_settings_dir(&spec.tmp, &worktree)?;
        let facts = RunFacts {
            session: spec.ticket.session.clone(),
            role: Role::Coder,
            workstream: None,
            worktree: Some(worktree),
            api_socket: Some(fence.api_socket.clone()),
        };
        let guard = Guard::Coder {
            gone: spec.gone,
            facts,
            nonce,
            mark: None,
        };
        spawn_guarded(
            &launch,
            self.grace,
            None,
            None,
            Some(guard),
            Some(gate),
            Some(&settings_dir),
        )
        .ok()
    }

    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Copies every session's raw lines into `dir`: `<id>.out.jsonl` (stdout),
    /// `<id>.in.jsonl` (what was sent) and `<id>.err.txt`. Only the probe may: nothing
    /// outside the crate can log a real session's wire.
    pub(crate) fn with_wire_log(mut self, dir: PathBuf) -> Self {
        self.wire_log = Some(dir);
        self
    }

    /// Lists each session's group in `started` until the session has seen it end.
    pub(crate) fn with_started(mut self, started: group::Started) -> Self {
        self.started = Some(started);
        self
    }

    pub(crate) fn grace(&self) -> Duration {
        self.grace
    }

    /// The headless command for a session.
    pub fn launch(&self, spec: &SessionSpec, start: Start) -> Result<LaunchSpec, SpecError> {
        Ok(LaunchSpec {
            program: self.program.clone(),
            args: argv::session_args(spec, start)?,
            env: clean_env(self.parent_env.iter().cloned()),
            cwd: spec.cwd.clone(),
        })
    }

    /// The command for Open live, which the app runs in its terminal.
    pub fn open_live(&self, spec: &SessionSpec) -> Result<LaunchSpec, SpecError> {
        argv::open_live_launch(self.program.clone(), self.parent_env.iter().cloned(), spec)
    }

    async fn run(&self, spec: SessionSpec, start: Start) -> Result<SessionHandle, RuntimeError> {
        let launch = self.launch(&spec, start)?;
        let tap = match &self.wire_log {
            Some(dir) => Some(WireTap::open(dir, spec.id.as_str()).map_err(RuntimeError::Spawn)?),
            None => None,
        };
        spawn(&launch, self.grace, tap, self.started.as_ref())
    }
}

impl AgentRuntime for ClaudeRuntime {
    /// Starts the editor through its gate, in a group of its own. Its asks
    /// are answered here ([`unattended`]) and never reach the driver. The
    /// writers are gone only once the leader's exit is known and its group
    /// has ended.
    ///
    /// On Linux that also ends every Bash process, though none is in the
    /// group (measured on 2.1.351): Claude Code starts each Bash call in a
    /// session of its own, `sh` then `bwrap --die-with-parent
    /// --unshare-pid`, and that chain dies with claude, the kernel ending
    /// the sandbox's PID namespace with its init, `setsid` children
    /// included. On macOS (seatbelt, no PID namespace) only the group and
    /// its session are seen, and a child that called `setsid` can outlive
    /// the run: sandboxed, with no network and writes only in the tree,
    /// whose commit holds only the reviewed bytes.
    fn admitted_coder(&self, spec: AdmittedCoder) -> Option<SessionHandle> {
        self.coder(spec)
    }

    /// Claude Code's config folder is this runtime's: `CLAUDE_CONFIG_DIR`,
    /// else `HOME/.claude`, from the environment it was given.
    fn forget(
        &self,
        run: &leftovers::Run,
        step: crate::fdtree::Step,
    ) -> Result<crate::fdtree::Progress, leftovers::Error> {
        let config = leftovers::config_dir(
            self.parent_env
                .iter()
                .map(|(k, v)| (k.as_os_str(), v.as_os_str())),
        );
        leftovers::remove(config.as_deref(), run, step)
    }

    fn admitted_reviewer(
        &self,
        spec: crate::runtime::AdmittedReviewer,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(async move {
            if !self.program.is_absolute() {
                return Err(RuntimeError::Spawn(std::io::ErrorKind::InvalidInput.into()));
            }
            let cwd: PathBuf = spec.guard.lease.cwd().into();
            let settings_dir = admitted_settings_dir(&spec.tmp, &cwd)
                .ok_or_else(|| RuntimeError::Spawn(std::io::ErrorKind::InvalidInput.into()))?;
            let launch = LaunchSpec {
                program: self.program.clone(),
                args: argv::reviewer_args(&spec)?,
                env: self.admitted_env(&spec.tmp)?,
                cwd,
            };
            spawn_guarded(
                &launch,
                self.grace,
                None,
                None,
                Some(Guard::Review(spec.guard)),
                None,
                Some(&settings_dir),
            )
        })
    }

    fn admitted_assistant(
        &self,
        spec: crate::runtime::AdmittedAssistant,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(async move {
            let launch = LaunchSpec {
                program: self.program.clone(),
                args: argv::assistant_args(&spec)?,
                env: clean_env(self.parent_env.iter().cloned()),
                cwd: spec.cwd,
            };
            spawn(&launch, self.grace, None, None)
        })
    }

    fn live_launch(&self, spec: &SessionSpec) -> Result<crate::claude::LaunchSpec, RuntimeError> {
        Ok(self.open_live(spec)?)
    }

    fn capabilities(&self) -> RuntimeCaps {
        RuntimeCaps {
            resume: true,
            permission_host: true,
            structured_output: true,
            hooks: true,
            mcp: true,
            partial_text: true,
            open_live: true,
        }
    }

    fn start(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(self.run(spec, Start::New))
    }

    fn resume(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(self.run(spec, Start::Resume))
    }
}

/// Private sibling folder `<data>/claude-settings` for an admitted run's read-only
/// `--settings` file: outside both `CLAUDE_CODE_TMPDIR` (`<data>/claude-tmp/<run>`) and `cwd`.
fn admitted_settings_dir(tmp: &Path, cwd: &Path) -> Option<PathBuf> {
    let tmp_parent = tmp.parent().filter(|p| p.is_absolute())?;
    let dir = tmp_parent.with_file_name("claude-settings");
    if !dir.is_absolute()
        || dir == tmp_parent
        || dir.starts_with(cwd)
        || dir.starts_with(tmp_parent)
    {
        return None;
    }
    Some(dir)
}

/// Starts `launch` and the task that drives it. The process leads a group of its own,
/// listed in `started`, when given, until the task has seen it end.
pub(crate) fn spawn(
    launch: &LaunchSpec,
    grace: Duration,
    tap: Option<WireTap>,
    started: Option<&group::Started>,
) -> Result<SessionHandle, RuntimeError> {
    spawn_guarded(launch, grace, tap, started, None, None, None)
}

/// What an admitted session keeps until its group has ended.
enum Guard {
    Review(crate::runtime::ReviewGuard),
    Coder {
        gone: oneshot::Sender<()>,
        facts: RunFacts,
        /// The value of [`strays::VAR`] in its environment.
        nonce: String,
        /// Set once the leader is started.
        mark: Option<Mark>,
    },
}

fn spawn_guarded(
    launch: &LaunchSpec,
    grace: Duration,
    tap: Option<WireTap>,
    started: Option<&group::Started>,
    guard: Option<Guard>,
    gate: Option<Gate>,
    settings_base: Option<&Path>,
) -> Result<SessionHandle, RuntimeError> {
    // Keep the file until the group exits, independent of the MCP handshake.
    let mut args = launch.args.clone();
    let json = args
        .windows(2)
        .position(|pair| pair[0] == "--settings")
        .map(|i| i + 1)
        .ok_or_else(|| RuntimeError::Other("session settings missing".into()))?;
    let settings =
        McpConfigFile::settings_in(settings_base, &args[json]).map_err(RuntimeError::Spawn)?;
    args[json] = settings
        .path()
        .to_str()
        .ok_or_else(|| RuntimeError::Other("settings path is not UTF-8".into()))?
        .to_owned();
    let mut command = match gate {
        Some(gate) => gate.command(&launch.program),
        None => Process::new(&launch.program),
    };
    let mut child = command
        .args(args)
        .env_clear()
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&launch.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(false)
        .spawn()
        .map_err(RuntimeError::Spawn)?;
    let pid = child
        .id()
        .ok_or_else(|| RuntimeError::Other("the agent exited at once".into()))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        group::kill(pid);
        return Err(RuntimeError::Other("no pipes to the agent".into()));
    };
    let mut guard = guard;
    if let Some(Guard::Coder { nonce, mark, .. }) = &mut guard {
        match Mark::new(nonce, pid) {
            Ok(m) => *mark = Some(m),
            Err(_) => {
                group::kill(pid);
                return Err(RuntimeError::Other("the run's start can't be read".into()));
            }
        }
    }

    let (in_tx, in_rx) = mpsc::channel(16);
    let (err_tx, err_rx) = mpsc::channel(DIAGNOSTICS);
    let (write_tx, write_rx) = mpsc::unbounded_channel();
    let tasks = vec![
        tokio::spawn(read_stdout(
            BufReader::new(stdout),
            in_tx,
            tap.clone(),
            matches!(guard, Some(Guard::Review(_))),
        )),
        tokio::spawn(read_stderr(BufReader::new(stderr), err_tx, tap.clone())),
        tokio::spawn(write_stdin(stdin, write_rx, tap)),
    ];

    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let (ev_tx, ev_rx) = mpsc::channel(QUEUE);
    let slot = Arc::new(Mutex::new(Some(pid)));
    if let Some(s) = started {
        s.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::clone(&slot));
    }
    let on_drop: DropHook = {
        let slot = Arc::clone(&slot);
        Box::new(move || {
            if let Some(pgid) = *lock(&slot) {
                group::term(pgid);
            }
        })
    };
    let io = Io {
        child,
        commands: cmd_rx,
        events: ev_tx,
        stdout: in_rx,
        stderr: err_rx,
    };
    let st = State {
        guard,
        settings,
        pgid: pid,
        grace,
        commands_open: true,
        consumer: true,
        queue: VecDeque::new(),
        stdout_open: true,
        stderr_open: true,
        writer: Some(write_tx),
        pending: BTreeMap::new(),
        next_request: 0,
        exit: None,
        exited_at: None,
        kill_at: None,
        killed: false,
        watch_until: None,
        strays_until: None,
        strays: Strays::Unchecked,
        group_gone: false,
        exited_sent: false,
        stop_waiters: Vec::new(),
        slot,
    };
    tokio::spawn(drive(io, st, tasks));
    Ok(SessionHandle::new(cmd_tx, ev_rx, Some(pid), Some(on_drop)))
}

/// The look for processes that carry a Coder's mark ([`strays`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strays {
    /// Not looked for since the group was seen gone, or not yet cleared.
    Unchecked,
    /// A pass after the group's end found none.
    Cleared,
    /// One was still there at the bound.
    Outlived,
}

/// The one rule for reporting every writer gone: the leader's exit is known,
/// its group has ended, and for a marked run a pass after that end found no
/// process carrying the mark.
fn proven(
    exit: Option<(Option<i32>, Option<i32>)>,
    group_gone: bool,
    strays: Option<Strays>,
) -> bool {
    group_gone
        && exit.is_some_and(|(c, s)| c.is_some() || s.is_some())
        && strays.is_none_or(|s| s == Strays::Cleared)
}

fn lock(slot: &Mutex<Option<u32>>) -> std::sync::MutexGuard<'_, Option<u32>> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

type Reply = oneshot::Sender<Result<(), RuntimeError>>;

/// The ends the driver waits on. Kept apart from [`State`] so `select!` can borrow them
/// while a branch changes the state.
struct Io {
    child: Child,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<AgentEvent>,
    stdout: mpsc::Receiver<Vec<Inbound>>,
    stderr: mpsc::Receiver<String>,
}

struct State {
    guard: Option<Guard>,
    settings: McpConfigFile,
    pgid: u32,
    grace: Duration,
    commands_open: bool,
    /// The handle still reads events.
    consumer: bool,
    queue: VecDeque<AgentEvent>,
    stdout_open: bool,
    stderr_open: bool,
    /// `None` once the input is closed.
    writer: Option<mpsc::UnboundedSender<Vec<u8>>>,
    /// The requests waiting for an answer, with the input each asked for.
    pending: BTreeMap<RequestId, Value>,
    next_request: u64,
    /// The leader's exit: code and signal.
    exit: Option<(Option<i32>, Option<i32>)>,
    exited_at: Option<Instant>,
    kill_at: Option<Instant>,
    killed: bool,
    /// A guarded session's bound on looking for its group's end after KILL.
    watch_until: Option<Instant>,
    /// A Coder's bound on waiting, after its group, for the last process
    /// carrying its mark ([`strays`]).
    strays_until: Option<Instant>,
    /// Where the look for processes carrying a Coder's mark stands.
    strays: Strays,
    group_gone: bool,
    exited_sent: bool,
    stop_waiters: Vec<Reply>,
    /// The group the drop hook may signal; cleared once the group is gone.
    slot: Arc<Mutex<Option<u32>>>,
}

async fn drive(mut io: Io, mut st: State, tasks: Vec<JoinHandle<()>>) {
    loop {
        if st.exit.is_some()
            && !st.stdout_open
            && !st.stderr_open
            && (st.group_gone || (st.killed && !st.watching()))
            && !st.exited_sent
            && st.strays_settled()
        {
            st.finish();
        }
        if st.exited_sent && (st.queue.is_empty() || !st.consumer) {
            break;
        }
        let far = Instant::now() + Duration::from_secs(86_400);
        let kill_at = st.kill_at.unwrap_or(far);
        let pipes_until = st.exited_at.map_or(far, |t| t + PIPES_AFTER_EXIT);
        tokio::select! {
            biased;
            c = io.commands.recv(), if st.commands_open => st.command(c),
            s = io.child.wait(), if st.exit.is_none() => {
                st.exit = Some(match s {
                    Ok(s) => (s.code(), s.signal()),
                    Err(_) => (None, None),
                });
                st.exited_at = Some(Instant::now());
                st.leader_exited();
            }
            _ = sleep_until(kill_at), if st.kill_at.is_some() && !st.group_gone && !st.killed => {
                group::kill(st.pgid);
                st.killed = true;
                st.watch_until = st.guard.is_some().then(|| Instant::now() + KILLED);
            }
            _ = sleep(POLL), if st.exit.is_some() && !st.group_gone && st.watching() => {
                st.check_group();
            }
            // Wakes the loop, whose first check looks again.
            _ = sleep(POLL), if st.waiting_for_strays() => {}
            _ = sleep_until(pipes_until), if st.exit.is_some() && (st.stdout_open || st.stderr_open) => {
                if matches!(st.guard, Some(Guard::Review(_))) && st.stdout_open {
                    // An incomplete stream cannot establish a unique result.
                    st.push(AgentEvent::Diagnostic { line: String::new() });
                }
                st.stdout_open = false;
                st.stderr_open = false;
            }
            p = io.events.reserve(), if st.consumer && !st.queue.is_empty() => match p {
                Ok(p) => {
                    if let Some(e) = st.queue.pop_front() {
                        p.send(e);
                    }
                }
                Err(_) => {
                    st.consumer = false;
                    st.queue.clear();
                }
            },
            l = io.stdout.recv(), if st.stdout_open && st.queue.len() < QUEUE => match l {
                Some(items) => st.inbound(items),
                None => st.stdout_open = false,
            },
            l = io.stderr.recv(), if st.stderr_open => match l {
                Some(line) => {
                    if st.guard.is_none() && st.queue.len() < QUEUE + DIAGNOSTICS {
                        st.push(AgentEvent::Diagnostic { line });
                    }
                }
                None => st.stderr_open = false,
            },
        }
    }
    for t in &tasks {
        t.abort();
    }
}

impl State {
    /// Whether the group's end is still looked for: until KILL, and for a
    /// guarded session up to [`KILLED`] after it.
    fn watching(&self) -> bool {
        !self.killed || self.watch_until.is_some_and(|t| Instant::now() < t)
    }

    /// Whether the end may be reported now. Only a Coder whose group is gone
    /// waits, up to [`KILLED`], until no process carries its mark.
    fn strays_settled(&mut self) -> bool {
        if !self.group_gone || self.strays != Strays::Unchecked || !self.has_mark() {
            return true;
        }
        self.look_for_strays();
        if self.strays == Strays::Cleared {
            return true;
        }
        let now = Instant::now();
        if now >= *self.strays_until.get_or_insert(now + KILLED) {
            self.strays = Strays::Outlived;
            return true;
        }
        false
    }

    fn has_mark(&self) -> bool {
        matches!(&self.guard, Some(Guard::Coder { mark: Some(_), .. }))
    }

    /// One pass over the processes, made only once the group is seen gone.
    fn look_for_strays(&mut self) {
        if let Some(Guard::Coder {
            mark: Some(mark), ..
        }) = &self.guard
            && self.group_gone
            && !mark.carried()
        {
            self.strays = Strays::Cleared;
        }
    }

    fn waiting_for_strays(&self) -> bool {
        self.strays_until.is_some() && self.strays == Strays::Unchecked && !self.exited_sent
    }

    fn push(&mut self, e: AgentEvent) {
        if self.consumer {
            self.queue.push_back(e);
        }
    }

    fn write(&self, line: Vec<u8>) -> Result<(), RuntimeError> {
        if self.exit.is_some() || self.kill_at.is_some() {
            return Err(RuntimeError::Gone);
        }
        let w = self.writer.as_ref().ok_or(RuntimeError::InputClosed)?;
        w.send(line).map_err(|_| RuntimeError::Gone)
    }

    fn command(&mut self, c: Option<Command>) {
        let Some(c) = c else {
            // The handle is gone; its drop hook has sent SIGTERM.
            self.commands_open = false;
            self.consumer = false;
            self.queue.clear();
            self.begin_stop();
            return;
        };
        match c {
            Command::Send(text, tx) => {
                let _ = tx.send(self.write(wire::user_line(&text)));
            }
            Command::Answer(id, answer, tx) => {
                let _ = tx.send(self.answer(id, &answer));
            }
            Command::Interrupt(tx) => {
                self.next_request += 1;
                let id = format!("armageddon-{}", self.next_request);
                let _ = tx.send(self.write(wire::interrupt_line(&id)));
            }
            Command::CloseInput(tx) => {
                self.writer = None;
                let _ = tx.send(Ok(()));
            }
            Command::Stop(tx) => {
                if self.exited_sent {
                    let _ = tx.send(Ok(()));
                } else {
                    self.stop_waiters.push(tx);
                    self.begin_stop();
                }
            }
        }
    }

    fn answer(&mut self, id: RequestId, answer: &PermissionAnswer) -> Result<(), RuntimeError> {
        let Some(input) = self.pending.get(&id) else {
            return Err(RuntimeError::NotPending(id));
        };
        self.write(wire::answer_line(&id, input, answer))?;
        self.pending.remove(&id);
        Ok(())
    }

    fn begin_stop(&mut self) {
        if !self.group_gone && self.kill_at.is_none() {
            group::term(self.pgid);
            self.kill_at = Some(Instant::now() + self.grace);
        }
    }

    fn leader_exited(&mut self) {
        self.writer = None;
        if group::alive(self.pgid) {
            // What is left of the group (the MCP server, a hook) goes too.
            self.begin_stop();
        } else {
            self.check_group();
        }
    }

    /// Whether the group has ended; once it has, its number is never signalled again.
    fn check_group(&mut self) {
        let mut slot = lock(&self.slot);
        if !group::alive(self.pgid) {
            self.group_gone = true;
            *slot = None;
        }
    }

    fn cancel_pending(&mut self) {
        for (request_id, _) in std::mem::take(&mut self.pending) {
            self.push(AgentEvent::PermissionCancelled { request_id });
        }
    }

    fn inbound(&mut self, items: Vec<Inbound>) {
        for item in items {
            match item {
                Inbound::Event(e) => {
                    if matches!(e, AgentEvent::Result(_)) {
                        // The turn is over: nothing it asked can be answered now.
                        self.cancel_pending();
                    }
                    self.push(e);
                }
                Inbound::Permission(p) => {
                    if let Some(Guard::Coder { facts, .. }) = &self.guard {
                        // Nobody to ask: answered here, never forwarded. A
                        // refused call is in the result's permission_denials.
                        let answer = unattended(facts, &p);
                        let _ = self.write(wire::answer_line(&p.request_id, &p.input, &answer));
                        continue;
                    }
                    self.pending.insert(p.request_id.clone(), p.input.clone());
                    self.push(AgentEvent::PermissionRequest(p));
                }
                Inbound::Cancelled(request_id) => {
                    if self.pending.remove(&request_id).is_some() {
                        self.push(AgentEvent::PermissionCancelled { request_id });
                    }
                }
                Inbound::Unsupported {
                    request_id,
                    subtype,
                } => {
                    let _ = self.write(wire::unsupported_line(&request_id, &subtype));
                }
            }
        }
    }

    fn finish(&mut self) {
        if self.guard.is_some() && !self.group_gone {
            // KILL may have been sent without confirming the group's exit.
            // In that case the caller must retain the checkout for reconciliation.
            self.check_group();
            // Seen gone only now: the mark is looked for once, here, never assumed.
            self.look_for_strays();
        }
        let marked = self.has_mark();
        if let Some(guard) = self.guard.take() {
            let gone = match guard {
                Guard::Review(guard) => {
                    drop(guard.lease);
                    guard.gone
                }
                Guard::Coder { gone, .. } => gone,
            };
            if proven(self.exit, self.group_gone, marked.then_some(self.strays)) {
                let _ = gone.send(());
            }
        }
        self.settings.remove();
        *lock(&self.slot) = None;
        self.cancel_pending();
        let (code, signal) = self.exit.unwrap_or((None, None));
        self.push(AgentEvent::Exited { code, signal });
        self.exited_sent = true;
        for w in self.stop_waiters.drain(..) {
            let _ = w.send(Ok(()));
        }
    }
}

async fn write_stdin(
    mut stdin: ChildStdin,
    mut lines: mpsc::UnboundedReceiver<Vec<u8>>,
    tap: Option<WireTap>,
) {
    while let Some(line) = lines.recv().await {
        if let Some(t) = &tap {
            t.write(Stream::In, &line);
        }
        if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
    // The sender is gone: closing stdin tells `claude` no more is coming.
}

// Bound the entire review stream as well as individual lines. An unread
// line could hide a second result. Fail closed even on invalid UTF-8.
async fn read_review<R: AsyncBufRead + Unpin>(mut r: R, out: mpsc::Sender<Vec<Inbound>>) {
    let mut remaining = MAX_LINE;
    loop {
        let line = match read_line_capped(&mut r, remaining.min(4 << 20)).await {
            Ok(Some(Ok(line))) if line.ends_with(b"\n") => line,
            Ok(None) => return,
            _ => break,
        };
        remaining -= line.len();
        let Some(items) = wire::review_line(&line) else {
            break;
        };
        if !items.is_empty() && out.send(items).await.is_err() {
            return;
        }
    }
    let _ = out
        .send(vec![Inbound::Event(AgentEvent::Diagnostic {
            line: String::new(),
        })])
        .await;
}

async fn read_stdout<R: AsyncBufRead + Unpin>(
    mut r: R,
    out: mpsc::Sender<Vec<Inbound>>,
    tap: Option<WireTap>,
    review: bool,
) {
    if review {
        return read_review(r, out).await;
    }
    loop {
        let items = match read_line_capped(&mut r, MAX_LINE).await {
            Ok(Some(Ok(line))) => {
                if let Some(t) = &tap {
                    t.write(Stream::Out, &line);
                }
                wire::parse_line(&String::from_utf8_lossy(&line))
            }
            Ok(Some(Err(len))) => vec![Inbound::Event(AgentEvent::Diagnostic {
                line: format!("[a stdout line of {len} bytes, not read]"),
            })],
            Ok(None) | Err(_) => return,
        };
        if !items.is_empty() && out.send(items).await.is_err() {
            return;
        }
    }
}

async fn read_stderr<R: AsyncBufRead + Unpin>(
    mut r: R,
    out: mpsc::Sender<String>,
    tap: Option<WireTap>,
) {
    loop {
        let line = match read_line_capped(&mut r, MAX_STDERR_LINE).await {
            Ok(Some(Ok(line))) => {
                if let Some(t) = &tap {
                    t.write(Stream::Err, &line);
                }
                String::from_utf8_lossy(&line)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned()
            }
            Ok(Some(Err(len))) => format!("[a stderr line of {len} bytes]"),
            Ok(None) | Err(_) => return,
        };
        // Never waits: a full channel drops the line, so stderr can't hold up the rest.
        if let Err(mpsc::error::TrySendError::Closed(_)) = out.try_send(line) {
            return;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Stream {
    In,
    Out,
    Err,
}

/// A session's raw lines, appended to three files (a resume adds to the same ones).
#[derive(Clone)]
pub(crate) struct WireTap(Arc<[Mutex<std::fs::File>; 3]>);

impl WireTap {
    pub(crate) fn open(dir: &std::path::Path, id: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let f = |name: String| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(name))
                .map(Mutex::new)
        };
        Ok(Self(Arc::new([
            f(format!("{id}.in.jsonl"))?,
            f(format!("{id}.out.jsonl"))?,
            f(format!("{id}.err.txt"))?,
        ])))
    }

    fn write(&self, stream: Stream, line: &[u8]) {
        use std::io::Write;
        let i = match stream {
            Stream::In => 0,
            Stream::Out => 1,
            Stream::Err => 2,
        };
        let mut f = self.0[i]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = f.write_all(line);
        if !line.ends_with(b"\n") {
            let _ = f.write_all(b"\n");
        }
    }
}

/// One line, newline included. `Err(len)` for a line longer than `max`, which is read
/// through but not kept. `None` at the end.
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Option<Result<Vec<u8>, usize>>> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(match total {
                0 => None,
                n if n > max => Some(Err(n)),
                _ => Some(Ok(buf)),
            });
        }
        let (n, done) = match avail.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (avail.len(), false),
        };
        if total + n <= max {
            buf.extend_from_slice(&avail[..n]);
        } else {
            buf = Vec::new();
        }
        total += n;
        r.consume(n);
        if done {
            return Ok(Some(if total > max { Err(total) } else { Ok(buf) }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_are_gone_only_with_a_known_exit_an_ended_group_and_no_marked_stray() {
        let code = Some((Some(0), None));
        let signal = Some((None, Some(9)));
        assert!(proven(code, true, None));
        assert!(proven(signal, true, None));
        assert!(proven(code, true, Some(Strays::Cleared)));
        // A group first seen gone with no pass after it proves nothing.
        assert!(!proven(code, true, Some(Strays::Unchecked)));
        assert!(!proven(code, true, Some(Strays::Outlived)));
        assert!(!proven(code, false, None));
        assert!(!proven(code, false, Some(Strays::Cleared)));
        assert!(!proven(None, true, None));
        assert!(!proven(Some((None, None)), true, Some(Strays::Cleared)));
    }

    /// The group ends while a process outside it (setsid) still holds the pipes, so the
    /// session itself finishes only later: its number is forgotten at once all the same.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_group_is_forgotten_as_soon_as_it_is_seen_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let launch = LaunchSpec {
            program: "/bin/sh".into(),
            // The sleep leaves the group before the shell, its leader, exits.
            args: vec![
                "-c".into(),
                "setsid sleep 4 & sleep 0.5; exit 0".into(),
                "--settings".into(),
                "{}".into(),
            ],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: tmp.path().to_owned(),
        };
        let started = group::Started::default();
        let _h = spawn(&launch, Duration::from_secs(3), None, Some(&started)).unwrap();
        let slot = started.lock().unwrap()[0].clone();
        // The shell exits at 0.5 s; the session would finish only at 2.5 s, once
        // PIPES_AFTER_EXIT is over.
        let cleared = tokio::time::timeout(Duration::from_millis(1800), async {
            while slot.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(cleared.is_ok(), "the ended group is still listed");
    }

    #[tokio::test]
    async fn a_session_that_ended_leaves_no_group_to_signal() {
        let tmp = tempfile::tempdir().unwrap();
        let launch = LaunchSpec {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "exit 0".into(),
                "--settings".into(),
                "{}".into(),
            ],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: tmp.path().to_owned(),
        };
        let started = group::Started::default();
        let mut h = spawn(&launch, Duration::from_secs(3), None, Some(&started)).unwrap();
        let pgid = h.pid().unwrap();
        // Listed while it may be there.
        let listed: Vec<Option<u32>> = started
            .lock()
            .unwrap()
            .iter()
            .map(|s| *s.lock().unwrap())
            .collect();
        assert!(listed == [Some(pgid)] || listed == [None], "{listed:?}");
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            while h.next_event().await.is_some() {}
        })
        .await;
        assert!(ended.is_ok(), "the session didn't end");
        // Seen to end: its number is free, and nothing may signal it again.
        let listed: Vec<Option<u32>> = started
            .lock()
            .unwrap()
            .iter()
            .map(|s| *s.lock().unwrap())
            .collect();
        assert_eq!(listed, [None]);
        let t = std::time::Instant::now();
        assert_eq!(
            group::end_all(&started, Duration::from_secs(3)).await,
            Vec::<u32>::new()
        );
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
    }

    #[tokio::test]
    async fn long_lines_are_skipped_not_kept() {
        let data = b"short\nmuch too long\nok\nend";
        let mut r = BufReader::with_capacity(4, &data[..]);
        let mut got = Vec::new();
        while let Some(l) = read_line_capped(&mut r, 8).await.unwrap() {
            got.push(l.map(|b| String::from_utf8(b).unwrap()));
        }
        assert_eq!(
            got,
            vec![
                Ok("short\n".into()),
                Err(14),
                Ok("ok\n".into()),
                Ok("end".into())
            ]
        );
    }
}
