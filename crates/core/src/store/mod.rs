//! The daemon's memory: one SQLite database holding what bridges sent (SPEC §8.2, §8.3, §10,
//! §11), with ingest, coverage and search as plain functions over it.
//!
//! [`Store`] owns one connection, and every write takes `&mut self`, so there is exactly one
//! writer. Readers on other connections may come later (WAL lets them read while it writes).
//! Nothing here knows about HTTP or tasks; the time is always passed in, from the daemon's one
//! clock ([`crate::clock`]).
//!
//! What a bridge sends can't break the store: a bad item is rejected alone, by its index, and
//! the rest of its batch goes in. A failure of the database itself fails the whole call, and
//! its transaction leaves nothing behind.

mod bridges;
mod events;
mod proposals;
mod report;
mod requests;
mod scans;
mod schema;
mod search;
pub(crate) mod time;

use std::path::Path;
use std::time::Duration;

use armageddon_proto::Timestamp;
use rusqlite::{Connection, TransactionBehavior};

pub use bridges::{CommandSpec, EnvValue, EnvVar, Mode, Registration};
pub use events::{Revision, StoredEvent};
pub use proposals::{Approved, CallError, PayloadCheck, WATCH_GRACE, WATCH_LIFE};
pub use report::ScopeNow;
pub use requests::{NewRequest, Recorded, RequestState, ResultCheck, StoredOutcome, StoredRequest};
pub use scans::{Coverage, ScansReceipt, StoredHello};
pub use search::{DEFAULT_LIMIT, MAX_LIMIT, SearchQuery};

/// How long a write waits for another connection's lock before it fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The file was written by a newer Armageddon; this build won't guess at its schema.
    #[error(
        "the database is from a newer Armageddon (schema version {found}; this build knows up to {known})"
    )]
    TooNew { found: i64, known: i64 },
    /// A stored value didn't read back: the file was changed by something else.
    #[error("a stored {what} doesn't read back: {message}")]
    Decode { what: &'static str, message: String },
    /// `now` is outside what the store can hold (1677 to 2262).
    #[error("the clock reads {0}, which the store can't hold")]
    Clock(Timestamp),
}

impl StoreError {
    fn decode(what: &'static str, error: impl std::fmt::Display) -> Self {
        Self::Decode {
            what,
            message: error.to_string(),
        }
    }
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens the database at `path`, creating it if needed, and brings its schema up to date.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Self::init(Connection::open(path)?)
    }

    /// A database in memory, gone when dropped.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StoreError> {
        // An in-memory database answers `memory`: it has no file to keep a log beside.
        let _mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        migrate(&mut conn)?;
        Ok(Self { conn })
    }

    /// The schema version of the open database.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    /// The version this build writes.
    pub fn known_version() -> i64 {
        i64::try_from(schema::MIGRATIONS.len()).unwrap_or(i64::MAX)
    }

    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }
}

/// Runs the steps the database hasn't had, in one transaction, or refuses a newer database.
fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let known = Store::known_version();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::TooNew { found, known });
    }
    for (done, step) in (1i64..)
        .zip(schema::MIGRATIONS)
        .skip_while(|(n, _)| *n <= found)
    {
        tx.execute_batch(step)?;
        tx.pragma_update(None, "user_version", done)?;
    }
    tx.commit()?;
    Ok(())
}

/// `now` in the store's nanoseconds.
fn now_ns(now: jiff::Timestamp) -> Result<i64, StoreError> {
    let now = Timestamp::from(now);
    time::to_ns(now).ok_or(StoreError::Clock(now))
}

#[cfg(test)]
mod tests;
