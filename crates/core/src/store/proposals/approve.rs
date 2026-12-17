//! Approving individual actions, explicit lists and reviewed Inbox workstreams.
//! Each approval is a new key. One that sends is reserved with the exact bytes the executor
//! will send; one for a kind at *Countdown* in its scope starts a countdown ([`countdown`]).

mod workstream;

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{
    Approve, ApproveGroup, EditAndApprove, GroupApproved, SendStep, check_preview_fields,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};
use armageddon_proto::local_api::{Approval, Approver, ProposalBrief, ProposalState};
use armageddon_proto::{
    ActionContext, ActionRequest, OpaqueId, PayloadHash, Preconditions, Timestamp, jcs,
};
use jiff::SignedDuration;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::autonomy::readable_target;
use super::incident::guard;
use super::{
    APPROVABLE, Approved, CallError, Happened, Kind, PayloadCheck, Row, add_activity, answer,
    approver_str, conflict, invalid, invalid_all, load, load_or_not_found, not_found, ns, revision,
    set_state, suggestion_refused,
};
use super::{countdown, executor};
use crate::effects::Executed;
use crate::store::{Store, StoreError};

/// How long an approval may wait before it begins: SPEC §12.3's deadline, plan §3.4's default.
pub const DEADLINE: SignedDuration = SignedDuration::from_mins(15);

/// Why a proposal can't be approved as asked.
enum Refusal {
    Suggestion,
    Conflict,
    Preview(Problem),
}

/// Whether `row` can be approved at `revision` with `hash`: an action, in a state that takes an
/// approval, at its current revision, whose hash is the one shown.
fn approvable(
    conn: &Connection,
    row: &Row,
    revision: u32,
    hash: &PayloadHash,
) -> Result<Result<Preconditions, Refusal>, StoreError> {
    let Kind::Action {
        kind, revision: n, ..
    } = &row.what
    else {
        return Ok(Err(Refusal::Suggestion));
    };
    if row.orphaned || !APPROVABLE.contains(&row.state.name()) || revision != *n {
        return Ok(Err(Refusal::Conflict));
    }
    let stored = super::revision(conn, &row.id, *n)?;
    if stored.payload_hash != *hash
        || super::stale::head::stale(conn, row)?.is_some()
        || super::push::cause(conn, &row.id)?.is_some()
        || (kind.as_str() == "ticket.transition" && super::fixes::retired(conn, &row.id)?)
    {
        return Ok(Err(Refusal::Conflict));
    }
    // An older daemon may have accepted fields the card doesn't show.
    Ok(check_preview_fields(kind, &stored.payload)
        .map(|()| stored.preconditions)
        .map_err(Refusal::Preview))
}

