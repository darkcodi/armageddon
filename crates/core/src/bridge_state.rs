//! Where a bridge stands, as the app shows it (local_api's `BridgeStatus`), from the facts the
//! daemon holds about it. Pure: the daemon gathers the facts, this decides.
//!
//! The first that applies, in this order:
//!
//! 1. `removing`: a removal that didn't finish;
//! 2. `stopped`: disabled;
//! 3. `blocked`: its keyring item is gone, or the keyring didn't answer;
//! 4. `exited`: a command bridge's process ended unasked, and is backing off or waiting for the
//!    person;
//! 5. `starting`: a command bridge whose current process hasn't said hello yet, or a URL bridge
//!    that never has (SPEC §7.4);
//! 6. `unreachable`: three health checks or more failed in a row (SPEC §9.1);
//! 7. the bridge's own state: what it reported last, by hello or status push, unless a newer
//!    health answer disagrees. A health answer that agrees (the same state and message) changes
//!    nothing, so a push's `until` survives it: §9.1's health has none.
//!
//! A state keeps its `since` from `previous` while its name stays the same.

use armageddon_proto::BridgeState;
use armageddon_proto::local_api::BridgeStatus;
use armageddon_proto::local_api::LogLine;
use armageddon_proto::local_api::bridges::{BlockedReason, Exit};
use jiff::Timestamp;

/// Everything the state is made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// When the facts were gathered.
    pub now: Timestamp,
    pub enabled: bool,
    pub removing: bool,
    pub blocked: Option<BlockedReason>,
    /// Command mode: its process. `None` for a URL bridge.
    pub process: Option<Process>,
    /// When it last became able to start: registered or enabled. A URL bridge with no hello
    /// has been starting since then.
    pub waiting_since: Timestamp,
    /// Its latest accepted hello.
    pub hello: Option<Reported>,
    /// What it reported last, by hello or status push, whichever is newer.
    pub reported: Option<Reported>,
    pub health: Health,
}

/// A command bridge's process, as the supervisor sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Process {
    /// Not running and not asked to: stopped, or never started.
    Idle,
    /// Asked to start; not spawned yet.
    Starting {
        since: Timestamp,
    },
    Running {
        since: Timestamp,
    },
    /// Ended unasked.
    Exited {
        exit: Exit,
        started_at: Timestamp,
        ended_at: Timestamp,
        /// `None`: it waits for the person (exit 78, a failed spawn).
        restart_at: Option<Timestamp>,
        last_lines: Vec<LogLine>,
    },
}

/// A state the bridge gave, by hello, status push or health answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reported {
    pub at: Timestamp,
    pub state: BridgeState,
    pub message: Option<String>,
    pub until: Option<Timestamp>,
}

/// Its health checks (SPEC §9.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// Failed in a row; 0 after a success.
    pub failures: u32,
    /// When the third failure in a row came.
    pub unreachable_since: Option<Timestamp>,
    /// The last answer, if any.
    pub last: Option<Reported>,
}

/// Three failures in a row make a bridge unreachable (SPEC §9.1).
pub const UNREACHABLE_AFTER: u32 = 3;

