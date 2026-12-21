//! `workstreams.list` and `workstreams.get`: proto's answers, whole and bounded.

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{Watch, WatchFor};
use armageddon_proto::local_api::workstreams::{
    Commitment, GetWorkstream, Linked, ListWorkstreams, MAX_COMMITMENTS, MAX_DECISIONS, MAX_LINKS,
    MAX_NOTES, MAX_SINCE_LOOKED, MAX_TIMELINE_SHOWN, MAX_WAITING_ON, MAX_WORKSTREAMS, Note,
    TimelineFilter, Workstream, WorkstreamHead, WorkstreamList,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{Event, Ref};
use rusqlite::{Connection, OptionalExtension, params};

use super::super::read::IN_INBOX;
use super::super::{CallError, ROW_COLUMNS, brief, checked, decode, not_found, read_row};
use super::{at, read_state, timeline};
use crate::store::agents::categorizer::parse_priority;
use crate::store::events::read_event;
use crate::store::{Store, StoreError};

/// Returns all granted write folders for `id`, sorted lexicographically.
pub(in crate::store) fn folders_of(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT path FROM workstream_folders WHERE workstream_id = ?1 ORDER BY path ASC",
    )?;
    let rows = stmt.query_map([id.as_str()], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Counts open promises (commitments) due today or earlier in `zone`.
fn promises_due(
    conn: &Connection,
    id: &WorkstreamId,
    zone: &jiff::tz::TimeZone,
) -> Result<u32, StoreError> {
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(zone.clone())
        .date()
        .to_string();
    Ok(conn
        .prepare_cached(
            "SELECT count(*) FROM commitments
             WHERE workstream_id = ?1 AND done_at IS NULL
               AND due_date IS NOT NULL AND due_date <= ?2",
        )?
        .query_row(params![id.as_str(), today], |r| r.get(0))?)
}

pub(in crate::store) fn head(
    conn: &Connection,
    id: &WorkstreamId,
) -> Result<Option<WorkstreamHead>, StoreError> {
    head_in(conn, id, &jiff::tz::TimeZone::system())
}

pub(in crate::store) fn head_in(
    conn: &Connection,
    id: &WorkstreamId,
    zone: &jiff::tz::TimeZone,
) -> Result<Option<WorkstreamHead>, StoreError> {
    let row = conn
        .prepare_cached(
            "SELECT w.title, w.state, w.updated_at, w.priority, w.lead_session_id,
               (SELECT count(*) FROM proposals p WHERE p.workstream_id = w.id AND p.needs_you = 1)
             FROM workstreams w WHERE w.id = ?1",
        )?
        .query_row([id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, u32>(5)?,
            ))
        })
        .optional()?;
    row.map(
        |(title, state, updated_at, priority, lead_session, needs_you)| {
            let lead_session = lead_session
                .map(|s| checked::<SessionId>("session id", s))
                .transpose()?;
            let folders = folders_of(conn, id)?;
            let promises_due = promises_due(conn, id, zone)?;
            let tool_overrides_count =
                crate::store::agents::tool_settings::override_count(conn, id)?;
            Ok(WorkstreamHead {
                id: id.clone(),
                title,
                state: read_state(&state)?,
                needs_you: needs_you
                    .saturating_add(crate::store::agents::asks::waiting_in(conn, id)?),
                priority: parse_priority(&priority)?,
                updated_at: at(updated_at),
                line: super::line::line(conn, id)?,
                agent: super::line::agent(conn, id)?,
                lead_session,
                folders,
                promises_due,
                tool_overrides_count,
            })
        },
    )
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

pub(in crate::store::proposals) const LAST_SEEN: &str = "SELECT e.bridge_id, e.event FROM events e
                                    WHERE e.subject = ?1 AND e.deleted = 0
                                    ORDER BY e.occurred_at DESC, e.rowid DESC LIMIT 1";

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
        fields: event.fields,
    }))
}

