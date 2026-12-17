//! A session's transcript: entries numbered from 1, each appended or replaced by its `n`, the
//! oldest dropped past [`MAX_ENTRIES`].

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::AgentSession;
use armageddon_proto::local_api::agents::transcript::{
    Entry, EntryWhat, GetTranscript, SESSION_ENTRIES, TranscriptPage,
};
use armageddon_proto::local_api::ids::{Cursor, SessionId};
use armageddon_proto::local_api::proposals::page_limit;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AgentsError, from_col, invalid, known_session, ns};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The entries a session keeps: past them, the oldest go. The app sees the oldest kept `n`
/// above 1 and says the ones before it are no longer kept.
pub const MAX_ENTRIES: u64 = 20_000;

pub(super) const NEWEST: &str = "SELECT n, at, entry FROM agent_entries
     WHERE session_seq = ?1 AND n < ?2 ORDER BY n DESC LIMIT ?3";

fn json(what: &EntryWhat) -> Result<String, StoreError> {
    serde_json::to_string(what).map_err(|e| StoreError::decode("an entry", e))
}

/// `what` within proto's bounds.
fn fit(at: Timestamp, what: &EntryWhat) -> EntryWhat {
    let mut entry = Entry {
        n: 1,
        at,
        what: what.clone(),
    };
    entry.fit();
    entry.what
}

/// Entries of the session `seq` below `before`, newest first: at most `limit`, and whether
/// more come after them.
fn newest(
    conn: &Connection,
    seq: i64,
    before: i64,
    limit: u32,
) -> Result<(Vec<Entry>, bool), StoreError> {
    let mut stmt = conn.prepare_cached(NEWEST)?;
    let mut rows = stmt.query(params![seq, before, i64::from(limit) + 1])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        if out.len() == usize::try_from(limit).unwrap_or(usize::MAX) {
            return Ok((out, true));
        }
        let what: String = row.get(2)?;
        out.push(Entry {
            n: from_col(row.get(0)?, "an entry's n")?,
            at: from_ns(row.get(1)?),
            what: serde_json::from_str(&what).map_err(|e| StoreError::decode("an entry", e))?,
        });
    }
    Ok((out, false))
}

/// The cursor after the `kept`th entry, when more come after it.
fn next(entries: &[Entry], more: bool) -> Result<Option<Cursor>, StoreError> {
    match entries.last() {
        Some(last) if more => Cursor::try_from(last.n.to_string().as_str())
            .map(Some)
            .map_err(|e| StoreError::decode("cursor", e)),
        _ => Ok(None),
    }
}

impl Store {
    /// Adds an entry to `session`'s transcript, within proto's bounds; answers its `n`. `at`
    /// is when it began. Past [`MAX_ENTRIES`] kept, the oldest is dropped.
    pub fn append_entry(
        &mut self,
        session: &SessionId,
        at: Timestamp,
        what: &EntryWhat,
    ) -> Result<u64, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = known_session(&tx, session)?;
        super::assistant::ordinary(&tx, seq)?;
        let n = append_in(&tx, seq, at, what)?;
        tx.commit()?;
        Ok(n)
    }

    /// Replaces entry `n` of `session` (words as they grow, a tool row getting its outcome),
    /// keeping when it began; answers it as stored. `not_found` for an `n` not kept.
    pub fn replace_entry(
        &mut self,
        session: &SessionId,
        n: u64,
        what: &EntryWhat,
    ) -> Result<Entry, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = known_session(&tx, session)?;
        super::assistant::ordinary(&tx, seq)?;
        let entry = replace_in(&tx, seq, n, what)?;
        tx.commit()?;
        Ok(entry)
    }

    /// `agents.transcript`: entries before `before`, newest first. `not_found` for an
    /// unknown session; `invalid_params` at `before` for a cursor this store didn't give.
    pub fn transcript(&self, params: &GetTranscript) -> Result<TranscriptPage, AgentsError> {
        let seq = known_session(&self.conn, &params.session)?;
        let before = match &params.before {
            None => i64::MAX,
            Some(c) => {
                let last: i64 = self
                    .conn
                    .prepare_cached("SELECT entries_n FROM agent_sessions WHERE seq = ?1")?
                    .query_row([seq], |row| row.get(0))?;
                c.as_str()
                    .parse::<i64>()
                    .ok()
                    .filter(|n| (1..=last).contains(n))
                    .ok_or_else(|| invalid("before", "not a cursor this daemon gave"))?
            }
        };
        let (entries, more) = newest(&self.conn, seq, before, page_limit(params.limit))?;
        let mut page = TranscriptPage {
            entries,
            next: None,
        };
        let shed = page.fit();
        page.next = next(&page.entries, more || shed > 0)?;
        Ok(page)
    }

    /// `agents.get`: a session's head and its newest entries; `None` for an unknown one.
    pub fn agent_session(&self, id: &SessionId) -> Result<Option<AgentSession>, StoreError> {
        let Some(head) = self.session_brief(id)? else {
            return Ok(None);
        };
        let seq =
            super::session_seq(&self.conn, id)?.ok_or(StoreError::decode("a session", "gone"))?;
        let (entries, more) = newest(&self.conn, seq, i64::MAX, SESSION_ENTRIES)?;
        let mut session = AgentSession {
            head,
            entries,
            next: None,
        };
        let shed = session.fit();
        session.next = next(&session.entries, more || shed > 0)?;
        Ok(Some(session))
    }
}

pub(super) fn append_in(
    tx: &rusqlite::Transaction,
    seq: i64,
    at: Timestamp,
    what: &EntryWhat,
) -> Result<u64, AgentsError> {
    let entry = json(&fit(at, what))?;
    let (last, dropped): (i64, i64) = tx
        .prepare_cached("SELECT entries_n, entries_dropped FROM agent_sessions WHERE seq = ?1")?
        .query_row([seq], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let n = last
        .checked_add(1)
        .ok_or_else(|| super::conflict("transcript exhausted"))?;
    tx.prepare_cached(
        "INSERT INTO agent_entries (session_seq, n, at, entry) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![seq, n, ns(at)?, entry])?;
    let max = i64::try_from(MAX_ENTRIES).unwrap_or(i64::MAX);
    let dropped = if n - dropped > max {
        tx.prepare_cached("DELETE FROM agent_entries WHERE session_seq = ?1 AND n = ?2")?
            .execute(params![seq, dropped + 1])?;
        dropped + 1
    } else {
        dropped
    };
    tx.prepare_cached(
        "UPDATE agent_sessions SET entries_n = ?2, entries_dropped = ?3 WHERE seq = ?1",
    )?
    .execute(params![seq, n, dropped])?;
    Ok(from_col(n, "an entry's n")?)
}

pub(super) fn replace_in(
    tx: &rusqlite::Transaction,
    seq: i64,
    n: u64,
    what: &EntryWhat,
) -> Result<Entry, AgentsError> {
    let key = i64::try_from(n).map_err(|_| AgentsError::NotFound("entry"))?;
    let at: i64 = tx
        .prepare_cached("SELECT at FROM agent_entries WHERE session_seq = ?1 AND n = ?2")?
        .query_row(params![seq, key], |row| row.get(0))
        .optional()?
        .ok_or(AgentsError::NotFound("entry"))?;
    let what = fit(from_ns(at), what);
    tx.prepare_cached("UPDATE agent_entries SET entry = ?3 WHERE session_seq = ?1 AND n = ?2")?
        .execute(params![seq, key, json(&what)?])?;
    Ok(Entry {
        n,
        at: from_ns(at),
        what,
    })
}
