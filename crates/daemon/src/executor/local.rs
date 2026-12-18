//! The executor's local calls (SPEC §15.2): an approved `git.push` run from its Coder job's
//! checkout, and the read of the remote's branch that settles a push whose answer was lost.
//!
//! A Push runs at most once per call. Core emits it once per approval, and a restart turns an
//! open one into a read, never a push. Here, the task asks `push_call_current` and reads its
//! job in one store job, and runs git only if it may. Every way out answers through the guard exactly once. A
//! task cut before its answer (the daemon stopping) is `Lost`: git's group is killed with
//! it, and only a read of the branch settles it.

use std::path::PathBuf;
use std::sync::Arc;

use armageddon_agents::git::coder::push::{
    self, NotRun as Skipped, PushOutcome, RefOutcome, Transport,
};
use armageddon_core::effects::{NotRun, PushAnswer, RefAnswer};
use armageddon_proto::local_action::GitPush;
use armageddon_proto::local_api::ids::SessionId;

use super::{Answer, Reply};
use crate::agents::{PushJob, push_job};
use crate::store::StoreHandle;
use crate::timer::Timer;

/// Where the Coder's checkouts are, and how git reaches the person's remote.
#[derive(Debug)]
pub struct LocalGit {
    /// The Coder host's own root: `<data>/coder`, canonical.
    pub root: PathBuf,
    pub transport: Transport,
}

/// Words for a push refused before git could start.
const NO_GIT: &str = "Git isn't set up for this daemon.";
const UNREAD_PUSH: &str = "The approved push couldn't be read.";
const UNREAD_JOB: &str = "The fix's record couldn't be read.";
const NO_SOURCE: &str = "the fix's repository isn't connected";

/// What a local call does.
pub(super) enum Local {
    /// `git push` of exactly `body` (the payload's stored bytes) from `session`'s checkout.
    Push { session: String, body: Vec<u8> },
    /// `git ls-remote` of `branch` at `remote`, with `session`'s setup.
    Ref {
        session: String,
        remote: String,
        branch: String,
    },
}

/// One local call, carried out once.
pub(super) struct LocalTask {
    pub store: StoreHandle,
    pub timer: Arc<dyn Timer>,
    pub git: Option<Arc<LocalGit>>,
    pub what: Local,
    pub guard: Answer,
}

impl LocalTask {
    pub(super) async fn run(self) {
        let Self {
            store,
            timer,
            git,
            what,
            guard,
        } = self;
        let reply = match what {
            Local::Push { session, body } => {
                Reply::Push(pushed(&store, &timer, git, &guard, &session, &body).await)
            }
            Local::Ref {
                session,
                remote,
                branch,
            } => Reply::Ref(read(&store, git, &session, &remote, &branch).await),
        };
        tracing::debug!(key = guard.key.as_str(), ?reply, "a local call");
        guard.answer(reply);
    }
}

/// The job's record, read in a store job of its own.
async fn job(store: &StoreHandle, session: &str) -> Result<Option<PushJob>, ()> {
    let Ok(session) = SessionId::try_from(session.to_owned()) else {
        return Ok(None);
    };
    flat(store.call(move |s| Ok(push_job(s, &session))).await)
}

fn flat<T, E: std::fmt::Display, F: std::fmt::Display>(
    called: Result<Result<T, E>, F>,
) -> Result<T, ()> {
    match called {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "a pushed Coder job couldn't be read");
            Err(())
        }
        Err(e) => {
            tracing::error!(error = %e, "a pushed Coder job couldn't be read");
            Err(())
        }
    }
}

/// Whether the push may start now, and if so its job: one store job, the clock sampled once
/// it owns the store. The last check before git.
async fn current(
    store: &StoreHandle,
    timer: &Arc<dyn Timer>,
    guard: &Answer,
    session: &str,
) -> Result<Option<Option<PushJob>>, ()> {
    let (key, call, timer) = (guard.key.clone(), guard.call, timer.clone());
    let session = SessionId::try_from(session.to_owned()).ok();
    flat(
        store
            .call(move |s| {
                if !s.push_call_current(&key, call, timer.now())? {
                    return Ok(Ok(None));
                }
                Ok(match session {
                    Some(session) => push_job(s, &session).map(Some),
                    None => Ok(Some(None)),
                })
            })
            .await,
    )
}

