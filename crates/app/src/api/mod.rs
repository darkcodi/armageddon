//! The app's link to the daemon (plan §3.3): one connection and one store for the whole app,
//! which every window reads.
//!
//! - [`conn`]: the socket, its reader and writer threads, and their bounded channels.
//! - [`inbox`]: the Inbox's rows and summary, pushes and answers applied.
//! - [`client`]: what the daemon said, and the rules that keep it true: hello and its
//!   capabilities, snapshots applied by seq, offline keeping the last known state.
//! - [`store`]: the client as a GPUI entity, with the task that connects, pumps and reconnects,
//!   the cache on disk, and Start.
//! - [`cache`]: the last known state on disk. [`start`]: starting the daemon. [`restart`]: the
//!   app's binary, for Restart. [`words`]: the app's words for errors. [`dev`]: debug builds'
//!   overrides. [`fake`]: a fake daemon for tests and pictures.

pub mod cache;
pub mod client;
pub mod conn;
pub mod dev;
pub mod fake;
pub mod inbox;
pub mod restart;
pub mod start;
pub mod store;
pub mod words;

/// One line in the app's log (stderr).
pub(crate) fn log(line: std::fmt::Arguments<'_>) {
    eprintln!("armageddon: {line}");
}
