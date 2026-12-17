#![allow(clippy::unwrap_used, clippy::panic)]
use super::*;
use armageddon_proto::local_api::Context;
use serde_json::{Value, json};

const HEAD: &str = "9f2e1b7c4d8a0e3f6b1c5d9a2e7f4b0c8d3a6e15";
const CHANGE: &str = "gitlab:mr:pay/api!123";
const TICKET: &str = "jira:issue:PAY-42";
const AT: &str = "2026-12-15T11:18:00Z";

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../fixtures/cards/move-pay42.json")).unwrap()
}

fn facts() -> Value {
    let event = |data: Value| {
        json!({"event":data,"bridge":"gitlab","revision":1,
        "observed_at": AT, "received_at": AT, "revised_at": AT})
    };
    let hello = |system: &str, id: &str, name: &str| {
        json!({
            "protocol":"1.0","bridge":{"name":system,"version":"1"},
            "base_url":"http://127.0.0.1:47900","system":system,"state":"ok",
            "account":{"id":id,"name":name},"scopes":[], "event_kinds":[],
            "request_kinds":[{"kind":"object"},{"kind":"test.ping"}],
            "action_kinds":[{"kind":"test.echo","label":"Check"}]
        })
    };
    let mut gitlab = hello("gitlab", "U0ZZZ", "zzz");
    gitlab["scopes"] = json!([{"id":"project:pay/api","label":"pay/api","kind":"project"}]);
    gitlab["event_kinds"] = json!(["change.opened", "pipeline.succeeded"]);
    let mut jira = hello("jira", "557058:zed", "zed");
    jira["action_kinds"].as_array_mut().unwrap().push(json!({"kind":"ticket.transition","label":"Move an issue","preconditions":["exists","ticket_status"]}));
    let description = "Refunds round half to even in minor units, per currency. Closes PAY-42.";
    json!({
        "gitlab":gitlab,"jira":jira,
        "opened":event(json!({"kind":"change.opened","id":CHANGE,"subject":CHANGE,
            "actor":{"id":"U0ZZZ","name":"zzz","is_me":true},"scope":"project:pay/api",
            "occurred_at":"2026-12-14T17:40:00Z","refs":[TICKET],"text":description})),
        "pipeline":event(json!({"kind":"pipeline.succeeded","id":"gitlab:pipeline:pay/api#5531",
            "subject":"gitlab:pipeline:pay/api#5531","scope":"project:pay/api",
            "occurred_at":"2026-12-15T08:58:00Z","refs":[CHANGE],
            "fields":{"status":"success","ref":"fix/refund-rounding","sha":HEAD}})),
        "change":{"bridge":"gitlab","fetched_at":"2026-12-15T11:16:00Z",
            "object":{"ref":CHANGE,"text":description,"fields":{
                "state":"opened","author":"zzz","source_branch":"fix/refund-rounding","head_sha":HEAD,
                "pipeline_status":"success","approvals":1,"approvals_required":2}}},
        "ticket": fixture()["context"]["objects"][0]
    })
}

fn check(f: &Value) -> Option<Draft> {
    Fix::select(
        &serde_json::from_value(f["opened"].clone()).unwrap(),
        &serde_json::from_value(f["pipeline"].clone()).unwrap(),
        &serde_json::from_value(f["gitlab"].clone()).unwrap(),
    )?
    .draft(
        &serde_json::from_value(f["change"].clone()).unwrap(),
        &serde_json::from_value(f["jira"].clone()).unwrap(),
        &serde_json::from_value(f["ticket"].clone()).unwrap(),
        AT.parse().unwrap(),
    )
}

