//! An agent's `propose_action`: a new card, or a revision of the card its session still has
//! open for the same action, so that a session never puts two cards up for one thing (two cards
//! could both be approved).

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::dev::{DevPropose, Target};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{
    Author, CheckedBy, MAX_PROPOSAL_RECHECKS, PreconditionDisplay, Provenance,
};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, Approval, Approver, ProposalId, ProposalState, StateName, WorkstreamId,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{ActionKind, BridgeId, PreconditionName, Ref, Timestamp};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::propose::{ProposalExtras, add_revision, go, json, make_with_extras};
use super::read::{read_dependent_refs, read_precondition_displays};
use super::{
    CallError, Kind, PayloadCheck, checked, countdown, invalid, invalid_all, load,
    load_or_not_found, not_found, ns, set_state, state_str, workstreams,
};
use crate::effects::Executed;
use crate::store::agents::role_of;
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The states of a card its session still has open: waiting on you, put away by you, gone stale,
/// or blocked by a failed precondition check, with nothing sent. A new proposal of the same
/// action revises it, each keeping what you chose: a deferred one comes back at its time with
/// the newest draft, a hidden one stays hidden.
pub(crate) const OPEN: &str =
    "('pending', 'counting_down', 'stale', 'not_sent', 'deferred', 'hidden')";

/// A key seen on any revision: the proposal it made or revised.
pub(super) const BY_AGENT_KEY: &str = "SELECT proposal_id FROM revisions WHERE agent_key = ?1";

/// The session's open card for an action: its kind and target on its bridge.
pub(super) const OPEN_OF: &str = "SELECT id FROM proposals
     WHERE agent_session = ?1 AND kind = ?2 AND target IS ?3 AND bridge_id = ?4
       AND orphaned = 0 AND state_name IN {OPEN}
     ORDER BY seq DESC LIMIT 1";

pub(super) const SESSION: &str = "SELECT seq, role, workstream_id, proposes_bridge, ended_at
     FROM agent_sessions WHERE id = ?1";

/// What an agent's proposal came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProposed {
    pub proposal: ProposalId,
    /// Its revision now.
    pub revision: u32,
    /// `false` when it revised a card, or its key was seen before.
    pub created: bool,
    /// A new revision of a card the session had open: the daemon pushes the card again.
    pub revised: bool,
}

/// A stale or not-sent proposal owned by an agent session that is eligible for automatic
/// re-check (`recheck_count < MAX_PROPOSAL_RECHECKS`).
#[derive(Clone, Debug, PartialEq)]
pub struct StaleForRecheck {
    pub proposal: ProposalId,
    pub session: SessionId,
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub workstream: Option<WorkstreamId>,
    pub state: ProposalState,
    pub recheck_count: u32,
    pub depends_on: Vec<Ref>,
}

