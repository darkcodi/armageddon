//! Approving: `proposals.approve`, `proposals.edit_and_approve` and `proposals.approve_group`.
//! Each approval is a new key, reserved with the exact bytes the executor will send.

use armageddon_proto::local_api::proposals::{
    Approve, ApproveGroup, EditAndApprove, GroupApproved, SendStep,
};
use armageddon_proto::local_api::{Approval, Approver, ProposalBrief, ProposalState};
use armageddon_proto::{ActionContext, ActionRequest, OpaqueId, PayloadHash, Timestamp, jcs};
use jiff::SignedDuration;
use rusqlite::{Connection, TransactionBehavior, params};

use super::executor;
use super::{
    APPROVABLE, Approved, CallError, Happened, Kind, PayloadCheck, Row, add_activity, answer,
    approver_str, conflict, invalid, invalid_all, load, load_or_not_found, not_found, ns, revision,
    set_state, suggestion_refused,
};
use crate::effects::Executed;
use crate::store::{Store, StoreError};

/// How long an approval may wait before it begins: SPEC §12.3's deadline, plan §3.4's default.
pub const DEADLINE: SignedDuration = SignedDuration::from_mins(15);

/// Why a proposal can't be approved as asked.
enum Refusal {
    Suggestion,
    Conflict,
}

/// Whether `row` can be approved at `revision` with `hash`: an action, in a state that takes an
/// approval, at its current revision, whose hash is the one shown.
fn approvable(
    conn: &Connection,
    row: &Row,
    revision: u32,
    hash: &PayloadHash,
) -> Result<Result<(), Refusal>, StoreError> {
    let Kind::Action { revision: n, .. } = &row.what else {
        return Ok(Err(Refusal::Suggestion));
    };
    if !APPROVABLE.contains(&row.state.name()) || revision != *n {
        return Ok(Err(Refusal::Conflict));
    }
    if super::revision(conn, &row.id, *n)?.payload_hash != *hash {
        return Ok(Err(Refusal::Conflict));
    }
    Ok(Ok(()))
}

/// Approves `row`'s current revision `by`: the approval with a new key and its deadline, the
/// action reserved with the JCS bytes of its whole `POST /v1/actions` body, the state
/// `sending{reserved}` and the Activity row; then the executor begins it, in the same
/// transaction ([`executor::start`]): its first Post, recorded before it goes, or `not_sent`
/// when the store already knows a precondition broken.
fn reserve(
    conn: &Connection,
    row: &Row,
    by: Approver,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    let Kind::Action {
        bridge,
        kind,
        revision: n,
    } = &row.what
    else {
        return Err(StoreError::decode("proposal", "a suggestion reserved").into());
    };
    let key = crate::ids::idempotency_key(now)?;
    let at = Timestamp::from(now);
    let deadline = Timestamp::from(
        now.checked_add(DEADLINE)
            .map_err(|_| StoreError::Clock(at))?,
    );
    conn.prepare_cached(
        "INSERT INTO approvals (idempotency_key, proposal_id, revision, by, at, deadline)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        key.as_str(),
        row.id.as_str(),
        n,
        approver_str(by),
        ns(at)?,
        ns(deadline)?
    ])?;

    let revision = revision(conn, &row.id, *n)?;
    let request = ActionRequest {
        idempotency_key: key.clone(),
        kind: kind.clone(),
        payload: revision.payload,
        preconditions: revision.preconditions,
        deadline,
        context: Some(ActionContext {
            proposal_id: Some(
                OpaqueId::try_from(row.id.as_str())
                    .map_err(|e| StoreError::decode("proposal id", e))?,
            ),
            revision: Some(*n),
            approved_at: Some(at),
        }),
    };
    let value = serde_json::to_value(&request).map_err(|e| StoreError::decode("action", e))?;
    // The payload and preconditions were stored in JCS, so they have a canonical form.
    let body = jcs::to_string(&value).map_err(|e| StoreError::decode("action", e))?;
    conn.prepare_cached(
        "INSERT INTO actions
           (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'reserved', ?6)",
    )?
    .execute(params![
        key.as_str(),
        row.id.as_str(),
        n,
        bridge.as_str(),
        body.as_bytes(),
        ns(at)?
    ])?;

    let state = ProposalState::Sending {
        approval: Approval {
            by,
            at,
            revision: *n,
            idempotency_key: key.clone(),
            deadline,
        },
        step: SendStep::Reserved,
    };
    set_state(conn, &row.id, &state, now)?;
    add_activity(conn, row, Happened::Action(&key), now)?;
    conn.prepare_cached("DELETE FROM drafts WHERE proposal_id = ?1")?
        .execute([row.id.as_str()])?;
    executor::start(conn, &key, now, out)?;
    Ok(())
}

