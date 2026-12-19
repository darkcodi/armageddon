//! The daemon's own ids, which only the local API carries: a prefix and a ULID, as SPEC §6.3's
//! are. The daemon makes them; a client only passes them back.

use crate::ids::{alnum, ascii_grammar, check_prefixed_ulid};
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
    /// One explicit, reversible suggestion deferral.
    pub struct DeferralId;
    check = |value| check_prefixed_ulid(value, "deferral id", "def_");
    schema = {"type": "string", "pattern": "^def_[A-Za-z0-9]{26}$"};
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
    /// A rule of yours: `rule_` and a ULID.
    pub struct RuleId;
    check = |value| check_prefixed_ulid(value, "rule id", "rule_");
    schema = {"type": "string", "pattern": "^rule_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A memory, a fact for the drafter: `mem_` and a ULID.
    pub struct MemoryId;
    check = |value| check_prefixed_ulid(value, "memory id", "mem_");
    schema = {"type": "string", "pattern": "^mem_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// An agent's session: `ses_` and a ULID. The daemon's own id for it; Claude Code's session
    /// id crosses only in an Open live handover.
    pub struct SessionId;
    check = |value| check_prefixed_ulid(value, "session id", "ses_");
    schema = {"type": "string", "pattern": "^ses_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A pin on the Pins page: `pin_` and a ULID.
    pub struct PinId;
    check = |value| check_prefixed_ulid(value, "pin id", "pin_");
    schema = {"type": "string", "pattern": "^pin_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// An agent's ask, a permission request's or a question's: `ask_` and a ULID.
    pub struct AskId;
    check = |value| check_prefixed_ulid(value, "ask id", "ask_");
    schema = {"type": "string", "pattern": "^ask_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// One time a session was opened live: `live_` and a ULID. Live started and Hand back name
    /// it, so a call for an earlier one is refused.
    pub struct LiveId;
    check = |value| check_prefixed_ulid(value, "live id", "live_");
    schema = {"type": "string", "pattern": "^live_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A plain-English playbook: `pb_` and a ULID.
    pub struct PlaybookId;
    check = |value| check_prefixed_ulid(value, "playbook id", "pb_");
    schema = {"type": "string", "pattern": "^pb_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A model as Claude Code takes it: the id it reports (`claude-opus-5-5`) or an alias
    /// (`opus`). 1 to 100 of `[A-Za-z0-9._:[]-]`, the first a letter or digit, so it never
    /// reads as a flag of claude's.
    pub struct ModelName;
    check = |value| {
        fn allowed(b: u8) -> bool {
            alnum(b) || matches!(b, b'.' | b'_' | b':' | b'[' | b']' | b'-')
        }
        ascii_grammar(value, "model", alnum, allowed, 100)
    };
    schema = {"type": "string", "pattern": "^[A-Za-z0-9][A-Za-z0-9._:\\[\\]-]{0,99}$"};
}

impl ModelName {
    /// Builds a `ModelName` from a static valid model alias for built-in presets.
    pub(crate) fn preset(name: &'static str) -> Self {
        debug_assert!(Self::try_from(name).is_ok());
        Self(name.to_owned())
    }
}

/// Where a page ends: given back as `before` for the next one. Opaque to the client.
pub type Cursor = crate::ids::OpaqueId;

checked_string! {
    /// One connection of a local repository to a review project.
    pub struct ReviewMappingId;
    check = |value| check_prefixed_ulid(value, "review mapping id", "repo_");
    schema = {"type": "string", "pattern": "^repo_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// One explicit selection for local Coder fixes. A new selection gets a fresh ID.
    pub struct CoderMappingId;
    check = |value| check_prefixed_ulid(value, "coder mapping id", "fix_");
    schema = {"type": "string", "pattern": "^fix_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// One version of a bridge's saved investigation.
    pub struct IncidentMappingId;
    check = |value| check_prefixed_ulid(value, "incident mapping id", "inc_");
    schema = {"type": "string", "pattern": "^inc_[A-Za-z0-9]{26}$"};
}
