//! Real reservations and private one-shot doubles only.

use armageddon_agents::{
    InferenceError, Role,
    claude::ClaudeInference,
    fake::{FakeInference, ManualWall},
    governor::{GovernedInference, Governor, Limit, Limits, MemoryLedger, Outcome},
    playbook::commitments::{Config, ExtractError, PreflightError, Running, extract},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, timeout};

use super::{
    AT, Facts, Prepared,
    common::{Dirs, fake_claude},
    data, sent,
};

const WAIT: Duration = Duration::from_secs(5);

fn config() -> Config {
    Config {
        cwd: std::env::temp_dir(),
        settings: serde_json::from_value(json!({
            "role":"summarize","model":"summarize-test","at_once":1,"per_run_micros":250000
        }))
        .unwrap(),
        deadline: Instant::now() + WAIT,
    }
}

fn pay() -> Prepared {
    let card: Value =
        serde_json::from_str(include_str!("../../../../fixtures/cards/reply-dana.json")).unwrap();
    Facts::new()
        .batch(&[sent(card["payload"]["text"].as_str().unwrap())])
        .unwrap()
}

async fn world() -> (Governor, MemoryLedger) {
    let ledger = MemoryLedger::default();
    let governor = Governor::open(
        Limits::new(Limit::new(1)),
        Arc::new(ledger.clone()),
        Arc::new(ManualWall::new(
            AT.parse().unwrap(),
            jiff::tz::TimeZone::UTC,
        )),
    )
    .await
    .unwrap();
    (governor, ledger)
}

async fn charged(gov: &Governor, ledger: &MemoryLedger, micros: u64, estimated: bool) {
    timeout(WAIT, async {
        while gov.status().roles[&Role::Summarize].running > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let entries = ledger.entries();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.reservation.role, Role::Summarize);
    assert!(entry.reservation.session.is_none());
    assert_eq!(ledger.charges()[&entry.reservation.id], 1);
    let charge = entry.charge.unwrap();
    assert_eq!(charge.usd, micros);
    assert_eq!(charge.estimated, estimated);
}

async fn yes(_: Running) -> Result<(), PreflightError> {
    Ok(())
}

#[tokio::test]
async fn private_process_receives_one_tool_free_pay_42_call_after_the_claim() {
    let p = pay();
    let answer = json!({"commitments":data(&p)});
    let d = Dirs::new(
        &json!({"inference":[{"emit":{"type":"result","subtype":"success","is_error":false,
        "total_cost_usd":0.03,"structured_output":answer}}]}),
    );
    let raw = ClaudeInference::new(fake_claude(), d.parent_env());
    let cfg = || Config {
        cwd: d.work.clone(),
        ..config()
    };
    assert!(matches!(
        extract(&raw, pay(), cfg(), yes).await,
        Err(ExtractError::Refused)
    ));
    let (gov, ledger) = world().await;
    let model = GovernedInference::new(raw, gov.clone());
    let id = p.batch().clone();
    let before = d.log.join("stdin.txt");
    let log = ledger.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let done = extract(&model, p, cfg(), move |claim| async move {
        assert!(!before.exists());
        assert!(claim.batch == id);
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reservation.id, claim.run);
        assert_eq!(entries[0].reservation.most, Some(250000));
        assert!(entries[0].charge.is_none());
        assert_eq!(claim.settings, config().settings);
        assert!(tx.send(claim).is_ok());
        Ok(())
    })
    .await
    .unwrap();
    assert!(done.running == rx.await.unwrap());
    assert_eq!(done.candidates.len(), 1);
    assert_eq!(done.candidates[0].due.to_string(), "2026-12-16");
    charged(&gov, &ledger, 30000, false).await;
    let args = d.argv();
    let at = |f: &str| &args[args.iter().position(|s| s == f).unwrap() + 1];
    assert_eq!(at("--tools"), "");
    assert_eq!(at("--max-budget-usd"), "0.25");
    assert_eq!(at("--model"), "summarize-test");
    assert!(at("--json-schema").contains("commitments"));
    for flag in [
        "--strict-mcp-config",
        "--no-session-persistence",
        "--restricted",
        "--disable-slash-commands",
    ] {
        assert!(args.iter().any(|s| s == flag));
    }
    for word in [
        "--mcp-config",
        "--resume",
        "--session-id",
        "PAY-42",
        "U0ZZZ",
        answer["commitments"][0]["handle"].as_str().unwrap(),
    ] {
        assert!(!args.iter().any(|s| s.contains(word)));
    }
    let stdin = std::fs::read_to_string(d.log.join("stdin.txt")).unwrap();
    assert!(stdin.contains("PAY-42") && !stdin.contains("private"));
    assert_eq!(std::fs::read_dir(&d.work).unwrap().count(), 0);
}

