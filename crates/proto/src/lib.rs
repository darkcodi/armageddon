//! Wire types: the bridge protocol v1 (`protocol/v1/SPEC.md`), which is public, and the local
//! API between the daemon and its clients, which is private (plan §3.3).
//!
//! The bridge protocol's rules hold for every type here:
//! - unknown fields are ignored, everywhere;
//! - an omitted optional field means the same as `null`;
//! - ids, refs, kinds and times are checked newtypes that keep the text as it came;
//! - the limits of SPEC §18 are checked where a value is built, and a value over one is
//!   `too_large`.

mod macros;
mod serde_util;

pub mod error;
pub mod ids;
pub mod jcs;
pub mod limits;
pub mod text;
pub mod time;

pub use error::{ErrorBody, ErrorCode, ErrorDetail, ItemError, Problem, RetryDefault};
pub use ids::{
    BranchName, BridgeId, CommitSha, EventId, IdempotencyKey, Link, LoopbackUrl, Name, OpaqueId,
    ProtocolVersion, Ref, RefType, RepoPath, RequestId, Revision, ScanId, ScopeId, System,
};
pub use jcs::PayloadHash;
pub use limits::InvalidValue;
pub use text::{
    ActionText, Batch, Bounded, BoundedJson, ContextText, FieldString, Raw, RequestResult, Text,
};
pub use time::Timestamp;
