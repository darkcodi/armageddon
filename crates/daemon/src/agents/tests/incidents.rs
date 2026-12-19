//! Triage and the matching report may commit in either order.
use super::*;
use crate::changes::Changes;
use crate::links::incidents::fixture::{fixture, push, scan, time};

struct Mark(Arc<Changes>);
impl crate::executor::Carry for Mark {
    fn carry(&self, out: armageddon_core::effects::Executed) {
        assert!(out.effects.is_empty());
        self.0.touch_workstreams(&out.workstreams);
    }
}

fn notified(changes: &Changes) -> bool {
    use std::task::{Context, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    std::pin::pin!(changes.incidents.notified())
        .poll(&mut cx)
        .is_ready()
}

#[test]
fn production_investigates_and_scripted_intake_alone_cannot_grant_a_session() {
    use crate::agents::Config;
    let unused = |_| panic!("the configuration check must not start drivers");
    for (config, observe, investigate) in [
        (Config::Production, true, true),
        (Config::Injected(Box::new(unused)), false, false),
        (Config::InjectedIncidents(Box::new(unused)), true, false),
        (Config::InjectedInvestigators(Box::new(unused)), true, true),
    ] {
        assert_eq!(config.incident_intake(), observe);
        assert_eq!(config.incident_sessions(), investigate);
    }
    // Investigating changes none of Production's other switches.
    let production = Config::Production;
    assert!(production.commitments() && production.fix_reads() && production.publish_moves());
    assert!(production.review_sessions());
}

/// Production's wall is the daemon's real timer: the system's clock and zone, and a wait
/// that ends once its time has come, as the system wall's did.
#[tokio::test]
async fn production_investigations_read_the_system_clock_and_zone() {
    let wall = super::super::agent_wall(Arc::new(crate::timer::SystemTimer), true);
    let before = jiff::Timestamp::now();
    let now = wall.now();
    assert!(before <= now && now <= jiff::Timestamp::now());
    assert_eq!(wall.tz(), jiff::tz::TimeZone::system());
    tokio::time::timeout(std::time::Duration::from_secs(5), wall.sleep_until(now))
        .await
        .unwrap();
    let soon = jiff::Timestamp::now() + jiff::SignedDuration::from_millis(50);
    tokio::time::timeout(std::time::Duration::from_secs(5), wall.sleep_until(soon))
        .await
        .unwrap();
    assert!(jiff::Timestamp::now() >= soon);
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
            scan(&mut s, &changes, 1);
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
            decisions: vec![],
        };
        api.record_triage(write.clone()).await.unwrap();
        let touched = changes.take_touched();
        assert_eq!(touched.len(), 1);
        assert_eq!(notified(&changes), first);
        let c = changes.clone();
        let current = store
            .call(move |s| {
                scan(s, &c, 1);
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