/// Where the bridge stands. `previous` is what this gave last time, for `since`.
pub fn status(facts: &Facts, previous: Option<&BridgeStatus>) -> BridgeStatus {
    let keep = |name: &str, since: Timestamp| -> armageddon_proto::Timestamp {
        match previous {
            Some(p) if p.name() == name => p.since(),
            _ => since.into(),
        }
    };
    if facts.removing {
        return BridgeStatus::Removing {
            since: keep("removing", facts.now),
        };
    }
    if !facts.enabled {
        return BridgeStatus::Stopped {
            since: keep("stopped", facts.now),
        };
    }
    if let Some(reason) = facts.blocked {
        return BridgeStatus::Blocked {
            since: keep("blocked", facts.now),
            reason,
        };
    }
    let hello_at = facts.hello.as_ref().map(|h| h.at);
    match &facts.process {
        Some(Process::Exited {
            exit,
            started_at,
            ended_at,
            restart_at,
            last_lines,
        }) => {
            return BridgeStatus::Exited {
                since: (*ended_at).into(),
                exit: *exit,
                started_at: (*started_at).into(),
                restart_at: restart_at.map(Into::into),
                said_hello: hello_at.is_some_and(|at| at >= *started_at),
                last_lines: last_lines.clone(),
            };
        }
        Some(Process::Idle) => {
            return BridgeStatus::Starting {
                since: keep("starting", facts.now),
            };
        }
        Some(Process::Starting { since }) => {
            return BridgeStatus::Starting {
                since: keep("starting", *since),
            };
        }
        Some(Process::Running { since }) if hello_at.is_none_or(|at| at < *since) => {
            return BridgeStatus::Starting {
                since: keep("starting", *since),
            };
        }
        Some(Process::Running { .. }) => {}
        None if hello_at.is_none() => {
            return BridgeStatus::Starting {
                since: keep("starting", facts.waiting_since),
            };
        }
        None => {}
    }
    if facts.health.failures >= UNREACHABLE_AFTER {
        return BridgeStatus::Unreachable {
            since: keep(
                "unreachable",
                facts.health.unreachable_since.unwrap_or(facts.now),
            ),
            failures: facts.health.failures,
        };
    }
    let reported = facts.reported.as_ref().or(facts.hello.as_ref());
    let own = match (reported, facts.health.last.as_ref()) {
        (Some(r), Some(h)) if h.at > r.at && (h.state, &h.message) != (r.state, &r.message) => h,
        (Some(r), _) => r,
        (None, Some(h)) => h,
        // A hello is there: `starting` above caught its absence.
        (None, None) => {
            return BridgeStatus::Starting {
                since: keep("starting", facts.now),
            };
        }
    };
    // Back from another state (unreachable, say), it starts with the fact that ended that one:
    // the newest of its own report, the other's start and the last health answer. A status is
    // recomputed on every fact, so ok → unreachable → ok has a fresh `since` each time.
    let from = match previous {
        Some(p) => [
            Some(own.at),
            Some(p.since().as_jiff()),
            facts.health.last.as_ref().map(|h| h.at),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(own.at),
        None => own.at,
    };
    own_state(own, |name| keep(name, from))
}

fn own_state(r: &Reported, since: impl Fn(&str) -> armageddon_proto::Timestamp) -> BridgeStatus {
    let message = r.message.clone();
    let until = r.until.map(Into::into);
    match r.state {
        BridgeState::Ok => BridgeStatus::Ok {
            since: since("ok"),
            message,
            until,
        },
        BridgeState::Degraded => BridgeStatus::Degraded {
            since: since("degraded"),
            message,
            until,
        },
        BridgeState::NeedsSettings => BridgeStatus::NeedsSettings {
            since: since("needs_settings"),
            message,
            until,
        },
        BridgeState::Error => BridgeStatus::Error {
            since: since("error"),
            message,
            until,
        },
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::bridges::SpawnFailure;

    use super::*;

    fn t(minute: u32) -> Timestamp {
        format!("2026-12-15T10:{minute:02}:00Z").parse().unwrap()
    }

    fn pt(minute: u32) -> armageddon_proto::Timestamp {
        t(minute).into()
    }

    fn said(at: u32, state: BridgeState, message: Option<&str>, until: Option<u32>) -> Reported {
        Reported {
            at: t(at),
            state,
            message: message.map(str::to_owned),
            until: until.map(t),
        }
    }

    /// A command bridge running since 10:01, whose hello came at 10:02 saying ok. Now is 10:30.
    fn base() -> Facts {
        Facts {
            now: t(30),
            enabled: true,
            removing: false,
            blocked: None,
            process: Some(Process::Running { since: t(1) }),
            waiting_since: t(0),
            hello: Some(said(2, BridgeState::Ok, None, None)),
            reported: Some(said(2, BridgeState::Ok, None, None)),
            health: Health::default(),
        }
    }

    fn url() -> Facts {
        Facts {
            process: None,
            ..base()
        }
    }

    fn exited(restart: Option<u32>) -> Process {
        Process::Exited {
            exit: Exit::Code { code: 2 },
            started_at: t(1),
            ended_at: t(20),
            restart_at: restart.map(t),
            last_lines: vec![],
        }
    }

    fn unreachable(mut f: Facts) -> Facts {
        f.health.failures = 3;
        f.health.unreachable_since = Some(t(25));
        f
    }

    fn ok(since: u32) -> BridgeStatus {
        BridgeStatus::Ok {
            since: pt(since),
            message: None,
            until: None,
        }
    }

    #[test]
    fn the_state_table() {
        let degraded_until = said(10, BridgeState::Degraded, Some("Rate-limited"), Some(40));
        let rows: Vec<(&str, Facts, BridgeStatus)> = vec![
            // Each state alone.
            ("running, hello: its own", base(), ok(2)),
            ("url with a hello", url(), ok(2)),
            (
                "removing",
                Facts {
                    removing: true,
                    enabled: false,
                    ..base()
                },
                BridgeStatus::Removing { since: pt(30) },
            ),
            (
                "disabled",
                Facts {
                    enabled: false,
                    ..base()
                },
                BridgeStatus::Stopped { since: pt(30) },
            ),
            (
                "blocked",
                Facts {
                    blocked: Some(BlockedReason::TokenMissing),
                    ..base()
                },
                BridgeStatus::Blocked {
                    since: pt(30),
                    reason: BlockedReason::TokenMissing,
                },
            ),
            (
                "exited, backing off, it had said hello",
                Facts {
                    process: Some(exited(Some(21))),
                    ..base()
                },
                BridgeStatus::Exited {
                    since: pt(20),
                    exit: Exit::Code { code: 2 },
                    started_at: pt(1),
                    restart_at: Some(pt(21)),
                    said_hello: true,
                    last_lines: vec![],
                },
            ),
            (
                "exited before its hello, waiting for the person",
                Facts {
                    process: Some(Process::Exited {
                        exit: Exit::SpawnFailed {
                            failure: SpawnFailure::NotFound,
                        },
                        started_at: t(5),
                        ended_at: t(5),
                        restart_at: None,
                        last_lines: vec![],
                    }),
                    ..base()
                },
                BridgeStatus::Exited {
                    since: pt(5),
                    exit: Exit::SpawnFailed {
                        failure: SpawnFailure::NotFound,
                    },
                    started_at: pt(5),
                    restart_at: None,
                    said_hello: false,
                    last_lines: vec![],
                },
            ),
            (
                "process asked to start",
                Facts {
                    process: Some(Process::Starting { since: t(29) }),
                    ..base()
                },
                BridgeStatus::Starting { since: pt(29) },
            ),
            (
                "running, its hello is from the last process",
                Facts {
                    process: Some(Process::Running { since: t(5) }),
                    ..base()
                },
                BridgeStatus::Starting { since: pt(5) },
            ),
            (
                "running, never said hello",
                Facts {
                    hello: None,
                    reported: None,
                    ..base()
                },
                BridgeStatus::Starting { since: pt(1) },
            ),
            (
                "idle command bridge",
                Facts {
                    process: Some(Process::Idle),
                    ..base()
                },
                BridgeStatus::Starting { since: pt(30) },
            ),
            (
                "url, never said hello",
                Facts {
                    hello: None,
                    reported: None,
                    ..url()
                },
                BridgeStatus::Starting { since: pt(0) },
            ),
            (
                "unreachable",
                unreachable(base()),
                BridgeStatus::Unreachable {
                    since: pt(25),
                    failures: 3,
                },
            ),
            (
                "two failures aren't unreachable",
                Facts {
                    health: Health {
                        failures: 2,
                        ..Health::default()
                    },
                    ..base()
                },
                ok(2),
            ),
            // Precedence: each over the next.
            (
                "removing over stopped",
                Facts {
                    removing: true,
                    enabled: false,
                    ..base()
                },
                BridgeStatus::Removing { since: pt(30) },
            ),
            (
                "stopped over blocked",
                Facts {
                    enabled: false,
                    blocked: Some(BlockedReason::KeyringUnavailable),
                    ..base()
                },
                BridgeStatus::Stopped { since: pt(30) },
            ),
            (
                "blocked over exited",
                Facts {
                    blocked: Some(BlockedReason::KeyringUnavailable),
                    process: Some(exited(Some(21))),
                    ..base()
                },
                BridgeStatus::Blocked {
                    since: pt(30),
                    reason: BlockedReason::KeyringUnavailable,
                },
            ),
            (
                "exited over unreachable",
                Facts {
                    process: Some(exited(None)),
                    ..unreachable(base())
                },
                BridgeStatus::Exited {
                    since: pt(20),
                    exit: Exit::Code { code: 2 },
                    started_at: pt(1),
                    restart_at: None,
                    said_hello: true,
                    last_lines: vec![],
                },
            ),
            (
                "starting over unreachable",
                Facts {
                    process: Some(Process::Running { since: t(5) }),
                    ..unreachable(base())
                },
                BridgeStatus::Starting { since: pt(5) },
            ),
            (
                "unreachable over its own error",
                Facts {
                    reported: Some(said(10, BridgeState::Error, Some("boom"), None)),
                    ..unreachable(url())
                },
                BridgeStatus::Unreachable {
                    since: pt(25),
                    failures: 3,
                },
            ),
            // Its own: the push over the older hello; health only when newer and different.
            (
                "a push after the hello",
                Facts {
                    reported: Some(degraded_until.clone()),
                    ..base()
                },
                BridgeStatus::Degraded {
                    since: pt(10),
                    message: Some("Rate-limited".into()),
                    until: Some(pt(40)),
                },
            ),
            (
                "a push with until, then a health answer that agrees: until kept",
                Facts {
                    reported: Some(degraded_until.clone()),
                    health: Health {
                        last: Some(said(29, BridgeState::Degraded, Some("Rate-limited"), None)),
                        ..Health::default()
                    },
                    ..base()
                },
                BridgeStatus::Degraded {
                    since: pt(10),
                    message: Some("Rate-limited".into()),
                    until: Some(pt(40)),
                },
            ),
            (
                "then one that disagrees: health's state, no until",
                Facts {
                    reported: Some(degraded_until.clone()),
                    health: Health {
                        last: Some(said(29, BridgeState::Ok, None, None)),
                        ..Health::default()
                    },
                    ..base()
                },
                ok(29),
            ),
            (
                "a disagreeing health answer older than the push changes nothing",
                Facts {
                    reported: Some(degraded_until),
                    health: Health {
                        last: Some(said(9, BridgeState::Ok, None, None)),
                        ..Health::default()
                    },
                    ..base()
                },
                BridgeStatus::Degraded {
                    since: pt(10),
                    message: Some("Rate-limited".into()),
                    until: Some(pt(40)),
                },
            ),
            (
                "the same state with another message is a disagreement",
                Facts {
                    health: Health {
                        last: Some(said(29, BridgeState::Ok, Some("3 scopes"), None)),
                        ..Health::default()
                    },
                    ..base()
                },
                BridgeStatus::Ok {
                    since: pt(29),
                    message: Some("3 scopes".into()),
                    until: None,
                },
            ),
            (
                "the daemon restarted: no push kept, the stored hello",
                Facts {
                    reported: None,
                    ..url()
                },
                ok(2),
            ),
            (
                "needs settings, from the hello",
                Facts {
                    hello: Some(said(
                        2,
                        BridgeState::NeedsSettings,
                        Some("Set a workspace"),
                        None,
                    )),
                    reported: None,
                    ..url()
                },
                BridgeStatus::NeedsSettings {
                    since: pt(2),
                    message: Some("Set a workspace".into()),
                    until: None,
                },
            ),
        ];
        for (name, facts, expected) in rows {
            assert_eq!(status(&facts, None), expected, "{name}");
        }
    }

    #[test]
    fn since_is_kept_while_the_state_stays() {
        let stopped = status(
            &Facts {
                enabled: false,
                ..base()
            },
            None,
        );
        let later = Facts {
            enabled: false,
            now: t(50),
            ..base()
        };
        assert_eq!(status(&later, Some(&stopped)).since(), pt(30));
        // Ok since 10:02; a newer push still saying ok keeps 10:02.
        let first = status(&base(), None);
        let again = Facts {
            reported: Some(said(20, BridgeState::Ok, Some("fine"), None)),
            ..base()
        };
        assert_eq!(
            status(&again, Some(&first)),
            BridgeStatus::Ok {
                since: pt(2),
                message: Some("fine".into()),
                until: None,
            }
        );
        // Another state: its own since.
        let degraded = Facts {
            reported: Some(said(20, BridgeState::Degraded, None, None)),
            ..base()
        };
        assert_eq!(status(&degraded, Some(&first)).since(), pt(20));
        // Unreachable at 10:25, then a health answer at 10:27: ok again, since 10:27, not the
        // hello's 10:02.
        let lost = status(&unreachable(base()), Some(&first));
        assert_eq!(lost.since(), pt(25));
        let mut back = base();
        back.health.last = Some(said(27, BridgeState::Ok, None, None));
        assert_eq!(status(&back, Some(&lost)), ok(27));
        // With no answer to go by, no earlier than the state it ends.
        assert_eq!(status(&base(), Some(&lost)), ok(25));
    }
}
