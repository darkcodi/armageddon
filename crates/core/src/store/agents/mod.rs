//! The agents' half of the store: Categorizer intake & workstream proposals, Lead and Subagent
//! sessions and runs, transcripts, asks and permission rules, and the governor's ledger (I5).
//!
//! **Agent text is data (I4).** Entries, a state's summary and the host's JSON are stored as
//! given and read back as given; nothing here parses agent text.
//!
//! Each method is one transaction, IMMEDIATE when it writes.

pub(super) mod asks;
pub(super) mod categorizer;
mod entries;
pub(super) mod fetched;
mod ledger;
mod runs;
mod sessions;
mod settings;
pub(in crate::store) mod tool_settings;

#[cfg(test)]
mod tests;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::asks::AskState;
use armageddon_proto::local_api::ids::SessionId;
use rusqlite::{Connection, OptionalExtension};

use super::StoreError;
use super::time::to_ns;

pub use asks::{AskChanges, AskSaved, MAX_ASK_KEY_BYTES, MAX_RULE_BYTES, NewAsk};
pub use categorizer::{
    CategorizationBatch, CategorizeAction, CategorizeItem, CategorizerBatchResult, FastLinkBatch,
    FastLinkRuleKind, FastLinkRuleRecord, FastLinkRuleTargetInput, FastLinkTarget, IntakeEvent,
    MAX_ACTIVE_FAST_LINK_RULES, MAX_INTAKE_BATCH, MAX_INTAKE_BYTES, NewWorkstreamProposal,
    SUBJECT_RULE_TTL_SECS, TEMPLATE_RULE_TTL_SECS, UpsertFastLinkRule,
};
pub use entries::MAX_ENTRIES;
pub use fetched::{FETCH_AGAIN, Fetched, MAX_FETCHED, MAX_FETCHED_BYTES, MAX_REF_BYTES, Missing};
pub use ledger::{LedgerCharge, LedgerEntry, LedgerReservation, MAX_LEDGER_SESSION_BYTES};
pub use runs::{Interrupted, RunEnded, RunOf, RunOutcome};
pub(crate) use sessions::kind_of;
pub use sessions::{MAX_HOST_BYTES, MayPropose, Saved, SessionRecord, StoredSession};

/// Why an agents' call did nothing. Each maps to one answer of the local API.
#[derive(Debug, thiserror::Error)]
pub enum AgentsError {
    /// `not_found`: no such session, entry, run or workstream.
    #[error("no such {0}")]
    NotFound(&'static str),
    /// `conflict`: the ask no longer waits; `state` says how it ended and when.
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
