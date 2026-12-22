//! A run's MCP endpoint: the Unix socket `armctl mcp` relays to, for one claude process.
//!
//! # Which fence holds, in order
//!
//! 1. **The 0700 folder and the peer's uid.** The folder is outside every worktree and run
//!    folder; the peer must run as us.
//! 2. **One connection per claude process.** The endpoint accepts the first valid connection,
//!    made by `armctl mcp` at claude's startup, then stops listening and unlinks its socket.
//!    This is the real lock. On macOS there is no pid namespace, so a coder's Bash can read
//!    claude's argv and `exec` into a child of claude: only the missing socket stops it
//!    there.
//! 3. **The parent pid.** The peer's parent must be that run's claude, whose pid the driver
//!    gives after spawning it ([`ParentPid::set`]). Claude Code starts an MCP server as its
//!    direct child (measured, 2.1.348).
//! 4. **The secret.** It is never on a command line, which any local process can read
//!    outside a pid namespace. claude's `--mcp-config` names a file holding it, 0600 in a
//!    fresh 0700 folder ([`Endpoint::write_config`]), which goes with the socket. Still the
//!    weakest of the four: 2 and 3 are never loosened on its strength.
//!
//! What it needs to hold:
//! - **A deadline.** No valid connection within [`DEADLINE`] of the pid being given (or of
//!   the bind, if no pid ever comes) closes the endpoint and unlinks it: [`End::NeverConnected`].
//! - **Attempts run side by side**, each bounded ([`ATTEMPT_TIME`], [`SECRET_LINE_MAX`]); the
//!   first valid one wins and the rest are closed, so a slow stranger can't hold the accept.
//! - **A connection that closes** is reported ([`End::Closed`]): the daemon ends a run that is
//!   still live as failed, since no run goes on without its tools.
//!
//! The secret is kept in memory, and on disk only in the `--mcp-config` file while claude
//! starts: until the first valid connection, or the deadline.
//!
//! # Where it binds
//!
//! A Unix socket's path is short: at most [`MAX_SOCKET_PATH`] bytes, 107 on Linux and 103 on
//! macOS. The socket is `<folder>/<16 hex>.sock`, 22 bytes past the folder, so the folder's
//! path must leave room for that: 81 bytes at most on macOS, the tighter of the two.
//! [`check_dir`] says whether a folder does, naming the path and its length when it
//! doesn't, and [`Endpoint::bind`] checks it before making anything.
//!
//! - **The daemon's endpoint folder** (chosen when the daemon first starts runs) is a short
//!   private folder of its own that passes [`check_dir`] on both systems, checked when the
//!   daemon starts: never one under the data folder, whose path is the person's to choose.
//! - **The probe** binds in a fresh 0700 folder of its own in the system's temporary folder,
//!   removed when its check ends.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::host::ToolHost;
use super::server::Server;
use crate::spec::{McpConfigFile, McpServer};

/// The environment variable `armctl mcp` reads the secret from.
pub const SECRET_ENV: &str = "ARMAGEDDON_MCP_SECRET";
/// How long a run has to connect, from the pid being given (or the bind).
pub const DEADLINE: Duration = Duration::from_secs(10);
/// How long one attempt has to send its secret line.
pub const ATTEMPT_TIME: Duration = Duration::from_secs(5);
/// The longest secret line read.
pub const SECRET_LINE_MAX: usize = 128;
/// Maximum concurrent authentication attempts accepted at once.
pub const MAX_ATTEMPTS: usize = 16;
/// The longest path a Unix socket can bind here, in bytes: `sun_path` less its NUL.
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH: usize = 103;
/// The longest path a Unix socket can bind here, in bytes: `sun_path` less its NUL.
#[cfg(not(target_os = "macos"))]
pub const MAX_SOCKET_PATH: usize = 107;

/// The socket's name in its folder, with a stand-in for its random part.
const NAME_SHOWN: &str = "<16 hex>.sock";

/// Whether a socket of the endpoint's in `dir` fits [`MAX_SOCKET_PATH`]. When it doesn't, the
/// words name the path and its length.
pub fn check_dir(dir: &Path) -> io::Result<()> {
    // As long as any name `bind` makes: 16 hex digits and `.sock`.
    let len = dir.join("0123456789abcdef.sock").as_os_str().len();
    if len <= MAX_SOCKET_PATH {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "the endpoint's socket path is {len} bytes, more than the {MAX_SOCKET_PATH} a Unix \
             socket allows here: {}",
            dir.join(NAME_SHOWN).display()
        ),
    ))
}

