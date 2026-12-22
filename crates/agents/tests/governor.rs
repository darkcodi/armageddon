//! The governor on a fake clock and a ledger in memory: what may start, when, and what
//! each run is charged.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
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
    AgentEvent, AgentKind, AgentRuntime, Inference, InferenceError, InferenceRequest, RunResult,
    RuntimeError, SubagentCapability,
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

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

const ALL_KINDS: [AgentKind; 3] = [AgentKind::Categorizer, AgentKind::Lead, AgentKind::Subagent];

/// Two slots per role, six in total.
fn roomy() -> Limits {
    ALL_KINDS
        .iter()
        .fold(Limits::new(Limit::new(6)), |l, r| l.with(*r, Limit::new(2)))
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
    async fn permit(&self, role: AgentKind) -> Permit {
        w(self.gov.permit(role)).await.unwrap()
    }

    /// Asks for a permit in a task of its own.
    fn ask(&self, role: AgentKind) -> JoinHandle<Result<Permit, Refused>> {
        let gov = self.gov.clone();
        tokio::spawn(async move { gov.permit(role).await })
    }

    fn status(&self) -> Status {
        self.gov.status()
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
    let a = x.permit(AgentKind::Lead).await;
    let _b = x.permit(AgentKind::Lead).await;
    let c = x.ask(AgentKind::Lead);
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
    let x = world(roomy().with_total(Limit::new(2))).await;
    let a = x.permit(AgentKind::Lead).await;
    let _b = x.permit(AgentKind::Categorizer).await;
    let c = x.ask(AgentKind::Subagent);
    waiting(&c).await;
    assert_eq!(x.status().total.running, 2);
    ran(a, 0.0).await;
    w(c).await.unwrap().unwrap();
}

#[tokio::test]
async fn one_full_role_does_not_block_other_roles() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let _held = x.permit(AgentKind::Lead).await;
    let lead = x.ask(AgentKind::Lead);
    waiting(&lead).await;
    let _other = x.permit(AgentKind::Subagent).await;
    assert_eq!(x.queued(), 1);
    lead.abort();
}

#[tokio::test]
async fn a_role_is_first_in_first_out() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let first = x.permit(AgentKind::Lead).await;
    let a = x.ask(AgentKind::Lead);
    settle().await;
    let b = x.ask(AgentKind::Lead);
    waiting(&b).await;
    ran(first, 0.1).await;
    let a = w(a).await.unwrap().unwrap();
    waiting(&b).await;
    ran(a, 0.1).await;
    w(b).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_role_turned_off_is_refused() {
    let x = world(roomy().with(AgentKind::Subagent, Limit::new(0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Subagent)).await.unwrap_err(),
        Refused::Off
    );
}

#[tokio::test]
async fn disabling_a_role_refuses_every_waiter_including_those_behind_the_head() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let _held = x.permit(AgentKind::Lead).await;
    let a = x.ask(AgentKind::Lead);
    waiting(&a).await;
    let b = x.ask(AgentKind::Lead);
    waiting(&b).await;
    assert_eq!(x.status().queue[1].waiting, Waiting::Behind);
    x.gov
        .set_limits(roomy().with(AgentKind::Lead, Limit::new(0)));
    for t in [a, b] {
        assert_eq!(w(t).await.unwrap().unwrap_err(), Refused::Off);
    }
    assert_eq!(x.queued(), 0);
    assert_eq!(x.status().total.running, 1);
}

#[test]
fn the_proposed_limits_set_concurrency_by_role() {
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
}

#[tokio::test]
async fn reported_cost_does_not_delay_the_next_run_even_after_restart() {
    let x = world(Limits::proposed()).await;
    ran(x.permit(AgentKind::Categorizer).await, 10_000.0).await;
    let y = world_with(Limits::proposed(), x.ledger, x.wall).await;
    let _next = y.permit(AgentKind::Categorizer).await;
    assert_eq!(y.status().total.running, 1);
    assert_eq!(y.ledger.entries()[0].charge.unwrap().usd, 10_000_000_000);
}

