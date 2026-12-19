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
mod attention;
mod bridges;
mod briefings;
mod coder_projects;
mod events;
mod fixes;
mod incident_settings;
mod lapses;
mod pins;
mod proposals;
mod report;
mod requests;
mod review_projects;
mod rules;
mod scans;
mod schema;
mod search;
pub(crate) mod time;

use std::path::Path;
use std::time::Duration;

use armageddon_proto::Timestamp;
use rusqlite::{Connection, TransactionBehavior};

pub use agents::commitments::{
    CommitmentBatch, CommitmentClaim, CommitmentInput, CommitmentPage, CommitmentPick,
    MAX_COMMITMENT_BATCH, WorkQueued,
};
pub use agents::incident::session::finish::*;
pub use agents::incident::session::request::resume::{IncidentResume, IncidentResumePlan};
pub use agents::incident::session::request::{
    IncidentConsent, IncidentGrant, IncidentReceipt, IncidentResolution,
};
pub use agents::incident::session::{
    IncidentClaim, IncidentClaimed, IncidentClosed, IncidentEnd, IncidentObservation,
    IncidentPending, IncidentPlan, IncidentStarted,
};
pub use agents::incident::{IncidentEvidence, IncidentKey, IncidentPage, IncidentSearch};
pub use agents::review::session::finish::{ReviewBatch, ReviewCard, ReviewFinished, ReviewResult};
pub use agents::review::session::{
    ReviewClaim, ReviewClaimed, ReviewClosed, ReviewEnd, ReviewJob, ReviewKey, ReviewPending,
    ReviewPhase, ReviewSnapshot,
};
pub use agents::review::{ReviewEvidence, ReviewId, ReviewRead, ReviewStep};
pub use agents::{
    AcquireId, AgentsError, AskChanges, AskSaved, AssistantFinish, AssistantFinished,
    AssistantInput, AssistantOutcome, AssistantPending, AssistantPreview, AssistantSubmit,
    CoderAcquired, CoderClaim, CoderClaimed, CoderConsent, CoderDraft, CoderEditor, CoderFacts,
    CoderFix, CoderKept, CoderKey, CoderMade, CoderObserved, CoderOutcome, CoderPhase,
    CoderProposed, CoderPushJob, CoderRead, CoderSettled, CoderSnapshot, CoderStep, FETCH_AGAIN,
    Fetched, IntakeEvent, Interrupted, LedgerCharge, LedgerEntry, LedgerReservation,
    MAX_ASK_KEY_BYTES, MAX_ENTRIES, MAX_FETCHED, MAX_FETCHED_BYTES, MAX_HOST_BYTES,
    MAX_INTAKE_BATCH, MAX_INTAKE_BYTES, MAX_LEDGER_SESSION_BYTES, MAX_REF_BYTES, MAX_RULE_BYTES,
    MAX_THREAD_BYTES, MayPropose, Missing, NewAsk, NewEventDecision, RunEnded, RunOf, RunOutcome,
    Saved, SessionRecord, SettleDone, StoredSession, StoredTriage, TRIAGE_KEPT_NS, TriageWrite,
};
pub use attention::NoticeAttention;
pub use bridges::keyring::{
    KeyringApplied, KeyringBasis, KeyringChange, KeyringStage, RetiredKeyring, keyring_user,
};
pub use bridges::{CommandSpec, EnvValue, EnvVar, Mode, Registration};
pub use events::{EventsReceipt, Revision, StoredEvent};
pub use fixes::{FixId, FixLink, FixStep};
pub use lapses::{BridgeLag, FLAP_NS};
pub use pins::{
    AGENT_ROOM, BuiltinKind, BuiltinPin, MyMrsSource, OwedPress, PendingPress, PinPress, PinSet,
    PinTold, TodaysPromise,
};
pub use proposals::{
    AgentProposed, Approved, AskContext, CallError, MAX_ASK_CONTEXT_BYTES, PayloadCheck, PushDraft,
    RecheckBasis, RecheckReply, WATCH_GRACE, WATCH_LIFE,
};
pub use report::ScopeNow;
pub use requests::{
    AgentAnswer, AgentRequestStart, NewRequest, Recorded, RequestChanges, RequestState,
    ResultCheck, StoredOutcome, StoredRequest,
};
pub use rules::DrafterGuidance;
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
    fix_intake_enabled: bool,
    incident_intake_enabled: bool,
    /// The Coder's intake: a failed pipeline is acquired only while its worker will run.
    coder_intake_enabled: bool,
    incident_writer: Option<[u8; 16]>,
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
        Ok(Self {
            conn,
            fix_intake_enabled: false,
            incident_intake_enabled: false,
            coder_intake_enabled: false,
            incident_writer: None,
            zone: None,
        })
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
    let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::TooNew { found, known });
    }
    let rebuilds = schema::REBUILDS.iter().any(|v| *v > found && *v <= known);
    if rebuilds {
        conn.pragma_update(None, "foreign_keys", false)?;
    }
    let done = run_steps(conn, rebuilds, known);
    if rebuilds {
        conn.pragma_update(None, "foreign_keys", true)?;
    }
    done
}

fn run_steps(conn: &mut Connection, check: bool, known: i64) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Read again inside the transaction: another process may have migrated meanwhile.
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::TooNew { found, known });
    }
    for (done, step) in (1..=known)
        .zip(schema::MIGRATIONS)
        .skip_while(|(n, _)| *n <= found)
    {
        tx.execute_batch(step)?;
        if done == 20 {
            proposals::upgrade_targets(&tx)?;
        } else if done == 21 {
            proposals::upgrade_countdowns(&tx)?;
        } else if done == 25 && (1..24).contains(&found) {
            proposals::review_legacy_approvals(&tx)?;
        } else if done == 30 {
            proposals::upgrade_heads(&tx)?;
        } else if done == 35 {
            proposals::upgrade_review_posts(&tx)?;
        }
        tx.pragma_update(None, "user_version", done)?;
    }
    if check {
        let broken: i64 =
            tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if broken != 0 {
            return Err(StoreError::decode(
                "schema",
                format!("{broken} rows refer to nothing after the migration"),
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
