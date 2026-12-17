//! Core's errors as the agent host's: [`AgentsError`] onto [`StoreError`] one for one.

use armageddon_agents::governor::LedgerError;
use armageddon_agents::host::StoreError;
use armageddon_core::store::{AgentsError, StoreError as CoreError};

use crate::store::StoreCallError;

/// Core's agents error, as the host's.
pub fn agents(e: AgentsError) -> StoreError {
    match e {
        AgentsError::NotFound(what) => StoreError::NotFound(what),
        AgentsError::DrafterBusy { current } => StoreError::DrafterBusy { current },
        AgentsError::AskEnded { state } => StoreError::AskEnded { state },
        AgentsError::Conflict(why) => StoreError::Conflict(why),
        AgentsError::Invalid { path, message } => StoreError::Invalid(format!("{path}: {message}")),
        AgentsError::Store(e) => core(e),
    }
}

/// A store that couldn't do it: the host's `Failed`.
pub fn core(e: CoreError) -> StoreError {
    StoreError::Failed(e.to_string())
}

/// A job that didn't run to its end: the store closed, or the job panicked.
pub fn call(e: StoreCallError) -> StoreError {
    StoreError::Failed(e.to_string())
}

pub fn ledger(e: StoreError) -> LedgerError {
    LedgerError(e.to_string())
}
