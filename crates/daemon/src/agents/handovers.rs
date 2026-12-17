//! App terminals belong to a connection, even when two sockets share an
//! executable and pid. Only startup imports lives from the database. In
//! particular a second hello can't adopt a host offer still being delivered.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use armageddon_agents::host::{Host, HostError};
use armageddon_agents::mcp::endpoint::{DEADLINE, parent_of};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::live::{HandBack, LiveHandover, LiveStarted};
use armageddon_proto::local_api::{LiveId, SessionId};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use super::errors;
use crate::api::Calls;
use crate::store::StoreHandle;

const CHILD_GRACE: Duration = Duration::from_secs(5);
const BACK_GRACE: Duration = DEADLINE.saturating_add(Duration::from_secs(2));
const STALE: HostError = HostError::Conflict("this connection doesn't hold that live session");

#[derive(Clone, Default)]
pub(crate) struct Handovers(Arc<Mutex<HashMap<SessionId, Terminal>>>);

struct Terminal {
    live: LiveId,
    owner: Option<Arc<()>>,
    pid: Option<u32>,
    phase: Phase,
}

#[derive(PartialEq)]
enum Phase {
    Offered,
    Starting,
    Started,
    // The old endpoint is gone after restart. It cannot take another pid.
    Recovered,
    Returning,
}

impl Terminal {
    fn held_by(&self, owner: &Arc<()>) -> bool {
        self.owner.as_ref().is_some_and(|o| Arc::ptr_eq(o, owner))
    }
}

/// Held until replies drain, including a half-closed socket's last open.
/// A late offer and a late pid registration both keep this guard alive.
pub(crate) struct App {
    key: Arc<()>,
    pid: u32,
    sessions: Handovers,
    host: Host,
    calls: Weak<Calls>,
    stop: watch::Receiver<bool>,
}

