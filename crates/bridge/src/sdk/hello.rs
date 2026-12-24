//! Saying hello (SPEC §7.4, §7.5, §8.1): at start, after every change, and whenever the daemon
//! asks for it with `409 hello_required`. Until a hello is accepted, nothing is pushed.

use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::error::from_slice;
use armageddon_proto::{ErrorCode, HelloResponse, StatusPush};

use super::bridge::{Bridge, Configured, Ctx};
use super::daemon::Answer;
use super::guard::{Panicked, guarded};
use super::push::Backoff;
use super::shared::{Shared, Trigger};
use crate::Pacer;

/// How long a refused hello, or a refused token, waits before trying again (SPEC §17.1).
pub(crate) const REFUSED_RETRY: Duration = Duration::from_secs(60);

/// What one attempt came to.
enum Sent {
    Accepted,
    /// Try again after this long, or as soon as something changes.
    Wait(Duration),
    /// Don't try again until something changes: the hello itself is invalid.
    Hold,
}

/// Configures the bridge when asked, then says hello until one is accepted.
pub(crate) async fn announcer<B: Bridge>(shared: Arc<Shared>, bridge: Arc<B>) {
    let ctx = Ctx::new(shared.clone());
    let mut trigger = shared.trigger.subscribe();
    let mut done = Trigger::default();
    let mut owe_hello = false;
    let mut backoff = Backoff::default();
    loop {
        let want = *trigger.borrow_and_update();
        if want.configure > done.configure {
            done.configure = want.configure;
            // What configure makes is of the hello that follows it: nothing is pushed until
            // that hello is accepted, or the daemon would read it against the one before
            // (a scope it doesn't declare yet). The outbox keeps it until then.
            shared.gate.send_replace(false);
            let configured = match shared.settings.current() {
                Ok(settings) => match guarded(bridge.configure(&settings, &ctx)).await {
                    Ok(configured) => configured,
                    Err(Panicked) => {
                        shared
                            .log
                            .error("configure panicked; it runs again at the next change");
                        Configured::error("The bridge failed while configuring")
                    }
                },
                Err(e) => {
                    shared.log.error(format!("the settings can't be read: {e}"));
                    Configured::error("The bridge's settings can't be read")
                }
            };
            shared.set_configured(configured);
            owe_hello = true;
            continue;
        }
        if owe_hello || want.hello > done.hello {
            let wait = match send(&shared, &mut backoff).await {
                Sent::Accepted => {
                    done.hello = want.hello;
                    owe_hello = false;
                    continue;
                }
                Sent::Wait(duration) => Some(duration),
                Sent::Hold => None,
            };
            let go_on = match wait {
                Some(duration) => {
                    tokio::select! {
                        () = shared.clock.sleep(duration) => true,
                        changed = trigger.changed() => changed.is_ok(),
                    }
                }
                None => trigger.changed().await.is_ok(),
            };
            if !go_on {
                return;
            }
            continue;
        }
        if trigger.changed().await.is_err() {
            return;
        }
    }

    // One hello, and what its answer means.
    async fn send(shared: &Shared, backoff: &mut Backoff) -> Sent {
        let hello = match shared.hello() {
            Ok(hello) => hello,
            Err(problems) => {
                for problem in &problems {
                    shared.log.error(refusal_line(problem));
                }
                shared.set_hello_refused(problems.first().map(|p| p.message.clone()));
                shared.gate.send_replace(false);
                return Sent::Hold;
            }
        };
        let told = StatusPush {
            state: hello.state,
            message: hello.message.clone(),
            until: None,
        };
        let body = match serde_json::to_vec(&hello) {
            Ok(body) => body,
            Err(e) => {
                shared.log.error(format!("hello can't be encoded: {e}"));
                return Sent::Hold;
            }
        };
        match shared.daemon.post("/v1/hello", body).await {
            Answer::Done(body) => {
                match from_slice::<HelloResponse>(body.as_deref().unwrap_or_default()) {
                    Ok(response) => {
                        for warning in &response.warnings {
                            shared.log.warn(format!(
                                "hello: {}: {}",
                                warning.code.as_str(),
                                warning.message
                            ));
                        }
                    }
                    Err(e) => shared.log.warn(format!(
                        "hello was accepted, but its answer is unreadable: {e}"
                    )),
                }
                shared.log.info(format!(
                    "hello accepted: {}, {} scopes",
                    hello.state,
                    hello.scopes.len()
                ));
                shared.set_auth_failed(false);
                shared.set_hello_refused(None);
                shared.told(told);
                shared.gate.send_replace(true);
                backoff.reset();
                Sent::Accepted
            }
            Answer::Unauthorized => {
                shared.set_auth_failed(true);
                shared.gate.send_replace(false);
                Sent::Wait(REFUSED_RETRY)
            }
            Answer::Refused { status, error } => {
                if error.code == ErrorCode::InvalidHello && !error.problems.is_empty() {
                    for problem in &error.problems {
                        shared.log.error(format!(
                            "the daemon refused hello: {}: {}",
                            problem.path, problem.message
                        ));
                    }
                } else {
                    shared
                        .log
                        .error(format!("the daemon refused hello ({status}): {error}"));
                }
                let first = error.problems.first().map_or_else(
                    || error.message.clone(),
                    |p| format!("{}: {}", p.path, p.message),
                );
                shared.set_hello_refused(Some(first));
                shared.gate.send_replace(false);
                Sent::Wait(REFUSED_RETRY)
            }
            Answer::HelloRequired => Sent::Wait(backoff.next()),
            Answer::Retry { why, after } => {
                shared.log.warn(format!("hello: {why}; trying again"));
                Sent::Wait(after.unwrap_or_else(|| backoff.next()))
            }
        }
    }
}

/// The log line for one problem of the bridge's own hello, which it refuses to send.
fn refusal_line(problem: &armageddon_proto::Problem) -> String {
    format!(
        "{}{}: {}",
        crate::HELLO_REFUSED,
        problem.path,
        problem.message
    )
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    /// `armctl bridge check` ends its wait for a hello on these words.
    #[test]
    fn the_refusal_of_its_own_hello_reads_as_the_checker_waits_for() {
        let problem = armageddon_proto::Problem::new(
            "scopes[0].label",
            "holds U+202E, which hides or reorders what is shown",
        );
        assert_eq!(
            refusal_line(&problem),
            "hello is invalid: scopes[0].label: holds U+202E, which hides or reorders what is \
             shown"
        );
    }
}
