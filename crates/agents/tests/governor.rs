//! The governor on a fake clock and a ledger in memory: what may start, when, and what
//! each run is charged.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use armageddon_agents::fake::{FakeInference, FakeRuntime, ManualWall, Script, Step};
use armageddon_agents::governor::{
    Admit, Charge, Entry, GovernedInference, GovernedRuntime, Governor, Ledger, LedgerError, Limit,
    Limits, MemoryLedger, Outcome, Permit, Refused, Reservation, RunId, Status, Ticket, Waiting,
};
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::{
    AgentEvent, AgentKind, AgentRuntime, Budget, Inference, InferenceError, InferenceRequest,
    RunResult, RuntimeError, SubagentCapability,
};
use common::*;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

fn cet() -> TimeZone {
    TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
}

fn est() -> TimeZone {
    TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn usd(x: f64) -> Budget {
    Budget::usd(x).unwrap()
}

const ALL_KINDS: [AgentKind; 3] = [AgentKind::Categorizer, AgentKind::Lead, AgentKind::Subagent];

/// Each role 2 at once and $10 a day; the total 6 and $25.
fn roomy() -> Limits {
    ALL_KINDS
        .iter()
        .fold(Limits::new(Limit::new(6).per_day(25.0)), |l, r| {
            l.with(*r, Limit::new(2).per_day(10.0))
        })
}

struct World {
    gov: Governor,
    ledger: MemoryLedger,
    wall: ManualWall,
}

async fn world_with(limits: Limits, ledger: MemoryLedger, wall: ManualWall) -> World {
    let gov = Governor::open(limits, Arc::new(ledger.clone()), Arc::new(wall.clone()))
        .await
        .unwrap();
    World { gov, ledger, wall }
}

/// Noon on a winter's day in CET.
async fn world(limits: Limits) -> World {
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    world_with(limits, MemoryLedger::default(), wall).await
}

impl World {
    async fn permit(&self, role: AgentKind, most: f64) -> Permit {
        w(self.gov.permit(role, Some(usd(most)))).await.unwrap()
    }

    /// Asks for a permit in a task of its own.
    fn ask(&self, role: AgentKind, most: f64) -> JoinHandle<Result<Permit, Refused>> {
        let gov = self.gov.clone();
        tokio::spawn(async move { gov.permit(role, Some(usd(most))).await })
    }

    fn status(&self) -> Status {
        self.gov.status()
    }

    fn spent(&self, role: AgentKind) -> f64 {
        self.status().roles[&role].spent_usd
    }

    fn queued(&self) -> usize {
        self.status().queue.len()
    }
}

/// Lets every task that can run, run.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
}

/// Waits for `cond`, failing the test after [`BOUND`].
async fn eventually(what: &str, cond: impl Fn() -> bool) {
    within(BOUND, what, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
}

async fn waiting<T>(h: &JoinHandle<T>) {
    settle().await;
    assert!(!h.is_finished(), "it should still be waiting");
}

async fn ran(p: Permit, cost: f64) {
    w(p.finish(Outcome::Ran { cost: Some(cost) }))
        .await
        .unwrap();
}

// ---------------------------------------------------------------- at once

#[tokio::test]
async fn two_at_once_in_a_role_lets_a_third_wait_until_one_finishes() {
    let x = world(roomy()).await;
    let a = x.permit(AgentKind::Lead, 0.1).await;
    let _b = x.permit(AgentKind::Lead, 0.1).await;
    let c = x.ask(AgentKind::Lead, 0.1);
    waiting(&c).await;
    let s = x.status();
    assert_eq!(s.roles[&AgentKind::Lead].running, 2);
    assert_eq!(s.queue.len(), 1);
    assert_eq!(s.queue[0].waiting, Waiting::Slots);
    ran(a, 0.05).await;
    let c = w(c).await.unwrap().unwrap();
    assert_eq!(c.role(), AgentKind::Lead);
    assert_eq!(x.status().roles[&AgentKind::Lead].running, 2);
}

#[tokio::test]
async fn the_total_holds_across_roles() {
    let x = world(roomy().with_total(Limit::new(2).per_day(25.0))).await;
    let a = x.permit(AgentKind::Lead, 0.1).await;
    let _b = x.permit(AgentKind::Categorizer, 0.1).await;
    let c = x.ask(AgentKind::Subagent, 0.1);
    waiting(&c).await;
    assert_eq!(x.status().total.running, 2);
    ran(a, 0.0).await;
    w(c).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_role_whose_day_is_spent_holds_up_no_other_role() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(2).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    // Summarize asked after, and starts at once.
    let s = x.permit(AgentKind::Lead, 0.1).await;
    assert_eq!(s.role(), AgentKind::Lead);
    assert!(matches!(
        x.status().queue[0].waiting,
        Waiting::RoleDay { .. }
    ));
}

#[tokio::test]
async fn a_role_is_first_in_first_out() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1).per_day(1.0))).await;
    let first = x.permit(AgentKind::Lead, 0.1).await;
    let a = x.ask(AgentKind::Lead, 0.1);
    settle().await;
    let b = x.ask(AgentKind::Lead, 0.1);
    waiting(&b).await;
    ran(first, 0.1).await;
    let a = w(a).await.unwrap().unwrap();
    waiting(&b).await;
    ran(a, 0.1).await;
    w(b).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_small_run_never_overtakes_its_roles_head() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(3).per_day(1.0))).await;
    ran(x.permit(AgentKind::Lead, 0.8).await, 0.8).await;
    let big = x.ask(AgentKind::Lead, 0.5);
    settle().await;
    // Would fit, but the head asked first.
    let small = x.ask(AgentKind::Lead, 0.1);
    waiting(&small).await;
    let q = x.status().queue;
    assert!(matches!(q[0].waiting, Waiting::RoleDay { .. }));
    assert_eq!(q[1].waiting, Waiting::Behind);
    big.abort();
    w(small).await.unwrap().unwrap();
}

// ---------------------------------------------------------------- the day

#[tokio::test]
async fn a_spent_day_waits_until_local_midnight_and_not_a_second_before() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    let midnight = ts("2027-01-11T00:00:00+01:00");
    assert_eq!(x.wall.next_wake(), Some(midnight));
    match x.status().queue[0].waiting {
        Waiting::RoleDay { next_at } => assert_eq!(next_at, midnight),
        other => panic!("{other:?}"),
    }
    x.wall.set(ts("2027-01-10T23:59:59+01:00"));
    waiting(&t).await;
    x.wall.set(midnight);
    w(t).await.unwrap().unwrap();
    assert_eq!(x.spent(AgentKind::Categorizer), 0.0);
}

#[tokio::test]
async fn a_charge_at_23_59_59_counts_that_day_and_not_the_next() {
    let x = world(roomy()).await;
    x.wall.set(ts("2027-01-10T23:59:59+01:00"));
    ran(x.permit(AgentKind::Lead, 0.5).await, 0.5).await;
    assert_eq!(x.spent(AgentKind::Lead), 0.5);
    x.wall.set(ts("2027-01-11T00:00:01+01:00"));
    assert_eq!(x.spent(AgentKind::Lead), 0.0);
    assert_eq!(x.status().day, jiff::civil::date(2027, 1, 11));
}

/// The day a spent role waits out, from `from` (local) to the next local midnight `turn`.
async fn waits_out(tz: TimeZone, from: &str, turn: &str) {
    let wall = ManualWall::new(ts(from), tz);
    let x = world_with(
        roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0)),
        MemoryLedger::default(),
        wall,
    )
    .await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    let turn = ts(turn);
    assert_eq!(x.wall.next_wake(), Some(turn));
    x.wall.set(
        turn.checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap(),
    );
    waiting(&t).await;
    x.wall.set(turn);
    w(t).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_23_hour_day_turns_at_local_midnight() {
    // CET moves to CEST at 02:00 on 2027-03-28: that day is 23 hours long.
    waits_out(
        cet(),
        "2027-03-28T23:30:00+02:00",
        "2027-03-29T00:00:00+02:00",
    )
    .await;
}

