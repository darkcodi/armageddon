//! The host's asks and questions over the MemoryStore ([`asks_suite`]).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod asks_suite;
mod common;

mod store_under_test {
    use armageddon_agents::host::memory::{MemoryStore, Watched};

    pub type TestStore = Watched<MemoryStore>;
}