/// Neither a removal nor a missing current declaration permits approval.
fn unavailable(conn: &Connection, row: &Row) -> Result<Option<CallError>, StoreError> {
    let Kind::Action { bridge, .. } = &row.what else {
        return Ok(None);
    };
    let blocked: Option<(String, bool)> = conn
        .prepare_cached(
            "SELECT name, removing FROM bridges b WHERE bridge_id = ?1
            AND (removing = 1 OR NOT EXISTS (SELECT 1 FROM hellos WHERE bridge_id = b.bridge_id))",
        )?
        .query_row([bridge.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(blocked.map(|(name, removing)| {
        let message = if removing {
            format!("{name} is being removed")
        } else {
            format!("Waiting for {name} to say hello again")
        };
        let mut error = ApiError::new(ApiErrorCode::Unavailable, message);
        if removing {
            error.details.bridge_change =
                Some(armageddon_proto::local_api::wire::BridgeChange::Removing);
        }
        CallError::Refused(error)
    }))
}

/// Approves `row`'s current revision `by` and sends it: the approval with a new key and its
/// deadline, then [`send_approved`].
pub(super) fn reserve(
    conn: &Connection,
    row: &Row,
    by: Approver,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    let Kind::Action { revision: n, .. } = &row.what else {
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
    let approval = Approval {
        by,
        at,
        revision: *n,
        idempotency_key: key,
        deadline,
    };
    send_approved(conn, row, &approval, now, out)
}

/// Sends `row`'s revision under `approval`, made now or when its countdown began: the action
/// reserved at `now` with the JCS bytes of its whole `POST /v1/actions` body, the state
/// `sending{reserved}` and the Activity row; then the executor begins it, in the same
/// transaction ([`executor::start`]): its first Post, recorded before it goes, or `not_sent`
/// when the store already knows a precondition broken, or `expired` past its deadline.
pub(super) fn send_approved(
    conn: &Connection,
    row: &Row,
    approval: &Approval,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    let Kind::Action { bridge, kind, .. } = &row.what else {
        return Err(StoreError::decode("proposal", "a suggestion reserved").into());
    };
    let n = &approval.revision;
    let key = &approval.idempotency_key;
    let revision = revision(conn, &row.id, *n)?;
    let request = ActionRequest {
        idempotency_key: key.clone(),
        kind: kind.clone(),
        payload: revision.payload,
        preconditions: revision.preconditions,
        deadline: approval.deadline,
        context: Some(ActionContext {
            proposal_id: Some(
                OpaqueId::try_from(row.id.as_str())
                    .map_err(|e| StoreError::decode("proposal id", e))?,
            ),
            revision: Some(*n),
            approved_at: Some(approval.at),
        }),
    };
    let local = kind.local().is_some();
    // The payload and preconditions were stored in JCS, so they have a canonical form. A local
    // action runs its payload alone: nothing of it goes to the bridge.
    let body = if local {
        jcs::to_string(&request.payload).map_err(|e| StoreError::decode("action", e))?
    } else {
        let value = serde_json::to_value(&request).map_err(|e| StoreError::decode("action", e))?;
        jcs::to_string(&value).map_err(|e| StoreError::decode("action", e))?
    };
    conn.prepare_cached(
        "INSERT INTO actions
           (idempotency_key, proposal_id, revision, bridge_id, body, state, reserved_at, local)
         VALUES (?1, ?2, ?3, ?4, ?5, 'reserved', ?6, ?7)",
    )?
    .execute(params![
        key.as_str(),
        row.id.as_str(),
        n,
        bridge.as_str(),
        body.as_bytes(),
        ns(Timestamp::from(now))?,
        local
    ])?;

    let state = ProposalState::Sending {
        approval: approval.clone(),
        step: SendStep::Reserved,
    };
    set_state(conn, &row.id, &state, now)?;
    add_activity(conn, row, Happened::Action(key), now)?;
    conn.prepare_cached("DELETE FROM drafts WHERE proposal_id = ?1")?
        .execute([row.id.as_str()])?;
    executor::start(conn, key, now, out)?;
    Ok(())
}

/// Approves `row`'s current revision by you, as `proposals.approve` does. In `counting_down`
/// the countdown is withdrawn and it sends at once. Otherwise, for a kind at *Countdown* in its
/// scope it starts a countdown `by: you`; at any other level it sends at once (at *Never* too:
/// the proposal was made before it).
fn approve_row(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), CallError> {
    let Kind::Action {
        bridge,
        kind,
        revision: n,
    } = &row.what
    else {
        return Err(StoreError::decode("proposal", "a suggestion approved").into());
    };
    if kind.as_str() == "message.send" && guard::changed(conn, &row.id, now)?.is_some() {
        return Err(conflict(vec![row.conflict()]));
    }
    // A local kind waits for each approval: never a countdown, whatever its level says.
    if kind.local().is_some() {
        return reserve(conn, row, Approver::You, now, out);
    }
    if let ProposalState::CountingDown { approval, .. } = &row.state {
        countdown::withdraw(
            conn,
            &row.id,
            &approval.idempotency_key,
            &ProposalState::Pending,
            now,
            &mut Executed::default(),
        )?;
        return reserve(conn, row, Approver::You, now, out);
    }
    let payload = revision(conn, &row.id, *n)?.payload;
    match guard::level(conn, &row.id, bridge, kind, &payload)? {
        Level::Countdown { seconds } => {
            countdown::start(conn, row, Approver::You, seconds, now, out)
        }
        Level::Ask | Level::Auto | Level::Never => reserve(conn, row, Approver::You, now, out),
    }
}

impl Store {
    /// `proposals.approve`: approves the current revision exactly as shown, by you. It takes
    /// `pending`, and `failed` or `expired` as a retry with a new key: a kind at *Countdown* in
    /// its scope starts a countdown, any other level sends at once. In `counting_down` it sends
    /// at once, under a new approval of yours. A suggestion is `invalid_params` at `id`; another
    /// state, another revision or another hash is `conflict`. On a bridge being removed it is
    /// `unavailable`, "{name} is being removed", and writes nothing.
    pub fn approve(
        &mut self,
        params: &Approve,
        now: jiff::Timestamp,
    ) -> Result<Approved<ProposalBrief>, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, &params.id)?;
        if let Some(refused) = unavailable(&tx, &row)? {
            return Err(refused);
        }
        match approvable(&tx, &row, params.revision, &params.payload_hash)? {
            Ok(_) => {}
            Err(Refusal::Suggestion) => return Err(suggestion_refused("id")),
            Err(Refusal::Conflict) => return Err(conflict(vec![row.conflict()])),
            Err(Refusal::Preview(p)) => return Err(invalid_all(vec![p])),
        }
        let mut out = Executed::default();
        approve_row(&tx, &row, now, &mut out)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(Approved {
            answer: brief,
            effects: out.effects,
        })
    }

    /// `proposals.edit_and_approve`: makes revision n+1 from your edit, with the base
    /// revision's preconditions, and approves it, in one step. The hash must be n+1's as core
    /// computes it; any refusal writes nothing. The draft is gone. In `counting_down` the
    /// countdown is withdrawn first; the new revision is approved as from `pending`.
    /// On a bridge being removed it is `unavailable`, as [`Store::approve`].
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
        if let Some(refused) = unavailable(&tx, &row)? {
            return Err(refused);
        }
        if local(&row) {
            return Err(invalid_all(vec![alone("id")]));
        }
        if super::stale::head::stale(&tx, &row)?.is_some() || super::fixes::retired(&tx, &row.id)? {
            return Err(conflict(vec![row.conflict()]));
        }
        let Kind::Action {
            bridge,
            kind,
            revision: n,
        } = &mut row.what
        else {
            return Err(suggestion_refused("id"));
        };
        if row.orphaned || !APPROVABLE.contains(&row.state.name()) || params.base_revision != *n {
            return Err(conflict(vec![row.conflict()]));
        }
        check_preview_fields(kind, &params.payload).map_err(|p| invalid_all(vec![p]))?;
        check
            .check(bridge, kind, &params.payload)
            .map_err(invalid_all)?;
        let base = revision(&tx, &row.id, *n)?;
        if (kind.as_str() == "ticket.transition"
            && !super::fixes::keeps_target(&tx, &row.id, &params.payload)?)
            || (kind.as_str() == "message.send"
                && !guard::keeps_target(&tx, &row.id, &params.payload)?)
        {
            return Err(conflict(vec![row.conflict()]));
        }
        if base.preconditions.change_head_sha().is_some()
            && crate::basis::target(kind, &base.payload)
                != crate::basis::target(kind, &params.payload)
        {
            return Err(conflict(vec![row.conflict()]));
        }
        let hash = PayloadHash::of(kind.as_str(), &params.payload, base.preconditions.as_map())
            .map_err(|e| invalid("payload", e.to_string()))?;
        let payload =
            jcs::to_string(&params.payload).map_err(|e| invalid("payload", e.to_string()))?;
        readable_target(kind, &params.payload)?;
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
        if let ProposalState::CountingDown { approval, .. } = &row.state {
            // The countdown covered the revision it was started for, never this one.
            countdown::withdraw(
                &tx,
                &row.id,
                &approval.idempotency_key,
                &ProposalState::Pending,
                now,
                &mut Executed::default(),
            )?;
            row.state = ProposalState::Pending;
        }
        tx.prepare_cached("UPDATE proposals SET revision = ?2, target = ?3 WHERE id = ?1")?
            .execute(params![
                row.id.as_str(),
                next,
                crate::basis::target(kind, &params.payload).map(|r| r.as_str().to_owned())
            ])?;
        *n = next;
        if base.preconditions.change_head_sha().is_some() {
            super::stale::head::bind(&tx, &row.id, next)?;
        }
        let mut out = Executed::default();
        approve_row(&tx, &row, now, &mut out)?;
        let brief = answer(&tx, &row.id)?;
        tx.commit()?;
        Ok(Approved {
            answer: brief,
            effects: out.effects,
        })
    }

    /// `proposals.approve_group`: each as [`Store::approve`], all or nothing. An unknown id is
    /// `not_found`; suggestions are `invalid_params` at `items[i].id`; if any other differs,
    /// none is approved and `conflict` lists every one that did, in the order given. One on a
    /// bridge being removed refuses the group, `unavailable`, before anything is written.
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
        for row in &rows {
            if let Some(refused) = unavailable(&tx, row)? {
                return Err(refused);
            }
        }
        let mut suggestions = Vec::new();
        let mut conflicts = Vec::new();
        let mut fields = Vec::new();
        for (i, (item, row)) in params.items.iter().zip(&rows).enumerate() {
            if local(row) {
                fields.push(alone(&format!("items[{i}].id")));
                continue;
            }
            match approvable(&tx, row, item.revision, &item.payload_hash)? {
                Ok(_) => {}
                Err(Refusal::Suggestion) => suggestions.push(Problem::new(
                    format!("items[{i}].id"),
                    "a suggestion sends nothing: it is accepted or dismissed",
                )),
                Err(Refusal::Conflict) => conflicts.push(row.conflict()),
                Err(Refusal::Preview(mut p)) => {
                    p.path = format!("items[{i}].{}", p.path);
                    fields.push(p);
                }
            }
        }
        if !suggestions.is_empty() {
            return Err(invalid_all(suggestions));
        }
        if !conflicts.is_empty() {
            return Err(conflict(conflicts));
        }
        if !fields.is_empty() {
            return Err(invalid_all(fields));
        }
        approve_rows(tx, &rows, now)
    }
}

/// Whether `row` is a local kind's: approved on its own, never in a group or with an edit.
pub(super) fn local(row: &Row) -> bool {
    matches!(&row.what, Kind::Action { kind, .. } if kind.local().is_some())
}

pub(super) fn alone(path: &str) -> Problem {
    Problem::new(path, "git.push is approved on its own, exactly as proposed")
}

/// Both group calls finish here, only after validating the entire list.
fn approve_rows(
    tx: rusqlite::Transaction<'_>,
    rows: &[Row],
    now: jiff::Timestamp,
) -> Result<Approved<GroupApproved>, CallError> {
    let mut out = Executed::default();
    let mut answers = Vec::with_capacity(rows.len());
    for row in rows {
        approve_row(&tx, row, now, &mut out)?;
        answers.push(answer(&tx, &row.id)?);
    }
    tx.commit()?;
    Ok(Approved {
        answer: GroupApproved { rows: answers },
        effects: out.effects,
    })
}
