//! "Last heard from", kept in the store (`bridges.last_heard_at`) by one task for every bridge,
//! so no caller waits on the store for it: a push keeps its own deadline even while the store
//! stalls. What waits is one time per bridge, the latest; a write that fails is logged, and is
//! made good only when that bridge is heard from again.

use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use armageddon_proto::BridgeId;
use jiff::Timestamp;
use tokio::sync::Notify;

use super::lock;
use crate::store::{StoreCallError, StoreHandle};

/// How long the daemon's stop waits for the last times to be written.
pub(super) const FLUSH: Duration = Duration::from_secs(1);

/// Only Links' seen map owns an observation. A superseding observation or
/// removal invalidates it, even in a batch already queued on the writer.
pub(super) type Pending = Arc<Mutex<HashMap<BridgeId, Weak<Timestamp>>>>;

/// Called under the seen lock, in observation order. After removal the new
/// registration's first timestamp may be earlier than its predecessor's.
pub(super) fn add(pending: &Pending, id: &BridgeId, at: &Arc<Timestamp>) {
    lock(pending).insert(id.clone(), Arc::downgrade(at));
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
                if let Some(at) = at.upgrade().map(|time| *time) {
                    s.set_heard(id, at.into())?;
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreThread;
    use armageddon_core::store::{Mode, Registration, Store};

    #[tokio::test]
    async fn a_drained_batch_cannot_advance_a_replacement_even_after_clock_rollback() {
        let id = BridgeId::try_from("test").unwrap();
        let now = Timestamp::now();
        let bridge = Registration {
            id: id.clone(),
            enabled: true,
            removing: false,
            created_at: now.into(),
            mode: Mode::Url("http://127.0.0.1:1".try_into().unwrap()),
            name: "Test".to_owned(),
        };
        let mut store = Store::open_in_memory().unwrap();
        store.insert_bridge(&bridge).unwrap();
        let (thread, handle) = StoreThread::spawn(store, 4).unwrap();
        let pending = Pending::default();
        let old = Arc::new(now);
        add(&pending, &id, &old);

        // Hold the writer through the drain. It will have a new registration
        // under the very same id and created_at when the batch runs.
        let (release, wait) = std::sync::mpsc::channel();
        let (ready, held) = tokio::sync::oneshot::channel();
        let replace = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .call(move |s| {
                        ready.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(10)).unwrap();
                        s.forget_bridge(&bridge.id, now)?;
                        s.insert_bridge(&bridge)
                    })
                    .await
                    .unwrap();
            }
        });
        held.await.unwrap();
        {
            let write = flush(&handle, &pending);
            tokio::pin!(write);
            tokio::select! {
                biased;
                _ = &mut write => panic!("writer was not held"),
                () = std::future::ready(()) => {}
            }
            assert!(lock(&pending).is_empty());
            drop(old);
            release.send(()).unwrap();
            assert!(write.await);
        }
        replace.await.unwrap();
        assert!(handle.call(|s| s.heard()).await.unwrap().is_empty());
        let latest = Arc::new(now - jiff::SignedDuration::from_secs(60));
        add(&pending, &id, &latest);
        assert!(flush(&handle, &pending).await);
        assert_eq!(
            handle.call(|s| s.heard()).await.unwrap(),
            [(id, (*latest).into())]
        );
        drop(handle);
        thread.join();
    }
}
