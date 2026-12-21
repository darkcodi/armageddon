//! v0.3.0 Suggestions: `subagent.launch`, `workstream.add_folder`, `playbook.create`,
//! `playbook.update`, `promise.add`, `bridge.setup`, and `rule.add`.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, ProposalOrigin, SubagentCapability, Suggestion,
};
use armageddon_proto::local_api::workstreams::{CreateWorkstream, GetWorkstream, Priority};
use armageddon_proto::{OpaqueId, Ref};

use super::*;
use crate::effects::SubagentLaunchRequest;

fn make_ws(store: &mut Store, key: &str, title: &str) -> armageddon_proto::local_api::WorkstreamId {
    store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from(key).unwrap(),
                title: title.into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            t("09:00"),
        )
        .unwrap()
        .0
        .id
}

#[test]
fn accept_workstream_add_folder_grants_folder_and_logs_activity() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-folder", "Checkout");
    let suggestion = Suggestion::WorkstreamAddFolder {
        path: "/home/dev/pay-api".into(),
        reason: "Need to inspect and patch webhook retries".into(),
    };
    let (id, _) = store
        .propose_suggestion(
            Some(&ws),
            &suggestion,
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:00"),
        )
        .unwrap();
    let (brief, out) = store
        .accept_suggestion(&AcceptSuggestion { id: id.clone() }, t("10:01"))
        .unwrap();
    assert!(matches!(brief.state, ProposalState::Accepted { .. }));
    assert!(out.subagent_launches.is_empty());

    let detail = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert_eq!(detail.folders, vec!["/home/dev/pay-api"]);

    let act = store
        .activity(&ListActivity {
            workstream_id: ws,
            filter: ActivityFilter::All,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::WorkstreamChange { summary } if summary.contains("/home/dev/pay-api")
    )));
}

#[test]
fn accept_playbook_create_and_update_modify_playbooks_table() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-pb", "Ops");
    let create = Suggestion::PlaybookCreate {
        name: "Auto triage alerts".into(),
        prompt: "Check logs and summarize root cause.".into(),
        autonomy: PlaybookAutonomy::AutonomousReadSubagents,
        model: Some("sonnet".parse().unwrap()),
        reason: "Seen 3 similar alerts this week".into(),
    };
    let (create_id, _) = store
        .propose_suggestion(
            Some(&ws),
            &create,
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:00"),
        )
        .unwrap();
    store
        .accept_suggestion(&AcceptSuggestion { id: create_id }, t("10:01"))
        .unwrap();

    let list = store.list_playbooks().unwrap().playbooks;
    assert_eq!(list.len(), 1);
    let pb = &list[0];
    assert_eq!(pb.name, "Auto triage alerts");
    assert_eq!(pb.prompt, "Check logs and summarize root cause.");
    assert_eq!(pb.autonomy, PlaybookAutonomy::AutonomousReadSubagents);
    assert_eq!(pb.model.as_ref().map(|m| m.as_str()), Some("sonnet"));

    let update = Suggestion::PlaybookUpdate {
        playbook_id: pb.id.clone(),
        name: "Auto triage alerts v2".into(),
        prompt: "Check logs, correlate deploys, summarize root cause.".into(),
        autonomy: PlaybookAutonomy::ProposeOnly,
        model: None,
        reason: "Tighten autonomy after noisy run".into(),
    };
    let (update_id, _) = store
        .propose_suggestion(
            Some(&ws),
            &update,
            ProposalOrigin::UserChat,
            Some(&pb.id),
            None,
            t("10:02"),
        )
        .unwrap();
    store
        .accept_suggestion(&AcceptSuggestion { id: update_id }, t("10:03"))
        .unwrap();

    let after = store.get_playbook(&pb.id).unwrap();
    assert_eq!(after.name, "Auto triage alerts v2");
    assert_eq!(
        after.prompt,
        "Check logs, correlate deploys, summarize root cause."
    );
    assert_eq!(after.autonomy, PlaybookAutonomy::ProposeOnly);
    assert!(after.model.is_none());
}

#[test]
fn accept_promise_add_creates_commitment_and_logs_activity() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-prom", "Promises");
    let suggestion = Suggestion::PromiseAdd {
        to: None,
        text: "Share RCA doc with team".into(),
        due: Some(jiff::civil::date(2026, 12, 18)),
    };
    let (id, _) = store
        .propose_suggestion(
            Some(&ws),
            &suggestion,
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:00"),
        )
        .unwrap();
    store
        .accept_suggestion(&AcceptSuggestion { id }, t("10:01"))
        .unwrap();

    let detail = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert_eq!(detail.commitments.len(), 1);
    assert_eq!(detail.commitments[0].text, "Share RCA doc with team");
    assert_eq!(
        detail.commitments[0].due,
        Some(jiff::civil::date(2026, 12, 18))
    );

    let act = store
        .activity(&ListActivity {
            workstream_id: ws,
            filter: ActivityFilter::All,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::WorkstreamChange { summary } if summary.contains("Share RCA doc")
    )));
}

#[test]
fn accept_subagent_launch_emits_launch_request_in_executed() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-sub", "Subagent Launch");
    let suggestion = Suggestion::SubagentLaunch {
        title: "Fix retry backoff".into(),
        task: "Inspect webhook.rs and add exponential backoff".into(),
        capability: SubagentCapability::WriteFolders,
        model: Some("sonnet".parse().unwrap()),
        why: "Retries are hammering partner endpoint".into(),
    };
    let (id, _) = store
        .propose_suggestion(
            Some(&ws),
            &suggestion,
            ProposalOrigin::Playbook,
            None,
            None,
            t("10:00"),
        )
        .unwrap();
    let (brief, out) = store
        .accept_suggestion(&AcceptSuggestion { id: id.clone() }, t("10:01"))
        .unwrap();
    assert!(matches!(brief.state, ProposalState::Accepted { .. }));
    assert_eq!(
        out.subagent_launches,
        vec![SubagentLaunchRequest {
            workstream: Some(ws),
            proposal: id,
            title: "Fix retry backoff".into(),
            task: "Inspect webhook.rs and add exponential backoff".into(),
            capability: SubagentCapability::WriteFolders,
            model: Some("sonnet".parse().unwrap()),
            why: "Retries are hammering partner endpoint".into(),
        }]
    );
}

#[test]
fn bridge_needs_settings_suggests_once_and_withdraws_on_fix() {
    let mut store = world();
    let slack = bridge("slack");
    let out1 = store
        .bridge_needs_settings(&slack, true, t("10:00"))
        .unwrap();
    assert_eq!(out1.suggested.len(), 1);
    let out2 = store
        .bridge_needs_settings(&slack, true, t("10:01"))
        .unwrap();
    assert!(out2.suggested.is_empty());
    let out3 = store
        .bridge_needs_settings(&slack, false, t("10:02"))
        .unwrap();
    assert_eq!(out3.withdrawn, out1.suggested);
    let _ = Ref::try_from("jira:issue:PAY-1").unwrap();
}
