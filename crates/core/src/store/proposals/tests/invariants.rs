//! I1 and I2 over any sequence of calls: every action row's body is an approval's revision,
//! exactly, at that revision's hash and preconditions; no action exists without its approval;
//! every approval's key is new; and a refused call writes nothing.

use std::collections::HashSet;

use armageddon_proto::local_api::proposals::{
    ApproveGroup, Defer, DeferProposal, DismissProposal, RejectProposal, RestoreProposal, SaveDraft,
};
use armageddon_proto::local_api::{ProposalState, StateName};
use armageddon_proto::{ActionRequest, ActionStatus, ErrorCode, ErrorDetail, IdempotencyKey, jcs};
use proptest::prelude::*;

use super::*;
use crate::effects::{Effect, Pushed};

#[derive(Clone, Debug)]
enum Op {
    Propose {
        kind: u8,
    },
    Approve {
        p: usize,
        good: bool,
    },
    Edit {
        p: usize,
        text: u8,
        good: bool,
    },
    Group {
        ps: Vec<usize>,
        good: bool,
    },
    Draft {
        p: usize,
        some: bool,
    },
    Defer {
        p: usize,
    },
    Reject {
        p: usize,
    },
    Dismiss {
        p: usize,
    },
    Restore {
        p: usize,
    },
    /// The bridge reports a failure.
    Fail {
        p: usize,
    },
    /// The bridge rejected a send past its deadline.
    Expire {
        p: usize,
    },
}

fn op() -> impl Strategy<Value = Op> {
    let p = any::<usize>();
    prop_oneof![
        2 => any::<u8>().prop_map(|kind| Op::Propose { kind }),
        4 => (p, any::<bool>()).prop_map(|(p, good)| Op::Approve { p, good }),
        3 => (p, any::<u8>(), any::<bool>())
            .prop_map(|(p, text, good)| Op::Edit { p, text, good }),
        2 => (prop::collection::vec(any::<usize>(), 1..5), any::<bool>())
            .prop_map(|(ps, good)| Op::Group { ps, good }),
        1 => (p, any::<bool>()).prop_map(|(p, some)| Op::Draft { p, some }),
        1 => p.prop_map(|p| Op::Defer { p }),
        1 => p.prop_map(|p| Op::Reject { p }),
        1 => p.prop_map(|p| Op::Dismiss { p }),
        1 => p.prop_map(|p| Op::Restore { p }),
        2 => p.prop_map(|p| Op::Fail { p }),
        2 => p.prop_map(|p| Op::Expire { p }),
    ]
}

/// The cards the sequence proposes: Dana's reply, PAY-42's move, the comment on pay/api!118,
/// the post in #checkout-oncall and the reaction to Priya: each kind's preconditions in play.
fn cards() -> Vec<Proposal> {
    previews()
        .into_iter()
        .filter(|c| c.action.is_some())
        .collect()
}

struct Run {
    store: Store,
    ids: Vec<ProposalId>,
    keys: HashSet<IdempotencyKey>,
    proposed: u32,
    minute: u32,
}

impl Run {
    fn now(&mut self) -> jiff::Timestamp {
        self.minute += 1;
        t(&format!(
            "{:02}:{:02}",
            12 + self.minute / 60,
            self.minute % 60
        ))
    }

    fn pick(&self, p: usize) -> Option<ProposalId> {
        (!self.ids.is_empty()).then(|| self.ids[p % self.ids.len()].clone())
    }

