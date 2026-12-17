//! The command palette and its section pages on the daemon's Unix socket.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::time::Duration;

use armageddon_core::store::Store;
use armageddon_proto::local_api::search::{SearchHits, Section};
use armageddon_proto::local_api::{Capability, Method};
use armageddon_proto::{BridgeId, Event, PerItem};
use common::api::{Client, Harness, Options, SECOND};
use serde_json::{Value, json};

fn ingest(store: &mut Store, n: u32, word: &str) {
    put(store, "chat", n, word, false);
}

fn put(store: &mut Store, bridge: &str, n: u32, word: &str, deleted: bool) {
    let event: Event = serde_json::from_value(json!({
        "id":format!("chat:msg:{n}"),"kind":"message.channel","occurred_at":"2026-12-15T10:30:00Z",
        "scope":"general","subject":format!("chat:msg:{n}"),"text":word,
        "actor":{"id":"U1","name":word},"raw":{"ignored":"private"},"deleted":deleted
    }))
    .unwrap();
    let at = event.occurred_at.as_jiff();
    let (response, _) = store
        .ingest_events(
            &BridgeId::try_from(bridge).unwrap(),
            &[PerItem::Valid(event)],
            at,
        )
        .unwrap();
    assert!(response.rejected.is_empty());
}

async fn search(client: &mut Client, params: Value) -> SearchHits {
    serde_json::from_value(client.ok("search.query", params).await).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cited_event_requires_the_exact_bridge_id_and_live_revision() {
    let h = Harness::start(Options::default()).await;
    h.daemon()
        .store()
        .call(|store| {
            ingest(store, 1, "Original");
            put(store, "other", 1, "Different", false);
            ingest(store, 2, "Neighbour");
            Ok(())
        })
        .await
        .unwrap();
    let mut c = h.client("armctl").await;
    let get = "events.get";
    let at = |bridge: &str, revision: u32| json!({"bridge":bridge,"id":"chat:msg:1","revision":revision});
    let original = c.ok(get, at("chat", 1)).await;
    assert_eq!(original["bridge"], "chat");
    assert_eq!(original["event"]["id"], "chat:msg:1");
    assert_eq!(original["event"]["text"], "Original");
    assert_eq!(original["revision"], 1);
    assert!(original["event"].get("raw").is_none());
    assert_eq!(
        c.ok(get, at("other", 1)).await["event"]["text"],
        "Different"
    );
    assert_eq!(c.err(get, at("missing", 1)).await["code"], "not_found");
    let bad = c.err(get, at("chat", 0)).await;
    assert_eq!(bad["code"], "invalid_params");
    assert_eq!(bad["path"], "revision");
    let absent = json!({"bridge":"chat","id":"chat:msg:9","revision":1});
    assert_eq!(c.err(get, absent).await["code"], "not_found");
    h.daemon()
        .store()
        .call(|store| {
            ingest(store, 1, "Edited");
            Ok(())
        })
        .await
        .unwrap();
    let changed = c.err(get, at("chat", 1)).await;
    assert_eq!(changed["code"], "conflict");
    assert!(!changed.to_string().contains("Edited"));
    let current = c.ok(get, at("chat", 2)).await;
    assert_eq!(current["revision"], 2);
    assert_eq!(current["event"]["text"], "Edited");
    h.daemon()
        .store()
        .call(|store| {
            put(store, "chat", 1, "Edited", true);
            Ok(())
        })
        .await
        .unwrap();
    for revision in [2, 3] {
        let gone = c.err(get, at("chat", revision)).await;
        assert_eq!(gone["code"], "not_found");
        assert!(!gone.to_string().contains("Edited"));
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_capability_after_hello_including_armctl() {
    let h = Harness::start(Options {
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    })
    .await;
    assert_eq!(Method::Search.capability(), Capability::Read);
    let mut client = Client::connect(&h.socket).await;
    let q = json!({"text":"refund"});
    assert_eq!(
        client.err("search.query", q.clone()).await["code"],
        "hello_required"
    );
    let hello = client.hello("armctl").await;
    assert_eq!(hello["result"]["capabilities"], json!(["read", "operate"]));
    assert_eq!(search(&mut client, q).await, SearchHits::default());
    assert_eq!(
        client.err("proposals.approve", json!({})).await["code"],
        "forbidden"
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn app_pages_the_same_snapshot_fields_and_sees_refusals_at_their_paths() {
    let h = Harness::start(Options::default()).await;
    h.daemon()
        .store()
        .call(|store| {
            for n in 1..=3 {
                ingest(store, n, "Café");
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut app = h.app().await;
    let palette = search(&mut app, json!({"text":"café","limit":1})).await;
    assert_eq!(palette.more, [Section::Events]);
    assert!(palette.next.is_none());
    assert_eq!(palette.people[0].actor.name, "Café");
    let mut q = json!({"text":"cafe","section":"events","bridge":"chat","limit":2});
    let first = search(&mut app, q.clone()).await;
    assert_eq!(first.events.len(), 2);
    assert!(first.events[0].item.event.raw.is_none());
    assert_eq!(first.events[0].matched, ["Café"]);
    assert!(first.people.is_empty());
    q["before"] = json!(first.next.unwrap());
    let last = search(&mut app, q.clone()).await;
    assert!(last.more.is_empty() && last.next.is_none());
    assert_eq!(last.events.len(), 1);
    assert_eq!(last.events[0].item.event.id.as_str(), "chat:msg:1");
    q["bridge"] = json!("other");
    for (params, path) in [
        (q, "before"),
        (json!({"text":"   "}), "text"),
        (json!({"text":"x","section":"unknown"}), "section"),
        (
            json!({"text":"x","from":"2026-12-16T00:00:00Z","to":"2026-12-15T00:00:00Z"}),
            "to",
        ),
        (json!({"text":"x","before":"bogus"}), "before"),
    ] {
        let e = app.err("search.query", params).await;
        assert_eq!(e["code"], "invalid_params", "{e}");
        assert_eq!(e["path"], path, "{e}");
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_socket_search_bypasses_the_writer_queue_and_sees_each_commit() {
    let h = Harness::start(Options::default()).await;
    let mut client = h.app().await;
    let (ready, held) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let writer = h.daemon().store().clone();
    let job = tokio::spawn(async move {
        writer
            .call(move |store| {
                ingest(store, 1, "refund first");
                ready.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(15)).unwrap();
                ingest(store, 1, "refund second");
                Ok(())
            })
            .await
            .unwrap();
    });
    tokio::time::timeout(5 * SECOND, held)
        .await
        .unwrap()
        .unwrap();
    let q = json!({"text":"refund"});
    let first = tokio::time::timeout(5 * SECOND, search(&mut client, q.clone()))
        .await
        .unwrap();
    release.send(()).unwrap();
    job.await.unwrap();
    let second = search(&mut client, q).await;
    for (hits, word) in [(first, "refund first"), (second, "refund second")] {
        assert_eq!(hits.people[0].actor.name, word);
        assert_eq!(
            hits.events[0].item.event.text.as_ref().unwrap().as_str(),
            word
        );
    }
    h.stop_now().await;
}

/// A client can finish sending and still read every complete call's answer.
#[tokio::test]
async fn a_write_half_close_keeps_both_search_answers() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let h = Harness::start(Options::default()).await;
    let mut socket = UnixStream::connect(&h.socket).await.unwrap();
    let requests=br#"{"id":1,"method":"hello","params":{"client":"armctl","client_version":"test","api_version":1}}
{"id":2,"method":"events.search","params":{"text":"refund"}}
{"id":3,"method":"search.query","params":{"text":"refund"}}
"#;
    socket.write_all(requests).await.unwrap();
    socket.shutdown().await.unwrap();
    let mut lines = BufReader::new(socket).lines();
    let mut ids = Vec::new();
    tokio::time::timeout(5 * SECOND, async {
        for _ in 0..3 {
            let Some(line) = lines.next_line().await.unwrap() else {
                break;
            };
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert!(reply.get("result").is_some(), "{reply}");
            ids.push(reply["id"].as_u64().unwrap());
        }
        assert!(lines.next_line().await.unwrap().is_none());
    })
    .await
    .unwrap();
    h.stop_now().await;
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3]);
}
