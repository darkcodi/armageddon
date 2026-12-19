//! Triage replay tests: replaying a recorded triage burst against identical, edited, and failing
//! answers, plus `replay_events` (Phase 5 Replay API) and backwards-compatible deserialization
//! of legacy 30-day `triage_records` (`tests/fixtures/triage/live.json`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use armageddon_agents::claude::ClaudeInference;
use armageddon_agents::fake::FakeInference;
use armageddon_agents::triage::{
    OpenWork, OpenWorkstream, Ruled, Skip, TriageConfig, TriageEvent, TriagePlaybook, TriageRecord,
    WorkstreamOp, replay, replay_events, triage_with_playbooks,
};
use armageddon_agents::{Generated, InferenceError};
use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ids::{PlaybookId, WorkstreamId};
use serde_json::{Value, json};

const LIVE: &str = "tests/fixtures/triage/live.json";
const PB_REPLY: &str = "pb_01JFQ000000000000000000001";
const PB_REVIEW: &str = "pb_01JFQ000000000000000000002";
const WS_1: &str = "ws_01JFZ0000000000000000000WS";

fn cfg() -> TriageConfig {
    TriageConfig::new(std::env::temp_dir())
}

fn at() -> Timestamp {
    "2026-12-15T11:10:00Z".parse().unwrap()
}

fn playbooks() -> Vec<TriagePlaybook> {
    vec![
        TriagePlaybook {
            id: PlaybookId::try_from(PB_REPLY).unwrap(),
            name: "Reply".into(),
            when: "Someone asks you a direct question that needs a reply.".into(),
        },
        TriagePlaybook {
            id: PlaybookId::try_from(PB_REVIEW).unwrap(),
            name: "Review".into(),
            when: "Someone requests your review on a code change.".into(),
        },
    ]
}

