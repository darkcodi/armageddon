//! Bounded waits shared with the daemon's host tests.
#![allow(clippy::panic)]

use std::time::Duration;

/// How long any one wait in a test may take before the test fails.
pub const BOUND: Duration = Duration::from_secs(10);

/// Awaits `fut`, failing the test if it hasn't finished within [`BOUND`]: a test never
/// waits forever on a process or a channel.
pub async fn w<F: std::future::Future>(fut: F) -> F::Output {
    within(BOUND, "the call", fut).await
}

/// Awaits `fut`, failing the test with `what` if it takes longer than `limit`.
pub async fn within<F: std::future::Future>(limit: Duration, what: &str, fut: F) -> F::Output {
    match tokio::time::timeout(limit, fut).await {
        Ok(v) => v,
        Err(_) => panic!("{what} didn't finish within {limit:?}"),
    }
}