impl Handovers {
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Terminal>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn recover(store: &StoreHandle) -> Result<Self, String> {
        store
            .call(|s| {
                let sessions = Self::default();
                for row in s.open_agent_sessions()? {
                    if let SessionState::Live { live, .. } = row.record.state {
                        sessions.lock().insert(
                            row.record.id,
                            Terminal {
                                live,
                                pid: row.live_pid,
                                owner: None,
                                phase: Phase::Recovered,
                            },
                        );
                    }
                }
                Ok(sessions)
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub(crate) fn connect(
        &self,
        pid: u32,
        host: Host,
        calls: &Arc<Calls>,
        stop: watch::Receiver<bool>,
    ) -> Arc<App> {
        let key = Arc::new(());
        for t in self.lock().values_mut() {
            if t.owner.is_none() && t.phase != Phase::Returning {
                t.owner = Some(key.clone());
            }
        }
        Arc::new(App {
            key,
            pid,
            sessions: self.clone(),
            host,
            calls: Arc::downgrade(calls),
            stop,
        })
    }

    // Once accepted by the session task, hand-back proceeds there through
    // MCP close even if our wait ends. Never let an old completion remove
    // a later offer for the same session.
    async fn finish(&self, host: &Host, p: &HandBack) -> Result<(), HostError> {
        let result = timeout(BACK_GRACE, host.hand_back(&p.session, &p.live)).await;
        let mut sessions = self.lock();
        if let Some(t) = sessions.get_mut(&p.session).filter(|t| t.live == p.live) {
            match &result {
                Ok(Err(_)) => t.phase = Phase::Recovered,
                Ok(Ok(_)) | Err(_) => {
                    sessions.remove(&p.session);
                }
            }
        }
        result.map_err(|_| HostError::Gone)?.map(|_| ())
    }

    async fn disconnected(&self, host: Host, p: HandBack, pid: Option<u32>) {
        // Never signal the app's process. Give it time to reap its child.
        // If it outlives the grace the next app can still hand it back.
        let until = Instant::now() + CHILD_GRACE;
        while pid.is_some_and(|pid| parent_of(pid).is_some()) {
            if Instant::now() >= until {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        {
            let mut sessions = self.lock();
            let Some(t) = sessions.get_mut(&p.session) else {
                return;
            };
            if t.live != p.live || t.owner.is_some() || t.phase == Phase::Returning {
                return;
            }
            t.phase = Phase::Returning;
        }
        let _ = self.finish(&host, &p).await;
    }
}

impl App {
    pub(crate) async fn open(&self, session: &SessionId) -> Result<LiveHandover, HostError> {
        // The host arbitrates simultaneous opens. Record acceptance before
        // the first yield or any encoding, including the over-limit case.
        let offer = self.host.open_live(session).await?;
        self.sessions.lock().insert(
            session.clone(),
            Terminal {
                live: offer.live.clone(),
                owner: Some(self.key.clone()),
                pid: None,
                phase: Phase::Offered,
            },
        );
        Ok(offer)
    }

    /// Reserve in socket order, before spawning the asynchronous command.
    /// A following hand-back must not overtake a reported child.
    pub(crate) fn starting(&self, p: &LiveStarted) -> Result<(), HostError> {
        if p.pid > i32::MAX as u32 {
            return Err(HostError::Invalid("invalid process id"));
        }
        let mut sessions = self.sessions.lock();
        let t = sessions.get_mut(&p.session).ok_or(STALE)?;
        if !t.held_by(&self.key) || t.live != p.live || t.phase != Phase::Offered {
            return Err(STALE);
        }
        t.phase = Phase::Starting;
        Ok(())
    }

    pub(crate) async fn started(
        &self,
        store: &StoreHandle,
        p: LiveStarted,
    ) -> Result<(), HostError> {
        let result = self
            .host
            .live_started(&p.session, &p.live, p.pid, self.pid)
            .await;
        // A late endpoint can refuse a real child. Don't let that failure,
        // or a later database error, imply that the app has reaped it.
        let child = result.is_ok()
            || (matches!(result, Err(HostError::Gone)) && parent_of(p.pid) == Some(self.pid));
        {
            let mut sessions = self.sessions.lock();
            let t = sessions
                .get_mut(&p.session)
                .filter(|t| t.live == p.live)
                .ok_or(STALE)?;
            if !child {
                t.phase = Phase::Offered;
                return result;
            }
            t.pid = Some(p.pid);
        }
        let session = p.session.clone();
        let live = p.live.clone();
        let saved = store
            .call(move |s| Ok(s.live_started(&session, &live, p.pid)))
            .await;
        if let Some(t) = self
            .sessions
            .lock()
            .get_mut(&p.session)
            .filter(|t| t.live == p.live)
        {
            t.phase = Phase::Started;
        }
        saved.map_err(errors::call)?.map_err(errors::agents)?;
        result
    }

    pub(crate) async fn back(&self, p: &HandBack) -> Result<(), HostError> {
        let pid = {
            let sessions = self.sessions.lock();
            let t = sessions.get(&p.session).ok_or(STALE)?;
            if t.live != p.live || !t.held_by(&self.key) {
                return Err(STALE);
            }
            t.pid
        };
        // On restart there is no endpoint left to enforce this check.
        // Even an ambiguous reused pid is never a reason to signal it.
        if pid.is_some_and(|pid| parent_of(pid).is_some()) {
            return Err(HostError::Conflict("the live process is still running"));
        }
        {
            let mut sessions = self.sessions.lock();
            let t = sessions.get_mut(&p.session).ok_or(STALE)?;
            if !t.held_by(&self.key)
                || t.live != p.live
                || t.pid != pid
                || matches!(t.phase, Phase::Starting | Phase::Returning)
            {
                return Err(STALE);
            }
            t.phase = Phase::Returning;
        }
        self.sessions.finish(&self.host, p).await
    }

    /// No offer was put on the wire. The connection stays usable.
    pub(crate) fn discard(&self, p: HandBack) {
        {
            let mut sessions = self.sessions.lock();
            let Some(t) = sessions.get_mut(&p.session) else {
                return;
            };
            if !t.held_by(&self.key) || t.live != p.live || t.phase != Phase::Offered {
                return;
            }
            t.phase = Phase::Returning;
        }
        if let Some(calls) = self.calls.upgrade() {
            let sessions = self.sessions.clone();
            let host = self.host.clone();
            calls.spawn(async move {
                let _ = sessions.finish(&host, &p).await;
            });
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Daemon shutdown is a restart, not an app relinquishing its
        // terminals. The next daemon adopts the durable live records.
        if *self.stop.borrow() {
            return;
        }
        let Some(calls) = self.calls.upgrade() else {
            return;
        };
        let mut abandoned = Vec::new();
        for (session, t) in self.sessions.lock().iter_mut() {
            if t.held_by(&self.key) {
                t.owner = None;
                if t.phase != Phase::Returning {
                    // An undelivered offer must not pass to another socket
                    // between losing its sender and dispatching hand-back.
                    if t.pid.is_none() {
                        t.phase = Phase::Returning;
                    }
                    abandoned.push((
                        HandBack {
                            session: session.clone(),
                            live: t.live.clone(),
                        },
                        t.pid,
                    ));
                }
            }
        }
        for (p, pid) in abandoned {
            let sessions = self.sessions.clone();
            let host = self.host.clone();
            calls.spawn(async move {
                if pid.is_none() {
                    let _ = sessions.finish(&host, &p).await;
                } else {
                    sessions.disconnected(host, p, pid).await;
                }
            });
        }
    }
}
