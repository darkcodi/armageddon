//! The intake: stored events to the Categorizer, then notifying the daemon of newly linked
//! workstreams for coalesced Lead wakes.
//!
//! Zero playbooks are evaluated here. Mechanical skips (history, tombstone, sent_by_armageddon)
//! settle immediately; everything else is batched by [`Collector`] (debounce, cooldown, fast
//! lane) and sent to [`categorize`].

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::local_api::ids::WorkstreamId;
use tokio::sync::watch;
use tokio::time::Instant;

use super::store::{CategorizeWrite, IntakeStore, StoreError, StoredEvent};
use crate::categorizer::{
    CategorizeAction, CategorizerConfig, CategorizerEvent, CategorizerInput, Collector,
    CollectorTiming, EventKey, MAX_EVENTS, Ruled, Skip, categorize, rule,
};
use crate::governor::Wall;
use crate::prompt::Nonce;
use crate::runtime::Inference;

const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);

/// What the Categorizer intake is made of.
pub struct IntakeParts {
    pub store: Arc<dyn IntakeStore>,
    pub inference: Arc<dyn Inference>,
    pub categorizer: CategorizerConfig,
    pub wall: Arc<dyn Wall>,
}

/// The intake's task, which ends when closed or dropped.
pub struct Intake {
    newest: watch::Sender<i64>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Intake {
    pub fn start(parts: IntakeParts) -> Self {
        Self::start_with_timing(parts, None)
    }

    pub fn start_with_timing(
        parts: IntakeParts,
        timing: Option<watch::Receiver<CollectorTiming>>,
    ) -> Self {
        let (newest, rx) = watch::channel(0);
        let task = tokio::spawn(async move {
            let mut task = Task {
                parts,
                newest: rx,
                timing,
                failing: None,
            };
            task.main().await;
        });
        Self {
            newest,
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    pub async fn close(&self) {
        let task = self.task.lock().await.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// The store holds events up to `seq`: the intake reads on to there.
    pub fn stored(&self, seq: i64) {
        self.newest.send_if_modified(|n| {
            let newer = seq > *n;
            if newer {
                *n = seq;
            }
            newer
        });
    }
}

#[derive(Debug)]
enum Stop {
    Ended,
    Failed(String),
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        Stop::Failed(e.to_string())
    }
}

#[derive(Default)]
struct Read {
    through: i64,
    seqs: Vec<i64>,
    stored: HashMap<EventKey, (i64, StoredEvent)>,
}

struct Task {
    parts: IntakeParts,
    newest: watch::Receiver<i64>,
    timing: Option<watch::Receiver<CollectorTiming>>,
    failing: Option<Duration>,
}

impl Task {
    async fn main(&mut self) {
        loop {
            match self.session().await {
                Ok(()) | Err(Stop::Ended) => return,
                Err(Stop::Failed(why)) => {
                    let wait = match self.failing {
                        None => RETRY,
                        Some(w) => (w * 2).min(MAX_RETRY),
                    };
                    self.failing = Some(wait);
                    tracing::warn!(error = %why, retry_in_secs = wait.as_secs(), "categorizer intake failed");
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    fn current_timing(&self) -> CollectorTiming {
        self.timing
            .as_ref()
            .map(|r| *r.borrow())
            .unwrap_or_default()
    }

    async fn session(&mut self) -> Result<(), Stop> {
        let mut cursor = self.parts.store.begin_intake().await?;
        let mut collector = Collector::new(self.current_timing(), MAX_EVENTS);
        let mut read = Read {
            through: cursor,
            ..Default::default()
        };

        loop {
            if let Some(rx) = &self.timing {
                collector.set_timing(*rx.borrow());
            }

            // Read more events if the collector has room.
            if collector.has_capacity() {
                let room = collector.remaining_capacity();
                let batch = self.parts.store.events_after(read.through, room).await?;
                if !batch.is_empty() {
                    let mut skipped_any = false;
                    for (seq, se) in batch {
                        read.through = seq;
                        let ce = CategorizerEvent {
                            bridge: se.bridge.clone(),
                            event: se.event.clone(),
                            answered: se.answered,
                            history: se.history,
                            sent_by_armageddon: se.sent_by_armageddon,
                        };
                        match rule(&ce) {
                            Ruled::Skip(Skip::ArmageddonSent) => {
                                skipped_any = true;
                                collector.remove(&ce);
                                read.stored.remove(&ce.key());
                                self.parts
                                    .store
                                    .on_armageddon_sent(
                                        se.bridge.clone(),
                                        se.event.id.clone(),
                                        se.event.subject.clone(),
                                    )
                                    .await?;
                            }
                            Ruled::Skip(_) => {
                                skipped_any = true;
                                collector.remove(&ce);
                                read.stored.remove(&ce.key());
                            }
                            Ruled::Ask => {
                                read.seqs.push(seq);
                                let key = ce.key();
                                read.stored.insert(key, (seq, se));
                                let now = std::time::Instant::now();
                                if let Some(burst) = collector.push(ce, now) {
                                    self.flush(burst, &mut read).await?;
                                    cursor = read.through;
                                    self.failing = None;
                                    break;
                                }
                            }
                        }
                    }
                    // If everything we read was skipped and nothing waits, advance cursor at once.
                    if skipped_any && collector.is_empty() && read.through > cursor {
                        let at = self.parts.wall.now().into();
                        self.parts
                            .store
                            .record_categorize(CategorizeWrite {
                                at,
                                through: read.through,
                                events: Vec::new(),
                                decisions: Vec::new(),
                                cost_usd: None,
                                model: None,
                                version: None,
                            })
                            .await?;
                        cursor = read.through;
                        read.seqs.clear();
                        read.stored.clear();
                        self.failing = None;
                    }
                    continue;
                }
            }

            // Wait for either the collector deadline, new stored events, or a timing update.
            let deadline = collector.next_deadline().map(Instant::from_std);
            let sleep = async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let timing_changed = async {
                match &mut self.timing {
                    Some(rx) => rx.changed().await.ok(),
                    None => std::future::pending::<Option<()>>().await,
                }
            };
            tokio::select! {
                _ = sleep => {
                    let now = std::time::Instant::now();
                    if let Some(burst) = collector.due(now) {
                        self.flush(burst, &mut read).await?;
                        cursor = read.through;
                        self.failing = None;
                    }
                }
                res = self.newest.changed() => {
                    if res.is_err() {
                        return Err(Stop::Ended);
                    }
                }
                _ = timing_changed => {}
            }
        }
    }

    async fn flush(&self, burst: Vec<CategorizerEvent>, read: &mut Read) -> Result<(), Stop> {
        let seqs: Vec<i64> = burst
            .iter()
            .filter_map(|e| read.stored.get(&e.key()).map(|(seq, _)| *seq))
            .collect();
        let active_workstreams = self.parts.store.active_workstreams().await?;
        let pending_proposals = self.parts.store.pending_proposals().await?;
        let categorizer_notes = self.parts.store.categorizer_notes().await?;

        let nonce = Nonce::fresh().map_err(|e| Stop::Failed(format!("no nonce: {e}")))?;
        let input = CategorizerInput {
            events: burst,
            active_workstreams,
            pending_proposals,
            categorizer_notes,
        };
        let result = categorize(
            self.parts.inference.as_ref(),
            &self.parts.categorizer,
            nonce,
            &input,
        )
        .await
        .map_err(|e| Stop::Failed(e.to_string()))?;

        let mut linked_ws: BTreeSet<String> = BTreeSet::new();
        for ev in &result.events {
            if ev.action == CategorizeAction::Link {
                for ws in &ev.workstream_ids {
                    linked_ws.insert(ws.clone());
                }
            }
        }

        let at = self.parts.wall.now().into();
        self.parts
            .store
            .record_categorize(CategorizeWrite {
                at,
                through: read.through,
                events: seqs,
                decisions: result.events,
                cost_usd: result.cost_usd,
                model: result.model,
                version: result.version,
            })
            .await?;

        let wake_ids: Vec<WorkstreamId> = linked_ws
            .into_iter()
            .filter_map(|s| s.parse::<WorkstreamId>().ok())
            .collect();
        if !wake_ids.is_empty() {
            self.parts.store.notify_linked_workstreams(wake_ids).await?;
        }

        read.seqs.clear();
        read.stored.clear();
        Ok(())
    }
}