/// How an endpoint ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// No valid connection came in time.
    NeverConnected,
    /// The connection was made, served and has closed.
    Closed,
}

/// Where the driver gives the endpoint its claude's pid.
#[derive(Debug, Clone)]
pub struct ParentPid {
    sender: Arc<watch::Sender<Option<Given>>>,
    until: Instant,
}

/// The pid, and when it was given: the deadline runs from then.
type Given = (u32, Instant);

impl ParentPid {
    pub fn set(&self, pid: u32) {
        self.sender.send_replace(Some((pid, Instant::now())));
    }

    pub(crate) fn available(&self) -> bool {
        Instant::now() < self.until && self.sender.borrow().is_none()
    }

    /// A live start may neither replace an earlier parent nor revive a
    /// listener whose initial deadline has passed.
    pub(crate) fn register(&self, pid: u32) -> bool {
        self.sender.send_if_modified(|current| {
            let now = Instant::now();
            if current.is_some() || now >= self.until {
                return false;
            }
            *current = Some((pid, now));
            true
        })
    }

    #[cfg(any(test, feature = "fake"))]
    pub(crate) fn simulated() -> Self {
        Self {
            sender: Arc::new(watch::channel(None).0),
            until: Instant::now() + DEADLINE,
        }
    }
}

/// One claude process's endpoint.
pub struct Endpoint {
    path: PathBuf,
    secret: String,
    listener: Option<UnixListener>,
    /// Whether the socket file is gone: then [`Drop`] has nothing to do.
    unlinked: bool,
    /// The `--mcp-config` file, with the secret: gone with the socket.
    config: Option<McpConfigFile>,
    parent: Arc<watch::Sender<Option<Given>>>,
    /// Ours: the socket file's owner.
    uid: u32,
    bound_at: Instant,
    deadline: Duration,
    attempt_time: Duration,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("path", &self.path)
            .field("secret", &"[redacted]")
            .field("unlinked", &self.unlinked)
            .field("uid", &self.uid)
            .field("deadline", &self.deadline)
            .field("attempt_time", &self.attempt_time)
            .finish_non_exhaustive()
    }
}

#[allow(unsafe_code)]
fn euid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Makes `dir` 0700 if it is missing; one that exists must be a folder that only its owner
/// can enter.
fn private_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        }
        Err(e) => Err(e),
        Ok(m) if !m.is_dir() => Err(io::Error::other(format!(
            "{} is not a folder",
            dir.display()
        ))),
        Ok(m) if m.uid() != euid() => Err(io::Error::other(format!(
            "{} is owned by uid {}, not ours",
            dir.display(),
            m.uid()
        ))),
        Ok(m) if m.mode() & 0o077 != 0 => Err(io::Error::other(format!(
            "{} can be entered by others (mode {:o})",
            dir.display(),
            m.mode() & 0o777
        ))),
        Ok(_) => Ok(()),
    }
}

impl Endpoint {
    /// Binds a socket with a random name in `dir`, which the caller chooses: the daemon's
    /// runtime folder, or a test's own.
    pub fn bind(dir: &Path) -> io::Result<Self> {
        check_dir(dir)?;
        private_dir(dir)?;
        let path = dir.join(format!("{}.sock", random_hex(8)?));
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let uid = fs::metadata(&path)?.uid();
        Ok(Self {
            uid,
            path,
            secret: random_hex(32)?,
            listener: Some(listener),
            unlinked: false,
            config: None,
            parent: Arc::new(watch::channel(None).0),
            bound_at: Instant::now(),
            deadline: DEADLINE,
            attempt_time: ATTEMPT_TIME,
        })
    }

