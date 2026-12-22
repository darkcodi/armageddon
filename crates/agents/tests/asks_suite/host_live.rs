//! A terminal is a second driver. No installed Claude or app is used here.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::world::*;
use armageddon_agents::mcp::endpoint::End;
use armageddon_proto::local_api::agents::live::LiveHandover;
use armageddon_proto::local_api::ids::LiveId;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

fn replies() -> Script {
    turns(vec![vec![result("ok")]])
}
fn hanging() -> Script {
    turns(vec![vec![Step::Hang]])
}
fn arg<'a>(offer: &'a LiveHandover, key: &str) -> &'a str {
    &offer.args.windows(2).find(|p| p[0] == key).unwrap()[1]
}

fn child() -> tokio::process::Child {
    // A direct child that exits on stdin EOF. Only its kernel pid and
    // parent relationship matter to live_started.
    tokio::process::Command::new("/bin/cat")
        .env_clear()
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn running(x: &World) -> HostSessionId {
    let id = x.start().await;
    x.waits_for("driver ready", || !x.sent().is_empty()).await;
    id
}

fn other() -> LiveId {
    "live_01JFZ000000000000000000ABC".try_into().unwrap()
}

#[tokio::test]
async fn park_resume_and_hand_back_keep_the_conversation_and_only_one_driver() {
    let x = world(vec![hanging(), replies()]).await;
    let id = running(&x).await;
    let first = x.store.record(&id).unwrap();
    let (connect, end) = x.launcher.terminal_next();
    let hand = w(x.host.open_live(&id)).await.unwrap();
    let live = &hand.live;
    assert!(matches!(x.state(&id),SessionState::Live{live:l,..} if &l==live));
    assert_eq!(x.store.runs()[0].outcome, Some(RunOutcome::Parked));
    assert_eq!(x.store.runs().len(), 2);
    assert!(x.actions().contains(&HostAction::Interrupted));
    assert!(x.actions().contains(&HostAction::Stopped));
    assert_eq!(x.sent(), ["FIRST"]);
    assert_eq!(x.store.record(&id).unwrap().running_since, None);
    let (old, tools) = x.run_tools(0);
    assert!(tools.run(&old).await.is_none());
    hand.check().unwrap();
    assert_eq!(hand.program, "/fake/claude");
    assert_eq!(Path::new(&hand.cwd), first.setup.cwd);
    assert_eq!(arg(&hand, "--resume"), first.claude.as_str());
    assert_eq!(arg(&hand, "--model"), first.model);
    assert_eq!(arg(&hand, "--permission-mode"), "manual");
    assert!(arg(&hand, "--tools").contains("Bash"));
    for flag in ["--setting-sources", "--strict-mcp-config", "--autocompact"] {
        assert!(hand.args.iter().any(|a| a == flag), "{flag}");
    }
    for gone in ["--restricted", "--disable-slash-commands"] {
        assert!(!hand.args.iter().any(|a| a == gone), "{gone}");
    }
    let wire = serde_json::to_string(&hand).unwrap();
    assert!(!wire.contains(x.launcher.secret()));
    assert!(!wire.contains("PRIVATE_TOKEN"));
    assert!(!wire.contains("--permission-prompt-tool"));
    let config = Path::new(arg(&hand, "--mcp-config"));
    let settings = Path::new(arg(&hand, "--settings"));
    assert_eq!(
        config.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        config
            .parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        settings.metadata().unwrap().permissions().mode() & 0o777,
        0o400
    );
    assert_eq!(
        settings
            .parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o500
    );
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains(x.launcher.secret())
    );
    let hooks = std::fs::read_to_string(settings).unwrap();
    assert!(!hooks.contains(x.launcher.secret()));
    assert!(hooks.contains("PreToolUse"));

    let mut app_child = child();
    let pid = app_child.id().unwrap();
    let app = std::process::id();
    assert!(matches!(
        w(x.host.live_started(&id, live, 1, app)).await,
        Err(HostError::Invalid(_))
    ));
    for (l, parent) in [(&other(), app), (live, pid)] {
        assert!(matches!(
            w(x.host.live_started(&id, l, pid, parent)).await,
            Err(HostError::Conflict(_))
        ));
    }
    w(x.host.live_started(&id, live, pid, app)).await.unwrap();
    assert!(matches!(
        w(x.host.live_started(&id, live, pid, app)).await,
        Err(HostError::Conflict(_))
    ));
    connect.send(()).unwrap();
    x.waits_for("connected", || !config.exists()).await;
    assert!(settings.exists());
    assert!(matches!(
        w(x.host.open_live(&id)).await,
        Err(HostError::Conflict(_))
    ));
    assert!(matches!(
        w(x.host.message(&id, "hi")).await,
        Err(HostError::Conflict(_))
    ));
    assert!(matches!(
        w(x.host.hand_back(&id, &other())).await,
        Err(HostError::Conflict(_))
    ));
    let (run, tools) = x.run_tools(1);
    assert_eq!(tools.run(&run).await.unwrap().kind, AgentKind::Subagent);
    assert!(
        matches!(x.ask_user(1,"Which?",&[]).await, Err(ToolError::Refused(d)) if d.value().to_string().contains("terminal"))
    );
    w(app_child.wait()).await.unwrap();
    let back = x.host.hand_back(&id, live);
    tokio::pin!(back);
    // A second command forms a barrier behind hand_back in the task.
    tokio::select! {
        biased;
        r=&mut back=>panic!("resumed with endpoint open: {r:?}"),
        r=x.host.stop(&id)=>assert!(matches!(r,Err(HostError::Conflict(_)))),
    }
    assert!(settings.exists());
    end.send(End::Closed).unwrap();
    assert_eq!(w(back).await.unwrap().state, SessionState::Idle);
    let rest = x.at_rest(&id).await;
    assert_eq!(rest.state, SessionState::Idle);
    assert_eq!(first.claude, rest.claude);
    assert_eq!(first.setup, rest.setup);
    assert_eq!(x.sent(), ["FIRST"]);
    assert!(!settings.exists());
    assert!(tools.run(&run).await.is_none());
    assert!(matches!(
        w(x.host.hand_back(&id, live)).await,
        Err(HostError::Conflict(_))
    ));
}

