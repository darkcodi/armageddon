//! `armageddond`'s library: the parts the binary is made of, reachable from the
//! integration tests.

pub mod api;
pub mod changes;
pub mod config;
pub mod daemon;
pub mod ingest;
pub mod keyring;
pub mod links;
pub mod log;
pub mod notify;
pub mod registry;
pub mod schema;
pub mod store;
pub mod supervisor;
pub mod timer;
