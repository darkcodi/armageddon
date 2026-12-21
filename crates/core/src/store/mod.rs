//! The daemon's memory: one SQLite database holding what bridges sent (SPEC §8.2, §8.3, §10,
//! §11), with ingest, coverage and search as plain functions over it.
//!
//! [`Store`] owns one connection, and every write takes `&mut self`, so there is exactly one
//! writer. [`SearchReader`] can read a WAL snapshot while it writes.
//! Nothing here knows about HTTP or tasks; the time is always passed in, from the daemon's one
//! clock ([`crate::clock`]).
//!
//! What a bridge sends can't break the store: a bad item is rejected alone, by its index, and
//! the rest of its batch goes in. A failure of the database itself fails the whole call, and
//! its transaction leaves nothing behind.

mod agents;
mod bridges;
mod events;
mod guidelines;
mod open_work;
mod pins;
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
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

pub use agents::{
    AgentsError, AskChanges, AskSaved, CategorizationBatch, CategorizeAction, CategorizeItem,
    CategorizerBatchResult, EventUnlink, FETCH_AGAIN, FastLinkBatch, FastLinkRuleRecord,
    FastLinkRuleTargetInput, FastLinkTarget, Fetched, IntakeEvent, Interrupted, LedgerCharge,
    LedgerEntry, LedgerReservation, MAX_ACTIVE_FAST_LINK_RULES, MAX_ASK_KEY_BYTES, MAX_ENTRIES,
    MAX_FETCHED, MAX_FETCHED_BYTES, MAX_HOST_BYTES, MAX_INTAKE_BATCH, MAX_INTAKE_BYTES,
    MAX_LEDGER_SESSION_BYTES, MAX_REF_BYTES, MAX_RULE_BYTES, MayPropose, Missing, NewAsk,
    NewWorkstreamProposal, RunEnded, RunOf, RunOutcome, Saved, SessionRecord, StoredSession,
    TEMPLATE_RULE_TTL_SECS, UpsertFastLinkRule,
};
pub use bridges::keyring::{
    KeyringApplied, KeyringBasis, KeyringChange, KeyringStage, RetiredKeyring, keyring_user,
};
pub use bridges::{CommandSpec, EnvValue, EnvVar, Mode, Registration};
pub use events::{EventsReceipt, Revision, StoredEvent};
pub use open_work::{OpenProposalSummary, OpenRunSummary, OpenWorkContext, OpenWorkstreamSummary};
pub use pins::{AGENT_ROOM, OwedPress, PendingPress, PinPress, PinSet, PinTold};
pub use proposals::{
    AgentProposed, Approved, CallError, NewProposalPrecondition, PayloadCheck, ProposalExtras,
    PushDraft, WATCH_GRACE, WATCH_LIFE,
};
pub use report::ScopeNow;
pub use requests::{
    AgentAnswer, AgentRequestStart, NewRequest, Recorded, RequestChanges, RequestState,
    ResultCheck, StoredOutcome, StoredRequest,
};
pub use scans::{Coverage, ScansReceipt, StoredHello};
pub use search::{DEFAULT_LIMIT, MAX_LIMIT, SearchQuery, SearchReader};

/// How long a write waits for another connection's lock before it fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Wait for keyring cleanup before reserving another item.
    #[error("too many keyring items awaiting cleanup")]
    KeyringFull,
    /// The file was written by a newer Armageddon; this build won't guess at its schema.
    #[error(
        "the database is from a newer Armageddon (schema version {found}; this build knows up to {known})"
    )]
    TooNew { found: i64, known: i64 },
    /// Existing database has tables from an older/incompatible schema (not ARM3).
    #[error(
        "incompatible database schema (application_id 0x{found:08x}; expected 0x{expected:08x} for Armageddon v0.3.0)"
    )]
    IncompatibleSchema { found: i32, expected: i32 },
    /// A stored value didn't read back: the file was changed by something else.
    #[error("a stored {what} doesn't read back: {message}")]
    Decode { what: &'static str, message: String },
    /// `now` is outside what the store can hold (1677 to 2262).
    #[error("the clock reads {0}, which the store can't hold")]
    Clock(Timestamp),
    /// A new id needed random bytes the system didn't give: a suggestion made at ingest.
    #[error(transparent)]
    Random(#[from] crate::token::RandomError),
    /// Could not secure the database file's permissions.
    #[error("database file: {0}")]
    Io(#[from] std::io::Error),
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
    zone: Option<jiff::tz::TimeZone>,
}

impl Store {
    /// Opens the database at `path`, creating it if needed, and brings its schema up to date.
    /// On Unix, the database file and any `-wal` / `-shm` sidecars are restricted to `0o600`.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        #[cfg(unix)]
        create_private_file(path);
        let store = Self::init(Connection::open(path)?)?;
        #[cfg(unix)]
        restrict_db_files(path)?;
        Ok(store)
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
        migrate(&mut conn, Self::known_version())?;
        Ok(Self { conn, zone: None })
    }

    /// The zone the board's week is counted in, Monday 00:00: the machine's, read at each call
    /// unless [`Store::set_zone`] gave one.
    pub(crate) fn zone(&self) -> jiff::tz::TimeZone {
        self.zone.clone().unwrap_or_else(jiff::tz::TimeZone::system)
    }

    /// Counts the board's week in `zone` instead of the machine's: for tests.
    pub fn set_zone(&mut self, zone: jiff::tz::TimeZone) {
        self.zone = Some(zone);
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

    pub fn first_run_done_at(&self) -> Result<Option<Timestamp>, StoreError> {
        first_run(&self.conn)
    }

    /// Completing first run again returns the original instant, even across a restart.
    pub fn finish_first_run(&mut self, now: jiff::Timestamp) -> Result<Timestamp, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(done) = first_run(&tx)? {
            return Ok(done);
        }
        let at = now_ns(now)?;
        tx.execute(
            "UPDATE app_state SET first_run_done_at = ?1 WHERE singleton = 1",
            rusqlite::params![at],
        )?;
        tx.commit()?;
        Ok(now.into())
    }

    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }
}

