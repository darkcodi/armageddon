//! A zero-cost investigator run a stopped daemon left open stays open for its incident to
//! take back; every other run is charged at open as before.
use super::*;
use crate::fake::ManualWall;

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn open(role: Role, most: Option<Micros>, session: Option<&str>) -> Entry {
    Entry {
        reservation: Reservation {
            id: RunId::random(),
            role,
            most,
            at: ts("2027-01-10T10:00:00Z"),
            session: session.map(str::to_owned),
        },
        charge: None,
    }
}

async fn reopened(entries: &[Entry]) -> (Governor, Arc<MemoryLedger>) {
    let ledger = Arc::new(MemoryLedger::default());
    for e in entries {
        ledger.insert(e.clone());
    }
    let wall = ManualWall::new(ts("2027-01-10T11:00:00Z"), jiff::tz::TimeZone::UTC);
    let g = Governor::open(Limits::proposed(), ledger.clone(), Arc::new(wall))
        .await
        .unwrap();
    (g, ledger)
}

fn charge(ledger: &MemoryLedger, id: &RunId) -> Option<Charge> {
    ledger
        .entries()
        .into_iter()
        .find(|e| &e.reservation.id == id)
        .unwrap()
        .charge
}

/// As open() charges a run left open: its most (0), when it was reserved.
fn left() -> Charge {
    Charge {
        usd: 0,
        at: ts("2027-01-10T10:00:00Z"),
        failed: true,
        session_total: None,
        estimated: true,
    }
}

#[tokio::test]
async fn only_a_zero_cost_investigator_run_of_a_session_stays_open_until_charged() {
    let kept = open(Role::Investigator, Some(0), Some("s1"));
    let others = [
        open(Role::Investigator, Some(0), None),
        open(Role::Investigator, Some(5), Some("s2")),
        open(Role::Coder, Some(0), Some("s3")),
    ];
    let mut all = vec![kept.clone()];
    all.extend(others.iter().cloned());
    let (g, ledger) = reopened(&all).await;
    assert_eq!(charge(&ledger, &kept.reservation.id), None);
    for e in &others {
        let c = charge(&ledger, &e.reservation.id).unwrap();
        assert_eq!(c.usd, e.reservation.most.unwrap());
        assert!(c.failed && c.estimated && c.at == left().at);
    }
    g.charge_left_open().await.unwrap();
    assert_eq!(charge(&ledger, &kept.reservation.id), Some(left()));
    assert!(g.reclaim(&kept.reservation.id, "s1").is_none());
}

#[tokio::test]
async fn only_its_own_session_takes_a_run_back_and_only_once() {
    let kept = open(Role::Investigator, Some(0), Some("s1"));
    let (g, ledger) = reopened(std::slice::from_ref(&kept)).await;
    let id = &kept.reservation.id;
    assert!(g.reclaim(id, "s2").is_none());
    assert!(g.reclaim(&RunId::random(), "s1").is_none());
    let mut back = g.reclaim(id, "s1").unwrap();
    assert!(g.reclaim(id, "s1").is_none());
    // Taken back, charge_left_open leaves it to its incident.
    g.charge_left_open().await.unwrap();
    assert_eq!(charge(&ledger, id), None);
    let permit = back.admit().await.unwrap();
    assert_eq!(permit.id(), id);
    assert_eq!(g.status().roles[&Role::Investigator].running, 1);
    permit
        .finish(Outcome::Ran { cost: Some(0.0) })
        .await
        .unwrap();
    let c = charge(&ledger, id).unwrap();
    assert!(c.usd == 0 && !c.failed && !c.estimated);
}

