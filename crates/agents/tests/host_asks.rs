//! A run's permission requests, kept in the store by its session's task: each kept before it
//! is shown, each answer kept before Claude Code hears it, and Claude Code told only what the
//! store holds, whatever the store refuses on the way.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod asks_world;
mod common;

use asks_world::*;

fn names(state: &SessionState) -> Option<AskId> {
    match state {
        SessionState::NeedsYou { ask } => Some(ask.id.clone()),
        _ => None,
    }
}

fn count(calls: &[&str], name: &str) -> usize {
    calls.iter().filter(|c| **c == name).count()
}

fn deny(message: &str) -> PermissionAnswer {
    PermissionAnswer::Deny {
        message: message.into(),
    }
}

// ---------------------------------------------------------------- shown and answered

#[tokio::test]
async fn a_request_is_kept_before_it_is_shown_and_the_answer_before_claude_code_hears_it() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash("cargo test -p x"),
        tool_done(1, false),
        result("ok"),
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    let row = x.row(&ask).await;
    assert_eq!(row.state, AskState::Waiting);
    let AskWhat::Permission(p) = &row.what else {
        panic!("{:?}", row.what)
    };
    assert_eq!(
        p.call,
        Call::Bash {
            command: "cargo test -p x".into(),
            blocked_path: None,
            reason: None,
        }
    );
    // Its run is open, and it waits: the bar shows it, and no entry yet.
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_none()));
    assert!(x.ask_entries(&id).is_empty());

    // The store holds the answer before Claude Code hears it.
    let (reached, go) = x.store.hold_next("answer_ask");
    let host = x.host.clone();
    let (a, at) = (ask.clone(), x.wall_now());
    let answering = tokio::spawn(async move {
        host.answer_permission(&a, PermissionChoice::AllowOnce, at)
            .await
    });
    w(reached.notified()).await;
    assert!(x.answered().is_empty());
    go.notify_one();
    w(answering).await.unwrap().unwrap();
    x.waits_for("Claude Code to hear the answer", || {
        !x.answered().is_empty()
    })
    .await;
    assert_eq!(x.answered(), [(request(1), PermissionAnswer::AllowOnce)]);

    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    let entries = x.ask_entries(&id);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, ask);
    assert!(matches!(
        entries[0].state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::AllowOnce),
            ..
        }
    ));
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_some()));
}

#[tokio::test]
async fn always_allow_makes_its_rule_and_the_next_matching_call_is_allowed_by_it() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash("cargo test -p x"),
        tool_done(1, false),
        bash_call(2, "cargo test -q"),
        bash("cargo test -q"),
        tool_done(2, false),
        result("ok"),
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.answer(&ask, PermissionChoice::AlwaysAllow).await.unwrap();
    x.at_rest(&id).await;
    assert_eq!(
        x.answered(),
        [
            (request(1), PermissionAnswer::AllowOnce),
            (request(2), PermissionAnswer::AllowOnce)
        ]
    );
    let rules = x.store.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        (rules[0].workstream.clone(), rules[0].role),
        (ws(), Role::Coder)
    );
    // Asked once: the second was the rule's, kept answered, and never needed you.
    let needed = x.store.states(&id).iter().filter_map(names).count();
    assert_eq!(needed, 1);
    let entries = x.ask_entries(&id);
    assert_eq!(entries.len(), 2);
    assert!(matches!(
        entries[0].state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::AlwaysAllow),
            ..
        }
    ));
    assert!(matches!(
        entries[1].state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::AllowOnce),
            ..
        }
    ));
    assert!(!entries[1].needs_you);
}

#[tokio::test]
async fn two_requests_wait_and_the_session_names_the_oldest_until_each_is_answered() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p a"),
        bash_no_wait("cargo test -p a"),
        bash_call(2, "cargo build"),
        bash("cargo build"),
        tool_done(1, false),
        tool_done(2, true),
        result("ok"),
    ]])])
    .await;
    let id = x.start().await;
    let first = x.needs_you(&id).await;
    x.waits_for("both asks to wait", || {
        x.store.asks().iter().filter(|a| a.needs_you).count() == 2
    })
    .await;
    assert_eq!(names(&x.state(&id)), Some(first.clone()));
    let second = x
        .store
        .asks()
        .into_iter()
        .find(|a| a.id != first)
        .unwrap()
        .id;

    x.answer(&first, PermissionChoice::AllowOnce).await.unwrap();
    assert_eq!(names(&x.state(&id)), Some(second.clone()));
    x.answer(&second, PermissionChoice::Deny).await.unwrap();
    assert!(matches!(x.state(&id), SessionState::Working { .. }));
    x.at_rest(&id).await;
    assert_eq!(
        x.answered(),
        [
            (request(1), PermissionAnswer::AllowOnce),
            (request(2), deny(armageddon_agents::permissions::DENIED))
        ]
    );
    let entries: Vec<AskId> = x.ask_entries(&id).into_iter().map(|r| r.id).collect();
    assert_eq!(entries, [first, second]);
}