impl Store {
    /// An agent's proposal, from `session`'s run: `params.key` is the MCP call's key, and the
    /// workstream is the session's (`params.workstream` must be `none`). The packet's provenance
    /// is the session's, whatever the caller put there.
    ///
    /// - The Ask panel is refused even for a replay. For other sessions a key seen before,
    ///   on any revision, answers that proposal as it is now.
    /// - With the session's open card ([`OPEN`]) for the same kind and target on the same
    ///   bridge registration, the payload is its revision n+1, fixed anew from its own context as a new
    ///   proposal's is. A countdown on revision n is withdrawn (I1); a pending, stale or
    ///   counting-down one then goes at its level as a new proposal would. A deferred or hidden one
    ///   stays as you put it. Your draft keeps its base revision: its approval is `conflict`.
    /// - Otherwise a new proposal at revision 1, as [`Store::propose`] makes one.
    ///
    /// Refused: an unknown session (`not_found`), one that has ended (`conflict`: a Done
    /// drafter is resumed before it proposes), another bridge than the one the session may
    /// propose on (`invalid_params` at `bridge`), and all [`Store::propose`] refuses.
    pub fn propose_as_agent(
        &mut self,
        session: &SessionId,
        params: &DevPropose,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<(AgentProposed, Executed), CallError> {
        self.propose_as_agent_with_extras(session, params, &ProposalExtras::default(), check, now)
    }

    /// As [`Store::propose_as_agent`], also attaching extra same-bridge or cross-bridge
    /// preconditions and explicit dependent refs.
    pub fn propose_as_agent_with_extras(
        &mut self,
        session: &SessionId,
        params: &DevPropose,
        extras: &ProposalExtras,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<(AgentProposed, Executed), CallError> {
        params.check().map_err(invalid_all)?;
        if params.workstream != Target::None {
            return Err(invalid(
                "workstream",
                "an agent's proposal goes in its session's workstream",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Even a replay key from another session cannot give the panel a proposal.
        if crate::store::agents::assistant::is_panel(&tx, session)? {
            return Err(invalid("session", "the Ask panel cannot propose actions"));
        }
        let seen: Option<String> = tx
            .prepare_cached(BY_AGENT_KEY)?
            .query_row([params.key.as_str()], |row| row.get(0))
            .optional()?;
        if let Some(id) = seen {
            let id: ProposalId = checked("proposal id", id)?;
            let revision = revision_of(&tx, &id)?;
            return Ok((
                AgentProposed {
                    proposal: id,
                    revision,
                    created: false,
                    revised: false,
                },
                Executed::default(),
            ));
        }

        type SessionRow = (i64, String, Option<String>, Option<String>, Option<i64>);
        let found: Option<SessionRow> = tx
            .prepare_cached(SESSION)?
            .query_row([session.as_str()], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .optional()?;
        let Some((seq, role, workstream, proposes, ended_at)) = found else {
            return Err(not_found(format!("no session {session}")));
        };
        if ended_at.is_some() {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Conflict,
                format!("{session} has ended: it is resumed before it proposes"),
            )));
        }
        if let Some(bridge) = proposes
            && bridge != params.bridge.as_str()
        {
            return Err(invalid(
                "bridge",
                format!("{session} proposes only on {bridge}"),
            ));
        }
        let role = role_of(&role)?;
        let workstream: Option<WorkstreamId> = workstream
            .map(|w| checked("workstream id", w))
            .transpose()?;
        let author = Author::Agent { role };
        let mut packet = params.packet.clone();
        packet.provenance = Provenance::Agent {
            role,
            session: session.clone(),
        };

        let made = match make_with_extras(&tx, params, extras, check) {
            Ok(made) => made,
            Err(e) => {
                // Nothing is written before it but a rule's count of what it stopped.
                tx.commit()?;
                return Err(e);
            }
        };
        let at = ns(Timestamp::from(now))?;
        let mut out = Executed::default();
        if let Some(id) = &workstream {
            workstreams::touch(&tx, id, now)?;
            // Its head changes (its needs, its time, its line): the daemon pushes it.
            out.touched(id);
        }
        let open: Option<String> = tx
            .prepare_cached(&OPEN_OF.replace("{OPEN}", OPEN))?
            .query_row(
                params![
                    seq,
                    params.kind.as_str(),
                    made.target,
                    params.bridge.as_str()
                ],
                |row| row.get(0),
            )
            .optional()?;

        let Some(id) = open else {
            let id = insert_card(
                &tx,
                Some(seq),
                workstream.as_ref(),
                params,
                &packet,
                &made,
                &author,
                Some(params.key.as_str()),
                now,
            )?;
            go(&tx, &id, &made, now, &mut out)?;
            tx.commit()?;
            return Ok((
                AgentProposed {
                    proposal: id,
                    revision: 1,
                    created: true,
                    revised: false,
                },
                out,
            ));
        };

        let id: ProposalId = checked("proposal id", id)?;
        let row = load_or_not_found(&tx, &id)?;
        let (recheck_count, recheck_requires_ask) = super::recheck_state(&tx, &id)?;
        let is_recheck = matches!(
            row.state,
            ProposalState::Stale { .. } | ProposalState::NotSent { .. }
        );
        if is_recheck && recheck_count >= MAX_PROPOSAL_RECHECKS {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Conflict,
                format!("maximum {MAX_PROPOSAL_RECHECKS} re-checks reached"),
            )));
        }
        let next_recheck_count = if is_recheck {
            recheck_count + 1
        } else {
            recheck_count
        };
        let next_requires_ask = recheck_requires_ask || is_recheck;
        let next = revision_of(&tx, &id)?
            .checked_add(1)
            .ok_or_else(|| invalid("payload", "no revision follows the card's"))?;
        add_revision(
            &tx,
            &id,
            next,
            &made,
            &packet,
            &author,
            Some(params.key.as_str()),
            at,
        )?;
        tx.prepare_cached(
            "UPDATE proposals
             SET revision = ?2, about = ?3, place = ?4, cause = ?5, why_now = ?6,
                 recheck_count = ?7, recheck_requires_ask = ?8
             WHERE id = ?1",
        )?
        .execute(params![
            id.as_str(),
            next,
            json(made.about.as_ref())?,
            json(made.place.as_ref())?,
            json(params.cause.as_deref())?,
            packet.why_now,
            next_recheck_count,
            next_requires_ask,
        ])?;
        let goes = match &row.state {
            ProposalState::CountingDown { approval, .. } => {
                // The countdown covered the revision it was started for, never this one.
                countdown::withdraw(
                    &tx,
                    &id,
                    &approval.idempotency_key,
                    &ProposalState::Pending,
                    now,
                    &mut out,
                )?;
                true
            }
            ProposalState::Stale { .. } | ProposalState::NotSent { .. } => {
                set_state(&tx, &id, &ProposalState::Pending, now)?;
                true
            }
            state => state.name() == StateName::Pending,
        };
        if goes {
            go(&tx, &id, &made, now, &mut out)?;
        }
        tx.commit()?;
        Ok((
            AgentProposed {
                proposal: id,
                revision: next,
                created: false,
                revised: true,
            },
            out,
        ))
    }

