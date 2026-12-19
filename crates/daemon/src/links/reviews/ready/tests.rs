//! Real V32 state, a private offer channel in place of a reviewer. Removing
//! the mapping models V33's exclusion of a committed claim from Ready.
#![allow(clippy::unwrap_used, clippy::panic)]
use super::*;
use crate::changes::Changes;
use crate::store::StoreThread;
use crate::timer::ManualTimer;
use armageddon_agents::host::StoreError;
use armageddon_core::store::{Mode, Registration, ResultCheck, Store, TriageWrite};
use jiff::Timestamp;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

fn now() -> Timestamp {
    "2026-12-17T10:00:00Z".parse().unwrap()
}

// Leave both outcomes settled, ready for the acquisition writer's last step.
fn seed(s: &mut Store, name: &str, count: u32) -> Vec<ReviewId> {
    let bridge: BridgeId = name.try_into().unwrap();
    let url = "http://127.0.0.1:43210";
    s.insert_bridge(&Registration {
        id: bridge.clone(),
        name: name.into(),
        enabled: true,
        removing: false,
        created_at: now().into(),
        mode: Mode::Url(url.parse().unwrap()),
    })
    .unwrap();
    let hello = serde_json::from_value(json!({
        "protocol":"1.0","system":"gitlab","state":"ok","base_url":url,
        "bridge":{"name":"Private","version":"1"},
        "scopes":[{"id":"api","label":"API","kind":"project","interval_seconds":300}],
        "event_kinds":["change.review_requested"],
        "action_kinds":[{"kind":"change.comment","label":"Comment","preconditions":["change_head_sha"]}],
        "request_kinds":[{"kind":"object"},{"kind":"change.diff"}]
    })).unwrap();
    s.set_hello(&bridge, &hello, now()).unwrap();
    let mapping = serde_json::from_value(json!({
        "bridge":bridge, "revision":s.autonomy().unwrap().revision,
        "change":{"op":"connect","project":"gitlab:project:pay/api","directory":"/private/test"}
    }))
    .unwrap();
    s.apply_review_project(&mapping, Some([42; 32]), now())
        .unwrap();
    s.begin_intake().unwrap();
    let events:Vec<_>=(1..=count).map(|n|serde_json::from_value(json!({
        "id":format!("gitlab:note:{name}-{n}"),"scope":"api","subject":format!("gitlab:mr:pay/api!{n}"),
        "kind":"change.review_requested","occurred_at":now().to_string(),"actor":{"id":"sam","name":"Sam"}
    })).unwrap()).collect();
    let through = s
        .ingest_events_with_changes(&bridge, &events, now())
        .unwrap()
        .through
        .unwrap();
    let ids = s
        .record_triage_with_reviews(
            &TriageWrite {
                at: now().into(),
                through,
                events: vec![],
                record: "{}".into(),
                decisions: vec![],
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(ids.len(), count as usize);
    let deadline = now()
        .checked_add(jiff::SignedDuration::from_secs(60))
        .unwrap();
    let sha = "a".repeat(40);
    for &id in &ids {
        for kind in ["object", "change.diff"] {
            let ReviewStep::Dispatch(row) = s.advance_review(id, now(), deadline, 1).unwrap()
            else {
                panic!("expected {kind}")
            };
            assert_eq!(row.kind.as_str(), kind);
            let result = if kind == "object" {
                json!({"ref":row.params.get("ref"),"fields":{"state":"opened","head_sha":sha}})
            } else {
                json!({"base_sha":"b".repeat(40),"head_sha":sha,"files":[]})
            };
            let outcome=serde_json::from_value(json!({"request_id":row.id,"status":"completed","at":now().to_string(),"result":result})).unwrap();
            s.record_outcome(&bridge, &outcome, &ResultCheck::Valid, now())
                .unwrap();
        }
    }
    ids
}

fn ready(s: &mut Store, name: &str, count: u32) -> Vec<ReviewId> {
    let ids = seed(s, name, count);
    for &id in &ids {
        assert!(matches!(
            s.advance_review(id, now(), now(), 0).unwrap(),
            ReviewStep::Ready(_)
        ));
    }
    ids
}

type Reply = oneshot::Sender<Result<(), HostError>>;

struct Fixture {
    store: StoreHandle,
    changes: Arc<Changes>,
    clock: Arc<ManualTimer>,
    fresh: Arc<AtomicBool>,
    publication: watch::Sender<()>,
}

impl Fixture {
    fn new(s: Store) -> Self {
        let (_, store) = StoreThread::spawn(s, 8).unwrap();
        Self {
            store,
            changes: Arc::default(),
            clock: Arc::new(ManualTimer::new(now())),
            fresh: Arc::default(),
            publication: watch::Sender::new(()),
        }
    }

    fn runner(&self) -> Runner {
        let (tx, rx) = mpsc::channel(1);
        let clock = self.clock.clone();
        let fresh = self.fresh.clone();
        let store = self.store.clone();
        let changes = self.changes.clone();
        let publication = self.publication.subscribe();
        let task = tokio::spawn(async move {
            drive(
                &store,
                &changes.ready_reviews,
                publication,
                clock.as_ref(),
                |bridge| bridge.as_str() != "restored" || fresh.load(Ordering::SeqCst),
                move |key| {
                    let tx = tx.clone();
                    async move {
                        let (answer, reply) = oneshot::channel();
                        tx.send((key, answer)).await.unwrap();
                        reply.await.unwrap()
                    }
                },
            )
            .await;
        });
        Runner { task, rx }
    }

    async fn retire(&self, key: ReviewKey) {
        self.store
            .call(move |s| {
                s.set_bridge_enabled(&key.bridge, false, now())?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn sleeping(&self) {
        timeout(WAIT, async {
            while self.clock.sleepers() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

struct Runner {
    task: tokio::task::JoinHandle<()>,
    rx: mpsc::Receiver<(ReviewKey, Reply)>,
}
impl Runner {
    async fn next(&mut self) -> (ReviewKey, Reply) {
        timeout(WAIT, self.rx.recv()).await.unwrap().unwrap()
    }
    async fn quiet(&mut self) {
        assert!(
            timeout(Duration::from_millis(50), self.rx.recv())
                .await
                .is_err()
        );
    }
    async fn stop(self) {
        self.task.abort();
        assert!(
            timeout(WAIT, self.task)
                .await
                .unwrap()
                .unwrap_err()
                .is_cancelled()
        );
    }
}

#[tokio::test]
async fn busy_is_delayed_across_duplicate_wakes_then_resumes_after_the_busy_key() {
    let mut s = Store::open_in_memory().unwrap();
    let first = ready(&mut s, "first", 1).pop().unwrap();
    ready(&mut s, "restored", 50);
    let last = ready(&mut s, "last", 1).pop().unwrap();
    let f = Fixture::new(s);
    let mut r = f.runner();
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, first.sequence());
    answer.send(Err(HostError::Busy)).unwrap();
    f.sleeping().await;
    for _ in 0..5 {
        f.changes.ready_reviews.notify_one();
        f.publication.send_replace(());
    }
    r.quiet().await;
    f.clock.advance(MIN_DELAY);
    let (k, duplicate) = r.next().await;
    assert_eq!(k.sequence, last.sequence());
    duplicate.send(Ok(())).unwrap();
    // A duplicate successful offer on another page doesn't reset Busy.
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, first.sequence());
    answer.send(Err(HostError::Busy)).unwrap();
    f.sleeping().await;
    f.clock.advance(MIN_DELAY);
    r.quiet().await;
    f.clock.advance(MIN_DELAY);
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, last.sequence());
    f.retire(k).await;
    answer.send(Ok(())).unwrap();
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, first.sequence());
    f.retire(k).await;
    answer.send(Ok(())).unwrap();
    r.quiet().await;
    assert_eq!(f.clock.sleepers(), 0);
    r.stop().await;
}

#[tokio::test]
async fn published_after_a_full_page_and_lost_reply_never_repeat_a_claim() {
    let mut s = Store::open_in_memory().unwrap();
    ready(&mut s, "restored", 50);
    let last = ready(&mut s, "active", 1).pop().unwrap();
    let f = Fixture::new(s);
    let mut r = f.runner();
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, last.sequence());
    assert_eq!(k.bridge.as_str(), "active");
    assert_eq!(k.change.as_str(), "gitlab:mr:pay/api!1");
    f.retire(k).await;
    f.fresh.store(true, Ordering::SeqCst);
    f.publication.send_replace(());
    answer
        .send(Err(HostError::Store(StoreError::Failed("lost".into()))))
        .unwrap();
    let (k, answer) = r.next().await;
    assert_eq!(k.bridge.as_str(), "restored");
    f.retire(k).await;
    answer.send(Ok(())).unwrap();
    f.changes.ready_reviews.notify_one();
    r.quiet().await;
    assert_eq!(f.clock.sleepers(), 0);
    r.stop().await;
    let mut restart = f.runner();
    restart.quiet().await;
    restart.stop().await;
}

#[tokio::test]
async fn startup_finds_ready_without_a_wake_and_stopping_drops_only_the_reply() {
    let mut s = Store::open_in_memory().unwrap();
    let id = ready(&mut s, "active", 1).pop().unwrap();
    let f = Fixture::new(s);
    let mut r = f.runner();
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, id.sequence());
    r.stop().await;
    assert!(answer.is_closed());
    let mut r = f.runner();
    let (k, answer) = r.next().await;
    assert_eq!(k.sequence, id.sequence());
    f.retire(k).await;
    r.stop().await;
    assert!(answer.is_closed());
    let mut restart = f.runner();
    restart.quiet().await;
    restart.stop().await;
}

#[tokio::test]
async fn only_the_transition_wakes_even_when_the_writer_loses_its_waiter() {
    let mut s = Store::open_in_memory().unwrap();
    let id = seed(&mut s, "active", 1).pop().unwrap();
    let f = Fixture::new(s);
    let changes = f.changes.clone();
    let store = f.store.clone();
    let (tx, rx) = oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let task = tokio::spawn(async move {
        store
            .call(move |s| {
                tx.send(()).unwrap();
                hold.recv_timeout(WAIT).unwrap();
                super::super::advance_work(s, None, now(), 1, &Notify::new(), &changes).unwrap();
                Ok(())
            })
            .await
    });
    timeout(WAIT, rx).await.unwrap().unwrap();
    task.abort();
    let _ = task.await;
    release.send(()).unwrap();
    timeout(WAIT, f.changes.ready_reviews.notified())
        .await
        .unwrap();
    assert!(key(&f.store, id, now()).await.unwrap().is_some());
    let changes = f.changes.clone();
    f.store
        .call(move |s| {
            assert!(
                super::super::advance_work(s, None, now(), 1, &Notify::new(), &changes)
                    .unwrap()
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        timeout(
            Duration::from_millis(50),
            f.changes.ready_reviews.notified()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn unclaimed_store_errors_back_off_to_a_cap_and_stop_after_claim() {
    let mut s = Store::open_in_memory().unwrap();
    let id = ready(&mut s, "active", 1).pop().unwrap();
    let f = Fixture::new(s);
    let mut r = f.runner();
    let mut delay = MIN_DELAY;
    for _ in 0..10 {
        let (k, reply) = r.next().await;
        assert_eq!(k.sequence, id.sequence());
        reply
            .send(Err(HostError::Store(StoreError::Failed(
                "unavailable".into(),
            ))))
            .unwrap();
        f.sleeping().await;
        f.changes.ready_reviews.notify_one();
        f.clock.advance(delay - Duration::from_millis(1));
        r.quiet().await;
        f.clock.advance(Duration::from_millis(1));
        delay = (delay * 2).min(MAX_DELAY);
    }
    let (k, reply) = r.next().await;
    f.retire(k).await;
    reply.send(Ok(())).unwrap();
    r.quiet().await;
    assert_eq!(f.clock.sleepers(), 0);
    r.stop().await;
}
