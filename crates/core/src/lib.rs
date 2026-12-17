//! The domain: SQLite storage, ingest, coverage, correlation, proposals, policy and the
//! executor's state machine. Synchronous and deterministic, with no network code (plan §3.1).

pub mod attention;
pub mod basis;
pub mod bridge_run;
pub mod bridge_state;
pub mod clock;
pub mod coverage;
pub mod effects;
pub mod ids;
pub mod move_on_fix;
pub mod secrets;
pub mod store;
pub mod token;
