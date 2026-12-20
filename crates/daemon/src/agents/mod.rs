//! The daemon's half of the agent host (M6-host-wire): the host's traits over core's store, the
//! bridges and the local API. One host per daemon, with a single intake cursor.

mod assistant;
mod errors;
pub(crate) mod handovers;
pub(crate) mod investigate;
mod ledger;
pub(crate) mod recheck;
mod record;
mod store;

pub use ledger::CoreLedger;
pub use record::{from_core, thread_key, to_core};
pub use store::CoreStore;
pub(crate) use store::open_work_from_core;

#[cfg(test)]
mod tests;

mod answers;
mod presses;
pub(crate) use answers::Pending;
pub(crate) use tools::Submission;
mod launch;
#[cfg(feature = "pause-points")]
pub use launch::test_launcher;
pub(crate) mod settings;
mod tools;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::executor::Executor;
use crate::registry::Registry;
use crate::store::StoreHandle;
use crate::timer::Timer;
use armageddon_agents::Inference;
use armageddon_agents::governor::{Admit, Governor, SystemWall, Wall};
use armageddon_agents::host::{
    DrafterConfig, Host, Intake, IntakeParts, IntakeStore, Launcher, Parts, PermissionParts,
    agent_role,
};
use armageddon_agents::permissions::{PermissionConfig, PreAllowed};

pub enum Config {
    Production,
    /// Tests supply all three pieces. No paths or credentials are discovered.
    Injected(Box<dyn FnOnce(Governor) -> Drivers + Send>),
}

pub struct Drivers {
    pub runtime: Arc<dyn Admit>,
    pub inference: Arc<dyn Inference>,
    pub launcher: Arc<dyn Launcher>,
}

#[derive(Clone)]
pub(crate) struct Commands {
    pub host: Host,
    pub handovers: handovers::Handovers,
    pub rechecks: Arc<recheck::Rechecks>,
    pub cwd: PathBuf,
    pub settings: settings::Running,
    pub inference: Arc<dyn Inference>,
    pub triage: armageddon_agents::triage::TriageConfig,
    pub intake_store: Arc<CoreStore>,
}

pub(crate) struct Agents {
    pub commands: Commands,
    answers: tokio::task::JoinHandle<()>,
    presses: tokio::task::JoinHandle<()>,
    recheck_worker: tokio::task::JoinHandle<()>,
    intake: Arc<Intake>,
}

