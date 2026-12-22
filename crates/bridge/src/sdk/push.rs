//! Pushing (SPEC §8.2–§8.5, §17.1): the outbox's batches, one at a time, until each is
//! answered; and the bridge's status, latest first.
//!
//! - `2xx`: delivered. A rejected item is logged and never sent again unchanged; a rejected
//!   event taints its scan's report (`partial`).
//! - `401`: stop, the bridge's own state becomes `error`, and the same batch is tried again
//!   every 60 s.
//! - `409 hello_required`: hello, then the same batch again.
//! - `400 invalid_json`: the daemon couldn't read what was sent, which says nothing of the items:
//!   an error, the bridge `degraded`, the outbox read again from disk and the batch sent again.
//!   A second for the same batch drops it, as below.
//! - A `4xx` whose §16 body says trying again won't help: the batch is dropped, and logged.
//! - Anything else: the same batch again after 1 s, 2 s, 4 s … 60 s, ±20 %; `Retry-After` wins.

use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use armageddon_proto::error::from_slice;
use armageddon_proto::limits::{
    MAX_MESSAGE_CHARS, PUSH_BACKOFF_FIRST, PUSH_BACKOFF_JITTER_PERCENT, PUSH_BACKOFF_MAX,
};
use armageddon_proto::{ErrorCode, EventsResponse, PushResponse, Rejection, ScanId};

use super::daemon::Answer;
use super::hello::REFUSED_RETRY;
use super::outbox::{Batch, Entry, Kind};
use super::shared::Shared;
use crate::Pacer;

/// The waits between retries: 1 s, 2 s, 4 s, … up to 60 s, each ±20 % (SPEC §17.1).
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    failures: u32,
}

impl Backoff {
    /// The wait after one more failure.
    pub(crate) fn next(&mut self) -> Duration {
        let doubled = PUSH_BACKOFF_FIRST.saturating_mul(1 << self.failures.min(16));
        self.failures = self.failures.saturating_add(1);
        jitter(doubled.min(PUSH_BACKOFF_MAX))
    }

    pub(crate) fn reset(&mut self) {
        self.failures = 0;
    }
}

/// `wait`, give or take [`PUSH_BACKOFF_JITTER_PERCENT`], so bridges that failed together don't
/// retry together.
pub(crate) fn jitter(wait: Duration) -> Duration {
    let spread = u64::from(PUSH_BACKOFF_JITTER_PERCENT) * 2 + 1;
    let random = RandomState::new().hash_one(std::time::SystemTime::now());
    let percent = 100 - PUSH_BACKOFF_JITTER_PERCENT + (random % spread) as u32;
    wait * percent / 100
}

