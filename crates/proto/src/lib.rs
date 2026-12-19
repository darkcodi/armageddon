//! Wire types: the bridge protocol v1 (`protocol/v1/SPEC.md`), which is public, and the local
//! API between the daemon and its clients, which is private (plan §3.3).
//!
//! The bridge protocol's rules hold for every type here:
//! - unknown fields are ignored, everywhere;
//! - an omitted optional field means the same as `null`;
//! - ids, refs, kinds and times are checked newtypes that keep the text as it came;
//! - the limits of SPEC §18 are checked where a value is built, and a value over one is
//!   `too_large`.
//!
//! Read a body with [`error::from_slice`] or [`error::from_value`]: a problem comes back as an
//! [`ItemError`] with the path of the field at fault. Rules that span fields are each type's
//! `check()`, which lists every problem.
//!
//! | SPEC | Module |
//! | --- | --- |
//! | §6 identifiers | [`ids`] |
//! | §8.1 hello, §8.5 status, §9.1 health | [`hello`] |
//! | §8.2–§8.4 batches | [`batch`] |
//! | §9.2, §9.3, §14 settings | [`settings`] |
//! | §9.4, §9.5, §12 actions | [`actions`], with payloads in [`payloads`] |
//! | §9.6, §13 requests | [`requests`] |
//! | §10 events | [`events`] |
//! | §11, §8.6 scans and coverage | [`scans`] |
//! | §15 vocabulary | [`vocab`] |
//! | §16 errors | [`error`] |
//! | §18 limits | [`limits`], [`text`] |
//! | §12.2 canonical JSON | [`jcs`] |
//! | `protocol/v1/schemas/` | [`schemas`] |
//! | plan §3.3, the local API (private) | [`local_api`] |

mod macros;
mod serde_util;

pub mod actions;
pub mod batch;
pub mod check;
pub mod commitment;
pub mod error;
pub mod events;
pub mod hello;
pub mod ids;
pub mod jcs;
pub mod limits;
pub mod local_action;
pub mod local_api;
pub mod outcomes;
pub mod payloads;
pub mod requests;
pub mod review_diff;
pub mod scans;
pub mod schemas;
pub mod settings;
pub mod text;
pub mod time;
pub mod vocab;

pub use actions::{
    ActionContext, ActionOutcome, ActionReply, ActionRequest, ActionStatus, Preconditions, Receipt,
};
pub use batch::{
    EventsPush, EventsResponse, OutcomesPush, PerItem, PushResponse, Rejection, ScansPush,
};
pub use check::{CheckRequest, CheckResponse};
pub use error::{ErrorBody, ErrorCode, ErrorDetail, ItemError, Problem, RetryDefault};
pub use events::{
    Actor, Attachment, ContextItem, Event, FieldValue, Fields, Location, MessageFields, Reaction,
};
pub use hello::{BridgeState, Health, Hello, HelloResponse, StatusPush};
pub use ids::{
    BranchName, BridgeId, CommitSha, EventId, IdempotencyKey, Link, LoopbackUrl, Name, OpaqueId,
    ProtocolVersion, Ref, RefType, RepoPath, RequestId, Revision, ScanId, ScopeId, System,
};
pub use jcs::PayloadHash;
pub use limits::InvalidValue;
pub use outcomes::Outcome;
pub use payloads::{StandardPayload, TextFormat};
pub use requests::{RequestCall, RequestOutcome, RequestReply, StandardParams};
pub use scans::{CoverageResponse, ScanReport, ScanStatus, Window};
pub use settings::{Secret, SettingsGet, SettingsPut, SettingsPutReply, SettingsSchema};
pub use text::{
    ActionText, Batch, Bounded, BoundedJson, ContextText, FieldString, Raw, RequestResult, Text,
};
pub use time::Timestamp;
pub use vocab::{
    ActionKind, EventKind, LocalActionKind, Precondition, PreconditionName, RequestKind,
    StandardActionKind, StandardEventKind, StandardRequestKind,
};
