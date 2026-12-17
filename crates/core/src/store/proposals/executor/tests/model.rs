//! The executor against a model of an honest bridge (SPEC §9.4, §9.5, §12), driven by a daemon
//! that loses answers, restarts between any two calls, and lets time run past deadlines and past
//! 7 days.
//!
//! The bridge performs each key at most once, answers `409` to another body, refuses after the
//! deadline, remembers keys for exactly 7 days, may be down (no connection), and pushes outcomes
//! at least once, late, out of order and twice, sometimes `unknown` first and settled once.
//!
//! After every step:
//! - every Post carries the stored bytes, and none goes at or after its deadline;
//! - every key the bridge saw is an approval's, and the stored body never changes;
//! - no card contradicts the bridge: sent ⇒ performed; failed (the bridge's), not sent and
//!   expired ⇒ not performed;
//! - an action none of whose Posts connected is never unknown and never performed;
//! - nothing is lost: an action still open has its call in flight or a wake;
//! - a call in flight is one the daemon holds;
//! - an outcome changes only from unknown, once;
//! - a proposal's card is its current action's;
//! - an honest bridge causes no anomaly;
//! - a `rejected` never acknowledged is a `422`'s.
//!
//! A Post may be slow at the bridge: it arrived in time, the daemon's call ended with no answer,
//! and the bridge takes it later, maybe after it answered a Get with 404. Then it may hold a key
//! the store expired: an anomaly is allowed for that, and the key is never posted again.
//!
//! Sometimes the bridge forgets: its store is wiped, keys and queued pushes. Then a key the
//! executor knows the bridge acknowledged must never be posted again nor become expired or not
//! sent, an anomaly is allowed, and the cards of the keys it lost may disagree with what it did.
//!
//! Then the world settles (the bridge up, every answer delivered, time past every deadline) and
//! every action must end final or unknown.
//!
//! In CI, 64 cases on a fixed seed, a few seconds; `ARMAGEDDON_PROPTEST_CASES` runs more. A run
//! holds at most 6 actions and 80 steps, and the drain at most 400 rounds.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::local_api::proposals::{AnswerUnknown, ConfirmedBy};
use armageddon_proto::local_api::recent::CheckAction;
use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{
    ActionOutcome, ActionReply, ActionRequest, ActionStatus, ErrorCode, ErrorDetail,
    IdempotencyKey, Timestamp,
};
use jiff::SignedDuration;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

use super::*;
use crate::effects::{GetAnswer, PostAnswer, Pushed};
use crate::store::proposals::tests::bridge;

const SEED: [u8; 32] = *b"armageddon M4-core-executor 2026";
const MAX_ACTIONS: usize = 6;
const MAX_STEPS: usize = 80;
const MAX_DRAIN: usize = 400;

#[derive(Clone, Copy, Debug)]
enum Fate {
    /// Delivered, and its answer comes back.
    Normal,
    /// The bridge got it and acted; the answer was lost.
    LostAfter,
    /// Lost on the way: the bridge never read it.
    LostBefore,
    /// Slow at the bridge: it arrived in time, but the bridge takes it only later (an
    /// [`Op::Arrive`]), after the daemon's call ended with no answer and maybe after a Get.
    Late,
}

#[derive(Clone, Copy, Debug)]
enum Work {
    Succeed,
    Fail,
    Unknown { performed: bool },
}

#[derive(Clone, Copy, Debug)]
enum Tick {
    Secs(u16),
    Mins(u8),
    Week,
}

