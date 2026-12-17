use std::sync::atomic::Ordering;
use std::time::Duration;

use armageddon_core::store::{SearchReader, Store};
use armageddon_proto::{BridgeId, Event, PerItem};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::*;
use crate::api::Calls;

const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::test]
async fn a_server_limits_readers_and_an_abort_keeps_the_slot_until_the_worker_stops() {
    let calls = Calls::default();
    let readers = calls.readers.clone();
    let mut held = Vec::new();
    for _ in 0..2 {
        let reader = readers.clone();
        let (ready, started) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        calls.spawn(async move {
            let _ = reader
                .run(move |cancelled| {
                    ready.send(cancelled).unwrap();
                    let _ = wait.recv_timeout(DEADLINE);
                    Ok(Arc::from([]))
                })
                .await;
        });
        held.push((timeout(DEADLINE, started).await.unwrap().unwrap(), release));
    }
    assert_eq!(
        readers.run(|_| Ok(Arc::from([]))).await.unwrap_err().code,
        ApiErrorCode::Unavailable
    );
    assert_eq!(calls.finish(Duration::ZERO).await, 2);
    assert_eq!(readers.0.available_permits(), 0);
    for (cancelled, release) in held {
        assert!(cancelled.load(Ordering::Acquire));
        release.send(()).unwrap();
    }
    let _all = timeout(DEADLINE, readers.0.acquire_many(2))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_missing_database_is_internal_and_discloses_no_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private.db");
    let q = SearchQuery {
        text: "private".into(),
        ..Default::default()
    };
    let error = Readers::default()
        .query(path.clone(), 1, q, 1024)
        .await
        .unwrap_err();
    assert_eq!(error.code, ApiErrorCode::Internal);
    assert!(!error.message.contains("private"));
    assert!(!path.exists());
}

fn insert(store: &mut Store, n: u32) {
    let event: Event = serde_json::from_value(serde_json::json!({
        "id":format!("chat:msg:{n}"),"kind":"message.channel","occurred_at":"2026-12-15T10:30:00Z",
        "scope":"general","subject":format!("chat:msg:{n}"),"text":"match",
        "actor":{"id":format!("U{n}"),"name":"match"}
    }))
    .unwrap();
    let at = event.occurred_at.as_jiff();
    store
        .ingest_events(
            &BridgeId::try_from("chat").unwrap(),
            &[PerItem::Valid(event)],
            at,
        )
        .unwrap();
}

#[test]
fn a_writer_commits_during_a_snapshot_and_a_later_scan_can_be_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mut writer = Store::open(&path).unwrap();
    for n in 1..=100 {
        insert(&mut writer, n);
    }
    let mut reader = SearchReader::open(&path).unwrap();
    let q = SearchQuery {
        text: "match".into(),
        ..Default::default()
    };
    // On a new connection SQLite also calls the progress handler while
    // loading the schema, before a deferred transaction has read any data.
    // Prepare the statements first so the callback runs in the scan.
    reader.search_query(&q).unwrap();
    let mut once = true;
    reader
        .cancel_when(move || {
            if once {
                once = false;
                insert(&mut writer, 101);
            }
            false
        })
        .unwrap();
    let first = reader.search_query(&q).unwrap();
    let next = reader.search_query(&q).unwrap();
    for (hits, n) in [(first, 100), (next, 101)] {
        assert_eq!(
            hits.events[0].item.event.id.as_str(),
            format!("chat:msg:{n}")
        );
        assert_eq!(hits.people[0].actor.id.as_str(), format!("U{n}"));
    }
    reader.cancel_when(|| true).unwrap();
    let armageddon_core::store::CallError::Store(armageddon_core::store::StoreError::Sqlite(error)) =
        reader.search_query(&q).unwrap_err()
    else {
        panic!("expected SQLite to stop the scan");
    };
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    assert!(SearchReader::open(&path).unwrap().search_query(&q).is_ok());
}
