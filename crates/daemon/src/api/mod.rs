//! The local API on its Unix socket (plan §3.3): the app's and armctl's way in.
//!
//! - **The socket** is mode 0600 in a folder of mode 0700 that is the daemon's own. The daemon's
//!   lock on `<socket>.lock` (`crate::daemon`) is taken before this binds, so only one daemon
//!   ever probes or replaces it: a socket file that answers belongs to a daemon without that
//!   lock, and this one refuses to start; one that doesn't answer is stale, and is replaced.
//! - **Each connection** is checked once, at accept ([`peer`]): another account's is closed
//!   before anything is read, and only the app gets `decide`.
//! - **Stopping:** no new connection is accepted, the connections stop reading, and the calls in
//!   flight get [`ApiConfig::call_grace`] to finish before they are aborted.

pub(crate) mod agents;
mod attention;
pub mod conn;
pub mod live;
pub mod methods;
pub mod peer;
mod permissions;
pub mod proposals;
mod search;
pub mod settled;
pub mod topics;
pub mod view;

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_proto::Timestamp;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::ingest::StatusBoard;
use crate::registry::Registry;
use crate::store::StoreHandle;
use crate::supervisor::Supervisor;
use crate::timer::Timer;
pub use conn::Limits;
pub use topics::Topics;

/// What the methods answer from.
pub struct Ctx {
    pub(crate) agents: Option<crate::agents::Commands>,
    pub registry: Arc<Registry>,
    pub supervisor: Arc<Supervisor>,
    pub store: StoreHandle,
    pub status_board: Arc<StatusBoard>,
    pub topics: Topics,
    /// M4's calls that return what core decided, carried inside their store job.
    pub executor: Arc<crate::executor::Executor>,
    /// Where each call marks what it changed, for the topics.
    pub changes: Arc<crate::changes::Changes>,
    pub payloads: Arc<crate::payload::Payloads>,
    /// `--dev`: `dev.propose` is served.
    pub dev: bool,
    pub timer: Arc<dyn Timer>,
    /// Resolved path to the user's `~/.claude.json` for MCP discovery.
    pub claude_json: Option<PathBuf>,
    pub info: Info,
}

/// The daemon's facts for `status`.
#[derive(Clone, Debug)]
pub struct Info {
    pub started_at: Timestamp,
    pub data_dir: PathBuf,
    pub socket: PathBuf,
    pub port: u16,
}

#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// The `armageddon` that may decide, its path as the kernel reports a running binary's.
    pub app: PathBuf,
    pub limits: Limits,
    /// How long calls in flight get to finish when the daemon stops.
    pub call_grace: Duration,
}

/// The calls in flight, on every connection: a stop waits for them, then aborts what is left.
#[derive(Default)]
pub struct Calls {
    set: Mutex<CallSet>,
    readers: search::Readers,
}

#[derive(Default)]
struct CallSet {
    running: JoinSet<()>,
    /// Finished: a call that comes after is not run.
    closed: bool,
}

impl Calls {
    fn set(&self) -> std::sync::MutexGuard<'_, CallSet> {
        self.set.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn spawn(&self, call: impl Future<Output = ()> + Send + 'static) {
        let mut set = self.set();
        if set.closed {
            return;
        }
        while set.running.try_join_next().is_some() {}
        set.running.spawn(call);
    }

    /// Waits up to `grace` for every call to end, then aborts the rest. Returns how many were
    /// aborted. No call starts after.
    async fn finish(&self, grace: Duration) -> usize {
        let mut set = {
            let mut calls = self.set();
            calls.closed = true;
            std::mem::take(&mut calls.running)
        };
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            match tokio::time::timeout_at(deadline, set.join_next()).await {
                Ok(Some(_)) => {}
                Ok(None) => return 0,
                Err(_) => break,
            }
        }
        let left = set.len();
        set.abort_all();
        while set.join_next().await.is_some() {}
        left
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    /// Another daemon answers on the socket.
    #[error("another daemon answers on {0}")]
    AlreadyRunning(PathBuf),
    /// The folder can't be the socket's: another account's, or open to others.
    #[error("{path}: {why}")]
    Folder { path: PathBuf, why: &'static str },
    /// Something that isn't a socket is where the socket goes.
    #[error("{0} is in the way and isn't a socket")]
    NotASocket(PathBuf),
    #[error("{0}: {1}")]
    Io(PathBuf, io::Error),
}

/// Makes the socket's folder, mode 0700, or checks an existing one is the daemon's own and
/// closed to others.
pub fn socket_folder(socket: &Path) -> Result<(), SocketError> {
    let Some(dir) = socket.parent() else {
        return Err(SocketError::Folder {
            path: socket.to_owned(),
            why: "the socket's path has no folder",
        });
    };
    let io = |e| SocketError::Io(dir.to_owned(), e);
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(io)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)
        }
        Err(e) => Err(io(e)),
        Ok(meta) if !meta.is_dir() => Err(SocketError::Folder {
            path: dir.to_owned(),
            why: "not a folder",
        }),
        Ok(meta) if meta.uid() != peer::my_uid() => Err(SocketError::Folder {
            path: dir.to_owned(),
            why: "another account's folder",
        }),
        Ok(meta) if meta.mode() & 0o077 != 0 => Err(SocketError::Folder {
            path: dir.to_owned(),
            why: "open to other accounts: it must be mode 0700",
        }),
        Ok(_) => Ok(()),
    }
}

