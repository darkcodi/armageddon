//! Serial delivery of commitment batches. The store owns the queue.
use std::time::Duration;

use armageddon_agents::playbook::commitments::MAX_MESSAGES;
use tokio::sync::Notify;

mod driver;
pub(super) use driver::{Worker, recover};

use crate::timer::Timer;

#[cfg(test)]
mod tests;

const FIRST: Duration = Duration::from_millis(250);
const MAX: Duration = Duration::from_secs(30);

struct Page<K, B> {
    // Last scanned key and source count, including messages filtered out.
    through: K,
    rows: usize,
    // Each prepared batch paired with its source count, in page order.
    batches: Vec<(usize, B)>,
}

impl<K: Ord, B> Page<K, B> {
    fn valid(&self, after: Option<K>) -> bool {
        let mut left = self.rows;
        after.is_none_or(|k| self.through > k)
            && (1..=MAX_MESSAGES).contains(&self.rows)
            && self.batches.len() <= self.rows
            && self.batches.iter().all(|&(count, _)| {
                if count == 0 || count > left {
                    return false;
                }
                left -= count;
                true
            })
    }
}

// None ends the pass. A delivery error asks for another scan, never
// another call with the same batch. Only the store can tell what committed.
async fn run<K: Copy + Ord, B, P, D>(
    wake: &Notify,
    stop: impl Future,
    timer: &dyn Timer,
    page: impl Fn(Option<K>, usize) -> P,
    deliver: impl Fn(B) -> D,
) where
    P: Future<Output = Result<Option<Page<K, B>>, ()>>,
    D: Future<Output = Result<(), ()>>,
{
    let drive = async {
        let mut after = None;
        let mut revisit = false;
        let mut delay = FIRST;
        loop {
            match page(after, MAX_MESSAGES).await {
                Ok(Some(p)) if p.valid(after) => {
                    after = Some(p.through);
                    for (_, batch) in p.batches {
                        revisit |= deliver(batch).await.is_err();
                    }
                    tokio::task::yield_now().await;
                    continue;
                }
                Ok(None) => {
                    after = None;
                    if !std::mem::take(&mut revisit) {
                        delay = FIRST;
                        wake.notified().await;
                        continue;
                    }
                }
                // A failed read or invalid page cannot advance the cursor.
                Err(()) | Ok(Some(_)) => {}
            }
            timer.sleep(delay).await;
            delay = (delay * 2).min(MAX);
        }
    };
    tokio::select! {
        biased;
        _ = stop => {}
        () = drive => {}
    }
}
