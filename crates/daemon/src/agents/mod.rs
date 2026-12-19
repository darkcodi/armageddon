//! The daemon's half of the agent host (M6-host-wire): the host's traits over core's store, the
//! bridges and the local API. One host per daemon, with a single intake cursor.

mod assistant;
mod coder;
mod commitments;
mod errors;
pub(crate) mod handovers;
pub(crate) mod investigate;
mod ledger;
pub(crate) mod recheck;
mod record;
mod store;

pub(crate) use coder::{root as coder_root, transport as git_transport};
pub use ledger::CoreLedger;
pub use record::{from_core, thread_key, to_core};
pub use store::CoreStore;
pub(crate) use store::{PushJob, push_job, unoffered};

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
    DrafterConfig, Host, HostStore, Intake, IntakeParts, IntakeStore, Launcher, Parts,
    PermissionParts, agent_role, coder::CoderHost,
};
use armageddon_agents::permissions::{PermissionConfig, PreAllowed};

// A scan, the triage cursor and any permission deadline for the resulting
// investigation must see the same instant, including in scripted runs.
struct IncidentWall(Arc<dyn Timer>);

impl Wall for IncidentWall {
    fn now(&self) -> jiff::Timestamp {
        self.0.now()
    }

    fn tz(&self) -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::system()
    }

    fn sleep_until(&self, at: jiff::Timestamp) -> crate::timer::Sleep {
        self.0.sleep_until(at)
    }
}

fn agent_wall(timer: Arc<dyn Timer>, incidents: bool) -> Arc<dyn Wall> {
    if incidents {
        Arc::new(IncidentWall(timer))
    } else {
        Arc::new(SystemWall::new(jiff::tz::TimeZone::system()))
    }
}

