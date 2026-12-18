//! `workstreams.list` and `workstreams.get`: proto's answers, whole and bounded.

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::proposals::{Watch, WatchFor};
use armageddon_proto::local_api::workstreams::{
    Commitment, GetWorkstream, Linked, ListWorkstreams, MAX_COMMITMENTS, MAX_DECISIONS, MAX_LINKS,
    MAX_NOTES, MAX_SINCE_LOOKED, MAX_TIMELINE_SHOWN, MAX_WAITING_ON, MAX_WORKSTREAMS, Note,
    Priority, TimelineFilter, Workstream, WorkstreamHead, WorkstreamList,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{Event, Ref};
use rusqlite::{Connection, OptionalExtension, params};

use super::super::read::IN_INBOX;
use super::super::{CallError, ROW_COLUMNS, brief, checked, decode, not_found, read_row};
use super::{at, read_state, timeline};
use crate::store::events::read_event;
use crate::store::{Store, StoreError};

/// What the list and a page show of `id`; `None` when there is no such workstream. `needs_you`
/// counts its proposals waiting on you and its sessions' asks waiting for you; `line` and
/// `agent` are [`super::line`]'s.
pub(in crate::store) fn head(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<WorkstreamHead>, StoreError> {
    let row = conn
        .prepare_cached(
            "SELECT w.title, w.state, w.updated_at, w.priority,
               (SELECT count(*) FROM proposals p WHERE p.workstream_id = w.id AND p.needs_you = 1)
             FROM workstreams w WHERE w.id = ?1",
        )?
        .query_row([id.as_str()], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, u32>(4)?,
            ))
        })
        .optional()?;
    row.map(|(title, state, updated_at, priority, needs_you)| {
        Ok(WorkstreamHead {
            id: id.clone(),
            title,
            state: read_state(&state)?,
            needs_you: needs_you.saturating_add(crate::store::agents::asks::waiting_in(conn, id)?),
            priority: match priority.as_deref() {
                None => None,
                Some("high") => Some(Priority::High),
                Some("low") => Some(Priority::Low),
                Some("normal") => Some(Priority::Normal),
                Some(_) => return Err(StoreError::decode("priority", "unknown value")),
            },
            updated_at: at(updated_at),
            line: super::line::line(conn, id)?,
            agent: super::line::agent(conn, id)?,
        })
    })
    .transpose()
}

/// A stored event as a page shows it: without `raw`.
pub(in crate::store) fn found(row: &rusqlite::Row<'_>) -> Result<FoundEvent, StoreError> {
    let stored = read_event(row)?;
    let mut event = stored.event;
    event.raw = None;
    Ok(FoundEvent {
        bridge: stored.bridge,
        event,
        observed_at: stored.observed_at,
        received_at: stored.received_at,
        revised_at: stored.revised_at,
        revision: stored.revision,
        late: stored.late,
    })
}

/// A link's label: the source's words for it, never its text. The ref's key (`PAY-42`,
/// `pay/api!123`), a `url:` ref's URL; a thread, by its place: "#team-payments thread".
/// Cleaned and cut (I4).
pub(in crate::store::proposals) fn label(r: &Ref, event: &Event) -> String {
    let words = match r.as_str().strip_prefix("url:") {
        Some(url) => url.to_owned(),
        None => {
            let mut parts = r.as_str().splitn(3, ':');
            let (_system, kind, key) = (parts.next(), parts.next(), parts.next());
            match (kind, &event.location) {
                (Some("msg"), Some(place)) => format!("{} thread", place.label),
                _ => key.unwrap_or(r.as_str()).to_owned(),
            }
        }
    };
    cleaned(&words, MAX_LABEL_CHARS)
}

/// The newest undeleted event whose subject is `r`: one step of `events_by_subject`.
pub(in crate::store::proposals) const LAST_SEEN: &str = "SELECT e.bridge_id, e.event FROM events e
                                    WHERE e.subject = ?1 AND e.deleted = 0
                                    ORDER BY e.occurred_at DESC, e.rowid DESC LIMIT 1";