    /// Returns all stored preconditions for `id`'s current revision (same-bridge and
    /// cross-bridge), so the daemon can evaluate cross-bridge `POST /v1/check` calls right before
    /// sending.
    pub fn proposal_preconditions_for_check(
        &self,
        id: &ProposalId,
    ) -> Result<Vec<PreconditionDisplay>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let Some(row) = load(&tx, id)? else {
            return Ok(Vec::new());
        };
        let Kind::Action { revision, .. } = row.what else {
            return Ok(Vec::new());
        };
        let displays = read_precondition_displays(&tx, id, revision)?;
        tx.commit()?;
        Ok(displays)
    }

    /// Reads recent succeeded action `receipt_ref` values for `bridge` to pass in
    /// `CheckRequest.ignore_receipts`.
    pub fn recent_action_receipts_for_bridge(
        &self,
        bridge: &BridgeId,
        limit: u32,
    ) -> Result<Vec<Ref>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT receipt_ref FROM actions
             WHERE bridge_id = ?1 AND state = 'succeeded' AND receipt_ref IS NOT NULL
             ORDER BY coalesce(settled_at, reserved_at) DESC, reserved_at DESC
             LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![bridge.as_str(), i64::from(limit)])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            if let Ok(r) = Ref::try_from(raw.as_str()) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Records a cross-bridge `POST /v1/check` failure before sending: moves `id` to
    /// `ProposalState::NotSent`, withdraws any countdown or reserved unsent action, and sets
    /// `recheck_requires_ask = 1`.
    pub fn mark_proposal_not_sent_from_check(
        &mut self,
        id: &ProposalId,
        precondition: &PreconditionName,
        found: &str,
        now: Timestamp,
    ) -> Result<(), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, id)?;
        let Kind::Action { revision, .. } = row.what else {
            return Err(invalid("id", "a suggestion has no preconditions to check"));
        };
        let approval = match &row.state {
            ProposalState::CountingDown { approval, .. }
            | ProposalState::Sending { approval, .. }
            | ProposalState::Failed { approval, .. }
            | ProposalState::NotSent { approval, .. }
            | ProposalState::Expired { approval, .. }
            | ProposalState::Unknown { approval, .. } => approval.clone(),
            _ => {
                let existing: Option<(String, String, i64, i64)> = tx
                    .prepare_cached(
                        "SELECT idempotency_key, by, at, deadline FROM approvals
                         WHERE proposal_id = ?1 AND revision = ?2
                         ORDER BY at DESC LIMIT 1",
                    )?
                    .query_row(params![id.as_str(), revision], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .optional()?;
                match existing {
                    Some((key, by, at_ns, deadline_ns)) => Approval {
                        by: match by.as_str() {
                            "you" => Approver::You,
                            "countdown" => Approver::Countdown,
                            "auto" => Approver::Auto,
                            other => return Err(StoreError::decode("approver", other).into()),
                        },
                        at: from_ns(at_ns),
                        revision,
                        idempotency_key: checked("idempotency key", key)?,
                        deadline: from_ns(deadline_ns),
                    },
                    None => Approval {
                        by: Approver::Auto,
                        at: now,
                        revision,
                        idempotency_key: crate::ids::idempotency_key(now.as_jiff())?,
                        deadline: now,
                    },
                }
            }
        };
        let found_clean = cleaned(found, MAX_LABEL_CHARS);
        let state = ProposalState::NotSent {
            approval: approval.clone(),
            at: now,
            precondition: precondition.clone(),
            found: (!found_clean.is_empty()).then_some(found_clean),
            by: CheckedBy::Bridge,
            changed_at: None,
        };
        let mut out = Executed::default();
        match &row.state {
            ProposalState::CountingDown { approval, .. } => {
                countdown::withdraw(
                    &tx,
                    id,
                    &approval.idempotency_key,
                    &state,
                    now.as_jiff(),
                    &mut out,
                )?;
            }
            ProposalState::Sending { approval, .. } => {
                tx.prepare_cached(
                    "UPDATE actions
                     SET state = 'not_sent', settled_at = ?2, wake_at = NULL, wake_for = NULL,
                         calling = NULL
                     WHERE idempotency_key = ?1 AND state = 'reserved' AND acked_at IS NULL",
                )?
                .execute(params![approval.idempotency_key.as_str(), ns(now)?])?;
                set_state(&tx, id, &state, now.as_jiff())?;
            }
            _ => {
                set_state(&tx, id, &state, now.as_jiff())?;
            }
        }
        tx.prepare_cached("UPDATE proposals SET recheck_requires_ask = 1 WHERE id = ?1")?
            .execute([id.as_str()])?;
        if let Some(w) = &row.workstream {
            workstreams::touch(&tx, w, now.as_jiff())?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists `Stale` and `NotSent` proposals owned by an agent session that have not yet hit
    /// [`MAX_PROPOSAL_RECHECKS`], oldest state change first.
    pub fn stale_proposals_for_agent_recheck(
        &self,
        limit: u32,
    ) -> Result<Vec<StaleForRecheck>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut out = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT p.id, s.id, p.bridge_id, p.kind, p.workstream_id, p.state, p.recheck_count
                 FROM proposals p
                 JOIN agent_sessions s ON s.seq = p.agent_session
                 WHERE p.state_name IN ('stale', 'not_sent')
                   AND p.orphaned = 0
                   AND p.bridge_id IS NOT NULL
                   AND p.kind IS NOT NULL
                   AND p.recheck_count < ?1
                 ORDER BY p.state_at ASC, p.seq ASC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![MAX_PROPOSAL_RECHECKS, i64::from(limit)])?;
            while let Some(row) = rows.next()? {
                let proposal: ProposalId = checked("proposal id", row.get(0)?)?;
                let session: SessionId = checked("session id", row.get(1)?)?;
                let bridge: BridgeId = checked("bridge id", row.get(2)?)?;
                let kind: ActionKind = checked("action kind", row.get(3)?)?;
                let workstream = row
                    .get::<_, Option<String>>(4)?
                    .map(|w| checked("workstream id", w))
                    .transpose()?;
                let state_json: String = row.get(5)?;
                let state: ProposalState = serde_json::from_str(&state_json)
                    .map_err(|e| StoreError::decode("state", e))?;
                let recheck_count: u32 = row.get(6)?;
                let depends_on = read_dependent_refs(&tx, &proposal)?;
                out.push(StaleForRecheck {
                    proposal,
                    session,
                    bridge,
                    kind,
                    workstream,
                    state,
                    recheck_count,
                    depends_on,
                });
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Lets a re-checking agent cleanly withdraw a stale/not-sent/pending proposal owned by
    /// `session`. Returns `true` if the proposal transitioned to `Withdrawn`, `false` if it was
    /// already in a terminal/non-withdrawable state.
    pub fn withdraw_proposal_by_agent(
        &mut self,
        id: &ProposalId,
        session: &SessionId,
        now: Timestamp,
    ) -> Result<bool, CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = load_or_not_found(&tx, id)?;
        let owned: bool = tx
            .prepare_cached(
                "SELECT 1 FROM proposals p
                 JOIN agent_sessions s ON s.seq = p.agent_session
                 WHERE p.id = ?1 AND s.id = ?2",
            )?
            .exists(params![id.as_str(), session.as_str()])?;
        if !owned {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Conflict,
                format!("{id} is not owned by {session}"),
            )));
        }
        let withdrawn = ProposalState::Withdrawn {
            at: now,
            bridge_change: None,
        };
        let mut out = Executed::default();
        let changed = match &row.state {
            ProposalState::CountingDown { approval, .. } => {
                countdown::withdraw(
                    &tx,
                    id,
                    &approval.idempotency_key,
                    &withdrawn,
                    now.as_jiff(),
                    &mut out,
                )?;
                true
            }
            ProposalState::Pending
            | ProposalState::Stale { .. }
            | ProposalState::NotSent { .. } => {
                set_state(&tx, id, &withdrawn, now.as_jiff())?;
                true
            }
            _ => false,
        };
        if changed && let Some(w) = &row.workstream {
            workstreams::touch(&tx, w, now.as_jiff())?;
        }
        tx.commit()?;
        Ok(changed)
    }
}

