//! Calls into the author's code: a panic in there ends that one call, never the task or the
//! answer that made it. [`guarded`] is for the async hooks the SDK's tasks run (`act`,
//! `configure`, `request`, `scan`); [`caught`] for the checks a handler runs. The panic's message is the author's
//! text, so it goes only where the panic hook puts it (stderr, the bridge's log), never into an
//! outcome or a status.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::task::Poll;

/// The call panicked.
#[derive(Debug)]
pub(crate) struct Panicked;

/// Runs `future` to its end, or until a poll of it panics.
pub(crate) async fn guarded<F: Future>(future: F) -> Result<F::Output, Panicked> {
    let mut future = std::pin::pin!(future);
    // Nothing of the future is used after it panicked: it is dropped right away.
    std::future::poll_fn(move |cx| {
        match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(Err(Panicked)),
        }
    })
    .await
}

/// Runs `check`, or says it panicked.
pub(crate) fn caught<T>(check: impl FnOnce() -> T) -> Result<T, Panicked> {
    catch_unwind(AssertUnwindSafe(check)).map_err(|_| Panicked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panic_ends_the_call_and_the_caller_goes_on() {
        // The hook prints this one to the test's output: the hook is the whole binary's.
        let panicked = guarded(async {
            tokio::task::yield_now().await;
            panic!("the author's words");
        })
        .await;
        assert!(panicked.is_err());
        assert_eq!(guarded(async { 7 }).await.unwrap(), 7);
    }
}