async fn pushed(
    store: &StoreHandle,
    timer: &Arc<dyn Timer>,
    git: Option<Arc<LocalGit>>,
    guard: &Answer,
    session: &str,
    body: &[u8],
) -> PushAnswer {
    let Some(git) = git else {
        return PushAnswer::Refused(NO_GIT.into());
    };
    let Ok(payload) = serde_json::from_slice::<GitPush>(body) else {
        return PushAnswer::Refused(UNREAD_PUSH.into());
    };
    let (receipt, source) = match current(store, timer, guard, session).await {
        Ok(None) => return PushAnswer::NotRun(NotRun::NotCurrent),
        Ok(Some(Some(PushJob {
            receipt: Some(receipt),
            source,
        }))) => (receipt, source),
        Ok(Some(_)) => return PushAnswer::NotRun(NotRun::Checkout),
        Err(()) => return PushAnswer::Refused(UNREAD_JOB.into()),
    };
    // A coder project no longer enabled is one push_call_current refuses; this is that.
    let Some(source) = source else {
        return PushAnswer::NotRun(NotRun::NotCurrent);
    };
    answer(
        receipt
            .push(&git.root, &source, &payload, &git.transport)
            .await,
    )
}

/// The agents' outcome, as core's answer. `NotStarted` is decided: nothing left the machine.
fn answer(outcome: PushOutcome) -> PushAnswer {
    match outcome {
        PushOutcome::Pushed { at } => PushAnswer::Pushed { at },
        PushOutcome::StaleLease { found } => PushAnswer::StaleLease { found },
        PushOutcome::Refused(words) | PushOutcome::NotStarted(words) => PushAnswer::Refused(words),
        PushOutcome::Lost(words) => PushAnswer::Lost(words),
        PushOutcome::NotRun(Skipped::Commit) => PushAnswer::NotRun(NotRun::Commit),
        PushOutcome::NotRun(Skipped::Checkout) => PushAnswer::NotRun(NotRun::Checkout),
    }
}

async fn read(
    store: &StoreHandle,
    git: Option<Arc<LocalGit>>,
    session: &str,
    remote: &str,
    branch: &str,
) -> RefAnswer {
    let Some(git) = git else {
        return RefAnswer::NoAnswer(NO_GIT.into());
    };
    let (Ok(remote), Ok(branch)) = (remote.parse(), branch.parse()) else {
        return RefAnswer::NoAnswer("the push's remote or branch couldn't be read".into());
    };
    let source = match job(store, session).await {
        Ok(Some(PushJob {
            source: Some(source),
            ..
        })) => source,
        Ok(_) => return RefAnswer::NoAnswer(NO_SOURCE.into()),
        Err(()) => return RefAnswer::NoAnswer(UNREAD_JOB.into()),
    };
    match push::remote_ref(&git.root, &source, &remote, &branch, &git.transport).await {
        RefOutcome::At(at) => RefAnswer::At(at),
        RefOutcome::Absent => RefAnswer::Absent,
        RefOutcome::NoAnswer(words) => RefAnswer::NoAnswer(words),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of the agents' outcomes is core's answer of the same name; one git never started
    /// is refused, since nothing left the machine.
    #[test]
    fn each_outcome_is_cores_answer() {
        let sha: armageddon_proto::CommitSha = "b".repeat(40).parse().unwrap();
        for (outcome, want) in [
            (
                PushOutcome::Pushed { at: sha.clone() },
                PushAnswer::Pushed { at: sha.clone() },
            ),
            (
                PushOutcome::StaleLease {
                    found: Some(sha.clone()),
                },
                PushAnswer::StaleLease { found: Some(sha) },
            ),
            (
                PushOutcome::Refused("hook".into()),
                PushAnswer::Refused("hook".into()),
            ),
            (
                PushOutcome::NotStarted("no git".into()),
                PushAnswer::Refused("no git".into()),
            ),
            (
                PushOutcome::Lost("cut".into()),
                PushAnswer::Lost("cut".into()),
            ),
            (
                PushOutcome::NotRun(Skipped::Commit),
                PushAnswer::NotRun(NotRun::Commit),
            ),
            (
                PushOutcome::NotRun(Skipped::Checkout),
                PushAnswer::NotRun(NotRun::Checkout),
            ),
        ] {
            assert_eq!(answer(outcome), want);
        }
    }
}