/// Takes the outbox's batches in order and pushes each until it is answered.
pub(crate) async fn pusher(shared: Arc<Shared>) {
    let mut gate = shared.gate.subscribe();
    let mut backoff = Backoff::default();
    // The items of the last batch the daemon couldn't read (400 invalid_json). They go again
    // alone, through a wait or a hello in between; refused so a second time, they are dropped.
    // What joined them since is sent once before it can be.
    let mut unreadable: Option<Vec<Entry>> = None;
    loop {
        if gate.wait_for(|open| *open).await.is_err() {
            return;
        }
        let outbox = shared.outbox.clone();
        let refused = unreadable.clone();
        let next =
            tokio::task::spawn_blocking(move || outbox.next_batch_of(refused.as_deref())).await;
        // A read again, here or by a push since the last batch, may have lost items.
        shared.set_outbox_lost(shared.outbox.lost());
        let batch = match next {
            Ok(Ok(Some(batch))) => batch,
            Ok(Ok(None)) => {
                shared.wake.notified().await;
                continue;
            }
            Ok(Err(e)) => {
                shared
                    .log
                    .error(format!("outbox: a batch can't be read: {e}"));
                stalled(&shared, backoff.next()).await;
                continue;
            }
            Err(_) => return,
        };
        // A batch that isn't the unreadable one, or part of it, means that one is gone.
        if unreadable
            .as_ref()
            .is_some_and(|items| !batch.within(items))
        {
            unreadable = None;
        }
        match shared
            .daemon
            .post(batch.kind.path(), batch.body.clone())
            .await
        {
            Answer::Done(body) => {
                unreadable = None;
                shared.push_stalled.store(false, Ordering::SeqCst);
                shared.set_auth_failed(false);
                shared.set_sent_unreadable(false);
                backoff.reset();
                let tainted = read_rejections(&shared, &batch, body.as_deref());
                finish(&shared, batch, tainted, &mut backoff).await;
            }
            Answer::Unauthorized => {
                shared.set_auth_failed(true);
                stalled(&shared, REFUSED_RETRY).await;
            }
            Answer::HelloRequired => {
                shared.log.info("the daemon asks for hello first");
                shared.request_hello();
            }
            Answer::Retry { why, .. } if shared.described.faults.no_retry => {
                shared.log.warn(format!(
                    "pushing {} {}: {why}; dropped, not tried again (the no-retry fault)",
                    batch.entries.len(),
                    batch.kind.field()
                ));
                finish(&shared, batch, Vec::new(), &mut backoff).await;
            }
            Answer::Retry { why, after } => {
                let wait = after.unwrap_or_else(|| backoff.next());
                shared.log.warn(format!(
                    "pushing {} {}: {why}; trying again in {} s",
                    batch.entries.len(),
                    batch.kind.field(),
                    wait.as_secs_f32()
                ));
                stalled(&shared, wait).await;
            }
            Answer::Refused { status: 400, error }
                if error.code == ErrorCode::InvalidJson && unreadable.is_none() =>
            {
                shared.log.error(format!(
                    "the daemon couldn't read {} (400 invalid_json): {}; reading the outbox \
                     again from disk and sending them again",
                    batch.described(),
                    armageddon_proto::text::cleaned(&error.message, MAX_MESSAGE_CHARS)
                ));
                unreadable = Some(batch.entries.clone());
                shared.set_sent_unreadable(true);
                let outbox = shared.outbox.clone();
                let reloaded =
                    tokio::task::spawn_blocking(move || outbox.reload_after_unreadable()).await;
                shared.set_outbox_lost(shared.outbox.lost());
                match reloaded {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => shared
                        .log
                        .error(format!("outbox: it can't be read again: {e}")),
                    Err(_) => return,
                }
                stalled(&shared, backoff.next()).await;
            }
            Answer::Refused { status, error } => {
                unreadable = None;
                let dropped = if batch.entries.len() == 1 {
                    "it is dropped"
                } else {
                    "they are dropped"
                };
                shared.log.error(format!(
                    "the daemon refused {} ({status}): {error}; {dropped}",
                    batch.described()
                ));
                let tainted = batch
                    .entries
                    .iter()
                    .filter(|e| e.kind == Kind::Event)
                    .filter_map(|e| e.scan.clone())
                    .collect();
                finish(&shared, batch, tainted, &mut backoff).await;
            }
        }
    }
}

/// Waits `wait` before trying again, saying meanwhile that nothing is on its way.
async fn stalled(shared: &Shared, wait: Duration) {
    shared.push_stalled.store(true, Ordering::SeqCst);
    shared.clock.sleep(wait).await;
    shared.push_stalled.store(false, Ordering::SeqCst);
}

/// The batch is answered for: the outbox moves past it.
async fn finish(shared: &Arc<Shared>, batch: Batch, tainted: Vec<ScanId>, backoff: &mut Backoff) {
    let outbox = shared.outbox.clone();
    let done = tokio::task::spawn_blocking(move || outbox.delivered(&batch, &tainted)).await;
    match done {
        Ok(Ok(())) => {
            if shared.outbox_full() && shared.outbox.pending_bytes() <= shared.outbox.cap() / 2 {
                shared.set_outbox_full(false);
            }
        }
        Ok(Err(e)) => {
            shared.log.error(format!("outbox: {e}"));
            shared.clock.sleep(backoff.next()).await;
        }
        Err(_) => {}
    }
}

