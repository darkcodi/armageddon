//! A new request is stamped when first seen, promoted only by the
//! deterministic rule at cursor commit. Neither edits nor metadata
//! refreshes can confer a grant that was missing on first observation.
use armageddon_proto::local_api::ReviewMappingId;
use armageddon_proto::local_api::agents::review::contains_merge_request;
use armageddon_proto::{BridgeId, CommitSha, Event, Hello, Ref};
use rusqlite::{Connection, OptionalExtension, params};

use super::{IntakeEvent, ns, settings, triage};
use crate::store::{StoreError, review_projects};

/// The sequence of the original trigger. Never reused by a later request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReviewId(i64);

const KIND: &str = "change.review_requested";

pub(in crate::store) fn declared(hello: &Hello) -> bool {
    hello.event_kinds.iter().any(|k| k.as_str() == KIND) && review_projects::supports_reads(hello)
}

const GRANT: &str = "SELECT p.id,p.connected_at,h.hello
 FROM review_projects p JOIN bridges b ON b.bridge_id=p.bridge_id AND b.link_source=p.link_source
 JOIN hellos h ON h.bridge_id=b.bridge_id
 JOIN scopes s ON s.bridge_id=b.bridge_id AND s.scope=?3
 JOIN events e ON e.bridge_id=b.bridge_id AND e.id=?4 AND e.link_source=b.link_source
 WHERE p.bridge_id=?1 AND p.project=?2 AND b.enabled=1 AND b.removing=0
 AND e.occurred_at>=max(b.watched_since,s.declared_at)";

