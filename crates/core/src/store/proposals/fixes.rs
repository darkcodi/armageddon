//! One reviewable action from a verified linked fix.
use super::{
    CallError, PayloadCheck,
    agent::insert_card,
    ns,
    propose::{go, make},
    workstreams,
};
use crate::{
    effects::Executed,
    store::{FixId, Store, StoreError, fixes},
};
use armageddon_proto::local_api::{
    ProposalId,
    dev::{DevContext, DevPropose, Target},
    proposals::Author,
};
use rusqlite::{TransactionBehavior, params};

fn invalid() -> StoreError {
    StoreError::decode("linked fix", "invalid transition")
}

impl Store {
    /// Consume a ready pair once, even when the current policy or payload
    /// schema refuses it. On a storage failure the entire job rolls back.
    /// The caller publishes the new card and carries any ordinary effects.
    pub fn publish_fix(
        &mut self,
        id: FixId,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<(Option<ProposalId>, Executed), CallError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let Some((link, draft)) = fixes::ready(&tx, id, ns(now.into())?)? else {
            tx.execute(
                "UPDATE fix_intake SET stage='stale' WHERE seq=?1 AND stage='ready'",
                [id.0],
            )?;
            tx.commit()?;
            return Ok((None, out));
        };
        let author = Author::Playbook {
            name: "move-on-fix".try_into().map_err(|_| invalid())?,
        };
        // The intake owns the replay identity. No dev key or agent session
        // is installed on the card.
        let p = DevPropose {
            key: format!("move-{}", id.0).try_into().map_err(|_| invalid())?,
            bridge: link.jira,
            kind: "ticket.transition".try_into().map_err(|_| invalid())?,
            workstream: Target::None,
            packet: Box::new(draft.packet),
            payload: serde_json::to_value(draft.transition).map_err(|_| invalid())?,
            context: DevContext {
                objects: draft.objects,
                ..Default::default()
            },
            cause: None,
        };
        p.check().map_err(|_| invalid())?;
        let made = match make(&tx, &p, check) {
            Ok(m) => m,
            Err(CallError::Refused(_)) => {
                tx.execute(
                    "UPDATE fix_intake SET stage='failed' WHERE seq=?1 AND stage='ready'",
                    [id.0],
                )?;
                tx.commit()?;
                return Ok((None, out));
            }
            Err(e) => return Err(e),
        };
        if made.target.as_deref() != Some(link.ticket.as_str())
            || serde_json::from_str::<serde_json::Value>(&made.preconditions)
                .map_err(|_| invalid())?
                != serde_json::json!({"exists":true,"ticket_status":"In Progress"})
        {
            return Err(invalid().into());
        }
        let card = insert_card(
            &tx,
            None,
            Some(&link.workstream),
            &p,
            &p.packet,
            &made,
            &author,
            None,
            now,
        )?;
        if tx.execute(
            "UPDATE fix_intake SET stage='proposed',proposal=?2
             WHERE seq=?1 AND stage='ready' AND proposal IS NULL",
            params![id.0, card.as_str()],
        )? != 1
        {
            return Err(invalid().into());
        }
        workstreams::touch(&tx, &link.workstream, now)?;
        out.touched(&link.workstream);
        go(&tx, &card, &made, now, &mut out)?;
        tx.commit()?;
        Ok((Some(card), out))
    }
}

/// An edit may change the words on an approved move. A different issue
/// or transition would need its own evidence and approval.
pub(super) fn keeps_target(
    conn: &rusqlite::Connection,
    card: &ProposalId,
    payload: &serde_json::Value,
) -> Result<bool, StoreError> {
    use rusqlite::OptionalExtension;
    let ticket: Option<String> = conn
        .prepare_cached("SELECT ticket FROM fix_intake WHERE proposal=?1")?
        .query_row([card.as_str()], |r| r.get(0))
        .optional()?;
    Ok(ticket.is_none_or(|t| payload["ticket"] == t && payload["to_status"] == "In Review"))
}

/// A retired source remains retired even if the same link reappears.
/// Only new Posts are gated. Outcomes and status checks still belong to
/// the original idempotency key.
pub(super) fn retired(conn: &rusqlite::Connection, card: &ProposalId) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM fix_intake WHERE proposal=?1 AND stage<>'proposed'")?
        .exists([card.as_str()])?)
}
