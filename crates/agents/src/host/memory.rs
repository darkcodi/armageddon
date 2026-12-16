//! The host's parts for tests: a store in memory that keeps every write in order, a launcher
//! that writes a real `--mcp-config` file with a secret, and the daemon's bridge requests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::time::Timestamp;

use super::launch::{Launch, LaunchFor, Launcher};
use super::restart::{Reasked, Requests};
use super::store::{BridgeWait, HostSessionId, HostStore, SessionRecord, StoreError};
use crate::mcp::endpoint::SECRET_ENV;
use crate::runtime::BoxFuture;
use crate::spec::{HookCommand, McpConfigFile, McpServer};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};

/// A write the store took, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Saved(Box<SessionRecord>),
    Appended(HostSessionId, Entry),
    Updated(HostSessionId, Entry),
}

#[derive(Clone, Default)]
struct Inner {
    sessions: BTreeMap<HostSessionId, SessionRecord>,
    entries: BTreeMap<HostSessionId, Vec<Entry>>,
    next: u64,
    log: Vec<Write>,
    /// Writes refused from here on, with these words.
    refuse: Option<String>,
}

/// A [`HostStore`] in memory.
#[derive(Clone, Default)]
pub struct MemoryStore(Arc<Mutex<Inner>>);

impl MemoryStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts a session in as a daemon that stopped left it.
    pub fn seed(&self, record: SessionRecord) {
        self.lock().sessions.insert(record.id.clone(), record);
    }

    /// A store of its own holding what this one holds now: what a daemon that died here
    /// would find when it starts again.
    pub fn copy(&self) -> MemoryStore {
        MemoryStore(Arc::new(Mutex::new(self.lock().clone())))
    }

    pub fn record(&self, id: &HostSessionId) -> Option<SessionRecord> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn entries(&self, id: &HostSessionId) -> Vec<Entry> {
        self.lock().entries.get(id).cloned().unwrap_or_default()
    }

    /// Every state written for the session, in order, a state written twice in a row once.
    pub fn states(&self, id: &HostSessionId) -> Vec<SessionState> {
        let mut out: Vec<SessionState> = Vec::new();
        for w in &self.lock().log {
            if let Write::Saved(r) = w
                && &r.id == id
                && out.last() != Some(&r.state)
            {
                out.push(r.state.clone());
            }
        }
        out
    }

    pub fn log(&self) -> Vec<Write> {
        self.lock().log.clone()
    }

    /// Refuses every write from now on.
    pub fn refuse(&self, why: &str) {
        self.lock().refuse = Some(why.to_owned());
    }

    fn writing(&self) -> Result<MutexGuard<'_, Inner>, StoreError> {
        let g = self.lock();
        match &g.refuse {
            Some(why) => Err(StoreError(why.clone())),
            None => Ok(g),
        }
    }
}

impl HostStore for MemoryStore {
    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        let mut g = self.lock();
        g.next += 1;
        HostSessionId::try_from(format!("ses_{:026}", g.next))
            .map_err(|e| StoreError(e.to_string()))
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        let r = self.record(&id);
        Box::pin(async move { Ok(r) })
    }

    fn save(&self, record: SessionRecord) -> BoxFuture<'_, Result<(), StoreError>> {
        let r = self.writing().map(|mut g| {
            g.log.push(Write::Saved(Box::new(record.clone())));
            g.sessions.insert(record.id.clone(), record);
        });
        Box::pin(async move { r })
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        let r = self.writing().map(|mut g| {
            let list = g.entries.entry(id.clone()).or_default();
            let n = list.len() as u64 + 1;
            let e = Entry { n, at, what };
            list.push(e.clone());
            g.log.push(Write::Appended(id, e));
            n
        });
        Box::pin(async move { r })
    }

    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let r = self.writing().and_then(|mut g| {
            let e = g
                .entries
                .get_mut(&id)
                .and_then(|l| l.iter_mut().find(|e| e.n == n))
                .ok_or_else(|| StoreError(format!("no entry {n}")))?;
            e.what = what;
            let e = e.clone();
            g.log.push(Write::Updated(id, e));
            Ok(())
        });
        Box::pin(async move { r })
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        let r = self
            .lock()
            .sessions
            .values()
            .filter(|r| !r.state.ended())
            .cloned()
            .collect();
        Box::pin(async move { Ok(r) })
    }
}

/// A [`Launcher`] that writes each run's `--mcp-config` file, holding a secret of its own,
/// as the daemon's does; the file goes when the run's launch is dropped.
pub struct FakeLauncher {
    dir: PathBuf,
    secret: String,
    launched: Mutex<Vec<(LaunchFor, PathBuf)>>,
    fail: Mutex<Option<String>>,
}

impl FakeLauncher {
    /// Writes its files in `dir`, which must exist.
    pub fn new(dir: &Path) -> Self {
        let mut b = [0u8; 16];
        let _ = getrandom::fill(&mut b);
        Self {
            dir: dir.to_owned(),
            secret: b.iter().map(|x| format!("{x:02x}")).collect(),
            launched: Mutex::default(),
            fail: Mutex::default(),
        }
    }

    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// Each launch, with its config file's path.
    pub fn launched(&self) -> Vec<(LaunchFor, PathBuf)> {
        self.launched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The next launch fails with these words.
    pub fn fail_next(&self, why: &str) {
        *self.fail.lock().unwrap_or_else(PoisonError::into_inner) = Some(why.to_owned());
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self, run: LaunchFor) -> BoxFuture<'_, Result<Launch, String>> {
        let failed = self
            .fail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let made = match failed {
            Some(why) => Err(why),
            None => {
                let server = McpServer {
                    command: "/usr/bin/armctl".into(),
                    args: vec![
                        "mcp".into(),
                        "--socket".into(),
                        self.dir.join("ep.sock").display().to_string(),
                    ],
                    env: vec![(SECRET_ENV.to_owned(), self.secret.clone())],
                };
                McpConfigFile::write(&self.dir, &server)
                    .map_err(|e| e.to_string())
                    .map(|file| {
                        let path = file.path().to_owned();
                        self.launched
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((run.clone(), path.clone()));
                        Launch {
                            mcp_config: path,
                            hook: Some(HookCommand {
                                argv: vec![
                                    "/usr/bin/armctl".into(),
                                    "hook".into(),
                                    "--run".into(),
                                    run.session.to_string(),
                                ],
                            }),
                            parent: None,
                            keep: Box::new(file),
                        }
                    })
            }
        };
        Box::pin(async move { made })
    }
}

/// The daemon's bridge requests: each asked again answers as set.
pub struct FakeRequests {
    answer: Reasked,
    asked: Mutex<Vec<(HostSessionId, BridgeWait)>>,
}

impl FakeRequests {
    pub fn new(answer: Reasked) -> Self {
        Self {
            answer,
            asked: Mutex::default(),
        }
    }

    pub fn asked(&self) -> Vec<(HostSessionId, BridgeWait)> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Requests for FakeRequests {
    fn reask(&self, session: SessionRecord, wait: BridgeWait) -> BoxFuture<'_, Reasked> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((session.id, wait));
        let a = self.answer;
        Box::pin(async move { a })
    }
}
