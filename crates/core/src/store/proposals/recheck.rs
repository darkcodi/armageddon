//! A one-shot redraft of a stale reply. Only owned evidence crosses the model
//! call. The second snapshot, validation and revision share one write lock.

mod evidence;

use armageddon_proto::hello::Account;
use armageddon_proto::local_api::agents::SessionBrief;
use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::dev::{DevContext, DevPropose, Target};
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::ids::{RuleId, SessionId};
use armageddon_proto::local_api::proposals::{
    AgentRole, Author, MAX_PROPOSAL_RECHECKS, MAX_SOURCES, Packet, Provenance, Source,
};
use armageddon_proto::local_api::workstreams::WorkstreamTitle;
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, Context, ProposalBrief, ProposalId, ProposalState,
};
use armageddon_proto::{BridgeId, EventId, Hello, Ref};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::Value;

use super::autonomy::{level_of, never};
use super::propose::{add_revision, json, make};
use super::{
    CallError, Kind, PayloadCheck, Row, answer, checked, conflict, decode, invalid, invalid_all,
    load_or_not_found, ns, revision, set_state, workstreams,
};
use crate::store::{MayPropose, Store};

const PLAYBOOK: &str = "Drafter reply recheck";

/// The only model output accepted by the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecheckReply {
    pub text: String,
    pub why_now: String,
}

/// Current evidence and the identity of the task that may be redrafted.
/// A fresh prepare may be compared with this before spending a model call.
#[derive(Clone, PartialEq)]
pub struct RecheckBasis {
    id: ProposalId,
    revision: u32,
    state: ProposalState,
    state_at: i64,
    session: SessionBrief,
    proposes: MayPropose,
    last_run: Option<i64>,
    registered: String,
    environment: Vec<String>,
    hello: Hello,
    payload: Value,
    evidence: evidence::Thread,
}

// Keep the command line, plain environment and message bodies out of diagnostics.
impl std::fmt::Debug for RecheckBasis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecheckBasis")
            .field("id", &self.id)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl RecheckBasis {
    pub fn id(&self) -> &ProposalId {
        &self.id
    }
    pub fn revision(&self) -> u32 {
        self.revision
    }
    pub fn original(&self) -> &SessionId {
        &self.session.id
    }
    pub fn session(&self) -> &SessionBrief {
        &self.session
    }
    pub fn proposes(&self) -> &MayPropose {
        &self.proposes
    }
    pub fn bridge(&self) -> &BridgeId {
        &self.evidence.bridge
    }
    pub fn account(&self) -> Option<&Account> {
        self.hello.account.as_ref()
    }
    pub fn workstream(&self) -> Option<&WorkstreamTitle> {
        self.session.workstream.as_ref()
    }
    pub fn target(&self) -> &EventId {
        &self.evidence.target
    }
    pub fn subject(&self) -> &Ref {
        &self.evidence.subject
    }
    /// Up to 30 live events, oldest first, including all the card's citations.
    pub fn events(&self) -> &[FoundEvent] {
        &self.evidence.events
    }
    pub fn citations(&self) -> &[EventId] {
        &self.evidence.citations
    }

    fn params(&self, reply: &RecheckReply, now: jiff::Timestamp) -> Result<DevPropose, CallError> {
        if reply.text.trim().is_empty() {
            return Err(invalid("payload.text", "a reply needs text"));
        }
        let mut payload = self.payload.clone();
        payload["text"] = reply.text.clone().into();
        let sources = self
            .events()
            .iter()
            .filter(|f| self.citations().contains(&f.event.id))
            .map(|f| Source {
                r#ref: Some(f.event.subject.clone()),
                bridge: Some(f.bridge.clone()),
                label: f.event.kind.to_string(),
                note: None,
                at: Some(f.event.occurred_at),
                url: f.event.url.clone(),
            })
            .collect();
        let params = DevPropose {
            // Only for validation. No dev or agent key is written.
            key: checked("proposal key", self.id.to_string())?,
            workstream: Target::None,
            bridge: self.bridge().clone(),
            kind: checked("action kind", "message.reply".into())?,
            payload,
            packet: Box::new(Packet {
                why_now: reply.why_now.clone(),
                summary: None,
                sources,
                checked: vec![],
                risk: None,
                alternatives: vec![],
                prepared_at: now.into(),
                finding: None,
                provenance: Provenance::Playbook {
                    name: checked("playbook", PLAYBOOK.into())?,
                },
            }),
            context: DevContext {
                events: self.citations().to_vec(),
                ..Default::default()
            },
            cause: None,
        };
        params.check().map_err(invalid_all)?;
        Ok(params)
    }
}

