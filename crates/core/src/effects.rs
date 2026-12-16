//! What core asks the daemon to do, as data, and what the daemon tells core back: core never
//! calls out (plan §5, the seam).
//!
//! Every executor call returns an [`Executed`]: the [`Effect`]s to carry out, already recorded
//! in the store before the call returned, and what [`Changed`]. The daemon carries out each
//! effect and reports its answer with the call number the effect gave:
//!
//! | What happened on the wire | Answer |
//! | --- | --- |
//! | `POST /v1/actions`: the connection couldn't be made (refused, the 2 s connect timeout, the bridge not running), so no byte reached the bridge | [`PostAnswer::NotDelivered`] |
//! | `POST`: connected, then reset, timed out, or any `5xx` | [`PostAnswer::NoAnswer`] |
//! | `POST`: `202`, or `200` with a body | [`PostAnswer::Reply`] |
//! | `POST`: `409` | [`PostAnswer::Conflict`] with the error body's detail |
//! | `POST`: `422` | [`PostAnswer::Refused`] with the error body's detail |
//! | `POST`: any other status, or a body that isn't an [`ActionReply`] | [`PostAnswer::NoAnswer`] |
//! | `GET /v1/actions/{key}`: `200` with a body | [`GetAnswer::Reply`] |
//! | `GET`: `404` | [`GetAnswer::NotFound`] |
//! | `GET`: anything else, connected or not | [`GetAnswer::NoAnswer`] |
//!
//! **Every `Post` and every `Get` is answered exactly once**, even when the task carrying it
//! dies or is cancelled: then with `NoAnswer`. An effect never answered leaves its action
//! waiting, with its call in flight, until the daemon restarts and calls
//! [`Store::resume`](crate::store::Store::resume).
//!
//! A pushed outcome (`POST /v1/outcomes`, an action's) goes to
//! [`Store::outcome_pushed`](crate::store::Store::outcome_pushed), whose [`Pushed`] says how to
//! answer the bridge for that item.

use armageddon_proto::local_api::{ProposalId, StateName};
use armageddon_proto::{ActionReply, BridgeId, ErrorDetail, IdempotencyKey, Timestamp};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// `POST /v1/actions` to `bridge` with exactly `body`: the bytes stored when `key` was
    /// reserved, read back from the store, never serialised again. Answer with
    /// [`Store::post_answered`](crate::store::Store::post_answered) and this `call`.
    Post {
        bridge: BridgeId,
        key: IdempotencyKey,
        body: Vec<u8>,
        call: u32,
    },
    /// `GET /v1/actions/{key}` on `bridge`. Answer with
    /// [`Store::get_answered`](crate::store::Store::get_answered) and this `call`.
    Get {
        bridge: BridgeId,
        key: IdempotencyKey,
        call: u32,
    },
    /// Call [`Store::wake`](crate::store::Store::wake) at `at`, or at once if it has passed.
    /// [`Store::next_wake`](crate::store::Store::next_wake) gives the earliest of them all.
    ///
    /// `key` may be a countdown's, which has no action yet: `at` is its `sends_at`. The daemon
    /// re-arms its one timer from it as from any other, and `wake(now)` ends the countdown.
    WakeAt { key: IdempotencyKey, at: Timestamp },
    /// Something only a broken bridge does: for the daemon's log and the bridge's, at error
    /// level. Nothing to carry out.
    Anomaly {
        bridge: BridgeId,
        key: IdempotencyKey,
        what: String,
    },
}

/// A proposal whose state changed because of what happened to the action `key`: the daemon
/// pushes its Inbox row, its workstream and the key's Activity item, and decides on a toast
/// from `to`. Core knows no topics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub proposal: ProposalId,
    pub key: IdempotencyKey,
    pub from: StateName,
    pub to: StateName,
}

/// What an executor call returns. An empty one changes nothing outside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Executed {
    pub effects: Vec<Effect>,
    pub changed: Vec<Changed>,
}

/// How a `POST /v1/actions` ended (SPEC §9.4); the table above maps the wire to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostAnswer {
    /// `202` or `200`.
    Reply(ActionReply),
    /// `409`: the bridge saw this key with another body.
    Conflict(ErrorDetail),
    /// `422`: refused before anything; this is the outcome, `rejected`.
    Refused(ErrorDetail),
    /// Connected, but no answer to go by: it may or may not have arrived.
    NoAnswer(String),
    /// The connection was never made: nothing reached the bridge.
    NotDelivered(String),
}

/// How a `GET /v1/actions/{key}` ended (SPEC §9.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GetAnswer {
    /// `200`: pending, or final with its outcome.
    Reply(ActionReply),
    /// `404`: never received, or forgotten after SPEC's 7 days.
    NotFound,
    NoAnswer(String),
}

/// How to answer a bridge's pushed action outcome (SPEC §12.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    Recorded,
    /// The same outcome again, or one that agrees with what is recorded: accepted, and it
    /// changes nothing.
    Duplicate,
    /// A second outcome that may not follow the first: `409 conflict`.
    Conflict,
    /// No action of this bridge has this key: `404 not_found`.
    NotFound,
    /// It breaks SPEC's rules for an outcome: the path and the problem.
    Invalid {
        path: String,
        message: String,
    },
}
