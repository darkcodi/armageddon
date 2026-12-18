//! The Coder's work from the bridges. For now it offers the local Coder each observed failure
//! that has no job yet, oldest first, after the Coder's host recovered. It is closed before
//! that host shuts down.

mod offer;

use std::sync::Arc;

use armageddon_agents::host::coder::CoderHost;
use armageddon_proto::local_api::agents::settings::RoleSettings;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::{changes::Changes, store::StoreHandle, timer::Timer};

pub(crate) struct Worker {
    stop: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    /// Offers failures until stopped or the Coder is closed. `roles` sets a refused failure
    /// back in line when the agents' settings change.
    pub(crate) fn start(
        store: StoreHandle,
        host: CoderHost,
        changes: Arc<Changes>,
        roles: watch::Receiver<Vec<RoleSettings>>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        let (stop, mut stopping) = watch::channel(());
        let task = tokio::spawn(async move {
            let live = offer::Live { store, host };
            tokio::select! {
                biased;
                _ = stopping.changed() => {}
                () = offer::run(&live, &changes.coders, roles, &*timer) => {}
            }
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