#[tokio::test]
async fn a_25_hour_day_turns_at_local_midnight() {
    // And back at 03:00 on 2027-10-31: 25 hours.
    waits_out(
        cet(),
        "2027-10-31T23:30:00+01:00",
        "2027-11-01T00:00:00+01:00",
    )
    .await;
}

#[tokio::test]
async fn a_midnight_that_doesnt_exist_turns_the_day_at_the_first_instant_that_does() {
    // Summer time starts at 24:00 on the first Saturday of September: on Sunday
    // 2027-09-05 the clocks go from 23:59:59 -03 to 01:00 -02, and there is no midnight.
    let tz = TimeZone::posix("<-03>3<-02>,M9.1.6/24,M4.1.6/24").unwrap();
    waits_out(tz, "2027-09-04T23:00:00-03:00", "2027-09-05T01:00:00-02:00").await;
}

#[tokio::test]
async fn a_waiter_recomputes_its_midnight_each_time_it_wakes() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    x.wall.set(ts("2027-01-10T23:00:00+01:00"));
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    // The person flies to New York: it is 17:00 there, still the 10th.
    x.wall.set_tz(est());
    x.wall.set(ts("2027-01-11T00:00:00+01:00"));
    waiting(&t).await;
    let ny_midnight = ts("2027-01-11T00:00:00-05:00");
    assert_eq!(x.wall.next_wake(), Some(ny_midnight));
    x.wall.set(ny_midnight);
    w(t).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_run_bigger_than_a_day_is_refused_at_once() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Categorizer, Some(usd(1.5))))
            .await
            .unwrap_err(),
        Refused::MoreThanADay
    );
    let x = world(roomy().with_total(Limit::new(6).per_day(5.0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Subagent, Some(usd(6.0))))
            .await
            .unwrap_err(),
        Refused::MoreThanADay
    );
    assert_eq!(x.status().total.reserved_usd, 0.0);
}

#[tokio::test]
async fn a_role_turned_off_is_refused() {
    let x = world(roomy().with(AgentKind::Subagent, Limit::new(0).per_day(10.0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Subagent, Some(usd(1.0))))
            .await
            .unwrap_err(),
        Refused::Off
    );
}

#[tokio::test]
async fn new_limits_admit_what_now_fits_and_refuse_what_never_will() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.5);
    waiting(&t).await;
    x.gov
        .set_limits(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(2.0)));
    let p = w(t).await.unwrap().unwrap();
    let u = x.ask(AgentKind::Categorizer, 0.5);
    waiting(&u).await;
    x.gov
        .set_limits(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(0.4)));
    assert_eq!(w(u).await.unwrap().unwrap_err(), Refused::MoreThanADay);
    drop(p);
}

// ---------------------------------------------------------------- no cap

/// Asks for a permit with no budget, in a task of its own.
fn ask_unbudgeted(x: &World, role: AgentKind) -> JoinHandle<Result<Permit, Refused>> {
    let gov = x.gov.clone();
    tokio::spawn(async move { gov.permit(role, None).await })
}

#[tokio::test]
async fn the_proposed_limits_keep_the_slots_and_set_no_cap() {
    let l = Limits::proposed();
    assert_eq!(l.total, Limit::new(8));
    let at_once: Vec<(AgentKind, u32)> = ALL_KINDS.iter().map(|r| (*r, l.of(*r).at_once)).collect();
    assert_eq!(
        at_once,
        [
            (AgentKind::Categorizer, 1),
            (AgentKind::Lead, 6),
            (AgentKind::Subagent, 4),
        ]
    );
    for r in ALL_KINDS {
        assert_eq!(l.of(r).per_day, None, "{r:?}");
    }
}

#[tokio::test]
async fn with_no_cap_a_run_of_any_cost_starts_and_none_waits_on_money() {
    let x = world(Limits::proposed()).await;
    // A run with no budget, and one with a budget past any cap there was.
    let a = w(x.gov.permit(AgentKind::Lead, None)).await.unwrap();
    let b = w(x.gov.permit(AgentKind::Lead, Some(usd(1000.0))))
        .await
        .unwrap();
    assert_eq!((a.most(), b.most()), (None, Some(1_000_000_000)));
    ran(a, 400.0).await;
    ran(b, 999.0).await;
    assert_eq!(x.spent(AgentKind::Lead), 1399.0);
    // Spending that much stops nothing.
    let c = w(x.gov.permit(AgentKind::Lead, Some(usd(1000.0))))
        .await
        .unwrap();
    let s = x.status();
    assert_eq!(s.roles[&AgentKind::Lead].per_day_usd, None);
    assert_eq!(s.total.per_day_usd, None);
    assert_eq!(s.roles[&AgentKind::Lead].reserved_usd, 1000.0);
    drop(c);
}

#[tokio::test]
async fn with_no_cap_runs_still_wait_for_a_slot() {
    let x = world(Limits::proposed()).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(w(x.gov.permit(AgentKind::Subagent, None)).await.unwrap());
    }
    let t = ask_unbudgeted(&x, AgentKind::Subagent);
    waiting(&t).await;
    assert_eq!(x.status().queue[0].waiting, Waiting::Slots);
    assert_eq!(x.status().queue[0].most_usd, None);
    ran(held.pop().unwrap(), 0.1).await;
    w(t).await.unwrap().unwrap();
}

#[tokio::test]
async fn with_no_cap_the_ledger_keeps_what_each_run_cost() {
    let x = world(Limits::proposed()).await;
    let p = w(x.gov.permit(AgentKind::Lead, None)).await.unwrap();
    ran(p, 0.42).await;
    let p = w(x.gov.permit(AgentKind::Lead, None)).await.unwrap();
    w(p.finish(Outcome::Ran { cost: None })).await.unwrap();
    let p = w(x.gov.permit(AgentKind::Lead, None)).await.unwrap();
    drop(p);
    settle().await;
    let e = x.ledger.entries();
    assert_eq!(e.len(), 3);
    assert!(e.iter().all(|e| e.reservation.most.is_none()));
    let charged: Vec<(u64, bool, bool)> = e
        .iter()
        .map(|e| {
            let c = e.charge.unwrap();
            (c.usd, c.failed, c.estimated)
        })
        .collect();
    // What it reported; then nothing reported, so 0 marked estimated; then dropped.
    assert_eq!(
        charged,
        [(420_000, false, false), (0, false, true), (0, true, true)]
    );
    assert_eq!(x.spent(AgentKind::Lead), 0.42);
}

#[tokio::test]
async fn a_charge_not_reported_is_marked_estimated_with_a_budget_too() {
    let x = world(roomy()).await;
    let p = x.permit(AgentKind::Lead, 0.4).await;
    w(p.finish(Outcome::Ran { cost: None })).await.unwrap();
    let p = x.permit(AgentKind::Lead, 0.4).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    let c: Vec<(u64, bool)> = x
        .ledger
        .entries()
        .iter()
        .map(|e| (e.charge.unwrap().usd, e.charge.unwrap().estimated))
        .collect();
    assert_eq!(c, [(400_000, true), (0, false)]);
}

#[tokio::test]
async fn under_a_daily_cap_a_run_must_have_a_budget() {
    // The role's cap, or the total's alone.
    for limits in [
        Limits::proposed().with(AgentKind::Lead, Limit::new(3).per_day(5.0)),
        Limits::proposed().with_total(Limit::new(6).per_day(25.0)),
    ] {
        let x = world(limits).await;
        assert_eq!(
            w(x.gov.permit(AgentKind::Lead, None)).await.unwrap_err(),
            Refused::NoBudget
        );
        assert_eq!(x.status().total.reserved_usd, 0.0);
        w(x.gov.permit(AgentKind::Lead, Some(usd(1.0))))
            .await
            .unwrap();
    }
    // Another role's cap is not this one's.
    let x = world(Limits::proposed().with(AgentKind::Subagent, Limit::new(1).per_day(5.0))).await;
    w(x.gov.permit(AgentKind::Lead, None)).await.unwrap();
}