/// The socket, bound and not served yet. Dropped, its file goes with it: a start that fails
/// after the bind leaves no socket nothing listens on.
pub struct ApiSocket {
    listener: UnixListener,
    file: SocketFile,
}

/// The socket's file, removed when this is dropped, and only if it is still the one bound: a
/// later daemon's own isn't touched.
struct SocketFile {
    path: PathBuf,
    /// The bound file's (dev, inode).
    id: (u64, u64),
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.id) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl ApiSocket {
    /// Binds `path`, replacing a stale socket there. Call it holding the socket's lock.
    pub async fn bind(path: &Path) -> Result<Self, SocketError> {
        let io = |e| SocketError::Io(path.to_owned(), e);
        socket_folder(path)?;
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
            Ok(meta) => {
                use std::os::unix::fs::FileTypeExt;
                if !meta.file_type().is_socket() {
                    return Err(SocketError::NotASocket(path.to_owned()));
                }
                let probe =
                    tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(path)).await;
                match probe {
                    Ok(Ok(_)) | Err(_) => return Err(SocketError::AlreadyRunning(path.to_owned())),
                    Ok(Err(_)) => {
                        tracing::info!(socket = %path.display(), "replacing a stale socket");
                        std::fs::remove_file(path).map_err(io)?;
                    }
                }
            }
        }
        let listener = UnixListener::bind(path).map_err(io)?;
        let meta = std::fs::symlink_metadata(path).map_err(io)?;
        // From here on, a failure removes the file.
        let file = SocketFile {
            path: path.to_owned(),
            id: (meta.dev(), meta.ino()),
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        Ok(Self { listener, file })
    }
}

/// How long the connections get at stop, after the calls' grace, to send their answers.
pub const FLUSH: Duration = Duration::from_secs(1);

/// The API, serving.
pub struct ApiServer {
    stop: watch::Sender<bool>,
    accept: JoinHandle<JoinSet<()>>,
    calls: Arc<Calls>,
    call_grace: Duration,
    /// Removed when the server is dropped, at the end of [`ApiServer::shutdown`] at the latest.
    file: SocketFile,
}

impl ApiServer {
    pub fn serve(socket: ApiSocket, ctx: Arc<Ctx>, config: ApiConfig) -> Self {
        let (stop, stopped) = watch::channel(false);
        let calls = Arc::new(Calls::default());
        let ApiSocket { listener, file } = socket;
        let accept = tokio::spawn(accept(
            listener,
            ctx,
            calls.clone(),
            config.clone(),
            stopped,
        ));
        Self {
            stop,
            accept,
            calls,
            call_grace: config.call_grace,
            file,
        }
    }

    /// Stops accepting and reading, gives the calls in flight their grace, then the
    /// connections [`FLUSH`] to send their answers, and ends what is left: whatever a client
    /// does, this ends within the grace plus [`FLUSH`]. Removes the socket if it is still the
    /// one bound.
    pub async fn shutdown(self) {
        self.stop.send_replace(true);
        let mut connections = self.accept.await.unwrap_or_default();
        let aborted = self.calls.finish(self.call_grace).await;
        if aborted > 0 {
            tracing::warn!(aborted, "calls still running at stop were cut short");
        }
        let flushed = tokio::time::timeout(FLUSH, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if flushed.is_err() {
            tracing::warn!(
                left = connections.len(),
                "clients that don't read were cut off at stop"
            );
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        }
        drop(self.file);
    }
}

async fn accept(
    listener: UnixListener,
    ctx: Arc<Ctx>,
    calls: Arc<Calls>,
    config: ApiConfig,
    mut stop: watch::Receiver<bool>,
) -> JoinSet<()> {
    let me = peer::my_uid();
    let permits = Arc::new(Semaphore::new(config.limits.max_connections.max(1)));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let permit = tokio::select! {
            biased;
            _ = stop.changed() => break,
            permit = permits.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        let stream = tokio::select! {
            biased;
            _ = stop.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(e) => {
                    // Out of file descriptors, say: wait a little rather than spin.
                    tracing::warn!(error = %e, "couldn't accept an API connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        let peer = match peer::check(stream.as_raw_fd(), &config.app) {
            Ok(peer) => peer,
            Err(e) => {
                tracing::warn!(error = %e, "couldn't check an API client; closed");
                continue;
            }
        };
        if peer.uid != me {
            tracing::warn!(
                uid = peer.uid,
                pid = peer.pid,
                "another account's API client; closed"
            );
            continue;
        }
        let ctx = ctx.clone();
        let calls = calls.clone();
        let limits = config.limits;
        let stop = stop.clone();
        connections.spawn(async move {
            let _permit = permit;
            conn::serve(stream, peer, ctx, calls, limits, stop).await;
        });
    }
    drop(listener);
    // The server ends them, after the calls' grace.
    connections
}
