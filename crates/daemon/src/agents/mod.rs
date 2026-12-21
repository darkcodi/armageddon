//! The daemon's half of the agent host (v0.3.0): Categorizer intake, persistent Workstream
//! Leads, ephemeral Subagents, and MCP tools over core's store.

mod errors;
pub(crate) mod handovers;
pub(crate) mod lead_ops;
mod ledger;
mod record;
mod store;

pub use ledger::CoreLedger;
pub use record::{from_core, to_core};
pub use store::{CoreStore, SandboxPaths};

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
use armageddon_agents::categorizer::CategorizerConfig;
use armageddon_agents::governor::{Admit, Governor, SystemWall, Wall};
use armageddon_agents::host::{
    Host, Intake, IntakeParts, IntakeStore, Launcher, Parts, PermissionParts,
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
    pub data_dir: PathBuf,
    pub sandbox: SandboxPaths,
    pub settings: settings::Running,
    #[allow(dead_code)]
    pub inference: Arc<dyn Inference>,
    #[allow(dead_code)]
    pub intake_store: Arc<CoreStore>,
}

pub(crate) struct Agents {
    pub commands: Commands,
    answers: tokio::task::JoinHandle<()>,
    presses: tokio::task::JoinHandle<()>,
    wakes: tokio::task::JoinHandle<()>,
    launches: tokio::task::JoinHandle<()>,
    host_slot: Arc<std::sync::Mutex<Option<Host>>>,
    intake: Arc<Intake>,
}

pub(crate) fn env_claude_json_path() -> Option<PathBuf> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    armageddon_agents::claude::user_mcp::user_claude_json_from_paths(
        config_dir.as_deref(),
        home.as_deref(),
    )
}

fn sandbox_paths(data_dir: &Path, socket: &Path, claude_json: Option<PathBuf>) -> SandboxPaths {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let runtime_dir = if cfg!(target_os = "macos") {
        std::env::var_os("TMPDIR").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
    };
    SandboxPaths {
        home,
        data_dir: Some(data_dir.to_owned()),
        runtime_dir,
        api_socket: Some(socket.to_owned()),
        claude_json: claude_json.or_else(env_claude_json_path),
    }
}

impl Agents {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start(
        config: Config,
        data: &Path,
        socket: &Path,
        claude_json: Option<PathBuf>,
        store: StoreHandle,
        registry: Arc<Registry>,
        executor: Arc<Executor>,
        timer: Arc<dyn Timer>,
    ) -> Result<Option<Self>, String> {
        let resolved_claude_json = claude_json.clone().or_else(env_claude_json_path);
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
                let claude_json = resolved_claude_json.clone();
                Box::new(move |g| launch::drivers(program, &socket, g, claude_json))
            }
            Config::Injected(make) => make,
        };
        let data_dir = data.canonicalize().map_err(|e| e.to_string())?;
        let cwd = data_dir.join("agents");
        let run_dir = data_dir.join("run");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&cwd)
                .map_err(|e| format!("agents folder: {e}"))?;
            let _ = std::fs::set_permissions(&cwd, std::fs::Permissions::from_mode(0o700));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&run_dir)
                .map_err(|e| format!("run folder: {e}"))?;
            let _ = std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&cwd).map_err(|e| format!("agents folder: {e}"))?;
            std::fs::create_dir_all(&run_dir).map_err(|e| format!("run folder: {e}"))?;
        }
        let sandbox = sandbox_paths(&data_dir, socket, resolved_claude_json);

        let settings = store
            .call(|s| Ok(s.agent_settings()))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let limits = settings::limits(&settings)?;
        let wall: Arc<dyn Wall> = Arc::new(SystemWall::new(jiff::tz::TimeZone::system()));
        let governor = Governor::open(
            limits,
            Arc::new(CoreLedger::new(store.clone())),
            wall.clone(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let running = settings::Running::new(governor.clone(), settings.clone());
        let current = running.settings.subscribe();
        let source = Arc::new(move |kind| {
            let s = current.borrow();
            Some(settings::kind_settings(&s, kind))
        });

        let categorizer = CategorizerConfig {
            cwd: cwd.clone(),
            model: Some(settings.categorizer.model.as_str().to_owned()),
            budget_usd: None,
            timeout: armageddon_agents::categorizer::DEFAULT_TIMEOUT,
        };
        let drivers = make(governor.clone());
        let core = Arc::new(
            CoreStore::with_changes(store.clone(), links.changes().clone())
                .with_sandbox(sandbox.clone()),
        );
        core.begin_intake().await.map_err(|e| e.to_string())?;

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .answers
            .set(tx)
            .map_err(|_| "Agents already started")?;
        let (wake_tx, wake_rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .lead_wakes
            .set(wake_tx)
            .map_err(|_| "Agents already started")?;
        let (launch_tx, launch_rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .subagent_launches
            .set(launch_tx)
            .map_err(|_| "Agents already started")?;

        let delivery = store.clone();
        let permissions = store.clone();
        let pre_links = links.clone();
        let handovers = handovers::Handovers::recover(&store).await?;
        let provenance = tools::ProvenanceStore::default();
        let host_slot = Arc::new(std::sync::Mutex::new(None));
        let tools = Arc::new(tools::Tools {
            store: store.clone(),
            links: links.clone(),
            executor,
            clock: timer,
            provenance: provenance.clone(),
            data_dir: data_dir.clone(),
            sandbox: sandbox.clone(),
            host: host_slot.clone(),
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
                        let base = match store.call(|s| s.request_autonomy()).await {
                            Ok(levels) => PreAllowed::from_autonomy(levels),
                            Err(_) => {
                                tracing::error!(
                                    "Cannot read request autonomy. No reads pre-approved."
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
                        base.with_dynamic_tools(&dynamic)
                    })
                }),
                backoff: Default::default(),
            },
        };
        let host = Host::open_with_settings(parts, source)
            .await
            .map_err(|e| e.to_string())?;
        *host_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(host.clone());

        let intake = Arc::new(Intake::start_with_timing(
            IntakeParts {
                store: core.clone(),
                inference: drivers.inference.clone(),
                categorizer,
                wall,
            },
            Some(running.timing()),
        ));
        let _ = links.changes().intake.set(Arc::downgrade(&intake));

        let presses = tokio::spawn(presses::deliver(
            host.clone(),
            delivery.clone(),
            links.changes().clone(),
        ));
        let wakes = tokio::spawn(lead_ops::deliver_wakes(
            host.clone(),
            store.clone(),
            links.clone(),
            links.changes().clone(),
            data_dir.clone(),
            sandbox.clone(),
            wake_rx,
        ));
        let launches = tokio::spawn(lead_ops::deliver_subagent_launches(
            host.clone(),
            store,
            data_dir.clone(),
            sandbox.clone(),
            launch_rx,
        ));
        let answers = tokio::spawn(answers::deliver(host.clone(), delivery, provenance, rx));

        Ok(Some(Self {
            commands: Commands {
                host,
                handovers,
                data_dir,
                sandbox,
                settings: running,
                inference: drivers.inference,
                intake_store: core,
            },
            host_slot,
            intake,
            answers,
            presses,
            wakes,
            launches,
        }))
    }

    pub(crate) fn stop(&self) {}

    pub(crate) async fn close(self) {
        self.launches.abort();
        let _ = self.launches.await;
        self.wakes.abort();
        let _ = self.wakes.await;
        self.answers.abort();
        let _ = self.answers.await;
        self.presses.abort();
        let _ = self.presses.await;
        self.intake.close().await;
        *self
            .host_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.commands.host.close().await;
    }
}