#[tokio::test]
async fn the_ledger_keeps_what_each_run_cost() {
    let x = world(Limits::proposed()).await;
    let p = w(x.gov.permit(AgentKind::Lead)).await.unwrap();
    ran(p, 0.42).await;
    let p = w(x.gov.permit(AgentKind::Lead)).await.unwrap();
    w(p.finish(Outcome::Ran { cost: None })).await.unwrap();
    let p = w(x.gov.permit(AgentKind::Lead)).await.unwrap();
    drop(p);
    settle().await;
    let e = x.ledger.entries();
    assert_eq!(e.len(), 3);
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
}

#[tokio::test]
async fn a_restart_marks_the_cost_of_an_interrupted_run_unknown() {
    let ledger = MemoryLedger::default();
    ledger.insert(Entry {
        reservation: Reservation {
            id: RunId::random(),
            role: AgentKind::Subagent,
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
async fn a_run_that_never_ran_is_charged_nothing_and_counted_failed() {
    let x = world(roomy()).await;
    let p = x.permit(AgentKind::Lead).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    let p = x.permit(AgentKind::Lead).await;
    w(p.finish(Outcome::Failed { cost: Some(0.02) }))
        .await
        .unwrap();
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.failed, u.running), (2, 0));
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 0);
    assert_eq!(x.ledger.entries()[1].charge.unwrap().usd, 20_000);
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
    let g = Gated::default();
    let wall = ManualWall::new(ts("2027-01-10T12:00:00+01:00"), cet());
    let gov = Governor::open(limits, Arc::new(g.clone()), Arc::new(wall.clone()))
        .await
        .unwrap();
    (gov, g)
}

#[tokio::test]
async fn a_finished_runs_slot_frees_only_once_its_charge_is_written() {
    let (gov, g) = gated(roomy()).await;
    let p = w(gov.permit(AgentKind::Lead)).await.unwrap();
    g.hold_charge.store(true, Ordering::SeqCst);
    let gov2 = gov.clone();
    let f = tokio::spawn(async move { p.finish(Outcome::Ran { cost: Some(0.2) }).await });
    settle().await;
    assert_eq!(gov2.status().roles[&AgentKind::Lead].running, 1);
    assert_eq!(g.inner.entries()[0].charge, None);
    g.gate.notify_one();
    w(f).await.unwrap().unwrap();
    let s = gov.status().roles[&AgentKind::Lead];
    assert_eq!(s.running, 0);
    assert_eq!(g.inner.entries()[0].charge.unwrap().usd, 200_000);
}

#[tokio::test]
async fn a_dropped_permit_records_an_unknown_cost_and_frees_its_slot_after_the_write() {
    let (gov, g) = gated(roomy()).await;
    let p = w(gov.permit(AgentKind::Lead)).await.unwrap();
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
    assert_eq!((c.usd, c.failed, c.estimated), (0, true, true));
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
        let p = gov.permit(AgentKind::Lead).await.unwrap();
        (gov, p)
    });
    drop(p);
    assert_eq!(gov.status().roles[&AgentKind::Lead].running, 0);
    assert_eq!(ledger.entries()[0].charge, None);
    rt.block_on(async {
        let again = Governor::open(roomy(), Arc::new(ledger.clone()), Arc::new(wall))
            .await
            .unwrap();
        assert_eq!(again.status().total.failed, 1);
        assert!(ledger.entries()[0].charge.unwrap().estimated);
    });
}

// ---------------------------------------------------------------- never handed out

#[tokio::test]
async fn a_waiter_dropped_while_queued_leaves_nothing() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let p = x.permit(AgentKind::Lead).await;
    let t = x.ask(AgentKind::Lead);
    waiting(&t).await;
    t.abort();
    settle().await;
    let s = x.status();
    assert_eq!(s.queue, []);
    ran(p, 0.5).await;
    assert_eq!(x.status().total.running, 0);
    assert_eq!(x.ledger.entries().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_waiter_admitted_but_dropped_before_it_took_its_permit_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let p = x.permit(AgentKind::Lead).await;
    let t = x.ask(AgentKind::Lead);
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
    assert_eq!(s.total.running, 0);
    // Only the first run was ever reserved.
    assert_eq!(x.ledger.entries().len(), 1);
}

