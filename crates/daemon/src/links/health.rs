//! Each bridge's health, every 60 s and on Test (SPEC §9.1). Both go through the bridge's one
//! client, so they share its count of failures in a row.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use armageddon_bridge::{BridgeClient, HealthCheck};
use armageddon_core::bridge_state::{Reported, UNREACHABLE_AFTER};
use armageddon_proto::BridgeId;
use armageddon_proto::local_api::ApiError;
use armageddon_proto::local_api::bridges::TestResult;
use jiff::Timestamp;
use tokio::sync::{Notify, OwnedSemaphorePermit};

use super::calls::failure;
use super::{Counted, Links, lock};
use crate::timer::Timer;

/// A bridge's health loop: a check every `every` of running time, while it is enabled, and one
/// at once when `now` is poked (a restored URL bridge ready to call, or a hello taken while
/// checks were failing). A round whose bridge can't be called, or has no permit free,
/// is skipped and counts nothing.
pub(super) async fn run(
    links: Weak<Links>,
    id: BridgeId,
    timer: Arc<dyn Timer>,
    every: Duration,
    now: Arc<Notify>,
    _counted: Counted,
) {
    loop {
        tokio::select! {
            () = timer.sleep(every) => {}
            () = now.notified() => {}
        }
        let Some(links) = links.upgrade() else {
            return;
        };
        let Ok(callable) = links.callable(&id) else {
            continue;
        };
        let Ok(permit) = callable.permits.clone().try_acquire_owned() else {
            continue;
        };
        links.check(&id, &callable.client, permit).await;
    }
}

impl Links {
    /// `bridges.test`: a health check now, waiting for a permit as any call does.
    pub async fn test(&self, id: &BridgeId) -> Result<TestResult, ApiError> {
        let callable = self.callable(id)?;
        let permit = self.permit(&callable).await?;
        let (at, took, check) = self.check(id, &callable.client, permit).await;
        Ok(match check.result {
            Ok(health) => TestResult::Answered {
                at: at.into(),
                took_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                health,
            },
            Err(e) => TestResult::Failed {
                at: at.into(),
                failure: failure(&e),
            },
        })
    }

    /// One check, holding `permit`, and its facts kept.
    async fn check(
        &self,
        id: &BridgeId,
        client: &Arc<BridgeClient>,
        permit: OwnedSemaphorePermit,
    ) -> (Timestamp, Duration, HealthCheck) {
        let at = self.timer.now();
        let started = Instant::now();
        let check = client.health().await;
        let took = started.elapsed();
        drop(permit);
        self.record_health(id, client, at, &check);
        (at, took, check)
    }

    /// Keeps a check's facts, unless the bridge has been given another client since.
    fn record_health(
        &self,
        id: &BridgeId,
        client: &Arc<BridgeClient>,
        at: Timestamp,
        check: &HealthCheck,
    ) {
        let mut bridges = lock(&self.bridges);
        let Some(link) = bridges.get_mut(id) else {
            return;
        };
        if !link.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, client)) {
            return;
        }
        let health = &mut link.health;
        health.failures = check.consecutive_failures;
        health.last_failure = check.result.as_ref().err().map(failure);
        if check.consecutive_failures < UNREACHABLE_AFTER {
            health.unreachable_since = None;
        } else if health.unreachable_since.is_none() {
            health.unreachable_since = Some(at);
        }
        if let Ok(answer) = &check.result {
            // The same client must still own this observation too.
            self.heard(id, at);
            health.last = Some(Reported {
                at,
                state: answer.state,
                message: answer.message.clone(),
                until: None,
            });
        }
        drop(bridges);
        // Every round, answered or not: a failure in a row can turn the state, and an answer
        // moves "last heard from".
        self.config.changes.bridge(id);
    }
}
