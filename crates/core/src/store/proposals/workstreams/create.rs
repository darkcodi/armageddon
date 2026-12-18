//! A selection names an exact subject, bridge and version observed in local
//! search. Membership in the timeline is broader and follows SPEC §6.1.

use super::{checked, invalid_all, json, link_sources, now_ns, read};
use crate::effects::Executed;
use crate::store::{CallError, Store, StoreError, proposals};
use armageddon_proto::local_api::workstreams::{
    CreateWorkstream, LinkRevision, Priority, WorkstreamHead,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, WorkstreamId};
use armageddon_proto::{BridgeId, Event, Ref};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

pub(super) struct Source {
    pub bridge: BridgeId,
    pub identity: Vec<u8>,
    pub label: String,
}

pub(in crate::store) struct Subject {
    pub event: Event,
    pub identity: Vec<u8>,
    change: i64,
}

impl Subject {
    /// change_seq catches edits even if undone. A duplicate can also
    /// refresh metadata such as the URL without advancing that sequence.
    pub fn revision(
        &self,
        conn: &Connection,
        bridge: &BridgeId,
    ) -> Result<LinkRevision, StoreError> {
        let evidence = json(
            "link evidence",
            &(
                proposals::autonomy_revision(conn)?,
                bridge,
                &self.identity,
                self.change,
                &self.event,
            ),
        )?;
        checked(
            "link revision",
            crate::token::base64url(&Sha256::digest(evidence)),
        )
    }
}

// The retained event may come from an earlier registration. For V26 rows
// also honor the existing detachment and duplicate-refresh evidence.
pub(in crate::store::proposals) const SUBJECT: &str = "SELECT e.event,e.change_seq,b.link_source
     FROM bridges b JOIN hellos h ON h.bridge_id=b.bridge_id
     JOIN events e ON e.bridge_id=b.bridge_id AND e.link_source=b.link_source
     LEFT JOIN attention_detached d ON d.bridge_id=b.bridge_id
     WHERE b.bridge_id=?1 AND b.enabled=1 AND b.removing=0
       AND NOT EXISTS (SELECT 1 FROM awaiting_hello WHERE bridge_id=b.bridge_id)
       AND (?3='url' OR json_extract(h.hello,'$.system')=?3)
       AND e.subject=?2 AND e.deleted=0
       AND (d.last_change IS NULL OR e.change_seq>d.last_change OR EXISTS
           (SELECT 1 FROM attention_refreshed f WHERE f.bridge_id=b.bridge_id AND f.event_id=e.id))
     ORDER BY e.occurred_at DESC,e.id DESC LIMIT 1";

pub(in crate::store) fn subject(
    conn: &Connection,
    bridge: &BridgeId,
    name: &Ref,
) -> Result<Option<Subject>, StoreError> {
    if let Some(url) = name.as_str().strip_prefix("url:")
        && armageddon_proto::local_api::search::picker_url(url).is_none()
    {
        return Ok(None);
    }
    let row = conn
        .prepare_cached(SUBJECT)?
        .query_row(
            params![bridge.as_str(), name.as_str(), name.system()],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(body, change, identity)| {
        let event =
            serde_json::from_str(&body).map_err(|e| StoreError::decode("subject event", e))?;
        Ok(Subject {
            event,
            change,
            identity,
        })
    })
    .transpose()
}

pub(in crate::store::proposals) const REPLAY: &str =
    "SELECT id,create_digest FROM workstreams WHERE create_key=?1";