#[tokio::test]
async fn a_waiter_dropped_while_its_reservation_is_written_closes_it_at_nothing() {
    let (gov, g) = gated(roomy()).await;
    g.hold_reserve.store(true, Ordering::SeqCst);
    let gov2 = gov.clone();
    let t = tokio::spawn(async move { gov2.permit(AgentKind::Lead).await });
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
    assert_eq!(s.total.running, 0);
}

#[tokio::test]
async fn a_reservation_that_cant_be_written_refuses_and_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    x.ledger.fail_reserve(true);
    let r = w(x.gov.permit(AgentKind::Lead)).await;
    assert!(matches!(r, Err(Refused::Ledger(_))), "{r:?}");
    let s = x.status();
    assert_eq!(s.total.running, 0);
    x.ledger.fail_reserve(false);
    x.permit(AgentKind::Lead).await;
}

// ---------------------------------------------------------------- the ledger

#[tokio::test]
async fn a_charge_that_cant_be_written_still_frees_its_slot() {
    let x = world(roomy()).await;
    let p = x.permit(AgentKind::Lead).await;
    x.ledger.fail_charge(true);
    let r = w(p.finish(Outcome::Ran { cost: Some(0.4) })).await;
    assert!(r.is_err());
    let s = x.status().roles[&AgentKind::Lead];
    assert_eq!(s.running, 0);
}

// ---------------------------------------------------------------- inference

fn request(kind: AgentKind) -> InferenceRequest {
    InferenceRequest {
        kind,
        cwd: "/data/runs/t".into(),
        model: None,
        system_prompt: "Sort.".into(),
        prompt: "events".into(),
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
    w(inf.generate_json(request(AgentKind::Categorizer), json!({})))
        .await
        .unwrap();
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 1_300);
    assert_eq!(x.status().total.running, 0);
}

#[tokio::test]
async fn a_waiting_inference_call_sends_nothing() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1))).await;
    let held = x.permit(AgentKind::Categorizer).await;
    let fake = FakeInference::new([costing(0.001)]);
    let inf = Arc::new(GovernedInference::new(fake.clone(), x.gov.clone()));
    let inf2 = Arc::clone(&inf);
    let call = tokio::spawn(async move {
        inf2.generate_json(request(AgentKind::Categorizer), json!({}))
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
        subtype: "error_during_execution".into(),
        errors: vec![],
        cost_usd: Some(0.12),
    };
    let cases = [
        (InferenceError::Spawn("no claude".into()), 0, false),
        (failed, 120_000, false),
        (
            InferenceError::NoOutput {
                cost_usd: Some(0.01),
            },
            10_000,
            false,
        ),
        (InferenceError::Timeout(Duration::from_secs(1)), 0, true),
        (
            InferenceError::Exit {
                code: Some(1),
                stderr: String::new(),
            },
            0,
            true,
        ),
    ];
    for (err, cost, estimated) in cases {
        let x = world(roomy()).await;
        let inf = GovernedInference::new(FakeInference::new([Err(err.clone())]), x.gov.clone());
        let r = w(inf.generate_json(request(AgentKind::Categorizer), json!({}))).await;
        assert_eq!(r.unwrap_err(), err);
        let u = x.status().roles[&AgentKind::Categorizer];
        let charge = x.ledger.entries()[0].charge.unwrap();
        assert_eq!((charge.usd, charge.estimated), (cost, estimated), "{err:?}");
        assert_eq!((u.failed, u.running), (1, 0), "{err:?}");
    }
}

#[tokio::test]
async fn an_inference_request_that_cant_run_asks_for_no_permit() {
    let x = world(roomy()).await;
    let inf = GovernedInference::new(FakeInference::default(), x.gov.clone());
    // A session's role is not one structured calls run as.
    let req = request(AgentKind::Lead);
    let r = w(inf.generate_json(req, json!({}))).await;
    assert!(matches!(r, Err(InferenceError::Spec(_))), "{r:?}");
    assert_eq!(x.ledger.entries(), []);
}

