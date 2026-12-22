//! FakeRuntime and FakeInference: scripted, and the same every time.
#![cfg(feature = "fake")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;

use armageddon_agents::fake::{FakeInference, FakeRuntime, HostAction, Script, Step};
use armageddon_agents::{
    AgentEvent, AgentKind, AgentRuntime, Budget, InferenceError, InferenceRequest,
    PermissionAnswer, RequestId, RunResult, RuntimeError, SubagentCapability, generate,
};
use common::*;
use serde::Deserialize;
use serde_json::json;

fn script() -> Script {
    Script {
        on_start: vec![],
        turns: vec![
            vec![
                Step::Emit(AgentEvent::TextDelta {
                    text: "Look".into(),
                }),
                Step::Ask {
                    tool_name: "mcp__armageddon__pin_set".into(),
                    input: json!({"pin": "a"}),
                },
                Step::Emit(AgentEvent::Text {
                    text: "Done".into(),
                }),
                Step::Ask {
                    tool_name: "mcp__armageddon__bridge_request".into(),
                    input: json!({"q": "x"}),
                },
            ],
            vec![Step::Hang],
            vec![Step::Emit(AgentEvent::Result(RunResult {
                subtype: "error_max_budget_usd".into(),
                is_error: true,
                errors: vec!["Reached maximum budget ($0.5)".into()],
                ..RunResult::default()
            }))],
            vec![Step::Exit(1)],
        ],
    }
}

/// Plays the script as a daemon would, and returns what each side saw.
async fn play(rt: &FakeRuntime) -> Vec<AgentEvent> {
    let mut h = rt
        .start(spec(
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            Path::new("/data/runs/r1"),
        ))
        .await
        .unwrap();
    let mut seen = Vec::new();
    w(h.send("first")).await.unwrap();
    let mut asked = 0;
    loop {
        let e = next(&mut h).await.unwrap();
        seen.push(e.clone());
        match e {
            AgentEvent::PermissionRequest(p) => {
                asked += 1;
                let answer = if asked == 1 {
                    PermissionAnswer::AllowOnce
                } else {
                    PermissionAnswer::Deny {
                        message: "Not without asking.".into(),
                    }
                };
                w(h.answer(&p.request_id, answer)).await.unwrap();
                // Answered once only.
                assert!(matches!(
                    w(h.answer(&p.request_id, PermissionAnswer::AllowOnce)).await,
                    Err(RuntimeError::NotPending(_))
                ));
            }
            AgentEvent::Result(_) => break,
            _ => {}
        }
    }
    w(h.send("second")).await.unwrap();
    w(h.interrupt()).await.unwrap();
    seen.extend(until(&mut h, is_result).await);
    w(h.send("third")).await.unwrap();
    seen.extend(until(&mut h, is_result).await);
    w(h.send("fourth")).await.unwrap();
    seen.extend(all(&mut h).await);
    assert!(matches!(w(h.send("fifth")).await, Err(RuntimeError::Gone)));
    seen
}

#[tokio::test]
async fn a_script_replays_identically() {
    let a = FakeRuntime::new([script()]);
    let b = FakeRuntime::new([script()]);
    let seen_a = play(&a).await;
    let seen_b = play(&b).await;
    assert_eq!(seen_a, seen_b);
    assert_eq!(a.record().actions(), b.record().actions());

    assert_eq!(
        seen_a.last(),
        Some(&AgentEvent::Exited {
            code: Some(1),
            signal: None
        })
    );
    let actions: Vec<HostAction> = a
        .record()
        .actions()
        .into_iter()
        .filter(|a| !matches!(a, HostAction::Started { .. }))
        .collect();
    assert_eq!(
        actions,
        vec![
            HostAction::Sent("first".into()),
            HostAction::Answered(RequestId("fake-1".into()), PermissionAnswer::AllowOnce),
            HostAction::Answered(
                RequestId("fake-2".into()),
                PermissionAnswer::Deny {
                    message: "Not without asking.".into()
                }
            ),
            HostAction::Sent("second".into()),
            HostAction::Interrupted,
            HostAction::Sent("third".into()),
            HostAction::Sent("fourth".into()),
        ]
    );
    let interrupted = seen_a.iter().filter_map(|e| match e {
        AgentEvent::Result(r) => Some(r.subtype.as_str()),
        _ => None,
    });
    assert_eq!(
        interrupted.collect::<Vec<_>>(),
        ["success", "error_during_execution", "error_max_budget_usd"]
    );
}

#[tokio::test]
async fn stop_and_resume_are_recorded() {
    let rt = FakeRuntime::new([
        Script {
            on_start: vec![Step::Hang],
            turns: vec![],
        },
        Script::default(),
    ]);
    let s = spec(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        Path::new("/data/runs/r1"),
    );
    let mut h = rt.start(s.clone()).await.unwrap();
    assert!(matches!(next(&mut h).await, Some(AgentEvent::Init { .. })));
    w(h.stop()).await.unwrap();
    assert_eq!(
        all(&mut h).await.last(),
        Some(&AgentEvent::Exited {
            code: None,
            signal: Some(15)
        })
    );
    let _h = rt.resume(s.clone()).await.unwrap();
    assert!(rt.start(s.clone()).await.is_err(), "no script left");
    let actions = rt.record().actions();
    assert_eq!(
        actions,
        vec![
            HostAction::Started {
                spec: s.clone(),
                resumed: false
            },
            HostAction::Stopped,
            HostAction::Started {
                spec: s,
                resumed: true
            },
        ]
    );
}

#[derive(Debug, PartialEq, Deserialize, schemars::JsonSchema)]
struct Summary {
    text: String,
}

#[tokio::test]
async fn fake_inference_answers_in_order_and_records() {
    let inf = FakeInference::new([
        FakeInference::value(json!({"text": "short"})),
        Err(InferenceError::Timeout(std::time::Duration::from_secs(1))),
        FakeInference::value(json!({"wrong": 1})),
    ]);
    let req = InferenceRequest {
        kind: AgentKind::Categorizer,
        cwd: "/data/runs/s".into(),
        model: None,
        system_prompt: "Summarise.".into(),
        prompt: "events".into(),
        budget: Some(Budget::usd(0.01).unwrap()),
        timeout: std::time::Duration::from_secs(5),
    };
    let g = w(generate::<Summary>(&inf, req.clone())).await.unwrap();
    assert_eq!(g.value.text, "short");
    assert!(matches!(
        w(generate::<Summary>(&inf, req.clone())).await,
        Err(InferenceError::Timeout(_))
    ));
    assert!(matches!(
        w(generate::<Summary>(&inf, req.clone())).await,
        Err(InferenceError::Mismatch { .. })
    ));
    let reqs = inf.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].0, req);
    assert_eq!(reqs[0].1["properties"]["text"]["type"], "string");
}

/// Claude Code resumed headless runs a turn only for a message (S3): a resumed script can't act
/// on its own.
#[tokio::test]
async fn a_resumed_session_plays_nothing_before_its_message() {
    let rt = FakeRuntime::new([Script {
        on_start: vec![Step::Hang],
        turns: vec![],
    }]);
    let s = spec(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        Path::new("/data/runs/r1"),
    );
    let r = rt.resume(s).await;
    assert!(matches!(r, Err(RuntimeError::Other(_))), "{r:?}");
    assert!(rt.record().actions().is_empty());
}
