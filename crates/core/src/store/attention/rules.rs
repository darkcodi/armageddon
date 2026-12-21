//! A revision can cite a different bridge's event. Keep its exact identity,
//! then use that event's current fields, never the words on the card.

use armageddon_proto::events::Severity;
use armageddon_proto::local_api::{Attention, BreakThrough, Context, ProposalId};
use jiff::civil::Date;
use rusqlite::{Connection, OptionalExtension, params};

use super::StoreError;

const LINK: &str = "INSERT INTO attention_sources (proposal_id, position, bridge_id, event_id)
    SELECT ?1, ?2, b.bridge_id, e.id FROM bridges b
    JOIN events e ON e.bridge_id = b.bridge_id AND e.id = ?4
    WHERE b.bridge_id = ?3 AND b.removing = 0 AND (
      e.change_seq > coalesce((SELECT last_change FROM attention_detached WHERE bridge_id = ?3), 0)
      OR EXISTS (SELECT 1 FROM attention_refreshed WHERE bridge_id = ?3 AND event_id = ?4))";

/// Only a fresh packet replaces the context. Manual edits inherit it.
pub(in crate::store) fn sources(
    conn: &Connection,
    id: &ProposalId,
    context: &Context,
) -> Result<(), StoreError> {
    conn.prepare_cached("DELETE FROM attention_sources WHERE proposal_id = ?1")?
        .execute([id.as_str()])?;
    let mut link = conn.prepare_cached(LINK)?;
    for (position, found) in context.events.iter().enumerate() {
        link.execute(params![
            id.as_str(),
            position as i64,
            found.bridge.as_str(),
            found.event.id.as_str()
        ])?;
    }
    Ok(())
}

// Both the aggregate and the one-row read use these exact predicates. Parameters
// are the enabled severities, whether people are enabled, and today's date (or
// NULL when the promise rule is off). Compare JSON strings without coercion.
const EVENT: &str = "FROM attention_sources s
    JOIN bridges b ON b.bridge_id = s.bridge_id AND b.removing = 0
    JOIN events e ON e.bridge_id = s.bridge_id AND e.id = s.event_id
    WHERE s.proposal_id = p.id AND p.orphaned = 0 AND e.deleted = 0 AND (
      (e.kind IN ('alert.fired', 'query.threshold_breached')
       AND e.event -> '$.fields.severity' IN (SELECT json_quote(value) FROM json_each(?1)))
      OR (?2 AND e.kind = 'message.dm' AND EXISTS (
        SELECT 1 FROM attention_people person WHERE person.bridge_id = s.bridge_id
        AND person.actor_id = json_extract(e.event, '$.actor.id'))))";
const DUE: &str = "SELECT 1 FROM commitments c
    WHERE c.workstream_id = p.workstream_id AND c.due_date = ?3 AND c.done_at IS NULL";

fn held_sql() -> String {
    // Countdown and Sending are in the Inbox but never need a decision. Their
    // controls must remain available throughout Focus.
    format!(
        "SELECT count(*) FROM proposals p INDEXED BY proposals_needing_you
        WHERE p.needs_you = 1 AND NOT EXISTS ({DUE}) AND NOT EXISTS (SELECT 1 {EVENT})"
    )
}

fn reason_sql() -> String {
    format!(
        "SELECT EXISTS ({DUE}), (
        SELECT CASE WHEN e.kind = 'message.dm' THEN e.event -> '$.actor'
                    ELSE e.event -> '$.fields.severity' END
        {EVENT}
        ORDER BY CASE WHEN e.kind = 'message.dm' THEN 5
          ELSE CASE json_extract(e.event, '$.fields.severity')
            WHEN 'critical' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2
            WHEN 'low' THEN 3 ELSE 4 END END, s.position LIMIT 1)
        FROM proposals p WHERE p.id = ?4"
    )
}

pub(in crate::store) struct Rules {
    severities: String,
    people: bool,
    due: Option<String>,
    today: Date,
    reason: String,
}

impl Rules {
    pub(in crate::store) fn new(settings: &Attention, today: Date) -> Result<Self, StoreError> {
        let focus = &settings.focus;
        let enabled: &[Severity] = if focus.alerts.on {
            &focus.alerts.severities
        } else {
            &[]
        };
        Ok(Self {
            severities: serde_json::to_string(enabled)
                .map_err(|e| StoreError::decode("severity", e))?,
            people: focus.people.on && !focus.people.people.is_empty(),
            due: focus.promises_due.then(|| today.to_string()),
            today,
            reason: reason_sql(),
        })
    }

    /// Non-breakthrough proposals plus `other` (waiting asks and active needs-you events).
    pub(in crate::store) fn held(&self, conn: &Connection, other: u32) -> Result<u32, StoreError> {
        let n: i64 = conn
            .prepare_cached(&held_sql())?
            .query_row(params![self.severities, self.people, self.due], |r| {
                r.get(0)
            })?;
        Ok(other.saturating_add(u32::try_from(n).unwrap_or(u32::MAX)))
    }

    pub(in crate::store) fn reason(
        &self,
        conn: &Connection,
        id: &ProposalId,
    ) -> Result<Option<BreakThrough>, StoreError> {
        let row: Option<(bool, Option<String>)> = conn
            .prepare_cached(&self.reason)?
            .query_row(
                params![self.severities, self.people, self.due, id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((due, event)) = row else {
            return Ok(None);
        };
        let Some(event) = event else {
            return Ok(due.then_some(BreakThrough::PromiseDue { due: self.today }));
        };
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Source {
            Alert(Severity),
            Message(armageddon_proto::Actor),
        }
        Ok(Some(
            match serde_json::from_str(&event)
                .map_err(|e| StoreError::decode("attention event", e))?
            {
                Source::Alert(severity) => BreakThrough::Alert { severity },
                Source::Message(from) => BreakThrough::DirectMessage { from },
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_notice_and_the_full_count_use_indexed_lookups() {
        let store = crate::store::Store::open_in_memory().unwrap();
        for (sql, index) in [
            (held_sql(), "proposals_needing_you"),
            (reason_sql(), "SEARCH p USING"),
            (LINK.to_owned(), "SEARCH e USING"),
        ] {
            let mut stmt = store
                .connection()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let plan = stmt
                .query_map(
                    rusqlite::params_from_iter(vec![""; stmt.parameter_count()]),
                    |r| r.get::<_, String>(3),
                )
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join("\n");
            assert!(plan.contains(index), "{plan}");
            assert!(plan.contains("SEARCH e USING"), "{plan}");
            if sql != LINK {
                for required in [
                    "SEARCH s USING",
                    "SEARCH person USING",
                    "commitments_by_due",
                ] {
                    assert!(plan.contains(required), "{plan}");
                }
            }
        }
    }
}
