//! Local palette reads. No queue on the store thread and no waiting behind
//! other readers. A closed client can abandon a scan even during a sort.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use armageddon_core::store::{CallError, SearchReader};
use armageddon_proto::local_api::search::SearchQuery;
use armageddon_proto::local_api::wire::encode_line_capped;
use armageddon_proto::local_api::{ApiError, ApiErrorCode, Response};
use tokio::sync::Semaphore;

#[cfg(test)]
mod tests;

type Line = Result<Arc<[u8]>, ApiError>;

/// Shared by every connection of this server.
#[derive(Clone)]
pub(super) struct Readers(Arc<Semaphore>);

impl Default for Readers {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(2)))
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn internal() -> ApiError {
    ApiError::new(
        ApiErrorCode::Internal,
        "could not read local search results",
    )
}

impl Readers {
    pub(super) async fn query(
        &self,
        path: PathBuf,
        id: u64,
        query: SearchQuery,
        max_line: usize,
    ) -> Line {
        self.run(move |cancelled| {
            let mut reader = SearchReader::open(&path).map_err(|_| internal())?;
            let stop = cancelled.clone();
            reader
                .cancel_when(move || stop.load(Ordering::Acquire))
                .map_err(|_| internal())?;
            let hits = reader.search_query(&query).map_err(|e| match e {
                CallError::Refused(error) => error,
                _ => internal(),
            })?;
            drop(reader);
            if cancelled.load(Ordering::Acquire) {
                return Err(internal());
            }
            let response = Response::ok(id, &hits).map_err(|_| internal())?;
            encode_line_capped(&response, max_line)
                .map(Arc::from)
                .map_err(|_| internal())
        })
        .await
    }

    async fn run(&self, job: impl FnOnce(Arc<AtomicBool>) -> Line + Send + 'static) -> Line {
        let permit = self.0.clone().try_acquire_owned().map_err(|_| {
            ApiError::new(ApiErrorCode::Unavailable, "local search is busy, try again")
        })?;
        // Dropping a JoinHandle doesn't stop a blocking worker. Its slot
        // stays occupied until the actual work ends, even after an abort.
        let guard = CancelOnDrop(Arc::new(AtomicBool::new(false)));
        let cancelled = guard.0.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if cancelled.load(Ordering::Acquire) {
                return Err(internal());
            }
            job(cancelled)
        })
        .await
        .map_err(|_| internal())?
    }
}