fn revision_of(conn: &rusqlite::Connection, id: &ProposalId) -> Result<u32, CallError> {
    Ok(conn
        .prepare_cached("SELECT revision FROM proposals WHERE id = ?1")?
        .query_row([id.as_str()], |row| row.get(0))?)
}

/// Ordinary proposals use an MCP key. Automatic review findings have a
/// single batch receipt instead, and each position gets its own new card.
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_card(
    tx: &rusqlite::Connection,
    seq: Option<i64>,
    workstream: Option<&WorkstreamId>,
    params: &DevPropose,
    packet: &armageddon_proto::local_api::proposals::Packet,
    made: &super::propose::Made,
    author: &Author,
    agent_key: Option<&str>,
    now: jiff::Timestamp,
) -> Result<ProposalId, CallError> {
    let at = ns(Timestamp::from(now))?;
    let id = crate::ids::proposal_id(now)?;
    let pending = ProposalState::Pending;
    tx.prepare_cached(
        "INSERT INTO proposals
                   (id, workstream_id, created_at, about, place, cause, why_now, bridge_id,
                    kind, revision, state, state_name, state_at, needs_you, target,
                    agent_session)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?3, ?12, ?13, ?14)",
    )?
    .execute(params![
        id.as_str(),
        workstream.map(WorkstreamId::as_str),
        at,
        json(made.about.as_ref())?,
        json(made.place.as_ref())?,
        json(params.cause.as_deref())?,
        packet.why_now,
        params.bridge.as_str(),
        params.kind.as_str(),
        json(Some(&pending))?,
        state_str(pending.name()),
        pending.needs_you(),
        made.target,
        seq
    ])?;
    add_revision(tx, &id, 1, made, packet, author, agent_key, at)?;
    Ok(id)
}
