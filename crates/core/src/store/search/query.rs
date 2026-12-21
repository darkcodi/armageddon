//! One deferred snapshot for the five sections. The non-FTS sections can
//! scan their inputs. Sort keys, not event or revision bodies, in SQLite.
//! A larger corpus would benefit from maintained person and ref indexes.

use super::{bound, fts_query, highlight::Highlight, matching::Terms, pages::Page, references};
use crate::store::{BUSY_TIMEOUT, CallError, Store, StoreError};
use crate::store::{events::EVENT_COLUMNS, proposals, time::from_ns};
use armageddon_proto::local_api::bounds::{MAX_LABEL_CHARS, MAX_PAGE_BYTES, cut_text, json_len};
use armageddon_proto::local_api::search::{Hit, MAX_SEARCH_BYTES, PersonHit, Section};
use armageddon_proto::local_api::search::{SearchHits, SearchQuery as Query};
use armageddon_proto::local_api::{ProposalId, What, WorkstreamId};
use armageddon_proto::{Actor, BridgeId};
use rusqlite::params;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// A separate WAL reader. Open after Store::open, off the writer's task.
pub struct SearchReader {
    pub(super) conn: Connection,
}

impl SearchReader {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(Self { conn })
    }

    /// Interrupt a scan or sort when the caller has gone. The predicate
    /// runs on this reader's thread every 1,000 SQLite VM instructions.
    /// It must be quick and must not call back into this connection.
    pub fn cancel_when(
        &mut self,
        cancelled: impl FnMut() -> bool + Send + 'static,
    ) -> Result<(), StoreError> {
        self.conn.progress_handler(1_000, Some(cancelled))?;
        Ok(())
    }

    pub fn search_query(&self, query: &Query) -> Result<SearchHits, CallError> {
        search(&self.conn, query)
    }
}

impl Store {
    /// Local search on this connection. Use [`SearchReader`] for concurrent service.
    pub fn search_query(&self, query: &Query) -> Result<SearchHits, CallError> {
        search(&self.conn, query)
    }
}

fn search(conn: &Connection, query: &Query) -> Result<SearchHits, CallError> {
    query.check().map_err(proposals::invalid_all)?;
    let tx = conn.unchecked_transaction()?;
    let search = Search {
        conn: &tx,
        query,
        terms: Terms::new(&query.text),
    };
    let mut hits = SearchHits::default();
    for section in [
        Section::Workstreams,
        Section::Decisions,
        Section::Events,
        Section::People,
        Section::Refs,
    ] {
        if query.section.is_some_and(|s| s != section) {
            continue;
        }
        let mut page = Page::new(query)?;
        match section {
            Section::Workstreams => search.workstreams(&mut page, &mut hits)?,
            Section::Decisions => search.decisions(&mut page, &mut hits)?,
            Section::Events => search.events(&mut page, &mut hits)?,
            Section::People => search.people(&mut page, &mut hits)?,
            Section::Refs => references::collect(&search, &mut page, &mut hits)?,
        }
        page.finish(&mut hits, section, query.section.is_none())?;
    }
    if query.section.is_none() {
        hits.fit(None);
    }
    tx.commit()?;
    Ok(hits)
}

pub(super) struct Search<'a> {
    pub conn: &'a Connection,
    pub query: &'a Query,
    pub terms: Terms,
}

