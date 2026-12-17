//! A triage record replayed: the live call's own record (`tests/fixtures/triage/live.json`,
//! from `live_triage_of_the_story`) against its own answer, an edited one and an error.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use armageddon_agents::claude::ClaudeInference;
use armageddon_agents::fake::FakeInference;
use armageddon_agents::triage::{
    Floor, Kind, Playbook, Ruled, Skip, TriageConfig, TriageEvent, TriageRecord, replay, triage,
};
use armageddon_agents::{Generated, InferenceError};
use armageddon_proto::Timestamp;
use serde_json::{Value, json};

const LIVE: &str = "tests/fixtures/triage/live.json";

fn live() -> TriageRecord {
    serde_json::from_str(&std::fs::read_to_string(LIVE).unwrap()).unwrap()
}

fn cfg() -> TriageConfig {
    TriageConfig::new(std::env::temp_dir())
}

/// A fake that answers each call of `record` with `output(i, recorded)`.
fn answering(record: &TriageRecord, output: impl Fn(usize, &Value) -> Value) -> FakeInference {
    FakeInference::new(record.calls.iter().enumerate().map(|(i, c)| {
        Ok(Generated {
            value: output(i, c.output.as_ref().unwrap()),
            cost_usd: Some(0.001),
            usage: Default::default(),
            model: Some("fake".into()),
            version: Some("fake".into()),
        })
    }))
}

#[tokio::test]
async fn the_live_record_replayed_with_its_own_answer_has_no_differences() {
    let rec = live();
    assert!(!rec.calls.is_empty());
    let fake = answering(&rec, |_, v| v.clone());
    let r = replay(&rec, &fake, &cfg()).await;
    assert_eq!(r.differences, []);
    assert_eq!(r.errors, []);
    assert!((r.cost_usd - 0.001 * rec.calls.len() as f64).abs() < 1e-9);
    // Sent again exactly as it was.
    for ((req, schema), c) in fake.requests().iter().zip(&rec.calls) {
        assert_eq!(req.system_prompt, c.system_prompt);
        assert_eq!(req.prompt, c.prompt);
        assert_eq!(schema, &c.schema);
        assert_eq!(req.model, c.model_asked);
    }
}