pub enum Config {
    Production,
    /// Tests supply all three pieces. No paths or credentials are discovered.
    Injected(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private scripted tests that also exercise automatic review sessions.
    InjectedReview(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private scripted tests of commitment extraction from sent messages.
    InjectedCommitments(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private combined intake with the two linked fix reads. No proposal.
    InjectedFixes(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private combined intake including guarded ticket proposals.
    InjectedMoves(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private tests of incident workstreams at triage, with no investigation session.
    InjectedIncidents(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private investigations with a scripted host and the daemon clock.
    InjectedInvestigators(Box<dyn FnOnce(Governor) -> Drivers + Send>),
    /// Private local fixes with a scripted Coder runtime.
    InjectedCoder(Box<dyn FnOnce(Governor) -> Drivers + Send>),
}

impl Config {
    fn incident_intake(&self) -> bool {
        self.incident_sessions() || matches!(self, Self::InjectedIncidents(_))
    }

    /// A fresh serious Splunk alert on a watched scope starts an investigation, while the
    /// Investigator role may run. Settings, the bridge and its saved search turn it off.
    fn incident_sessions(&self) -> bool {
        matches!(self, Self::Production | Self::InjectedInvestigators(_))
    }

    fn commitments(&self) -> bool {
        self.incident_intake()
            || self.fix_reads()
            || matches!(self, Self::Production | Self::InjectedCommitments(_))
    }

    fn fix_reads(&self) -> bool {
        self.publish_moves() || matches!(self, Self::InjectedFixes(_))
    }

    fn publish_moves(&self) -> bool {
        matches!(self, Self::Production | Self::InjectedMoves(_))
    }

    fn review_sessions(&self) -> bool {
        matches!(self, Self::Production | Self::InjectedReview(_))
    }

    fn coder_sessions(&self) -> bool {
        matches!(self, Self::Production | Self::InjectedCoder(_))
    }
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
    /// The local Coder, recovered before it takes a job.
    pub coder: Option<CoderHost>,
}

pub(crate) struct Agents {
    pub commands: Commands,
    answers: tokio::task::JoinHandle<()>,
    presses: tokio::task::JoinHandle<()>,
    reviews: crate::links::reviews::Worker,
    incidents: Option<crate::links::incidents::Worker>,
    fixes: Option<crate::links::fixes::Worker>,
    commitments: Option<commitments::Worker>,
    /// Offers the Coder its failures: closed before the Coder.
    coders: Option<crate::links::coders::Worker>,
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
        git: armageddon_agents::git::coder::push::Transport,
    ) -> Result<Option<Self>, String> {
        let links = registry.links().clone();
        let enable_review = config.review_sessions();
        let enable_coder = if config.coder_sessions() {
            match armageddon_agents::git::version::check(git.git()).await {
                Ok(_) => true,
                Err(why) => {
                    tracing::error!(error = %why, "Local Coder disabled: {why}");
                    false
                }
            }
        } else {
            false
        };
        let enable_fixes = config.fix_reads();
        let publish_moves = config.publish_moves();
        let enable_incidents = config.incident_intake();
        let investigate = config.incident_sessions();
        let enable_commitments = config.commitments();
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
            Config::Injected(make)
            | Config::InjectedReview(make)
            | Config::InjectedCommitments(make)
            | Config::InjectedFixes(make)
            | Config::InjectedMoves(make)
            | Config::InjectedIncidents(make)
            | Config::InjectedInvestigators(make)
            | Config::InjectedCoder(make) => make,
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
        let wall = agent_wall(timer.clone(), enable_incidents);
        let governor = Governor::open(
            limits,
            Arc::new(CoreLedger::new(store.clone())),
            wall.clone(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let running = settings::Running::new(governor.clone(), roles, &settings.triage_timing);
        let drivers = make(governor.clone());
        let coder_runtime = drivers.runtime.clone();
        let coder_wall = wall.clone();
        let coder_writer = enable_coder
            .then(|| store::coder_writer(store.clone(), links.changes().clone(), executor.clone()));
        let mut core = CoreStore::with_changes(store.clone(), links.changes().clone());
        if enable_commitments {
            commitments::recover(&store).await?;
        }
        // The triage commit's work path: any intake that selects at the cursor. The
        // commitments' own recovery runs only for them.
        if enable_commitments || enable_coder {
            core.commitments = true;
        }
        if enable_incidents {
            core.incident_carry = Some(executor.clone());
            store
                .call(|s| {
                    s.enable_incident_intake();
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        if enable_review {
            core.enable_review(
                data.canonicalize()
                    .map_err(|_| "Review folder unavailable.")?,
                registry.clone(),
                executor.clone(),
            );
        }
        if investigate {
            core.enable_investigations(registry.clone(), timer.clone());
        }
        let core = Arc::new(core);
        // The listener is bound but no bridge push can commit yet. The first
        // start skips an existing archive. Every later start keeps its cursor.
        // Unlike that cursor, permission to stamp a passing pipeline lasts
        // only for this open store and only when its reader will be running.
        if enable_fixes {
            store
                .call(|s| {
                    s.enable_fix_intake();
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        // The Coder's intake stamps failures only while its reader and settler will run:
        // the writer is the Coder host's, made only when the host can start.
        if enable_coder {
            store
                .call(|s| {
                    s.enable_coder_intake();
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        core.begin_intake().await.map_err(|e| e.to_string())?;
        // Attach before recovering waits, since the deadline sweeper
        // can already run. Delivery starts after restart writes finish.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        links
            .changes()
            .answers
            .set(tx)
            .map_err(|_| "Agents already started")?;
        let delivery = store.clone();
        let permissions = store.clone();
        let handovers = handovers::Handovers::recover(&store).await?;
        let tools = Arc::new(tools::Tools {
            store: store.clone(),
            links: links.clone(),
            executor: executor.clone(),
            clock: timer.clone(),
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
                    Box::pin(async move {
                        match store.call(|s| Ok(s.agent_settings())).await {
                            Ok(Ok(settings)) => PreAllowed::except(settings.investigator_ask),
                            _ => {
                                tracing::error!(
                                    "Cannot read agent settings. No investigator reads pre-approved."
                                );
                                PreAllowed::none()
                            }
                        }
                    })
                }),
                backoff: Default::default(),
            },
        };
        let host = Host::open_with_settings(parts, source)
            .await
            .map_err(|e| e.to_string())?;
        let incidents = (investigate && core.incidents().is_some())
            .then(|| crate::links::incidents::Worker::start(links.clone(), host.clone()));
        let intake = Arc::new(Intake::start_with_timing(
            host.clone(),
            IntakeParts {
                store: core,
                inference: drivers.inference.clone(),
                triage,
                drafter,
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
        let answers = tokio::spawn(answers::deliver(host.clone(), delivery, rx));
        let fixes = enable_fixes.then(|| {
            let publisher = publish_moves
                .then(|| crate::links::fixes::Publisher::new(registry, executor.clone()));
            crate::links::fixes::Worker::start(links.clone(), publisher)
        });
        let commitments = enable_commitments.then(|| {
            commitments::Worker::start(
                store,
                links.changes().clone(),
                executor.clone(),
                timer,
                drivers.inference.clone(),
                cwd.clone(),
            )
        });
        // Last: nothing after it can fail, so the host is shut down on every way out.
        let coder = match coder_writer {
            Some(writer) => Some(coder::start(data, writer, coder_runtime, coder_wall, git).await?),
            None => None,
        };
        let coders = coder.as_ref().map(|host| {
            crate::links::coders::Worker::start(
                links.clone(),
                host.clone(),
                executor.clone(),
                running.roles.subscribe(),
            )
        });
        let reviews = if enable_review {
            crate::links::reviews::Worker::start_with_host(links, Some(host.clone()))
        } else {
            crate::links::reviews::Worker::start(links)
        };
        Ok(Some(Self {
            commands: Commands {
                host,
                handovers,
                rechecks: Arc::new(recheck::Rechecks::new(drivers.inference)),
                cwd,
                settings: running,
                coder,
            },
            intake,
            answers,
            presses,
            reviews,
            incidents,
            fixes,
            commitments,
            coders,
        }))
    }

    pub(crate) fn stop(&self) {
        self.commands.rechecks.stop();
        if let Some(worker) = &self.coders {
            worker.stop();
        }
        if let Some(worker) = &self.incidents {
            worker.stop();
        }
        if let Some(worker) = &self.fixes {
            worker.stop();
        }
        if let Some(worker) = &self.commitments {
            worker.stop();
        }
    }

    pub(crate) async fn close(self) {
        if let Some(worker) = self.coders {
            worker.close().await;
        }
        if let Some(coder) = &self.commands.coder {
            coder::shutdown(coder).await;
        }
        if let Some(worker) = self.incidents {
            worker.close().await;
        }
        if let Some(worker) = self.fixes {
            worker.close().await;
        }
        if let Some(worker) = self.commitments {
            worker.close().await;
        }
        self.reviews.close().await;
        self.answers.abort();
        let _ = self.answers.await;
        self.presses.abort();
        let _ = self.presses.await;
        self.intake.close().await;
        self.commands.host.close().await;
    }
}