#[derive(Clone, Debug)]
enum Op {
    Approve,
    /// Approve again a proposal whose card is failed or expired: a new key.
    Retry(usize),
    Deliver(usize, Fate),
    Work(usize, Work),
    /// The bridge finds out about an `unknown`, once.
    Settle(usize),
    /// Deliver a queued push; keep it queued to send it again.
    Push(usize, bool),
    Tick(Tick),
    Wake,
    /// The daemon restarts; with `true`, the Posts in flight had reached the bridge.
    Restart(bool),
    Down,
    Up,
    Answer(usize, bool),
    Check(usize),
    /// The bridge's store is wiped.
    Forget,
    /// The bridge takes a Post that was slow at it.
    Arrive(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let fate = prop_oneof![
        6 => Just(Fate::Normal),
        2 => Just(Fate::LostAfter),
        2 => Just(Fate::LostBefore),
        2 => Just(Fate::Late),
    ];
    let work = prop_oneof![
        4 => Just(Work::Succeed),
        2 => Just(Work::Fail),
        2 => any::<bool>().prop_map(|performed| Work::Unknown { performed }),
    ];
    let tick = prop_oneof![
        5 => (1u16..90).prop_map(Tick::Secs),
        3 => (1u8..25).prop_map(Tick::Mins),
        1 => Just(Tick::Week),
    ];
    prop_oneof![
        2 => Just(Op::Approve),
        1 => any::<usize>().prop_map(Op::Retry),
        8 => (any::<usize>(), fate).prop_map(|(i, f)| Op::Deliver(i, f)),
        3 => (any::<usize>(), work).prop_map(|(j, w)| Op::Work(j, w)),
        1 => any::<usize>().prop_map(Op::Settle),
        3 => (any::<usize>(), any::<bool>()).prop_map(|(j, k)| Op::Push(j, k)),
        4 => tick.prop_map(Op::Tick),
        3 => Just(Op::Wake),
        1 => any::<bool>().prop_map(Op::Restart),
        1 => Just(Op::Down),
        1 => Just(Op::Up),
        1 => (any::<usize>(), any::<bool>()).prop_map(|(j, p)| Op::Answer(j, p)),
        1 => any::<usize>().prop_map(Op::Check),
        1 => Just(Op::Forget),
        1 => any::<usize>().prop_map(Op::Arrive),
    ]
}

/// What the bridge holds for a key.
#[derive(Clone, Debug)]
struct Entry {
    body: Vec<u8>,
    deadline: Timestamp,
    received: jiff::Timestamp,
    outcome: Option<ActionOutcome>,
    performed: bool,
    settled: bool,
}

/// An honest bridge, as SPEC says.
#[derive(Debug, Default)]
struct Bridge {
    down: bool,
    keys: BTreeMap<String, Entry>,
    /// Posts that arrived and that it hasn't taken yet: the key, the body, when they arrived.
    slow: Vec<(IdempotencyKey, Vec<u8>, jiff::Timestamp)>,
    /// What it held before its store was wiped.
    lost: BTreeMap<String, Entry>,
    /// Outcomes to push, at least once.
    pushes: Vec<ActionOutcome>,
}

fn error(code: ErrorCode, message: &str) -> ErrorDetail {
    ErrorDetail::new(code, message)
}

impl Bridge {
    fn remembers(&self, key: &str, now: jiff::Timestamp) -> Option<&Entry> {
        self.keys
            .get(key)
            .filter(|e| e.received.checked_add(super::super::MEMORY).unwrap() >= now)
    }

    fn post(&mut self, key: &IdempotencyKey, body: &[u8], now: jiff::Timestamp) -> PostAnswer {
        if let Some(entry) = self.remembers(key.as_str(), now) {
            if entry.body != body {
                return PostAnswer::Conflict(error(ErrorCode::Conflict, "another body"));
            }
            return match &entry.outcome {
                None => PostAnswer::Reply(ActionReply::Pending),
                Some(o) => PostAnswer::Reply(final_reply(o.clone())),
            };
        }
        let request: ActionRequest = serde_json::from_slice(body).unwrap();
        if now >= request.deadline.as_jiff() {
            return PostAnswer::Refused(error(ErrorCode::Expired, "past its deadline"));
        }
        self.keys.insert(
            key.as_str().to_owned(),
            Entry {
                body: body.to_vec(),
                deadline: request.deadline,
                received: now,
                outcome: None,
                performed: false,
                settled: false,
            },
        );
        PostAnswer::Reply(ActionReply::Accepted)
    }

    fn get(&self, key: &IdempotencyKey, now: jiff::Timestamp) -> GetAnswer {
        match self.remembers(key.as_str(), now) {
            None => GetAnswer::NotFound,
            Some(Entry { outcome: None, .. }) => GetAnswer::Reply(ActionReply::Pending),
            Some(Entry {
                outcome: Some(o), ..
            }) => GetAnswer::Reply(final_reply(o.clone())),
        }
    }