#[tokio::test]
async fn a_cap_set_later_refuses_a_waiting_run_with_no_budget() {
    let x = world(Limits::proposed()).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(w(x.gov.permit(AgentKind::Subagent, None)).await.unwrap());
    }
    let t = ask_unbudgeted(&x, AgentKind::Subagent);
    waiting(&t).await;
    x.gov
        .set_limits(Limits::proposed().with(AgentKind::Subagent, Limit::new(4).per_day(15.0)));
    assert_eq!(w(t).await.unwrap().unwrap_err(), Refused::NoBudget);
    drop(held);
}

#[tokio::test]
async fn new_limits_refuse_every_waiter_that_can_never_start_not_only_the_head() {
    let x = world(Limits::proposed()).await;
    let mut held = Vec::new();
    for _ in 0..6 {
        held.push(w(x.gov.permit(AgentKind::Lead, None)).await.unwrap());
    }
    let a = x.ask(AgentKind::Lead, 0.5);
    waiting(&a).await;
    let b = ask_unbudgeted(&x, AgentKind::Lead);
    waiting(&b).await;
    x.gov
        .set_limits(Limits::proposed().with_total(Limit::new(8).per_day(25.0)));
    // B, behind A, is refused at once; A still waits for a slot.
    assert_eq!(w(b).await.unwrap().unwrap_err(), Refused::NoBudget);
    waiting(&a).await;
    let q = x.status().queue;
    assert_eq!(q.len(), 1);
    assert_eq!((q[0].most_usd, q[0].waiting), (Some(0.5), Waiting::Slots));
    drop(held.pop());
    w(a).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_lower_cap_refuses_a_waiter_over_it_behind_the_head() {
    let capped = |usd| Limits::proposed().with(AgentKind::Lead, Limit::new(3).per_day(usd));
    let x = world(capped(10.0)).await;
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(x.permit(AgentKind::Lead, 0.1).await);
    }
    let a = x.ask(AgentKind::Lead, 0.5);
    waiting(&a).await;
    let c = x.ask(AgentKind::Lead, 5.0);
    waiting(&c).await;
    x.gov.set_limits(capped(2.0));
    assert_eq!(w(c).await.unwrap().unwrap_err(), Refused::MoreThanADay);
    waiting(&a).await;
    assert_eq!(x.status().queue.len(), 1);
    drop(held);
}

#[tokio::test]
async fn a_restart_charges_a_run_with_no_budget_left_open_0_estimated() {
    let ledger = MemoryLedger::default();
    ledger.insert(Entry {
        reservation: Reservation {
            id: RunId::random(),
            role: AgentKind::Subagent,
            most: None,
            at: ts("2027-01-10T11:00:00+01:00"),
            session: None,
        },
        charge: None,
    });
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    let x = world_with(Limits::proposed(), ledger, wall).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed, c.estimated), (0, true, true));
    assert_eq!(x.status().roles[&AgentKind::Subagent].failed, 1);
}

#[test]
fn a_charge_written_before_estimated_reads_as_not_estimated() {
    let c: Charge = serde_json::from_value(
        json!({"usd": 5, "at": "2027-01-10T11:00:00Z", "failed": false, "session_total": null}),
    )
    .unwrap();
    assert!(!c.estimated);
}

// ---------------------------------------------------------------- charging

#[tokio::test]
async fn ten_runs_of_ten_cents_fit_a_dollar_and_an_eleventh_waits() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    for _ in 0..10 {
        ran(x.permit(AgentKind::Categorizer, 0.1).await, 0.1).await;
    }
    assert_eq!(x.spent(AgentKind::Categorizer), 1.0);
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    t.abort();
}

#[tokio::test]
async fn a_run_over_its_most_is_charged_all_it_cost() {
    let x = world(roomy()).await;
    ran(x.permit(AgentKind::Lead, 0.1).await, 0.3).await;
    assert_eq!(x.spent(AgentKind::Lead), 0.3);
    let e = &x.ledger.entries()[0];
    assert_eq!(e.charge.unwrap().usd, 300_000);
}

#[tokio::test]
async fn a_run_with_no_usable_cost_is_charged_its_most() {
    for cost in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-0.01)] {
        let x = world(roomy()).await;
        let p = x.permit(AgentKind::Lead, 0.4).await;
        w(p.finish(Outcome::Ran { cost })).await.unwrap();
        assert_eq!(x.spent(AgentKind::Lead), 0.4, "{cost:?}");
    }
}

#[tokio::test]
async fn a_run_that_never_ran_is_charged_nothing_and_counted_failed() {
    let x = world(roomy()).await;
    let p = x.permit(AgentKind::Lead, 0.4).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    let p = x.permit(AgentKind::Lead, 0.4).await;
    w(p.finish(Outcome::Failed { cost: Some(0.02) }))
        .await
        .unwrap();
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.spent_usd, u.failed, u.running), (0.02, 2, 0));
    assert_eq!(x.status().total.failed, 2);
}

/// A ledger whose writes wait for the test to let them through.
#[derive(Clone, Default)]
struct Gated {
    inner: MemoryLedger,
    gate: Arc<Notify>,
    hold_reserve: Arc<std::sync::atomic::AtomicBool>,
    hold_charge: Arc<std::sync::atomic::AtomicBool>,
}

impl Ledger for Gated {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            let res = self.inner.reserve(r).await;
            if self.hold_reserve.load(Ordering::SeqCst) {
                self.gate.notified().await;
            }
            res
        })
    }

    fn charge(&self, id: RunId, c: Charge) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            if self.hold_charge.load(Ordering::SeqCst) {
                self.gate.notified().await;
            }
            self.inner.charge(id, c).await
        })
    }

    fn since(&self, from: Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>> {
        self.inner.since(from)
    }

    fn session_total(&self, session: String) -> BoxFuture<'_, Result<Option<u64>, LedgerError>> {
        self.inner.session_total(session)
    }
}

async fn gated(limits: Limits) -> (Governor, Gated) {
    let (gov, g, _) = gated_with_wall(limits).await;
    (gov, g)
}

async fn gated_with_wall(limits: Limits) -> (Governor, Gated, ManualWall) {
    let g = Gated::default();
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    let gov = Governor::open(limits, Arc::new(g.clone()), Arc::new(wall.clone()))
        .await
        .unwrap();
    (gov, g, wall)
}

#[tokio::test]
async fn a_finished_runs_slot_frees_only_once_its_charge_is_written() {
    let (gov, g) = gated(roomy()).await;
    let p = w(gov.permit(AgentKind::Lead, Some(usd(0.5))))
        .await
        .unwrap();
    g.hold_charge.store(true, Ordering::SeqCst);
    let gov2 = gov.clone();
    let f = tokio::spawn(async move { p.finish(Outcome::Ran { cost: Some(0.2) }).await });
    settle().await;
    assert_eq!(gov2.status().roles[&AgentKind::Lead].running, 1);
    assert_eq!(g.inner.entries()[0].charge, None);
    g.gate.notify_one();
    w(f).await.unwrap().unwrap();
    let s = gov.status().roles[&AgentKind::Lead];
    assert_eq!((s.running, s.spent_usd, s.reserved_usd), (0, 0.2, 0.0));
}

#[tokio::test]
async fn a_dropped_permit_is_charged_its_most_and_frees_its_slot_after_the_write() {
    let (gov, g) = gated(roomy()).await;
    let p = w(gov.permit(AgentKind::Lead, Some(usd(0.5))))
        .await
        .unwrap();
    g.hold_charge.store(true, Ordering::SeqCst);
    drop(p);
    settle().await;
    assert_eq!(gov.status().roles[&AgentKind::Lead].running, 1);
    g.gate.notify_one();
    eventually("the slot to free", || {
        gov.status().roles[&AgentKind::Lead].running == 0
    })
    .await;
    let c = g.inner.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (500_000, true));
    assert_eq!(gov.status().roles[&AgentKind::Lead].spent_usd, 0.5);
}

