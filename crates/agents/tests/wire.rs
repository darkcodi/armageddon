//! The Claude Code driver against `fake-claude`: argv, env, the wire, interrupt, stop and
//! resume, with no real Claude.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use armageddon_agents::claude::ClaudeRuntime;
use armageddon_agents::{
    AgentEvent, AgentKind, AgentRuntime, PermissionAnswer, RequestId, RunResult, RuntimeError,
    SubagentCapability,
};
use common::*;
use serde_json::{Value, json};

const GRACE: Duration = Duration::from_millis(400);

fn runtime(d: &Dirs) -> ClaudeRuntime {
    ClaudeRuntime::new(fake_claude(), d.parent_env()).with_grace(GRACE)
}

fn init() -> Value {
    json!({"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION",
        "model": "claude-haiku", "tools": ["mcp__armageddon__events_search"],
        "mcp_servers": [{"name": "armageddon", "status": "connected"}],
        "claude_code_version": "2.1.348"}})
}

fn result_ok() -> Value {
    json!({"emit": {"type": "result", "subtype": "success", "is_error": false,
        "total_cost_usd": 0.001, "usage": {"input_tokens": 10, "output_tokens": 2},
        "num_turns": 1, "session_id": "$SESSION", "result": "done"}})
}

fn can_use_tool(id: &str, input: Value) -> Value {
    json!({"emit": {"type": "control_request", "request_id": id, "request": {
        "subtype": "can_use_tool", "tool_name": "mcp__armageddon__pin_set",
        "input": input, "tool_use_id": format!("toolu-{id}"),
        "permission_suggestions": [{"type": "addRules", "destination": "localSettings"}]}}})
}

fn json_lines(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn permission_allow_then_deny_on_the_wire() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            can_use_tool("q1", json!({"pin": "a", "n": 1})),
            {"await": "control_response"},
            can_use_tool("q2", json!({"pin": "b"})),
            {"await": "control_response"},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    let init = next(&mut h).await.unwrap();
    assert!(
        matches!(&init, AgentEvent::Init { session_id, version, .. } if session_id == ID && version == "2.1.348"),
        "{init:?}"
    );
    w(h.send("go")).await.unwrap();

    let ev = until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    let Some(AgentEvent::PermissionRequest(p)) = ev.last() else {
        panic!()
    };
    assert_eq!(p.request_id, RequestId("q1".into()));
    assert_eq!(p.tool_name, "mcp__armageddon__pin_set");
    assert_eq!(p.tool_use_id.as_deref(), Some("toolu-q1"));
    w(h.answer(&p.request_id, PermissionAnswer::AllowOnce))
        .await
        .unwrap();

    let ev = until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    let Some(AgentEvent::PermissionRequest(p)) = ev.last() else {
        panic!()
    };
    w(h.answer(
        &p.request_id,
        PermissionAnswer::Deny {
            message: "Not this pin.".into(),
        },
    ))
    .await
    .unwrap();
    until(&mut h, is_result).await;
    w(h.close_input()).await.unwrap();
    let rest = all(&mut h).await;
    assert_eq!(
        rest.last(),
        Some(&AgentEvent::Exited {
            code: Some(0),
            signal: None
        })
    );

    let sent = d.stdin();
    assert_eq!(
        json_lines(&sent),
        vec![
            json!({"type": "user", "message": {"role": "user", "content": "go"}}),
            json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": "q1", "response": {"behavior": "allow",
                "updatedInput": {"pin": "a", "n": 1}}}}),
            json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": "q2", "response": {"behavior": "deny",
                "message": "Not this pin."}}}),
        ]
    );
    assert_no_updated_permissions(&sent);
}

#[tokio::test]
async fn an_answer_twice_or_to_no_request_sends_nothing() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            can_use_tool("q1", json!({})),
            {"await": "control_response"},
            {"sleep_ms": 300},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    let q1 = RequestId("q1".into());

    let never = w(h.answer(&RequestId("nope".into()), PermissionAnswer::AllowOnce)).await;
    assert!(
        matches!(never, Err(RuntimeError::NotPending(_))),
        "{never:?}"
    );
    w(h.answer(&q1, PermissionAnswer::AllowOnce)).await.unwrap();
    let twice = w(h.answer(
        &q1,
        PermissionAnswer::Deny {
            message: "x".into(),
        },
    ))
    .await;
    assert!(
        matches!(twice, Err(RuntimeError::NotPending(_))),
        "{twice:?}"
    );
    until(&mut h, is_result).await;
    w(h.stop()).await.unwrap();

    let sent = d.stdin();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains(r#""request_id":"q1""#) && sent[1].contains("allow"));
    assert_no_updated_permissions(&sent);
}

