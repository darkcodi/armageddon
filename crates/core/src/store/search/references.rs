//! A workstream link has no bridge of its own. Attribute it only where
//! the exact ref occurs in a live event or a checked stored object.

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::bounds::{MAX_LABEL_CHARS, MAX_LINK_BYTES, cut_text};
use armageddon_proto::local_api::search::{RefHit, SearchHits};
use armageddon_proto::{BridgeId, Link, Ref};
use rusqlite::{Connection, params};

use super::{pages::Page, query::Search};
use crate::store::{StoreError, proposals};

// Keep bodies out of the sort. For a given ref prefer an object, then
// a subject, then a mention (never the mentioning message's URL).
// Read refs from the current event: event_refs retains older revisions.
// For retained copies the observation is when the store kept the copy.
pub(super) const SOURCES: &str = "
    sources(bridge,ref,at,source,id,slot) AS (
      SELECT bridge_id,subject,occurred_at,'subject',rowid,0 FROM events WHERE deleted=0
      UNION ALL
      SELECT e.bridge_id,j.value,e.occurred_at,'mention',e.rowid,0
        FROM events e,json_each(e.event,'$.refs') j WHERE e.deleted=0 AND j.type='text'
      UNION ALL
      SELECT bridge_id,json_extract(result,'$.ref'),finished_at,'request',rowid,0 FROM requests
        WHERE kind='object' AND state='completed' AND result_valid=1
      UNION ALL
      SELECT json_extract(j.value,'$.bridge'),json_extract(j.value,'$.object.ref'),
             r.created_at,'revision',r.rowid,j.key
        FROM revisions r,json_each(r.context,'$.objects') j
      UNION ALL
      SELECT json_extract(object,'$.bridge'),ref,at,'fetched',seq,0 FROM agent_fetched
        WHERE kind='object' AND dropped=0 AND json_valid(object)
          AND ref=json_extract(object,'$.object.ref')
    )";

pub(super) fn collect(
    search: &Search<'_>,
    page: &mut Page<'_>,
    hits: &mut SearchHits,
) -> Result<(), StoreError> {
    let mut stmt = search.conn.prepare_cached(&format!(
        "WITH {SOURCES}, linked AS (
           SELECT ref, w.id AS ws, row_number() OVER (
             PARTITION BY ref ORDER BY w.updated_at DESC,w.id) AS n
           FROM workstream_links l JOIN workstreams w ON w.id=l.workstream_id)
         SELECT s.bridge,s.ref,l.ws,s.source,s.id,s.slot
         FROM sources s LEFT JOIN linked l ON s.ref=l.ref AND l.n=1
         WHERE s.ref IS NOT NULL AND s.bridge IS NOT NULL
           AND (?1 IS NULL OR s.bridge=?1)
           AND (?2 IS NULL OR s.at>=?2) AND (?3 IS NULL OR s.at<?3)
         ORDER BY l.ws IS NULL,s.bridge,s.ref,
           CASE source WHEN 'mention' THEN 2 WHEN 'subject' THEN 1 ELSE 0 END,
           s.at DESC,s.source,s.id DESC,s.slot"
    ))?;
    let mut rows = stmt.query(search.filters())?;
    let mut previous = None;
    while !page.more
        && let Some(row) = rows.next()?
    {
        let key = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
        if previous.as_ref() == Some(&key) {
            continue;
        }
        previous = Some(key.clone());
        let (bridge, name) = key;
        let mut matched = search.terms.start();
        matched.reference(&name);
        let Some(matched) = matched.finish() else {
            continue;
        };
        let ws: Option<String> = row.get(2)?;
        if !page.take((ws.is_some(), &bridge, &name))? {
            continue;
        }
        let ws = ws
            .map(WorkstreamId::try_from)
            .transpose()
            .map_err(|e| StoreError::decode("workstream id", e))?;
        let workstream = proposals::workstream_title(search.conn, ws.as_ref())?;
        let bridge = BridgeId::try_from(bridge).map_err(|e| StoreError::decode("bridge id", e))?;
        let r#ref = Ref::try_from(name).map_err(|e| StoreError::decode("ref", e))?;
        let (title, link) = details(
            search.conn,
            &row.get::<_, String>(3)?,
            row.get(4)?,
            row.get(5)?,
        )?;
        hits.refs.push(RefHit {
            r#ref,
            bridge,
            title,
            link,
            workstream,
            matched,
        });
    }
    Ok(())
}

fn details(
    conn: &Connection,
    source: &str,
    id: i64,
    slot: i64,
) -> Result<(Option<String>, Option<Link>), StoreError> {
    let sql = match source {
        "mention" => return Ok((None, None)),
        "subject" => {
            "SELECT coalesce(json_extract(event,'$.subject_title'),json_extract(event,'$.title')),
                    json_extract(event,'$.url') FROM events WHERE rowid=?1"
        }
        "request" => {
            "SELECT json_extract(result,'$.title'),json_extract(result,'$.url') FROM requests WHERE rowid=?1"
        }
        "fetched" => {
            "SELECT json_extract(object,'$.object.title'),json_extract(object,'$.object.url')
                    FROM agent_fetched WHERE seq=?1"
        }
        "revision" => {
            "SELECT json_extract(context,?2||'.title'),json_extract(context,?2||'.url')
                     FROM revisions WHERE rowid=?1"
        }
        _ => return Err(StoreError::decode("ref", "unknown source")),
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let read = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ))
    };
    let (mut title, url) = if source == "revision" {
        stmt.query_row(params![id, format!("$.objects[{slot}].object")], read)?
    } else {
        stmt.query_row([id], read)?
    };
    if let Some(title) = &mut title {
        cut_text(title, MAX_LABEL_CHARS);
        title.shrink_to_fit();
    }
    let link = url
        .filter(|s| s.len() <= MAX_LINK_BYTES)
        .map(Link::try_from)
        .transpose()
        .map_err(|e| StoreError::decode("object URL", e))?;
    Ok((title, link))
}