fn conflict(message: &'static str) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

impl Store {
    /// `workstreams.create`. Replays return the current head, even if a
    /// selected source is now gone. Only the original creation has effects.
    pub fn create_workstream(
        &mut self,
        params: &CreateWorkstream,
        now: jiff::Timestamp,
    ) -> Result<(WorkstreamHead, Executed), CallError> {
        params.check().map_err(invalid_all)?;
        let title = params.title.trim();
        let goal = params
            .goal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let priority = match params.priority {
            Priority::Normal => "normal",
            Priority::Low => "low",
            Priority::High => "high",
        };
        // Compare against the submission, never mutable current state.
        let digest = Sha256::digest(json(
            "workstream submission",
            &(title, goal, priority, &params.links),
        )?);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        let prior: Option<(String, Vec<u8>)> = tx
            .prepare_cached(REPLAY)?
            .query_row([params.key.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let id: WorkstreamId = if let Some((id, original)) = prior {
            if original != digest[..] {
                return Err(conflict(
                    "This key was used for a different workstream submission.",
                ));
            }
            checked("workstream id", id)?
        } else {
            let mut sources = Vec::with_capacity(params.links.len());
            for link in &params.links {
                let stale =
                    || conflict("A link has changed or is unavailable. Choose the links again.");
                let current = subject(&tx, &link.bridge, &link.r#ref)?.ok_or_else(stale)?;
                if current.revision(&tx, &link.bridge)? != link.revision {
                    return Err(stale());
                }
                sources.push(Source {
                    bridge: link.bridge.clone(),
                    identity: current.identity,
                    label: read::label(&link.r#ref, &current.event),
                });
            }
            let id = crate::ids::workstream_id(now)?;
            tx.prepare_cached(
                "INSERT INTO workstreams
                (id,title,state,created_at,updated_at,goal,priority,create_key,create_digest)
                VALUES (?1,?2,'next',?3,?3,?4,?5,?6,?7)",
            )?
            .execute(params![
                id.as_str(),
                title,
                now_ns(now)?,
                goal,
                priority,
                params.key.as_str(),
                &digest[..]
            ])?;
            let selected = params
                .links
                .iter()
                .zip(&sources)
                .map(|(l, s)| (&l.r#ref, Some(s)));
            link_sources(&tx, &id, selected, now, &mut out)?;
            out.touched(&id);
            id
        };
        let mut head =
            read::head(&tx, &id)?.ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        tx.commit()?;
        Ok((head, out))
    }
}

/// A review creates an ordinary workstream. Linking the MR includes the
/// triggering request and other history through the normal timeline indexes.
pub(in crate::store) fn review_workstream(
    conn: &Connection,
    id: &WorkstreamId,
    evidence: &crate::store::ReviewEvidence,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let source = Source {
        bridge: evidence.bridge.clone(),
        identity: evidence.source.clone(),
        label: read::label(&evidence.change, &evidence.trigger.event.event),
    };
    conn.execute(
        "INSERT INTO workstreams(id,title,state,created_at,updated_at,priority)
       VALUES(?1,?2,'next',?3,?3,'normal')",
        params![id.as_str(), source.label, now_ns(now)?],
    )?;
    link_sources(
        conn,
        id,
        std::iter::once((&evidence.change, Some(&source))),
        now,
        out,
    )?;
    out.touched(id);
    Ok(())
}

/// A settled Coder failure creates an ordinary workstream for its merge request, linked as
/// the review links its own, titled by the merge request's label from its trigger.
pub(in crate::store) fn coder_workstream(
    conn: &Connection,
    bridge: &BridgeId,
    change: &Ref,
    identity: &[u8],
    trigger: &Event,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<WorkstreamId, StoreError> {
    let id = crate::ids::workstream_id(now)?;
    let source = Source {
        bridge: bridge.clone(),
        identity: identity.to_vec(),
        label: read::label(change, trigger),
    };
    conn.execute(
        "INSERT INTO workstreams(id,title,state,created_at,updated_at,priority)
       VALUES(?1,?2,'next',?3,?3,'normal')",
        params![id.as_str(), source.label, now_ns(now)?],
    )?;
    link_sources(
        conn,
        &id,
        std::iter::once((change, Some(&source))),
        now,
        out,
    )?;
    out.touched(&id);
    Ok(id)
}

/// Ownership is exact, even though the visible timeline also keeps mentions.
pub(in crate::store) fn incident_workstream(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    identity: Vec<u8>,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<WorkstreamId, StoreError> {
    let id = crate::ids::workstream_id(now)?;
    let source = Source {
        bridge: bridge.clone(),
        identity,
        label: read::label(&event.subject, event),
    };
    let title = armageddon_proto::text::cleaned(
        &format!("Investigate {}", source.label),
        armageddon_proto::local_api::bounds::MAX_LABEL_CHARS,
    );
    conn.execute("INSERT INTO workstreams(id,title,state,created_at,updated_at,priority) VALUES(?1,?2,'next',?3,?3,'normal')",params![id.as_str(),title,now_ns(now)?])?;
    link_sources(
        conn,
        &id,
        std::iter::once((&event.subject, Some(&source))),
        now,
        out,
    )?;
    out.touched(&id);
    Ok(id)
}