#[test]
fn a_permit_dropped_with_no_runtime_frees_its_slot_and_the_next_open_charges_it() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ledger = MemoryLedger::default();
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    let (gov, p) = rt.block_on(async {
        let gov = Governor::open(roomy(), Arc::new(ledger.clone()), Arc::new(wall.clone()))
            .await
            .unwrap();
        let p = gov.permit(AgentKind::Lead, Some(usd(0.5))).await.unwrap();
        (gov, p)
    });
    drop(p);
    assert_eq!(gov.status().roles[&AgentKind::Lead].running, 0);
    assert_eq!(ledger.entries()[0].charge, None);
    rt.block_on(async {
        let again = Governor::open(roomy(), Arc::new(ledger.clone()), Arc::new(wall))
            .await
            .unwrap();
        assert_eq!(again.status().roles[&AgentKind::Lead].spent_usd, 0.5);
    });
}

// ---------------------------------------------------------------- never handed out

#[tokio::test]
async fn a_waiter_dropped_while_queued_leaves_nothing() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1).per_day(10.0))).await;
    let p = x.permit(AgentKind::Lead, 0.5).await;
    let t = x.ask(AgentKind::Lead, 0.5);
    waiting(&t).await;
    t.abort();
    settle().await;
    let s = x.status();
    assert_eq!(s.queue, []);
    assert_eq!(s.roles[&AgentKind::Lead].reserved_usd, 0.5);
    ran(p, 0.5).await;
    assert_eq!(x.status().total.running, 0);
    assert_eq!(x.ledger.entries().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_waiter_admitted_but_dropped_before_it_took_its_permit_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1).per_day(10.0))).await;
    let p = x.permit(AgentKind::Lead, 0.5).await;
    let t = x.ask(AgentKind::Lead, 0.5);
    waiting(&t).await;
    // Finishing admits the waiter; on this one thread, it can't run before the abort.
    ran(p, 0.5).await;
    let s = x.status();
    assert_eq!(
        (s.queue.len(), s.total.running),
        (0, 1),
        "admitted, not taken"
    );
    t.abort();
    settle().await;
    let s = x.status();
    assert_eq!((s.total.running, s.total.reserved_usd), (0, 0.0));
    // Only the first run was ever reserved.
    assert_eq!(x.ledger.entries().len(), 1);
}

#[tokio::test]
async fn a_waiter_dropped_while_its_reservation_is_written_closes_it_at_nothing() {
    let (gov, g) = gated(roomy()).await;
    g.hold_reserve.store(true, Ordering::SeqCst);
    let gov2 = gov.clone();
    let t = tokio::spawn(async move { gov2.permit(AgentKind::Lead, Some(usd(0.5))).await });
    eventually("the reservation", || g.inner.entries().len() == 1).await;
    assert_eq!(gov.status().total.running, 1);
    t.abort();
    eventually("the reservation to close", || {
        g.inner.entries()[0].charge.is_some()
    })
    .await;
    let c = g.inner.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (0, false));
    let s = gov.status();
    assert_eq!(
        (s.total.running, s.total.reserved_usd, s.total.spent_usd),
        (0, 0.0, 0.0)
    );
}

#[tokio::test]
async fn a_reservation_that_cant_be_written_refuses_and_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1).per_day(10.0))).await;
    x.ledger.fail_reserve(true);
    let r = w(x.gov.permit(AgentKind::Lead, Some(usd(0.5)))).await;
    assert!(matches!(r, Err(Refused::Ledger(_))), "{r:?}");
    let s = x.status();
    assert_eq!(
        (s.total.running, s.total.reserved_usd, s.total.spent_usd),
        (0, 0.0, 0.0)
    );
    x.ledger.fail_reserve(false);
    x.permit(AgentKind::Lead, 0.5).await;
}

// ---------------------------------------------------------------- the ledger

fn entry(role: AgentKind, most: u64, at: &str, charged: Option<u64>) -> Entry {
    Entry {
        reservation: Reservation {
            id: RunId::random(),
            role,
            most: Some(most),
            at: ts(at),
            session: None,
        },
        charge: charged.map(|usd| Charge {
            usd,
            at: ts(at),
            failed: false,
            session_total: None,
            estimated: false,
        }),
    }
}

async fn reopened(entries: Vec<Entry>) -> World {
    let ledger = MemoryLedger::default();
    for e in entries {
        ledger.insert(e);
    }
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    world_with(
        roomy().with(AgentKind::Categorizer, Limit::new(2).per_day(1.0)),
        ledger,
        wall,
    )
    .await
}

#[tokio::test]
async fn a_restart_admits_only_what_is_left_of_today() {
    let x = reopened(vec![entry(
        AgentKind::Categorizer,
        700_000,
        "2027-01-10T09:00:00+01:00",
        Some(700_000),
    )])
    .await;
    assert_eq!(x.spent(AgentKind::Categorizer), 0.7);
    let t = x.ask(AgentKind::Categorizer, 0.5);
    waiting(&t).await;
    t.abort();
    settle().await;
    x.permit(AgentKind::Categorizer, 0.3).await;
}

#[tokio::test]
async fn a_restart_ignores_yesterday() {
    let x = reopened(vec![entry(
        AgentKind::Categorizer,
        1_000_000,
        "2027-01-09T23:59:59+01:00",
        Some(1_000_000),
    )])
    .await;
    assert_eq!(x.spent(AgentKind::Categorizer), 0.0);
    x.permit(AgentKind::Categorizer, 1.0).await;
}

#[tokio::test]
async fn a_restart_charges_a_run_left_open_its_most() {
    let x = reopened(vec![entry(
        AgentKind::Categorizer,
        600_000,
        "2027-01-10T11:00:00+01:00",
        None,
    )])
    .await;
    assert_eq!(x.spent(AgentKind::Categorizer), 0.6);
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!(
        (c.usd, c.failed, c.at),
        (600_000, true, ts("2027-01-10T11:00:00+01:00"))
    );
    let t = x.ask(AgentKind::Categorizer, 0.5);
    waiting(&t).await;
    t.abort();
}

#[tokio::test]
async fn a_charge_that_cant_be_written_still_counts() {
    let x = world(roomy()).await;
    let p = x.permit(AgentKind::Lead, 0.5).await;
    x.ledger.fail_charge(true);
    let r = w(p.finish(Outcome::Ran { cost: Some(0.4) })).await;
    assert!(r.is_err());
    let s = x.status().roles[&AgentKind::Lead];
    assert_eq!((s.running, s.spent_usd, s.reserved_usd), (0, 0.4, 0.0));
}

// ---------------------------------------------------------------- inference

fn request(kind: AgentKind, budget: f64) -> InferenceRequest {
    InferenceRequest {
        kind,
        cwd: "/data/runs/t".into(),
        model: None,
        system_prompt: "Sort.".into(),
        prompt: "events".into(),
        budget: Some(usd(budget)),
        timeout: Duration::from_secs(5),
    }
}

fn costing(cost: f64) -> armageddon_agents::fake::Answer {
    let mut a = FakeInference::value(json!({}));
    if let Ok(g) = &mut a {
        g.cost_usd = Some(cost);
    }
    a
}

#[tokio::test]
async fn an_inference_call_is_charged_what_it_cost() {
    let x = world(roomy()).await;
    let fake = FakeInference::new([costing(0.0013)]);
    let inf = GovernedInference::new(fake.clone(), x.gov.clone());
    w(inf.generate_json(request(AgentKind::Categorizer, 0.1), json!({})))
        .await
        .unwrap();
    assert_eq!(x.spent(AgentKind::Categorizer), 0.0013);
    assert_eq!(x.status().total.running, 0);
}