#[tokio::test]
async fn a_refused_inference_call_says_so() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(0))).await;
    let inf = GovernedInference::new(FakeInference::default(), x.gov.clone());
    let r = w(inf.generate_json(request(AgentKind::Categorizer), json!({}))).await;
    assert_eq!(r.unwrap_err(), InferenceError::Refused(Refused::Off));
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

fn sspec(role: AgentKind) -> armageddon_agents::SessionSpec {
    spec(
        role,
        SubagentCapability::ReadOnly,
        Path::new("/data/runs/r1"),
    )
}

/// A session of its own id.
fn own(role: AgentKind) -> armageddon_agents::SessionSpec {
    let mut s = sspec(role);
    s.id = armageddon_agents::SessionId::random();
    s
}

#[tokio::test]
async fn an_admitted_session_dropped_before_it_starts_is_charged_nothing_and_frees_its_slot() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let fake = FakeRuntime::new([]);
    let record = fake.record();
    let rt = Arc::new(GovernedRuntime::new(fake, x.gov.clone()));
    let (a, b) = (own(AgentKind::Lead), own(AgentKind::Lead));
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
    assert!(record.actions().is_empty(), "{:?}", record.actions());
}

#[tokio::test]
async fn an_admitted_session_starts_only_the_spec_it_was_admitted_for() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![])]);
    let record = fake.record();
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let a = own(AgentKind::Lead);
    for other in [own(AgentKind::Lead), own(AgentKind::Subagent)] {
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
    let first = w(rt.admit(Ticket::of(&own(AgentKind::Lead), false)))
        .await
        .unwrap();
    let ask = |s: armageddon_agents::SessionSpec| {
        let rt = Arc::clone(&rt);
        tokio::spawn(async move { rt.admit(Ticket::of(&s, false)).await })
    };
    let (stopped, after) = (own(AgentKind::Lead), own(AgentKind::Lead));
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
    play(&rt, sspec(AgentKind::Lead), false, 2, End::Close).await;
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
    play(&rt, sspec(AgentKind::Lead), false, 2, End::Close).await;
    play(&rt, sspec(AgentKind::Lead), true, 1, End::Close).await;
    let charges: Vec<u64> = x
        .ledger
        .entries()
        .iter()
        .map(|e| e.charge.unwrap().usd)
        .collect();
    assert_eq!(charges, [829, 65]);
}

#[tokio::test]
async fn a_session_resumed_after_a_restart_takes_its_total_from_the_ledger() {
    let x = world(roomy()).await;
    let first = GovernedRuntime::new(
        FakeRuntime::new([session(vec![vec![result(Some(0.000_829))]])]),
        x.gov.clone(),
    );
    play(&first, sspec(AgentKind::Lead), false, 1, End::Close).await;
    // A new runtime, as after a restart: it knows the session only from the ledger.
    let again = GovernedRuntime::new(
        FakeRuntime::new([session(vec![vec![result(Some(0.000_894))]])]),
        x.gov.clone(),
    );
    play(&again, sspec(AgentKind::Lead), true, 1, End::Close).await;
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
    play(&rt, sspec(AgentKind::Lead), false, 1, End::Close).await;
    play(&rt, sspec(AgentKind::Lead), true, 1, End::Close).await;
    assert_eq!(x.ledger.entries()[1].charge.unwrap().usd, 100);
}

#[tokio::test]
async fn a_session_killed_mid_turn_keeps_only_the_last_reported_cost() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![
        vec![result(Some(0.05))],
        vec![text("working"), Step::Hang],
    ])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Subagent), false, 1, End::Kill).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed, c.estimated), (50_000, true, true));
}

#[tokio::test]
async fn invalid_reported_costs_are_unknown() {
    for cost in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-1.0)] {
        let x = world(roomy()).await;
        let fake = FakeRuntime::new([session(vec![vec![result(cost)]])]);
        let rt = GovernedRuntime::new(fake, x.gov.clone());
        play(&rt, sspec(AgentKind::Lead), false, 1, End::Close).await;
        let c = x.ledger.entries()[0].charge.unwrap();
        assert_eq!((c.usd, c.estimated), (0, true), "{cost:?}");
    }
}

