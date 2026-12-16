//! The store's writer thread: one std thread owns the [`Store`] and runs jobs in the order they
//! arrive, so the daemon has exactly one writer and "latest wins" means latest to arrive
//! (SPEC §10.2).
//!
//! Every part of the daemon holds a cheap [`StoreHandle`] and awaits [`StoreHandle::call`]. The
//! queue is bounded: a full queue makes callers wait, never a thread. When the last handle is
//! dropped, the thread runs what is queued, drops the Store, and ends.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::JoinHandle;

use armageddon_core::store::{Store, StoreError};
use tokio::sync::{mpsc, oneshot};

type Job = Box<dyn FnOnce(&mut Store) + Send>;

/// How many jobs may wait before callers wait to queue theirs.
pub const DEFAULT_CAPACITY: usize = 256;

/// Why a call to the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreCallError {
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The job panicked. The thread goes on serving.
    #[error("the store's job panicked")]
    Panicked,
    /// The thread has ended.
    #[error("the store has closed")]
    Closed,
}

/// The way to the writer thread. Clone it freely.
#[derive(Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<Job>,
}

/// The writer thread itself.
pub struct StoreThread {
    thread: JoinHandle<()>,
}

impl StoreThread {
    pub fn spawn(store: Store, capacity: usize) -> std::io::Result<(StoreThread, StoreHandle)> {
        let (tx, mut rx) = mpsc::channel::<Job>(capacity.max(1));
        let thread = std::thread::Builder::new()
            .name("armageddon-store".into())
            .spawn(move || {
                let mut store = store;
                // `blocking_recv` returns what is queued even after every sender is gone, then
                // `None`: the queue drains before the Store drops.
                while let Some(job) = rx.blocking_recv() {
                    job(&mut store);
                }
            })?;
        Ok((StoreThread { thread }, StoreHandle { tx }))
    }

    /// Waits for the thread to end: after every handle is dropped and the queue is drained. The
    /// Store is closed when this returns.
    pub fn join(self) {
        // A job's panic is caught inside the job, so the thread itself never panics.
        let _ = self.thread.join();
    }
}

impl StoreHandle {
    /// Runs `f` on the writer thread, after every job queued before it.
    pub async fn call<T, F>(&self, f: F) -> Result<T, StoreCallError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, StoreError> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |store: &mut Store| {
            // This relies on the workspace building with `panic = "unwind"` (the default; no
            // profile sets `abort`). A panic inside `f` unwinds to here: any transaction `f`
            // opened rolls back as it drops, and the thread serves the next job.
            let result = catch_unwind(AssertUnwindSafe(|| f(store)));
            let _ = reply.send(match result {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(StoreCallError::Store(error)),
                Err(_) => Err(StoreCallError::Panicked),
            });
        });
        self.tx
            .send(job)
            .await
            .map_err(|_| StoreCallError::Closed)?;
        answer.await.map_err(|_| StoreCallError::Closed)?
    }
}
