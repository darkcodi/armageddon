//! An agent's `propose_action`: a new card, or a revision of the card its session still has
//! open for the same action, so that a session never puts two cards up for one thing (two cards
//! could both be approved).

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::dev::{DevPropose, Target};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{Author, Provenance};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, ProposalId, ProposalState, StateName, WorkstreamId,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::propose::{add_revision, go, json, make};
use super::{
    CallError, PayloadCheck, checked, countdown, invalid, invalid_all, load_or_not_found,
    not_found, ns, set_state, state_str, workstreams,
};
use crate::effects::Executed;
use crate::store::Store;
use crate::store::agents::role_of;

/// The states of a card its session still has open: waiting on you, put away by you, or gone
/// stale, with nothing sent. A new proposal of the same action revises it, each keeping what you
/// chose: a deferred one comes back at its time with the newest draft, a hidden one stays hidden.
pub(crate) const OPEN: &str = "('pending', 'counting_down', 'stale', 'deferred', 'hidden')";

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
        if crate::store::agents::incident::session::bound(&tx, session)? {
            return Err(invalid(
                "session",
                "automatic investigations cannot propose actions",
            ));
        }
        if crate::store::agents::review::session::bound(&tx, session)? {
            return Err(invalid(
                "session",
                "automatic reviews cannot propose actions",
            ));
        }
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

        let made = match make(&tx, params, check) {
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
            "UPDATE proposals SET revision = ?2, about = ?3, place = ?4, cause = ?5, why_now = ?6
             WHERE id = ?1",
        )?
        .execute(params![
            id.as_str(),
            next,
            json(made.about.as_ref())?,
            json(made.place.as_ref())?,
            json(params.cause.as_deref())?,
            packet.why_now,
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
            ProposalState::Stale { .. } => {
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
