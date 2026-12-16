//! The daemon's own ids, which only the local API carries: a prefix and a ULID, as SPEC §6.3's
//! are. The daemon makes them; a client only passes them back.

use crate::ids::check_prefixed_ulid;
use crate::macros::checked_string;

checked_string! {
    /// A workstream: `ws_` and a ULID.
    pub struct WorkstreamId;
    check = |value| check_prefixed_ulid(value, "workstream id", "ws_");
    schema = {"type": "string", "pattern": "^ws_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A proposal, an action's or a suggestion's: `prop_` and a ULID.
    pub struct ProposalId;
    check = |value| check_prefixed_ulid(value, "proposal id", "prop_");
    schema = {"type": "string", "pattern": "^prop_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A note on a workstream: `note_` and a ULID.
    pub struct NoteId;
    check = |value| check_prefixed_ulid(value, "note id", "note_");
    schema = {"type": "string", "pattern": "^note_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A watch: what a workstream, or a deferred proposal, waits for. `watch_` and a ULID.
    pub struct WatchId;
    check = |value| check_prefixed_ulid(value, "watch id", "watch_");
    schema = {"type": "string", "pattern": "^watch_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A commitment you made: `cmt_` and a ULID.
    pub struct CommitmentId;
    check = |value| check_prefixed_ulid(value, "commitment id", "cmt_");
    schema = {"type": "string", "pattern": "^cmt_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// An item of Activity: `actv_` and a ULID.
    pub struct ActivityId;
    check = |value| check_prefixed_ulid(value, "activity id", "actv_");
    schema = {"type": "string", "pattern": "^actv_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A rule you set (M9 applies them): `rule_` and a ULID.
    pub struct RuleId;
    check = |value| check_prefixed_ulid(value, "rule id", "rule_");
    schema = {"type": "string", "pattern": "^rule_[A-Za-z0-9]{26}$"};
}

/// Where a page ends: given back as `before` for the next one. Opaque to the client.
pub type Cursor = crate::ids::OpaqueId;
