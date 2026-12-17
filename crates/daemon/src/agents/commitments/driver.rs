//! One governed selection at a time. A writer claim consumes the right to
//! ask, even if the caller never learns whether it committed.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::{Inference, playbook::commitments as model};
use armageddon_core::store::{
    AgentsError, CommitmentBatch, CommitmentClaim, CommitmentInput, CommitmentPage, CommitmentPick,
    Store,
};
use armageddon_core::token::mask_all;
use armageddon_proto::local_api::{agents::settings::RoleSettings, proposals::AgentRole};
use jiff::tz::TimeZone;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{MAX_MESSAGES, Page, run};
use crate::{changes::Changes, executor::Executor, store::StoreHandle, timer::Timer};

pub(crate) struct Worker {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

struct Driver {
    store: StoreHandle,
    timer: Arc<dyn Timer>,
    executor: Arc<Executor>,
    inference: Arc<dyn Inference>,
    cwd: PathBuf,
    stopping: watch::Receiver<bool>,
}

struct Batch {
    prepared: model::Prepared,
    seqs: Vec<i64>,
    settings: RoleSettings,
}

async fn job<T: Send + 'static>(
    store: &StoreHandle,
    f: impl FnOnce(&mut Store) -> Result<T, AgentsError> + Send + 'static,
) -> Result<T, ()> {
    store
        .call(move |s| Ok(f(s)))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

// Only at startup or after the sole delivery task has dropped its call.
// The writer runs any outstanding preflight before this sweep.
pub(crate) async fn recover(store: &StoreHandle) -> Result<(), String> {
    loop {
        let count = job(store, |s| s.interrupt_commitments(MAX_MESSAGES))
            .await
            .map_err(|()| "Could not close interrupted commitment selections.")?;
        if count == 0 {
            return Ok(());
        }
    }
}

impl Worker {
    pub(crate) fn start(
        store: StoreHandle,
        changes: Arc<Changes>,
        executor: Arc<Executor>,
        timer: Arc<dyn Timer>,
        inference: Arc<dyn Inference>,
        cwd: PathBuf,
    ) -> Self {
        let (stop, mut stopped) = watch::channel(false);
        let driver = Driver {
            store,
            executor,
            timer,
            inference,
            cwd,
            stopping: stopped.clone(),
        };
        let task = tokio::spawn(async move {
            run(
                &changes.commitments,
                stopped.changed(),
                &*driver.timer,
                |after, limit| driver.page(after, limit),
                |batch| driver.deliver(batch),
            )
            .await;
            if recover(&driver.store).await.is_err() {
                tracing::warn!("Interrupted commitment selections will be closed at startup.");
            }
        });
        Self { stop, task }
    }

    pub(crate) fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub(crate) async fn close(self) {
        self.stop();
        if self.task.await.is_err() {
            tracing::error!("Commitment worker stopped unexpectedly.");
        }
    }
}

fn source(row: &CommitmentInput) -> model::Source<'_> {
    model::Source {
        bridge: &row.message.bridge,
        registration: &row.registration,
        system: &row.system,
        account: &row.account,
        enabled: true, // core checks the active declaration on each read
        watched: &row.watched,
        kinds: &row.kinds,
    }
}

fn evidence(rows: &[CommitmentInput]) -> Vec<model::Evidence<'_>> {
    rows.iter()
        .map(|row| model::Evidence {
            message: &row.message,
            registration: &row.registration,
            watched_since: row.watched_since,
            workstreams: std::slice::from_ref(&row.workstream),
            // A receipt can arrive in either order. It never enters the prompt.
            reply: None,
        })
        .collect()
}

fn identity(b: model::Batch) -> CommitmentBatch {
    CommitmentBatch {
        bridge: b.bridge,
        registration: b.registration,
        members: b.members,
        digest: b.digest,
    }
}

fn recheck(rows: &[CommitmentInput]) -> Option<CommitmentBatch> {
    model::batch_identity(
        &source(rows.first()?),
        &evidence(rows),
        &TimeZone::system(),
        mask_all,
    )
    .ok()
    .map(identity)
}

