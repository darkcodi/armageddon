//! The store's writer thread: arrival order, a panicking job, and draining on close.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use armageddon_core::store::Store;
use armageddon_proto::{BridgeId, Event, PerItem};
use armageddond::store::{StoreCallError, StoreThread};

fn message(n: u32) -> PerItem<Event> {
    serde_json::from_value(serde_json::json!({
        "id": format!("slack:msg:C1:{n}"), "kind": "message.channel",
        "occurred_at": "2026-12-15T10:00:00Z", "scope": "c",
        "subject": format!("slack:msg:C1:{n}"), "text": format!("message {n}")
    }))
    .unwrap()
}

fn slack() -> BridgeId {
    BridgeId::try_from("slack").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_run_one_at_a_time_in_the_order_each_caller_sent_them() {
    let (thread, store) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut tasks = tokio::task::JoinSet::new();
    for task in 0..10u32 {
        let (store, seen) = (store.clone(), seen.clone());
        tasks.spawn(async move {
            for i in 0..100u32 {
                let seen = seen.clone();
                store
                    .call(move |_| {
                        seen.lock().unwrap().push((task, i));
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
        });
    }
    tasks.join_all().await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1000);
    for task in 0..10 {
        let order: Vec<u32> = seen
            .iter()
            .filter(|(t, _)| *t == task)
            .map(|(_, i)| *i)
            .collect();
        assert_eq!(order, (0..100).collect::<Vec<_>>());
    }
    // The callers' jobs interleaved: the queue isn't per caller.
    assert!(seen.windows(2).any(|w| w[0].0 != w[1].0));
    drop(store);
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_job_fails_its_caller_and_the_thread_serves_on() {
    let (thread, store) = StoreThread::spawn(Store::open_in_memory().unwrap(), 8).unwrap();
    let got = store
        .call(|s| -> Result<(), _> {
            s.ingest_events(&slack(), &[message(1)], jiff::Timestamp::now())?;
            panic!("a bug in a job")
        })
        .await;
    assert!(matches!(got, Err(StoreCallError::Panicked)), "{got:?}");
    // The next job writes in a transaction of its own: none was left open.
    let got = store
        .call(|s| s.ingest_events(&slack(), &[message(2)], jiff::Timestamp::now()))
        .await
        .unwrap()
        .0;
    assert_eq!(got.accepted, 1);
    drop(store);
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_drains_the_queue_then_closes_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("armageddon.db");
    let (thread, store) = StoreThread::spawn(Store::open(&path).unwrap(), 64).unwrap();
    // A slow first job, so the rest queue behind it.
    let mut calls = Vec::new();
    let gate = store.clone();
    calls.push(tokio::spawn(async move {
        gate.call(|_| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            Ok(0)
        })
        .await
    }));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    for n in 0..50u32 {
        let store = store.clone();
        calls.push(tokio::spawn(async move {
            store
                .call(move |s| {
                    s.ingest_events(&slack(), &[message(n)], jiff::Timestamp::now())
                        .map(|(r, _)| r.accepted)
                })
                .await
        }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    drop(store);
    let mut accepted = 0;
    for call in calls {
        accepted += call.await.unwrap().unwrap();
    }
    assert_eq!(accepted, 50);
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap();
    // The Store was dropped: its last connection closed, which checkpoints and removes the WAL.
    assert!(!dir.path().join("armageddon.db-wal").exists());
    let reopened = Store::open(&path).unwrap();
    let search = armageddon_core::store::SearchQuery::new("message");
    assert_eq!(reopened.search(&search).unwrap().len(), 50);
}