#[tokio::test]
async fn a_waiting_inference_call_sends_nothing() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    let held = x.permit(AgentKind::Categorizer, 0.1).await;
    let fake = FakeInference::new([costing(0.001)]);
    let inf = Arc::new(GovernedInference::new(fake.clone(), x.gov.clone()));
    let inf2 = Arc::clone(&inf);
    let call = tokio::spawn(async move {
        inf2.generate_json(request(AgentKind::Categorizer, 0.1), json!({}))
            .await
    });
    waiting(&call).await;
    assert_eq!(fake.requests().len(), 0);
    ran(held, 0.0).await;
    w(call).await.unwrap().unwrap();
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn an_inference_call_is_charged_by_how_it_failed() {
    let failed = InferenceError::Failed {
        subtype: "error_max_budget_usd".into(),
        errors: vec![],
        cost_usd: Some(0.12),
    };
    let cases = [
        // Nothing ran: no `claude`, or a request it turned down unsent.
        (InferenceError::Spawn("no claude".into()), 0.0, 1),
        // It ran: what its result says it cost, or its most.
        (failed, 0.12, 1),
        (
            InferenceError::NoOutput {
                cost_usd: Some(0.01),
            },
            0.01,
            1,
        ),
        (InferenceError::Timeout(Duration::from_secs(1)), 0.1, 1),
        (
            InferenceError::Exit {
                code: Some(1),
                stderr: String::new(),
            },
            0.1,
            1,
        ),
    ];
    for (err, spent, failures) in cases {
        let x = world(roomy()).await;
        let inf = GovernedInference::new(FakeInference::new([Err(err.clone())]), x.gov.clone());
        let r = w(inf.generate_json(request(AgentKind::Categorizer, 0.1), json!({}))).await;
        assert_eq!(r.unwrap_err(), err);
        let u = x.status().roles[&AgentKind::Categorizer];
        assert_eq!(
            (u.spent_usd, u.failed, u.running),
            (spent, failures, 0),
            "{err:?}"
        );
    }
}

#[tokio::test]
async fn an_inference_request_that_cant_run_asks_for_no_permit() {
    let x = world(roomy()).await;
    let inf = GovernedInference::new(FakeInference::default(), x.gov.clone());
    // A session's role is not one structured calls run as.
    let req = request(AgentKind::Lead, 0.1);
    let r = w(inf.generate_json(req, json!({}))).await;
    assert!(matches!(r, Err(InferenceError::Spec(_))), "{r:?}");
    assert_eq!(x.ledger.entries(), []);
}

#[tokio::test]
async fn a_refused_inference_call_says_so() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    let inf = GovernedInference::new(FakeInference::default(), x.gov.clone());
    let r = w(inf.generate_json(request(AgentKind::Categorizer, 2.0), json!({}))).await;
    assert_eq!(
        r.unwrap_err(),
        InferenceError::Refused(Refused::MoreThanADay)
    );
}

// ---------------------------------------------------------------- sessions

fn result(cost: Option<f64>) -> Step {
    Step::Emit(AgentEvent::Result(RunResult {
        subtype: "success".into(),
        cost_usd: cost,
        ..RunResult::default()
    }))
}

fn text(t: &str) -> Step {
    Step::Emit(AgentEvent::Text { text: t.into() })
}

fn session(turns: Vec<Vec<Step>>) -> Script {
    Script {
        on_start: vec![],
        turns,
    }
}

fn sspec(role: AgentKind, most: f64) -> armageddon_agents::SessionSpec {
    let mut s = spec(
        role,
        SubagentCapability::ReadOnly,
        Path::new("/data/runs/r1"),
    );
    s.budget = Some(usd(most));
    s
}

/// A session of its own id.
fn own(role: AgentKind, most: f64) -> armageddon_agents::SessionSpec {
    let mut s = sspec(role, most);
    s.id = armageddon_agents::SessionId::random();
    s
}

#[tokio::test]
async fn an_admitted_session_dropped_before_it_starts_is_charged_nothing_and_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let fake = FakeRuntime::new([]);
    let record = fake.record();
    let rt = Arc::new(GovernedRuntime::new(fake, x.gov.clone()));
    let (a, b) = (own(AgentKind::Lead, 0.5), own(AgentKind::Lead, 0.5));
    let first = w(rt.admit(Ticket::of(&a, false))).await.unwrap();
    let next = {
        let (rt, b) = (Arc::clone(&rt), b.clone());
        tokio::spawn(async move { rt.admit(Ticket::of(&b, false)).await })
    };
    waiting(&next).await;
    assert_eq!(rt.waiting(b.id.as_str()), Some(Waiting::Slots));
    assert_eq!(rt.waiting(a.id.as_str()), None);
    drop(first);
    let _second = w(next).await.unwrap().unwrap();
    assert_eq!(rt.waiting(b.id.as_str()), None);
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed, c.estimated), (0, true, false));
    assert_eq!(x.spent(AgentKind::Lead), 0.0);
    assert!(record.actions().is_empty(), "{:?}", record.actions());
}

#[tokio::test]
async fn an_admitted_session_starts_only_the_spec_it_was_admitted_for() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![])]);
    let record = fake.record();
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let a = own(AgentKind::Lead, 0.5);
    for other in [own(AgentKind::Lead, 0.5), own(AgentKind::Subagent, 0.5), {
        let mut b = a.clone();
        b.budget = Some(usd(0.9));
        b
    }] {
        let mut other = other;
        if other.kind == AgentKind::Subagent {
            other.id = a.id.clone();
        }
        let admitted = w(rt.admit(Ticket::of(&a, false))).await.unwrap();
        let r = w(admitted.start(other)).await;
        assert!(matches!(r, Err(RuntimeError::Other(_))), "{r:?}");
    }
    assert!(record.actions().is_empty());
    for e in x.ledger.entries() {
        assert_eq!(e.charge.unwrap().usd, 0);
    }
    assert_eq!(x.status().roles[&AgentKind::Lead].running, 0);
}

#[tokio::test]
async fn a_session_stopped_while_queued_lets_the_next_take_the_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let rt = Arc::new(GovernedRuntime::new(FakeRuntime::new([]), x.gov.clone()));
    let first = w(rt.admit(Ticket::of(&own(AgentKind::Lead, 0.5), false)))
        .await
        .unwrap();
    let ask = |s: armageddon_agents::SessionSpec| {
        let rt = Arc::clone(&rt);
        tokio::spawn(async move { rt.admit(Ticket::of(&s, false)).await })
    };
    let (stopped, after) = (own(AgentKind::Lead, 0.5), own(AgentKind::Lead, 0.5));
    let stop = ask(stopped.clone());
    waiting(&stop).await;
    let next = ask(after.clone());
    waiting(&next).await;
    assert_eq!(x.queued(), 2);
    // Stop while Queued: the session's task drops its admit.
    stop.abort();
    eventually("the stopped one to leave the queue", || x.queued() == 1).await;
    assert_eq!(rt.waiting(stopped.id.as_str()), None);
    drop(first);
    let _taken = w(next).await.unwrap().unwrap();
    let sessions: Vec<_> = x
        .ledger
        .entries()
        .into_iter()
        .map(|e| e.reservation.session)
        .collect();
    assert_eq!(
        sessions
            .iter()
            .filter(|s| s.as_deref() == Some(stopped.id.as_str()))
            .count(),
        0
    );
    assert_eq!(x.status().roles[&AgentKind::Lead].running, 1);
}

/// Runs a session: each message in `turns`, to its result, then `end`.
async fn play(
    rt: &GovernedRuntime<FakeRuntime>,
    spec: armageddon_agents::SessionSpec,
    resumed: bool,
    turns: usize,
    end: End,
) -> Vec<AgentEvent> {
    let mut h = if resumed {
        w(rt.resume(spec)).await.unwrap()
    } else {
        w(rt.start(spec)).await.unwrap()
    };
    let mut seen = Vec::new();
    for _ in 0..turns {
        w(h.send("go")).await.unwrap();
        seen.extend(until(&mut h, is_result).await);
    }
    match end {
        End::Close => w(h.close_input()).await.unwrap(),
        End::Kill => {
            w(h.send("more")).await.unwrap();
            seen.extend(until(&mut h, |e| matches!(e, AgentEvent::Text { .. })).await);
            w(h.stop()).await.unwrap();
        }
    }
    seen.extend(all(&mut h).await);
    seen
}