fn prepare(
    page: CommitmentPage,
    settings: RoleSettings,
) -> Result<(Page<i64, Batch>, Vec<i64>), ()> {
    let zone = TimeZone::system();
    let mut skip = page.stale;
    let mut batches = Vec::new();
    // Adjacent rows only. Grouping all messages by bridge would reorder
    // interleaved messages, including across a page boundary.
    for rows in page
        .rows
        .chunk_by(|a, b| a.message.bridge == b.message.bridge && a.registration == b.registration)
    {
        let Some(first) = rows.first() else { continue };
        let parts = model::prepare_batches(&source(first), &evidence(rows), &zone, mask_all)
            .unwrap_or_default();
        let mut left: HashMap<_, _> = rows
            .iter()
            .map(|r| ((r.message.event.id.clone(), r.message.revision), r.seq))
            .collect();
        for prepared in parts {
            let seqs = prepared
                .batch()
                .members
                .iter()
                .map(|member| left.remove(member))
                .collect::<Option<Vec<_>>>()
                .ok_or(())?;
            batches.push((
                seqs.len(),
                Batch {
                    prepared,
                    seqs,
                    settings: settings.clone(),
                },
            ));
        }
        skip.extend(left.into_values());
    }
    Ok((
        Page {
            through: page.through,
            rows: page.scanned,
            batches,
        },
        skip,
    ))
}

impl Driver {
    async fn page(&self, after: Option<i64>, limit: usize) -> Result<Option<Page<i64, Batch>>, ()> {
        let Some((page, settings)) = job(&self.store, move |s| {
            let Some(page) = s.commitment_work(after, limit)? else {
                return Ok(None);
            };
            let settings = s
                .agent_settings()?
                .roles
                .into_iter()
                .find(|r| r.role == AgentRole::Summarize);
            Ok(Some((page, settings)))
        })
        .await?
        else {
            return Ok(None);
        };
        if page.scanned == 0 {
            return Ok(None);
        }
        if page.through <= after.unwrap_or(0)
            || page.scanned > limit
            || page.rows.len() + page.stale.len() != page.scanned
        {
            return Err(());
        }
        let (page, skip) = prepare(page, settings.ok_or(())?)?;
        if !skip.is_empty() {
            job(&self.store, move |s| s.skip_commitments(&skip)).await?;
        }
        Ok(Some(page))
    }

    async fn deliver(&self, batch: Batch) -> Result<(), ()> {
        let Batch {
            prepared,
            settings,
            seqs,
        } = batch;
        let config = model::Config {
            cwd: self.cwd.clone(),
            settings,
            deadline: Instant::now() + Duration::from_secs(120),
        };
        let store = self.store.clone();
        let timer = self.timer.clone();
        let stopping = self.stopping.clone();
        let (tx, mut attempt) = oneshot::channel();
        let result = model::extract(
            &*self.inference,
            prepared,
            config,
            move |running| async move {
                // Remember the reservation before enqueueing. A timeout can
                // drop the writer reply after it has durably claimed every row.
                let _ = tx.send(running.clone());
                job(&store, move |s| {
                    if *stopping.borrow() {
                        return Ok(false);
                    }
                    s.claim_commitments(
                        &identity(running.batch),
                        running.run.as_str(),
                        &running.settings,
                        timer.now(),
                        recheck,
                    )?;
                    Ok(!*stopping.borrow())
                })
                .await
                .map_err(|()| model::PreflightError::Changed)?
                .then_some(())
                .ok_or(model::PreflightError::Disabled)
            },
        )
        .await;
        let attempted = attempt.try_recv().ok();
        if let Ok(done) = result
            && attempted.as_ref() == Some(&done.running)
            && self.finish(done).await.is_ok()
        {
            return Ok(());
        }
        // Preflight refused, the call failed or the decision is stale.
        // Never regenerate the answer. Both operations ignore consumed rows.
        job(&self.store, move |s| {
            if let Some(running) = attempted {
                s.abandon_commitments(running.run.as_str())?;
            }
            s.skip_commitments(&seqs)
        })
        .await
    }

    async fn finish(&self, done: model::Completed) -> Result<(), ()> {
        let claim = CommitmentClaim {
            run: done.running.run.as_str().to_owned(),
            batch: identity(done.running.batch),
            settings: done.running.settings,
        };
        let picks: Vec<_> = done
            .candidates
            .into_iter()
            .map(|c| CommitmentPick {
                event: c.event,
                revision: c.revision,
                quote: c.quote,
                date: c.date,
                local_day: c.local_day,
                due: c.due,
            })
            .collect();
        let timer = self.timer.clone();
        let executor = self.executor.clone();
        job(&self.store, move |s| {
            let out = s.finish_commitments(&claim, &picks, &TimeZone::system(), timer.now())?;
            executor.carry(out);
            Ok(())
        })
        .await
    }
}
