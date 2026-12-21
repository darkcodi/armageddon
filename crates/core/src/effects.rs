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
//! | `POST`: `422`, `401`, and any other `4xx` but `408` and `429` (SPEC §16: not retryable) | [`PostAnswer::Refused`] with the error body's detail, or one made from the status |
//! | `POST`: `408`, `429`, any other status, or a body that isn't an [`ActionReply`] | [`PostAnswer::NoAnswer`] |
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

use armageddon_proto::local_api::ids::ModelName;
use armageddon_proto::local_api::proposals::SubagentCapability;
use armageddon_proto::local_api::{ActivityId, ProposalId, StateName, WatchId, WorkstreamId};
use armageddon_proto::{
    ActionReply, BridgeId, CommitSha, ErrorDetail, EventId, IdempotencyKey, Timestamp,
};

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
    /// `git.push` (SPEC §15.2): run locally in `folder` with exactly `body`, the
    /// payload's JCS bytes stored at approval. Never sent to a bridge, and started once per
    /// approval. Just before git starts, ask
    /// [`Store::push_call_current`](crate::store::Store::push_call_current); answer with
    /// [`Store::push_answered`](crate::store::Store::push_answered) and this `call`, exactly once,
    /// even when the task dies: then with [`PushAnswer::Lost`]. A daemon killed mid-push may
    /// leave git running, and its push may still land: the restart only ever reads the branch.
    Push {
        key: IdempotencyKey,
        workstream: Option<WorkstreamId>,
        folder: String,
        body: Vec<u8>,
        call: u32,
    },
    /// Read `refs/heads/<branch>` at `remote` (`git ls-remote`), read only, inside `folder`.
    /// Answer with [`Store::remote_ref_answered`](crate::store::Store::remote_ref_answered) and
    /// this `call`.
    RemoteRef {
        key: IdempotencyKey,
        workstream: Option<WorkstreamId>,
        folder: String,
        remote: String,
        branch: String,
        call: u32,
    },
    /// Call [`Store::wake`](crate::store::Store::wake) at `at`, or at once if it has passed.
    /// [`Store::next_wake`](crate::store::Store::next_wake) gives the earliest of them all.
    ///
    /// It may be an action's next step, a countdown's `sends_at`, a deferral's time or a watch's
    /// expiry: the daemon re-arms its one timer from it whichever it is, and `wake(now)` does
    /// what is due.
    WakeAt { at: Timestamp },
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
    /// Workstreams changed by more than the call's own answer: an event linked, a watch ended,
    /// one of their deferrals back. The daemon pushes each on the `workstreams` topic.
    pub workstreams: Vec<WorkstreamId>,
    /// Watches that ended: fired by an event, or expired. One withdrawn (its deferral undone)
    /// isn't named: the call that undid it answers for it.
    pub watches: Vec<WatchEnded>,
    /// Deferrals ended by time, a watch firing or its expiry. Refresh each proposal
    /// at its current state. Returning never approves or sends.
    pub returned: Vec<ProposalId>,
    /// Cards made stale at ingest by a change to their target. One that was counting down is
    /// in [`Executed::changed`] too, its countdown withdrawn.
    pub stale: Vec<ProposalId>,
    /// Activity items whose current state changed past their proposal's: a result matched to
    /// their action, or the first answer after it. The daemon pushes each on `activity`.
    pub activity: Vec<ActivityId>,
    /// Suggestions made: new Inbox rows that need you.
    pub suggested: Vec<ProposalId>,
    /// Proposals withdrawn before you decided, gone from the Inbox or from *Deferred*: a
    /// suggestion whose facts went away, or an action whose bridge was removed or changed senders.
    pub withdrawn: Vec<ProposalId>,
    /// Accepted `subagent.launch` suggestions the daemon should spawn inside their workstream.
    pub subagent_launches: Vec<SubagentLaunchRequest>,
    /// A new week began for the board's done count: the workstreams list reads again, though
    /// no workstream changed.
    pub board: bool,
    /// A workstream entered or left Archived: Activity's set changed under its subscribers.
    pub activity_reset: bool,
    /// Pins that left the page at their `until`, as the `pins` topic pushes them.
    pub pins: Vec<armageddon_proto::local_api::pins::PinsChange>,
    /// Highest `events.change_seq` bumped for re-categorization (e.g. accepted unlink suggestions).
    pub intake_through: Option<i64>,
}

/// An accepted `subagent.launch` suggestion handed back to the daemon to spawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentLaunchRequest {
    pub workstream: Option<WorkstreamId>,
    pub proposal: ProposalId,
    pub title: String,
    pub task: String,
    pub capability: SubagentCapability,
    pub model: Option<ModelName>,
    pub why: String,
}

impl Executed {
    /// Names `id` among [`Executed::workstreams`], once.
    pub(crate) fn touched(&mut self, id: &WorkstreamId) {
        if !self.workstreams.contains(id) {
            self.workstreams.push(id.clone());
        }
    }

    /// Records a bumped `events.change_seq` that the Categorizer intake should read through.
    pub(crate) fn advance_intake(&mut self, seq: i64) {
        self.intake_through = Some(self.intake_through.map_or(seq, |prev| prev.max(seq)));
    }
}

/// A watch that ended, and what was waiting on it: its workstream's *Waiting on*, or a deferred
/// proposal (then in [`Executed::returned`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEnded {
    pub watch: WatchId,
    pub workstream: Option<WorkstreamId>,
    pub proposal: Option<ProposalId>,
    pub ended: Ended,
}

/// How a watch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The first event that matched it, as `bridge` sent it.
    Fired { bridge: BridgeId, event: EventId },
    /// [`WATCH_LIFE`](crate::store::WATCH_LIFE) passed with no event.
    Expired,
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

/// How a [`Effect::Push`] ended. `git push --porcelain` exiting 0 with the branch's line is
/// `Pushed`; the branch not at `base` when read at dispatch, or the lease at `base` refusing
/// it, is `StaleLease`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushAnswer {
    /// Exit 0; the remote's branch is now at `at`.
    Pushed { at: CommitSha },
    /// The branch at the remote isn't at `base`: at `found`, or gone. Nothing was pushed.
    StaleLease { found: Option<CommitSha> },
    /// The remote refused it (a pre-receive hook, a protected branch, the credentials): its
    /// words, cleaned and cut as they are read.
    Refused(String),
    /// A kill, a timeout or a network cut after git started: it may have landed.
    Lost(String),
    /// git never started.
    NotRun(NotRun),
}

/// Why git never started for a [`Effect::Push`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRun {
    /// [`Store::push_call_current`](crate::store::Store::push_call_current) said no.
    NotCurrent,
    /// The commit's parent, author, committer or message wasn't the payload's.
    Commit,
    /// The checkout was gone or unreadable.
    Checkout,
}

/// How an [`Effect::RemoteRef`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefAnswer {
    /// The branch is at this commit.
    At(CommitSha),
    /// The remote has no such branch.
    Absent,
    /// No answer to go by.
    NoAnswer(String),
}
