//! The executor's tests: SPEC §21.3 and §21.4, every state against every input, the check
//! before sending, the database's own rules, and a model of an honest bridge driven at random.

mod acked;
mod calls;
mod check;
mod db;
mod found;
mod model;
mod readd;
mod restore;
mod table;
mod walkthroughs;

use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{
    ActionOutcome, ActionReply, ActionStatus, ErrorCode, ErrorDetail, IdempotencyKey, Receipt,
    Timestamp,
};
use jiff::SignedDuration;

use super::ActionState;
use crate::effects::{Effect, Executed};
use crate::store::Store;
use crate::store::proposals::tests::{approve_params, get, reply, t, world};

/// `hm` plus `s` seconds.
fn at(hm: &str, s: i64) -> jiff::Timestamp {
    t(hm).checked_add(SignedDuration::from_secs(s)).unwrap()
}

/// Dana's reply proposed at 11:18 and approved at 11:24 (deadline 11:39): the proposal, its key
/// and the first Post's call.
fn approved(store: &mut Store, name: &str) -> (ProposalId, IdempotencyKey, u32) {
    let id = reply(store, name);
    let done = store
        .approve(&approve_params(store, &id), t("11:24"))
        .unwrap();
    let Some(Effect::Post { key, call, .. }) = done.effects.first().cloned() else {
        panic!("no Post: {:?}", done.effects)
    };
    (id, key, call)
}

/// A world with one action approved: its proposal, key and Post call.
fn one() -> (Store, ProposalId, IdempotencyKey, u32) {
    let mut store = world();
    let (id, key, call) = approved(&mut store, "one");
    (store, id, key, call)
}

fn state(store: &Store, key: &IdempotencyKey) -> ActionState {
    let text: String = store
        .connection()
        .query_row(
            "SELECT state FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    ActionState::parse(&text).unwrap()
}

fn card(store: &Store, id: &ProposalId) -> ProposalState {
    get(store, id).brief.state
}

/// The one Post in `out`: its call and body.
#[track_caller]
fn post(out: &Executed) -> (u32, Vec<u8>) {
    let posts: Vec<_> = out
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Post { call, body, .. } => Some((*call, body.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(posts.len(), 1, "one Post: {out:?}");
    posts.into_iter().next().unwrap()
}

/// The one Get in `out`: its call.
#[track_caller]
fn get_call(out: &Executed) -> u32 {
    let gets: Vec<_> = out
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Get { call, .. } => Some(*call),
            _ => None,
        })
        .collect();
    assert_eq!(gets.len(), 1, "one Get: {out:?}");
    gets[0]
}

/// Whether `out` calls out: a Post or a Get.
fn calls_out(out: &Executed) -> bool {
    out.effects
        .iter()
        .any(|e| matches!(e, Effect::Post { .. } | Effect::Get { .. }))
}

fn body(store: &Store, key: &IdempotencyKey) -> Vec<u8> {
    store
        .connection()
        .query_row(
            "SELECT body FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

fn outcome(key: &IdempotencyKey, status: ActionStatus, at: jiff::Timestamp) -> ActionOutcome {
    let error = matches!(status, ActionStatus::Failed | ActionStatus::Rejected).then(|| {
        ErrorDetail::new(
            if status == ActionStatus::Rejected {
                ErrorCode::InvalidPayload
            } else {
                ErrorCode::UpstreamError
            },
            "no",
        )
    });
    let receipt = (status == ActionStatus::Succeeded).then(|| Receipt {
        external_id: Some("1734260714.000300".try_into().unwrap()),
        r#ref: Some("slack:msg:C0123:1734260714.000300".parse().unwrap()),
        url: None,
    });
    ActionOutcome {
        idempotency_key: key.clone(),
        status,
        at: Timestamp::from(at),
        receipt,
        error,
    }
}

fn final_reply(o: ActionOutcome) -> ActionReply {
    ActionReply::Final {
        outcome: Box::new(o),
    }
}

/// Every call the executor's loop made for `key`: (call, why, answer).
fn calls(store: &Store, key: &IdempotencyKey) -> Vec<(String, String, Option<String>)> {
    let conn = store.connection();
    let mut stmt = conn
        .prepare("SELECT call, why, answer FROM action_calls WHERE idempotency_key = ?1 ORDER BY n")
        .unwrap();
    stmt.query_map([key.as_str()], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}