    /// Every new key is new: no approval reuses one (I2).
    fn take(&mut self, effects: &[Effect]) {
        for effect in effects {
            let Effect::Post {
                key, bridge, body, ..
            } = effect
            else {
                continue;
            };
            assert!(self.keys.insert(key.clone()), "{key} was used before");
            let (theirs, stored): (String, Vec<u8>) = self
                .store
                .connection()
                .query_row(
                    "SELECT p.bridge_id, a.body FROM actions a
                     JOIN proposals p ON p.id = a.proposal_id WHERE a.idempotency_key = ?1",
                    [key.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                bridge.as_str(),
                theirs,
                "the Post goes to the proposal's bridge"
            );
            assert_eq!(*body, stored, "the Post carries the stored bytes");
        }
    }

    fn apply(&mut self, op: &Op) {
        let now = self.now();
        let before = dump(&self.store);
        let result: Result<(), CallError> = match op {
            Op::Propose { kind } => {
                let cards = cards();
                let card = &cards[usize::from(*kind) % cards.len()];
                self.proposed += 1;
                let key = format!("p{}", self.proposed);
                let id = self
                    .store
                    .propose(&dev(card, &key), &Author::Dev, &Accept, now)
                    .unwrap()
                    .0
                    .proposal;
                self.ids.push(id);
                return;
            }
            Op::Approve { p, good } => {
                let Some(id) = self.pick(*p) else { return };
                let mut params = approve_params(&self.store, &id);
                if !good {
                    params.revision += 1;
                }
                self.store
                    .approve(&params, now)
                    .map(|a| self.take(&a.effects))
            }
            Op::Edit { p, text, good } => {
                let Some(id) = self.pick(*p) else { return };
                let mut payload = get(&self.store, &id).action.unwrap().payload;
                payload["text"] = json!(format!("edited {text}"));
                let mut params = edit_params(&self.store, &id, payload);
                if !good {
                    params.payload_hash =
                        PayloadHash::of("message.reply", &params.payload, &Default::default())
                            .unwrap();
                }
                self.store
                    .edit_and_approve(&params, &Accept, now)
                    .map(|a| self.take(&a.effects))
            }
            Op::Group { ps, good } => {
                let mut items: Vec<Approve> = Vec::new();
                for p in ps {
                    let Some(id) = self.pick(*p) else { return };
                    if items.iter().all(|i| i.id != id) {
                        items.push(approve_params(&self.store, &id));
                    }
                }
                if !good {
                    items[0].revision += 1;
                }
                self.store
                    .approve_group(&ApproveGroup { items }, now)
                    .map(|a| self.take(&a.effects))
            }
            Op::Draft { p, some } => {
                let Some(id) = self.pick(*p) else { return };
                let base_revision = approve_params(&self.store, &id).revision;
                self.store
                    .save_draft(
                        &SaveDraft {
                            id,
                            base_revision,
                            payload: some.then(|| json!({"text": "draft"})),
                        },
                        now,
                    )
                    .map(drop)
            }
            Op::Defer { p } => {
                let Some(id) = self.pick(*p) else { return };
                let until = Defer::Time {
                    at: t("18:00").into(),
                };
                self.store
                    .defer(&DeferProposal { id, until }, now)
                    .map(drop)
            }
            Op::Reject { p } => {
                let Some(id) = self.pick(*p) else { return };
                self.store
                    .reject(&RejectProposal { id, reason: None }, now)
                    .map(drop)
            }
            Op::Dismiss { p } => {
                let Some(id) = self.pick(*p) else { return };
                self.store.dismiss(&DismissProposal { id }, now).map(drop)
            }
            Op::Restore { p } => {
                let Some(id) = self.pick(*p) else { return };
                self.store.restore(&RestoreProposal { id }, now).map(drop)
            }
            Op::Fail { p } | Op::Expire { p } => {
                let Some(id) = self.pick(*p) else { return };
                let brief = get(&self.store, &id).brief;
                if let ProposalState::Sending { approval, .. } = brief.state {
                    let What::Action(action) = brief.what else {
                        panic!()
                    };
                    // Restore reads the action itself. Keep it and its card in sync
                    // by settling the actual reservation through the executor.
                    let key = &approval.idempotency_key;
                    let outcome = match op {
                        Op::Fail { .. } => super::results::outcome(key, ActionStatus::Failed, now),
                        _ => {
                            let mut expired =
                                super::results::outcome(key, ActionStatus::Rejected, now);
                            expired.error = Some(ErrorDetail::new(ErrorCode::Expired, "deadline"));
                            expired
                        }
                    };
                    let (pushed, out) = self
                        .store
                        .outcome_pushed(&action.bridge, outcome, now)
                        .unwrap();
                    assert_eq!(pushed, Pushed::Recorded);
                    assert!(out.effects.is_empty());
                }
                return;
            }
        };
        match result {
            Ok(()) => {}
            Err(CallError::Refused(_)) => {
                assert_eq!(dump(&self.store), before, "{op:?} was refused but wrote");
            }
            Err(other) => panic!("{op:?}: {other}"),
        }
    }

    /// I1 and I2, over every row.
    fn check(&self) {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT a.idempotency_key, a.proposal_id, a.revision, a.body,
                        ap.idempotency_key, ap.revision, r.payload, r.preconditions,
                        r.payload_hash, p.kind, a.bridge_id, p.bridge_id
                 FROM actions a
                 LEFT JOIN approvals ap ON ap.idempotency_key = a.idempotency_key
                   AND ap.proposal_id = a.proposal_id
                 LEFT JOIN revisions r ON r.proposal_id = a.proposal_id AND r.n = a.revision
                 LEFT JOIN proposals p ON p.id = a.proposal_id",
            )
            .unwrap();
        let mut rows = stmt.query([]).unwrap();
        let mut actions = 0;
        while let Some(row) = rows.next().unwrap() {
            actions += 1;
            let key: String = row.get(0).unwrap();
            let proposal: String = row.get(1).unwrap();
            let revision: u32 = row.get(2).unwrap();
            let body: Vec<u8> = row.get(3).unwrap();
            let approval: Option<String> = row.get(4).unwrap();
            let approved_revision: Option<u32> = row.get(5).unwrap();
            assert_eq!(
                approval.as_deref(),
                Some(key.as_str()),
                "an action without its approval"
            );
            assert_eq!(
                approved_revision,
                Some(revision),
                "an action of another revision"
            );
            let payload: String = row.get(6).unwrap();
            let preconditions: String = row.get(7).unwrap();
            let hash: String = row.get(8).unwrap();
            let kind: String = row.get(9).unwrap();
            let to: String = row.get(10).unwrap();
            let theirs: Option<String> = row.get(11).unwrap();
            assert_eq!(Some(to), theirs, "an action goes to its proposal's bridge");

            let text = std::str::from_utf8(&body).unwrap();
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(jcs::to_string(&value).unwrap(), text, "the body is JCS");
            let request: ActionRequest = serde_json::from_value(value).unwrap();
            assert_eq!(request.idempotency_key.as_str(), key);
            assert_eq!(request.kind.as_str(), kind);
            let context = request.context.as_ref().unwrap();
            assert_eq!(context.proposal_id.as_ref().unwrap().as_str(), proposal);
            assert_eq!(context.revision, Some(revision));
            assert_eq!(
                request.payload,
                serde_json::from_str::<Value>(&payload).unwrap()
            );
            assert_eq!(
                jcs::to_string(&serde_json::to_value(&request.preconditions).unwrap()).unwrap(),
                preconditions,
                "the revision's preconditions, exactly"
            );
            assert_eq!(request.payload_hash().unwrap().to_string(), hash);
        }
        let (approvals, keys): (i64, i64) = conn
            .query_row(
                "SELECT count(*), count(DISTINCT idempotency_key) FROM approvals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(approvals, keys, "keys are unique");
        assert_eq!(
            actions, approvals,
            "in this item each approval reserves its action at once"
        );
        assert_eq!(usize::try_from(approvals).unwrap(), self.keys.len());

        // A state that carries an approval names one the store holds, of the same revision.
        for id in &self.ids {
            let state = get(&self.store, id).brief.state;
            let approval = match &state {
                ProposalState::Sending { approval, .. }
                | ProposalState::Failed { approval, .. }
                | ProposalState::Expired { approval, .. } => approval,
                _ => continue,
            };
            let revision: u32 = conn
                .query_row(
                    "SELECT revision FROM actions WHERE idempotency_key = ?1 AND proposal_id = ?2",
                    rusqlite::params![approval.idempotency_key.as_str(), id.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(revision, approval.revision, "{:?}", state.name());
            assert_ne!(state.name(), StateName::Pending);
            assert_eq!(
                self.store.action_state(&approval.idempotency_key).unwrap(),
                Some(state)
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_action_is_exactly_an_approved_revision(ops in prop::collection::vec(op(), 1..40)) {
        let mut run = Run {
            store: world(),
            ids: Vec::new(),
            keys: HashSet::new(),
            proposed: 0,
            minute: 0,
        };
        for op in &ops {
            run.apply(op);
        }
        run.check();
    }
}