#[tokio::test]
async fn a_call_beside_a_waiting_request_leaves_the_session_needing_you() {
    let gate = Gate::default();
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p a"),
        bash_no_wait("cargo test -p a"),
        Step::Emit(AgentEvent::ToolCall {
            id: "toolu-9".into(),
            name: "Read".into(),
            input: json!({"file_path": "/x"}),
        }),
        Step::Gate(gate.clone()),
        tool_done(9, false),
        Step::Hang,
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.waits_for("the second call's row", || {
        x.store.record(&id).is_some_and(|r| r.open_tools.len() == 2)
    })
    .await;
    gate.open();
    x.waits_for("the second call to end", || {
        x.store.record(&id).is_some_and(|r| r.open_tools.len() == 1)
    })
    .await;
    // Moving it would withdraw the request in the store while Claude Code waits on it.
    assert_eq!(names(&x.state(&id)), Some(ask.clone()));
    let after: Vec<SessionState> = x
        .store
        .states(&id)
        .into_iter()
        .skip_while(|s| names(s).is_none())
        .collect();
    assert!(
        after.iter().all(|s| names(s) == Some(ask.clone())),
        "{after:?}"
    );
    x.answer(&ask, PermissionChoice::AllowOnce).await.unwrap();
    assert!(matches!(x.state(&id), SessionState::Working { .. }));
    w(x.host.stop(&id)).await.unwrap();
}

// ---------------------------------------------------------------- ended without you

#[tokio::test]
async fn an_expired_request_is_denied_and_a_later_answer_hears_when() {
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash("cargo test -p x"),
            tool_done(1, true),
            result("ok"),
        ]])],
        MemoryStore::default(),
        Duration::from_millis(50),
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.waits_for("the expiry", || !x.answered().is_empty()).await;
    assert_eq!(x.answered(), [(request(1), deny(EXPIRED))]);
    let AskState::Expired { at } = x.row(&ask).await.state else {
        panic!()
    };
    assert_eq!(
        x.answer(&ask, PermissionChoice::AllowOnce).await,
        Err(HostError::AskEnded {
            state: AskState::Expired { at }
        })
    );
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(x.ask_entries(&id)[0].state, AskState::Expired { at });
    assert_eq!(x.answered().len(), 1);
}

#[tokio::test]
async fn an_expiry_the_store_refuses_is_tried_again_and_the_prompt_waits_meanwhile() {
    let store = MemoryStore::default();
    store.refuse_next("expire_ask", 1);
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash("cargo test -p x"),
            tool_done(1, true),
            result("ok"),
        ]])],
        store,
        Duration::from_millis(50),
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.at_rest(&id).await;
    // Denied once, by the retry the store took: never before it did.
    assert_eq!(count(&x.store.calls(), "expire_ask"), 2);
    assert_eq!(x.answered(), [(request(1), deny(EXPIRED))]);
    assert!(matches!(x.row(&ask).await.state, AskState::Expired { .. }));
}

#[tokio::test]
async fn an_answer_while_the_expiry_is_refused_is_sent_and_never_denied() {
    let store = MemoryStore::default();
    store.refuse_next("expire_ask", usize::MAX);
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash("cargo test -p x"),
            tool_done(1, false),
            result("ok"),
        ]])],
        store,
        Duration::from_millis(30),
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.waits_for("an expiry refused", || {
        count(&x.store.calls(), "expire_ask") >= 2
    })
    .await;
    x.answer(&ask, PermissionChoice::AllowOnce).await.unwrap();
    x.at_rest(&id).await;
    assert_eq!(x.answered(), [(request(1), PermissionAnswer::AllowOnce)]);
    assert!(matches!(x.row(&ask).await.state, AskState::Answered { .. }));
}

#[tokio::test]
async fn a_request_claude_code_withdraws_leaves_the_session_working() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash_cancelled_after("cargo test -p x", Duration::from_millis(50)),
        tool_done(1, true),
        result("ok"),
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    let AskState::Withdrawn { at } = x.row(&ask).await.state else {
        panic!()
    };
    assert_eq!(
        x.answer(&ask, PermissionChoice::AllowOnce).await,
        Err(HostError::AskEnded {
            state: AskState::Withdrawn { at }
        })
    );
    assert!(x.answered().is_empty());
    assert_eq!(x.ask_entries(&id)[0].state, AskState::Withdrawn { at });
    // Withdrawn by its own call, before the run's end: the session worked on.
    let states = x.store.states(&id);
    let i = states.iter().position(|s| names(s).is_some()).unwrap();
    assert!(matches!(states[i + 1], SessionState::Working { .. }));
}