#[derive(Clone, Copy)]
enum End {
    Close,
    Kill,
}

#[tokio::test]
async fn a_session_is_charged_its_last_total_across_turns() {
    // Claude Code's total_cost_usd is the session's so far (2.1.348, measured): two
    // turns that report 0.000632 and then 0.000763 cost 0.000763.
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![
        vec![result(Some(0.000_632))],
        vec![result(Some(0.000_763))],
    ])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Lead, 1.0), false, 2, End::Close).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed, c.session_total), (763, false, Some(763)));
    assert_eq!(x.status().total.running, 0);
}

#[tokio::test]
async fn a_resumed_session_is_charged_what_it_added() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([
        session(vec![
            vec![result(Some(0.000_632))],
            vec![result(Some(0.000_829))],
        ]),
        session(vec![vec![result(Some(0.000_894))]]),
    ]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Lead, 1.0), false, 2, End::Close).await;
    play(&rt, sspec(AgentKind::Lead, 1.0), true, 1, End::Close).await;
    let charges: Vec<u64> = x
        .ledger
        .entries()
        .iter()
        .map(|e| e.charge.unwrap().usd)
        .collect();
    assert_eq!(charges, [829, 65]);
    assert_eq!(x.status().roles[&AgentKind::Lead].spent_usd, 0.000_894);
}

#[tokio::test]
async fn a_session_resumed_after_a_restart_takes_its_total_from_the_ledger() {
    let x = world(roomy()).await;
    let first = GovernedRuntime::new(
        FakeRuntime::new([session(vec![vec![result(Some(0.000_829))]])]),
        x.gov.clone(),
    );
    play(&first, sspec(AgentKind::Lead, 1.0), false, 1, End::Close).await;
    // A new runtime, as after a restart: it knows the session only from the ledger.
    let again = GovernedRuntime::new(
        FakeRuntime::new([session(vec![vec![result(Some(0.000_894))]])]),
        x.gov.clone(),
    );
    play(&again, sspec(AgentKind::Lead, 1.0), true, 1, End::Close).await;
    assert_eq!(x.ledger.entries()[1].charge.unwrap().usd, 65);
}

#[tokio::test]
async fn a_resume_whose_total_starts_over_is_charged_that_total() {
    // If Claude Code counted each process on its own, a resume's total would fall below
    // the session's: then all of it is this process's.
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([
        session(vec![vec![result(Some(0.000_829))]]),
        session(vec![vec![result(Some(0.000_100))]]),
    ]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Lead, 1.0), false, 1, End::Close).await;
    play(&rt, sspec(AgentKind::Lead, 1.0), true, 1, End::Close).await;
    assert_eq!(x.ledger.entries()[1].charge.unwrap().usd, 100);
}

#[tokio::test]
async fn a_session_killed_mid_turn_is_charged_at_least_its_most() {
    for (cost, most, charged) in [(0.05, 1.0, 1_000_000), (2.5, 1.0, 2_500_000)] {
        let x = world(roomy()).await;
        let fake = FakeRuntime::new([session(vec![
            vec![result(Some(cost))],
            vec![text("working"), Step::Hang],
        ])]);
        let rt = GovernedRuntime::new(fake, x.gov.clone());
        play(&rt, sspec(AgentKind::Subagent, most), false, 1, End::Kill).await;
        let c = x.ledger.entries()[0].charge.unwrap();
        assert_eq!((c.usd, c.failed), (charged, true), "{cost}");
    }
}

#[tokio::test]
async fn a_session_with_no_result_is_charged_its_most() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![vec![text("hi"), Step::Exit(1)]])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let mut h = w(rt.start(sspec(AgentKind::Lead, 0.7))).await.unwrap();
    w(h.send("go")).await.unwrap();
    all(&mut h).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (700_000, true));
}

#[tokio::test]
async fn a_sessions_last_result_with_a_bad_cost_charges_its_most() {
    for cost in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-1.0)] {
        let x = world(roomy()).await;
        let fake = FakeRuntime::new([session(vec![vec![result(cost)]])]);
        let rt = GovernedRuntime::new(fake, x.gov.clone());
        play(&rt, sspec(AgentKind::Lead, 0.7), false, 1, End::Close).await;
        assert_eq!(
            x.ledger.entries()[0].charge.unwrap().usd,
            700_000,
            "{cost:?}"
        );
    }
}

#[tokio::test]
async fn a_session_with_no_budget_is_charged_what_it_reports_or_0_estimated() {
    let x = world(Limits::proposed()).await;
    let fake = FakeRuntime::new([
        session(vec![vec![result(Some(3.25))]]),
        session(vec![vec![text("hi"), Step::Exit(1)]]),
        session(vec![
            vec![result(Some(0.5))],
            vec![text("working"), Step::Hang],
        ]),
    ]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let mut s = sspec(AgentKind::Subagent, 1.0);
    s.budget = None;
    play(&rt, s.clone(), false, 1, End::Close).await;
    let mut h = w(rt.start(s.clone())).await.unwrap();
    w(h.send("go")).await.unwrap();
    all(&mut h).await;
    play(&rt, s, false, 1, End::Kill).await;
    let c: Vec<(u64, bool, bool)> = x
        .ledger
        .entries()
        .iter()
        .map(|e| {
            let c = e.charge.unwrap();
            (c.usd, c.failed, c.estimated)
        })
        .collect();
    // Reported; no result; killed mid-turn: what it reported, and the turn unknown.
    assert_eq!(
        c,
        [
            (3_250_000, false, false),
            (0, true, true),
            (500_000, true, true)
        ]
    );
}

#[tokio::test]
async fn the_charge_is_written_before_exited_is_read() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![vec![result(Some(0.25))]])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let mut h = w(rt.start(sspec(AgentKind::Lead, 1.0))).await.unwrap();
    w(h.send("go")).await.unwrap();
    until(&mut h, is_result).await;
    w(h.close_input()).await.unwrap();
    let last = until(&mut h, |e| matches!(e, AgentEvent::Exited { .. })).await;
    assert!(matches!(last.last(), Some(AgentEvent::Exited { .. })));
    // Read at once, with no yield between.
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 250_000);
    assert_eq!(x.status().total.running, 0);
}

#[tokio::test]
async fn a_session_that_waits_starts_nothing() {
    let x = world(roomy().with(AgentKind::Subagent, Limit::new(1).per_day(15.0))).await;
    let held = x.permit(AgentKind::Subagent, 1.0).await;
    let fake = FakeRuntime::new([session(vec![vec![result(Some(0.1))]])]);
    let record = fake.record();
    let rt = Arc::new(GovernedRuntime::new(fake, x.gov.clone()));
    let rt2 = Arc::clone(&rt);
    let t =
        tokio::spawn(async move { rt2.start(sspec(AgentKind::Subagent, 1.0)).await.map(|_| ()) });
    waiting(&t).await;
    assert_eq!(record.actions(), []);
    ran(held, 0.0).await;
    w(t).await.unwrap().unwrap();
    assert_eq!(record.actions().len(), 1);
}

#[tokio::test]
async fn a_session_that_couldnt_start_is_charged_by_why() {
    // The fake with no script left answers `Other`: something ran, so its most.
    let x = world(roomy()).await;
    let rt = GovernedRuntime::new(FakeRuntime::new([]), x.gov.clone());
    let r = w(rt.start(sspec(AgentKind::Lead, 0.7))).await;
    assert!(matches!(r, Err(RuntimeError::Other(_))), "{r:?}");
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.spent_usd, u.failed, u.running), (0.7, 1, 0));
    // A spec that can't run is turned down before any permit.
    let mut bad = sspec(AgentKind::Lead, 0.7);
    bad.mcp_config = "relative/mcp.json".into();
    let r = w(rt.start(bad)).await;
    assert!(matches!(r, Err(RuntimeError::Spec(_))), "{r:?}");
    assert_eq!(x.ledger.entries().len(), 1);
}