impl Search<'_> {
    pub fn filters(&self) -> (Option<&str>, Option<i64>, Option<i64>) {
        (
            self.query.bridge.as_ref().map(|b| b.as_str()),
            bound(self.query.from),
            bound(self.query.to),
        )
    }

    fn workstreams(&self, page: &mut Page<'_>, hits: &mut SearchHits) -> Result<(), StoreError> {
        // Two ordered passes let the existing head decide the tier, including
        // open asks. Stream the links of one workstream, however many it has.
        let sql = format!(
            "WITH {} SELECT w.id, w.title, link.ref FROM workstreams w
             LEFT JOIN workstream_links link ON link.workstream_id=w.id
             WHERE (?2 IS NULL OR w.updated_at >= ?2) AND (?3 IS NULL OR w.updated_at < ?3)
               AND (?1 IS NULL OR w.id IN (
                 SELECT workstream_id FROM proposals WHERE bridge_id = ?1
                 UNION SELECT l.workstream_id FROM workstream_links l
                   JOIN sources s ON l.ref = s.ref WHERE s.bridge = ?1
                 UNION SELECT we.workstream_id FROM workstream_events we
                   JOIN events e ON e.bridge_id = we.bridge_id AND e.id = we.event_id
                   WHERE e.bridge_id = ?1 AND e.deleted = 0))
             ORDER BY w.updated_at DESC, w.id, link.n",
            references::SOURCES
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        for needed in [true, false] {
            let mut rows = stmt.query(self.filters())?;
            let mut next = rows.next()?;
            while !page.more
                && let Some(row) = next
            {
                let id: String = row.get(0)?;
                let mut matched = self.terms.start();
                matched.text(&row.get::<_, String>(1)?);
                while let Some(link) = next {
                    if link.get::<_, String>(0)? != id {
                        break;
                    }
                    if let Some(name) = link.get::<_, Option<String>>(2)? {
                        matched.reference(&name);
                    }
                    next = rows.next()?;
                }
                let Some(matched) = matched.finish() else {
                    continue;
                };
                let id = WorkstreamId::try_from(id)
                    .map_err(|e| StoreError::decode("workstream id", e))?;
                let Some(item) = proposals::search_head(self.conn, &id)? else {
                    continue;
                };
                if (item.needs_you > 0) == needed && page.take((needed, item.updated_at, &id))? {
                    hits.workstreams.push(Hit { item, matched });
                }
            }
            if page.more {
                break;
            }
        }
        Ok(())
    }

    fn decisions(&self, page: &mut Page<'_>, hits: &mut SearchHits) -> Result<(), StoreError> {
        let sql = format!(
            "SELECT id, target, seq, CASE WHEN state_name IN {} THEN 1 + needs_you ELSE 0 END AS tier
             FROM proposals WHERE (?1 IS NULL OR bridge_id = ?1 OR json_extract(suggestion,'$.bridge') = ?1)
               AND (?2 IS NULL OR created_at >= ?2) AND (?3 IS NULL OR created_at < ?3)
             ORDER BY tier DESC, seq DESC",proposals::IN_INBOX);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(self.filters())?;
        while !page.more
            && let Some(row) = rows.next()?
        {
            let id = ProposalId::try_from(row.get::<_, String>(0)?)
                .map_err(|e| StoreError::decode("proposal id", e))?;
            let item = proposals::answer(self.conn, &id)?;
            let mut matched = self.terms.start();
            if let Some(w) = &item.workstream {
                matched.text(&w.title);
            }
            if let Some(place) = &item.place {
                matched.text(&place.label);
            }
            if let Some(actor) = &item.about {
                matched.actor(actor);
            }
            if let What::Action(action) = &item.what {
                matched.gist(&action.gist);
            }
            if let Some(target) = row.get::<_, Option<String>>(1)? {
                matched.reference(&target);
            }
            if let Some(matched) = matched.finish()
                && page.take((row.get::<_, i64>(3)?, row.get::<_, i64>(2)?, id))?
            {
                hits.decisions.push(Hit { item, matched });
            }
        }
        Ok(())
    }

    fn events(&self, page: &mut Page<'_>, hits: &mut SearchHits) -> Result<(), StoreError> {
        // NUL terminates an FTS expression. Keep it a separator inside
        // the quoted word instead of letting it swallow the closing quote.
        let Some(fts) = fts_query(&self.query.text) else {
            return Ok(());
        };
        let (bridge, from, to) = self.filters();
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.rowid, e.occurred_at FROM events_fts f JOIN events e ON e.rowid = f.rowid
             WHERE events_fts MATCH ?4 AND e.deleted = 0
               AND (?1 IS NULL OR e.bridge_id = ?1)
               AND (?2 IS NULL OR e.occurred_at >= ?2) AND (?3 IS NULL OR e.occurred_at < ?3)
             ORDER BY e.occurred_at DESC, e.rowid DESC",
        )?;
        let mut rows = stmt.query(params![bridge, from, to, fts])?;
        let mut read = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events e WHERE e.rowid = ?1"
        ))?;
        let mut highlight = Highlight::new()?;
        let mut bytes = 0;
        let budget = if self.query.section.is_some() {
            MAX_PAGE_BYTES
        } else {
            MAX_SEARCH_BYTES
        };
        while !page.more
            && let Some(row) = rows.next()?
        {
            let id: i64 = row.get(0)?;
            if !page.take((row.get::<_, i64>(1)?, id))? {
                continue;
            }
            let item = read
                .query_and_then([id], proposals::found)?
                .next()
                .ok_or(rusqlite::Error::QueryReturnedNoRows)??;
            let matched = highlight.pieces(&item.event, &fts)?;
            let mut one = SearchHits {
                events: vec![Hit { item, matched }],
                ..Default::default()
            };
            one.fit(Some(Section::Events));
            let mut hit = one
                .events
                .pop()
                .ok_or_else(|| StoreError::decode("event", "larger than a page"))?;
            // cut_text truncates in place. A page of tiny titles can
            // otherwise retain a page limit's worth of full ingest buffers.
            let event = &mut hit.item.event;
            for title in [&mut event.title, &mut event.subject_title]
                .into_iter()
                .flatten()
            {
                title.shrink_to_fit();
            }
            bytes += json_len(&hit);
            hits.events.push(hit);
            // Everything past this event must be shed. Keep the overflow
            // hit so fit can apply the normal largest-section rule.
            if bytes > budget {
                page.more = true;
            }
        }
        Ok(())
    }

    fn people(&self, page: &mut Page<'_>, hits: &mut SearchHits) -> Result<(), StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "WITH ranked AS (
                SELECT rowid AS id, bridge_id, occurred_at,
                    row_number() OVER (PARTITION BY bridge_id, json_extract(event,'$.actor.id')
                                       ORDER BY occurred_at DESC, rowid DESC) AS n
                FROM events WHERE deleted = 0 AND json_extract(event,'$.actor.id') IS NOT NULL
                  AND (?1 IS NULL OR bridge_id = ?1)
                  AND (?2 IS NULL OR occurred_at >= ?2) AND (?3 IS NULL OR occurred_at < ?3))
             SELECT id,bridge_id,occurred_at FROM ranked WHERE n=1 ORDER BY occurred_at DESC,id DESC",
        )?;
        let mut read = self
            .conn
            .prepare_cached("SELECT json_extract(event,'$.actor') FROM events WHERE rowid = ?1")?;
        let mut rows = stmt.query(self.filters())?;
        while !page.more
            && let Some(row) = rows.next()?
        {
            let id: i64 = row.get(0)?;
            let json: String = read.query_row([id], |row| row.get(0))?;
            let mut actor: Actor =
                serde_json::from_str(&json).map_err(|e| StoreError::decode("actor", e))?;
            let mut matched = self.terms.start();
            matched.actor(&actor);
            let Some(matched) = matched.finish() else {
                continue;
            };
            let at: i64 = row.get(2)?;
            let bridge = BridgeId::try_from(row.get::<_, String>(1)?)
                .map_err(|e| StoreError::decode("bridge id", e))?;
            if !page.take((at, id, &bridge, &actor.id))? {
                continue;
            }
            cut_text(&mut actor.name, MAX_LABEL_CHARS);
            actor.name.shrink_to_fit();
            if let Some(display) = &mut actor.display_name {
                cut_text(display, MAX_LABEL_CHARS);
                display.shrink_to_fit();
            }
            hits.people.push(PersonHit {
                bridge,
                actor,
                last_seen: from_ns(at),
                matched,
            });
        }
        Ok(())
    }
}