#[tokio::test]
async fn live_holds_existing_and_new_bridge_answers_and_events_in_order() {
    let x = world(vec![hanging(), replies()]).await;
    let id = running(&x).await;
    x.bridge(0, "ONE").await.1.unwrap();
    x.ask_user(0, "Which?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    let (_connect, end) = x.launcher.terminal_next();
    let hand = w(x.host.open_live(&id)).await.unwrap();
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert!(x.store.record(&id).unwrap().question.is_none());
    assert_eq!(x.ask_entries(&id).len(), 1);
    x.bridge(1, "TWO").await.1.unwrap();
    let waits = x.store.record(&id).unwrap().bridge_waits;
    assert_eq!(waits.len(), 2);
    for (wait, value) in waits.into_iter().zip(["first result", "second result"]) {
        w(x.host.bridge_answered(&id, wait, Data::from(json!(value))))
            .await
            .unwrap();
    }
    w(x.host.more(&id, Turn::more("latest"), 9)).await.unwrap();
    assert_eq!(x.sent(), ["FIRST"]);
    end.send(End::Closed).unwrap();
    w(x.host.hand_back(&id, &hand.live)).await.unwrap();
    let rest = x.at_rest(&id).await;
    assert_eq!(rest.given_through, Some(9));
    assert!(rest.bridge_waits.is_empty());
    let sent = x.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].starts_with(QUESTION_WITHDRAWN));
    assert!(sent[1].find("first result").unwrap() < sent[1].find("second result").unwrap());
    assert!(sent[1].ends_with("latest"));
}