    /// Shorter bounds, for tests.
    pub fn with_bounds(mut self, deadline: Duration, attempt_time: Duration) -> Self {
        self.deadline = deadline;
        self.attempt_time = attempt_time;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn secret(&self) -> &str {
        &self.secret
    }

    pub fn parent(&self) -> ParentPid {
        ParentPid {
            sender: Arc::clone(&self.parent),
            until: self.bound_at + self.deadline,
        }
    }

    /// The MCP server entry for `--mcp-config`: `armctl mcp --socket PATH`, with the secret
    /// in its environment.
    pub fn mcp_server(&self, armctl: &str) -> McpServer {
        McpServer {
            command: armctl.to_owned(),
            args: vec![
                "mcp".into(),
                "--socket".into(),
                self.path.to_string_lossy().into_owned(),
            ],
            env: vec![(SECRET_ENV.to_owned(), self.secret.clone())],
        }
    }

    /// Writes [`mcp_server`](Self::mcp_server)'s `--mcp-config` file in a fresh 0700 folder
    /// beside the socket, and returns its path. The file goes with the socket: at the first
    /// valid connection, at the deadline, or when the endpoint is dropped.
    pub fn write_config(&mut self, armctl: &str) -> io::Result<PathBuf> {
        self.write_config_with_extra(armctl, &BTreeMap::new())
    }

    /// Writes `--mcp-config` with Armageddon's server plus any enabled user-level MCP servers.
    pub fn write_config_with_extra(
        &mut self,
        armctl: &str,
        extra: &BTreeMap<String, serde_json::Value>,
    ) -> io::Result<PathBuf> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("the socket has no folder"))?
            .to_owned();
        let file = McpConfigFile::write_with_extra(&dir, &self.mcp_server(armctl), extra)?;
        let path = file.path().to_owned();
        self.config = Some(file);
        Ok(path)
    }

    fn unlink(&mut self) {
        self.listener = None;
        self.config = None;
        let _ = fs::remove_file(&self.path);
        self.unlinked = true;
    }

    /// The first valid connection, or [`End::NeverConnected`] at the deadline. Either way the
    /// socket is gone after.
    pub async fn accept(mut self) -> Result<UnixStream, End> {
        let Some(listener) = self.listener.take() else {
            return Err(End::NeverConnected);
        };
        let bind_deadline = self.bound_at + self.deadline;
        let mut given = *self.parent.borrow();
        let mut attempts: JoinSet<Option<UnixStream>> = JoinSet::new();
        let won = loop {
            let deadline = match given {
                None => bind_deadline,
                Some((_, at)) if at < bind_deadline => at + self.deadline,
                Some(_) => break None,
            };
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => {
                    // Registration can only extend the bind timer. Check its timestamp
                    // here so a timely PID wins even when the listener wakes late.
                    if given.is_some() {
                        break None;
                    }
                    given = *self.parent.borrow();
                    if given.is_none_or(|(_, at)| at + self.deadline <= Instant::now()) {
                        break None;
                    }
                }
                conn = listener.accept(), if attempts.len() < MAX_ATTEMPTS => {
                    if let Ok((stream, _)) = conn {
                        let (secret, parent, time) =
                            (self.secret.clone(), self.parent.subscribe(), self.attempt_time);
                        attempts.spawn(attempt(stream, self.uid, secret, parent, time));
                    }
                }
                Some(done) = attempts.join_next(), if !attempts.is_empty() => {
                    if let Ok(Some(stream)) = done {
                        break Some(stream);
                    }
                }
            }
        };
        attempts.abort_all();
        drop(listener);
        self.unlink();
        won.ok_or(End::NeverConnected)
    }

    /// Accepts, then serves `server` over the connection until it closes.
    pub async fn serve<H: ToolHost + ?Sized + 'static>(self, server: Server<H>) -> End {
        let stream = match self.accept().await {
            Ok(s) => s,
            Err(end) => return end,
        };
        let (read, write) = stream.into_split();
        let _ = server.serve(read, write).await;
        End::Closed
    }
}

impl Drop for Endpoint {
    /// Also when `accept` is dropped before it ends (the run stopped before claude connected):
    /// it holds the listener then, and the socket file must go all the same.
    fn drop(&mut self) {
        if !self.unlinked {
            self.unlink();
        }
    }
}

/// Equal, in time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// The connecting peer's `(uid, pid)` at connect time.
/// On macOS, uses `getpeereid` + `LOCAL_PEERPID` (not tokio's `peer_cred`, which reads
/// `LOCAL_PEEREPID`, the effective pid a process can spoof).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn peer_uid_pid(stream: &UnixStream) -> Option<(u32, u32)> {
    use std::os::fd::AsRawFd as _;
    let fd = stream.as_raw_fd();
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `fd` is a valid open socket descriptor; `uid` and `gid` are writable.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return None;
    }
    let mut pid: libc::pid_t = 0;
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::pid_t>()).ok()?;
    // SAFETY: `fd` is a valid open socket descriptor; `pid` is writable for `len` bytes.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    Some((uid, u32::try_from(pid).ok()?))
}