/// `why_now` is never a difference; kind, needs_you and playbook each are.
#[tokio::test]
async fn an_edited_answer_is_reported_field_by_field() {
    let rec = live();
    let out = rec.calls[0].output.clone().unwrap();
    let verdicts = out["verdicts"].as_array().unwrap();
    // A verdict the floor and the noise rule leave as the model gave it.
    let k = verdicts
        .iter()
        .position(|v| v["kind"] != "noise" && v["kind"] != "incident")
        .expect("a verdict that is neither noise nor incident");
    let id = rec.calls[0]
        .refs
        .iter()
        .find(|r| r.r#ref == verdicts[k]["event"])
        .unwrap()
        .event
        .clone();
    let edits: [(&str, Value); 4] = [
        ("kind", json!("incident")),
        (
            "needs_you",
            json!(!verdicts[k]["needs_you"].as_bool().unwrap()),
        ),
        (
            "playbook",
            json!(if verdicts[k]["playbook"] == "fix" {
                "review"
            } else {
                "fix"
            }),
        ),
        ("why_now", json!("something else entirely")),
    ];
    for (field, value) in edits {
        let fake = answering(&rec, |i, v| {
            let mut v = v.clone();
            if i == 0 {
                v["verdicts"][k][field] = value.clone();
            }
            v
        });
        let r = replay(&rec, &fake, &cfg()).await;
        if field == "why_now" {
            assert_eq!(r.differences, [], "{field}");
            continue;
        }
        assert_eq!(r.differences.len(), 1, "{field}: {:?}", r.differences);
        let d = &r.differences[0];
        assert_eq!(d.event, id);
        let (was, is) = (d.recorded, d.replayed);
        match field {
            "kind" => {
                assert_eq!(is.kind, Kind::Incident);
                assert_eq!((was.needs_you, was.playbook), (is.needs_you, is.playbook));
            }
            "needs_you" => {
                assert_ne!(was.needs_you, is.needs_you);
                assert_eq!((was.kind, was.playbook), (is.kind, is.playbook));
            }
            _ => {
                assert_ne!(was.playbook, is.playbook);
                assert!(matches!(
                    is.playbook,
                    Some(Playbook::Fix | Playbook::Review)
                ));
                assert_eq!((was.kind, was.needs_you), (is.kind, is.needs_you));
            }
        }
    }
}

/// A replayed noise verdict on an event addressed to you is raised, as it was in triage.
#[tokio::test]
async fn a_replay_keeps_the_floors() {
    let rec = live();
    let c = &rec.calls[0];
    let dana = c
        .refs
        .iter()
        .position(|r| r.event.id().as_str() == "slack:msg:C0123:1734200001.000100")
        .unwrap();
    assert_eq!(rec.events[1].ruled, Ruled::Ask(Some(Floor::Mention)));
    let fake = answering(&rec, |_, v| {
        let mut v = v.clone();
        v["verdicts"][dana]["kind"] = json!("noise");
        v
    });
    let r = replay(&rec, &fake, &cfg()).await;
    assert_eq!(r.differences.len(), 1, "{:?}", r.differences);
    let is = r.differences[0].replayed;
    assert_eq!(
        (is.kind, is.needs_you, is.playbook),
        (Kind::Update, false, None)
    );
}

#[tokio::test]
async fn a_call_that_fails_on_replay_is_reported() {
    let rec = live();
    let fake = FakeInference::new(rec.calls.iter().map(|_| {
        Err(InferenceError::Failed {
            subtype: "error_max_budget_usd".into(),
            errors: vec!["Reached maximum budget".into()],
            cost_usd: Some(0.01),
        })
    }));
    let r = replay(&rec, &fake, &cfg()).await;
    assert_eq!(r.differences, []);
    assert_eq!(r.errors.len(), rec.calls.len());
    assert_eq!(r.errors[0].0, 0);
    assert!(
        r.errors[0].1.contains("error_max_budget_usd"),
        "{:?}",
        r.errors
    );
    assert_eq!(r.cost_usd, 0.0);
}

#[test]
fn the_live_record_is_the_story() {
    let rec = live();
    assert_eq!(rec.events.len(), 10);
    let by_rule = |i: usize| &rec.events[i].ruled;
    assert!(matches!(by_rule(2), Ruled::Decided(v) if v.kind == Kind::Review));
    assert!(matches!(by_rule(3), Ruled::Decided(v) if v.kind == Kind::Incident));
    assert_eq!(by_rule(9), &Ruled::Skip(Skip::Mine));
    let c = &rec.calls[0];
    assert_eq!(c.refs.len(), 7);
    assert!(c.error.is_none());
    assert!(
        c.model.as_deref().is_some_and(|m| m.contains("haiku")),
        "{:?}",
        c.model
    );
    assert!(
        c.version
            .as_deref()
            .is_some_and(|v| v.contains("Claude Code")),
        "{:?}",
        c.version
    );
    assert!(
        c.cost_usd.is_some_and(|x| x > 0.0 && x < 0.05),
        "{:?}",
        c.cost_usd
    );
}

// ---- the live call -------------------------------------------------------------------------

fn ev(i: usize, v: Value) -> TriageEvent {
    let mut base = json!({
        "id": format!("slack:msg:C0123:17342{i:05}.000100"),
        "kind": "message.channel",
        "occurred_at": format!("2026-12-15T{:02}:{:02}:00Z", 9 + i / 6, (i * 10) % 60),
        "subject": format!("slack:thread:C0123:17342{i:05}.000100"),
        "location": {"label": "#team-payments"},
    });
    for (k, x) in v.as_object().cloned().unwrap_or_default() {
        base[k] = x;
    }
    TriageEvent::new(serde_json::from_value(base).unwrap())
}

fn person(id: &str, name: &str, display: &str) -> Value {
    json!({"id": id, "name": name, "display_name": display})
}

/// BRIEF §10's morning, as ten events.
fn story() -> Vec<TriageEvent> {
    let sam = person("U0SAM", "sam", "Sam Patel");
    let dana = person("U0DANA", "dana", "Dana Kim");
    let mut events = vec![
        ev(
            0,
            json!({"actor": sam, "text": "Release is Thursday, anything blocking?"}),
        ),
        ev(
            1,
            json!({"kind": "message.mention", "actor": dana, "mentions_me": true,
            "text": "@zzz can you look at PAY-42 before the release?",
            "context": [{"text": "Release is Thursday, anything blocking?", "actor": sam}]}),
        ),
        ev(
            2,
            json!({"id": "gitlab:mr:pay/api!118", "kind": "change.review_requested",
            "subject": "gitlab:mr:pay/api!118", "actor": sam,
            "location": {"label": "pay/api"}, "subject_title": "Retry budget for PaymentClient",
            "title": "Sam requested your review"}),
        ),
        ev(
            3,
            json!({"id": "splunk:alert:checkout-p95:1102", "kind": "alert.fired",
            "subject": "splunk:search:checkout-p95", "location": {"label": "checkout-p95"},
            "title": "checkout-p95 over threshold",
            "text": "p95 went from 420 ms to 910 ms at 11:02",
            "fields": {"severity": "high"}}),
        ),
        ev(
            4,
            json!({"id": "gitlab:pipeline:pay/api:120-1", "kind": "pipeline.failed",
            "subject": "gitlab:mr:pay/api!120", "location": {"label": "pay/api"},
            "subject_title": "Billing: move to minor units",
            "title": "Pipeline failed", "text": "test_proration failed in job cargo-test"}),
        ),
        ev(
            5,
            json!({"id": "jira:issue:PAY-57", "kind": "ticket.assigned",
            "subject": "jira:issue:PAY-57", "actor": dana, "location": {"label": "PAY"},
            "subject_title": "PAY-57 Refund webhook retries",
            "title": "Dana Kim assigned PAY-57 to you"}),
        ),
        ev(
            6,
            json!({"id": "jira:comment:OPS-7:2", "kind": "ticket.commented",
            "subject": "jira:issue:OPS-7", "actor": person("U0PRIYA", "priya", "Priya Nair"),
            "location": {"label": "OPS"}, "subject_title": "OPS-7 Rotate staging certificates",
            "text": "Staging certs are rotated on stg-1. I'll do stg-2 tomorrow morning."}),
        ),
        ev(
            7,
            json!({"location": {"label": "#checkout-oncall"},
            "actor": {"id": "B0DEPLOY", "name": "deploy-bot", "is_bot": true},
            "text": "v2.31.0 reached production (pay/api, pay/web)."}),
        ),
        ev(
            8,
            json!({"actor": person("U0MARCO", "marco", "Marco Rossi"),
            "text": "Anyone up for lunch at 12:30? Thinking ramen."}),
        ),
        ev(
            9,
            json!({"actor": {"id": "U0ZZZ", "name": "zzz", "display_name": "Zed Ward",
            "is_me": true}, "text": "Yes, I'm on PAY-42 now."}),
        ),
    ];
    events[1].workstream = Some("PAY-42 Refund rounding".into());
    events[2].workstream = Some("Review: pay/api!118 retry budget".into());
    events[4].workstream = Some("Billing: move to minor units".into());
    events[6].workstream = Some("OPS-7 Rotate staging certificates".into());
    events
}

fn on_path(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .expect("claude on PATH")
}

/// One haiku call on the story, about $0.01. Writes its record to
/// `$TMPDIR/triage-live/live.json`; read it for anything private before it becomes the
/// fixture.
#[tokio::test]
#[ignore = "calls Claude: about $0.01"]
async fn live_triage_of_the_story() {
    let dir = std::env::temp_dir().join("triage-live");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let inf = ClaudeInference::new(on_path("claude"), std::env::vars_os());
    let mut c = TriageConfig::new(work);
    c.model = Some("haiku".into());
    let at: Timestamp = "2026-12-15T11:10:00Z".parse().unwrap();
    let t = triage(&inf, &c, story(), at).await;
    let out = Path::new(&dir).join("live.json");
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&t.record).unwrap() + "\n",
    )
    .unwrap();
    for (id, v) in &t.verdicts {
        println!("{id:?}: {v:?}");
    }
    println!("record: {}", out.display());
    let call = &t.record.calls[0];
    println!("cost: {:?}, {} ms", call.cost_usd, call.duration_ms);
    assert_eq!(call.error, None);
}
