//! The daemon's half of the agent host (M6-host-wire): the host's traits over core's store, the
//! bridges and the local API. This first part holds the stores: [`CoreStore`] (the host's
//! sessions, runs, transcript and asks, and the intake's cursor) and [`CoreLedger`] (the
//! governor's).

mod errors;
mod ledger;
mod record;
mod store;

pub use ledger::CoreLedger;
pub use record::{from_core, thread_key, to_core};
pub use store::CoreStore;

#[cfg(test)]
mod tests;