    /// Finishes the `j`-th key still in progress.
    fn work(&mut self, j: usize, how: Work, now: jiff::Timestamp) {
        let pending: Vec<String> = self
            .keys
            .iter()
            .filter(|(_, e)| e.outcome.is_none())
            .map(|(k, _)| k.clone())
            .collect();
        if pending.is_empty() {
            return;
        }
        let key = pending[j % pending.len()].clone();
        let entry = self.keys.get_mut(&key).unwrap();
        let k: IdempotencyKey = key.as_str().try_into().unwrap();
        let mut o = outcome(&k, ActionStatus::Succeeded, now);
        if now >= entry.deadline.as_jiff() {
            // Queued past its deadline: it never starts (SPEC §12.3).
            o = outcome(&k, ActionStatus::Rejected, now);
            o.error = Some(error(ErrorCode::Expired, "queued past its deadline"));
        } else {
            match how {
                Work::Succeed => entry.performed = true,
                Work::Fail => o = outcome(&k, ActionStatus::Failed, now),
                Work::Unknown { performed } => {
                    entry.performed = performed;
                    o = outcome(&k, ActionStatus::Unknown, now);
                }
            }
        }
        entry.outcome = Some(o.clone());
        self.pushes.push(o);
    }

    /// Finds out about the `j`-th `unknown`, once.
    fn settle(&mut self, j: usize, now: jiff::Timestamp) {
        let open: Vec<String> = self
            .keys
            .iter()
            .filter(|(_, e)| {
                !e.settled && e.outcome.as_ref().map(|o| o.status) == Some(ActionStatus::Unknown)
            })
            .map(|(k, _)| k.clone())
            .collect();
        if open.is_empty() {
            return;
        }
        let key = &open[j % open.len()];
        let entry = self.keys.get_mut(key).unwrap();
        let k: IdempotencyKey = key.as_str().try_into().unwrap();
        let status = if entry.performed {
            ActionStatus::Succeeded
        } else {
            ActionStatus::Failed
        };
        let o = outcome(&k, status, now);
        entry.settled = true;
        entry.outcome = Some(o.clone());
        self.pushes.push(o);
    }

    fn performed(&self, key: &IdempotencyKey) -> bool {
        self.keys.get(key.as_str()).is_some_and(|e| e.performed)
            || self.lost.get(key.as_str()).is_some_and(|e| e.performed)
    }

    /// Its store is wiped.
    fn forget(&mut self) {
        self.lost.append(&mut self.keys);
        self.pushes.clear();
        self.slow.clear();
    }

    /// Takes the `j`-th slow Post, as of when it arrived. Returns whether it was new to the
    /// bridge.
    fn arrive(&mut self, j: usize) -> bool {
        if self.slow.is_empty() {
            return false;
        }
        let (key, body, arrived) = self.slow.remove(j % self.slow.len());
        let new = !self.keys.contains_key(key.as_str());
        let answer = self.post(&key, &body, arrived);
        new && matches!(answer, PostAnswer::Reply(ActionReply::Accepted))
    }
}

struct World {
    store: Store,
    bridge: Bridge,
    now: jiff::Timestamp,
    proposals: Vec<ProposalId>,
    /// Calls in flight: an effect and when it went.
    flight: Vec<Effect>,
    /// Each key's body as first seen, and its outcome as last seen.
    bodies: BTreeMap<String, Vec<u8>>,
    outcomes: BTreeMap<String, Option<String>>,
    /// Keys the store says the bridge acknowledged, as of the last step.
    acked: BTreeSet<String>,
    /// Whether the bridge has forgotten, so anomalies may come.
    forgot: bool,
    /// Anomalies of a 404 for a key the bridge took.
    lost_404s: u32,
    /// Whether a slow Post was taken after the bridge had answered a Get: then the bridge may
    /// hold a key the store expired.
    raced: bool,
    /// Anomalies of a key held after its 404 past the deadline.
    held_after_404: u32,
    log: Vec<String>,
}

impl World {
    fn new() -> Self {
        Self {
            store: world(),
            bridge: Bridge::default(),
            now: t("11:24"),
            proposals: Vec::new(),
            flight: Vec::new(),
            bodies: BTreeMap::new(),
            outcomes: BTreeMap::new(),
            acked: BTreeSet::new(),
            forgot: false,
            lost_404s: 0,
            raced: false,
            held_after_404: 0,
            log: Vec::new(),
        }
    }

