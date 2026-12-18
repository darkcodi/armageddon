//! One store job per ready acquisition: the agents' offline selection runs inside the
//! settle's transaction on the two reads, and the failure it agrees on is recorded on the
//! merge request's workstream. A refusal, a staling or an unreadable row ends there, with
//! its word on the row and one line in the log; nothing is offered.

use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::playbook::coder as rule;
use armageddon_core::store::{CoderAcquired, CoderSettled, SettleDone};
use tokio::sync::Notify;

use crate::executor::Executor;
use crate::links::Links;

const PAGE: usize = 50;
const UNREADABLE: Duration = Duration::from_secs(5);

pub(super) async fn run(
    links: &Arc<Links>,
    executor: &Arc<Executor>,
    ready: &Arc<Notify>,
    offered: &Arc<Notify>,
) {
    loop {
        if scan(links, executor, offered).await.is_err() {
            // A lost reply can follow a commit. Only retry by reading the durable rows.
            tracing::error!("Could not settle the Coder's acquisitions.");
            links.timer.sleep(UNREADABLE).await;
            continue;
        }
        // Only the reads make a row ready; nothing else can.
        ready.notified().await;
    }
}

async fn scan(
    links: &Arc<Links>,
    executor: &Arc<Executor>,
    offered: &Arc<Notify>,
) -> Result<(), ()> {
    let mut after = None;
    loop {
        let page = links
            .store
            .call(move |s| s.coder_ready(after, PAGE as u32))
            .await
            .map_err(|_| ())?;
        let more = page.len() == PAGE;
        for id in page {
            after = Some(id);
            let timer = links.timer.clone();
            let found = links
                .store
                .call(move |s| {
                    let now = timer.now();
                    let decided = |a: Option<&CoderAcquired>| decided(a, now);
                    // The job's one error type is the store's; the settle's own words are
                    // for the log, not for a retry decision.
                    Ok(s.coder_settle(id, now, decided).map_err(|e| e.to_string()))
                })
                .await
                .map_err(|_| ())?;
            match found {
                Err(words) => {
                    tracing::error!("Could not settle a Coder acquisition: {words}");
                    return Err(());
                }
                Ok(Some(SettleDone::Observed(executed))) => {
                    if *executed != Default::default() {
                        executor.carry(*executed);
                    }
                    // A failure was recorded: offer it.
                    offered.notify_one();
                }
                Ok(Some(SettleDone::Word(why))) => {
                    tracing::info!(
                        why,
                        "The Coder didn't take a failed pipeline: its reads disagreed."
                    );
                }
                Ok(Some(SettleDone::Failed)) => {
                    tracing::info!("The Coder's acquisition no longer reads back whole.")
                }
                Ok(None) => {}
            }
        }
        if !more {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
}

/// The settle's decision: the reads, checked as the Coder's worker checks them, against
/// today's consent. `Failed` when the acquisition no longer reads back whole.
fn decided(acquired: Option<&CoderAcquired>, as_of: jiff::Timestamp) -> CoderSettled {
    use rule::Error;
    let Some(a) = acquired else {
        return CoderSettled::Failed;
    };
    if !a.consent.enabled {
        return CoderSettled::Stale("disabled");
    }
    let change = rule::Read {
        bridge: &a.change_read.bridge,
        registration: &a.registration,
        submitted_at: a.change_read.submitted_at,
        received_at: a.change_read.received_at,
        call: &a.change_read.call,
        outcome: &a.change_read.outcome,
    };
    let pipeline = rule::Read {
        bridge: &a.pipeline_read.bridge,
        registration: &a.registration,
        submitted_at: a.pipeline_read.submitted_at,
        received_at: a.pipeline_read.received_at,
        call: &a.pipeline_read.call,
        outcome: &a.pipeline_read.outcome,
    };
    match rule::select(
        rule::Watch {
            bridge: &a.bridge,
            registration: &a.consent.registration,
            enabled: a.consent.enabled,
            system: &a.consent.system,
            account: Some(&a.consent.hello_account),
            project: &a.consent.project,
            scope: &a.consent.scope,
            watched_since: a.consent.watched_since,
        },
        rule::Trigger {
            registration: &a.trigger_registration,
            row: &a.trigger,
        },
        change,
        pipeline,
        as_of.into(),
    ) {
        Ok(candidate) => CoderSettled::Agrees {
            head: candidate.head,
            failed: candidate.failed_jobs.first().cloned().unwrap_or_default(),
        },
        Err(Error::Evidence) => CoderSettled::Refused("evidence"),
        Err(Error::Read) => CoderSettled::Refused("read"),
        Err(Error::Limit) => CoderSettled::Refused("limit"),
    }
}