// The session's immutable scope must name this card's exact action. A
// withdrawn countdown has no action. Even a failed send has one.
const TASK: &str = "SELECT s.id, s.thread,
       json_array(b.created_at,b.name,b.enabled,b.mode,b.program,b.path,b.args,b.cwd,b.url),
       h.hello, p.state_at,
       (SELECT n FROM agent_runs WHERE session_seq=s.seq ORDER BY n DESC LIMIT 1)
    FROM proposals p JOIN agent_sessions s ON s.seq=p.agent_session
    JOIN bridges b ON b.bridge_id=p.bridge_id AND b.removing=0
    JOIN hellos h ON h.bridge_id=b.bridge_id
    WHERE p.id=?1 AND p.target=?2 AND s.proposes_in=p.target AND s.proposes_bridge=p.bridge_id
      AND s.workstream_id IS p.workstream_id AND s.role='drafter' AND s.thread IS NOT NULL
      AND s.state_name='done' AND s.ended_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM agent_runs WHERE session_seq=s.seq AND ended_at IS NULL)
      AND NOT EXISTS (SELECT 1 FROM actions WHERE proposal_id=p.id)";

const ENVIRONMENT: &str = "SELECT json_array(name, secret, value) FROM bridge_env
    WHERE bridge_id=?1 ORDER BY position";

fn refused(row: &Row) -> CallError {
    conflict(vec![row.conflict()])
}