#[tokio::test]
async fn a_dropped_session_handle_is_still_charged_when_it_exits() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![vec![result(Some(0.2)), Step::Exit(0)]])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let h = w(rt.start(sspec(AgentKind::Lead, 1.0))).await.unwrap();
    w(h.send("go")).await.unwrap();
    drop(h);
    eventually("the charge", || x.ledger.entries()[0].charge.is_some()).await;
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 200_000);
}

// ---------------------------------------------------------------- load

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_load_no_limit_is_passed_and_every_run_is_charged_once() {
    const ROLES: [AgentKind; 3] = [AgentKind::Categorizer, AgentKind::Lead, AgentKind::Subagent];
    let limits = ROLES
        .iter()
        .fold(Limits::new(Limit::new(5).per_day(100.0)), |l, r| {
            l.with(*r, Limit::new(2).per_day(100.0))
        });
    let x = Arc::new(world(limits).await);
    let running: Arc<Vec<AtomicU32>> = Arc::new((0..4).map(|_| AtomicU32::new(0)).collect());
    let ran_ids = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
    let tasks: Vec<_> = (0..300u32)
        .map(|i| {
            let (x, running, ran_ids) =
                (Arc::clone(&x), Arc::clone(&running), Arc::clone(&ran_ids));
            tokio::spawn(async move {
                let ri = (i % 3) as usize;
                let role = ROLES[ri];
                let ask = x.gov.permit(role, Some(usd(0.01)));
                let p = if i % 3 == 0 {
                    // About a third give up after a moment, at whatever point they reached.
                    let wait = Duration::from_micros(u64::from(i % 7) * 300);
                    match tokio::time::timeout(wait, ask).await {
                        Ok(r) => r.unwrap(),
                        Err(_) => return,
                    }
                } else {
                    ask.await.unwrap()
                };
                let mine = running[ri].fetch_add(1, Ordering::SeqCst) + 1;
                let all = running[3].fetch_add(1, Ordering::SeqCst) + 1;
                assert!(mine <= 2, "{role:?} ran {mine} at once");
                assert!(all <= 5, "{all} ran at once");
                ran_ids.lock().unwrap().insert(p.id().clone());
                tokio::time::sleep(Duration::from_micros(200)).await;
                running[ri].fetch_sub(1, Ordering::SeqCst);
                running[3].fetch_sub(1, Ordering::SeqCst);
                if i % 5 == 0 {
                    drop(p);
                } else {
                    p.finish(Outcome::Ran { cost: Some(0.01) }).await.unwrap();
                }
            })
        })
        .collect();
    within(Duration::from_secs(30), "the load", async {
        for t in tasks {
            t.await.unwrap();
        }
    })
    .await;
    eventually("every run closed", || {
        let s = x.status();
        s.total.running == 0
            && s.queue.is_empty()
            && x.ledger.entries().iter().all(|e| e.charge.is_some())
    })
    .await;
    let s = x.status();
    assert_eq!(s.total.reserved_usd, 0.0);
    let ran_ids = ran_ids.lock().unwrap().clone();
    assert!(ran_ids.len() >= 150, "only {} ran", ran_ids.len());
    let counts = x.ledger.charges();
    let mut spent = 0;
    for e in x.ledger.entries() {
        let id = &e.reservation.id;
        let c = e.charge.unwrap();
        assert_eq!(counts.get(id), Some(&1), "charged more than once");
        if ran_ids.contains(id) {
            assert_eq!(c.usd, 10_000);
            spent += c.usd;
        } else {
            assert_eq!(c.usd, 0, "a permit never handed out was charged");
        }
    }
    let spent_today: f64 = ROLES.iter().map(|r| s.roles[r].spent_usd).sum();
    assert!((spent_today - spent as f64 / 1e6).abs() < 1e-9);
    assert_eq!(spent, ran_ids.len() as u64 * 10_000);
}

#[tokio::test]
async fn status_shows_what_runs_and_what_waits() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1).per_day(10.0))).await;
    let _p = x.permit(AgentKind::Lead, 0.5).await;
    let t = x.ask(AgentKind::Lead, 0.25);
    waiting(&t).await;
    let s = x.status();
    let d = s.roles[&AgentKind::Lead];
    assert_eq!(
        (
            d.running,
            d.at_once,
            d.reserved_usd,
            d.per_day_usd,
            d.queued
        ),
        (1, 1, 0.5, Some(10.0), 1)
    );
    assert_eq!(s.total.at_once, 6);
    assert_eq!(s.queue[0].role, AgentKind::Lead);
    assert_eq!(s.queue[0].most_usd, Some(0.25));
    assert_eq!(s.queue[0].since, ts("2027-01-10T12:00:00+01:00"));
    assert_eq!(x.queued(), 1);
    t.abort();
}

#[tokio::test]
async fn a_session_whose_last_result_is_an_error_is_counted_failed() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![vec![Step::Emit(AgentEvent::Result(
        RunResult {
            subtype: "error_max_budget_usd".into(),
            is_error: true,
            cost_usd: Some(0.31),
            ..RunResult::default()
        },
    ))]])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Lead, 0.3), false, 1, End::Close).await;
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.spent_usd, u.failed), (0.31, 1));
}

#[tokio::test]
async fn run_ids_sort_by_when_they_were_made() {
    let ids: Vec<RunId> = (0..50).map(|_| RunId::random()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
}

// ---------------------------------------------------------------- more edges

#[tokio::test]
async fn a_clock_set_back_keeps_todays_spending() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let p = x.permit(AgentKind::Lead, 0.1).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    x.wall.set(ts("2027-01-09T12:00:00+01:00"));
    // Read while the clock is back: still the 10th, still spent.
    let s = x.status();
    assert_eq!(s.day, jiff::civil::date(2027, 1, 10));
    assert_eq!(s.roles[&AgentKind::Categorizer].spent_usd, 1.0);
    x.wall.set(ts("2027-01-10T12:00:01+01:00"));
    let s = x.status();
    assert_eq!(s.roles[&AgentKind::Categorizer].spent_usd, 1.0);
    assert_eq!(s.total.failed, 1);
    assert_eq!(s.day, jiff::civil::date(2027, 1, 10));
}

#[tokio::test]
async fn a_new_day_starts_with_nothing_spent_and_nothing_failed() {
    let x = world(roomy()).await;
    ran(x.permit(AgentKind::Lead, 0.5).await, 0.5).await;
    let p = x.permit(AgentKind::Lead, 0.1).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    assert_eq!(x.status().roles[&AgentKind::Lead].failed, 1);
    x.wall.set(ts("2027-01-11T00:00:00+01:00"));
    let s = x.status();
    let d = s.roles[&AgentKind::Lead];
    assert_eq!((d.spent_usd, d.failed), (0.0, 0));
    assert_eq!((s.total.spent_usd, s.total.failed), (0.0, 0));
}

#[tokio::test]
async fn the_total_turned_off_refuses_every_role() {
    let x = world(roomy().with_total(Limit::new(0).per_day(25.0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Lead, Some(usd(0.1))))
            .await
            .unwrap_err(),
        Refused::Off
    );
}

#[tokio::test]
async fn what_is_reserved_counts_against_the_totals_day() {
    let x = world(roomy().with_total(Limit::new(6).per_day(1.0))).await;
    let a = x.permit(AgentKind::Lead, 0.6).await;
    let b = x.ask(AgentKind::Categorizer, 0.6);
    waiting(&b).await;
    let s = x.status();
    assert_eq!(s.total.reserved_usd, 0.6);
    assert!(
        matches!(s.queue[0].waiting, Waiting::TotalDay { .. }),
        "{:?}",
        s.queue[0]
    );
    // It cost less than it might have: the rest of the day is free again.
    ran(a, 0.3).await;
    w(b).await.unwrap().unwrap();
}