async fn recorded_story() -> TriageRecord {
    let verdicts = json!({
        "verdicts": [
            {
                "event": "e1",
                "playbook": null,
                "workstream_action": "none",
                "workstream_id": null,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": false,
                "why": "General release check-in."
            },
            {
                "event": "e2",
                "playbook": PB_REPLY,
                "workstream_action": "link",
                "workstream_id": WS_1,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": true,
                "why": "Dana asked you to look at PAY-42."
            },
            {
                "event": "e3",
                "playbook": PB_REVIEW,
                "workstream_action": "create",
                "workstream_id": null,
                "workstream_title": "Review retry budget",
                "workstream_state": "todo",
                "needs_you": true,
                "why": "Sam requested your review."
            }
        ]
    });
    let fake = FakeInference::new([Ok(Generated {
        value: verdicts,
        cost_usd: Some(0.002),
        usage: Default::default(),
        model: Some("haiku".into()),
        version: Some("fake".into()),
    })]);
    let events = vec![story()[0].clone(), story()[1].clone(), story()[2].clone()];
    triage_with_playbooks(&fake, &cfg(), events, &playbooks(), at())
        .await
        .record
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
async fn a_record_replayed_with_its_own_answer_has_no_differences() {
    let rec = recorded_story().await;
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

/// `why` is never a difference; playbook, needs_you, and workstream_action each are.
#[tokio::test]
async fn an_edited_answer_is_reported_field_by_field() {
    let rec = recorded_story().await;
    let id = rec.calls[0].refs[1].event.clone();
    let pb_review = PlaybookId::try_from(PB_REVIEW).unwrap();

    // 1) Changing `why` produces no difference.
    let fake_why = answering(&rec, |_, v| {
        let mut v = v.clone();
        v["verdicts"][1]["why"] = json!("completely different wording");
        v
    });
    assert_eq!(replay(&rec, &fake_why, &cfg()).await.differences, []);

    // 2) Changing `playbook` reports a single difference on playbook.
    let fake_pb = answering(&rec, |_, v| {
        let mut v = v.clone();
        v["verdicts"][1]["playbook"] = json!(PB_REVIEW);
        v
    });
    let r = replay(&rec, &fake_pb, &cfg()).await;
    assert_eq!(r.differences.len(), 1);
    assert_eq!(r.differences[0].event, id);
    assert_eq!(r.differences[0].replayed.playbook, Some(pb_review));
    assert_eq!(
        r.differences[0].recorded.needs_you,
        r.differences[0].replayed.needs_you
    );

    // 3) Changing `needs_you` reports a single difference on needs_you.
    let fake_ny = answering(&rec, |_, v| {
        let mut v = v.clone();
        v["verdicts"][1]["needs_you"] = json!(false);
        v
    });
    let r = replay(&rec, &fake_ny, &cfg()).await;
    assert_eq!(r.differences.len(), 1);
    assert_ne!(
        r.differences[0].recorded.needs_you,
        r.differences[0].replayed.needs_you
    );

    // 4) Changing `workstream_action` to hide reports a difference and drops playbook/needs_you.
    let fake_ws = answering(&rec, |_, v| {
        let mut v = v.clone();
        v["verdicts"][1]["workstream_action"] = json!("hide");
        v["verdicts"][1]["workstream_id"] = Value::Null;
        v
    });
    let r = replay(&rec, &fake_ws, &cfg()).await;
    assert_eq!(r.differences.len(), 1);
    assert_eq!(r.differences[0].replayed.workstream_op, WorkstreamOp::Hide);
    assert_eq!(r.differences[0].replayed.playbook, None);
    assert!(!r.differences[0].replayed.needs_you);
}

#[tokio::test]
async fn a_call_that_fails_on_replay_is_reported() {
    let rec = recorded_story().await;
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

#[tokio::test]
async fn replay_events_runs_stage1_with_playbooks_and_reports_cost_micros() {
    let pbs = playbooks();
    let mut e = story()[1].clone();
    e.open_work = OpenWork {
        workstreams: vec![OpenWorkstream {
            id: WorkstreamId::try_from(WS_1).unwrap(),
            title: "PAY-42 Refund rounding".into(),
            state: "doing".into(),
            goal: "Ship rounding fix".into(),
            latest_note: Some("Waiting on review".into()),
        }],
        runs: Vec::new(),
        proposals: Vec::new(),
    };
    let fake = FakeInference::new([Ok(Generated {
        value: json!({
            "verdicts": [{
                "event": "e1",
                "playbook": PB_REPLY,
                "workstream_action": "link",
                "workstream_id": WS_1,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": true,
                "why": "Needs your reply on PAY-42."
            }]
        }),
        cost_usd: Some(0.0025),
        usage: Default::default(),
        model: Some("haiku".into()),
        version: Some("fake".into()),
    })]);
    let out = replay_events(vec![e], &pbs, &fake, &cfg()).await;
    assert_eq!(out.cost_micros, 2_500);
    assert_eq!(out.triaged.verdicts.len(), 1);
    let (_, verdict) = &out.triaged.verdicts[0];
    assert_eq!(
        verdict.playbook,
        Some(PlaybookId::try_from(PB_REPLY).unwrap())
    );
    assert_eq!(verdict.playbook_name.as_deref(), Some("Reply"));
    assert_eq!(
        verdict.workstream_op,
        WorkstreamOp::Link {
            workstream: WorkstreamId::try_from(WS_1).unwrap()
        }
    );
    assert!(verdict.needs_you);
    let (req, _) = &fake.requests()[0];
    assert!(req.prompt.contains("Ship rounding fix"));
    assert!(req.prompt.contains(PB_REPLY));
}

#[test]
fn legacy_live_record_still_deserializes_cleanly() {
    let rec: TriageRecord = serde_json::from_str(&std::fs::read_to_string(LIVE).unwrap()).unwrap();
    assert_eq!(rec.events.len(), 10);
    assert!(matches!(rec.events[2].ruled, Ruled::Decided(_)));
    assert!(matches!(rec.events[3].ruled, Ruled::Decided(_)));
    assert_eq!(rec.events[9].ruled, Ruled::Skip(Skip::Mine));
    assert_eq!(rec.calls.len(), 1);
    assert_eq!(rec.calls[0].refs.len(), 7);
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
    let t = triage_with_playbooks(&inf, &c, story(), &playbooks(), at()).await;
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
