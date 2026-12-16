//! M2's "done when" as integration tests (plan §5, M2): the daemon in-process on a test's own
//! folders, port and secrets, with the mock as its bridges. Each module is one claim; the
//! harness ends every process a test starts, even when it fails.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

// Ports from outside the ephemeral range, shared with the daemon's own tests.
#[path = "../../../daemon/tests/common/port.rs"]
mod port;

mod backoff;
mod backstop;
mod crashed;
mod first_start;
mod harness;
mod heard;
mod killed;
#[cfg(target_os = "linux")]
mod orphans;
mod requests;
mod scan_run;
mod slept;
mod story;