#[cfg(not(target_os = "macos"))]
fn peer_uid_pid(stream: &UnixStream) -> Option<(u32, u32)> {
    let cred = stream.peer_cred().ok()?;
    Some((cred.uid(), u32::try_from(cred.pid()?).ok()?))
}

/// One connection's checks, in the fences' order: uid, secret, parent. `None` closes it.
async fn attempt(
    stream: UnixStream,
    uid: u32,
    secret: String,
    mut parent: watch::Receiver<Option<Given>>,
    time: Duration,
) -> Option<UnixStream> {
    tokio::time::timeout(time, async move {
        let (peer_uid, peer) = peer_uid_pid(&stream)?;
        if peer_uid != uid {
            return None;
        }
        let mut stream = stream;
        // A byte at a time, so nothing past the secret's newline is read here: the relay sends
        // claude's first request straight after it.
        let mut line = Vec::with_capacity(SECRET_LINE_MAX);
        loop {
            let b = stream.read_u8().await.ok()?;
            if b == b'\n' {
                break;
            }
            if line.len() == SECRET_LINE_MAX {
                return None;
            }
            line.push(b);
        }
        if !same(&line, secret.as_bytes()) {
            return None;
        }
        // The pid may come just after claude has started its server.
        let (expected, _) = (*parent.wait_for(Option::is_some).await.ok()?)?;
        if parent_of(peer)? != expected {
            return None;
        }
        Some(stream)
    })
    .await
    .ok()
    .flatten()
}

/// What the system says about a process.
#[derive(Debug, PartialEq, Eq)]
pub struct Process {
    pub parent: u32,
    /// When it started: on Linux since the boot, on macOS as a time of day.
    pub start: u64,
    /// It has ended, and its parent hasn't asked for its status yet.
    pub ended: bool,
}

/// A process's parent pid.
pub fn parent_of(pid: u32) -> Option<u32> {
    process(pid).map(|p| p.parent)
}

/// What the system says about the process with this pid now.
#[cfg(target_os = "linux")]
pub fn process(pid: u32) -> Option<Process> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    from_stat(&String::from_utf8_lossy(&stat))
}

#[cfg(target_os = "linux")]
fn from_stat(stat: &str) -> Option<Process> {
    // `pid (comm) state ppid …`: comm may hold spaces and parentheses. The start is the 20th
    // field after it.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    Some(Process {
        ended: matches!(fields.next()?, "Z" | "X"),
        parent: fields.next()?.parse().ok()?,
        start: fields.nth(17)?.parse().ok()?,
    })
}

/// What the system says about the process with this pid now.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn process(pid: u32) -> Option<Process> {
    let mut info: libc::proc_bsdinfo = unsafe {
        // SAFETY: proc_bsdinfo is plain old data; all zeroes is a valid value.
        std::mem::zeroed()
    };
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: `info` is a valid, writable proc_bsdinfo of `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    let seconds = info.pbi_start_tvsec.saturating_mul(1_000_000);
    (n == size).then_some(Process {
        parent: info.pbi_ppid,
        start: seconds.saturating_add(info.pbi_start_tvusec),
        ended: info.pbi_status == libc::SZOMB,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod stat {
    use super::*;

    #[test]
    fn a_program_name_cannot_forge_a_process() {
        let stat = |name: &str, state: &str| {
            format!(
                "42 ({name}) {state} 7 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 123 4"
            )
        };
        for name in ["bridge", "a) S 1 (b", ") ) 5 5 5"] {
            for (state, ended) in [("S", false), ("Z", true)] {
                let process = Process {
                    parent: 7,
                    start: 987_654,
                    ended,
                };
                assert_eq!(from_stat(&stat(name, state)), Some(process));
            }
        }
        assert_eq!(from_stat("42 (cut"), None);
    }
}

#[cfg(test)]
mod live_parent {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_first_pid_is_final_and_a_late_pid_cannot_extend_the_deadline() {
        let parent = ParentPid::simulated();
        assert!(parent.register(42));
        assert!(!parent.register(43));
        assert_eq!(parent.sender.borrow().map(|(pid, _)| pid), Some(42));
        let late = ParentPid::simulated();
        tokio::time::advance(DEADLINE).await;
        assert!(!late.register(42));
        assert!(late.sender.borrow().is_none());
    }
}
