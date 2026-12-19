//! The agents' half of the store (M6): their sessions and runs, their transcripts, what they
//! ask of you and the rules you made, the governor's ledger, what each run fetched, triage's
//! records and the intake's cursor. All of it is here so a restart loses nothing but the
//! processes (I5).
//!
//! Core doesn't depend on crates/agents: it keeps proto's types (a session's state, its
//! entries) and rows of its own, and the host's record beside them as JSON it never reads. The
//! daemon maps between them.
//!
//! **Agent text is data (I4).** Entries, a state's summary and the host's JSON are stored as
//! given and read back as given; nothing here parses agent text.
//!
//! Each method is one transaction, IMMEDIATE when it writes.

pub(super) mod asks;
pub(super) mod assistant;
pub(super) mod coder;
pub(super) mod commitments;
mod entries;
pub(super) mod fetched;
pub(super) mod incident;
mod investigate;
mod ledger;
pub(super) mod review;
mod runs;
mod sessions;
mod settings;
pub(super) mod triage;

#[cfg(test)]
mod tests;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::asks::AskState;
use armageddon_proto::local_api::ids::SessionId;
use rusqlite::{Connection, OptionalExtension};

use super::StoreError;
use super::time::to_ns;

pub use asks::{AskChanges, AskSaved, MAX_ASK_KEY_BYTES, MAX_RULE_BYTES, NewAsk};
pub use assistant::{
    AssistantFinish, AssistantFinished, AssistantInput, AssistantOutcome, AssistantPending,
    AssistantPreview, AssistantSubmit,
};
pub use coder::{
    AcquireId, CoderAcquired, CoderClaim, CoderClaimed, CoderConsent, CoderDraft, CoderEditor,
    CoderFacts, CoderFix, CoderKept, CoderKey, CoderMade, CoderObserved, CoderOutcome, CoderPhase,
    CoderProposed, CoderPushJob, CoderRead, CoderSettled, CoderSnapshot, CoderStep, SettleDone,
};
pub use entries::MAX_ENTRIES;
pub use fetched::{FETCH_AGAIN, Fetched, MAX_FETCHED, MAX_FETCHED_BYTES, MAX_REF_BYTES, Missing};
pub use ledger::{LedgerCharge, LedgerEntry, LedgerReservation, MAX_LEDGER_SESSION_BYTES};
pub use runs::{Interrupted, RunEnded, RunOf, RunOutcome};
pub(crate) use sessions::role_of;
pub use sessions::{
    MAX_HOST_BYTES, MAX_THREAD_BYTES, MayPropose, Saved, SessionRecord, StoredSession,
};
pub use triage::{
    IntakeEvent, MAX_INTAKE_BATCH, MAX_INTAKE_BYTES, NewEventDecision, StoredTriage,
    TRIAGE_KEPT_NS, TriageWrite,
};

/// Why an agents' call did nothing. Each maps to one answer of the local API.
#[derive(Debug, thiserror::Error)]
pub enum AgentsError {
    /// `not_found`: no such session, entry or run.
    #[error("no such {0}")]
    NotFound(&'static str),
    /// `conflict`: another drafter has this thread: one not ended, or a Done one whose card
    /// is still open ([`Store::drafter_of`](crate::store::Store::drafter_of)).
    #[error("{current} drafts in this thread")]
    DrafterBusy { current: SessionId },
    /// `conflict`: the ask no longer waits; `state` says how it ended and when, for the
    /// daemon to word ("the ask was answered at 11:24").
    #[error("the ask no longer waits")]
    AskEnded { state: AskState },
    /// `conflict`: the call doesn't fit where the session is.
    #[error("{0}")]
    Conflict(String),
    /// `invalid_params` at `path`.
    #[error("{path}: {message}")]
    Invalid { path: &'static str, message: String },
    /// The database failed; nothing was written.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<rusqlite::Error> for AgentsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

fn invalid(path: &'static str, message: impl Into<String>) -> AgentsError {
    AgentsError::Invalid {
        path,
        message: message.into(),
    }
}

fn conflict(message: impl Into<String>) -> AgentsError {
    AgentsError::Conflict(message.into())
}

fn ns(at: Timestamp) -> Result<i64, StoreError> {
    to_ns(at).ok_or(StoreError::Clock(at))
}

fn u64_col(value: u64, path: &'static str) -> Result<i64, AgentsError> {
    i64::try_from(value).map_err(|_| invalid(path, "too large to keep"))
}

fn from_col(value: i64, what: &'static str) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|e| StoreError::decode(what, e))
}

/// A session's seq, by its id.
fn session_seq(conn: &Connection, id: &SessionId) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT seq FROM agent_sessions WHERE id = ?1")?
        .query_row([id.as_str()], |row| row.get(0))
        .optional()?)
}

pub(super) fn known_session(conn: &Connection, id: &SessionId) -> Result<i64, AgentsError> {
    session_seq(conn, id)?.ok_or(AgentsError::NotFound("session"))
}
