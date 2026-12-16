//! Crash points: named steps of the SDK where a test can stop a real bridge process, to
//! `kill -9` it exactly there, or run a hook in process (move a fake clock, say).
//!
//! They exist only with the feature `crash-points`, which this crate's own tests turn on through
//! their dependency on the crate itself. Without it, [`Points::at`] is empty and inlined, and
//! no variable is ever read.

/// A step where a test can stop the bridge. Every name a test can use is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashPoint {
    /// An action's `received` record is synced; its `202` is not yet sent.
    ActionReceived,
    /// An action's `started` record is synced; `act` is not yet called.
    ActionStarted,
    /// `act` returned; its `final` record is not yet written.
    ActionActed,
    /// The `final` record is synced; the outcome is not yet in the outbox.
    ActionFinal,
    /// The outcome is in the outbox; the `sent` record is not yet written.
    ActionPushed,
}

impl CrashPoint {
    pub const ALL: [CrashPoint; 5] = [
        Self::ActionReceived,
        Self::ActionStarted,
        Self::ActionActed,
        Self::ActionFinal,
        Self::ActionPushed,
    ];

    /// The name [`PAUSE_VAR`] takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::ActionReceived => "action-received",
            Self::ActionStarted => "action-started",
            Self::ActionActed => "action-acted",
            Self::ActionFinal => "action-final",
            Self::ActionPushed => "action-pushed",
        }
    }
}

/// With the feature: the point at which a bridge process prints `@@paused <name>@@` on stdout
/// and stops there for good, for the test to kill it.
pub const PAUSE_VAR: &str = "ARMAGEDDON_SDK_PAUSE_AT";

#[cfg(feature = "crash-points")]
pub(crate) use with_feature::Points;
#[cfg(not(feature = "crash-points"))]
pub(crate) use without_feature::Points;

#[cfg(not(feature = "crash-points"))]
mod without_feature {
    use super::CrashPoint;

    #[derive(Clone, Debug, Default)]
    pub(crate) struct Points;

    impl Points {
        pub(crate) fn from_env() -> Self {
            Self
        }

        #[inline(always)]
        pub(crate) fn at(&self, _point: CrashPoint) {}
    }
}

#[cfg(feature = "crash-points")]
mod with_feature {
    use std::sync::Arc;

    use super::{CrashPoint, PAUSE_VAR};

    pub(crate) type Hook = Arc<dyn Fn(CrashPoint) + Send + Sync>;

    #[derive(Clone, Default)]
    pub(crate) struct Points {
        pause_at: Option<String>,
        hook: Option<Hook>,
    }

    impl std::fmt::Debug for Points {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Points")
                .field("pause_at", &self.pause_at)
                .finish_non_exhaustive()
        }
    }

    impl Points {
        pub(crate) fn from_env() -> Self {
            Self {
                pause_at: std::env::var(PAUSE_VAR).ok(),
                hook: None,
            }
        }

        pub(crate) fn with_hook(mut self, hook: Hook) -> Self {
            self.hook = Some(hook);
            self
        }

        pub(crate) fn at(&self, point: CrashPoint) {
            if let Some(hook) = &self.hook {
                hook(point);
            }
            if self.pause_at.as_deref() == Some(point.name()) {
                println!("@@paused {}@@", point.name());
                loop {
                    std::thread::park();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_point_has_its_own_name() {
        let mut names: Vec<&str> = CrashPoint::ALL.iter().map(|p| p.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CrashPoint::ALL.len());
    }
}
