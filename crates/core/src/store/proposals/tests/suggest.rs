//! v0.3.0 Suggestions: `subagent.launch`, `workstream.add_folder`, `workstream.archive`,
//! `playbook.create`, `playbook.update`, `promise.add`, `bridge.setup`, and `rule.add`.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Defer, DeferProposal, DismissProposal, GetProposal, ProposalOrigin,
    RestoreProposal, SubagentCapability, Suggestion, What,
};
use armageddon_proto::local_api::workstreams::{
    CreateWorkstream, GetWorkstream, Priority, SetWorkstreamState, UpdateWorkstream,
    WorkstreamState,
};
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

#[test]
fn accept_workstream_archive_archives_workstream_logs_activity_and_sets_activity_reset() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-archive", "PAY-42 Refunds");
    let suggestion = Suggestion::WorkstreamArchive {
        reason: "PR merged, Jira moved to Done, and Dana confirmed on Slack.".into(),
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
    assert!(out.activity_reset);
    assert!(out.workstreams.contains(&ws));

    let detail = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert_eq!(detail.head.state, WorkstreamState::Archived);

    let act = store
        .activity(&ListActivity {
            workstream_id: ws.clone(),
            filter: ActivityFilter::All,
            archived: true,
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::WorkstreamChange { summary }
            if summary.contains("Archived workstream") && summary.contains("PR merged")
    )));
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::Disposition { proposal }
            if proposal.id == id && matches!(proposal.state, ProposalState::Accepted { .. })
    )));

    // Archiving a workstream that was already Done preserves its done_at timestamp.
    let done_ws = make_ws(&mut store, "ws-sug-archive-done", "PAY-43 Cleanup");
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: done_ws.clone(),
                state: WorkstreamState::Done,
            },
            t("10:10"),
        )
        .unwrap();
    let done_at_before: Option<i64> = store
        .connection()
        .query_row(
            "SELECT done_at FROM workstreams WHERE id = ?1",
            [done_ws.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(done_at_before.is_some());
    let (done_prop_id, _) = store
        .propose_suggestion(
            Some(&done_ws),
            &Suggestion::WorkstreamArchive {
                reason: "Already marked Done; ready to archive.".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:11"),
        )
        .unwrap();
    store
        .accept_suggestion(&AcceptSuggestion { id: done_prop_id }, t("10:12"))
        .unwrap();
    let done_at_after: Option<i64> = store
        .connection()
        .query_row(
            "SELECT done_at FROM workstreams WHERE id = ?1",
            [done_ws.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(done_at_after, done_at_before);
}

#[test]
fn propose_workstream_archive_deduplicates_respects_state_and_auto_withdraws_on_manual_archive() {
    let mut store = world();
    let ws = make_ws(&mut store, "ws-sug-archive-edge", "PAY-44 Edge Cases");

    // Requires a workstream.
    assert!(
        store
            .propose_suggestion(
                None,
                &Suggestion::WorkstreamArchive {
                    reason: "No workstream".into(),
                },
                ProposalOrigin::Proactive,
                None,
                None,
                t("10:00"),
            )
            .is_err()
    );

    // First proposal creates a pending suggestion.
    let (id1, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Initial summary".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:01"),
        )
        .unwrap();

    // Second proposal while still pending updates the single card in place instead of duplicating.
    let (id2, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Updated summary with confirmation".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:02"),
        )
        .unwrap();
    assert_eq!(id1, id2);
    let loaded = store.proposal(&GetProposal { id: id1.clone() }).unwrap();
    assert_eq!(
        loaded.brief.what,
        What::Suggestion(Suggestion::WorkstreamArchive {
            reason: "Updated summary with confirmation".into(),
        })
    );

    // While deferred, proposing archive again is refused so deferral is respected.
    store
        .defer(
            &DeferProposal {
                id: id1.clone(),
                until: Defer::Time {
                    at: t("12:00").into(),
                },
            },
            t("10:03"),
        )
        .unwrap();
    let deferred_err = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Try again while deferred".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:04"),
        )
        .unwrap_err();
    assert!(matches!(
        deferred_err,
        CallError::Refused(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Conflict
    ));

    // Restoring then dismissing allows proposing archive again later.
    store
        .restore(&RestoreProposal { id: id1.clone() }, t("10:05"))
        .unwrap();
    store
        .dismiss(&DismissProposal { id: id1.clone() }, t("10:06"))
        .unwrap();
    let (id3, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Now genuinely complete.".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:07"),
        )
        .unwrap();
    assert_ne!(id3, id1);

    // Manually archiving via update_workstream auto-withdraws the pending archive suggestion.
    store
        .update_workstream(
            &UpdateWorkstream {
                id: ws.clone(),
                title: None,
                goal: None,
                state: Some(WorkstreamState::Archived),
                priority: None,
            },
            t("10:08"),
        )
        .unwrap();
    let after_manual = store.proposal(&GetProposal { id: id3 }).unwrap();
    assert!(matches!(
        after_manual.brief.state,
        ProposalState::Withdrawn { .. }
    ));

    // Proposing archive on an already-archived workstream is refused with Conflict.
    let archived_err = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Already archived".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:09"),
        )
        .unwrap_err();
    assert!(matches!(
        archived_err,
        CallError::Refused(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Conflict
    ));

    // Reopening the workstream lets Lead propose archiving again; set_workstream_state also auto-withdraws.
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws.clone(),
                state: WorkstreamState::Doing,
            },
            t("10:10"),
        )
        .unwrap();
    let (id4, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamArchive {
                reason: "Follow-up work done too.".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:11"),
        )
        .unwrap();
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws,
                state: WorkstreamState::Archived,
            },
            t("10:12"),
        )
        .unwrap();
    let after_set_state = store.proposal(&GetProposal { id: id4 }).unwrap();
    assert!(matches!(
        after_set_state.brief.state,
        ProposalState::Withdrawn { .. }
    ));
}
