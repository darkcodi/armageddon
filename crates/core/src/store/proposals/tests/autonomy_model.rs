//! Autonomy against a model: random sequences of levels set (*Auto* confirmed or not),
//! overrides set and removed, reports under new scopes, proposals, revisions, drafts,
//! approvals, cancels, wakes and time passing.
//!
//! The model keeps the levels as the person set them, and the scopes each target was reported
//! under, and decides a target's level its own way: a target no scope has reported, with an
//! override of its kind, is at the more cautious of its kind's level and *Ask*. A post to
//! #exec, which no report names until one does, reaches it; one whose target isn't a ref is
//! refused at its field. After every step:
//!
//! - each new approval is the one its call makes: `by: you` from an approval, or `by` the level
//!   that stood for its bridge, kind and target's scopes when it was made (*Auto* only when
//!   confirmed); a proposal at *Never* is refused and nothing is made;
//! - every Post is of an approval so made, of the revision it approved;
//! - no Post for an approval withdrawn (cancelled, revised, or its level gone);
//! - no countdown's Post before its `sends_at`;
//! - one Post per key (the bridge never answers here, so a key is never sent again);
//! - each live countdown's approval is unwithdrawn and of its proposal's current revision, and
//!   the card says so;
//! - `next_wake()` is at most each live countdown's `sends_at`;
//! - after a level changes, each countdown the levels started for that kind is still at
//!   *Countdown*; after a wake, no countdown is left due.
//!
//! In CI, 64 cases on a fixed seed; `ARMAGEDDON_PROPTEST_CASES` runs more. A run is at most 60
//! steps.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange, Level};
use armageddon_proto::local_api::proposals::{CancelCountdown, SaveDraft};
use armageddon_proto::local_api::{ApiErrorCode, Approver, ProposalState, StateName};
use jiff::SignedDuration;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

use super::autonomy::{dana_under, declare_scopes, exec_event, kind, report, scope, to_exec};
use super::*;
use crate::effects::Effect;

const SEED: [u8; 32] = *b"armageddon M4-core-autonomy seed";
const MAX_STEPS: usize = 60;

/// The cards proposed: Dana's reply, the post in #checkout-oncall, the reaction to Priya, and
/// a post to #exec (the fourth, made from the second), each with its kind.
const CARDS: [usize; 4] = [0, 3, 4, 3];
const CARD_KIND: [usize; 4] = [0, 1, 2, 1];
const EXEC: usize = 3;
const KINDS: [&str; 3] = ["message.reply", "message.send", "message.react"];
const SCOPES: [&str; 5] = [
    "mentions",
    "channel:C0123",
    "channel:C0456",
    "channel:C0789",
    "channel:C0999",
];

#[derive(Clone, Copy, Debug)]
enum Pick {
    Ask,
    Countdown(u32),
    Auto,
    Never,
}

impl Pick {
    fn level(self) -> Level {
        match self {
            Self::Ask => Level::Ask,
            Self::Countdown(seconds) => Level::Countdown { seconds },
            Self::Auto => Level::Auto,
            Self::Never => Level::Never,
        }
    }
}

#[derive(Clone, Debug)]
enum Op {
    Level {
        kind: usize,
        pick: Pick,
        confirmed: bool,
    },
    Override {
        kind: usize,
        scope: usize,
        pick: Pick,
        confirmed: bool,
    },
    Remove {
        kind: usize,
        scope: usize,
    },
    /// Dana's message, found again through a scope.
    Report {
        scope: usize,
    },
    /// A message in #exec, found through its channel.
    ReportExec,
    Propose {
        card: usize,
    },
    /// A proposal whose target isn't a ref.
    Unreadable {
        card: usize,
    },
    Approve {
        p: usize,
    },
    Edit {
        p: usize,
    },
    Draft {
        p: usize,
    },
    Cancel {
        p: usize,
    },
    Wake,
    Pass {
        seconds: i64,
    },
}