/// `r` as last seen; `None` until an event has it as its subject, since a link names its
/// bridge.
fn linked(
    conn: &Connection,
    r: &Ref,
    source: Option<super::create::Source>,
) -> Result<Option<Linked>, StoreError> {
    if let Some(source) = source {
        let mut chip = Linked {
            r#ref: r.clone(),
            bridge: source.bridge,
            label: source.label,
            url: None,
            fields: Default::default(),
        };
        if let Some(live) = super::create::subject(conn, &chip.bridge, r)?
            && live.identity == source.identity
        {
            chip.label = label(r, &live.event);
            chip.url = live.event.url;
            chip.fields = live.event.fields;
        }
        return Ok(Some(chip));
    }
    let row: Option<(String, String)> = conn
        .prepare_cached(LAST_SEEN)?
        .query_row([r.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((bridge, event)) = row else {
        return Ok(None);
    };
    let event: Event = serde_json::from_str(&event).map_err(|e| StoreError::decode("event", e))?;
    Ok(Some(Linked {
        r#ref: r.clone(),
        bridge: checked("bridge id", bridge)?,
        label: label(r, &event),
        url: event.url.clone(),
        // `Workstream::fit` keeps only the standard keys that aren't lists.
        fields: event.fields,
    }))
}

fn count(conn: &Connection, query: &str, id: &WorkstreamId) -> Result<u32, StoreError> {
    Ok(conn
        .prepare_cached(query)?
        .query_row([id.as_str()], |row| row.get(0))?)
}

/// Past `shown`, of `total`.
fn more(total: u32, shown: usize) -> u32 {
    total.saturating_sub(u32::try_from(shown).unwrap_or(u32::MAX))
}

fn limit(most: usize) -> i64 {
    i64::try_from(most).unwrap_or(i64::MAX)
}

/// Unacknowledged arrivals, newest first. Keep arrival time for sorting only.
pub(in crate::store::proposals) const SINCE_LOOKED: &str =
    "SELECT e.bridge_id, e.event, e.received_at, e.revised_at,
            e.seen_at, e.observed_at, e.revision, e.late
     FROM workstream_events w JOIN events e ON e.rowid = w.event
     WHERE w.workstream_id = ?1 AND w.looked_revision IS NULL
       AND NOT EXISTS (SELECT 1 FROM action_results r WHERE r.event = w.event)
     ORDER BY w.arrived_at DESC, w.occurred_at DESC, w.event DESC LIMIT ?2";

pub(in crate::store::proposals) const UNREAD_COUNT: &str =
    "SELECT count(*) FROM workstream_events w
     WHERE w.workstream_id = ?1 AND w.looked_revision IS NULL
       AND NOT EXISTS (SELECT 1 FROM action_results r WHERE r.event = w.event)";

/// The live watches of a workstream, a deferral's among them, oldest first.
pub(in crate::store::proposals) const WAITING_ON: &str = "SELECT id, watch, created_at FROM watches
                                     WHERE workstream_id = ?1 AND ended IS NULL
                                     ORDER BY created_at, id LIMIT ?2";

impl Store {
    /// `workstreams.list`: the most recently updated first, done and archived ones only when
    /// asked, then [`WorkstreamList::fit`].
    pub fn workstreams(&self, params: &ListWorkstreams) -> Result<WorkstreamList, StoreError> {
        let shown = "(?1 OR state NOT IN ('done', 'archived'))";
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT id FROM workstreams WHERE {shown} ORDER BY updated_at DESC, id DESC LIMIT ?2"
        ))?;
        let ids: Vec<String> = stmt
            .query_map(
                params![params.include_done, limit(MAX_WORKSTREAMS)],
                |row| row.get(0),
            )?
            .collect::<Result<_, _>>()?;
        let total: u32 = self
            .conn
            .prepare_cached(&format!("SELECT count(*) FROM workstreams WHERE {shown}"))?
            .query_row([params.include_done], |row| row.get(0))?;
        let mut list = WorkstreamList::default();
        for id in ids {
            let id: WorkstreamId = checked("workstream id", id)?;
            if let Some(head) = head(&self.conn, &id)? {
                list.workstreams.push(head);
            }
        }
        list.more = more(total, list.workstreams.len());
        list.done = super::done::count(&self.conn)?;
        list.fit();
        Ok(list)
    }

    /// `workstreams.get`: the whole page, then [`Workstream::fit`]. `not_found` for an unknown
    /// id.
    pub fn workstream(&self, params: &GetWorkstream) -> Result<Workstream, CallError> {
        // Keep the displayed revisions and the count in one snapshot, even
        // when another connection acknowledges arrivals during the read.
        let tx = self.conn.unchecked_transaction()?;
        let conn = &tx;
        let id = &params.id;
        let head = head(conn, id)?.ok_or_else(|| not_found(format!("no workstream {id}")))?;

        let mut links = Vec::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT ref,source_bridge,source_identity,source_label FROM workstream_links WHERE workstream_id = ?1 ORDER BY n",
            )?;
            let mut rows = stmt.query([id.as_str()])?;
            while let Some(row) = rows.next()? {
                if links.len() == MAX_LINKS {
                    break;
                }
                let r: Ref = checked("ref", row.get(0)?)?;
                let source = if let Some(bridge) = row.get::<_, Option<String>>(1)? {
                    Some(super::create::Source {
                        bridge: checked("bridge id", bridge)?,
                        identity: row.get(2)?,
                        label: row.get(3)?,
                    })
                } else {
                    None
                };
                if let Some(link) = linked(conn, &r, source)? {
                    links.push(link);
                }
            }
        }

        let mut decisions = Vec::new();
        {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {ROW_COLUMNS} FROM proposals
                 WHERE workstream_id = ?1 AND state_name IN {IN_INBOX} ORDER BY seq LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_DECISIONS)])?;
            while let Some(row) = rows.next()? {
                decisions.push(brief(conn, &read_row(row)?)?);
            }
        }
        let decisions_more = more(
            count(
                conn,
                &format!(
                    "SELECT count(*) FROM proposals WHERE workstream_id = ?1
                     AND state_name IN {IN_INBOX}"
                ),
                id,
            )?,
            decisions.len(),
        );

        let (looked, goal): (Option<i64>, Option<String>) = conn
            .prepare_cached("SELECT looked_at,goal FROM workstreams WHERE id = ?1")?
            .query_row([id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut since_looked = Vec::new();
        {
            let mut stmt = conn.prepare_cached(SINCE_LOOKED)?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_SINCE_LOOKED)])?;
            while let Some(row) = rows.next()? {
                since_looked.push(found(row)?);
            }
        }
        let since_total = count(conn, UNREAD_COUNT, id)?;
        let since_looked_more = more(since_total, since_looked.len());

        let mut waiting_on = Vec::new();
        {
            let mut stmt = conn.prepare_cached(WAITING_ON)?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_WAITING_ON)])?;
            while let Some(row) = rows.next()? {
                let watch: String = row.get(1)?;
                let watch: WatchFor =
                    serde_json::from_str(&watch).map_err(|e| StoreError::decode("watch", e))?;
                waiting_on.push(Watch {
                    id: checked("watch id", row.get(0)?)?,
                    watch,
                    created_at: at(row.get(2)?),
                });
            }
        }
        let waiting_on_more = more(
            count(
                conn,
                "SELECT count(*) FROM watches WHERE workstream_id = ?1 AND ended IS NULL",
                id,
            )?,
            waiting_on.len(),
        );

        let mut commitments = Vec::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT id, to_actor, text, due, created_at FROM commitments
                 WHERE workstream_id = ?1 AND done_at IS NULL
                 ORDER BY due IS NULL, due, created_at, id LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_COMMITMENTS)])?;
            while let Some(row) = rows.next()? {
                let due: Option<String> = row.get(3)?;
                commitments.push(Commitment {
                    id: checked("commitment id", row.get(0)?)?,
                    to: decode("actor", row.get(1)?)?,
                    text: row.get(2)?,
                    due: due
                        .map(|d| d.parse().map_err(|e| StoreError::decode("due", e)))
                        .transpose()?,
                    created_at: at(row.get(4)?),
                });
            }
        }
        let commitments_more = more(
            count(
                conn,
                "SELECT count(*) FROM commitments
                 WHERE workstream_id = ?1 AND done_at IS NULL",
                id,
            )?,
            commitments.len(),
        );

        let mut notes = Vec::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT id, text, author, at FROM notes WHERE workstream_id = ?1
                 ORDER BY at DESC, id DESC LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_NOTES)])?;
            while let Some(row) = rows.next()? {
                let author: String = row.get(2)?;
                notes.push(Note {
                    id: checked("note id", row.get(0)?)?,
                    text: row.get(1)?,
                    by: serde_json::from_str(&author)
                        .map_err(|e| StoreError::decode("author", e))?,
                    at: at(row.get(3)?),
                });
            }
        }
        let notes_more = more(
            count(
                conn,
                "SELECT count(*) FROM notes WHERE workstream_id = ?1",
                id,
            )?,
            notes.len(),
        );

        let first = timeline::page(conn, id, TimelineFilter::All, None, MAX_TIMELINE_SHOWN)?;
        tx.commit()?;
        let mut page = Workstream {
            head,
            goal,
            links,
            decisions,
            decisions_more,
            looked_at: looked.map(at),
            since_looked,
            since_looked_more,
            waiting_on,
            waiting_on_more,
            commitments,
            commitments_more,
            notes,
            notes_more,
            timeline: first.items,
            timeline_more: first.more,
        };
        page.fit();
        Ok(page)
    }
}
