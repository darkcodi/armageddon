//! The Coder's work from the bridges. Its acquisitions are read and settled here, and each
//! observed failure with no job is offered to the local Coder, oldest first, after its host
//! recovered. It is closed before that host shuts down.

mod offer;
mod reads;
mod settle;

use std::sync::Arc;

use armageddon_agents::host::coder::CoderHost;
use armageddon_proto::local_api::agents::settings::RoleSettings;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::executor::Executor;
use crate::links::Links;

pub(crate) struct Worker {
    stop: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    /// Reads and settles the Coder's acquisitions and offers its failures until stopped or
    /// the Coder is closed. `roles` sets a refused failure back in line when the agents'
    /// settings change.
    pub(crate) fn start(
        links: Arc<Links>,
        host: CoderHost,
        executor: Arc<Executor>,
        roles: watch::Receiver<Vec<RoleSettings>>,
    ) -> Self {
        let (stop, mut stopping) = watch::channel(());
        // One permit wakes one loop: the reads wake on the store's own notifications, the
        // settle on the reads, the offers on the settle.
        let ready = Arc::new(Notify::new());
        let offered = Arc::new(Notify::new());
        let task = tokio::spawn(async move {
            let live = offer::Live {
                store: links.store.clone(),
                host,
            };
            let mut sends = JoinSet::new();
            tokio::select! {
                biased;
                _ = stopping.changed() => {}
                () = async {
                    tokio::join!(
                        reads::run(&links, &mut sends, &ready),
                        settle::run(&links, &executor, &ready, &offered),
                        offer::run(&live, &offered, roles, &*links.timer),
                    );
                } => {}
            }
            sends.shutdown().await;
        });
        Self { stop, task }
    }

    pub(crate) fn stop(&self) {
        self.stop.send_replace(());
    }

    pub(crate) async fn close(self) {
        self.stop();
        if self.task.await.is_err() {
            tracing::error!("The Coder's offers stopped unexpectedly.");
        }
    }
}
