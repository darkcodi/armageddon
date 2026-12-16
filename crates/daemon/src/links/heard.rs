//! "Last heard from", kept in the store (`bridges.last_heard_at`) by one task for every bridge,
//! so no caller waits on the store for it: a push keeps its own deadline even while the store
//! stalls. What waits is one time per bridge, the latest; a write that fails is logged, and is
//! made good only when that bridge is heard from again.

use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_proto::BridgeId;
use jiff::Timestamp;
use tokio::sync::Notify;

use super::lock;
use crate::store::{StoreCallError, StoreHandle};

/// How long the daemon's stop waits for the last times to be written.
pub(super) const FLUSH: Duration = Duration::from_secs(1);

/// The times not yet written, the latest per bridge.
pub(super) type Pending = Arc<Mutex<HashMap<BridgeId, Timestamp>>>;

/// Adds `at` for `id`, keeping the later of two.
pub(super) fn add(pending: &Pending, id: &BridgeId, at: Timestamp) {
    let mut pending = lock(pending);
    let latest = pending.get(id).map_or(at, |was| (*was).max(at));
    pending.insert(id.clone(), latest);
}

/// Writes what is pending, once. `false` when the store is closed.
pub(super) async fn flush(store: &StoreHandle, pending: &Pending) -> bool {
    let batch = mem::take(&mut *lock(pending));
    if batch.is_empty() {
        return true;
    }
    let written = store
        .call(move |s| {
            for (id, at) in &batch {
                s.set_heard(id, armageddon_proto::Timestamp::from(*at))?;
            }
            Ok(())
        })
        .await;
    match written {
        Ok(()) => true,
        Err(StoreCallError::Closed) => false,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't keep when the bridges were last heard from");
            true
        }
    }
}

/// Writes what is pending each time it is woken, until the store closes.
pub(super) async fn keeper(store: StoreHandle, pending: Pending, wake: Arc<Notify>) {
    loop {
        wake.notified().await;
        if !flush(&store, &pending).await {
            return;
        }
    }
}