#[tokio::test]
async fn a_session_records_only_reported_costs() {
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
    let s = sspec(AgentKind::Subagent);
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
    let mut h = w(rt.start(sspec(AgentKind::Lead))).await.unwrap();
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
    let x = world(roomy().with(AgentKind::Subagent, Limit::new(1))).await;
    let held = x.permit(AgentKind::Subagent).await;
    let fake = FakeRuntime::new([session(vec![vec![result(Some(0.1))]])]);
    let record = fake.record();
    let rt = Arc::new(GovernedRuntime::new(fake, x.gov.clone()));
    let rt2 = Arc::clone(&rt);
    let t = tokio::spawn(async move { rt2.start(sspec(AgentKind::Subagent)).await.map(|_| ()) });
    waiting(&t).await;
    assert_eq!(record.actions(), []);
    ran(held, 0.0).await;
    w(t).await.unwrap().unwrap();
    assert_eq!(record.actions().len(), 1);
}

#[tokio::test]
async fn a_session_that_couldnt_start_is_charged_by_why() {
    // A runtime error after launch leaves the cost unknown.
    let x = world(roomy()).await;
    let rt = GovernedRuntime::new(FakeRuntime::new([]), x.gov.clone());
    let r = w(rt.start(sspec(AgentKind::Lead))).await;
    assert!(matches!(r, Err(RuntimeError::Other(_))), "{r:?}");
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.failed, u.running), (1, 0));
    assert!(x.ledger.entries()[0].charge.unwrap().estimated);
    // A spec that can't run is turned down before any permit.
    let mut bad = sspec(AgentKind::Lead);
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
    let h = w(rt.start(sspec(AgentKind::Lead))).await.unwrap();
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
        .fold(Limits::new(Limit::new(5)), |l, r| l.with(*r, Limit::new(2)));
    let x = Arc::new(world(limits).await);
    let running: Arc<Vec<AtomicU32>> = Arc::new((0..4).map(|_| AtomicU32::new(0)).collect());
    let runs = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let tasks: Vec<_> = (0..300u32)
        .map(|i| {
            let (x, running, runs) = (Arc::clone(&x), Arc::clone(&running), Arc::clone(&runs));
            tokio::spawn(async move {
                let ri = (i % 3) as usize;
                let role = ROLES[ri];
                let ask = x.gov.permit(role);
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
                let dropped = i % 5 == 0;
                runs.lock().unwrap().insert(p.id().clone(), dropped);
                tokio::time::sleep(Duration::from_micros(200)).await;
                running[ri].fetch_sub(1, Ordering::SeqCst);
                running[3].fetch_sub(1, Ordering::SeqCst);
                if dropped {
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
    let mut runs = runs.lock().unwrap();
    assert!(runs.len() >= 150, "only {} ran", runs.len());
    let counts = x.ledger.charges();
    for e in x.ledger.entries() {
        let id = &e.reservation.id;
        let c = e.charge.unwrap();
        assert_eq!(counts.get(id), Some(&1), "charged more than once");
        match runs.remove(id) {
            Some(true) => assert_eq!((c.usd, c.failed, c.estimated), (0, true, true)),
            Some(false) => assert_eq!((c.usd, c.failed, c.estimated), (10_000, false, false)),
            None => assert_eq!(c.usd, 0, "a permit never handed out was charged"),
        }
    }
    assert!(runs.is_empty(), "a run was missing from the ledger");
}

#[tokio::test]
async fn status_shows_what_runs_and_what_waits() {
    let x = world(roomy().with(AgentKind::Lead, Limit::new(1))).await;
    let _p = x.permit(AgentKind::Lead).await;
    let t = x.ask(AgentKind::Lead);
    waiting(&t).await;
    let s = x.status();
    let d = s.roles[&AgentKind::Lead];
    assert_eq!((d.running, d.at_once, d.queued), (1, 1, 1));
    assert_eq!(s.total.at_once, 6);
    assert_eq!(s.queue[0].role, AgentKind::Lead);
    assert_eq!(s.queue[0].since, ts("2027-01-10T12:00:00+01:00"));
    assert_eq!(x.queued(), 1);
    t.abort();
}

#[tokio::test]
async fn a_session_whose_last_result_is_an_error_is_counted_failed() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([session(vec![vec![Step::Emit(AgentEvent::Result(
        RunResult {
            subtype: "error_during_execution".into(),
            is_error: true,
            cost_usd: Some(0.31),
            ..RunResult::default()
        },
    ))]])]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    play(&rt, sspec(AgentKind::Lead), false, 1, End::Close).await;
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!(u.failed, 1);
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 310_000);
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
async fn a_new_day_resets_failure_counts() {
    let x = world(roomy()).await;
    ran(x.permit(AgentKind::Lead).await, 0.5).await;
    let p = x.permit(AgentKind::Lead).await;
    w(p.finish(Outcome::NothingRan)).await.unwrap();
    assert_eq!(x.status().roles[&AgentKind::Lead].failed, 1);
    x.wall.set(ts("2027-01-11T00:00:00+01:00"));
    let s = x.status();
    let d = s.roles[&AgentKind::Lead];
    assert_eq!(d.failed, 0);
    assert_eq!(s.total.failed, 0);
}

#[tokio::test]
async fn the_total_turned_off_refuses_every_role() {
    let x = world(roomy().with_total(Limit::new(0))).await;
    assert_eq!(
        w(x.gov.permit(AgentKind::Lead)).await.unwrap_err(),
        Refused::Off
    );
}

#[tokio::test]
async fn roles_take_freed_slots_in_the_order_they_asked() {
    let x = world(roomy().with_total(Limit::new(1))).await;
    let held = x.permit(AgentKind::Subagent).await;
    // The reviewer asks first; the drafter, which sorts before it, second.
    let reviewer = x.ask(AgentKind::Categorizer);
    settle().await;
    let drafter = x.ask(AgentKind::Lead);
    waiting(&drafter).await;
    ran(held, 0.0).await;
    let r = w(reviewer).await.unwrap().unwrap();
    waiting(&drafter).await;
    ran(r, 0.0).await;
    w(drafter).await.unwrap().unwrap();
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
    let r = w(rt.start(sspec(AgentKind::Lead))).await;
    assert!(matches!(r, Err(RuntimeError::Spawn(_))), "{r:?}");
    let u = x.status().roles[&AgentKind::Lead];
    assert_eq!((u.failed, u.running), (1, 0));
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.estimated), (0, false));
}

#[tokio::test]
async fn new_limits_admit_every_waiter_that_now_fits_in_one_go() {
    let x = world(roomy().with(AgentKind::Categorizer, Limit::new(1))).await;
    let _held = x.permit(AgentKind::Categorizer).await;
    let a = x.ask(AgentKind::Categorizer);
    settle().await;
    let b = x.ask(AgentKind::Categorizer);
    waiting(&b).await;
    x.gov
        .set_limits(roomy().with(AgentKind::Categorizer, Limit::new(3)));
    // Held, so no release starts the second: one dispatch admits both.
    let mut held = Vec::new();
    for t in [a, b] {
        held.push(w(t).await.unwrap().unwrap());
    }
    assert_eq!(x.status().roles[&AgentKind::Categorizer].running, 3);
}

#[tokio::test(flavor = "current_thread")]
async fn a_handle_dropped_before_its_first_event_is_still_charged_its_cost() {
    let x = world(roomy()).await;
    let fake = FakeRuntime::new([Script {
        on_start: vec![result(Some(0.2))],
        turns: vec![],
    }]);
    let rt = GovernedRuntime::new(fake, x.gov.clone());
    let h = w(rt.start(sspec(AgentKind::Lead))).await.unwrap();
    // On this one thread, nothing has been forwarded yet: the result finds no reader.
    drop(h);
    eventually("the charge", || x.ledger.entries()[0].charge.is_some()).await;
    let c = x.ledger.entries()[0].charge.unwrap();
    assert_eq!((c.usd, c.failed), (200_000, false));
}