#[tokio::test]
async fn a_withdrawn_request_cant_be_answered() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            can_use_tool("q1", json!({})),
            {"emit": {"type": "control_cancel_request", "request_id": "q1"}},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    let ev = until(&mut h, is_result).await;
    assert!(ev.contains(&AgentEvent::PermissionCancelled {
        request_id: RequestId("q1".into())
    }));
    let late = w(h.answer(&RequestId("q1".into()), PermissionAnswer::AllowOnce)).await;
    assert!(matches!(late, Err(RuntimeError::NotPending(_))));
    w(h.stop()).await.unwrap();
    assert_eq!(d.stdin().len(), 1);
}

#[tokio::test]
async fn unknown_types_are_skipped_and_the_session_goes_on() {
    let d = Dirs::new(&json!({
        "on_start": [
            init(),
            {"emit": {"type": "rate_limit_event", "rate_limit_info": {}}},
            {"emit": {"type": "system", "subtype": "thinking_tokens", "n": 3}},
            {"emit": {"type": "brand_new_type", "with": ["anything"]}},
            {"raw": "not json at all"},
        ],
        "turns": [[
            {"emit": {"type": "stream_event", "event": {"type": "message_start"}}},
            {"emit": {"type": "stream_event", "event": {"type": "content_block_delta",
                "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}}},
            {"emit": {"type": "stream_event", "event": {"type": "content_block_delta",
                "index": 0, "delta": {"type": "text_delta", "text": "lo"}}}},
            {"emit": {"type": "assistant", "message": {"content": [
                {"type": "thinking", "thinking": "hm"},
                {"type": "text", "text": "Hello"},
                {"type": "tool_use", "id": "t1", "name": "mcp__armageddon__events_get",
                 "input": {"id": "e1"}}],
                "usage": {"input_tokens": 5, "output_tokens": 1}}}},
            {"emit": {"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "an event"}]}}},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("hi")).await.unwrap();
    let ev = until(&mut h, is_result).await;
    let kinds: Vec<Value> = ev
        .iter()
        .map(|e| {
            let v = serde_json::to_value(e).unwrap();
            json!([
                v["event"],
                v.get("text").or(v.get("line")).or(v.get("name"))
            ])
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            json!(["init", null]),
            json!(["diagnostic", "not json at all"]),
            json!(["text_delta", "Hel"]),
            json!(["text_delta", "lo"]),
            json!(["text", "Hello"]),
            json!(["tool_call", "mcp__armageddon__events_get"]),
            json!(["usage", null]),
            json!(["tool_result", null]),
            json!(["result", null]),
        ]
    );
    let Some(AgentEvent::Result(r)) = ev.last() else {
        panic!()
    };
    assert_eq!(r.cost_usd, Some(0.001));
    assert_eq!(r.result.as_deref(), Some("done"));
    w(h.stop()).await.unwrap();
}

#[tokio::test]
async fn interrupt_mid_turn() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [
            [
                {"emit": {"type": "stream_event", "event": {"type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": "Working"}}}},
                {"await": "interrupt"},
                {"emit": {"type": "result", "subtype": "error_during_execution",
                    "is_error": true, "errors": []}},
            ],
            [result_ok()],
        ]
    }));
    let mut h = runtime(&d)
        .start(spec(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &d.work,
        ))
        .await
        .unwrap();
    w(h.send("look")).await.unwrap();
    until(&mut h, |e| matches!(e, AgentEvent::TextDelta { .. })).await;
    w(h.interrupt()).await.unwrap();
    let ev = until(&mut h, is_result).await;
    let Some(AgentEvent::Result(r)) = ev.last() else {
        panic!()
    };
    assert_eq!(r.subtype, "error_during_execution");
    // The session stays up for the next turn.
    w(h.send("again")).await.unwrap();
    let ev = until(&mut h, is_result).await;
    assert!(matches!(
        ev.last(),
        Some(AgentEvent::Result(RunResult {
            is_error: false,
            ..
        }))
    ));
    w(h.stop()).await.unwrap();
    let sent = json_lines(&d.stdin());
    assert_eq!(
        sent[1],
        json!({"type": "control_request", "request_id": "armageddon-1",
            "request": {"subtype": "interrupt"}})
    );
    assert_eq!(sent.len(), 3);
}

#[tokio::test]
async fn stop_sends_term() {
    let d = Dirs::new(&json!({"on_start": [init(), "hang"]}));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    next(&mut h).await;
    let t = Instant::now();
    w(h.stop()).await.unwrap();
    assert!(t.elapsed() < GRACE, "{:?}", t.elapsed());
    let rest = all(&mut h).await;
    assert_eq!(
        rest.last(),
        Some(&AgentEvent::Exited {
            code: None,
            signal: Some(15)
        })
    );
    assert!(matches!(w(h.send("x")).await, Err(RuntimeError::Gone)));
}

#[tokio::test]
async fn stop_kills_what_ignores_term() {
    let d = Dirs::new(&json!({"ignore_term": true, "on_start": [init(), "spawn_child", "hang"]}));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    next(&mut h).await;
    let pid = h.pid().unwrap();
    let child = wait_child_pid(&d).await;
    let t = Instant::now();
    within(
        GRACE + Duration::from_secs(3),
        "stopping a fake that ignores SIGTERM",
        h.stop(),
    )
    .await
    .unwrap();
    assert!(t.elapsed() >= GRACE, "{:?}", t.elapsed());
    let rest = all(&mut h).await;
    assert_eq!(
        rest.last(),
        Some(&AgentEvent::Exited {
            code: None,
            signal: Some(9)
        })
    );
    assert!(gone(-(pid as i32)).await, "the group is still there");
    assert!(gone(child as i32).await, "the child is still there");
}

#[tokio::test]
async fn dropping_the_handle_ends_the_group() {
    let d = Dirs::new(&json!({"ignore_term": true, "on_start": [init(), "spawn_child", "hang"]}));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    next(&mut h).await;
    let pid = h.pid().unwrap();
    let child = wait_child_pid(&d).await;
    drop(h);
    tokio::time::sleep(GRACE).await;
    assert!(gone(-(pid as i32)).await, "the group outlived the handle");
    assert!(gone(child as i32).await);
}

// A current-thread runtime, blocked after the drop: the driver task can't run, so only
// the handle's Drop can have sent the SIGTERM that ends the fake.
#[tokio::test(flavor = "current_thread")]
async fn dropping_the_handle_sends_term_from_drop() {
    let d = Dirs::new(&json!({"on_start": [init(), "hang"]}));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    next(&mut h).await;
    let pid = h.pid().unwrap();
    assert!(!has_exited(pid));
    drop(h);
    let t = Instant::now();
    while !has_exited(pid) && t.elapsed() < GRACE {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(has_exited(pid), "no SIGTERM from Drop");
}

#[tokio::test]
async fn a_crash_mid_turn_gives_its_code() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            {"emit": {"type": "assistant", "message": {"content": [{"type": "text", "text": "Hm"}]}}},
            {"stderr": "boom"},
            {"exit": 3},
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    let ev = all(&mut h).await;
    assert!(ev.contains(&AgentEvent::Diagnostic {
        line: "boom".into()
    }));
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::Exited {
            code: Some(3),
            signal: None
        })
    );
    assert!(!ev.iter().any(is_result));
}

#[tokio::test]
async fn an_error_result_keeps_the_message_and_reported_cost() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            {"emit": {"type": "result", "subtype": "error_max_turns", "is_error": true,
                "errors": ["Reached maximum number of turns"], "total_cost_usd": 0.00026,
                "usage": {"input_tokens": 1, "output_tokens": 1}}},
            {"exit": 1},
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    let ev = all(&mut h).await;
    let r = ev
        .iter()
        .find_map(|e| match e {
            AgentEvent::Result(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert!(r.is_error);
    assert_eq!(r.errors, ["Reached maximum number of turns"]);
    assert_eq!(r.cost_usd, Some(0.00026));
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::Exited {
            code: Some(1),
            signal: None
        })
    );
}

/// Read the actual file while the child is alive and compare its contents
/// with the launch template. Each start needs a fresh, private path.
fn settings(d: &Dirs) -> (Vec<String>, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let mut argv = d.argv();
    let i = argv.iter().position(|a| a == "--settings").unwrap() + 1;
    let path = std::path::PathBuf::from(&argv[i]);
    assert!(path.is_absolute() && path.ends_with("settings.json"));
    assert!(!path.starts_with(&d.work));
    for (p, mode) in [(path.as_path(), 0o400), (path.parent().unwrap(), 0o500)] {
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, mode);
    }
    argv[i] = std::fs::read_to_string(&path).unwrap();
    (argv, path)
}

#[tokio::test]
async fn resume_repeats_every_flag() {
    let d = Dirs::new(&json!({"on_start": [init()]}));
    let rt = runtime(&d);
    let mut h = rt
        .start(spec(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &d.work,
        ))
        .await
        .unwrap();
    next(&mut h).await;
    let (started, path) = settings(&d);
    w(h.stop()).await.unwrap();
    assert!(!path.parent().unwrap().exists());
    let mut h = rt
        .resume(spec(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &d.work,
        ))
        .await
        .unwrap();
    next(&mut h).await;
    let (resumed, second) = settings(&d);
    assert_ne!(path, second);
    w(h.stop()).await.unwrap();
    assert!(!second.parent().unwrap().exists());
    let i = started.iter().position(|a| a == "--session-id").unwrap();
    let mut want = started.clone();
    want[i] = "--resume".into();
    assert_eq!(resumed, want);
    assert_eq!(resumed[i + 1], ID);
    assert!(!resumed.contains(&"--restricted".to_owned()));
    assert!(!resumed.contains(&"--disable-slash-commands".to_owned()));
    assert!(resumed.contains(&"--setting-sources".to_owned()));
}

#[tokio::test]
async fn the_child_gets_the_clean_env_the_cwd_and_the_args() {
    let d = Dirs::new(&json!({"on_start": [init()]}));
    let rt = runtime(&d);
    let mut h = rt
        .start(spec(
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            &d.work,
        ))
        .await
        .unwrap();
    next(&mut h).await;
    let (argv, path) = settings(&d);
    w(h.stop()).await.unwrap();
    assert!(!path.exists());
    let env = d.env();
    for gone in [
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "ANTHROPIC_API_KEY",
        "ARMAGEDDON_TOKEN",
        "ARMAGEDDON_URL",
        "SSH_AUTH_SOCK",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
    ] {
        assert!(!env.contains_key(gone), "{gone} reached claude");
    }
    assert_eq!(env["CLAUDE_CONFIG_DIR"], "/home/someone/.claude-work");
    // Only an admitted run's scratch is moved: a person's session keeps theirs.
    assert!(!env.contains_key("CLAUDE_CODE_TMPDIR"));
    for k in [
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
        "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    ] {
        assert_eq!(env[k], "1", "{k}");
    }
    assert!(!env.values().any(|v| v == SECRET));
    let cwd = std::fs::read_to_string(d.log.join("cwd.txt")).unwrap();
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(&d.work).unwrap()
    );
    assert_eq!(
        argv,
        rt.launch(
            &spec(
                AgentKind::Subagent,
                SubagentCapability::WriteFolders,
                &d.work,
            ),
            armageddon_agents::claude::Start::New
        )
        .unwrap()
        .args
    );
    assert!(!argv.iter().any(|a| a.contains(SECRET)));
}

#[tokio::test]
async fn the_driver_writes_nothing_into_the_run_folder() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[can_use_tool("q1", json!({})), {"await": "control_response"}, result_ok()]]
    }));
    std::fs::create_dir_all(d.work.join("src")).unwrap();
    std::fs::write(d.work.join("README.md"), "the MR's own").unwrap();
    std::fs::write(d.work.join("src/lib.rs"), "fn x() {}").unwrap();
    let before = snapshot(&d.work);
    let rt = runtime(&d);
    let mut h = rt
        .start(spec(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &d.work,
        ))
        .await
        .unwrap();
    w(h.send("review")).await.unwrap();
    until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    w(h.answer(&RequestId("q1".into()), PermissionAnswer::AllowOnce))
        .await
        .unwrap();
    until(&mut h, is_result).await;
    w(h.stop()).await.unwrap();
    drop(h);
    let mut h = rt
        .resume(spec(
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            &d.work,
        ))
        .await
        .unwrap();
    next(&mut h).await;
    w(h.stop()).await.unwrap();
    assert_eq!(snapshot(&d.work), before);
}

