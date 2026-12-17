//! Evidence for a new investigation. Events survive removal, and the context
//! stored with a proposal is a snapshot that can outlive edits and deletions.

use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::proposals::{GetProposal, Suggestion, What};
use armageddon_proto::local_api::{Context, Proposal, ProposalId, WorkstreamId};
use armageddon_proto::{BridgeId, EventId};
use rusqlite::{OptionalExtension, params};

use super::triage::LINKED;
use crate::store::events::{EVENT_COLUMNS, read_event};
use crate::store::{CallError, Store, StoreError};

// Same registration boundary as attention::rules::LINK. A duplicate seen
// after re-registration refreshes just that event without changing its seq.
const EVENT: &str = "FROM events e JOIN bridges b ON b.bridge_id=e.bridge_id
    WHERE b.removing=0 AND e.bridge_id=?1 AND e.id=?2 AND e.deleted=0 AND (
      e.change_seq > coalesce((SELECT last_change FROM attention_detached WHERE bridge_id=?1), 0)
      OR EXISTS (SELECT 1 FROM attention_refreshed WHERE bridge_id=?1 AND event_id=?2))";

// Removal drops these links permanently. A replacement reporting the same
// id must never supply evidence for the previous registration's cards.
const CONTEXT: &str = "FROM attention_sources a
    JOIN bridges b ON b.bridge_id=a.bridge_id AND b.removing=0
    JOIN events e ON e.bridge_id=a.bridge_id AND e.id=a.event_id
    WHERE a.proposal_id=?1 AND e.deleted=0 ORDER BY a.position DESC LIMIT 3";

fn evidence(row: &rusqlite::Row<'_>) -> Result<FoundEvent, StoreError> {
    let mut stored = read_event(row)?;
    stored.event.raw = None;
    Ok(FoundEvent {
        bridge: stored.bridge,
        event: stored.event,
        observed_at: stored.observed_at,
        received_at: stored.received_at,
        revised_at: stored.revised_at,
        revision: stored.revision,
        late: stored.late,
    })
}

impl Store {
    /// Current body and revision, and the same workstream triage would choose.
    pub fn investigation_event(
        &self,
        bridge: &BridgeId,
        id: &EventId,
    ) -> Result<Option<(FoundEvent, Option<WorkstreamId>)>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {EVENT_COLUMNS}, e.rowid {EVENT}"))?;
        let mut rows = stmt.query(params![bridge.as_str(), id.as_str()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let rowid: i64 = row.get(8)?;
        let workstream = self
            .conn
            .prepare_cached(LINKED)?
            .query_row([rowid], |r| r.get::<_, String>(0))
            .optional()?
            .map(|id| {
                id.parse()
                    .map_err(|e| StoreError::decode("a workstream's id", e))
            })
            .transpose()?;
        Ok(Some((evidence(row)?, workstream)))
    }

    /// A proposal for the investigation playbook only. Replace all historical
    /// context with its last three live events. Packet refs have no registration
    /// link, so even a matching name is insufficient to keep them.
    pub fn investigation_proposal(&self, id: &ProposalId) -> Result<Option<Proposal>, StoreError> {
        let present = self
            .conn
            .prepare_cached(
                "SELECT 1 FROM proposals p WHERE p.id=?1 AND p.orphaned=0 AND
             (p.bridge_id IS NULL OR EXISTS (SELECT 1 FROM bridges b
                 WHERE b.bridge_id=p.bridge_id AND b.removing=0))",
            )?
            .exists([id.as_str()])?;
        if !present {
            return Ok(None);
        }
        let mut proposal = match self.proposal(&GetProposal { id: id.clone() }) {
            Ok(p) => p,
            Err(CallError::Store(e)) => return Err(e),
            Err(CallError::Random(e)) => return Err(e.into()),
            Err(CallError::Refused(_)) => return Ok(None),
        };
        // Setup suggestions have no proposals.bridge_id. Removal releases
        // their key, even when a new bridge takes the same name.
        if let What::Suggestion(Suggestion::BridgeSetup { bridge }) = &proposal.brief.what
            && !self
                .conn
                .prepare_cached(
                    "SELECT 1 FROM proposals p JOIN bridges b ON b.bridge_id=?2
                 WHERE p.id=?1 AND p.suggestion_key IS NOT NULL AND b.removing=0",
                )?
                .exists(params![id.as_str(), bridge.as_str()])?
        {
            return Ok(None);
        }
        if let Some(detail) = &mut proposal.action {
            let mut stmt = self
                .conn
                .prepare_cached(&format!("SELECT {EVENT_COLUMNS} {CONTEXT}"))?;
            let mut rows = stmt.query([id.as_str()])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                events.push(evidence(row)?);
            }
            events.reverse();
            let cut = detail.context.cut
                || events.len() != detail.context.events.len()
                || !detail.packet.sources.is_empty();
            detail.context = Context {
                events,
                cut,
                ..Context::default()
            };
            detail.packet.sources.clear();
        }
        Ok(Some(proposal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::agents::tests::{j, messages};
    use crate::store::schema::MIGRATIONS;

    #[test]
    fn investigation_of_a_setup_suggestion_requires_its_original_registration() {
        let mut store = Store::open_in_memory().unwrap();
        messages(&mut store, 1, 1);
        let bridge = BridgeId::try_from("slack").unwrap();
        let setup = store
            .bridge_needs_settings(&bridge, true, j("10:05"))
            .unwrap()
            .suggested
            .pop()
            .unwrap();
        assert!(store.investigation_proposal(&setup).unwrap().is_some());
        store.mark_bridge_removing(&bridge).unwrap();
        assert!(store.investigation_proposal(&setup).unwrap().is_none());
        store.forget_bridge(&bridge, j("10:10")).unwrap();
        messages(&mut store, 2, 1);
        assert!(store.investigation_proposal(&setup).unwrap().is_none());
    }

    #[test]
    fn investigation_after_v17_upgrade_requires_a_new_report_for_a_removed_bridge() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        for step in MIGRATIONS.iter().take(17) {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 17).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        let mut store = Store { conn };
        messages(&mut store, 1, 2);
        let bridge = BridgeId::try_from("slack").unwrap();
        store.forget_bridge(&bridge, j("11:05")).unwrap();
        let mut store = Store::init(store.conn).unwrap();
        let current = |s: &Store, n| {
            let id = format!("slack:msg:c:{n}").parse().unwrap();
            s.investigation_event(&bridge, &id).unwrap().is_some()
        };
        messages(&mut store, 3, 1);
        assert!(!current(&store, 1));
        assert!(current(&store, 3));
        messages(&mut store, 1, 1);
        assert!(current(&store, 1));
        assert!(!current(&store, 2));
        store.mark_bridge_removing(&bridge).unwrap();
        assert!(!current(&store, 1));
    }
}