fn pick() -> impl Strategy<Value = Pick> {
    prop_oneof![
        Just(Pick::Ask),
        prop_oneof![Just(30_u32), Just(120), Just(600)].prop_map(Pick::Countdown),
        Just(Pick::Auto),
        Just(Pick::Never),
    ]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..KINDS.len(), pick(), any::<bool>())
            .prop_map(|(kind, pick, confirmed)| Op::Level { kind, pick, confirmed }),
        2 => (0..KINDS.len(), 0..SCOPES.len(), pick(), any::<bool>()).prop_map(
            |(kind, scope, pick, confirmed)| Op::Override { kind, scope, pick, confirmed }
        ),
        1 => (0..KINDS.len(), 0..SCOPES.len()).prop_map(|(kind, scope)| Op::Remove { kind, scope }),
        1 => (0..SCOPES.len()).prop_map(|scope| Op::Report { scope }),
        1 => Just(Op::ReportExec),
        3 => (0..CARDS.len()).prop_map(|card| Op::Propose { card }),
        1 => (0..CARDS.len()).prop_map(|card| Op::Unreadable { card }),
        2 => (0..8_usize).prop_map(|p| Op::Approve { p }),
        1 => (0..8_usize).prop_map(|p| Op::Edit { p }),
        1 => (0..8_usize).prop_map(|p| Op::Draft { p }),
        2 => (0..8_usize).prop_map(|p| Op::Cancel { p }),
        2 => Just(Op::Wake),
        2 => (1..900_i64).prop_map(|seconds| Op::Pass { seconds }),
    ]
}

/// How cautious a level is, the model's own way.
fn rank(level: Level) -> (u8, u32) {
    match level {
        Level::Auto => (0, 0),
        Level::Countdown { seconds } => (1, seconds),
        Level::Ask => (2, 0),
        Level::Never => (3, 0),
    }
}

/// An approval as stored: its key, by, revision, sends_at and withdrawn_at.
type Stored = (String, String, u32, Option<i64>, Option<i64>);

/// What the model knows of an approval it saw made.
#[derive(Clone, Debug)]
struct Made {
    by: Approver,
    revision: u32,
    sends_at: Option<Timestamp>,
}

struct World {
    store: Store,
    now: jiff::Timestamp,
    step: usize,
    /// The levels as the person set them: per kind, and per kind and scope.
    levels: BTreeMap<usize, Level>,
    overrides: BTreeMap<(usize, usize), Level>,
    /// The scopes each card's target was reported under.
    scopes: [BTreeSet<usize>; 4],
    /// Each proposal made, with its card.
    proposals: Vec<(ProposalId, usize)>,
    approvals: BTreeMap<String, Made>,
    withdrawn: BTreeSet<String>,
    posted: BTreeSet<String>,
    seen: BTreeSet<&'static str>,
}

impl World {
    fn new() -> Self {
        let mut store = world();
        declare_scopes(&mut store);
        Self {
            store,
            now: t("11:18"),
            step: 0,
            levels: BTreeMap::new(),
            overrides: BTreeMap::new(),
            // Dana's message under mentions; Marco's in #checkout-oncall; Priya's in
            // #design-review; nothing yet in #exec.
            scopes: [
                BTreeSet::from([0]),
                BTreeSet::from([2]),
                BTreeSet::from([3]),
                BTreeSet::new(),
            ],
            proposals: Vec::new(),
            approvals: BTreeMap::new(),
            withdrawn: BTreeSet::new(),
            posted: BTreeSet::new(),
            seen: BTreeSet::new(),
        }
    }

    /// The level the model gives card `card`'s target now.
    fn level(&self, card: usize) -> Level {
        let kind = CARD_KIND[card];
        let own = self.levels.get(&kind).copied().unwrap_or(Level::Ask);
        let applying = self
            .overrides
            .iter()
            .filter(|((k, s), _)| *k == kind && self.scopes[card].contains(s))
            .map(|(_, level)| *level)
            .max_by_key(|level| rank(*level));
        if let Some(level) = applying {
            return level;
        }
        let overridden = self.overrides.keys().any(|(k, _)| *k == kind);
        if overridden && self.scopes[card].is_empty() {
            return [own, Level::Ask]
                .into_iter()
                .max_by_key(|l| rank(*l))
                .unwrap();
        }
        own
    }

    fn pick(&self, p: usize) -> Option<(ProposalId, usize)> {
        (!self.proposals.is_empty()).then(|| self.proposals[p % self.proposals.len()].clone())
    }

    fn state(&self, id: &ProposalId) -> ProposalState {
        get(&self.store, id).brief.state
    }