impl Store {
    /// Read a stale, unsent reply in a single snapshot. No transaction
    /// remains open while the caller drafts.
    pub fn prepare_recheck(&self, id: &ProposalId) -> Result<RecheckBasis, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let row = load_or_not_found(&tx, id)?;
        let basis = self.recheck_basis(&row)?;
        tx.commit()?;
        Ok(basis)
    }

    fn recheck_basis(&self, row: &Row) -> Result<RecheckBasis, CallError> {
        let (
            Kind::Action {
                bridge,
                kind,
                revision,
            },
            ProposalState::Stale { changed, .. },
        ) = (&row.what, &row.state)
        else {
            return Err(refused(row));
        };
        if row.orphaned || kind.as_str() != "message.reply" {
            return Err(refused(row));
        }
        let (recheck_count, _) = super::recheck_state(&self.conn, &row.id)?;
        if recheck_count >= MAX_PROPOSAL_RECHECKS {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Conflict,
                format!("maximum {MAX_PROPOSAL_RECHECKS} re-checks reached"),
            )));
        }
        let conn = &self.conn;
        let mut task = conn.prepare_cached(TASK)?;
        let mut rows = task.query(params![row.id.as_str(), changed.as_str()])?;
        let task = rows.next()?.ok_or_else(|| refused(row))?;
        let id: SessionId = checked("session", task.get(0)?)?;
        let thread: String = task.get(1)?;
        let hello: Hello = decode("hello", task.get(3)?)?.ok_or_else(|| refused(row))?;
        if !hello.action_kinds.iter().any(|d| d.kind == *kind)
            || self.drafter_of(&thread)?.as_ref() != Some(&id)
        {
            return Err(refused(row));
        }
        let session = self.session_brief(&id)?.ok_or_else(|| refused(row))?;
        let target = EventId::try_from(changed.as_str()).map_err(|_| refused(row))?;
        let (payload, context) = draft(conn, row, *revision, &id, &target)?;
        if *revision != 1 {
            let (_, first) = draft(conn, row, 1, &id, &target)?;
            let original =
                crate::basis::event(&first, bridge, changed).ok_or_else(|| refused(row))?;
            let current =
                crate::basis::event(&context, bridge, changed).ok_or_else(|| refused(row))?;
            if !evidence::same_audience(&original.event, &current.event, hello.account.as_ref()) {
                return Err(refused(row));
            }
        }
        let decided = level_of(conn, bridge, kind, &payload)?;
        if decided.level == Level::Never {
            return Err(never(conn, bridge, &decided));
        }
        let evidence =
            evidence::read(conn, row, bridge, &target, &context, hello.account.as_ref())?;
        if thread != format!("{bridge}\n{}", evidence.subject) {
            return Err(refused(row));
        }
        Ok(RecheckBasis {
            id: row.id.clone(),
            revision: *revision,
            state: row.state.clone(),
            state_at: task.get(4)?,
            session,
            proposes: MayPropose::Reply {
                bridge: bridge.clone(),
                r#in: target,
            },
            last_run: task.get(5)?,
            registered: task.get(2)?,
            environment: conn
                .prepare_cached(ENVIRONMENT)?
                .query_map([bridge.as_str()], |r| r.get(0))?
                .collect::<Result<_, _>>()?,
            hello,
            payload,
            evidence,
        })
    }

    /// Revalidate under the writer lock. Rechecking is never an approval,
    /// even for a bridge currently set to Auto or Countdown.
    pub fn finish_recheck(
        &mut self,
        basis: &RecheckBasis,
        reply: &RecheckReply,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        self.finish_recheck_with_guides(basis, reply, &[], check, now)
    }

    /// As [`Store::finish_recheck`], and in the same transaction increments `applied` once for
    /// each distinct `guide` rule in `guides` given to this redraft.
    pub fn finish_recheck_with_guides(
        &mut self,
        basis: &RecheckBasis,
        reply: &RecheckReply,
        guides: &[RuleId],
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        // Shared borrows let the ordinary session readers use this same transaction.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let id = basis.id();
        let row = load_or_not_found(&tx, id)?;
        let at = ns(now.into())?;
        if self.recheck_basis(&row)? != *basis || basis.evidence.replaced_at > at {
            return Err(refused(&row));
        }
        let params = basis.params(reply, now)?;
        let made = make(&tx, &params, check)?;
        let next = basis.revision.checked_add(1).ok_or_else(|| refused(&row))?;
        let author = Author::Playbook {
            name: checked("playbook", PLAYBOOK.into())?,
        };
        add_revision(&tx, id, next, &made, &params.packet, &author, None, at)?;
        tx.prepare_cached(
            "UPDATE proposals
             SET revision=?2, about=?3, place=?4, why_now=?5,
                 recheck_count=recheck_count+1, recheck_requires_ask=1
             WHERE id=?1",
        )?
        .execute(params![
            id.as_str(),
            next,
            json(made.about.as_ref())?,
            json(made.place.as_ref())?,
            params.packet.why_now
        ])?;
        set_state(&tx, id, &ProposalState::Pending, now)?;
        if let Some(w) = &row.workstream {
            workstreams::touch(&tx, w, now)?;
        }
        crate::store::rules::applied_by_ids(&tx, guides)?;
        let brief = answer(&tx, id)?;
        tx.commit()?;
        Ok(brief)
    }
}

/// Read the unfitted packet. A previous recheck keeps its original session,
/// but only an agent revision can have started the chain.
fn draft(
    conn: &Connection,
    row: &Row,
    n: u32,
    session: &SessionId,
    target: &EventId,
) -> Result<(Value, Context), CallError> {
    let rev = revision(conn, &row.id, n)?;
    let (packet, context) = conn
        .prepare_cached("SELECT packet, context FROM revisions WHERE proposal_id=?1 AND n=?2")?
        .query_row(params![row.id.as_str(), n], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let packet: Packet = decode("packet", packet)?.ok_or_else(|| refused(row))?;
    let context: Context = decode("context", context)?.ok_or_else(|| refused(row))?;
    match (rev.author, packet.provenance) {
        (
            Author::Agent {
                role: AgentRole::Drafter,
            },
            Provenance::Agent {
                role: AgentRole::Drafter,
                session: id,
            },
        ) if &id == session => (),
        (Author::Playbook { name }, Provenance::Playbook { name: from })
            if n > 1 && name == from && name.as_str() == PLAYBOOK => {}
        _ => return Err(refused(row)),
    }
    let payload = rev.payload;
    let Some(fields) = payload.as_object() else {
        return Err(refused(row));
    };
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "in" | "text" | "text_format" | "broadcast"))
        || payload["in"].as_str() != Some(target.as_str())
        || fields
            .get("broadcast")
            .is_some_and(|v| v.as_bool() != Some(false))
        || context.events.len() > MAX_SOURCES
        || !context.events.iter().any(|f| &f.event.id == target)
    {
        return Err(refused(row));
    }
    Ok((payload, context))
}