#[tokio::test]
async fn roles_take_freed_slots_in_the_order_they_asked() {
    let x = world(roomy().with_total(Limit::new(1).per_day(25.0))).await;
    let held = x.permit(AgentKind::Subagent, 0.1).await;
    // The reviewer asks first; the drafter, which sorts before it, second.
    let reviewer = x.ask(AgentKind::Categorizer, 0.1);
    settle().await;
    let drafter = x.ask(AgentKind::Lead, 0.1);
    waiting(&drafter).await;
    ran(held, 0.0).await;
    let r = w(reviewer).await.unwrap().unwrap();
    waiting(&drafter).await;
    ran(r, 0.0).await;
    w(drafter).await.unwrap().unwrap();
}

#[tokio::test]
async fn every_waiter_that_fits_starts_when_the_day_turns() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(3).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let a = x.ask(AgentKind::Categorizer, 0.1);
    settle().await;
    let b = x.ask(AgentKind::Categorizer, 0.1);
    settle().await;
    let c = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&c).await;
    x.wall.set(ts("2027-01-11T00:00:00+01:00"));
    for t in [a, b, c] {
        w(t).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_charge_counts_against_the_day_it_is_made() {
    let (gov, g, wall) = gated_with_wall(roomy()).await;
    // Made at 23:59:59 and written after midnight: yesterday's.
    wall.set(ts("2027-01-10T23:59:59+01:00"));
    let p = w(gov.permit(AgentKind::Lead, Some(usd(0.5))))
        .await
        .unwrap();
    g.hold_charge.store(true, Ordering::SeqCst);
    let f = tokio::spawn(async move { p.finish(Outcome::Ran { cost: Some(0.2) }).await });
    settle().await;
    wall.set(ts("2027-01-11T00:00:01+01:00"));
    g.gate.notify_one();
    w(f).await.unwrap().unwrap();
    assert_eq!(gov.status().roles[&AgentKind::Lead].spent_usd, 0.0);
    // Reserved before midnight and made after: today's.
    g.hold_charge.store(false, Ordering::SeqCst);
    wall.set(ts("2027-01-11T23:59:00+01:00"));
    let p = w(gov.permit(AgentKind::Lead, Some(usd(0.5))))
        .await
        .unwrap();
    wall.set(ts("2027-01-12T00:00:01+01:00"));
    w(p.finish(Outcome::Ran { cost: Some(0.3) })).await.unwrap();
    let s = gov.status();
    assert_eq!(s.day, jiff::civil::date(2027, 1, 12));
    assert_eq!(s.roles[&AgentKind::Lead].spent_usd, 0.3);
}

/// A runtime whose `claude` isn't there.
struct NoClaude;

impl AgentRuntime for NoClaude {
    fn capabilities(&self) -> armageddon_agents::RuntimeCaps {
        FakeRuntime::default().capabilities()
    }

    fn start(
        &self,
        _: armageddon_agents::SessionSpec,
    ) -> BoxFuture<'_, Result<armageddon_agents::SessionHandle, RuntimeError>> {
        Box::pin(async {
            Err(RuntimeError::Spawn(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no claude",
            )))
        })
    }

    fn resume(
        &self,
        spec: armageddon_agents::SessionSpec,
    ) -> BoxFuture<'_, Result<armageddon_agents::SessionHandle, RuntimeError>> {
        self.start(spec)
    }
}

#[tokio::test]
async fn a_session_whose_claude_cant_start_is_charged_nothing() {
    let x = world(roomy()).await;
    let rt = GovernedRuntime::new(NoClaude, x.gov.clone());
    let r = w(rt.start(sspec(AgentKind::Lead, 0.7))).await;
    assert!(matches!(r, Err(RuntimeError::Spawn(_))), "{r:?}");
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.spent_usd, u.failed, u.running), (0.0, 1, 0));
}

#[tokio::test]
async fn new_limits_admit_every_waiter_that_now_fits_in_one_go() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(3).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let a = x.ask(AgentKind::Categorizer, 0.1);
    settle().await;
    let b = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&b).await;
    x.gov
        .set_limits(roomy().with(AgentKind::Categorizer, Limit::new(3).per_day(2.0)));
    // Held, so no release starts the second: one dispatch admits both.
    let mut held = Vec::new();
    for t in [a, b] {
        held.push(w(t).await.unwrap().unwrap());
    }
    assert_eq!(x.status().roles[&AgentKind::Categorizer].running, 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_handle_dropped_before_its_first_event_is_still_charged_its_cost() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([Script {
        on_start: vec![result(Some(0.2))],
        turns: vec![],
    }]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let h = w(rt.start(sspec(AgentKind::Lead, 1.0))).await.unwrap();
    // On this one thread, nothing has been forwarded yet: the result finds no reader.
    drop(h);
    eventually("the charge", || x.ledger.entries()[0].charge.is_some()).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (200_000, false));
}

// ---------------------------------------------------------------- a wall behind the day

#[tokio::test]
async fn a_charge_made_while_the_clock_reads_an_earlier_day_still_counts() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    x.wall.set(ts("2027-01-09T12:00:00+01:00"));
    ran(x.permit(AgentKind::Categorizer, 0.6).await, 0.6).await;
    let s = x.status();
    assert_eq!(s.day, jiff::civil::date(2027, 1, 10));
    assert_eq!(s.roles[&AgentKind::Categorizer].spent_usd, 0.6);
    assert_eq!(s.total.spent_usd, 0.6);
    let t = x.ask(AgentKind::Categorizer, 0.6);
    waiting(&t).await;
    t.abort();
}

#[tokio::test]
async fn a_charge_made_after_moving_west_across_midnight_still_counts() {
    let wall = ManualWall::new(ts("2027-01-10T00:30:00+01:00"), cet());
    let x = world_with(
        roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0)),
        MemoryLedger::default(),
        wall,
    )
    .await;
    // 18:30 on the 9th in New York.
    x.wall.set_tz(est());
    ran(x.permit(AgentKind::Categorizer, 0.6).await, 0.6).await;
    let s = x.status();
    assert_eq!(s.day, jiff::civil::date(2027, 1, 10));
    assert_eq!(s.roles[&AgentKind::Categorizer].spent_usd, 0.6);
    let t = x.ask(AgentKind::Categorizer, 0.6);
    waiting(&t).await;
    t.abort();
}

#[tokio::test]
async fn while_the_clock_reads_an_earlier_day_the_day_turns_after_the_governors() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1).per_day(1.0))).await;
    ran(x.permit(AgentKind::Categorizer, 1.0).await, 1.0).await;
    let t = x.ask(AgentKind::Categorizer, 0.1);
    waiting(&t).await;
    x.wall.set(ts("2027-01-09T12:00:00+01:00"));
    let turn = ts("2027-01-11T00:00:00+01:00");
    match x.status().queue[0].waiting {
        Waiting::RoleDay { next_at } => assert_eq!(next_at, turn),
        other => panic!("{other:?}"),
    }
    // The wall's own midnight is not the turn.
    x.wall.set(ts("2027-01-10T00:00:00+01:00"));
    waiting(&t).await;
    x.wall.set(turn);
    w(t).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_run_left_open_yesterday_is_charged_to_yesterday() {
    let x = reopened(vec![entry(
        AgentKind::Categorizer,
        600_000,
        "2027-01-09T23:00:00+01:00",
        None,
    )])
    .await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.at), (600_000, ts("2027-01-09T23:00:00+01:00")));
    assert_eq!(x.spent(AgentKind::Categorizer), 0.0);
    x.permit(AgentKind::Categorizer, 1.0).await;
}

#[tokio::test]
async fn a_charge_stamped_on_a_later_day_still_counts_after_a_restart() {
    // The clock ran a day ahead, a run was charged, the clock was set right and the daemon
    // restarted the same real day.
    let x = reopened(vec![entry(
        AgentKind::Categorizer,
        600_000,
        "2027-01-11T09:00:00+01:00",
        Some(600_000),
    )])
    .await;
    assert_eq!(x.spent(AgentKind::Categorizer), 0.6);
    let t = x.ask(AgentKind::Categorizer, 0.6);
    waiting(&t).await;
    t.abort();
}