#[tokio::test]
async fn a_withdrawal_the_store_refuses_is_tried_again_and_an_answer_meanwhile_hears_it_withdrawn()
{
    let store = MemoryStore::default();
    store.refuse_next("withdraw_ask", usize::MAX);
    let gate = Gate::default();
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash_cancelled_after("cargo test -p x", Duration::from_millis(30)),
            Step::Gate(gate.clone()),
            tool_done(1, true),
            result("ok"),
        ]])],
        store,
        HOUR,
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    x.waits_for("a withdrawal refused", || {
        count(&x.store.calls(), "withdraw_ask") >= 2
    })
    .await;
    // Still waiting in the store, but Claude Code withdrew it: refused as withdrawn, when it
    // was.
    assert_eq!(x.row(&ask).await.state, AskState::Waiting);
    let at = x.wall_now();
    assert_eq!(
        x.answer(&ask, PermissionChoice::AllowOnce).await,
        Err(HostError::AskEnded {
            state: AskState::Withdrawn { at }
        })
    );
    x.store.refuse_next("withdraw_ask", 0);
    x.until(&id, |s| matches!(s, SessionState::Working { .. }))
        .await;
    assert_eq!(x.row(&ask).await.state, AskState::Withdrawn { at });
    gate.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert!(x.answered().is_empty());
    assert_eq!(x.ask_entries(&id)[0].state, AskState::Withdrawn { at });
}

#[tokio::test]
async fn a_request_that_cant_be_kept_is_denied_at_once_and_the_session_works_on() {
    let store = MemoryStore::default();
    store.refuse_next("ask", 1);
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash("cargo test -p x"),
            tool_done(1, true),
            result("ok"),
        ]])],
        store,
        HOUR,
    )
    .await;
    let id = x.start().await;
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(x.answered(), [(request(1), deny(NOT_SHOWN))]);
    assert!(x.store.states(&id).iter().all(|s| names(s).is_none()));
    assert!(x.store.asks().is_empty());
}

// ---------------------------------------------------------------- the session's commands

#[tokio::test]
async fn a_message_while_a_request_waits_is_refused_and_stop_withdraws_it() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash("cargo test -p x"),
        Step::Hang,
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    assert_eq!(
        w(x.host.message(&id, "and the docs?")).await,
        Err(HostError::Conflict("answer its request first, or Stop"))
    );
    w(x.host.stop(&id)).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert_eq!(x.ask_entries(&id)[0].id, ask);
    assert!(x.answered().is_empty());
    let run = &x.store.runs()[0];
    assert_eq!(
        run.outcome,
        Some(armageddon_agents::host::RunOutcome::Stopped)
    );
}

#[tokio::test]
async fn a_runs_end_the_store_refuses_is_tried_again_until_it_lands() {
    let store = MemoryStore::default();
    store.refuse_next("end_run", usize::MAX);
    let x = world_with(vec![turns(vec![vec![result("ok")]])], store, HOUR).await;
    let id = x.start().await;
    x.waits_for("the run's end refused twice", || {
        count(&x.store.calls(), "end_run") >= 2
    })
    .await;
    // The task keeps its run's end, and answers each command with the store's failure.
    assert!(matches!(
        w(x.host.message(&id, "more")).await,
        Err(HostError::Store(StoreError::Failed(_)))
    ));
    assert_eq!(x.host.tasks().0, 1);
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_none()));
    x.store.refuse_next("end_run", 0);
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_some()));
}

// ---------------------------------------------------------------- the restart