#[test]
fn only_the_fixture_transition_leaves_the_workstream() {
    let f = facts();
    let card = check(&f).unwrap();
    let original = fixture();
    let payload = serde_json::to_value(card.transition).unwrap();
    assert_eq!(payload, original["payload"]);
    assert_eq!(
        serde_json::to_value(&card.packet.provenance).unwrap(),
        original["packet"]["provenance"]
    );
    assert!(card.packet.check().is_ok());
    assert!(card.packet.why_now.contains("pay/api!123"));
    assert!(!card.packet.why_now.contains("Thursday"));
    assert_eq!(card.packet.prepared_at, AT.parse().unwrap());
    let ids: Vec<_> = card
        .packet
        .sources
        .iter()
        .map(|s| {
            (
                s.bridge.as_ref().unwrap().as_str(),
                s.r#ref.as_ref().unwrap().as_str(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        [
            ("gitlab", CHANGE),
            ("gitlab", "gitlab:pipeline:pay/api#5531"),
            ("jira", TICKET)
        ]
    );
    let context = Context {
        objects: card.objects,
        ..Context::default()
    };
    context.check().unwrap();
    let jira: Hello = serde_json::from_value(f["jira"].clone()).unwrap();
    let kind = &jira.action_kinds[1];
    let fixed = crate::basis::preconditions(
        &"jira".try_into().unwrap(),
        &kind.kind,
        &payload,
        &kind.preconditions,
        &context,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(fixed).unwrap(),
        json!({"exists":true,"ticket_status":"In Progress"})
    );
    let saved = serde_json::to_string(&(context, card.packet)).unwrap();
    assert!(saved.contains(HEAD));
    assert!(!saved.contains("per currency") && !saved.contains("Partial refunds"));
}

#[track_caller]
fn refused(changes: &[(&str, Value)]) {
    let old = facts();
    assert!(check(&old).is_some());
    for (pointer, bad) in changes {
        let mut f = old.clone();
        *f.pointer_mut(pointer).unwrap() = bad.clone();
        assert!(check(&f).is_none(), "accepted {pointer}");
    }
}

#[test]
fn no_reads_for_an_unrelated_or_ambiguous_pipeline() {
    refused(&[
        ("/opened/event/refs", json!([])),
        ("/opened/event/refs", json!([TICKET, "jira:issue:PAY-43"])),
        ("/opened/event/refs", json!(["other:issue:PAY-42"])),
        ("/opened/event/actor/is_me", json!(false)),
        ("/opened/event/actor/id", json!("someone-else")),
        ("/opened/event/occurred_at", json!(AT)),
        ("/opened/bridge", json!("other")),
        ("/opened/revision", json!(0)),
        ("/pipeline/event/kind", json!("pipeline.failed")),
        (
            "/pipeline/event/refs",
            json!([CHANGE, "gitlab:mr:pay/api!124"]),
        ),
        ("/pipeline/event/refs", json!(["gitlab:mr:pay/app!123"])),
        ("/pipeline/event/fields/sha", json!("9f2e1b7")),
        ("/pipeline/event/fields/status", json!("running")),
        ("/pipeline/event/fields/status", json!(true)),
        ("/pipeline/event/scope", json!("project:other")),
        ("/gitlab/scopes", json!([])),
        ("/gitlab/account", Value::Null),
        ("/gitlab/system", json!("other")),
        ("/gitlab/event_kinds", json!(["pipeline.succeeded"])),
        ("/gitlab/request_kinds", json!([])),
    ]);
    for event in ["opened", "pipeline"] {
        for (key, value) in [
            ("deleted", json!(true)),
            ("truncated", json!(true)),
            ("request_id", json!("req_01JFAX3K6Q0W8M9V2B7N4C5D1E")),
        ] {
            let mut f = facts();
            f[event]["event"][key] = value;
            assert!(select(&f).is_none(), "{event} {key}");
        }
    }
}

fn select(f: &Value) -> Option<(String, String, String)> {
    let open = serde_json::from_value(f["opened"].clone()).unwrap();
    let pipeline = serde_json::from_value(f["pipeline"].clone()).unwrap();
    let gitlab = serde_json::from_value(f["gitlab"].clone()).unwrap();
    let fix = Fix::select(&open, &pipeline, &gitlab)?;
    Some((
        fix.change().to_string(),
        fix.ticket().to_string(),
        fix.head().to_string(),
    ))
}

#[test]
fn never_turn_title_text_or_a_second_reference_into_a_target() {
    let mut f = facts();
    f["pipeline"]["event"]["refs"] = json!(["gitlab:commit:unrelated", CHANGE]);
    f["opened"]["event"]["refs"] = json!(["slack:msg:other", TICKET]);
    assert_eq!(
        select(&f),
        Some((CHANGE.into(), TICKET.into(), HEAD.into()))
    );
    for change in [
        "gitlab:mr:pay/api!0",
        "gitlab:mr:pay/api!0123",
        "gitlab:mr:pay/@here!12",
        "gitlab:mr:pay/../api!1",
        "gitlab:mr:pay/api!123!2",
        "gitlab:mr:pay/api!1\u{202e}3",
        "gitlab:mr:pay/armb_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!3",
    ] {
        f["opened"]["event"]["subject"] = json!(change);
        f["pipeline"]["event"]["refs"] = json!([change]);
        assert!(select(&f).is_none());
    }
    for key in ["PAY-0", "PAY-01", "PAY-42!99", "PAY-42/CHK-1"] {
        let mut f = facts();
        f["opened"]["event"]["refs"] = json!([format!("jira:issue:{key}")]);
        assert!(select(&f).is_none());
    }
}

#[test]
fn recheck_the_current_fix_before_reading_the_ticket() {
    refused(&[
        ("/change/bridge", json!("gitlab-2")),
        ("/change/fetched_at", json!("2026-12-15T08:57:59Z")),
        ("/change/object/ref", json!("gitlab:mr:pay/api!124")),
        ("/change/object/fields/head_sha", json!("a".repeat(40))),
        ("/change/object/fields/state", json!("merged")),
        ("/change/object/fields/author", json!("sam")),
        ("/change/object/fields/source_branch", json!("other")),
        ("/change/object/fields/pipeline_status", json!("failed")),
        ("/change/object/text", json!("Refs PAY-42.")),
        ("/change/object/text", json!("Closes PAY-420.")),
        ("/change/object/text", json!("It no longer Closes PAY-42.")),
        (
            "/change/object/text",
            json!("> Earlier description. Closes PAY-42."),
        ),
    ]);
    let mut f = facts();
    f["change"]["object"]["fields"]["draft"] = json!(true);
    assert!(check(&f).is_none());
    f["change"]["object"]["fields"]["draft"] = json!(false);
    f["change"]["object"]["fields"]["author"] = json!("U0ZZZ");
    assert!(check(&f).is_some());
}

#[test]
fn both_the_current_assignee_and_the_status_guard_are_required() {
    refused(&[
        ("/ticket/bridge", json!("gitlab")),
        ("/ticket/object/ref", json!("jira:issue:PAY-43")),
        ("/ticket/object/fields/status", json!("In Review")),
        ("/ticket/object/fields/status", json!("Done")),
        ("/ticket/object/fields/assignee", json!("dana")),
        ("/jira/account", Value::Null),
        ("/jira/system", json!("other")),
        ("/jira/state", json!("needs_settings")),
        ("/jira/action_kinds/1/kind", json!("ticket.comment")),
        ("/jira/action_kinds/1/preconditions", json!(["exists"])),
        (
            "/jira/action_kinds/1/preconditions",
            json!(["ticket_status"]),
        ),
        ("/jira/request_kinds", json!([])),
    ]);
    let mut f = facts();
    f["ticket"]["object"]["fields"]["assignee"] = json!("557058:zed");
    assert!(check(&f).is_some());
}
