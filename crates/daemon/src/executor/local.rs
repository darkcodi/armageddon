//! The executor's local calls (SPEC §15.2): without a local git runner, an approved `git.push`
//! is refused with nothing run, and a remote-ref read has no answer.

use armageddon_core::effects::{PushAnswer, RefAnswer};

use super::{Answer, Reply};

/// Words for a push refused before git could start.
const NO_GIT: &str = "Git isn't set up for this daemon.";

/// What a local call does.
pub(super) enum Local {
    Push,
    Ref,
}

/// One local call, carried out once.
pub(super) struct LocalTask {
    pub what: Local,
    pub guard: Answer,
}

impl LocalTask {
    pub(super) async fn run(self) {
        let Self { what, guard } = self;
        let reply = match what {
            Local::Push => Reply::Push(PushAnswer::Refused(NO_GIT.into())),
            Local::Ref => Reply::Ref(RefAnswer::NoAnswer(NO_GIT.into())),
        };
        tracing::debug!(key = guard.key.as_str(), ?reply, "a local call");
        guard.answer(reply);
    }
}
