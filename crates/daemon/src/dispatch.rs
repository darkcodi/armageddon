//! The lifetime of a published sender and, for commands, one child process.
//! The last check and first HTTP poll are one operation with respect to
//! retirement. No guard crosses a suspension, and an in-flight call keeps
//! its actual answer even when its sender retires.

use std::future::{pending, poll_fn};
use std::task::Poll;
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Lifetime(watch::Sender<bool>);

impl Lifetime {
    pub(crate) fn new() -> Self {
        Self(watch::Sender::new(true))
    }

    pub(crate) fn retire(&self) {
        self.0.send_replace(false);
    }

    pub(crate) fn live(&self) -> bool {
        *self.0.borrow()
    }

    async fn retired(&self) {
        let mut listener = self.0.subscribe();
        let _ = listener.wait_for(|live| !*live).await;
    }
}

#[derive(Clone)]
pub(crate) struct Authority {
    declaration: Lifetime,
    process: Option<Lifetime>,
}

impl Authority {
    pub(crate) fn new(process: Option<Lifetime>) -> Self {
        Self {
            declaration: Lifetime::new(),
            process,
        }
    }

    pub(crate) fn live(&self) -> bool {
        self.declaration.live() && self.process.as_ref().is_none_or(Lifetime::live)
    }

    pub(crate) fn replace(&mut self) {
        self.declaration.retire();
        self.declaration = Lifetime::new();
    }

    pub(crate) fn retire(&self) {
        self.declaration.retire();
    }

    pub(crate) async fn retired(&self) {
        tokio::select! {
            () = self.declaration.retired() => {},
            () = async {
                match &self.process {
                    Some(run) => run.retired().await,
                    None => pending().await,
                }
            } => {}
        }
    }

    pub(crate) async fn start<T>(
        &self,
        began: &mut bool,
        request: impl Future<Output = T>,
    ) -> Option<T> {
        let mut request = std::pin::pin!(request);
        poll_fn(|cx| {
            if *began {
                return request.as_mut().poll(cx).map(Some);
            }
            // Only these two independent watch guards participate. In particular
            // no Links, supervisor or writer lock is held while polling HTTP.
            let declaration = self.declaration.0.borrow();
            let process = self.process.as_ref().map(|run| run.0.borrow());
            if !*declaration || process.as_deref() == Some(&false) {
                return Poll::Ready(None);
            }
            *began = true;
            request.as_mut().poll(cx).map(Some)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn retirement_at_first_poll_blocks_only_requests_that_have_not_begun() {
        for command in [false, true] {
            let process = command.then(Lifetime::new);
            let sender = Authority::new(process.clone());
            let mut began = false;
            let mut polled = false;
            let released = Cell::new(false);
            {
                let request = poll_fn(|_| {
                    polled = true;
                    if released.get() {
                        Poll::Ready(7)
                    } else {
                        Poll::Pending
                    }
                });
                let answer = sender.start(&mut began, request);
                tokio::pin!(answer);
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(answer.as_mut().poll(&mut cx).is_pending());
                match process {
                    Some(child) => child.retire(),
                    None => sender.retire(),
                }
                released.set(true);
                assert_eq!(answer.await, Some(7));
            }
            assert!(began && polled);
            let mut later = false;
            let answer = sender.start(&mut later, async { 8 }).await;
            assert_eq!(answer, None);
            assert!(!later);
        }
    }
}