impl Store {
    /// `proposals.approve`: approves the current revision exactly as shown, by you. It takes
    /// `pending`, and `failed` or `expired` as a retry with a new key. A suggestion is
    /// `invalid_params` at `id`; another state, another revision or another hash is `conflict`.
    pub fn approve(
        &mut self,
        params: &Approve,
        now: jiff::Timestamp,
    ) -> Result<Approved<ProposalBrief>, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        match approvable(&tx, &row, params.revision, &params.payload_hash)? {
            Ok(()) => {}
            Err(Refusal::Suggestion) => return Err(suggestion_refused("id")),
            Err(Refusal::Conflict) => return Err(conflict(vec![row.conflict()])),
        }
        let mut out = Executed::default();
        reserve(&tx, &row, Approver::You, now, &mut out)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(Approved {
            answer: brief,
            effects: out.effects,
        })
    }

    /// `proposals.edit_and_approve`: makes revision n+1 from your edit, with the base
    /// revision's preconditions, and approves it, in one step. The hash must be n+1's as core
    /// computes it; any refusal writes nothing. The draft is gone.
    pub fn edit_and_approve(
        &mut self,
        params: &EditAndApprove,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<Approved<ProposalBrief>, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut row = load_or_not_found(&tx, &params.id)?;
        let Kind::Action {
            bridge,
            kind,
            revision: n,
        } = &mut row.what
        else {
            return Err(suggestion_refused("id"));
        };
        if !APPROVABLE.contains(&row.state.name()) || params.base_revision != *n {
            return Err(conflict(vec![row.conflict()]));
        }
        check
            .check(bridge, kind, &params.payload)
            .map_err(invalid_all)?;
        let base = revision(&tx, &row.id, *n)?;
        let hash = PayloadHash::of(kind.as_str(), &params.payload, base.preconditions.as_map())
            .map_err(|e| invalid("payload", e.to_string()))?;
        let payload =
            jcs::to_string(&params.payload).map_err(|e| invalid("payload", e.to_string()))?;
        if hash != params.payload_hash {
            return Err(conflict(vec![row.conflict()]));
        }
        let next = n
            .checked_add(1)
            .ok_or_else(|| invalid("base_revision", "no revision follows it"))?;
        let author = serde_json::to_string(&armageddon_proto::local_api::proposals::Author::You)
            .map_err(|e| StoreError::decode("author", e))?;
        tx.prepare_cached(
            "INSERT INTO revisions
               (proposal_id, n, payload, preconditions, payload_hash, author, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            row.id.as_str(),
            next,
            payload,
            base.preconditions_text,
            hash.to_string(),
            author,
            ns(Timestamp::from(now))?
        ])?;
        tx.prepare_cached("UPDATE proposals SET revision = ?2 WHERE id = ?1")?
            .execute(params![row.id.as_str(), next])?;
        *n = next;
        let mut out = Executed::default();
        reserve(&tx, &row, Approver::You, now, &mut out)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(Approved {
            answer: brief,
            effects: out.effects,
        })
    }

    /// `proposals.approve_group`: each as [`Store::approve`], all or nothing. An unknown id is
    /// `not_found`; suggestions are `invalid_params` at `items[i].id`; if any other differs,
    /// none is approved and `conflict` lists every one that did, in the order given.
    pub fn approve_group(
        &mut self,
        params: &ApproveGroup,
        now: jiff::Timestamp,
    ) -> Result<Approved<GroupApproved>, CallError> {
        params.check().map_err(invalid_all)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut rows = Vec::with_capacity(params.items.len());
        for item in &params.items {
            rows.push(
                load(&tx, &item.id)?
                    .ok_or_else(|| not_found(format!("no proposal {}", item.id)))?,
            );
        }
        let mut suggestions = Vec::new();
        let mut conflicts = Vec::new();
        for (i, (item, row)) in params.items.iter().zip(&rows).enumerate() {
            match approvable(&tx, row, item.revision, &item.payload_hash)? {
                Ok(()) => {}
                Err(Refusal::Suggestion) => {
                    suggestions.push(armageddon_proto::error::Problem::new(
                        format!("items[{i}].id"),
                        "a suggestion sends nothing: it is accepted or dismissed",
                    ))
                }
                Err(Refusal::Conflict) => conflicts.push(row.conflict()),
            }
        }
        if !suggestions.is_empty() {
            return Err(invalid_all(suggestions));
        }
        if !conflicts.is_empty() {
            return Err(conflict(conflicts));
        }
        let mut out = Executed::default();
        let mut answers = Vec::with_capacity(rows.len());
        for row in &rows {
            reserve(&tx, row, Approver::You, now, &mut out)?;
            answers.push(answer(&tx, &row.id)?);
        }
        tx.commit()?;
        Ok(Approved {
            answer: GroupApproved { rows: answers },
            effects: out.effects,
        })
    }
}
