//! `ClaudeInference` against `fake-claude`: each way a call can end.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use armageddon_agents::claude::ClaudeInference;
use armageddon_agents::{AgentKind, InferenceError, InferenceRequest, generate};
use common::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Question,
    Fyi,
    Noise,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Triage {
    kind: Kind,
    needs_reply: bool,
}

fn request(d: &Dirs, timeout: Duration) -> InferenceRequest {
    InferenceRequest {
        kind: AgentKind::Categorizer,
        cwd: d.work.clone(),
        model: None,
        system_prompt: "Classify the event.".into(),
        prompt: "Dana asks you to review MR 482 before 3pm.".into(),
        timeout,
    }
}

async fn call(
    steps: Value,
    timeout: Duration,
) -> (
    Dirs,
    Result<armageddon_agents::Generated<Triage>, InferenceError>,
) {
    let d = Dirs::new(&json!({ "inference": steps }));
    let inf = ClaudeInference::new(fake_claude(), d.parent_env());
    let r = within(
        timeout + BOUND,
        "the call",
        generate::<Triage>(&inf, request(&d, timeout)),
    )
    .await;
    (d, r)
}

fn result(extra: Value) -> Value {
    let mut r = json!({"type": "result", "subtype": "success", "is_error": false,
        "total_cost_usd": 0.0002, "usage": {"input_tokens": 1280, "output_tokens": 12},
        "session_id": "x", "result": ""});
    if let (Some(r), Value::Object(e)) = (r.as_object_mut(), extra) {
        r.extend(e);
    }
    json!({"emit": r})
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn structured_output_becomes_the_type() {
    let (d, r) = call(
        json!([result(
            json!({"structured_output": {"kind": "question", "needs_reply": true}})
        )]),
        MINUTE,
    )
    .await;
    let g = r.unwrap();
    assert_eq!(
        g.value,
        Triage {
            kind: Kind::Question,
            needs_reply: true
        }
    );
    assert_eq!(g.cost_usd, Some(0.0002));
    assert_eq!(g.usage.input_tokens, 1280);
    // The prompt went on stdin; the schema went without its draft.
    assert_eq!(
        std::fs::read_to_string(d.log.join("stdin.txt")).unwrap(),
        "Dana asks you to review MR 482 before 3pm."
    );
    let argv = d.argv();
    let schema: Value =
        serde_json::from_str(&argv[argv.iter().position(|a| a == "--json-schema").unwrap() + 1])
            .unwrap();
    assert!(schema.get("$schema").is_none(), "{schema}");
    assert_eq!(schema["required"], json!(["kind", "needs_reply"]));
    let at = |f: &str| argv[argv.iter().position(|a| a == f).unwrap() + 1].clone();
    assert_eq!(at("--system-prompt"), "Classify the event.");
    assert_eq!(at("--model"), "sonnet");
    assert!(argv.contains(&"--no-session-persistence".to_owned()));
    assert!(!d.env().contains_key("ANTHROPIC_API_KEY"));
}

#[tokio::test]
async fn the_model_and_the_version_are_read_for_every_call() {
    let d = Dirs::new(&json!({ "inference": [result(json!({
        "structured_output": {"kind": "fyi", "needs_reply": false},
        "modelUsage": {"claude-haiku-5-5": {"inputTokens": 3}}
    }))] }));
    let inf = ClaudeInference::new(fake_claude(), d.parent_env());
    for n in 1..=2 {
        let g = within(
            MINUTE,
            "the call",
            generate::<Triage>(&inf, request(&d, MINUTE)),
        )
        .await
        .unwrap();
        assert_eq!(g.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(g.version.as_deref(), Some("9.9.9 (Fake Claude)"));
        let log = std::fs::read_to_string(d.log.join("version.log")).unwrap();
        // Once for each call, in the call's folder.
        assert_eq!(log.lines().count(), n, "{log}");
        assert!(
            log.lines().all(|l| std::path::Path::new(l) == d.work),
            "{log}"
        );
    }
}

/// `--version` is read up to 4 KiB, and kept only as one short printable line; what isn't
/// a version doesn't fail the call.
#[tokio::test]
async fn a_version_that_isnt_one_is_none() {
    let cases: [(&str, &str, &str, Option<&str>); 4] = [
        (
            "plain",
            "9.9.9 (Fake Claude)\n",
            "0",
            Some("9.9.9 (Fake Claude)"),
        ),
        // 1 MiB after a version line: more than a version.
        ("1 MiB", "9.9.9 (Fake Claude)\n", "1048576", None),
        ("bidi", "9.9.9 \u{202e}(Fake Claude)\n", "0", None),
        ("long", "", "101", None),
    ];
    for (name, text, pad, want) in cases {
        let d = Dirs::new(&json!({ "inference": [result(json!({
            "structured_output": {"kind": "fyi", "needs_reply": false}
        }))] }));
        let mut env = d.parent_env();
        env.push(("FAKE_CLAUDE_VERSION_TEXT".into(), text.into()));
        env.push(("FAKE_CLAUDE_VERSION_PAD".into(), pad.into()));
        let inf = ClaudeInference::new(fake_claude(), env);
        let started = Instant::now();
        let g = within(
            MINUTE,
            "the call",
            generate::<Triage>(&inf, request(&d, MINUTE)),
        )
        .await
        .unwrap();
        assert_eq!(g.version.as_deref(), want, "{name}");
        // Not the version's 10 s timeout.
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
    }
}

#[tokio::test]
async fn output_of_another_shape_is_a_mismatch() {
    let (_d, r) = call(
        json!([result(
            json!({"structured_output": {"kind": "urgent", "needs_reply": true}})
        )]),
        MINUTE,
    )
    .await;
    match r {
        Err(InferenceError::Mismatch { path, message }) => {
            assert_eq!(path, "kind");
            assert!(message.contains("urgent"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failed_result_is_failed() {
    let (_d, r) = call(
        json!([
            result(json!({"subtype": "error_max_turns", "is_error": true,
                "errors": ["Reached maximum number of turns"]})),
            {"exit": 1}
        ]),
        MINUTE,
    )
    .await;
    assert_eq!(
        r.unwrap_err(),
        InferenceError::Failed {
            subtype: "error_max_turns".into(),
            errors: vec!["Reached maximum number of turns".into()],
            // A failed call still says what it spent, for the governor to charge.
            cost_usd: Some(0.0002),
        }
    );
}

#[tokio::test]
async fn a_failed_result_keeps_what_claude_code_said() {
    let limit = "You've hit your limit · resets 9pm (Europe/Berlin)";
    for (said, want) in [
        // An API error ends as a `success` that is an error, with its text as the result.
        (
            json!({"is_error": true, "result": limit, "api_error_status": 429}),
            vec![limit],
        ),
        (
            json!({"is_error": true, "result": limit, "errors": ["More"]}),
            vec![limit, "More"],
        ),
        (
            json!({"is_error": true, "api_error_status": 529}),
            vec!["API Error: 529"],
        ),
        // Another subtype is a failure too, whatever `is_error` says.
        (
            json!({"subtype": "error_max_turns", "errors": ["Reached maximum number of turns (1)"]}),
            vec!["Reached maximum number of turns (1)"],
        ),
    ] {
        let (_d, r) = call(json!([result(said), {"exit": 1}]), MINUTE).await;
        match r {
            Err(InferenceError::Failed { errors, .. }) => assert_eq!(errors, want),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn an_exit_without_a_result_keeps_stderr() {
    // What 2.1.348 does with a schema that names its draft.
    let (_d, r) = call(
        json!([
            {"stderr": "Error: --json-schema is not a valid JSON Schema: no schema with key or ref \"https://json-schema.org/draft/2020-12/schema\""},
            {"exit": 1}
        ]),
        MINUTE,
    )
    .await;
    match r {
        Err(InferenceError::Exit { code, stderr }) => {
            assert_eq!(code, Some(1));
            assert!(stderr.contains("not a valid JSON Schema"), "{stderr}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_result_without_output_is_no_output() {
    let (_d, r) = call(json!([result(json!({}))]), MINUTE).await;
    assert_eq!(
        r.unwrap_err(),
        InferenceError::NoOutput {
            cost_usd: Some(0.0002)
        }
    );
}

#[tokio::test]
async fn a_hang_times_out_and_is_ended() {
    let t = Instant::now();
    let (_d, r) = call(json!(["hang"]), Duration::from_millis(300)).await;
    assert_eq!(
        r.unwrap_err(),
        InferenceError::Timeout(Duration::from_millis(300))
    );
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_session_role_is_refused() {
    let d = Dirs::new(&json!({}));
    let inf = ClaudeInference::new(fake_claude(), d.parent_env());
    let mut req = request(&d, MINUTE);
    req.kind = AgentKind::Lead;
    assert!(matches!(
        w(generate::<Triage>(&inf, req)).await,
        Err(InferenceError::Spec(_))
    ));
    assert!(!d.log.exists(), "nothing should have run");
}

#[tokio::test]
async fn a_schema_with_no_canonical_form_is_refused_before_running() {
    use armageddon_agents::{Inference, SpecError};
    let d = Dirs::new(&json!({}));
    let inf = ClaudeInference::new(fake_claude(), d.parent_env());
    let schema = json!({"type": "integer", "maximum": u64::MAX});
    assert!(matches!(
        w(inf.generate_json(request(&d, MINUTE), schema)).await,
        Err(InferenceError::Spec(SpecError::NotCanonical(_)))
    ));
    assert!(!d.log.exists(), "nothing should have run");
}

#[allow(unsafe_code)]
fn alive(pid: i32) -> bool {
    // SAFETY: kill with signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn a_call_dropped_part_way_ends_its_claude() {
    let d = Dirs::new(&json!({ "inference": ["hang"] }));
    let inf = ClaudeInference::new(fake_claude(), d.parent_env());
    // The caller gives up long before the call's own timeout.
    let cut = tokio::time::timeout(
        Duration::from_secs(1),
        generate::<Triage>(&inf, request(&d, MINUTE)),
    )
    .await;
    assert!(cut.is_err(), "the call should still have been running");
    let pid: i32 = std::fs::read_to_string(d.log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let gone = within(Duration::from_secs(10), "the fake's end", async {
        // Killed at once; reaped by the runtime soon after.
        while alive(pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    gone.await;
}