#[tokio::test]
async fn a_run_taken_back_and_settled_costs_nothing_and_one_dropped_is_charged_as_left() {
    let settled = open(Role::Investigator, Some(0), Some("s1"));
    let dropped = open(Role::Investigator, Some(0), Some("s2"));
    let (g, ledger) = reopened(&[settled.clone(), dropped.clone()]).await;
    g.reclaim(&settled.reservation.id, "s1")
        .unwrap()
        .settle(true)
        .await
        .unwrap();
    let c = charge(&ledger, &settled.reservation.id).unwrap();
    assert_eq!(
        (c.usd, c.failed, c.estimated, c.at, c.session_total),
        (0, true, false, ts("2027-01-10T11:00:00Z"), Some(0))
    );
    drop(g.reclaim(&dropped.reservation.id, "s2").unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while charge(&ledger, &dropped.reservation.id).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(charge(&ledger, &dropped.reservation.id), Some(left()));
    assert_eq!(g.status().roles[&Role::Investigator].running, 0);
}

/// A governor over `ledger` as it stands, as the next start opens it, with one
/// investigator at once.
async fn one_at_once(ledger: &Arc<MemoryLedger>) -> Governor {
    let wall = ManualWall::new(ts("2027-01-10T11:00:00Z"), jiff::tz::TimeZone::UTC);
    let limits = Limits::proposed().with(Role::Investigator, Limit::new(1));
    Governor::open(limits, ledger.clone(), Arc::new(wall))
        .await
        .unwrap()
}

/// Admitted at once, or not within a moment.
async fn admitted(g: &Governor, session: &str) -> Option<Permit> {
    let wait = g.reserve_for(Role::Investigator, Some(0), Some(session.to_owned()));
    tokio::time::timeout(std::time::Duration::from_millis(50), wait)
        .await
        .ok()
        .map(Result::unwrap)
}

/// The daemon closing: the slot is free at once, the run stays open in the ledger, and the
/// next start keeps it for its incident.
#[tokio::test]
async fn a_run_left_open_frees_its_slot_and_stays_open_for_the_next_start() {
    let ledger = Arc::new(MemoryLedger::default());
    let g = one_at_once(&ledger).await;
    let permit = admitted(&g, "s1").await.unwrap();
    let id = permit.id().clone();
    assert!(admitted(&g, "s2").await.is_none());
    permit.leave_open();
    assert_eq!(g.status().roles[&Role::Investigator].running, 0);
    let other = admitted(&g, "s2").await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(charge(&ledger, &id), None);
    other.finish(Outcome::NothingRan).await.unwrap();
    let next = one_at_once(&ledger).await;
    assert_eq!(charge(&ledger, &id), None);
    let back = next.reclaim(&id, "s1").unwrap();
    back.settle(true).await.unwrap();
    assert_eq!(charge(&ledger, &id).unwrap().usd, 0);
}

/// A run taken back whose wait for a slot the daemon's closing gave up, then kept, stays
/// open for the next start to take back again.
#[tokio::test]
async fn a_run_taken_back_and_kept_while_it_waits_stays_open() {
    let kept = open(Role::Investigator, Some(0), Some("s1"));
    let ledger = Arc::new(MemoryLedger::default());
    ledger.insert(kept.clone());
    let id = &kept.reservation.id;
    let g = one_at_once(&ledger).await;
    let busy = admitted(&g, "s2").await.unwrap();
    let mut back = g.reclaim(id, "s1").unwrap();
    let wait = back.admit();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), wait)
            .await
            .is_err()
    );
    back.keep();
    busy.finish(Outcome::NothingRan).await.unwrap();
    // Anything spawned to charge it would have run by now.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(charge(&ledger, id), None);
    assert!(one_at_once(&ledger).await.reclaim(id, "s1").is_some());
}

/// Neither is a run dropped: it is charged as any run left open, as before.
#[tokio::test]
async fn a_permit_dropped_without_being_left_open_is_still_charged() {
    let ledger = Arc::new(MemoryLedger::default());
    let g = one_at_once(&ledger).await;
    let permit = admitted(&g, "s1").await.unwrap();
    let id = permit.id().clone();
    drop(permit);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while charge(&ledger, &id).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let c = charge(&ledger, &id).unwrap();
    assert!(c.usd == 0 && c.failed && c.estimated);
    assert!(one_at_once(&ledger).await.reclaim(&id, "s1").is_none());
}