fn count(conn: &Connection, query: &str, id: &WorkstreamId) -> Result<u32, StoreError> {
    Ok(conn
        .prepare_cached(query)?
        .query_row([id.as_str()], |row| row.get(0))?)
}

fn more(total: u32, shown: usize) -> u32 {
    total.saturating_sub(u32::try_from(shown).unwrap_or(u32::MAX))
}

fn limit(most: usize) -> i64 {
    i64::try_from(most).unwrap_or(i64::MAX)
}

/// Recent linked events, newest first.
pub(in crate::store::proposals) const SINCE_LOOKED: &str =
    "SELECT e.bridge_id, e.event, e.received_at, e.revised_at,
            e.seen_at, e.observed_at, e.revision, e.late
     FROM workstream_events w
     JOIN events e ON e.bridge_id = w.bridge_id AND e.id = w.event_id
     WHERE w.workstream_id = ?1
       AND NOT EXISTS (SELECT 1 FROM action_results r WHERE r.event = e.rowid)
     ORDER BY w.linked_at DESC, e.occurred_at DESC, e.rowid DESC LIMIT ?2";

pub(in crate::store::proposals) const UNREAD_COUNT: &str =
    "SELECT count(*) FROM workstream_events w
     JOIN events e ON e.bridge_id = w.bridge_id AND e.id = w.event_id
     WHERE w.workstream_id = ?1
       AND NOT EXISTS (SELECT 1 FROM action_results r WHERE r.event = e.rowid)";

pub(in crate::store::proposals) const WAITING_ON: &str = "SELECT id, watch, created_at FROM watches
                                     WHERE workstream_id = ?1 AND ended IS NULL
                                     ORDER BY created_at, id LIMIT ?2";

impl Store {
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
        let zone = self.zone();
        let mut list = WorkstreamList::default();
        for id in ids {
            let id: WorkstreamId = checked("workstream id", id)?;
            if let Some(head) = head_in(&self.conn, &id, &zone)? {
                list.workstreams.push(head);
            }
        }
        list.more = more(total, list.workstreams.len());
        list.done = super::done::count(&self.conn)?;
        list.fit();
        Ok(list)
    }

    pub fn workstream(&self, params: &GetWorkstream) -> Result<Workstream, CallError> {
        let zone = self.zone();
        let tx = self.conn.unchecked_transaction()?;
        let conn = &tx;
        let id = &params.id;
        let head =
            head_in(conn, id, &zone)?.ok_or_else(|| not_found(format!("no workstream {id}")))?;
        let folders = head.folders.clone();
        let lead_session = head.lead_session.clone();

        let mut links = Vec::new();
        {
            let mut stmt = conn.prepare_cached(
                "SELECT ref, source_bridge, source_identity, source_label
                 FROM workstream_links WHERE workstream_id = ?1 ORDER BY n",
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
            .prepare_cached("SELECT looked_at, goal FROM workstreams WHERE id = ?1")?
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
                "SELECT id, to_json, text, due_date, done_at, created_at FROM commitments
                 WHERE workstream_id = ?1
                 ORDER BY done_at IS NOT NULL, due_date IS NULL, due_date, created_at, id LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![id.as_str(), limit(MAX_COMMITMENTS)])?;
            while let Some(row) = rows.next()? {
                let due: Option<String> = row.get(3)?;
                let done_at: Option<i64> = row.get(4)?;
                commitments.push(Commitment {
                    id: checked("commitment id", row.get(0)?)?,
                    to: decode("actor", row.get(1)?)?,
                    text: row.get(2)?,
                    due: due
                        .map(|d| d.parse().map_err(|e| StoreError::decode("due", e)))
                        .transpose()?,
                    done_at: done_at.map(at),
                    created_at: at(row.get(5)?),
                });
            }
        }
        let commitments_more = more(
            count(
                conn,
                "SELECT count(*) FROM commitments WHERE workstream_id = ?1",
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
            folders,
            lead_session,
        };
        page.fit();
        Ok(page)
    }
}