impl Agents {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start(
        config: Config,
        data: &Path,
        socket: &Path,
        store: StoreHandle,
        registry: Arc<Registry>,
        executor: Arc<Executor>,
        timer: Arc<dyn Timer>,
    ) -> Result<Option<Self>, String> {
        let links = registry.links().clone();
        let make: Box<dyn FnOnce(Governor) -> Drivers + Send> = match config {
            Config::Production => {
                let Some(program) = launch::discover() else {
                    tracing::warn!(
                        "Agents disabled: no executable Claude Code found. Install claude on PATH or in ~/.local/bin and restart armageddond."
                    );
                    return Ok(None);
                };
                let socket = socket.to_owned();
                Box::new(move |g| launch::drivers(program, &socket, g))
            }
            Config::Injected(make) => make,
        };
        let cwd = data.join("agents");
        std::fs::create_dir_all(&cwd).map_err(|e| format!("agents folder: {e}"))?;
        let cwd = cwd.canonicalize().map_err(|e| e.to_string())?;
        let settings = store
            .call(|s| Ok(s.agent_settings()))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let limits = settings::limits(&settings)?;
        let (roles, current) = tokio::sync::watch::channel(settings.roles);
        let source = Arc::new(move |role| {
            current
                .borrow()
                .iter()
                .find(|r| r.role == agent_role(role))
                .cloned()
        });
        let triage = armageddon_agents::triage::TriageConfig::new(cwd.clone());
        let drafter = DrafterConfig {
            cwd: cwd.clone(),
            model: None,
            budget_usd: None,
        };
        let wall: Arc<dyn Wall> = Arc::new(SystemWall::new(jiff::tz::TimeZone::system()));
        let governor = Governor::open(
            limits,
            Arc::new(CoreLedger::new(store.clone())),
            wall.clone(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let running = settings::Running::new(governor.clone(), roles, &settings.triage_timing);
        let drivers = make(governor.clone());
        let core = Arc::new(CoreStore::with_changes(
            store.clone(),
            links.changes().clone(),
        ));
        // The listener is bound but no bridge push can commit yet. The first
        // start skips an existing archive. Every later start keeps its cursor.
        core.begin_intake().await.map_err(|e| e.to_string())?;
        // Attach before recovering waits, since the deadline sweeper
        // can already run. Delivery starts after restart writes finish.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .answers
            .set(tx)
            .map_err(|_| "Agents already started")?;
        let (recheck_tx, recheck_rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .rechecks
            .set(recheck_tx)
            .map_err(|_| "Agents already started")?;
        let delivery = store.clone();
        let permissions = store.clone();
        let pre_links = links.clone();
        let handovers = handovers::Handovers::recover(&store).await?;
        let provenance = tools::ProvenanceStore::default();
        let tools = Arc::new(tools::Tools {
            store,
            links: links.clone(),
            executor,
            clock: timer,
            provenance: provenance.clone(),
        });
        let parts = Parts {
            store: core.clone(),
            runtime: drivers.runtime,
            launcher: drivers.launcher,
            requests: tools.clone(),
            wall: wall.clone(),
            tools,
            permissions: PermissionParts {
                config: PermissionConfig::new(Duration::from_secs(20 * 60)),
                pre_allowed: Arc::new(move || {
                    let store = permissions.clone();
                    let links = pre_links.clone();
                    Box::pin(async move {
                        let base = match store.call(|s| Ok(s.agent_settings())).await {
                            Ok(Ok(settings)) => PreAllowed::except(settings.investigator_ask),
                            _ => {
                                tracing::error!(
                                    "Cannot read agent settings. No investigator reads pre-approved."
                                );
                                PreAllowed::none()
                            }
                        };
                        let mut hellos = links.live_hellos();
                        if hellos.is_empty()
                            && let Ok(stored) = store.call(|s| s.live_hellos()).await
                        {
                            hellos = stored;
                        }
                        let dynamic = armageddon_agents::mcp::dynamic::tools_from_hellos(&hellos);
                        let mut pre = base.with_dynamic_tools(&dynamic);
                        for (bridge, hello) in &hellos {
                            for req in &hello.request_kinds {
                                if req.sensitive {
                                    pre = pre.with_sensitive(bridge.clone(), req.kind.clone());
                                }
                            }
                        }
                        pre
                    })
                }),
                backoff: Default::default(),
            },
        };
        let host = Host::open_with_settings(parts, source)
            .await
            .map_err(|e| e.to_string())?;
        let intake = Arc::new(Intake::start_with_timing(
            host.clone(),
            IntakeParts {
                store: core.clone(),
                inference: drivers.inference.clone(),
                triage: triage.clone(),
                drafter,
                wall,
            },
            Some(running.timing()),
        ));
        let _ = links.changes().intake.set(Arc::downgrade(&intake));
        let rechecks = Arc::new(recheck::Rechecks::new(drivers.inference.clone()));
        let presses = tokio::spawn(presses::deliver(
            host.clone(),
            delivery.clone(),
            links.changes().clone(),
        ));
        let recheck_worker = tokio::spawn(recheck::deliver(
            rechecks.clone(),
            host.clone(),
            delivery.clone(),
            recheck_rx,
        ));
        let answers = tokio::spawn(answers::deliver(host.clone(), delivery, provenance, rx));
        Ok(Some(Self {
            commands: Commands {
                host,
                handovers,
                rechecks,
                cwd,
                settings: running,
                inference: drivers.inference,
                triage,
                intake_store: core,
            },
            intake,
            answers,
            presses,
            recheck_worker,
        }))
    }

    pub(crate) fn stop(&self) {
        self.commands.rechecks.stop();
    }

    pub(crate) async fn close(self) {
        self.commands.rechecks.stop();
        self.recheck_worker.abort();
        let _ = self.recheck_worker.await;
        self.answers.abort();
        let _ = self.answers.await;
        self.presses.abort();
        let _ = self.presses.await;
        self.intake.close().await;
        self.commands.host.close().await;
    }
}