fn grant(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
) -> Result<Option<ReviewMappingId>, StoreError> {
    if event.kind.as_str() != KIND
        || event.deleted
        || event.actor.as_ref().is_some_and(|a| a.is_me)
        || event.id.system() != event.subject.system()
    {
        return Ok(None);
    }
    let Some(scope) = &event.scope else {
        return Ok(None);
    };
    let Some((name, _)) = event.subject.key().split_once('!') else {
        return Ok(None);
    };
    let Ok(project) = Ref::try_from(format!("{}:project:{name}", event.subject.system())) else {
        return Ok(None);
    };
    if !contains_merge_request(&project, &event.subject) {
        return Ok(None);
    }
    let Some((mapping, since, text)) = conn
        .prepare_cached(GRANT)?
        .query_row(
            params![
                bridge.as_str(),
                project.as_str(),
                scope.as_str(),
                event.id.as_str()
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mapping =
        ReviewMappingId::try_from(mapping).map_err(|e| StoreError::decode("review mapping", e))?;
    let fresh = match since {
        Some(at) => ns(event.occurred_at)? >= at,
        None => crate::ids::after_mapping(event.occurred_at.as_jiff(), &mapping),
    };
    let hello: Hello = serde_json::from_str(&text).map_err(|e| StoreError::decode("hello", e))?;
    if !fresh
        || !declared(&hello)
        || hello.system.as_str() != project.system()
        || !settings::reviewing(conn)?
        || conn.prepare_cached(triage::ANSWERED)?.exists(params![
            event.subject.as_str(),
            bridge.as_str(),
            ns(event.occurred_at)?
        ])?
    {
        return Ok(None);
    }
    Ok(Some(mapping))
}

const HEAD: &str = "SELECT h.sha FROM change_heads h JOIN bridges b
 ON h.bridge_id=b.bridge_id AND h.link_source=b.link_source WHERE b.bridge_id=?1 AND h.subject=?2";

// No SHA on the request is normal. A disagreement on V30's clock
// (row with NULL sha) differs from no observation at all.
fn head(
    conn: &Connection,
    bridge: &BridgeId,
    subject: &Ref,
) -> Result<Option<Option<String>>, StoreError> {
    Ok(conn
        .prepare_cached(HEAD)?
        .query_row(params![bridge.as_str(), subject.as_str()], |r| r.get(0))
        .optional()?)
}

const STAMP: &str = "INSERT INTO review_intake
 (seq,bridge_id,subject,link_source,mapping,event_id,revision,scope,occurred_at,sha,stage)
 SELECT change_seq,bridge_id,subject,link_source,?3,id,revision,scope,occurred_at,?4,'intake'
 FROM events WHERE bridge_id=?1 AND id=?2
 ON CONFLICT(bridge_id,subject) DO UPDATE SET seq=excluded.seq,link_source=excluded.link_source,
 mapping=excluded.mapping,event_id=excluded.event_id,revision=excluded.revision,scope=excluded.scope,
 occurred_at=excluded.occurred_at,sha=excluded.sha,stage='intake',claimed=0,workstream=NULL,
 object_id=NULL,diff_id=NULL,waiting=NULL
 WHERE (excluded.occurred_at,excluded.seq)>(review_intake.occurred_at,review_intake.seq)";

pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    new: bool,
) -> Result<(), StoreError> {
    if event.deleted || event.subject.ref_type() != "mr" {
        return Ok(());
    }
    let subject = &event.subject;
    if event.actor.as_ref().is_some_and(|a| a.is_me) {
        conn.prepare_cached(
            "UPDATE review_intake SET stage='stale',waiting=NULL
         WHERE bridge_id=?1 AND subject=?2 AND occurred_at<?3",
        )?
        .execute(params![
            bridge.as_str(),
            subject.as_str(),
            ns(event.occurred_at)?
        ])?;
    }
    if !event.kind.as_str().starts_with("change.") {
        return Ok(());
    }
    // A close, even without a SHA, ends a pending review. A later
    // reopen needs its own new request. Ignore historical backfill.
    if matches!(event.kind.as_str(), "change.closed" | "change.merged")
        || matches!(
            event.fields.change().ok().and_then(|f| f.state),
            Some(
                armageddon_proto::events::ChangeState::Closed
                    | armageddon_proto::events::ChangeState::Merged
            )
        )
    {
        conn.prepare_cached(
            "UPDATE review_intake SET stage='stale',waiting=NULL
           WHERE bridge_id=?1 AND subject=?2 AND occurred_at<=?3
           AND link_source=(SELECT link_source FROM events WHERE bridge_id=?1 AND id=?4)",
        )?
        .execute(params![
            bridge.as_str(),
            subject.as_str(),
            ns(event.occurred_at)?,
            event.id.as_str()
        ])?;
        return Ok(());
    }
    // V30 already ignored out-of-order reports. Latch a contrary head
    // even if it returns to the original SHA before the next store call.
    let seen = head(conn, bridge, subject)?;
    if let Some(sha) = &seen {
        conn.prepare_cached(
            "UPDATE review_intake SET stage='stale',waiting=NULL
          WHERE bridge_id=?1 AND subject=?2 AND (?3 IS NULL OR (sha IS NOT NULL AND sha<>?3))",
        )?
        .execute(params![bridge.as_str(), subject.as_str(), sha])?;
        if sha.is_some() {
            conn.prepare_cached(
                "UPDATE review_intake SET sha=?3 WHERE bridge_id=?1 AND subject=?2 AND sha IS NULL",
            )?
            .execute(params![bridge.as_str(), subject.as_str(), sha])?;
        }
    }
    if !new || seen == Some(None) {
        return Ok(());
    }
    let Some(mapping) = grant(conn, bridge, event)? else {
        return Ok(());
    };
    let Ok(fields) = event.fields.change() else {
        return Ok(());
    };
    let sha = seen.flatten();
    if let Some(s) = fields.head_sha
        && (CommitSha::try_from(s.as_str()).is_err() || sha.as_deref() != Some(s.as_str()))
    {
        return Ok(());
    }
    conn.prepare_cached(STAMP)?.execute(params![
        bridge.as_str(),
        event.id.as_str(),
        mapping.as_str(),
        sha
    ])?;
    Ok(())
}

pub(super) fn select(conn: &Connection, e: &IntakeEvent) -> Result<Option<ReviewId>, StoreError> {
    if e.history || e.answered {
        return Ok(None);
    }
    let Some(mapping) = grant(conn, &e.event.bridge, &e.event.event)? else {
        return Ok(None);
    };
    let ws = e
        .workstream
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| StoreError::decode("review workstream", e))?;
    let n = conn
        .prepare_cached(
            "UPDATE review_intake SET stage='work',workstream=?3
        WHERE seq=?1 AND stage='intake' AND mapping=?2",
        )?
        .execute(params![e.seq, mapping.as_str(), ws])?;
    Ok((n == 1).then_some(ReviewId(e.seq)))
}

mod acquire;
pub use acquire::{ReviewEvidence, ReviewRead, ReviewStep};

impl ReviewId {
    /// Positive, opaque change sequence. A host must also match bridge and MR.
    pub fn sequence(self) -> u64 {
        self.0.unsigned_abs()
    }
}
pub mod session;