/// Logs each rejected item, and returns the scans whose events were rejected.
/// An answer cut short, over 1 MiB (`None`) or unreadable is logged: its rejections are unknown,
/// and the batch counts as taken.
fn read_rejections(shared: &Shared, batch: &Batch, body: Option<&[u8]>) -> Vec<ScanId> {
    let unknown = |why: String| {
        shared.log.warn(format!(
            "the daemon took {} {}, but {why}: which it rejected is unknown",
            batch.entries.len(),
            batch.kind.field()
        ));
    };
    let Some(body) = body else {
        unknown("its answer was cut short or over 1 MiB".to_owned());
        return Vec::new();
    };
    let rejected: Vec<Rejection> = if batch.kind == Kind::Event {
        from_slice::<EventsResponse>(body).map(|r| r.rejected)
    } else {
        from_slice::<PushResponse>(body).map(|r| r.rejected)
    }
    .unwrap_or_else(|e| {
        unknown(format!("its answer is unreadable ({e})"));
        Vec::new()
    });
    let mut tainted = Vec::new();
    for rejection in rejected {
        let entry = usize::try_from(rejection.index)
            .ok()
            .and_then(|i| batch.entries.get(i));
        let what = match (&rejection.id, batch.kind) {
            (Some(id), _) => format!("event {id}"),
            (None, Kind::Event) => format!("event {} of the batch", rejection.index),
            (None, Kind::Scan) => format!("scan report {} of the batch", rejection.index),
            (None, Kind::Outcome) => format!("outcome {} of the batch", rejection.index),
        };
        shared.log.error(format!(
            "the daemon rejected {what}: {}; it won't be sent again",
            rejection.error
        ));
        if batch.kind == Kind::Event
            && let Some(scan) = entry.and_then(|e| e.scan.clone())
        {
            tainted.push(scan);
        }
    }
    tainted
}

/// Tells the daemon the bridge's state whenever it changes, the latest first (SPEC §8.5). Not
/// durable: after a restart, hello carries the state.
pub(crate) async fn status_pusher(shared: Arc<Shared>) {
    let mut changed = shared.status_changed.subscribe();
    let mut gate = shared.gate.subscribe();
    let mut backoff = Backoff::default();
    loop {
        if gate.wait_for(|open| *open).await.is_err() {
            return;
        }
        changed.borrow_and_update();
        let Some(status) = shared.status_to_tell() else {
            tokio::select! {
                result = changed.changed() => if result.is_err() { return },
                result = gate.changed() => if result.is_err() { return },
            }
            continue;
        };
        let body = match serde_json::to_vec(&status) {
            Ok(body) => body,
            Err(e) => {
                shared.log.error(format!("a status can't be encoded: {e}"));
                shared.told(status);
                continue;
            }
        };
        match shared.daemon.post("/v1/status", body).await {
            Answer::Done(_) => {
                backoff.reset();
                shared.told(status);
            }
            Answer::Unauthorized => {
                shared.set_auth_failed(true);
                shared.clock.sleep(REFUSED_RETRY).await;
            }
            Answer::HelloRequired => shared.request_hello(),
            Answer::Retry { after, .. } => {
                shared
                    .clock
                    .sleep(after.unwrap_or_else(|| backoff.next()))
                    .await;
            }
            Answer::Refused {
                status: code,
                error,
            } => {
                shared
                    .log
                    .error(format!("the daemon refused a status ({code}): {error}"));
                shared.told(status);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_to_a_minute_within_a_fifth_either_way() {
        let mut backoff = Backoff::default();
        let waits: Vec<Duration> = (0..9).map(|_| backoff.next()).collect();
        for (wait, base) in waits.iter().zip([1u64, 2, 4, 8, 16, 32, 60, 60, 60]) {
            let base = Duration::from_secs(base);
            assert!(
                *wait >= base * 80 / 100 && *wait <= base * 120 / 100,
                "{wait:?} for {base:?}"
            );
        }
        backoff.reset();
        assert!(backoff.next() <= Duration::from_millis(1200));
    }

    #[test]
    fn the_jitter_spreads() {
        let waits: std::collections::BTreeSet<Duration> =
            (0..200).map(|_| jitter(Duration::from_secs(10))).collect();
        assert!(waits.len() > 10, "{waits:?}");
        assert!(
            waits
                .iter()
                .all(|w| *w >= Duration::from_secs(8) && *w <= Duration::from_secs(12))
        );
    }
}
