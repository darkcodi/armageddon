//! Local sectioned search (query) and event-only full-text search.
//!
//! Full-text search over events: their title, text, subject's title, actor's names and
//! location's label.
//!
//! What a person types is never an FTS5 query. Each word becomes a quoted string, and the words
//! must all match, so `"`, `*`, `NEAR(`, `OR` and the like are plain words or nothing, and can
//! neither fail nor widen a search.

mod highlight;
mod matching;
mod pages;
mod query;
mod references;
#[cfg(test)]
mod tests;

pub use query::SearchReader;

use armageddon_proto::{BridgeId, EventKind, ScopeId, Timestamp};
use rusqlite::params;

use super::events::{EVENT_COLUMNS, StoredEvent, read_event};
use super::time::to_ns;
use super::{Store, StoreError};

/// How many events a search returns unless asked for another number.
pub const DEFAULT_LIMIT: usize = 50;
/// The most a search returns.
pub const MAX_LIMIT: usize = 1000;

/// A search: words, and filters on the events they're found in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    /// What the person typed.
    pub text: String,
    pub bridge: Option<BridgeId>,
    pub scope: Option<ScopeId>,
    pub kind: Option<EventKind>,
    /// Events that occurred at or after this.
    pub from: Option<Timestamp>,
    /// Events that occurred before this.
    pub to: Option<Timestamp>,
    /// Deleted events are left out unless this is set.
    pub include_deleted: bool,
    /// At most [`MAX_LIMIT`].
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            bridge: None,
            scope: None,
            kind: None,
            from: None,
            to: None,
            include_deleted: false,
            limit: DEFAULT_LIMIT,
        }
    }
}

/// The FTS5 query for what a person typed: each word with a letter or digit in it, quoted, all
/// required. `None` when no word is left.
pub(crate) fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == '\0')
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// A bound for `occurred_at`, saturating at the ends of what the store holds.
fn bound(at: Option<Timestamp>) -> Option<i64> {
    at.map(|at| {
        to_ns(at).unwrap_or(if at.as_jiff() < jiff::Timestamp::UNIX_EPOCH {
            i64::MIN
        } else {
            i64::MAX
        })
    })
}

impl Store {
    /// The events matching `query`, newest first by `occurred_at`.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<StoredEvent>, StoreError> {
        self.find(query, query.limit.min(MAX_LIMIT))
    }

    /// [`Store::search`] for the local API: with no words at all, every event the filters
    /// allow, and whether more match than `query.limit`.
    pub fn search_page(&self, query: &SearchQuery) -> Result<(Vec<StoredEvent>, bool), StoreError> {
        let limit = query.limit.min(MAX_LIMIT);
        let mut found = if query.text.trim().is_empty() {
            self.newest(query, limit + 1)?
        } else {
            self.find(query, limit + 1)?
        };
        let more = found.len() > limit;
        found.truncate(limit);
        Ok((found, more))
    }

    /// The newest events the filters allow, with no words.
    fn newest(&self, query: &SearchQuery, limit: usize) -> Result<Vec<StoredEvent>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(0);
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS}
             FROM events e
             WHERE (?1 IS NULL OR e.bridge_id = ?1)
               AND (?2 IS NULL OR e.scope = ?2)
               AND (?3 IS NULL OR e.kind = ?3)
               AND (?4 IS NULL OR e.occurred_at >= ?4)
               AND (?5 IS NULL OR e.occurred_at < ?5)
               AND (?6 OR e.deleted = 0)
             ORDER BY e.occurred_at DESC, e.rowid DESC
             LIMIT ?7"
        ))?;
        let mut rows = stmt.query(params![
            query.bridge.as_ref().map(|b| b.as_str()),
            query.scope.as_ref().map(|s| s.as_str()),
            query.kind.as_ref().map(|k| k.as_str()),
            bound(query.from),
            bound(query.to),
            query.include_deleted,
            limit,
        ])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(read_event(row)?);
        }
        Ok(found)
    }

    fn find(&self, query: &SearchQuery, limit: usize) -> Result<Vec<StoredEvent>, StoreError> {
        let Some(fts) = fts_query(&query.text) else {
            return Ok(Vec::new());
        };
        let limit = i64::try_from(limit).unwrap_or(0);
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS}
             FROM events_fts f JOIN events e ON e.rowid = f.rowid
             WHERE events_fts MATCH ?1
               AND (?2 IS NULL OR e.bridge_id = ?2)
               AND (?3 IS NULL OR e.scope = ?3)
               AND (?4 IS NULL OR e.kind = ?4)
               AND (?5 IS NULL OR e.occurred_at >= ?5)
               AND (?6 IS NULL OR e.occurred_at < ?6)
               AND (?7 OR e.deleted = 0)
             ORDER BY e.occurred_at DESC, e.rowid DESC
             LIMIT ?8"
        ))?;
        let mut rows = stmt.query(params![
            fts,
            query.bridge.as_ref().map(|b| b.as_str()),
            query.scope.as_ref().map(|s| s.as_str()),
            query.kind.as_ref().map(|k| k.as_str()),
            bound(query.from),
            bound(query.to),
            query.include_deleted,
            limit,
        ])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(read_event(row)?);
        }
        Ok(found)
    }
}