    /// Every approval in the store, with when it was withdrawn.
    fn stored_approvals(&self) -> Vec<Stored> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare("SELECT idempotency_key, by, revision, sends_at, withdrawn_at FROM approvals")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// The approval made by this step, if one was: there is at most one per call here.
    fn new_approval(
        &self,
        before: &BTreeSet<String>,
    ) -> Option<(String, String, u32, Option<i64>)> {
        let mut new: Vec<_> = self
            .stored_approvals()
            .into_iter()
            .filter(|a| !before.contains(&a.0))
            .map(|(key, by, revision, sends_at, _)| (key, by, revision, sends_at))
            .collect();
        assert!(new.len() <= 1, "one approval per call: {new:?}");
        new.pop()
    }

    fn keys(&self) -> BTreeSet<String> {
        self.stored_approvals().into_iter().map(|a| a.0).collect()
    }

    /// Records an approval this step made, checking it is the one its call makes: `by` and,
    /// for a countdown, `sends_at` from the level the model gives.
    fn expect_made(&mut self, before: &BTreeSet<String>, by: Approver, level: Option<Level>) {
        let (key, stored_by, revision, sends_at) =
            self.new_approval(before).expect("an approval made");
        let want = match by {
            Approver::You => "you",
            Approver::Countdown => "countdown",
            Approver::Auto => "auto",
        };
        assert_eq!(stored_by, want, "approved by");
        let sends_at = sends_at.map(crate::store::time::from_ns);
        match level {
            Some(Level::Countdown { seconds }) => {
                let at = self
                    .now
                    .checked_add(SignedDuration::from_secs(i64::from(seconds)))
                    .unwrap();
                assert_eq!(sends_at, Some(Timestamp::from(at)), "sends_at");
            }
            _ => assert_eq!(sends_at, None, "only a countdown has sends_at"),
        }
        self.approvals.insert(
            key,
            Made {
                by,
                revision,
                sends_at,
            },
        );
    }

    fn effects(&mut self, effects: &[Effect], what: &'static str) {
        for effect in effects {
            let Effect::Post { key, body, .. } = effect else {
                continue;
            };
            let made = self
                .approvals
                .get(key.as_str())
                .unwrap_or_else(|| panic!("{what}: a Post of {key}, no approval the model saw"));
            assert!(
                !self.withdrawn.contains(key.as_str()),
                "{what}: a Post of {key}, withdrawn"
            );
            if let Some(sends_at) = made.sends_at {
                assert!(
                    Timestamp::from(self.now) >= sends_at,
                    "{what}: {key} posted before its sends_at"
                );
            }
            let body: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(
                body["context"]["revision"],
                json!(made.revision),
                "{what}: the revision approved"
            );
            assert!(
                self.posted.insert(key.to_string()),
                "{what}: {key} posted twice"
            );
            self.seen.insert(match made.by {
                Approver::You => "post by you",
                Approver::Countdown => "post by countdown",
                Approver::Auto => "post by auto",
            });
        }
    }

    /// The level just changed for `kind`: each countdown the levels started for it is still at
    /// *Countdown*.
    fn rechecked(&self, kind: usize) {
        for (id, card) in &self.proposals {
            if CARD_KIND[*card] != kind {
                continue;
            }
            if let ProposalState::CountingDown { approval, .. } = self.state(id)
                && approval.by == Approver::Countdown
            {
                assert!(
                    matches!(self.level(*card), Level::Countdown { .. }),
                    "{id} counts down by a level no longer at Countdown"
                );
            }
        }
    }

