//! Pause points: named steps of the executor where a test can stop a real daemon process, to
//! `kill -9` it exactly there, as the bridge SDK's crash points do for a bridge.
//!
//! They exist only with the feature `pause-points`, which only armctl's tests turn on, through
//! their dev-dependency on this crate: no build of the daemon that ships has them. Without it,
//! [`at`] is empty and inlined, and no variable is ever read.

/// A step where a test can stop the daemon. Every name a test can use is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PausePoint {
    /// An approve's Post is committed; its call is not yet made.
    Approved,
    /// A Post's answer is in hand; it isn't yet queued for core.
    PostAnswered,
    /// A Post's answer is committed by `post_answered`.
    AnswerRecorded,
    /// A pushed action outcome is read; `outcome_pushed` hasn't run.
    OutcomeReceived,
    /// A Coder acquisition's merge request read has settled; its pipeline read is not yet
    /// reserved.
    CoderBetweenReads,
}

impl PausePoint {
    pub const ALL: [PausePoint; 5] = [
        Self::Approved,
        Self::PostAnswered,
        Self::AnswerRecorded,
        Self::OutcomeReceived,
        Self::CoderBetweenReads,
    ];

    /// The name [`PAUSE_VAR`] takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::PostAnswered => "post-answered",
            Self::AnswerRecorded => "answer-recorded",
            Self::OutcomeReceived => "outcome-received",
            Self::CoderBetweenReads => "coder-between-reads",
        }
    }
}

/// With the feature: the point at which the daemon prints `@@paused <name>@@` on stdout and
/// stops that step's thread for good, for the test to kill the process.
pub const PAUSE_VAR: &str = "ARMAGEDDON_DAEMON_PAUSE_AT";

/// Stops here for good when [`PAUSE_VAR`] names `point`; nothing without the feature.
#[cfg(not(feature = "pause-points"))]
#[inline(always)]
pub fn at(_point: PausePoint) {}

/// Stops here for good when [`PAUSE_VAR`] names `point`. The thread is parked, never ended: a
/// store job paused holds the store's thread, so nothing after it is written.
#[cfg(feature = "pause-points")]
pub fn at(point: PausePoint) {
    use std::io::Write;
    use std::sync::OnceLock;

    static PAUSE_AT: OnceLock<Option<String>> = OnceLock::new();
    let pause_at = PAUSE_AT.get_or_init(|| std::env::var(PAUSE_VAR).ok());
    if pause_at.as_deref() == Some(point.name()) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "@@paused {}@@", point.name());
        let _ = out.flush();
        drop(out);
        loop {
            std::thread::park();
        }
    }
}
