//! Only the stored Ready pair can make a proposal. A restored declaration
//! may describe the last account but cannot authorize publication here.
use std::{sync::Arc, time::Duration};

use armageddon_core::store::{CallError, FixId, Store};
use armageddon_proto::local_api::{NoticeKind, StateName, proposals::GetProposal};

use super::Links;
use crate::{
    changes::Queued,
    executor::{Executor, participants_published},
    payload::Payloads,
    registry::Registry,
};

const PAGE: u32 = 25;
const MIN_DELAY: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct Publisher {
    registry: Arc<Registry>,
    executor: Arc<Executor>,
    check: Arc<Payloads>,
}

impl Publisher {
    pub(crate) fn new(registry: Arc<Registry>, executor: Arc<Executor>) -> Self {
        let check = Payloads::new(registry.links().clone());
        Self {
            registry,
            executor,
            check,
        }
    }

    pub(super) async fn run(&self, links: &Links) {
        let mut publication = links.review_publication();
        let mut delay = MIN_DELAY;
        loop {
            if self.scan(links).await.is_err() {
                // A lost reply can follow a commit. Only retry by reading
                // the durable queue, never from remembered proposal data.
                tracing::error!("Could not publish a linked ticket proposal.");
                links.timer.sleep(delay).await;
                delay = (delay * 2).min(MAX_DELAY);
                continue;
            }
            delay = MIN_DELAY;
            tokio::select! {
                () = links.changes().ready_fixes.notified() => {}
                event = publication.changed() => if event.is_err() {return;}
            }
        }
    }

    async fn scan(&self, links: &Links) -> Result<(), ()> {
        let mut after = None;
        let mut result = Ok(());
        loop {
            let page = links
                .store
                .call(move |s| s.ready_fixes(after, PAGE))
                .await
                .map_err(|_| ())?;
            let more = page.len() == PAGE as usize;
            for id in page {
                after = Some(id);
                let writer = self.clone();
                let timer = links.timer.clone();
                if !matches!(
                    links
                        .store
                        .call(move |s| Ok(writer.publish(s, id, timer.now())))
                        .await,
                    Ok(Ok(()))
                ) {
                    // One bad candidate cannot strand the rest of the page.
                    result = Err(());
                }
            }
            if !more {
                return result;
            }
            tokio::task::yield_now().await;
        }
    }

    fn publish(&self, s: &mut Store, id: FixId, now: jiff::Timestamp) -> Result<(), CallError> {
        let Some((source, target)) = s.fix_bridges(id)? else {
            return Ok(());
        };
        let pair = [source, target];
        let links = self.registry.links();
        // Check liveness before reading stored declarations. No registry
        // or link lock survives this check. The same writer serializes
        // publication of new hellos, registration changes and this job.
        for id in &pair {
            let Some(bridge) = self.registry.get(id) else {
                return Ok(());
            };
            if bridge.error.is_some()
                || bridge.registration.removing
                || links.review_hello(&bridge.registration).is_none()
            {
                return Ok(());
            }
        }
        if !participants_published(s, &self.registry, &pair)? {
            return Ok(());
        }

        let (created, out) = s.publish_fix(id, self.check.as_ref(), now)?;
        if let Some(proposal) = created {
            // An initial state has no transition for carry to announce.
            links.changes().proposals();
            if s.proposal(&GetProposal {
                id: proposal.clone(),
            })
            .is_ok_and(|p| p.brief.state.name() == StateName::CountingDown)
            {
                links.changes().notice(Queued {
                    at: now.into(),
                    what: NoticeKind::CountdownStarted,
                    proposal,
                });
            }
        }
        if out != Default::default() {
            self.executor.carry(out);
        }
        Ok(())
    }
}