    fn apply(&mut self, op: &Op) {
        self.step += 1;
        let before = self.keys();
        match *op {
            Op::Level {
                kind: k,
                pick,
                confirmed,
            }
            | Op::Override {
                kind: k,
                pick,
                confirmed,
                ..
            } => {
                let within = match op {
                    Op::Override { scope: s, .. } => Some(*s),
                    _ => None,
                };
                let level = pick.level();
                let rev = self.store.autonomy().unwrap().revision.unwrap();
                let result = self.store.apply_autonomy(
                    &ApplyAutonomy {
                        revision: rev,
                        change: AutonomyChange::Set {
                            bridge: bridge("slack"),
                            kind: kind(KINDS[k]),
                            scope: within.map(|s| scope(SCOPES[s])),
                            level,
                            confirmed: level == Level::Auto && confirmed,
                        },
                    },
                    self.now,
                );
                if level == Level::Auto && !confirmed {
                    assert_invalid_at(result, "change.confirmed");
                    self.seen.insert("auto unconfirmed refused");
                    return;
                }
                let (_, out) = result.unwrap();
                match within {
                    Some(s) => {
                        self.overrides.insert((k, s), level);
                    }
                    None => {
                        self.levels.insert(k, level);
                    }
                }
                assert!(out.effects.is_empty(), "a level sends nothing");
                if !out.changed.is_empty() {
                    self.seen.insert("withdrawn by a level");
                }
                self.rechecked(k);
            }
            Op::Remove { kind: k, scope: s } => {
                if !self.overrides.contains_key(&(k, s)) {
                    // Wave 1 `ApplyAutonomy::check_against` rejects removing a missing override
                    // with InvalidParams (stale form) or NotFound.
                    let rev = self.store.autonomy().unwrap().revision.unwrap();
                    let result = self.store.apply_autonomy(
                        &ApplyAutonomy {
                            revision: rev,
                            change: AutonomyChange::Remove {
                                bridge: bridge("slack"),
                                kind: kind(KINDS[k]),
                                scope: scope(SCOPES[s]),
                                confirmed: false,
                            },
                        },
                        self.now,
                    );
                    assert!(matches!(
                        refused(result).code,
                        ApiErrorCode::NotFound | ApiErrorCode::InvalidParams
                    ));
                    return;
                }
                let rev = self.store.autonomy().unwrap().revision.unwrap();
                let needs_confirm = self.levels.get(&k) == Some(&Level::Auto)
                    || self
                        .overrides
                        .iter()
                        .any(|((ok, os), lvl)| *ok == k && *os != s && *lvl == Level::Auto);
                let result = self.store.apply_autonomy(
                    &ApplyAutonomy {
                        revision: rev,
                        change: AutonomyChange::Remove {
                            bridge: bridge("slack"),
                            kind: kind(KINDS[k]),
                            scope: scope(SCOPES[s]),
                            confirmed: needs_confirm,
                        },
                    },
                    self.now,
                );
                self.overrides.remove(&(k, s));
                result.unwrap();
                self.rechecked(k);
            }
            Op::Report { scope: s } => {
                dana_under(&mut self.store, SCOPES[s]);
                self.scopes[0].insert(s);
            }
            Op::ReportExec => {
                report(&mut self.store, "slack", exec_event());
                self.scopes[EXEC].insert(4);
            }
            Op::Unreadable { card } => {
                let what = kind(KINDS[CARD_KIND[card]]);
                let field = crate::basis::target_field(&what).unwrap();
                let mut params = dev(&previews()[CARDS[card]], &format!("k{}", self.step));
                params.payload[field] = json!("C0999");
                let proposals = count(&self.store, "proposals");
                assert_invalid_at(
                    self.store.propose(&params, &Author::Dev, &Accept, self.now),
                    &format!("payload.{field}"),
                );
                assert_eq!(self.keys(), before);
                assert_eq!(count(&self.store, "proposals"), proposals);
                self.seen.insert("an unreadable target refused");
            }
            Op::Propose { card } => {
                let level = self.level(card);
                let key = format!("k{}", self.step);
                let params = if card == EXEC {
                    if self.scopes[EXEC].is_empty()
                        && self.overrides.keys().any(|(k, _)| *k == CARD_KIND[EXEC])
                    {
                        self.seen.insert("an unknown target with an override");
                    }
                    to_exec(&key)
                } else {
                    dev(&previews()[CARDS[card]], &key)
                };
                let result = self.store.propose(&params, &Author::Dev, &Accept, self.now);
                if level == Level::Never {
                    assert_invalid_at(result, "kind");
                    assert_eq!(self.keys(), before);
                    self.seen.insert("never refused");
                    return;
                }
                let (proposed, out) = result.unwrap();
                self.proposals.push((proposed.proposal.clone(), card));
                match level {
                    Level::Ask => {
                        assert_eq!(self.state(&proposed.proposal), ProposalState::Pending);
                        assert!(self.new_approval(&before).is_none());
                    }
                    Level::Countdown { .. } => {
                        self.expect_made(&before, Approver::Countdown, Some(level));
                        assert_eq!(
                            self.state(&proposed.proposal).name(),
                            StateName::CountingDown
                        );
                        self.seen.insert("countdown by countdown");
                    }
                    Level::Auto => self.expect_made(&before, Approver::Auto, None),
                    Level::Never => panic!("a Never proposal made"),
                }
                self.effects(&out.effects, "propose");
            }
            Op::Approve { p } => {
                let Some((id, card)) = self.pick(p) else {
                    return;
                };
                let from = self.state(&id);
                let level = self.level(card);
                let result = self
                    .store
                    .approve(&approve_params(&self.store, &id), self.now);
                self.approved(&before, from, level, result, "approve");
            }
            Op::Edit { p } => {
                let Some((id, card)) = self.pick(p) else {
                    return;
                };
                let from = self.state(&id);
                let level = self.level(card);
                let mut payload = get(&self.store, &id).action.unwrap().payload;
                match payload.get("text") {
                    Some(_) => payload["text"] = json!(format!("edit {}", self.step)),
                    None => payload["emoji"] = json!(format!("e{}", self.step % 7)),
                }
                let params = edit_params(&self.store, &id, payload);
                let result = self.store.edit_and_approve(&params, &Accept, self.now);
                // Edit approves the new revision as from pending.
                let from = match from {
                    ProposalState::CountingDown { approval, .. } if result.is_ok() => {
                        self.withdrawn.insert(approval.idempotency_key.to_string());
                        ProposalState::Pending
                    }
                    other => other,
                };
                self.approved(&before, from, level, result, "edit");
            }
            Op::Draft { p } => {
                let Some((id, _)) = self.pick(p) else { return };
                let from = self.state(&id);
                let brief = get(&self.store, &id);
                let What::Action(action) = brief.brief.what else {
                    panic!("a suggestion")
                };
                let result = self.store.save_draft(
                    &SaveDraft {
                        id: id.clone(),
                        base_revision: action.revision,
                        payload: Some(json!({"text": "half typed"})),
                    },
                    self.now,
                );
                match from {
                    ProposalState::CountingDown { approval, .. } => {
                        assert_eq!(result.unwrap().state, ProposalState::Pending);
                        self.withdrawn.insert(approval.idempotency_key.to_string());
                        self.seen.insert("withdrawn by a draft");
                    }
                    ProposalState::Pending
                    | ProposalState::Failed { .. }
                    | ProposalState::Expired { .. } => {
                        assert_eq!(result.unwrap().state, from);
                    }
                    _ => assert_eq!(refused(result).code, ApiErrorCode::Conflict),
                }
            }
            Op::Cancel { p } => {
                let Some((id, _)) = self.pick(p) else { return };
                let from = self.state(&id);
                let result = self
                    .store
                    .cancel_countdown(&CancelCountdown { id: id.clone() }, self.now);
                match from {
                    ProposalState::CountingDown { approval, .. } => {
                        assert_eq!(result.unwrap().state, ProposalState::Pending);
                        self.withdrawn.insert(approval.idempotency_key.to_string());
                        self.seen.insert("cancelled");
                    }
                    _ => assert_eq!(refused(result).code, ApiErrorCode::Conflict),
                }
            }
            Op::Wake => {
                let out = self.store.wake(self.now).unwrap();
                self.effects(&out.effects, "wake");
                assert!(
                    self.new_approval(&before).is_none(),
                    "a wake approves nothing"
                );
                let due: i64 = self
                    .store
                    .connection()
                    .query_row(
                        "SELECT count(*) FROM countdowns WHERE sends_at <= ?1",
                        [crate::store::time::to_ns(self.now.into()).unwrap()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(due, 0, "a wake ends every countdown due");
            }
            Op::Pass { seconds } => {
                self.now = self
                    .now
                    .checked_add(SignedDuration::from_secs(seconds))
                    .unwrap();
            }
        }
    }

    /// Checks what an approval did, from state `from`, at the model's `level`.
    fn approved(
        &mut self,
        before: &BTreeSet<String>,
        from: ProposalState,
        level: Level,
        result: Result<super::super::Approved<ProposalBrief>, CallError>,
        what: &'static str,
    ) {
        match from {
            ProposalState::CountingDown { approval, .. } => {
                let approved = result.unwrap();
                self.withdrawn.insert(approval.idempotency_key.to_string());
                self.expect_made(before, Approver::You, None);
                assert_eq!(approved.answer.state.name(), StateName::Sending, "{what}");
                self.seen.insert("approved in a countdown");
                self.effects(&approved.effects, what);
            }
            ProposalState::Pending
            | ProposalState::Failed { .. }
            | ProposalState::Expired { .. } => {
                let approved = result.unwrap();
                match level {
                    Level::Countdown { .. } => {
                        self.expect_made(before, Approver::You, Some(level));
                        assert_eq!(approved.answer.state.name(), StateName::CountingDown);
                        self.seen.insert("countdown by you");
                    }
                    _ => {
                        self.expect_made(before, Approver::You, None);
                        assert_eq!(approved.answer.state.name(), StateName::Sending);
                    }
                }
                self.effects(&approved.effects, what);
            }
            _ => assert_eq!(refused(result).code, ApiErrorCode::Conflict, "{what}"),
        }
    }

    /// What holds after every step.
    fn holds(&mut self) {
        // Withdrawals the store made on its own (a level, its bridge) join the model's.
        for (key, _, _, _, withdrawn) in self.stored_approvals() {
            if withdrawn.is_some() {
                self.withdrawn.insert(key);
            }
        }
        for (key, by, ..) in self.stored_approvals() {
            assert!(
                self.approvals.contains_key(&key),
                "an approval {key} by {by} no call of the model made"
            );
        }
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT c.idempotency_key, c.proposal_id, c.sends_at, a.withdrawn_at,
                        a.revision = p.revision, a.sends_at = c.sends_at
                 FROM countdowns c JOIN approvals a USING (idempotency_key)
                   JOIN proposals p ON p.id = c.proposal_id",
            )
            .unwrap();
        let live: Vec<(String, String, i64, Option<i64>, bool, bool)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let next = self.store.next_wake().unwrap();
        for (key, proposal, sends_at, withdrawn, current, same) in live {
            assert!(withdrawn.is_none(), "{key}: a live countdown withdrawn");
            assert!(current, "{key}: a live countdown of another revision");
            assert!(same, "{key}: its approval's sends_at");
            let sends_at = crate::store::time::from_ns(sends_at);
            assert!(
                next.is_some_and(|n| n <= sends_at),
                "next_wake after {key}'s end"
            );
            let id = ProposalId::try_from(proposal.as_str()).unwrap();
            let ProposalState::CountingDown {
                approval,
                sends_at: shown,
            } = self.state(&id)
            else {
                panic!("{key}: its card isn't counting down")
            };
            assert_eq!(approval.idempotency_key.as_str(), key);
            assert_eq!(shown, sends_at);
        }
        // Every card counting down has its live countdown.
        for (id, _) in &self.proposals {
            if let ProposalState::CountingDown { approval, .. } = self.state(id) {
                let live: i64 = self
                    .store
                    .connection()
                    .query_row(
                        "SELECT count(*) FROM countdowns WHERE idempotency_key = ?1",
                        [approval.idempotency_key.as_str()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(live, 1, "{id} counts down with no live countdown");
            }
        }
        // No action for an approval withdrawn.
        for key in &self.withdrawn {
            let actions: i64 = self
                .store
                .connection()
                .query_row(
                    "SELECT count(*) FROM actions WHERE idempotency_key = ?1",
                    [key],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(actions, 0, "{key}: withdrawn, and reserved");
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
fn autonomy_holds_whatever_the_person_and_time_do() {
    let config = Config {
        cases: cases(),
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        ..Config::default()
    };
    let mut runner =
        TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &SEED));
    let ops = proptest::collection::vec(op(), 1..MAX_STEPS);
    let seen = std::sync::Mutex::new(BTreeSet::new());
    runner
        .run(&ops, |ops| {
            let mut w = World::new();
            w.holds();
            for op in &ops {
                w.apply(op);
                w.holds();
            }
            seen.lock().unwrap().extend(w.seen.iter().copied());
            Ok(())
        })
        .unwrap();
    // The runs reach what they are meant to test, so a model gone quiet fails.
    let seen = seen.into_inner().unwrap();
    for path in [
        "auto unconfirmed refused",
        "never refused",
        "countdown by countdown",
        "countdown by you",
        "approved in a countdown",
        "withdrawn by a level",
        "withdrawn by a draft",
        "cancelled",
        "an unknown target with an override",
        "an unreadable target refused",
        "post by you",
        "post by countdown",
        "post by auto",
    ] {
        assert!(seen.contains(path), "no run reached {path}: {seen:?}");
    }
}
