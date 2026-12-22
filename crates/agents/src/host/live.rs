//! The daemon owns access and the authenticated app connection. It must
//! record the returned id before yielding or writing the response and hand
//! it back on disconnect, even if live_started never arrived.
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_proto::local_api::agents::live::LiveHandover;
use armageddon_proto::local_api::ids::LiveId;
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout_at};

use super::{Cmd, Host, HostError, HostSessionId, Reply, SessionRecord, Shared};
use crate::mcp::endpoint::{self, ParentPid};
use crate::spec::LiveSettings;

const PARK: Duration = Duration::from_secs(5);
type Offered = (LiveHandover, oneshot::Sender<()>);
pub(super) type Back = oneshot::Sender<Result<SessionRecord, HostError>>;

pub(crate) enum Command {
    Open(Open),
    Started {
        id: LiveId,
        pid: u32,
        app_pid: u32,
        reply: Reply,
    },
    Back(LiveId, Back),
}

impl Command {
    pub(super) fn reject(self, e: HostError) {
        match self {
            Self::Open(open) => open.refuse(e),
            Self::Started { reply, .. } => {
                let _ = reply.send(Err(e));
            }
            Self::Back(_, reply) => {
                let _ = reply.send(Err(e));
            }
        }
    }
}

pub(crate) struct Open {
    pub(super) until: Instant,
    reply: oneshot::Sender<Result<Offered, HostError>>,
}

impl Open {
    pub(super) fn cancelled(&self) -> bool {
        self.reply.is_closed() || Instant::now() >= self.until
    }
    pub(super) fn refuse(self, e: HostError) {
        let _ = self.reply.send(Err(e));
    }

    /// A successful send alone doesn't mean the caller took ownership.
    pub(super) async fn deliver(self, handover: LiveHandover) -> bool {
        if self.cancelled() {
            self.refuse(HostError::Gone);
            return false;
        }
        let (take, mut receipt) = oneshot::channel();
        if self.reply.send(Ok((handover, take))).is_err() {
            return false;
        }
        match timeout_at(self.until, &mut receipt).await {
            Ok(result) => result.is_ok(),
            Err(_) => {
                // Serialize a racing acceptance with revocation. A caller
                // that successfully sent the receipt always owns the run.
                receipt.close();
                receipt.try_recv().is_ok()
            }
        }
    }
}

impl Host {
    /// Park the headless driver before offering the app an interactive resume.
    /// Gone maps to unavailable, including an expired park deadline.
    pub async fn open_live(&self, session: &HostSessionId) -> Result<LiveHandover, HostError> {
        let until = Instant::now() + PARK;
        let (reply, rx) = oneshot::channel();
        self.dispatch(session, Cmd::Live(Command::Open(Open { until, reply })))?;
        let (handover, take) = timeout_at(until, rx)
            .await
            .map_err(|_| HostError::Gone)?
            .map_err(|_| HostError::Gone)??;
        if Instant::now() >= until || *self.0.closing.borrow() {
            return Err(HostError::Gone);
        }
        take.send(()).map_err(|_| HostError::Gone)?;
        Ok(handover)
    }

    /// The caller supplies app_pid from the authenticated connection, never
    /// from the request. The terminal starts Claude directly.
    pub async fn live_started(
        &self,
        session: &HostSessionId,
        live: &LiveId,
        pid: u32,
        app_pid: u32,
    ) -> Result<(), HostError> {
        if pid < 2 || pid > i32::MAX as u32 || app_pid < 2 {
            return Err(HostError::Invalid("invalid process id"));
        }
        self.command(session, |reply| {
            Cmd::Live(Command::Started {
                id: live.clone(),
                pid,
                app_pid,
                reply,
            })
        })
        .await
    }

    /// The app has ended the child or abandoned its launch. The session
    /// task finishes the hand-back even if the awaiting connection dies.
    pub async fn hand_back(
        &self,
        session: &HostSessionId,
        live: &LiveId,
    ) -> Result<SessionRecord, HostError> {
        let (tx, rx) = oneshot::channel();
        self.dispatch(session, Cmd::Live(Command::Back(live.clone(), tx)))?;
        rx.await.map_err(|_| HostError::Gone)?
    }
}

/// A pid can own at most one live session, even across independent tasks.
pub(super) struct Child {
    pid: u32,
    active: Arc<Mutex<HashSet<u32>>>,
}

impl Child {
    pub(super) fn register(
        shared: &Shared,
        parent: &ParentPid,
        pid: u32,
        app_pid: u32,
    ) -> Result<Self, HostError> {
        if endpoint::parent_of(pid) != Some(app_pid) {
            return Err(HostError::Conflict("not a child of this app"));
        }
        let active = shared.live_pids.clone();
        if !active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid)
        {
            return Err(HostError::Conflict("process already registered"));
        }
        let child = Self { pid, active };
        if !parent.register(pid) {
            return Err(HostError::Gone);
        }
        Ok(child)
    }

    pub(super) fn running(&self) -> bool {
        endpoint::parent_of(self.pid).is_some()
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.pid);
    }
}

/// Keep the hook file until hand-back, independently of the secret which
/// the endpoint unlinks on connect. Reject lossy paths and environments.
pub(super) fn prepare(
    mut spec: crate::claude::LaunchSpec,
    live: LiveId,
    claude: &crate::model::SessionId,
    settings_dir: Option<&std::path::Path>,
) -> Result<(LiveHandover, LiveSettings), HostError> {
    let json = spec
        .args
        .windows(2)
        .position(|p| p[0] == "--settings")
        .ok_or(HostError::Gone)?
        + 1;
    let settings = LiveSettings::write_in(settings_dir, claude, &live, &spec.args[json])
        .map_err(|_| HostError::Gone)?;
    spec.args[json] = settings.path().to_str().ok_or(HostError::Gone)?.to_owned();
    let text = |s: std::ffi::OsString| s.into_string().map_err(|_| HostError::Gone);
    let handover = LiveHandover {
        live,
        program: text(spec.program.into_os_string())?,
        args: spec.args,
        cwd: text(spec.cwd.into_os_string())?,
        env: spec
            .env
            .into_iter()
            .map(|(k, v)| Ok((text(k)?, text(v)?)))
            .collect::<Result<_, HostError>>()?,
    };
    handover.check().map_err(|_| HostError::Gone)?;
    Ok((handover, settings))
}