#[tokio::test]
async fn invalid_settings_and_role_never_queue_or_claim() {
    let (gov, ledger) = world().await;
    let fake = FakeInference::default();
    let inference = GovernedInference::new(fake.clone(), gov);
    for i in 0..7 {
        let mut cfg = config();
        match i {
            0 => cfg.settings.at_once = 0,
            1 => cfg.settings.at_once = 17,
            2 => cfg.settings.per_run_micros = Some(1),
            3 => cfg.settings.per_day_micros = Some(u64::MAX),
            4 => cfg.settings.model = "SECRET".try_into().unwrap(),
            5 => cfg.settings.role = armageddon_proto::local_api::proposals::AgentRole::Drafter,
            _ => cfg.cwd = "relative".into(),
        }
        assert!(
            extract(&inference, pay(), cfg, |_| async {
                panic!("invalid settings claimed")
            })
            .await
            .is_err()
        );
    }
    assert!(ledger.entries().is_empty());
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn preflight_refusals_release_at_zero_and_never_replay() {
    for e in [
        PreflightError::Changed,
        PreflightError::Disabled,
        PreflightError::Unavailable,
    ] {
        let (gov, ledger) = world().await;
        let fake = FakeInference::default();
        let inference = GovernedInference::new(fake.clone(), gov.clone());
        let result = extract(&inference, pay(), config(), move |_| async move { Err(e) }).await;
        assert_eq!(result.err(), Some(ExtractError::Preflight(e)));
        assert!(fake.requests().is_empty());
        charged(&gov, &ledger, 0, false).await;
    }
}

#[tokio::test(start_paused = true)]
async fn one_deadline_covers_queue_and_held_writer() {
    let fake = FakeInference::default();
    let (gov, ledger) = world().await;
    let slot = gov.permit(Role::Summarize, None).await.unwrap();
    let model = GovernedInference::new(fake.clone(), gov.clone());
    let r = extract(&model, pay(), config(), |_| async {
        panic!("claimed while queued")
    })
    .await;
    assert_eq!(r.err(), Some(ExtractError::Timeout));
    assert_eq!(ledger.entries().len(), 1);
    assert!(gov.status().queue.is_empty());
    slot.finish(Outcome::NothingRan).await.unwrap();
    for late in [false, true] {
        let (gov, ledger) = world().await;
        let model = GovernedInference::new(fake.clone(), gov.clone());
        let r = extract(&model, pay(), config(), move |_| async move {
            if late {
                tokio::time::advance(WAIT).await;
                Ok(())
            } else {
                std::future::pending().await
            }
        })
        .await;
        assert_eq!(r.err(), Some(ExtractError::Timeout));
        assert!(fake.requests().is_empty());
        charged(&gov, &ledger, 0, false).await;
    }
}

#[tokio::test]
async fn cancellation_during_claim_or_after_launch_never_retries() {
    for started in [false, true] {
        let (gov, ledger) = world().await;
        let d = Dirs::new(&json!({"inference":["hang"]}));
        let model = GovernedInference::new(
            ClaudeInference::new(fake_claude(), d.parent_env()),
            gov.clone(),
        );
        let cfg = Config {
            cwd: d.work.clone(),
            ..config()
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            extract(&model, pay(), cfg, move |_| async move {
                tx.send(()).unwrap();
                if started {
                    Ok(())
                } else {
                    std::future::pending().await
                }
            })
            .await
        });
        timeout(WAIT, rx).await.unwrap().unwrap();
        let stdin = d.log.join("stdin.txt");
        if started {
            timeout(WAIT, async {
                while !stdin.exists() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        task.abort();
        assert!(task.await.is_err_and(|e| e.is_cancelled()));
        charged(&gov, &ledger, if started { 250000 } else { 0 }, started).await;
        assert_eq!(stdin.exists(), started);
    }
}

#[tokio::test]
async fn failed_settlement_withholds_a_valid_answer_and_a_decline() {
    for decline in [false, true] {
        let p = pay();
        let items = if decline { json!([]) } else { data(&p) };
        let (gov, ledger) = world().await;
        ledger.fail_charge(true);
        let fake = FakeInference::new([FakeInference::value(json!({"commitments":items}))]);
        let model = GovernedInference::new(fake.clone(), gov.clone());
        let result = extract(&model, p, config(), yes).await;
        assert_eq!(result.err(), Some(ExtractError::Settlement));
        assert_eq!(gov.status().roles[&Role::Summarize].running, 0);
        assert_eq!(ledger.entries().len(), 1);
        assert!(ledger.entries()[0].charge.is_none());
        assert_eq!(fake.requests().len(), 1);
    }
}

#[tokio::test]
async fn decline_consumes_the_batch_malformed_or_failed_calls_return_no_private_data() {
    for i in 0..5 {
        let p = pay();
        let item = data(&p)[0].clone();
        let answer = match i {
            0 => FakeInference::value(json!({"commitments":[]})),
            1 => FakeInference::value(json!({"commitments":[item,item]})),
            2 => FakeInference::value(json!({"commitments":[{"quote":"SECRET"}]})),
            3 => FakeInference::value(json!({"commitments":data(&pay())})),
            _ => Err(InferenceError::Failed {
                subtype: "SECRET".into(),
                errors: vec!["private".into()],
                cost_usd: Some(0.01),
            }),
        };
        let (gov, ledger) = world().await;
        let fake = FakeInference::new([answer]);
        let model = GovernedInference::new(fake.clone(), gov.clone());
        let mut cfg = config();
        cfg.settings.per_run_micros = None;
        let result = extract(&model, p, cfg, yes).await;
        if i == 0 {
            let done = result.unwrap();
            assert!(done.candidates.is_empty());
            assert_eq!(done.running.batch.members.len(), 1);
        } else {
            let e = result.err().unwrap();
            assert_eq!(
                e,
                if i == 4 {
                    ExtractError::Unavailable
                } else {
                    ExtractError::Answer
                }
            );
            assert!(!format!("{e:?} {e}").contains("SECRET"));
        }
        charged(&gov, &ledger, if i == 4 { 10000 } else { 0 }, false).await;
        let calls = fake.requests();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.role, Role::Summarize);
        assert!(calls[0].0.budget.is_none());
        assert_eq!(calls[0].1, Prepared::schema());
    }
}

#[tokio::test]
async fn a_duplicate_field_failed_exit_or_startup_reason_cannot_become_a_decline() {
    for (field, code) in [
        (
            r#""structured_output":{"commitments":[],"commitments":[]}"#,
            0,
        ),
        (
            r#""structured_output":{},"structured_output":{"commitments":[]}"#,
            0,
        ),
        (
            r#""startup_failure_reason":{},"structured_output":{"commitments":[]}"#,
            0,
        ),
        (r#""structured_output":{"commitments":[]}"#, 1),
    ] {
        let raw = format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.03,{field}}}"#
        );
        let d = Dirs::new(&json!({"inference":[{"raw":raw},{"exit":code}]}));
        let (gov, ledger) = world().await;
        let model = GovernedInference::new(
            ClaudeInference::new(fake_claude(), d.parent_env()),
            gov.clone(),
        );
        let cfg = Config {
            cwd: d.work.clone(),
            ..config()
        };
        assert_eq!(
            extract(&model, pay(), cfg, yes).await.err(),
            Some(ExtractError::Answer)
        );
        charged(&gov, &ledger, 30000, false).await;
    }
}