#[tokio::test]
async fn a_restart_withdraws_the_request_and_resumes_the_session() {
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        bash("cargo test -p x"),
        Step::Hang,
    ]])])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    // What a daemon that died here leaves.
    let left = x.store.copy();
    let y = world_with(vec![turns(vec![vec![result("resumed")]])], left, HOUR).await;
    assert_eq!(y.at_rest(&id).await.state, SessionState::Idle);
    assert!(matches!(
        y.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert_eq!(y.ask_entries(&id)[0].id, ask);
    let runs = y.store.runs();
    assert_eq!(
        runs[0].outcome,
        Some(armageddon_agents::host::RunOutcome::Interrupted)
    );
    assert!(runs.iter().all(|r| r.ended_at.is_some()));
    assert_eq!(runs.len(), 2);
    w(x.host.stop(&id)).await.unwrap();
}

/// A request that comes as the run stops is still kept and ended: the task reads its run's
/// requests while it stops, so a driver waiting to show one never waits on a task that has
/// stopped reading. The order is likely, not certain: the fake reads the Stop only once its
/// gate is open, so nothing shows that the task is stopping before the request comes. Late,
/// the test takes the ordinary path (shown, then stopped), and still passes.
#[tokio::test]
async fn a_request_that_comes_as_the_run_stops_is_kept_and_withdrawn() {
    let gate = Gate::default();
    let x = world(vec![turns(vec![vec![
        bash_call(1, "cargo test -p x"),
        Step::Gate(gate.clone()),
        bash("cargo test -p x"),
        Step::Hang,
    ]])])
    .await;
    let id = x.start().await;
    x.waits_for("the call's row", || {
        x.store.record(&id).is_some_and(|r| r.open_tools.len() == 1)
    })
    .await;
    let host = x.host.clone();
    let stop_id = id.clone();
    let stopping = tokio::spawn(async move { host.stop(&stop_id).await });
    // The task is stopping the process, which is at the gate: the request comes next.
    tokio::time::sleep(Duration::from_millis(20)).await;
    gate.open();
    w(stopping).await.unwrap().unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    let asks = x.store.asks();
    assert_eq!(asks.len(), 1);
    assert!(matches!(asks[0].state, AskState::Withdrawn { .. }));
    assert_eq!(x.ask_entries(&id).len(), 1);
    assert!(x.answered().is_empty());
}

/// A withdrawal the store keeps refusing is resolved by the run's end: withdrawn in that
/// write, and into the transcript once.
#[tokio::test]
async fn a_runs_end_withdraws_what_its_withdrawal_couldnt() {
    let store = MemoryStore::default();
    store.refuse_next("withdraw_ask", usize::MAX);
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash("cargo test -p x"),
            Step::Hang,
        ]])],
        store,
        HOUR,
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    w(x.host.stop(&id)).await.unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Stopped);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    let entries = x.ask_entries(&id);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, ask);
    assert!(count(&x.store.calls(), "withdraw_ask") >= 1);
}

/// Claude Code withdraws the request as its turn ends well, and the store keeps refusing
/// the withdrawal: the run rests all the same, the session working first (needing you never
/// rests), and that move withdraws the ask.
#[tokio::test]
async fn a_run_that_ends_well_while_its_withdrawal_is_refused_rests() {
    let store = MemoryStore::default();
    store.refuse_next("withdraw_ask", usize::MAX);
    let x = world_with(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash_cancelled_after("cargo test -p x", Duration::from_millis(30)),
            tool_done(1, true),
            result("ok"),
        ]])],
        store,
        HOUR,
    )
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    let entries = x.ask_entries(&id);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, ask);
    assert!(x.answered().is_empty());
    assert!(count(&x.store.calls(), "withdraw_ask") >= 1);
}

/// A withdrawal the store refuses waits 5 s, doubling, until it lands; the next refusal in
/// the same run is a new episode, and waits 5 s again.
#[tokio::test(start_paused = true)]
async fn each_episode_of_refused_withdrawals_starts_at_the_first_wait() {
    let store = MemoryStore::default();
    store.refuse_next("withdraw_ask", 3);
    let (gate, held) = (Gate::default(), Gate::default());
    let x = world_backoff(
        vec![turns(vec![vec![
            bash_call(1, "cargo test -p x"),
            bash_cancelled_after("cargo test -p x", Duration::from_secs(1)),
            tool_done(1, true),
            Step::Gate(gate.clone()),
            bash_call(2, "cargo test -q"),
            bash_cancelled_after("cargo test -q", Duration::from_secs(1)),
            // The run stays until the retry lands: its end would withdraw the ask itself.
            Step::Gate(held.clone()),
            tool_done(2, true),
            result("ok"),
        ]])],
        store,
        HOUR,
        Backoff::default(),
    )
    .await;
    let id = x.start().await;
    let first = x.needs_you(&id).await;
    within(Duration::from_secs(120), "the first withdrawal", async {
        while !matches!(x.row(&first).await.state, AskState::Withdrawn { .. }) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    let at = x.store.calls_at("withdraw_ask");
    let gaps: Vec<u64> = at.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
    assert_eq!(gaps, [5, 10, 20]);

    x.store.refuse_next("withdraw_ask", 1);
    gate.open();
    within(Duration::from_secs(120), "the second withdrawal", async {
        while x.store.asks().len() < 2
            || x.store.asks().iter().any(|a| a.needs_you)
            || x.store.asks().iter().any(|a| a.state == AskState::Waiting)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    held.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    let at = x.store.calls_at("withdraw_ask");
    assert_eq!(at.len(), 6);
    assert_eq!((at[5] - at[4]).as_secs(), 5);
    assert!(x.answered().is_empty());
}
