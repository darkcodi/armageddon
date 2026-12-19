//! Real ready rows and the daemon clock. Stand in only for a published
//! bridge and the host's durable claim boundary.
#![allow(clippy::unwrap_used, clippy::panic)]

use super::{fixture::*, *};
use crate::{changes::Changes, store::StoreThread, timer::ManualTimer};
use armageddon_core::store::TriageWrite;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{sync::mpsc, time::timeout};

const WAIT: Duration = Duration::from_secs(10);

fn seed(n: usize) -> (StoreThread, StoreHandle) {
    let mut s = fixture();
    let through = push(&mut s, n, "alert.fired");
    scan(&mut s, &Changes::new(), n);
    let result = s
        .record_triage_with_incidents(
            &TriageWrite {
                through,
                at: time(6).into(),
                events: vec![],
                record: "{}".into(),
                decisions: vec![],
            },
            |_| false,
            |_| true,
        )
        .unwrap();
    assert!(result.incidents);
    assert_eq!(s.incident_work(None, PAGE).unwrap().scanned, n.min(PAGE));
    StoreThread::spawn(s, 8).unwrap()
}

#[tokio::test]
async fn startup_passes_a_whole_unavailable_page_and_stops_with_the_host() {
    let (thread, store) = seed(PAGE + 1);
    let (_tx, rx) = watch::channel(());
    let seen = AtomicUsize::new(0);
    let (out, mut offers) = mpsc::channel(2);
    let clock: Arc<dyn Timer> = Arc::new(ManualTimer::new(time(6)));
    timeout(
        WAIT,
        drive(
            &store,
            &Notify::new(),
            rx,
            &clock,
            |bridge| {
                assert_eq!(bridge.as_str(), "splunk");
                seen.fetch_add(1, Ordering::SeqCst) >= PAGE
            },
            |key| async {
                out.send(key).await.unwrap();
                Err(HostError::Gone)
            },
        ),
    )
    .await
    .unwrap();
    let offered = offers.try_recv().unwrap();
    assert_eq!(offered.bridge.as_str(), "splunk");
    assert_eq!(offered.subject.as_str(), "splunk:search:ops/25");
    assert!(offered.generation > 0);
    assert!(offers.try_recv().is_err());
    drop(store);
    thread.join();
}

#[tokio::test]
async fn a_publication_and_a_new_scan_during_admission_are_not_lost() {
    let (thread, store) = seed(1);
    let timer: Arc<dyn Timer> = Arc::new(ManualTimer::new(time(6)));
    let (tx, rx) = watch::channel(());
    let wake = Notify::new();
    let n = AtomicUsize::new(0);
    let published = AtomicUsize::new(0);
    timeout(
        WAIT,
        drive(
            &store,
            &wake,
            rx,
            &timer,
            |_| {
                if published.fetch_add(1, Ordering::SeqCst) == 0 {
                    tx.send_replace(());
                    false
                } else {
                    true
                }
            },
            |key| {
                assert_eq!(key.subject.as_str(), "splunk:search:ops/0");
                // Stand in for an existing receipt that stays visible to this
                // fixture. V40 removes a successful claim from the next page.
                std::future::ready(if n.fetch_add(1, Ordering::SeqCst) == 0 {
                    wake.notify_one();
                    Ok(())
                } else {
                    Err(HostError::Gone)
                })
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(n.into_inner(), 2);
    drop(store);
    thread.join();
}

#[tokio::test]
async fn capacity_and_uncertain_claims_pay_one_delay_then_revisit_ready_work() {
    let (thread, store) = seed(2);
    let clock = Arc::new(ManualTimer::new(time(6)));
    let timer: Arc<dyn Timer> = clock.clone();
    let (tx, rx) = watch::channel(());
    let (out, mut offers) = mpsc::channel(4);
    let runner = tokio::spawn(async move {
        let calls = AtomicUsize::new(0);
        drive(
            &store,
            &Notify::new(),
            rx,
            &timer,
            |_| true,
            |key| {
                out.try_send(key.generation).unwrap();
                std::future::ready(match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(HostError::Busy),
                    1 => Err(HostError::Conflict("uncertain")),
                    _ => Err(HostError::Gone),
                })
            },
        )
        .await;
    });
    timeout(WAIT, async {
        let a = offers.recv().await.unwrap();
        let b = offers.recv().await.unwrap();
        assert!(a < b);
        while clock.sleepers() == 0 {
            tokio::task::yield_now().await;
        }
        clock.advance(MIN_DELAY);
        assert_eq!(offers.recv().await, Some(a));
        runner.await.unwrap();
    })
    .await
    .unwrap();
    drop(tx);
    thread.join();
}

#[tokio::test]
async fn shutdown_drops_a_pending_offer_before_the_host_is_drained() {
    let (thread, store) = seed(2);
    let (_tx, rx) = watch::channel(());
    let (sender, mut offered) = mpsc::channel(2);
    let clock: Arc<dyn Timer> = Arc::new(ManualTimer::new(time(6)));
    let worker = Worker::spawn(async move {
        drive(
            &store,
            &Notify::new(),
            rx,
            &clock,
            |_| true,
            |key| {
                sender.try_send(key).unwrap();
                std::future::pending()
            },
        )
        .await;
    });
    timeout(WAIT, async {
        assert!(offered.recv().await.is_some());
        worker.stop();
        assert!(offered.recv().await.is_none());
        worker.close().await;
    })
    .await
    .unwrap();
    thread.join();
}

#[tokio::test]
async fn an_alert_that_expired_during_another_offer_is_skipped() {
    let (thread, store) = seed(2);
    let clock = Arc::new(ManualTimer::new(time(6)));
    let timer: Arc<dyn Timer> = clock.clone();
    let (_, rx) = watch::channel(());
    let count = AtomicUsize::new(0);
    timeout(
        WAIT,
        drive(
            &store,
            &Notify::new(),
            rx,
            &timer,
            |_| true,
            |_| async {
                count.fetch_add(1, Ordering::SeqCst);
                clock.set(time(32));
                Ok(())
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(count.into_inner(), 1);
    drop(store);
    thread.join();
}
