//! What core asks the daemon to do, as data: core never calls out (plan §5, the seam).
//!
//! M4-core-executor adds the rest of the executor's effects here (asking a bridge about a key,
//! waking at a time).

use armageddon_proto::{BridgeId, IdempotencyKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// `POST /v1/actions` to `bridge` with exactly `body`: the bytes stored when `key` was
    /// reserved, read back from the store, never serialised again.
    Post {
        bridge: BridgeId,
        key: IdempotencyKey,
        body: Vec<u8>,
    },
}