/// Runs the steps the database hasn't had, in one transaction, or refuses a newer database.
/// When one of them rebuilds a table ([`schema::REBUILDS`]), the transaction runs with
/// `foreign_keys` off, set before it begins, and commits only if `foreign_key_check` finds
/// nothing; they are on again after, whatever happened.
fn migrate(conn: &mut Connection, known: i64) -> Result<(), StoreError> {
    let app_id: i32 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let has_tables: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view', 'trigger'))",
        [],
        |row| row.get(0),
    )?;
    if has_tables && app_id != schema::APPLICATION_ID {
        return Err(StoreError::IncompatibleSchema {
            found: app_id,
            expected: schema::APPLICATION_ID,
        });
    }
    let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::TooNew { found, known });
    }
    let rebuilds = schema::REBUILDS.iter().any(|&v| v > found && v <= known);
    if rebuilds {
        conn.pragma_update(None, "foreign_keys", false)?;
    }
    let result = run_steps(conn, known, rebuilds);
    if rebuilds {
        let restore = conn.pragma_update(None, "foreign_keys", true);
        result?;
        restore?;
        return Ok(());
    }
    result
}

fn run_steps(conn: &mut Connection, known: i64, rebuilds: bool) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Re-check inside the transaction in case another process initialized concurrently.
    let app_id: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let has_tables: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view', 'trigger'))",
        [],
        |row| row.get(0),
    )?;
    if has_tables && app_id != schema::APPLICATION_ID {
        return Err(StoreError::IncompatibleSchema {
            found: app_id,
            expected: schema::APPLICATION_ID,
        });
    }
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::TooNew { found, known });
    }
    for (done, step) in (1..=known)
        .zip(schema::MIGRATIONS)
        .skip_while(|(n, _)| *n <= found)
    {
        tx.execute_batch(step)?;
        tx.pragma_update(None, "user_version", done)?;
    }
    if found == 0 {
        tx.pragma_update(None, "application_id", schema::APPLICATION_ID)?;
    }
    if rebuilds {
        let broken: Option<(String, i64, String, i64)> = tx
            .prepare("PRAGMA foreign_key_check")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        if let Some((table, rowid, parent, fkid)) = broken {
            return Err(StoreError::decode(
                "foreign key",
                format!("table {table} rowid {rowid} -> {parent} (fk {fkid})"),
            ));
        }
    }
    tx.commit()?;
    Ok(())
}

/// `now` in the store's nanoseconds.
fn now_ns(now: jiff::Timestamp) -> Result<i64, StoreError> {
    let now = Timestamp::from(now);
    time::to_ns(now).ok_or(StoreError::Clock(now))
}

fn first_run(conn: &Connection) -> Result<Option<Timestamp>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT first_run_done_at FROM app_state WHERE singleton = 1",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .map(time::from_ns))
}

#[cfg(unix)]
fn is_memory_path(path: &Path) -> bool {
    path.as_os_str().is_empty() || path == Path::new(":memory:")
}

/// Atomically creates a brand-new database file with mode `0o600` before SQLite opens it,
/// avoiding a brief world-readable creation window. Errors (e.g. `AlreadyExists` or missing
/// parent directory) are ignored here so `Connection::open` keeps its own error handling.
#[cfg(unix)]
fn create_private_file(path: &Path) {
    use std::os::unix::fs::OpenOptionsExt as _;
    if is_memory_path(path) {
        return;
    }
    let _ = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path);
}

/// Restricts the database file and any SQLite WAL/SHM sidecars to `0o600` on Unix.
#[cfg(unix)]
fn restrict_db_files(path: &Path) -> Result<(), StoreError> {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt as _;
    if is_memory_path(path) {
        return Ok(());
    }
    let private = std::fs::Permissions::from_mode(0o600);
    let set = |target: &Path, required: bool| -> Result<(), StoreError> {
        match std::fs::set_permissions(target, private.clone()) {
            Ok(()) => Ok(()),
            Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Io(e)),
        }
    };
    set(path, true)?;
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = OsString::from(path.as_os_str());
        sidecar.push(suffix);
        set(Path::new(&sidecar), false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