    fn actions(&self) -> Vec<IdempotencyKey> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare("SELECT idempotency_key FROM actions ORDER BY reserved_at, idempotency_key")
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|k| k.unwrap().as_str().try_into().unwrap())
            .collect()
    }

    /// Takes what a call returned: its calls go in flight, checked as they go.
    fn take(&mut self, out: Executed) {
        for effect in out.effects {
            match &effect {
                Effect::Post {
                    key, body: sent, ..
                } => {
                    assert_eq!(
                        *sent,
                        body(&self.store, key),
                        "a Post carries the stored bytes"
                    );
                    assert!(
                        !self.acked.contains(key.as_str()),
                        "{key}: the bridge acknowledged it, and it is posted again"
                    );
                    let request: ActionRequest = serde_json::from_slice(sent).unwrap();
                    assert!(
                        self.now < request.deadline.as_jiff(),
                        "a Post at {} for a deadline of {}",
                        self.now,
                        request.deadline
                    );
                    self.flight.push(effect);
                }
                Effect::Get { .. } => self.flight.push(effect),
                Effect::WakeAt { .. } => {}
                Effect::Push { .. } | Effect::RemoteRef { .. } => {
                    panic!("a bridge action makes no local call: {effect:?}")
                }
                Effect::Anomaly { what, .. }
                    if self.raced
                        && (what.contains("and then that it holds it")
                            || what.contains("and then said it holds it")) =>
                {
                    self.held_after_404 += 1;
                }
                Effect::Anomaly { what, .. } => {
                    assert!(self.forgot, "an honest bridge, an anomaly: {what}");
                    if what.contains("then answered 404") {
                        self.lost_404s += 1;
                    }
                }
            }
        }
    }

    fn approve(&mut self, id: &ProposalId) {
        if self.actions().len() >= MAX_ACTIONS {
            return;
        }
        let params = approve_params(&self.store, id);
        if let Ok(done) = self.store.approve(&params, self.now) {
            let out = Executed {
                effects: done.effects,
                ..Executed::default()
            };
            self.take(out);
        }
    }

    fn deliver(&mut self, i: usize, fate: Fate) {
        if self.flight.is_empty() {
            return;
        }
        let effect = self.flight.remove(i % self.flight.len());
        let now = self.now;
        let out = match effect {
            Effect::Post {
                key, body, call, ..
            } => {
                let answer = if self.bridge.down {
                    PostAnswer::NotDelivered("refused".into())
                } else {
                    match fate {
                        Fate::Normal => self.bridge.post(&key, &body, now),
                        Fate::LostAfter => {
                            self.bridge.post(&key, &body, now);
                            PostAnswer::NoAnswer("reset".into())
                        }
                        Fate::LostBefore => PostAnswer::NoAnswer("reset".into()),
                        Fate::Late => {
                            self.bridge.slow.push((key.clone(), body.clone(), now));
                            PostAnswer::NoAnswer("timeout".into())
                        }
                    }
                };
                self.store.post_answered(&key, call, answer, now).unwrap()
            }
            Effect::Get { key, call, .. } => {
                let answer = match (self.bridge.down, fate) {
                    (false, Fate::Normal) => self.bridge.get(&key, now),
                    _ => GetAnswer::NoAnswer("timeout".into()),
                };
                self.store.get_answered(&key, call, answer, now).unwrap()
            }
            _ => return,
        };
        self.take(out);
    }

    fn push(&mut self, j: usize, keep: bool) {
        if self.bridge.pushes.is_empty() {
            return;
        }
        let j = j % self.bridge.pushes.len();
        let o = self.bridge.pushes[j].clone();
        if !keep {
            self.bridge.pushes.remove(j);
        }
        let current = self
            .bridge
            .keys
            .get(o.idempotency_key.as_str())
            .and_then(|e| e.outcome.clone());
        let (pushed, out) = self
            .store
            .outcome_pushed(&bridge("slack"), o.clone(), self.now)
            .unwrap();
        if current.as_ref() == Some(&o)
            && !self.bridge.lost.contains_key(o.idempotency_key.as_str())
        {
            assert!(
                matches!(pushed, Pushed::Recorded | Pushed::Duplicate),
                "the bridge's current outcome is taken: {pushed:?} for {o:?}; {:?} {:?} {:#?}",
                state(&self.store, &o.idempotency_key),
                calls(&self.store, &o.idempotency_key),
                self.log
            );
        }
        self.take(out);
    }

    fn restart(&mut self, reached: bool) {
        for effect in std::mem::take(&mut self.flight) {
            if let Effect::Post { key, body, .. } = effect
                && reached
                && !self.bridge.down
            {
                self.bridge.post(&key, &body, self.now);
            }
        }
        let out = self.store.resume(self.now).unwrap();
        self.take(out);
        if !self.bridge.down {
            let out = self.store.bridge_hello(&bridge("slack"), self.now).unwrap();
            self.take(out);
        }
    }

    fn apply(&mut self, op: &Op) {
        self.log.push(format!("{} {op:?}", self.now));
        match *op {
            Op::Approve => {
                if self.actions().len() < MAX_ACTIONS {
                    let id = reply(&mut self.store, &format!("m{}", self.proposals.len()));
                    self.proposals.push(id.clone());
                    self.approve(&id);
                }
            }
            Op::Retry(j) => {
                if let Some(id) = self.proposals.get(j % self.proposals.len().max(1)).cloned()
                    && matches!(
                        card(&self.store, &id),
                        ProposalState::Failed { .. } | ProposalState::Expired { .. }
                    )
                {
                    self.approve(&id);
                }
            }
            Op::Deliver(i, fate) => self.deliver(i, fate),
            Op::Work(j, how) => self.bridge.work(j, how, self.now),
            Op::Settle(j) => self.bridge.settle(j, self.now),
            Op::Push(j, keep) => self.push(j, keep),
            Op::Tick(tick) => {
                let by = match tick {
                    Tick::Secs(s) => SignedDuration::from_secs(i64::from(s)),
                    Tick::Mins(m) => SignedDuration::from_mins(i64::from(m)),
                    Tick::Week => SignedDuration::from_hours(7 * 24 + 1),
                };
                self.now = self.now.checked_add(by).unwrap();
            }
            Op::Wake => {
                let out = self.store.wake(self.now).unwrap();
                self.take(out);
            }
            Op::Restart(reached) => self.restart(reached),
            Op::Down => self.bridge.down = true,
            Op::Up => {
                if self.bridge.down {
                    self.bridge.down = false;
                    let out = self.store.bridge_hello(&bridge("slack"), self.now).unwrap();
                    self.take(out);
                }
            }
            Op::Answer(j, posted) => {
                if let Some(id) = self.proposals.get(j % self.proposals.len().max(1)).cloned() {
                    let unknown = matches!(card(&self.store, &id), ProposalState::Unknown { .. });
                    let answered = self.store.answer_unknown(
                        &AnswerUnknown {
                            id: id.clone(),
                            posted,
                        },
                        self.now,
                    );
                    assert_eq!(answered.is_ok(), unknown, "{answered:?}");
                }
            }
            Op::Arrive(j) => {
                if self.bridge.arrive(j) {
                    self.raced = true;
                }
            }
            Op::Forget => {
                self.bridge.forget();
                self.forgot = true;
            }
            Op::Check(j) => {
                let keys = self.actions();
                if !keys.is_empty() {
                    let key = keys[j % keys.len()].clone();
                    let out = self
                        .store
                        .check_action(
                            &CheckAction {
                                bridge: bridge("slack"),
                                idempotency_key: key,
                            },
                            self.now,
                        )
                        .unwrap();
                    self.take(out);
                }
            }
        }
    }

    /// Everything that must hold between any two steps.
    fn holds(&mut self) {
        let keys = self.actions();
        let approvals: i64 = self
            .store
            .connection()
            .query_row("SELECT count(*) FROM approvals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(approvals as usize, keys.len(), "an action per approval");
        for seen in self.bridge.keys.keys().chain(self.bridge.lost.keys()) {
            assert!(
                keys.iter().any(|k| k.as_str() == seen),
                "the bridge saw {seen}, which no approval made"
            );
        }
        for key in &keys {
            let stored = body(&self.store, key);
            let first = self
                .bodies
                .entry(key.as_str().to_owned())
                .or_insert_with(|| stored.clone());
            assert_eq!(*first, stored, "a body never changes");

            let performed = self.bridge.performed(key);
            let action = self.store.action_state(key).unwrap().unwrap();
            let lost = self.bridge.lost.contains_key(key.as_str());
            match &action {
                // What it lost, it may have done again, or never said.
                _ if lost => {}
                ProposalState::Sent {
                    confirmed: ConfirmedBy::Bridge,
                    ..
                } => assert!(performed, "{key}: sent, but the bridge never performed it"),
                ProposalState::Failed {
                    confirmed: ConfirmedBy::Bridge,
                    ..
                }
                | ProposalState::NotSent { .. }
                | ProposalState::Expired { .. } => {
                    assert!(!performed, "{key}: {action:?}, but the bridge performed it")
                }
                _ => {}
            }

            let (state_text, calling, call, wake, outcome, outcomes): (
                String,
                Option<String>,
                u32,
                Option<i64>,
                Option<String>,
                u32,
            ) = self
                .store
                .connection()
                .query_row(
                    "SELECT state, calling, call, wake_at, outcome, outcomes FROM actions
                     WHERE idempotency_key = ?1",
                    [key.as_str()],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .unwrap();
            let state = ActionState::parse(&state_text).unwrap();

            let connected: i64 = self
                .store
                .connection()
                .query_row(
                    "SELECT count(*) FROM action_calls WHERE idempotency_key = ?1
                       AND call = 'post' AND answer IS NOT 'not_delivered'",
                    [key.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            let acked: Option<i64> = self
                .store
                .connection()
                .query_row(
                    "SELECT acked_at FROM actions WHERE idempotency_key = ?1",
                    [key.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            if state == ActionState::Rejected && acked.is_none() {
                let refused: bool = self
                    .store
                    .connection()
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM action_calls WHERE idempotency_key = ?1
                           AND call = 'post' AND answer = 'refused')",
                        [key.as_str()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(
                    refused,
                    "{key}: rejected and never acknowledged, but no 422 refused it"
                );
            }
            if acked.is_some() {
                assert!(
                    !matches!(state, ActionState::Expired | ActionState::NotSent),
                    "{key}: acknowledged, then {state:?}"
                );
                self.acked.insert(key.as_str().to_owned());
            } else {
                assert!(
                    !self.acked.contains(key.as_str()),
                    "{key}: no longer acknowledged"
                );
            }
            if connected == 0 {
                assert_ne!(
                    state,
                    ActionState::Unknown,
                    "{key}: unknown, never connected"
                );
                assert!(lost || !performed, "{key}: performed, never connected");
            }

            if let Some(calling) = &calling {
                let held = self.flight.iter().any(|e| match e {
                    Effect::Post {
                        key: k, call: c, ..
                    }
                    | Effect::Get {
                        key: k, call: c, ..
                    } => k == key && *c == call,
                    _ => false,
                });
                assert!(
                    held,
                    "{key}: call {call} ({calling}) in flight, but nobody holds it"
                );
            }
            if state.open() {
                assert!(
                    calling.is_some() || wake.is_some(),
                    "{key}: {state:?}, with nothing in flight and no wake: lost"
                );
            }

            let before = self
                .outcomes
                .insert(key.as_str().to_owned(), outcome.clone())
                .flatten();
            if let Some(before) = before
                && outcome.as_ref() != Some(&before)
            {
                assert!(
                    before.contains("\"status\":\"unknown\""),
                    "{key}: {before} replaced by {outcome:?}"
                );
            }
            assert!(outcomes <= 2, "{key}: {outcomes} outcomes");
        }
        for id in &self.proposals {
            let shown = card(&self.store, id);
            if let Some(key) = super::super::approval_key(&shown) {
                assert_eq!(
                    Some(shown.clone()),
                    self.store.action_state(key).unwrap(),
                    "the card follows its action"
                );
            }
        }
    }

    /// What this run reached: each action's end, and each kind of call answer.
    fn reached(&self, seen: &mut BTreeMap<String, u32>) {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT state || coalesce('/' || unknown_by, '') ||
                   CASE WHEN EXISTS (SELECT 1 FROM action_calls c
                                     WHERE c.idempotency_key = a.idempotency_key
                                       AND c.call = 'post' AND c.answer IS NOT 'not_delivered')
                        THEN '' ELSE '/never connected' END
                 FROM actions a",
            )
            .unwrap();
        let ends: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut stmt = conn
            .prepare("SELECT call || ' ' || why || ' ' || coalesce(answer, '-') FROM action_calls")
            .unwrap();
        let answers: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        if self.held_after_404 > 0 {
            *seen
                .entry("anomaly: held after its 404".into())
                .or_default() += 1;
        }
        if self.lost_404s > 0 {
            *seen
                .entry("anomaly: 404 for a key the bridge took".into())
                .or_default() += 1;
        }
        for what in ends.into_iter().chain(answers) {
            *seen.entry(what).or_default() += 1;
        }
    }

    /// Lets the world settle: the bridge up, every call answered, the bridge finishing its work
    /// and pushing it, time running past every deadline. Slow Posts reach the bridge last, after
    /// the Gets past the deadline; then *Check* asks about every action once.
    fn drain(&mut self) {
        if self.bridge.down {
            self.apply(&Op::Up);
        }
        if !self.bridge.slow.is_empty() {
            // Its Gets come after the deadline, before the slow Post is taken: the race.
            let last: Option<i64> = self
                .store
                .connection()
                .query_row("SELECT max(deadline) FROM approvals", [], |r| r.get(0))
                .unwrap();
            if let Some(last) = last {
                let after = jiff::Timestamp::from_nanosecond(i128::from(last))
                    .unwrap()
                    .checked_add(SignedDuration::from_mins(1))
                    .unwrap();
                self.now = self.now.max(after);
            }
        }
        let mut checked = false;
        for _ in 0..MAX_DRAIN {
            if !self.flight.is_empty() {
                self.deliver(0, Fate::Normal);
            } else if self.bridge.keys.values().any(|e| e.outcome.is_none()) {
                self.bridge.work(0, Work::Succeed, self.now);
            } else if !self.bridge.pushes.is_empty() {
                self.push(0, false);
            } else if let Some(next) = self.store.next_wake().unwrap() {
                self.now = self.now.max(next.as_jiff());
                let out = self.store.wake(self.now).unwrap();
                self.take(out);
            } else if !self.bridge.slow.is_empty() {
                // Taken, and asked about at once (its Get comes before the bridge's work).
                let key = self.bridge.slow[0].0.clone();
                self.apply(&Op::Arrive(0));
                if let Some(j) = self.actions().iter().position(|k| *k == key) {
                    self.apply(&Op::Check(j));
                }
            } else if !checked {
                checked = true;
                for j in 0..self.actions().len() {
                    self.apply(&Op::Check(j));
                }
            } else {
                break;
            }
            self.holds();
        }
        assert!(self.flight.is_empty(), "the drain ends");
        for key in self.actions() {
            assert!(
                !state(&self.store, &key).open(),
                "{key} still open after everything settled"
            );
        }
    }
}

fn cases() -> u32 {
    std::env::var("ARMAGEDDON_PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(64)
}

#[test]
fn an_honest_bridge_and_a_daemon_that_fails() {
    let config = Config {
        cases: cases(),
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        ..Config::default()
    };
    let mut runner =
        TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &SEED));
    let ops = proptest::collection::vec(op(), 1..MAX_STEPS);
    let seen = std::sync::Mutex::new(BTreeMap::new());
    runner
        .run(&ops, |ops| {
            let mut w = World::new();
            w.apply(&Op::Approve);
            w.holds();
            for op in &ops {
                w.apply(op);
                w.holds();
            }
            w.drain();
            w.reached(&mut seen.lock().unwrap());
            Ok(())
        })
        .unwrap();
    // The runs reach what they are meant to test, so a model gone quiet fails.
    let seen = seen.into_inner().unwrap();
    for end in [
        "succeeded",
        "failed",
        "rejected",
        "unknown/bridge",
        "unknown/daemon",
        "expired/never connected",
        "expired",
        "post send not_delivered",
        "post retry accepted",
        "post retry no_answer",
        "get retry not_found",
        "get retry no_answer",
        "get retry pending",
        "get deadline not_found",
        "expired/daemon",
        "get deadline no_answer",
        "post resume accepted",
        "anomaly: 404 for a key the bridge took",
        "anomaly: held after its 404",
    ] {
        assert!(seen.contains_key(end), "no run reached `{end}`: {seen:#?}");
    }
}