#[tokio::test]
async fn a_chatty_stderr_doesnt_stall_the_session() {
    let d = Dirs::new(&json!({
        "on_start": [{"stderr_bytes": 1 << 20}, init()],
        "turns": [[
            {"stderr_bytes": 1 << 20},
            can_use_tool("q1", json!({})),
            {"await": "control_response"},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    w(h.answer(&RequestId("q1".into()), PermissionAnswer::AllowOnce))
        .await
        .unwrap();
    let ev = until(&mut h, is_result).await;
    assert!(matches!(
        ev.last(),
        Some(AgentEvent::Result(RunResult {
            is_error: false,
            ..
        }))
    ));
    w(h.stop()).await.unwrap();
}

#[tokio::test]
async fn control_requests_we_dont_serve_are_turned_down() {
    let d = Dirs::new(&json!({
        "on_start": [init()],
        "turns": [[
            {"emit": {"type": "control_request", "request_id": "h1",
                "request": {"subtype": "hook_callback", "callback_id": "x"}}},
            {"await": "control_response"},
            result_ok(),
        ]]
    }));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    until(&mut h, is_result).await;
    w(h.stop()).await.unwrap();
    let sent = json_lines(&d.stdin());
    assert_eq!(sent[1]["type"], "control_response");
    assert_eq!(sent[1]["response"]["subtype"], "error");
    assert_eq!(sent[1]["response"]["request_id"], "h1");
}

#[tokio::test]
async fn a_slow_reader_still_gets_every_event_in_order() {
    let deltas: Vec<Value> = (0..600)
        .map(|i| {
            json!({"emit": {"type": "stream_event", "event": {"type": "content_block_delta",
                "delta": {"type": "text_delta", "text": format!("{i}")}}}})
        })
        .collect();
    let mut turn = deltas;
    turn.push(can_use_tool("q1", json!({})));
    turn.push(json!({"await": "control_response"}));
    turn.push(result_ok());
    let d = Dirs::new(&json!({"on_start": [init()], "turns": [turn]}));
    let mut h = runtime(&d)
        .start(spec(AgentKind::Lead, SubagentCapability::ReadOnly, &d.work))
        .await
        .unwrap();
    w(h.send("go")).await.unwrap();
    // Let the queue fill before reading, then answer while the driver is held up.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ev = until(&mut h, |e| matches!(e, AgentEvent::PermissionRequest(_))).await;
    let texts: Vec<String> = ev
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, (0..600).map(|i| i.to_string()).collect::<Vec<_>>());
    w(h.answer(&RequestId("q1".into()), PermissionAnswer::AllowOnce))
        .await
        .unwrap();
    until(&mut h, is_result).await;
    w(h.stop()).await.unwrap();
}

fn snapshot(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            if p.is_dir() {
                out.push((rel + "/", Vec::new()));
                stack.push(p);
            } else {
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

async fn wait_child_pid(d: &Dirs) -> u32 {
    let p = d.log.join("child.pid");
    for _ in 0..200 {
        if let Ok(s) = std::fs::read_to_string(&p)
            && let Ok(pid) = s.trim().parse()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the fake started no child");
}

/// Whether the process or group is gone within half a second (init reaps an orphan's
/// zombie a moment after it dies).
async fn gone(pid: i32) -> bool {
    for _ in 0..50 {
        if !exists(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// Whether our child `pid` has exited, without reaping it (`WNOWAIT`), so tokio still can.
#[allow(unsafe_code)]
fn has_exited(pid: u32) -> bool {
    // SAFETY: siginfo_t is plain data, for which all-zero bytes are a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid siginfo_t that outlives the call.
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    #[cfg(target_os = "linux")]
    // SAFETY: waitid filled `info` (or left it zeroed); si_pid reads a plain field.
    let got = unsafe { info.si_pid() };
    #[cfg(not(target_os = "linux"))]
    let got = info.si_pid;
    rc == 0 && got == pid as libc::pid_t
}

/// Whether a process (pid > 0) or a group (pid < 0) is there. A zombie counts until reaped;
/// the fake's child is reaped by init once its parent has gone.
#[allow(unsafe_code)]
fn exists(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks; it takes no pointers.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}