#[tokio::test]
async fn disconnect_before_pid_waits_for_the_listener_even_when_the_caller_leaves() {
    let x = world(vec![replies(), replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    let (_connect, end) = x.launcher.terminal_next();
    let live = w(x.host.open_live(&id)).await.unwrap().live;
    let mut c = child();
    let pid = c.id().unwrap();
    {
        let back = x.host.hand_back(&id, &live);
        tokio::pin!(back);
        tokio::select! {
            biased;
            r=&mut back=>panic!("returned with a pending endpoint: {r:?}"),
            r=x.host.live_started(&id,&live,pid,std::process::id())=>assert!(matches!(r,Err(HostError::Conflict(_)))),
        }
    }
    assert_eq!(x.sent(), ["FIRST"]);
    w(c.wait()).await.unwrap();
    end.send(End::NeverConnected).unwrap();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(x.sent(), ["FIRST"]);
}

#[tokio::test]
async fn a_restart_leaves_the_terminal_live_until_the_app_returns_that_id() {
    let x = world(vec![replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    let (_connect, _end) = x.launcher.terminal_next();
    let hand = w(x.host.open_live(&id)).await.unwrap();
    let state = x.state(&id);
    w(x.host.more(&id, Turn::more("still here"), 2))
        .await
        .unwrap();
    let hooks = Path::new(arg(&hand, "--settings"));
    let config = Path::new(arg(&hand, "--mcp-config"));
    w(x.host.close()).await;
    assert!(!config.exists());
    assert!(hooks.exists());
    let y = world_in(
        vec![replies(), replies()],
        x.store.clone(),
        HOUR,
        x.dir.clone(),
    )
    .await;
    assert_eq!(y.state(&id), state);
    assert!(y.sent().is_empty());
    assert!(matches!(
        w(y.host.open_live(&id)).await,
        Err(HostError::Conflict(_))
    ));
    assert!(matches!(
        w(y.host.hand_back(&id, &other())).await,
        Err(HostError::Conflict(_))
    ));
    assert!(matches!(
        w(y.host.live_started(&id, &hand.live, 2, 3)).await,
        Err(HostError::Conflict(_))
    ));
    w(y.host.hand_back(&id, &hand.live)).await.unwrap();
    y.at_rest(&id).await;
    assert_eq!(y.sent(), ["still here"]);
    assert!(!hooks.exists());
    let (_connect, end) = y.launcher.terminal_next();
    let next = w(y.host.open_live(&id)).await.unwrap();
    assert_ne!(next.live, hand.live);
    assert!(matches!(
        w(y.host.hand_back(&id, &hand.live)).await,
        Err(HostError::Conflict(_))
    ));
    end.send(End::NeverConnected).unwrap();
    w(y.host.hand_back(&id, &next.live)).await.unwrap();
    y.at_rest(&id).await;
}

#[tokio::test]
async fn abandoning_the_offer_during_commit_returns_ownership_to_the_host() {
    let x = world(vec![replies(), replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    let (hit, go) = x.store.hold_next("save");
    let (_connect, _end) = x.launcher.terminal_next();
    tokio::select! {
        biased;
        r=x.host.open_live(&id)=>panic!("offered before commit: {r:?}"),
        _=w(hit.notified())=>{}
    }
    go.notify_one();
    x.no_tasks().await;
    assert_eq!(x.sent(), ["FIRST"]);
    assert_eq!(x.state(&id), SessionState::Idle);
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_some()));
}

#[tokio::test]
async fn failed_launch_and_expired_endpoint_never_grant_a_terminal() {
    let x = world(vec![replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    x.launcher.fail_next("can't launch");
    assert_eq!(w(x.host.open_live(&id)).await, Err(HostError::Gone));
    x.launcher.end_next(End::NeverConnected);
    assert_eq!(w(x.host.open_live(&id)).await, Err(HostError::Gone));
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert_eq!(x.store.runs().len(), 1);
}

#[tokio::test]
async fn endpoint_loss_does_not_steal_ownership_from_a_running_child() {
    let x = world(vec![replies(), replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    let (_connect, end) = x.launcher.terminal_next();
    let live = w(x.host.open_live(&id)).await.unwrap().live;
    let mut c = child();
    w(x.host
        .live_started(&id, &live, c.id().unwrap(), std::process::id()))
    .await
    .unwrap();
    end.send(End::Closed).unwrap();
    assert_eq!(w(x.host.hand_back(&id, &live)).await, Err(HostError::Gone));
    assert!(matches!(x.state(&id), SessionState::Live { .. }));
    w(c.wait()).await.unwrap();
    w(x.host.hand_back(&id, &live)).await.unwrap();
    x.at_rest(&id).await;
}

#[tokio::test]
async fn a_queued_or_closing_session_cannot_open_live() {
    let gate = Gate::new();
    let x = world(vec![
        hanging(),
        turns(vec![vec![Step::HoldExit(gate.clone())]]),
    ])
    .await;
    let first = running(&x).await;
    let second = x.start().await;
    x.waits_for("closing", || x.actions().contains(&HostAction::ClosedInput))
        .await;
    let queued = x.start().await;
    assert!(matches!(x.state(&queued), SessionState::Queued { .. }));
    for id in [&queued, &second] {
        assert!(matches!(
            w(x.host.open_live(id)).await,
            Err(HostError::Conflict(_))
        ));
    }
    w(x.host.stop(&queued)).await.unwrap();
    gate.open();
    w(x.host.stop(&first)).await.unwrap();
    x.no_tasks().await;
    assert_eq!(x.launcher.launched().len(), 2);
}

#[tokio::test]
async fn a_driver_that_cannot_park_in_time_never_issues_a_late_offer() {
    let gate = Gate::new();
    let x = world(vec![turns(vec![vec![
        Step::Gate(gate.clone()),
        Step::Hang,
    ]])])
    .await;
    let id = running(&x).await;
    assert_eq!(w(x.host.open_live(&id)).await, Err(HostError::Gone));
    gate.open();
    x.no_tasks().await;
    assert_eq!(x.launcher.launched().len(), 1);
    assert!(
        !x.store
            .states(&id)
            .iter()
            .any(|s| matches!(s, SessionState::Live { .. }))
    );
}

#[tokio::test]
async fn the_whole_handover_is_checked_before_live_is_visible() {
    let x = world(vec![replies()]).await;
    let mut setup = x.coder();
    setup.prompt = Some("x".repeat(armageddon_proto::local_api::agents::live::MAX_ARGS_BYTES));
    let id = w(x.host.start(setup)).await.unwrap();
    x.at_rest(&id).await;
    assert_eq!(w(x.host.open_live(&id)).await, Err(HostError::Gone));
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    assert!(
        !x.store
            .states(&id)
            .iter()
            .any(|s| matches!(s, SessionState::Live { .. }))
    );
    assert!(!x.launcher.launched()[1].1.exists());
}

#[tokio::test]
async fn parking_with_a_permission_open_cuts_the_tool_and_withdraws_without_approval() {
    use armageddon_proto::local_api::agents::transcript::OutcomeStatus;
    let x = world(vec![
        turns(vec![vec![bash_call(1, "cargo test"), bash("cargo test")]]),
        replies(),
    ])
    .await;
    let id = x.start().await;
    let ask = x.needs_you(&id).await;
    let (_connect, end) = x.launcher.terminal_next();
    let hand = w(x.host.open_live(&id)).await.unwrap();
    assert!(matches!(
        x.row(&ask).await.state,
        AskState::Withdrawn { .. }
    ));
    assert!(x.answered().is_empty());
    assert_eq!(x.ask_entries(&id).len(), 1);
    assert!(
        x.entries(&id).iter().any(
            |e| matches!(e,EntryWhat::Tool{outcome:Some(o),..} if o.status==OutcomeStatus::Cut)
        )
    );
    assert!(x.store.record(&id).unwrap().open_tools.is_empty());
    end.send(End::NeverConnected).unwrap();
    w(x.host.hand_back(&id, &hand.live)).await.unwrap();
    x.at_rest(&id).await;
}

#[tokio::test]
async fn a_failed_live_commit_closes_the_unused_run_before_the_next_attempt() {
    let x = world(vec![replies(), replies()]).await;
    let id = x.start().await;
    x.at_rest(&id).await;
    x.store.refuse_next("save", 1);
    x.store.refuse_next("end_run", 1);
    assert!(matches!(
        w(x.host.open_live(&id)).await,
        Err(HostError::Store(_))
    ));
    x.no_tasks().await;
    assert_eq!(x.state(&id), SessionState::Idle);
    assert!(x.store.runs().iter().all(|r| r.ended_at.is_some()));
    let (_connect, end) = x.launcher.terminal_next();
    let live = w(x.host.open_live(&id)).await.unwrap().live;
    end.send(End::NeverConnected).unwrap();
    w(x.host.hand_back(&id, &live)).await.unwrap();
    x.at_rest(&id).await;
}

#[tokio::test]
async fn one_pid_cannot_drive_two_live_sessions() {
    let x = world(vec![replies(), replies(), replies(), replies()]).await;
    let a = x.start().await;
    x.at_rest(&a).await;
    let b = x.start().await;
    x.at_rest(&b).await;
    let (_ca, ea) = x.launcher.terminal_next();
    let one = w(x.host.open_live(&a)).await.unwrap().live;
    let (_cb, eb) = x.launcher.terminal_next();
    let two = w(x.host.open_live(&b)).await.unwrap().live;
    let mut c = child();
    let pid = c.id().unwrap();
    let app = std::process::id();
    w(x.host.live_started(&a, &one, pid, app)).await.unwrap();
    assert!(matches!(
        w(x.host.live_started(&b, &two, pid, app)).await,
        Err(HostError::Conflict(_))
    ));
    w(c.wait()).await.unwrap();
    assert!(matches!(
        w(x.host.live_started(&b, &two, pid, app)).await,
        Err(HostError::Conflict(_))
    ));
    ea.send(End::NeverConnected).unwrap();
    eb.send(End::NeverConnected).unwrap();
    w(x.host.hand_back(&a, &one)).await.unwrap();
    w(x.host.hand_back(&b, &two)).await.unwrap();
    x.no_tasks().await;
}
