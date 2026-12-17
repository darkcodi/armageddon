//! A one-slot channel stands in for the store and the governed call.
#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::timer::ManualTimer;
use std::sync::Arc;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

type Read = Result<Option<Page<u32, u32>>, ()>;
enum Call {
    Page(Option<u32>, oneshot::Sender<Read>),
    Deliver(u32, oneshot::Sender<Result<(), ()>>),
}

struct Fixture {
    calls: mpsc::Receiver<Call>,
    wake: Arc<Notify>,
    timer: Arc<ManualTimer>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

const WAIT: Duration = Duration::from_secs(2);

impl Fixture {
    fn start() -> Self {
        let (tx, calls) = mpsc::channel(1);
        let (stop, rx) = oneshot::channel();
        let wake = Arc::new(Notify::new());
        let timer = Arc::new(ManualTimer::new(jiff::Timestamp::UNIX_EPOCH));
        let ready = wake.clone();
        let clock = timer.clone();
        let task = tokio::spawn(async move {
            let tx = &tx;
            run(
                &ready,
                rx,
                clock.as_ref(),
                |after, limit| async move {
                    assert_eq!(limit, 25);
                    let (reply, answer) = oneshot::channel();
                    tx.send(Call::Page(after, reply)).await.unwrap();
                    answer.await.map_err(|_| ())?
                },
                |batch| async move {
                    let (reply, answer) = oneshot::channel();
                    tx.send(Call::Deliver(batch, reply)).await.unwrap();
                    answer.await.map_err(|_| ())?
                },
            )
            .await;
        });
        Self {
            calls,
            wake,
            timer,
            stop,
            task,
        }
    }

    async fn next(&mut self) -> Call {
        timeout(WAIT, self.calls.recv()).await.unwrap().unwrap()
    }

    async fn page(&mut self, cursor: Option<u32>, result: Read) {
        let Call::Page(after, tx) = self.next().await else {
            panic!("expected page")
        };
        assert_eq!(after, cursor);
        assert!(tx.send(result).is_ok());
    }

    async fn delivery(&mut self, expected: u32) -> oneshot::Sender<Result<(), ()>> {
        let Call::Deliver(batch, tx) = self.next().await else {
            panic!("expected delivery")
        };
        assert_eq!(batch, expected);
        tx
    }

    async fn quiet(&mut self) {
        assert!(timeout(WAIT, self.calls.recv()).await.is_err());
    }

    async fn close(mut self) {
        self.stop.send(()).unwrap();
        timeout(WAIT, self.task).await.unwrap().unwrap();
        assert!(self.calls.recv().await.is_none());
    }
}

fn page(through: u32, rows: usize, batches: &[(usize, u32)]) -> Read {
    Ok(Some(Page {
        through,
        rows,
        batches: batches.to_vec(),
    }))
}

#[tokio::test(start_paused = true)]
async fn startup_passes_filtered_rows_and_preserves_batch_order_and_one_racing_wake() {
    let mut f = Fixture::start();
    f.page(None, page(25, 25, &[])).await;
    f.page(Some(25), page(50, 25, &[(20, 1), (4, 2)])).await;
    let first = f.delivery(1).await;
    for _ in 0..50 {
        f.wake.notify_one();
    }
    f.quiet().await;
    first.send(Ok(())).unwrap();
    f.delivery(2).await.send(Ok(())).unwrap();
    f.page(Some(50), Ok(None)).await;
    f.page(None, Ok(None)).await;
    f.quiet().await;
    assert_eq!(f.timer.sleepers(), 0);
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn lost_reply_finishes_the_pass_then_rereads_only_durable_work() {
    let mut f = Fixture::start();
    f.page(None, page(2, 2, &[(1, 10), (1, 20)])).await;
    drop(f.delivery(10).await);
    f.delivery(20).await.send(Err(())).unwrap();
    f.page(Some(2), page(3, 1, &[(1, 30)])).await;
    f.delivery(30).await.send(Ok(())).unwrap();
    f.page(Some(3), Ok(None)).await;
    f.quiet().await;
    f.timer.advance(FIRST);
    // Only the second source is still unclaimed, in a newly prepared batch.
    f.page(None, page(2, 1, &[(1, 21)])).await;
    f.delivery(21).await.send(Ok(())).unwrap();
    f.page(Some(2), Ok(None)).await;
    f.quiet().await;
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn invalid_pages_never_deliver_even_a_valid_prefix_or_spin() {
    for invalid in [
        page(25, 1, &[(1, 1)]),
        page(24, 1, &[(1, 1)]),
        page(26, 0, &[]),
        page(51, 26, &[(1, 1)]),
        page(50, 25, &[(1, 1); 26]),
        page(50, 25, &[(1, 1), (0, 2)]),
        page(50, 25, &[(1, 1), (usize::MAX, 2)]),
    ] {
        let mut f = Fixture::start();
        f.page(None, page(25, 25, &[])).await;
        f.page(Some(25), invalid).await;
        f.quiet().await;
        f.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_error_preserves_position_and_wakes_cannot_bypass_capped_backoff() {
    let mut f = Fixture::start();
    f.page(None, page(1, 1, &[])).await;
    let mut delay = FIRST;
    for _ in 0..10 {
        f.page(Some(1), Err(())).await;
        f.wake.notify_one();
        f.quiet().await;
        assert_eq!(f.timer.sleepers(), 1);
        f.timer.advance(delay - Duration::from_millis(1));
        f.quiet().await;
        f.timer.advance(Duration::from_millis(1));
        delay = (delay * 2).min(MAX);
    }
    f.page(Some(1), Ok(None)).await;
    f.page(None, Ok(None)).await;
    f.quiet().await;
    f.close().await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_drops_held_reads_deliveries_and_backoff() {
    let mut f = Fixture::start();
    let Call::Page(None, reply) = f.next().await else {
        panic!()
    };
    f.close().await;
    assert!(reply.is_closed());

    let mut f = Fixture::start();
    f.page(None, page(2, 2, &[(1, 1), (1, 2)])).await;
    let held = f.delivery(1).await;
    f.wake.notify_one();
    f.close().await;
    assert!(held.is_closed());

    let mut f = Fixture::start();
    f.page(None, Err(())).await;
    f.quiet().await;
    assert_eq!(f.timer.sleepers(), 1);
    f.close().await;
}
