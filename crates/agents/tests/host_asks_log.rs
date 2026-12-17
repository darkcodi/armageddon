//! The host's ask log, on its own: tracing caches which callsites a subscriber wants across
//! threads, so a subscriber set for one test races the binary's other tests that log the same
//! lines with none.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "asks_suite/world.rs"]
mod asks_world;
mod common;

mod store_under_test {
    use armageddon_agents::host::memory::{MemoryStore, Watched};

    pub type TestStore = Watched<MemoryStore>;
}

use armageddon_agents::host::transcript;
use asks_world::*;

#[derive(Clone, Default)]
struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn with(&self, words: &str) -> usize {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|l| l.contains(words))
            .count()
    }
}

/// Your answer reaches the task, and Claude Code withdraws the request while the store takes
/// it. The store says answered: that is what you did. Claude Code gets nothing, its call's
/// row says it didn't run, and the debug log says the answer wasn't sent.
#[tokio::test]
async fn an_answer_the_store_took_as_claude_code_withdrew_the_request_is_never_sent() {
    use tracing_subscriber::util::SubscriberInitExt;
    let lines = Lines::default();
    let log = lines.clone();
    let _log = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || log.clone())
        .finish()
        .set_default();
    let gate = Gate::default();
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash_no_wait("cargo test -p x"),
        Step::Gate(gate.clone()),
        Step::Emit(AgentEvent::PermissionCancelled {
            request_id: request(1),
        }),
        tool_done(1, true),
        result("ok"),
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;

    // The answer reaches the task first: the store is taking it.
    let (reached, go) = x.store.hold_next("answer_ask");
    let host = x.host.clone();
    let (a, at) = (ask.clone(), x.wall_now());
    let answering = tokio::spawn(async move {
        host.answer_permission(&a, PermissionChoice::AllowOnce, at)
            .await
    });
    w(reached.notified()).await;
    // Claude Code withdraws the request meanwhile; the driver takes it from its book.
    gate.open();
    within(BOUND, "the driver to take the request", async {
        while lines.with("Claude Code withdrew a permission request") == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    go.notify_one();
    w(answering).await.unwrap().unwrap();

    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(
        x.row(&ask).await.state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::AllowOnce),
            at,
        }
    );
    assert!(x.answered().is_empty(), "{:?}", x.answered());
    match &x.tool_rows(&id)[..] {
        [EntryWhat::Tool { outcome, .. }] => {
            assert_eq!(outcome, &Some(transcript::outcome(true)));
        }
        rows => panic!("{rows:?}"),
    }
    assert_eq!(lines.with("nothing was sent"), 1);
    assert_eq!(x.ask_entries(&id)[0].id, ask);
}
