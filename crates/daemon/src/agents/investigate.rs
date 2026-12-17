//! Start from a stored selector. The host assigns the session id, saves a
//! queued record and only then starts its driver. Recheck the evidence in
//! that save's writer job, since another job can run after the first read.

use std::cell::Cell;
use std::path::Path;

use armageddon_agents::governor::day::usd;
use armageddon_agents::host::{Host, HostError, HostSessionId, SessionSetup};
use armageddon_agents::playbook::investigate::{self, Config, Source};
use armageddon_agents::prompt::Nonce;
use armageddon_core::store::{AgentsError, Store};
use armageddon_core::token::mask_all;
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::InvestigateOn;
use armageddon_proto::local_api::proposals::AgentRole;

pub(crate) struct Start {
    setup: SessionSetup,
    check: Check,
}

pub(super) struct Check {
    on: InvestigateOn,
    at: Timestamp,
    nonce: Nonce,
    // An edit outside the bounded excerpt still changes the selected event.
    revision: Option<u32>,
}

tokio::task_local! {
    // Only this future's first save. The spawned driver and concurrent
    // commands don't inherit it, and cancellation drops the scope.
    static FIRST: Cell<Option<Check>>;
}

pub(super) fn first_save() -> Option<Check> {
    FIRST.try_with(Cell::take).ok().flatten()
}

impl Start {
    pub(crate) fn prepare(
        store: &Store,
        on: InvestigateOn,
        at: Timestamp,
        nonce: Nonce,
        cwd: &Path,
    ) -> Result<Self, AgentsError> {
        let settings = store.agent_settings()?;
        let role = settings
            .roles
            .iter()
            .find(|r| r.role == AgentRole::Investigator)
            .ok_or_else(|| AgentsError::Conflict("investigator settings are missing".into()))?;
        let config = Config {
            cwd: cwd.to_owned(),
            model: Some(role.model.as_str().to_owned()),
            budget_usd: role.per_run_micros.map(usd),
        };
        let missing = AgentsError::NotFound("investigation source");
        let mut revision = None;
        let setup = match &on {
            InvestigateOn::Event { bridge, id } => {
                let (found, workstream) = store.investigation_event(bridge, id)?.ok_or(missing)?;
                revision = Some(found.revision);
                let source = Source::Event {
                    bridge,
                    event: &found.event,
                    workstream: workstream.as_ref(),
                };
                investigate::setup(source, at, nonce, config, mask_all)
            }
            InvestigateOn::Proposal { id } => {
                let proposal = store.investigation_proposal(id)?.ok_or(missing)?;
                investigate::setup(Source::Proposal(&proposal), at, nonce, config, mask_all)
            }
        }
        .map_err(|e| AgentsError::Conflict(e.to_string()))?;
        Ok(Self {
            setup,
            check: Check {
                on,
                at,
                nonce,
                revision,
            },
        })
    }

    pub(crate) async fn run(self, host: &Host) -> Result<HostSessionId, HostError> {
        FIRST
            .scope(Cell::new(Some(self.check)), host.start(self.setup))
            .await
    }
}

impl Check {
    pub(super) fn validate(self, store: &Store, setup: &SessionSetup) -> Result<(), AgentsError> {
        match Start::prepare(store, self.on, self.at, self.nonce, &setup.cwd) {
            Ok(now) if now.check.revision == self.revision && now.setup == *setup => Ok(()),
            Err(e @ AgentsError::Store(_)) => Err(e),
            _ => Err(AgentsError::Conflict(
                "the investigation source or settings changed. Open the card again.".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::agents::CoreStore;
    use crate::store::StoreThread;
    use armageddon_agents::fake::{FakeRuntime, ManualWall};
    use armageddon_agents::governor::{GovernedRuntime, Governor, Limits, MemoryLedger};
    use armageddon_agents::host::memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore};
    use armageddon_agents::host::{HostStore, Parts, PermissionParts, Reasked, StoreError};
    use armageddon_agents::permissions::{PermissionConfig, PreAllowed};
    use armageddon_core::store::{Mode, Registration};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn investigation_source_changed_before_queue_never_starts_a_driver() {
        let dir = tempfile::tempdir().unwrap();
        let at: Timestamp = "2026-12-16T13:00:00Z".parse().unwrap();
        let mut db = Store::open_in_memory().unwrap();
        let bridge = armageddon_proto::BridgeId::try_from("b1").unwrap();
        db.insert_bridge(&Registration {
            id: bridge.clone(),
            name: "Test".into(),
            enabled: true,
            removing: false,
            created_at: at,
            mode: Mode::Url(
                armageddon_proto::LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap(),
            ),
        })
        .unwrap();
        let on = InvestigateOn::Event {
            bridge: bridge.clone(),
            id: "slack:msg:C1:1".parse().unwrap(),
        };
        let mut stale = vec![];
        for suffix in ["old", "updated"] {
            let event = serde_json::from_value(json!({
                "id":"slack:msg:C1:1","kind":"message.channel","occurred_at":at,
                "scope":"c","subject":"slack:msg:C1:1","text":format!("{}{suffix}", "x".repeat(4001))
            })).unwrap();
            db.ingest_events(&bridge, &[event], at.into()).unwrap();
            stale.push(
                Start::prepare(&db, on.clone(), at, Nonce::fresh().unwrap(), dir.path()).unwrap(),
            );
        }

        let (thread, handle) = StoreThread::spawn(db, 8).unwrap();
        let store = Arc::new(CoreStore::new(handle.clone()));
        let wall = Arc::new(ManualWall::new(at.into(), jiff::tz::TimeZone::UTC));
        let gov = Governor::open(
            Limits::proposed(),
            Arc::new(MemoryLedger::default()),
            wall.clone(),
        )
        .await
        .unwrap();
        let launcher = Arc::new(FakeLauncher::new(dir.path()));
        let host = Host::open(Parts {
            store: store.clone(),
            wall,
            launcher: launcher.clone(),
            runtime: Arc::new(GovernedRuntime::new(FakeRuntime::new([]), gov)),
            requests: Arc::new(FakeRequests::new(Reasked::Lost)),
            tools: Arc::new(FakeTools::new(MemoryStore::default())),
            permissions: PermissionParts {
                config: PermissionConfig::new(Duration::from_secs(60)),
                pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
                backoff: Default::default(),
            },
        })
        .await
        .unwrap();
        for start in stale {
            assert!(matches!(
                start.run(&host).await,
                Err(HostError::Store(StoreError::Conflict(_)))
            ));
            assert!(store.open_sessions().await.unwrap().is_empty());
            assert!(launcher.launched().is_empty());
            handle
                .call(|s| s.mark_bridge_removing(&"b1".parse().unwrap()))
                .await
                .unwrap();
        }
        host.close().await;
        drop((host, handle, store));
        thread.join();
    }
}
