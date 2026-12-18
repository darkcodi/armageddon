//! The host's asks and questions, kept by its sessions' tasks in the store under test: the
//! same cases over the MemoryStore (`tests/asks.rs`) and over core's store (the daemon's
//! `tests/agents_asks.rs`), so the two can't drift. The including crate names the store as
//! `crate::store_under_test::TestStore`, a [`Watched`] store with `Default`.
//!
//! [`Watched`]: armageddon_agents::host::memory::Watched

pub mod world;

mod host_asks;
mod host_live;
mod host_pins;
mod host_questions;
mod store_asks;
