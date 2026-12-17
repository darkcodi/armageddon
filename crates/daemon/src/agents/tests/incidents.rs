//! Triage and the matching report may commit in either order.
use super::*;
use crate::changes::Changes;
use armageddon_core::store::{Mode, Registration};
use serde_json::json;

struct Mark(Arc<Changes>);
impl crate::executor::Carry for Mark {
    fn carry(&self, out: armageddon_core::effects::Executed) {
        assert!(out.effects.is_empty());
        self.0.touch_workstreams(&out.workstreams);
    }
}

fn time(minute: u8) -> jiff::Timestamp {
    format!("2026-12-15T11:{minute:02}:00Z").parse().unwrap()
}

fn fixture() -> Store {
    let mut s = Store::open_in_memory().unwrap();
    let id: BridgeId = "splunk".try_into().unwrap();
    let url = "http://127.0.0.1:43210";
    s.insert_bridge(&Registration {
        id: id.clone(),
        name: "Ops".into(),
        enabled: true,
        removing: false,
        created_at: time(0).into(),
        mode: Mode::Url(url.parse().unwrap()),
    })
    .unwrap();
    let hello = serde_json::from_value(json!({
        "protocol":"1.0","system":"splunk","state":"ok","base_url":url,
        "bridge":{"name":"Private","version":"1"},
        "scopes":[{"id":"saved:checkout","label":"Checkout","kind":"search","interval_seconds":300}],
        "event_kinds":["alert.fired","query.threshold_breached","alert.resolved"],
        "action_kinds":[],"request_kinds":[{"kind":"search"}]
    })).unwrap();
    s.set_hello(&id, &hello, time(0)).unwrap();
    s.enable_incident_intake();
    s.begin_intake().unwrap();
    s
}

fn push(s: &mut Store, n: usize, kind: &str) -> i64 {
    let id = "splunk".try_into().unwrap();
    let events: Vec<_> = (0..n)
        .map(|i| {
            serde_json::from_value(json!({
        "id":format!("splunk:fired:{i}"),"kind":kind,"subject":format!("splunk:search:ops/{i}"),
        "scope":"saved:checkout","scan_id":"checkout","occurred_at":time(2),
        "fields":{"severity":"high","value":910,"threshold":800}
    })).unwrap()
        })
        .collect();
    s.ingest_events_with_changes(&id, &events, time(5))
        .unwrap()
        .through
        .unwrap()
}

fn scan(s: &mut Store, changes: &Changes) {
    let id = "splunk".try_into().unwrap();
    let report = serde_json::from_value(json!({
        "scan_id":"checkout","scope":"saved:checkout","status":"partial",
        "error":{"code":"unavailable","message":"Limited"},"events":1,
        "started_at":time(5),"finished_at":time(6),"window":{"from":time(0),"to":time(6)}
    }))
    .unwrap();
    let receipt = s.ingest_scans(&id, &[report], time(6)).unwrap();
    assert!(receipt.response.rejected.is_empty());
    changes.scanned(&id, &receipt);
}

fn notified(changes: &Changes) -> bool {
    use std::task::{Context, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    std::pin::pin!(changes.incidents.notified())
        .poll(&mut cx)
        .is_ready()
}

#[test]
fn triage_and_permission_deadlines_share_the_scan_clock() {
    use std::task::{Context, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let timer = Arc::new(crate::timer::ManualTimer::new(time(6)));
    let wall = super::super::agent_wall(timer.clone(), true);
    assert_eq!(wall.now(), time(6));
    let mut until = wall.sleep_until(time(7));
    assert!(until.as_mut().poll(&mut cx).is_pending());
    timer.advance(std::time::Duration::from_secs(60));
    assert_eq!(wall.now(), time(7));
    assert!(until.as_mut().poll(&mut cx).is_ready());
}

#[tokio::test]
async fn only_the_second_commit_wakes_the_investigator() {
    for first in [true, false] {
        let mut s = fixture();
        let seq = push(
            &mut s,
            1,
            if first {
                "alert.fired"
            } else {
                "query.threshold_breached"
            },
        );
        let changes = Arc::new(Changes::new());
        if first {
            scan(&mut s, &changes);
        }
        assert!(!notified(&changes));
        let (thread, store) = StoreThread::spawn(s, 8).unwrap();
        let mut api = CoreStore::with_changes(store.clone(), changes.clone());
        api.commitments = true;
        api.incident_carry = Some(Arc::new(Mark(changes.clone())));
        let write = TriageWrite {
            through: seq,
            at: time(6).into(),
            events: vec![],
            record: "{}".into(),
        };
        api.record_triage(write.clone()).await.unwrap();
        let touched = changes.take_touched();
        assert_eq!(touched.len(), 1);
        assert_eq!(notified(&changes), first);
        let c = changes.clone();
        let current = store
            .call(move |s| {
                scan(s, &c);
                let page = s.incident_work(None, 25).unwrap();
                assert_eq!(page.scanned, 1);
                Ok(s.incident_evidence(&page.keys[0], time(6))
                    .unwrap()
                    .unwrap()
                    .workstream)
            })
            .await
            .unwrap();
        assert!(touched.contains(&current));
        assert_eq!(notified(&changes), !first);
        assert!(api.record_triage(write).await.is_err());
        assert!(!notified(&changes));
        assert!(changes.take_touched().is_empty());
        drop((api, store));
        thread.join();
    }
}
