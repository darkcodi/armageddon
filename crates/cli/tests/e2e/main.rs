//! M2's "done when" as integration tests (plan §5, M2): the daemon in-process on a test's own
//! folders, port and secrets, with the mock as its bridges. Each module is one claim; the
//! harness ends every process a test starts, even when it fails.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

// Ports from outside the ephemeral range, shared with the daemon's own tests.
#[path = "../../../daemon/tests/common/port.rs"]
mod port;

mod autonomy;
mod backoff;
mod backstop;
mod cards;
mod coder;
mod crashed;
mod dana;
#[cfg(target_os = "linux")]
mod decide;
mod dropped;
mod first_start;
mod focus_day;
mod found;
mod harness;
mod heard;
mod incident;
mod killed;
mod m4;
mod move_on_fix;
#[cfg(target_os = "linux")]
mod orphans;
mod private_mock;
mod relay;
mod reply;
mod requests;
mod review;
mod scan_run;
mod slept;
mod story;
mod unknown;
mod watched;
