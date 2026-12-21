//! v0.3.0 Suggestions: `subagent.launch`, `workstream.add_folder`, `workstream.archive`,
//! `workstream.unlink_events`, `playbook.create`, `playbook.update`, `promise.add`,
//! `bridge.setup`, and `rule.add`.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
use armageddon_proto::local_api::events::{EventCatStatus, ListEvents, RelinkEvent};
use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Defer, DeferProposal, DismissProposal, GetProposal, ProposalOrigin,
    RestoreProposal, SubagentCapability, Suggestion, UnlinkEvent, What,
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

#[test]
fn accept_workstream_unlink_events_unlinks_cleans_fast_links_preserves_other_ws_and_logs_activity()
{
    use crate::store::agents::categorizer::{
        CategorizationBatch, CategorizeAction, CategorizeItem, FastLinkRuleTargetInput,
        FastLinkTarget, UpsertFastLinkRule,
    };
    use crate::store::events::last_change;
    use armageddon_proto::local_api::events::EventStatusFilter;
    use armageddon_proto::{Event, PerItem};

    let mut store = world();
    let splunk = BridgeId::try_from("splunk").unwrap();
    let ws_a = make_ws(&mut store, "ws-unlink-a", "PAY-42 Refunds");
    let ws_b = make_ws(&mut store, "ws-unlink-b", "Lunch & Social");
    store.begin_intake().unwrap();

    let ev_only_a: Event = serde_json::from_value(serde_json::json!({
        "id": "splunk:event:app~8~4E1F:8:1@1797328500001",
        "kind": "query.result",
        "occurred_at": "2026-12-15T10:01:00Z",
        "scope": "query:lunch",
        "subject": "splunk:search:armageddon/lunch",
        "text": "Anyone want tacos for lunch?",
        "actor": { "id": "U1", "name": "dana", "display_name": "Dana Kim" }
    }))
    .unwrap();
    let ev_both: Event = serde_json::from_value(serde_json::json!({
        "id": "splunk:event:app~8~4E1F:8:2@1797328500002",
        "kind": "query.result",
        "occurred_at": "2026-12-15T10:02:00Z",
        "scope": "query:social",
        "subject": "splunk:search:armageddon/social",
        "text": "Team social at 5pm",
        "actor": { "id": "U2", "name": "sam" }
    }))
    .unwrap();
    let ev_keep: Event = serde_json::from_value(serde_json::json!({
        "id": "splunk:event:app~8~4E1F:8:3@1797328500003",
        "kind": "query.result",
        "occurred_at": "2026-12-15T10:03:00Z",
        "scope": "query:deploy",
        "subject": "splunk:search:armageddon/deploy",
        "text": "Rounding fix deployed to staging"
    }))
    .unwrap();

    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[
                PerItem::Valid(ev_only_a.clone()),
                PerItem::Valid(ev_both.clone()),
                PerItem::Valid(ev_keep.clone()),
            ],
            t("10:04"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through = last_change(store.connection()).unwrap();

    store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:05").into(),
            through,
            new_proposals: vec![],
            items: vec![
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: ev_only_a.id.clone(),
                    why: Some("Misrouted by categorizer".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone()],
                    },
                    fast_link_key: Some("tpl:tacos".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: ev_both.id.clone(),
                    why: Some("Linked to both".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone(), ws_b.clone()],
                    },
                    fast_link_key: Some("tpl:social".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: ev_keep.id.clone(),
                    why: Some("Actually about PAY-42".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone()],
                    },
                    fast_link_key: None,
                },
            ],
            fast_link_rules: vec![
                UpsertFastLinkRule {
                    rule_key: "tpl:tacos".into(),
                    bridge: splunk.clone(),
                    event_kind: "query.result".into(),
                    subject: "splunk:search:armageddon/lunch".into(),
                    meta_key: String::new(),
                    token_len: 5,
                    template: "Anyone want <*> for lunch?".into(),
                    target: FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone()]),
                    hits_delta: 1,
                },
                UpsertFastLinkRule {
                    rule_key: "tpl:social".into(),
                    bridge: splunk.clone(),
                    event_kind: "query.result".into(),
                    subject: "splunk:search:armageddon/social".into(),
                    meta_key: String::new(),
                    token_len: 4,
                    template: "Team social at <*>".into(),
                    target: FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone(), ws_b.clone()]),
                    hits_delta: 1,
                },
            ],
        })
        .unwrap();

    let (prop_id, _) = store
        .propose_suggestion(
            Some(&ws_a),
            &Suggestion::WorkstreamUnlinkEvents {
                events: vec![
                    UnlinkEvent {
                        bridge: splunk.clone(),
                        event_id: ev_only_a.id.clone(),
                        label: Some("forged model text should be overwritten".into()),
                        occurred_at: None,
                    },
                    UnlinkEvent {
                        bridge: splunk,
                        event_id: ev_both.id.clone(),
                        label: None,
                        occurred_at: None,
                    },
                ],
                reason: "Unrelated lunch/social chatter misrouted by categorizer.".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:06"),
        )
        .unwrap();

    // Proposal labels and timestamps are grounded from stored events, never model text.
    let loaded = store
        .proposal(&GetProposal {
            id: prop_id.clone(),
        })
        .unwrap();
    let What::Suggestion(Suggestion::WorkstreamUnlinkEvents { events, reason }) = loaded.brief.what
    else {
        panic!("expected WorkstreamUnlinkEvents");
    };
    assert_eq!(
        reason,
        "Unrelated lunch/social chatter misrouted by categorizer."
    );
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].label.as_deref(),
        Some("Dana Kim: Anyone want tacos for lunch?")
    );
    assert_eq!(events[0].occurred_at, Some(ev_only_a.occurred_at));
    assert_eq!(events[1].label.as_deref(), Some("sam: Team social at 5pm"));
    assert_eq!(events[1].occurred_at, Some(ev_both.occurred_at));

    // Before accept, all 3 events are still linked to ws_a (I1).
    let before_a = store
        .list_events(&ListEvents {
            workstream_id: Some(ws_a.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(before_a.items.len(), 3);

    let cursor_before = store.begin_intake().unwrap();

    // Accept the suggestion.
    let (brief, out) = store
        .accept_suggestion(
            &AcceptSuggestion {
                id: prop_id.clone(),
            },
            t("10:07"),
        )
        .unwrap();
    assert!(matches!(brief.state, ProposalState::Accepted { .. }));
    assert!(out.workstreams.contains(&ws_a));
    let bumped_seq = out
        .intake_through
        .expect("ev_only_a must bump change_seq for Categorizer re-evaluation");

    // ws_a now has only ev_keep; ws_b still keeps ev_both!
    let after_a = store
        .list_events(&ListEvents {
            workstream_id: Some(ws_a.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(after_a.items.len(), 1);
    assert_eq!(after_a.items[0].event.event.id, ev_keep.id);

    let after_b = store
        .list_events(&ListEvents {
            workstream_id: Some(ws_b.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(after_b.items.len(), 1);
    assert_eq!(after_b.items[0].event.event.id, ev_both.id);

    // ev_only_a moved back to Pending with the Lead's unlink reason so Categorizer re-evaluates it.
    let all_events = store.list_events(&ListEvents::default()).unwrap();
    let row_only_a = all_events
        .items
        .iter()
        .find(|r| r.event.event.id == ev_only_a.id)
        .unwrap();
    assert_eq!(row_only_a.status, EventCatStatus::Pending);
    assert!(row_only_a.why.as_deref().is_some_and(|w| {
        w.contains("Unlinked from PAY-42 Refunds") && w.contains("categorizer")
    }));

    let pending_events = store
        .list_events(&ListEvents {
            status: Some(EventStatusFilter::Pending),
            ..Default::default()
        })
        .unwrap();
    assert!(
        pending_events
            .items
            .iter()
            .any(|r| r.event.event.id == ev_only_a.id)
    );
    let discarded_events = store
        .list_events(&ListEvents {
            status: Some(EventStatusFilter::Discarded),
            ..Default::default()
        })
        .unwrap();
    assert!(
        !discarded_events
            .items
            .iter()
            .any(|r| r.event.event.id == ev_only_a.id)
    );

    // Categorizer intake sees only ev_only_a (not ev_both, which is still linked to ws_b)
    // carrying structured Lead unlink feedback.
    let requeued = store.intake_after(cursor_before, 10, 1024 * 1024).unwrap();
    assert_eq!(requeued.len(), 1);
    assert_eq!(requeued[0].seq, bumped_seq);
    assert_eq!(requeued[0].event.event.id, ev_only_a.id);
    assert!(!requeued[0].already_categorized);
    assert_eq!(
        requeued[0].unlinked_from,
        vec![crate::store::EventUnlink {
            workstream_id: ws_a.clone(),
            workstream_title: "PAY-42 Refunds".into(),
            reason: "Unrelated lunch/social chatter misrouted by categorizer.".into(),
        }]
    );

    // Fast-link rule for ev_only_a (which only targeted ws_a) was deleted;
    // the shared rule for ev_both dropped ws_a and retained ws_b!
    let rules = store.active_fast_link_rules(t("10:08").into()).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].rule_key, "tpl:social");
    assert_eq!(rules[0].target, FastLinkTarget::Workstreams(vec![ws_b]));

    // Activity logs both the WorkstreamChange and the accepted Disposition.
    let act = store
        .activity(&ListActivity {
            workstream_id: ws_a.clone(),
            filter: ActivityFilter::All,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::WorkstreamChange { summary }
            if summary.contains("Unlinked 2 events") && summary.contains("categorizer")
    )));
    assert!(act.items.iter().any(|i| matches!(
        &i.item,
        Happened::Disposition { proposal }
            if proposal.id == prop_id && matches!(proposal.state, ProposalState::Accepted { .. })
    )));

    // Manually relinking ev_only_a back to ws_a clears its prior unlink rejection for ws_a.
    store
        .relink_event(
            &RelinkEvent {
                bridge: BridgeId::try_from("splunk").unwrap(),
                event_id: ev_only_a.id.clone(),
                workstream_ids: vec![ws_a],
            },
            t("10:09"),
        )
        .unwrap();
    let after_manual = store.intake_after(cursor_before, 10, 1024 * 1024).unwrap();
    assert_eq!(after_manual.len(), 1);
    assert!(after_manual[0].unlinked_from.is_empty());
}

#[test]
fn propose_workstream_unlink_events_validates_deduplicates_and_auto_withdraws_on_manual_relink() {
    use armageddon_proto::{Event, PerItem};

    let mut store = world();
    let slack = BridgeId::try_from("slack").unwrap();
    let ws = make_ws(&mut store, "ws-unlink-edge", "PAY-45 Edge Cases");

    let ev1: Event = serde_json::from_value(serde_json::json!({
        "id": "slack:msg:C2:200.1",
        "kind": "message.channel",
        "occurred_at": "2026-12-15T10:01:00Z",
        "scope": "channel:C2",
        "subject": "slack:msg:C2:200.1",
        "text": "Wrong event 1"
    }))
    .unwrap();
    let ev2: Event = serde_json::from_value(serde_json::json!({
        "id": "slack:msg:C2:200.2",
        "kind": "message.channel",
        "occurred_at": "2026-12-15T10:02:00Z",
        "scope": "channel:C2",
        "subject": "slack:msg:C2:200.2",
        "text": "Unlinked event 2"
    }))
    .unwrap();
    store
        .ingest_events(
            &slack,
            &[PerItem::Valid(ev1.clone()), PerItem::Valid(ev2.clone())],
            t("10:03"),
        )
        .unwrap();
    store
        .relink_event(
            &RelinkEvent {
                bridge: slack.clone(),
                event_id: ev1.id.clone(),
                workstream_ids: vec![ws.clone()],
            },
            t("10:04"),
        )
        .unwrap();

    let mk_ev = |id: &armageddon_proto::EventId| UnlinkEvent {
        bridge: slack.clone(),
        event_id: id.clone(),
        label: None,
        occurred_at: None,
    };

    // Refuses when event is not linked to this workstream.
    let err = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamUnlinkEvents {
                events: vec![mk_ev(&ev2.id)],
                reason: "Not linked".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:05"),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        CallError::Refused(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Conflict
    ));

    // Refuses empty events list and duplicate events.
    assert!(
        store
            .propose_suggestion(
                Some(&ws),
                &Suggestion::WorkstreamUnlinkEvents {
                    events: vec![],
                    reason: "Empty".into(),
                },
                ProposalOrigin::Proactive,
                None,
                None,
                t("10:05"),
            )
            .is_err()
    );
    assert!(
        store
            .propose_suggestion(
                Some(&ws),
                &Suggestion::WorkstreamUnlinkEvents {
                    events: vec![mk_ev(&ev1.id), mk_ev(&ev1.id)],
                    reason: "Duplicate".into(),
                },
                ProposalOrigin::Proactive,
                None,
                None,
                t("10:05"),
            )
            .is_err()
    );

    // Proposing twice for the same event set updates in place.
    let (id1, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamUnlinkEvents {
                events: vec![mk_ev(&ev1.id)],
                reason: "First reason".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:06"),
        )
        .unwrap();
    let (id2, _) = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamUnlinkEvents {
                events: vec![mk_ev(&ev1.id)],
                reason: "Updated reason".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:07"),
        )
        .unwrap();
    assert_eq!(id1, id2);
    let loaded = store.proposal(&GetProposal { id: id1.clone() }).unwrap();
    assert!(matches!(
        loaded.brief.what,
        What::Suggestion(Suggestion::WorkstreamUnlinkEvents { ref reason, .. })
            if reason == "Updated reason"
    ));

    // Deferring prevents re-proposing the same event set until restored/dismissed.
    store
        .defer(
            &DeferProposal {
                id: id1.clone(),
                until: Defer::Time {
                    at: t("12:00").into(),
                },
            },
            t("10:08"),
        )
        .unwrap();
    let deferred_err = store
        .propose_suggestion(
            Some(&ws),
            &Suggestion::WorkstreamUnlinkEvents {
                events: vec![mk_ev(&ev1.id)],
                reason: "While deferred".into(),
            },
            ProposalOrigin::Proactive,
            None,
            None,
            t("10:09"),
        )
        .unwrap_err();
    assert!(matches!(
        deferred_err,
        CallError::Refused(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Conflict
    ));

    // Manually unlinking ev1 via events.relink auto-withdraws the open suggestion!
    let (_, _, executed) = store
        .relink_event_with_effects(
            &RelinkEvent {
                bridge: slack,
                event_id: ev1.id,
                workstream_ids: vec![],
            },
            t("10:10"),
        )
        .unwrap();
    assert!(executed.withdrawn.contains(&id1));
    assert!(executed.workstreams.contains(&ws));
    let after_relink = store.proposal(&GetProposal { id: id1 }).unwrap();
    assert!(matches!(
        after_relink.brief.state,
        ProposalState::Withdrawn { .. }
    ));
}
