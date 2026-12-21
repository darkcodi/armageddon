//! Targeted v0.3.0 core tests:
//! 1. Clean V1 schema & `PRAGMA application_id = 0x41524D33` rejection of non-ARM3 DBs.
//! 2. Workstream CRUD (0-event create, Urgent priority, folders, update, delete blocking &
//!    detaching sent proposals + returning owned SessionIds, promises CRUD).
//! 3. Categorizer batch (M:N linking, in-batch + cross-batch pending proposal attachment,
//!    approve with overrides, merge, discard, undelivered wake tracking, `events.list`,
//!    `events.relink`).

use armageddon_proto::local_action::MAX_FOLDER_PATH_BYTES;
use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::events::{
    EventCatStatus, EventStatusFilter, ListEvents, RelinkEvent,
};
use armageddon_proto::local_api::ids::{SessionId, WorkstreamId, WorkstreamProposalId};
use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};
use armageddon_proto::local_api::workstreams::{
    AddCommitment, ApproveWorkstreamProposal, CreateWorkstream, DeleteCommitment, DeleteWorkstream,
    DiscardWorkstreamProposal, GetWorkstream, MAX_WORKSTREAM_FOLDERS, MergeWorkstreamProposal,
    Priority, SetWorkstreamFolders, UpdateCommitment, UpdateWorkstream, WorkstreamState,
};
use armageddon_proto::{Event, OpaqueId, PerItem};

use super::*;
use crate::store::agents::{
    AgentsError, CategorizationBatch, CategorizeAction, CategorizeItem, FastLinkBatch,
    FastLinkRuleTargetInput, FastLinkTarget, NewWorkstreamProposal, SessionRecord,
    TEMPLATE_RULE_TTL_SECS, UpsertFastLinkRule,
};
use crate::store::events::last_change;
use crate::store::schema::{APPLICATION_ID, MIGRATIONS, REBUILDS};
use crate::store::{Store, StoreError};

fn make_event(id: &str, subject: &str, occurred: &str, text: &str) -> PerItem<Event> {
    serde_json::from_value(json!({
        "id": id,
        "kind": "message.channel",
        "occurred_at": format!("2026-12-15T{occurred}:00Z"),
        "scope": "c",
        "subject": subject,
        "text": text,
        "actor": {"id": "U0DANA", "name": "dana"}
    }))
    .unwrap()
}

#[test]
fn clean_v1_schema_sets_arm3_application_id_and_rejects_foreign_db() {
    assert_eq!(MIGRATIONS.len(), 5);
    assert!(REBUILDS.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let arm3_path = dir.path().join("arm3.db");
    let store = Store::open(&arm3_path).unwrap();
    let app_id: i32 = store
        .connection()
        .pragma_query_value(None, "application_id", |r| r.get(0))
        .unwrap();
    assert_eq!(app_id, APPLICATION_ID);
    assert_eq!(app_id, 0x4152_4D33);
    drop(store);

    // Reopening the ARM3 DB succeeds cleanly.
    let reopened = Store::open(&arm3_path).unwrap();
    drop(reopened);

    // An existing non-empty DB with a different application_id is refused.
    let legacy_path = dir.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&legacy_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE old_table (id INTEGER PRIMARY KEY);
             PRAGMA application_id = 0x12345678;",
        )
        .unwrap();
    }
    let err = match Store::open(&legacy_path) {
        Ok(_) => panic!("expected IncompatibleSchema"),
        Err(e) => e,
    };
    assert!(
        matches!(
            err,
            StoreError::IncompatibleSchema {
                found: 0x1234_5678,
                expected: 0x4152_4D33
            }
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn workstream_crud_folders_promises_and_safe_delete() {
    let mut store = world();

    // Create with 0 links/events, Urgent priority, and folders.
    let (head, _) = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-zero").unwrap(),
                title: "Outage response".into(),
                goal: Some("Restore webhooks".into()),
                priority: Priority::Urgent,
                links: vec![],
                folders: vec!["/repo/api".into()],
            },
            t("09:00"),
        )
        .unwrap();
    let ws = head.id.clone();
    assert_eq!(head.priority, Priority::Urgent);
    assert_eq!(head.folders, vec!["/repo/api"]);

    // Update title, goal, state, priority.
    let updated = store
        .update_workstream(
            &UpdateWorkstream {
                id: ws.clone(),
                title: Some("Webhook outage".into()),
                goal: Some(Some("Fix retries".into())),
                state: Some(WorkstreamState::Doing),
                priority: Some(Priority::High),
            },
            t("09:05"),
        )
        .unwrap();
    assert_eq!(updated.title, "Webhook outage");
    assert_eq!(updated.state, WorkstreamState::Doing);
    assert_eq!(updated.priority, Priority::High);

    // Folders add/set/remove.
    let with_folders = store
        .set_workstream_folders(
            &SetWorkstreamFolders {
                id: ws.clone(),
                folders: vec!["/repo/api".into(), "/repo/worker".into()],
            },
            t("09:06"),
        )
        .unwrap();
    assert_eq!(with_folders.folders, vec!["/repo/api", "/repo/worker"]);
    assert!(
        store
            .remove_workstream_folder(&ws, "/repo/worker", t("09:07"))
            .unwrap()
    );

    // Promises CRUD.
    let promise = store
        .add_commitment(
            &AddCommitment {
                workstream: ws.clone(),
                to: None,
                text: "Post incident update".into(),
                due: Some(jiff::civil::date(2026, 12, 15)),
            },
            t("09:08"),
        )
        .unwrap();
    let edited = store
        .update_commitment(
            &UpdateCommitment {
                id: promise.id.clone(),
                to: None,
                text: Some("Post final RCA".into()),
                due: None,
                done: Some(true),
            },
            t("09:09"),
        )
        .unwrap();
    assert_eq!(edited.text, "Post final RCA");
    assert!(edited.done_at.is_some());
    store
        .delete_commitment(&DeleteCommitment { id: promise.id }, t("09:10"))
        .unwrap();
    assert!(
        store
            .workstream(&GetWorkstream { id: ws.clone() })
            .unwrap()
            .commitments
            .is_empty()
    );

    // Attach an owned session.
    let ses = SessionId::try_from("ses_01JFWS00000000000000000001").unwrap();
    let mut rec = SessionRecord {
        id: ses.clone(),
        kind: AgentKind::Lead,
        capability: SubagentCapability::ReadOnly,
        workstream: Some(ws.clone()),
        parent_session: None,
        playbook: None,
        label: None,
        cwd: "/tmp/lead".into(),
        claude_session_id: "0193f000-0000-7000-8000-000000000099".into(),
        model: "sonnet".parse().unwrap(),
        state: serde_json::from_value(
            json!({"state": "queued", "why": "at_once", "since": t("09:10")}),
        )
        .unwrap(),
        queued_turn: None,
        given_through: 0,
        pressed_through: 0,
        started_at: t("09:10").into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    };
    store.save_session(&rec, t("09:10").into()).unwrap();
    rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
    rec.running_since = Some(t("09:10").into());
    store.save_session(&rec, t("09:10").into()).unwrap();

    // Add one pending proposal and one sent proposal.
    let mut p_pending = dev(&previews()[0], "del-pending");
    p_pending.workstream = Target::Existing { id: ws.clone() };
    let pending_id = store
        .propose(&p_pending, &Author::You, &Accept, t("09:11"))
        .unwrap()
        .0
        .proposal;

    let mut p_sent = dev(&previews()[3], "del-sent");
    p_sent.workstream = Target::Existing { id: ws.clone() };
    let sent_id = store
        .propose(&p_sent, &Author::You, &Accept, t("09:12"))
        .unwrap()
        .0
        .proposal;
    let done = store
        .approve(&approve_params(&store, &sent_id), t("09:13"))
        .unwrap();
    let ProposalState::Sending { approval, .. } = done.answer.state else {
        panic!("expected Sending");
    };

    // Delete must be blocked with Conflict while an action is Sending.
    let blocked =
        refused(store.delete_workstream(&DeleteWorkstream { id: ws.clone() }, t("09:14")));
    assert_eq!(blocked.code, ApiErrorCode::Conflict);

    // Settle action to Sent; delete now succeeds, detaches sent proposal, withdraws pending,
    // and returns owned session IDs.
    store
        .outcome_pushed(
            &bridge("slack"),
            super::results::outcome(
                &approval.idempotency_key,
                armageddon_proto::ActionStatus::Succeeded,
                t("09:15"),
            ),
            t("09:15"),
        )
        .unwrap();
    let stopped = store
        .delete_workstream(&DeleteWorkstream { id: ws.clone() }, t("09:16"))
        .unwrap();
    assert_eq!(stopped, vec![ses]);
    assert!(matches!(
        get(&store, &pending_id).brief.state,
        ProposalState::Withdrawn { .. }
    ));
    let sent_ws: Option<String> = store
        .connection()
        .query_row(
            "SELECT workstream_id FROM proposals WHERE id = ?1",
            [sent_id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent_ws, None);
    assert!(matches!(
        get(&store, &sent_id).brief.state,
        ProposalState::Sent { .. }
    ));
}

#[test]
fn categorizer_batch_proposals_approve_merge_discard_events_list_and_relink() {
    let mut store = world();
    let slack = bridge("slack");
    store.begin_intake().unwrap();

    let ws_a = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("cat-ws-a").unwrap(),
                title: "Payments".into(),
                goal: None,
                priority: Priority::High,
                links: vec![],
                folders: vec![],
            },
            t("09:00"),
        )
        .unwrap()
        .0
        .id;
    let ws_b = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("cat-ws-b").unwrap(),
                title: "On-call".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            t("09:00"),
        )
        .unwrap()
        .0
        .id;

    // Batch 1: ev1 linked M:N to ws_a & ws_b, ev2 proposes new p1, ev3 discarded.
    let (resp, _) = store
        .ingest_events(
            &slack,
            &[
                make_event("slack:msg:c:1", "slack:msg:c:1", "10:01", "payment alert"),
                make_event(
                    "slack:msg:c:2",
                    "slack:msg:c:2",
                    "10:02",
                    "new refactor idea",
                ),
                make_event("slack:msg:c:3", "slack:msg:c:3", "10:03", "bot noise"),
            ],
            t("10:04"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through1 = last_change(store.connection()).unwrap();

    let res1 = store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:05").into(),
            through: through1,
            new_proposals: vec![NewWorkstreamProposal {
                temp_key: "p1".into(),
                title: "Refactor webhooks".into(),
                goal: Some("Clean retry code".into()),
                priority: Priority::High,
                folders: vec!["/repo/hooks".into()],
                why: "New recurring topic".into(),
            }],
            items: vec![
                CategorizeItem {
                    bridge: slack.clone(),
                    event_id: "slack:msg:c:1".parse().unwrap(),
                    why: Some("Matches Payments & On-call".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone(), ws_b.clone()],
                    },
                    fast_link_key: None,
                },
                CategorizeItem {
                    bridge: slack.clone(),
                    event_id: "slack:msg:c:2".parse().unwrap(),
                    why: Some("Starts new workstream".into()),
                    action: CategorizeAction::ProposeNew {
                        temp_key: "p1".into(),
                    },
                    fast_link_key: None,
                },
                CategorizeItem {
                    bridge: slack.clone(),
                    event_id: "slack:msg:c:3".parse().unwrap(),
                    why: Some("Noise".into()),
                    action: CategorizeAction::Discard,
                    fast_link_key: None,
                },
            ],
            fast_link_rules: vec![],
        })
        .unwrap();
    assert_eq!(res1.wake_workstreams.len(), 2);
    assert!(res1.proposals_changed);
    assert_eq!(res1.created_proposals.len(), 1);
    let prop_id: WorkstreamProposalId = res1.created_proposals[0].clone();

    // Verify undelivered tracking + mark delivered.
    let undelivered = store.undelivered_workstream_events(&ws_a).unwrap();
    assert_eq!(undelivered.len(), 1);
    store
        .mark_events_delivered(&ws_a, &[(slack.clone(), "slack:msg:c:1".parse().unwrap())])
        .unwrap();
    assert!(
        store
            .undelivered_workstream_events(&ws_a)
            .unwrap()
            .is_empty()
    );

    // Batch 2: cross-batch AttachProposal for ev4 onto prop_id.
    let (resp, _) = store
        .ingest_events(
            &slack,
            &[make_event(
                "slack:msg:c:4",
                "slack:msg:c:4",
                "10:06",
                "more webhook details",
            )],
            t("10:07"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through2 = last_change(store.connection()).unwrap();
    let res2 = store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:08").into(),
            through: through2,
            new_proposals: vec![],
            items: vec![CategorizeItem {
                bridge: slack.clone(),
                event_id: "slack:msg:c:4".parse().unwrap(),
                why: Some("Same topic".into()),
                action: CategorizeAction::AttachProposal {
                    proposal_id: prop_id.clone(),
                },
                fast_link_key: None,
            }],
            fast_link_rules: vec![],
        })
        .unwrap();
    assert!(res2.proposals_changed);

    let proposals = store.list_workstream_proposals().unwrap();
    assert_eq!(proposals.proposals.len(), 1);
    assert_eq!(proposals.proposals[0].events.len(), 2);

    // Relink ev4 directly into ws_b -> removes from pending proposal and wakes ws_b!
    let (relinked, wake_ws) = store
        .relink_event(
            &RelinkEvent {
                bridge: slack.clone(),
                event_id: "slack:msg:c:4".parse().unwrap(),
                workstream_ids: vec![ws_b.clone()],
            },
            t("10:09"),
        )
        .unwrap();
    assert!(matches!(relinked.status, EventCatStatus::Linked { .. }));
    assert_eq!(wake_ws, vec![ws_b.clone()]);
    assert_eq!(
        store.list_workstream_proposals().unwrap().proposals[0]
            .events
            .len(),
        1
    );

    // Approve prop_id with override title -> creates workstream and moves ev2 with delivered_to_lead=0.
    let (approved_ws, moved, _) = store
        .approve_workstream_proposal(
            &ApproveWorkstreamProposal {
                id: prop_id,
                title: Some("Webhook refactor".into()),
                goal: None,
                priority: Some(Priority::Urgent),
                folders: None,
            },
            t("10:10"),
        )
        .unwrap();
    assert_eq!(approved_ws.title, "Webhook refactor");
    assert_eq!(approved_ws.priority, Priority::Urgent);
    assert_eq!(moved.len(), 1);
    assert_eq!(
        store
            .undelivered_workstream_events(&approved_ws.id)
            .unwrap()
            .len(),
        1
    );

    // Merge and Discard flows.
    let (resp, _) = store
        .ingest_events(
            &slack,
            &[
                make_event("slack:msg:c:5", "slack:msg:c:5", "10:11", "merge me"),
                make_event("slack:msg:c:6", "slack:msg:c:6", "10:12", "discard me"),
            ],
            t("10:13"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through3 = last_change(store.connection()).unwrap();
    let res3 = store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:14").into(),
            through: through3,
            new_proposals: vec![
                NewWorkstreamProposal {
                    temp_key: "pm".into(),
                    title: "Merge target".into(),
                    goal: None,
                    priority: Priority::Low,
                    folders: vec![],
                    why: "Test merge".into(),
                },
                NewWorkstreamProposal {
                    temp_key: "pd".into(),
                    title: "Discard target".into(),
                    goal: None,
                    priority: Priority::Low,
                    folders: vec![],
                    why: "Test discard".into(),
                },
            ],
            items: vec![
                CategorizeItem {
                    bridge: slack.clone(),
                    event_id: "slack:msg:c:5".parse().unwrap(),
                    why: None,
                    action: CategorizeAction::ProposeNew {
                        temp_key: "pm".into(),
                    },
                    fast_link_key: None,
                },
                CategorizeItem {
                    bridge: slack.clone(),
                    event_id: "slack:msg:c:6".parse().unwrap(),
                    why: None,
                    action: CategorizeAction::ProposeNew {
                        temp_key: "pd".into(),
                    },
                    fast_link_key: None,
                },
            ],
            fast_link_rules: vec![],
        })
        .unwrap();
    let merge_id = res3.created_proposals[0].clone();
    let discard_id = res3.created_proposals[1].clone();

    let (merged_head, _) = store
        .merge_workstream_proposal(
            &MergeWorkstreamProposal {
                id: merge_id,
                workstream_id: ws_a.clone(),
            },
            t("10:15"),
        )
        .unwrap();
    assert_eq!(merged_head.id, ws_a);
    assert_eq!(store.undelivered_workstream_events(&ws_a).unwrap().len(), 1);

    store
        .discard_workstream_proposal(&DiscardWorkstreamProposal { id: discard_id }, t("10:16"))
        .unwrap();
    assert!(
        store
            .list_workstream_proposals()
            .unwrap()
            .proposals
            .is_empty()
    );

    // events.list filtering by status and workstream_id.
    let discarded_page = store
        .list_events(&ListEvents {
            bridge: Some(slack.clone()),
            workstream_id: None,
            status: Some(EventStatusFilter::Discarded),
            query: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert!(
        discarded_page
            .items
            .iter()
            .any(|e| e.event.event.id.as_str() == "slack:msg:c:3")
    );

    let ws_a_page = store
        .list_events(&ListEvents {
            bridge: None,
            workstream_id: Some(ws_a),
            status: None,
            query: None,
            before: None,
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(ws_a_page.items.len(), 2);
}

#[test]
fn apply_categorization_batch_sanitizes_suggested_folders() {
    let mut store = world();
    let slack = bridge("slack");
    store.begin_intake().unwrap();

    let (resp, _) = store
        .ingest_events(
            &slack,
            &[make_event(
                "slack:msg:c:10",
                "slack:msg:c:10",
                "10:20",
                "let's track this repo",
            )],
            t("10:21"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through = last_change(store.connection()).unwrap();

    let mut folders = vec![
        "some-repo".to_owned(),
        "../escape".to_owned(),
        "".to_owned(),
        "   ".to_owned(),
        "/a/../b".to_owned(),
        "/abs/bad\0null".to_owned(),
        "/abs/bad\nline".to_owned(),
        "/abs/bad\x07bell".to_owned(),
        format!("/{}", "a".repeat(MAX_FOLDER_PATH_BYTES)),
        "  /repo/first  ".to_owned(),
        "/repo/first".to_owned(),
    ];
    for i in 1..=(MAX_WORKSTREAM_FOLDERS + 5) {
        folders.push(format!("/repo/dir-{i:02}"));
    }

    let res = store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:22").into(),
            through,
            new_proposals: vec![NewWorkstreamProposal {
                temp_key: "p_folders".into(),
                title: "Repo work".into(),
                goal: None,
                priority: Priority::Normal,
                folders,
                why: "Tracks repository work".into(),
            }],
            items: vec![CategorizeItem {
                bridge: slack,
                event_id: "slack:msg:c:10".parse().unwrap(),
                why: Some("Starts new workstream".into()),
                action: CategorizeAction::ProposeNew {
                    temp_key: "p_folders".into(),
                },
                fast_link_key: None,
            }],
            fast_link_rules: vec![],
        })
        .unwrap();
    let prop_id = res.created_proposals[0].clone();

    let expected: Vec<String> = std::iter::once("/repo/first".to_owned())
        .chain((1..MAX_WORKSTREAM_FOLDERS).map(|i| format!("/repo/dir-{i:02}")))
        .collect();
    assert_eq!(expected.len(), MAX_WORKSTREAM_FOLDERS);

    let stored = store.workstream_proposal(&prop_id).unwrap().unwrap();
    assert_eq!(stored.folders, expected);

    // Raw DB column must also hold only the sanitized list.
    let raw_json: String = store
        .connection()
        .query_row(
            "SELECT folders_json FROM workstream_proposals WHERE id = ?1",
            [prop_id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    let decoded: Vec<String> = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(decoded, expected);

    // Approving with folders: None succeeds cleanly with the sanitized folders.
    let (head, _, _) = store
        .approve_workstream_proposal(
            &ApproveWorkstreamProposal {
                id: prop_id,
                title: None,
                goal: None,
                priority: None,
                folders: None,
            },
            t("10:23"),
        )
        .unwrap();
    let mut expected_sorted = expected;
    expected_sorted.sort();
    assert_eq!(head.folders, expected_sorted);
}

#[test]
fn approve_workstream_proposal_refuses_preexisting_invalid_stored_folders() {
    let mut store = world();
    let legacy_rel = crate::ids::workstream_proposal_id(t("10:00")).unwrap();
    let legacy_dup = crate::ids::workstream_proposal_id(t("10:01")).unwrap();
    let legacy_many = crate::ids::workstream_proposal_id(t("10:02")).unwrap();

    let insert_legacy = |store: &Store, id: &WorkstreamProposalId, folders_json: &str| {
        store
            .connection()
            .execute(
                "INSERT INTO workstream_proposals
                   (id, title, goal, priority, folders_json, why, state, created_at, updated_at)
                 VALUES (?1, 'Legacy proposal', NULL, 'normal', ?2, 'Stored before fix', 'pending', 1, 1)",
                rusqlite::params![id.as_str(), folders_json],
            )
            .unwrap();
    };

    insert_legacy(&store, &legacy_rel, r#"["some-repo"]"#);
    insert_legacy(&store, &legacy_dup, r#"["/repo/a","/repo/a"]"#);
    let too_many: Vec<String> = (0..=MAX_WORKSTREAM_FOLDERS)
        .map(|i| format!("/repo/many-{i:02}"))
        .collect();
    insert_legacy(
        &store,
        &legacy_many,
        &serde_json::to_string(&too_many).unwrap(),
    );

    // Relative stored folder is refused with InvalidParams and Problem at folders[0].
    let err = refused(store.approve_workstream_proposal(
        &ApproveWorkstreamProposal {
            id: legacy_rel.clone(),
            title: None,
            goal: None,
            priority: None,
            folders: None,
        },
        t("10:30"),
    ));
    assert_eq!(err.code, ApiErrorCode::InvalidParams);
    assert_eq!(err.details.path.as_deref(), Some("folders[0]"));
    assert!(
        err.details.problems.iter().any(|p| p.path == "folders[0]"),
        "expected Problem at folders[0], got {:?}",
        err.details.problems
    );

    // Duplicate stored folder is refused at folders[1].
    let err_dup = refused(store.approve_workstream_proposal(
        &ApproveWorkstreamProposal {
            id: legacy_dup,
            title: None,
            goal: None,
            priority: None,
            folders: None,
        },
        t("10:31"),
    ));
    assert_eq!(err_dup.code, ApiErrorCode::InvalidParams);
    assert_eq!(err_dup.details.path.as_deref(), Some("folders[1]"));

    // Over-limit stored folders are refused at folders.
    let err_many = refused(store.approve_workstream_proposal(
        &ApproveWorkstreamProposal {
            id: legacy_many,
            title: None,
            goal: None,
            priority: None,
            folders: None,
        },
        t("10:32"),
    ));
    assert_eq!(err_many.code, ApiErrorCode::InvalidParams);
    assert_eq!(err_many.details.path.as_deref(), Some("folders"));

    // Nothing was written to workstreams or workstream_folders, and legacy_rel stays pending.
    assert_eq!(count(&store, "workstream_folders"), 0);
    let state: String = store
        .connection()
        .query_row(
            "SELECT state FROM workstream_proposals WHERE id = ?1",
            [legacy_rel.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");

    // Supplying a valid folders override still allows approving the legacy proposal.
    let (head, _, _) = store
        .approve_workstream_proposal(
            &ApproveWorkstreamProposal {
                id: legacy_rel,
                title: None,
                goal: None,
                priority: None,
                folders: Some(vec!["/repo/fixed".into()]),
            },
            t("10:33"),
        )
        .unwrap();
    assert_eq!(head.folders, vec!["/repo/fixed"]);
}

fn ts_plus(base: jiff::Timestamp, secs: i64) -> armageddon_proto::Timestamp {
    base.checked_add(jiff::SignedDuration::from_secs(secs))
        .unwrap()
        .into()
}

fn create_ws(store: &mut Store, key: &str, title: &str) -> WorkstreamId {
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

fn template_rule(
    key: &str,
    bridge: &BridgeId,
    subject: &str,
    template: &str,
    target: FastLinkRuleTargetInput,
    hits_delta: u64,
) -> UpsertFastLinkRule {
    UpsertFastLinkRule {
        rule_key: key.into(),
        bridge: bridge.clone(),
        event_kind: "query.result".into(),
        subject: subject.into(),
        meta_key: "index=prod".into(),
        token_len: 4,
        template: template.into(),
        target,
        hits_delta,
    }
}

#[test]
fn v1_to_v2_migration_upgrades_existing_arm3_db_preserving_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1_arm3.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1i64).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        conn.execute(
            "INSERT INTO workstreams (id, title, state, priority, created_at, updated_at)
             VALUES ('ws_01JFV1MIG0000000000000001', 'Existing WS', 'doing', 'high', 100, 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO event_categorizations
               (bridge_id, event_id, status, why, categorized_at)
             VALUES ('slack', 'slack:msg:c:old', 'linked', 'Before V2', 200)",
            [],
        )
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    assert_eq!(Store::known_version(), 5);

    let ws_title: String = store
        .connection()
        .query_row(
            "SELECT title FROM workstreams WHERE id = 'ws_01JFV1MIG0000000000000001'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ws_title, "Existing WS");

    let (status, why, fast_link_key): (String, Option<String>, Option<String>) = store
        .connection()
        .query_row(
            "SELECT status, why, fast_link_key FROM event_categorizations
             WHERE bridge_id = 'slack' AND event_id = 'slack:msg:c:old'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, "linked");
    assert_eq!(why.as_deref(), Some("Before V2"));
    assert_eq!(fast_link_key, None);

    assert!(
        store
            .active_fast_link_rules(t("10:00").into())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn v3_to_v4_migration_drops_attention_and_preserves_first_run_done_at() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v3_arm3.db");
    let done_at = t("10:00");
    let done_ns = i64::try_from(done_at.as_nanosecond()).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for step in &MIGRATIONS[..3] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 3i64).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        conn.execute(
            "UPDATE attention SET first_run_done_at = ?1 WHERE singleton = 1",
            [done_ns],
        )
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    assert_eq!(store.first_run_done_at().unwrap(), Some(done_at.into()));
    let leftover: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'attention%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        leftover, 0,
        "all attention tables and triggers must be gone"
    );
}

#[test]
fn v4_to_v5_migration_adds_event_unlinks_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4_arm3.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for step in &MIGRATIONS[..4] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 4i64).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), Store::known_version());
    let has_table: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'event_unlinks'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_table, 1);
}

#[test]
fn categorization_batch_saves_fast_link_rules_and_active_filters_targets_and_expiry() {
    let mut store = world();
    let splunk = bridge("splunk");
    let slack = bridge("slack");
    store.begin_intake().unwrap();

    let ws_active = create_ws(&mut store, "fl-ws-active", "Active");
    let ws_done = create_ws(&mut store, "fl-ws-done", "Done");
    let ws_archived = create_ws(&mut store, "fl-ws-arch", "Archived");
    let ws_deleted = create_ws(&mut store, "fl-ws-del", "Deleted");

    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[
                make_event(
                    "splunk:event:app~1~A:1:1@1797328500001",
                    "splunk:search:armageddon/fl1",
                    "10:01",
                    "active db timeout error",
                ),
                make_event(
                    "splunk:event:app~1~A:1:2@1797328500002",
                    "splunk:search:armageddon/fl2",
                    "10:02",
                    "alert 42 failed",
                ),
                make_event(
                    "splunk:event:app~1~A:1:3@1797328500003",
                    "splunk:search:armageddon/fl3",
                    "10:03",
                    "heartbeat 99",
                ),
            ],
            t("10:04"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through1 = last_change(store.connection()).unwrap();
    let batch_at = t("10:05");

    let res = store
        .apply_categorization_batch(&CategorizationBatch {
            at: batch_at.into(),
            through: through1,
            new_proposals: vec![NewWorkstreamProposal {
                temp_key: "p_new".into(),
                title: "Alert investigation".into(),
                goal: None,
                priority: Priority::High,
                folders: vec![],
                why: "Recurring alerts".into(),
            }],
            items: vec![
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:1@1797328500001".parse().unwrap(),
                    why: Some("Matches active & done".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_active.clone(), ws_done.clone()],
                    },
                    fast_link_key: Some("tpl:active".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:2@1797328500002".parse().unwrap(),
                    why: Some("New alert stream".into()),
                    action: CategorizeAction::ProposeNew {
                        temp_key: "p_new".into(),
                    },
                    fast_link_key: Some("tpl:prop".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:3@1797328500003".parse().unwrap(),
                    why: Some("Noise".into()),
                    action: CategorizeAction::Discard,
                    fast_link_key: Some("tpl:noise".into()),
                },
            ],
            fast_link_rules: vec![
                template_rule(
                    "tpl:active",
                    &splunk,
                    "splunk:search:armageddon/fl1",
                    "active db timeout error",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_active.clone(), ws_done.clone()]),
                    1,
                ),
                template_rule(
                    "tpl:arch",
                    &splunk,
                    "splunk:search:armageddon/arch",
                    "archived stream error",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_archived.clone()]),
                    1,
                ),
                template_rule(
                    "tpl:del",
                    &splunk,
                    "splunk:search:armageddon/del",
                    "deleted stream error",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_deleted.clone()]),
                    1,
                ),
                // Non-Splunk rules must never be persisted.
                template_rule(
                    "tpl:non-splunk",
                    &slack,
                    "slack:msg:c:ignored",
                    "slack chatter <*>",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_active.clone()]),
                    1,
                ),
                template_rule(
                    "tpl:prop",
                    &splunk,
                    "splunk:search:armageddon/fl2",
                    "alert <*> failed",
                    FastLinkRuleTargetInput::NewProposal {
                        temp_key: "p_new".into(),
                    },
                    1,
                ),
                template_rule(
                    "tpl:noise",
                    &splunk,
                    "splunk:search:armageddon/fl3",
                    "heartbeat <*>",
                    FastLinkRuleTargetInput::Discard,
                    1,
                ),
            ],
        })
        .unwrap();
    let created_pid = res.created_proposals[0].clone();

    // Non-Splunk rule was skipped, so only 5 Splunk template rules were written.
    assert_eq!(count(&store, "fast_link_rules"), 5);
    let stored_key: Option<String> = store
        .connection()
        .query_row(
            "SELECT fast_link_key FROM event_categorizations
             WHERE bridge_id = 'splunk' AND event_id = 'splunk:event:app~1~A:1:2@1797328500002'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_key.as_deref(), Some("tpl:prop"));

    // Simulate a legacy subject rule left over from an earlier DB version.
    let batch_ns = i64::try_from(batch_at.as_nanosecond()).unwrap();
    let legacy_exp = batch_ns + (7 * 24 * 3600 * 1_000_000_000i64);
    store
        .connection()
        .execute(
            "INSERT INTO fast_link_rules (
               rule_key, rule_kind, bridge_id, event_kind, subject, meta_key, token_len, template,
               target_kind, workstream_ids_json, proposal_id, created_at, last_hit_at, expires_at,
               hits
             ) VALUES (
               'sub:slack:slack:msg:c:legacy', 'subject', 'slack', 'message.channel',
               'slack:msg:c:legacy', '', 0, '', 'workstreams', ?1, NULL, ?2, ?2, ?3, 1
             )",
            rusqlite::params![
                serde_json::to_string(&[ws_active.as_str()]).unwrap(),
                batch_ns,
                legacy_exp,
            ],
        )
        .unwrap();
    assert_eq!(count(&store, "fast_link_rules"), 6);

    // Transition ws_done -> Done, ws_archived -> Archived, delete ws_deleted.
    store
        .update_workstream(
            &UpdateWorkstream {
                id: ws_done,
                title: None,
                goal: None,
                state: Some(WorkstreamState::Done),
                priority: None,
            },
            t("10:06"),
        )
        .unwrap();
    store
        .update_workstream(
            &UpdateWorkstream {
                id: ws_archived,
                title: None,
                goal: None,
                state: Some(WorkstreamState::Archived),
                priority: None,
            },
            t("10:06"),
        )
        .unwrap();
    store
        .delete_workstream(&DeleteWorkstream { id: ws_deleted }, t("10:06"))
        .unwrap();

    // active_fast_link_rules filters legacy subject rules, non-Splunk rules, and done/archived/deleted workstreams.
    let active = store.active_fast_link_rules(ts_plus(batch_at, 60)).unwrap();
    let keys: Vec<&str> = active.iter().map(|r| r.rule_key.as_str()).collect();
    assert_eq!(keys, vec!["tpl:active", "tpl:noise", "tpl:prop"]);

    assert_eq!(
        active[0].target,
        FastLinkTarget::Workstreams(vec![ws_active])
    );
    assert_eq!(
        active[0].expires_at,
        ts_plus(batch_at, TEMPLATE_RULE_TTL_SECS)
    );
    assert_eq!(active[0].hits, 1);

    assert_eq!(active[1].target, FastLinkTarget::Discard);
    assert_eq!(
        active[1].expires_at,
        ts_plus(batch_at, TEMPLATE_RULE_TTL_SECS)
    );

    assert_eq!(active[2].target, FastLinkTarget::Proposal(created_pid));
    assert_eq!(active[2].template, "alert <*> failed");
    assert_eq!(
        active[2].expires_at,
        ts_plus(batch_at, TEMPLATE_RULE_TTL_SECS)
    );

    // At template TTL boundary, nothing remains active.
    assert!(
        store
            .active_fast_link_rules(ts_plus(batch_at, TEMPLATE_RULE_TTL_SECS))
            .unwrap()
            .is_empty()
    );

    // Next batch lazily prunes both expired Splunk template rows AND legacy non-Splunk/subject rows.
    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[make_event(
                "splunk:event:app~1~A:1:4@1797328500004",
                "splunk:search:armageddon/fl4",
                "10:10",
                "ping",
            )],
            t("10:11"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through2 = last_change(store.connection()).unwrap();
    store
        .apply_categorization_batch(&CategorizationBatch {
            at: ts_plus(batch_at, TEMPLATE_RULE_TTL_SECS),
            through: through2,
            new_proposals: vec![],
            items: vec![],
            fast_link_rules: vec![],
        })
        .unwrap();
    assert_eq!(count(&store, "fast_link_rules"), 0);
}

#[test]
fn apply_fast_links_through_none_and_some_hits_template_and_conflicts() {
    let mut store = world();
    let splunk = bridge("splunk");
    let ws_a = create_ws(&mut store, "fl2-ws-a", "Deploys");
    let ws_done = create_ws(&mut store, "fl2-ws-done", "Finished");
    let cursor0 = store.begin_intake().unwrap();

    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[
                make_event(
                    "splunk:event:app~1~A:1:11@1797328500011",
                    "splunk:search:armageddon/deploy",
                    "10:01",
                    "deploy v1 to prod",
                ),
                make_event(
                    "splunk:event:app~1~A:1:12@1797328500012",
                    "splunk:search:armageddon/deploy",
                    "10:02",
                    "deploy v2 to prod",
                ),
            ],
            t("10:03"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());

    // Fast-link d1 with through: None -> cursor does not move, d1 becomes already_categorized.
    let res1 = store
        .apply_fast_links(&FastLinkBatch {
            at: t("10:04").into(),
            through: None,
            items: vec![CategorizeItem {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:11@1797328500011".parse().unwrap(),
                why: Some("Fast linked".into()),
                action: CategorizeAction::Link {
                    workstream_ids: vec![ws_a.clone()],
                },
                fast_link_key: Some("tpl:deploy".into()),
            }],
            rules: vec![template_rule(
                "tpl:deploy",
                &splunk,
                "splunk:search:armageddon/deploy",
                "deploy v1 to prod",
                FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone()]),
                1,
            )],
        })
        .unwrap();
    assert_eq!(res1.wake_workstreams, vec![ws_a.clone()]);
    assert_eq!(store.intake_cursor().unwrap(), Some(cursor0));

    let intake_rows = store.intake_after(cursor0, 10, usize::MAX).unwrap();
    let d1 = intake_rows
        .iter()
        .find(|e| e.event.event.id.as_str() == "splunk:event:app~1~A:1:11@1797328500011")
        .unwrap();
    let d2 = intake_rows
        .iter()
        .find(|e| e.event.event.id.as_str() == "splunk:event:app~1~A:1:12@1797328500012")
        .unwrap();
    assert!(d1.already_categorized);
    assert!(!d2.already_categorized);

    // An edited revision of d1 arriving after categorized_at clears already_categorized.
    let (edit_resp, _) = store
        .ingest_events(
            &splunk,
            &[make_event(
                "splunk:event:app~1~A:1:11@1797328500011",
                "splunk:search:armageddon/deploy",
                "10:01",
                "deploy v1 to prod (rolled back)",
            )],
            t("10:05"),
        )
        .unwrap();
    assert_eq!(edit_resp.updated, 1);
    let after_edit = store.intake_after(cursor0, 10, usize::MAX).unwrap();
    let d1_edited = after_edit
        .iter()
        .find(|e| e.event.event.id.as_str() == "splunk:event:app~1~A:1:11@1797328500011")
        .unwrap();
    assert!(!d1_edited.already_categorized);

    // Fast-link d2 with through: Some(newest), bumping hits and generalizing template.
    let through_seq = last_change(store.connection()).unwrap();
    let res2 = store
        .apply_fast_links(&FastLinkBatch {
            at: t("10:06").into(),
            through: Some(through_seq),
            items: vec![CategorizeItem {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:12@1797328500012".parse().unwrap(),
                why: Some("Fast linked by template".into()),
                action: CategorizeAction::Link {
                    workstream_ids: vec![ws_a.clone()],
                },
                fast_link_key: Some("tpl:deploy".into()),
            }],
            rules: vec![template_rule(
                "tpl:deploy",
                &splunk,
                "splunk:search:armageddon/deploy",
                "deploy <*> to prod",
                FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone()]),
                2,
            )],
        })
        .unwrap();
    assert_eq!(res2.wake_workstreams, vec![ws_a.clone()]);
    assert_eq!(store.intake_cursor().unwrap(), Some(through_seq));

    let rules = store.active_fast_link_rules(t("10:07").into()).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].rule_key, "tpl:deploy");
    assert_eq!(rules[0].hits, 3);
    assert_eq!(rules[0].template, "deploy <*> to prod");
    assert_eq!(rules[0].last_hit_at, t("10:06").into());
    assert_eq!(
        rules[0].expires_at,
        ts_plus(t("10:06"), TEMPLATE_RULE_TTL_SECS)
    );

    // ProposeNew is rejected with Invalid.
    let err_new = store
        .apply_fast_links(&FastLinkBatch {
            at: t("10:07").into(),
            through: None,
            items: vec![CategorizeItem {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:12@1797328500012".parse().unwrap(),
                why: None,
                action: CategorizeAction::ProposeNew {
                    temp_key: "nope".into(),
                },
                fast_link_key: None,
            }],
            rules: vec![],
        })
        .unwrap_err();
    assert!(matches!(
        err_new,
        AgentsError::Invalid {
            path: "items.action",
            ..
        }
    ));

    // Linking to a done/archived workstream returns Conflict.
    store
        .update_workstream(
            &UpdateWorkstream {
                id: ws_done.clone(),
                title: None,
                goal: None,
                state: Some(WorkstreamState::Done),
                priority: None,
            },
            t("10:07"),
        )
        .unwrap();
    let err_ws = store
        .apply_fast_links(&FastLinkBatch {
            at: t("10:08").into(),
            through: None,
            items: vec![CategorizeItem {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:12@1797328500012".parse().unwrap(),
                why: None,
                action: CategorizeAction::Link {
                    workstream_ids: vec![ws_done],
                },
                fast_link_key: None,
            }],
            rules: vec![],
        })
        .unwrap_err();
    assert!(matches!(err_ws, AgentsError::Conflict(_)));

    // Attaching to a non-pending proposal returns Conflict.
    let missing_pid = crate::ids::workstream_proposal_id(t("10:00")).unwrap();
    let err_prop = store
        .apply_fast_links(&FastLinkBatch {
            at: t("10:08").into(),
            through: None,
            items: vec![CategorizeItem {
                bridge: splunk,
                event_id: "splunk:event:app~1~A:1:12@1797328500012".parse().unwrap(),
                why: None,
                action: CategorizeAction::AttachProposal {
                    proposal_id: missing_pid,
                },
                fast_link_key: None,
            }],
            rules: vec![],
        })
        .unwrap_err();
    assert!(matches!(err_prop, AgentsError::Conflict(_)));
}

#[test]
fn proposal_lifecycle_promotes_and_discards_fast_link_rules() {
    let mut store = world();
    let splunk = bridge("splunk");
    let ws_target = create_ws(&mut store, "fl3-ws-target", "Target");
    store.begin_intake().unwrap();

    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[
                make_event(
                    "splunk:event:app~1~A:1:21@1797328500021",
                    "splunk:search:armageddon/pa",
                    "10:01",
                    "approve topic",
                ),
                make_event(
                    "splunk:event:app~1~A:1:22@1797328500022",
                    "splunk:search:armageddon/pm",
                    "10:02",
                    "merge topic",
                ),
                make_event(
                    "splunk:event:app~1~A:1:23@1797328500023",
                    "splunk:search:armageddon/pd",
                    "10:03",
                    "discard topic",
                ),
            ],
            t("10:04"),
        )
        .unwrap();
    assert!(resp.rejected.is_empty());
    let through = last_change(store.connection()).unwrap();

    let res = store
        .apply_categorization_batch(&CategorizationBatch {
            at: t("10:05").into(),
            through,
            new_proposals: vec![
                NewWorkstreamProposal {
                    temp_key: "app".into(),
                    title: "Approve me".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: vec![],
                    why: "Approve test".into(),
                },
                NewWorkstreamProposal {
                    temp_key: "mrg".into(),
                    title: "Merge me".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: vec![],
                    why: "Merge test".into(),
                },
                NewWorkstreamProposal {
                    temp_key: "dis".into(),
                    title: "Discard me".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: vec![],
                    why: "Discard test".into(),
                },
            ],
            items: vec![
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:21@1797328500021".parse().unwrap(),
                    why: None,
                    action: CategorizeAction::ProposeNew {
                        temp_key: "app".into(),
                    },
                    fast_link_key: Some("tpl:app".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:22@1797328500022".parse().unwrap(),
                    why: None,
                    action: CategorizeAction::ProposeNew {
                        temp_key: "mrg".into(),
                    },
                    fast_link_key: Some("tpl:mrg".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:23@1797328500023".parse().unwrap(),
                    why: None,
                    action: CategorizeAction::ProposeNew {
                        temp_key: "dis".into(),
                    },
                    fast_link_key: Some("tpl:dis".into()),
                },
            ],
            fast_link_rules: vec![
                template_rule(
                    "tpl:app",
                    &splunk,
                    "splunk:search:armageddon/pa",
                    "approve <*>",
                    FastLinkRuleTargetInput::NewProposal {
                        temp_key: "app".into(),
                    },
                    1,
                ),
                template_rule(
                    "tpl:mrg",
                    &splunk,
                    "splunk:search:armageddon/pm",
                    "merge <*>",
                    FastLinkRuleTargetInput::NewProposal {
                        temp_key: "mrg".into(),
                    },
                    1,
                ),
                template_rule(
                    "tpl:dis",
                    &splunk,
                    "splunk:search:armageddon/pd",
                    "discard <*>",
                    FastLinkRuleTargetInput::NewProposal {
                        temp_key: "dis".into(),
                    },
                    1,
                ),
            ],
        })
        .unwrap();
    let app_id = res.created_proposals[0].clone();
    let mrg_id = res.created_proposals[1].clone();
    let dis_id = res.created_proposals[2].clone();

    // Approve -> promotes Splunk template rule to the created workstream.
    let (approved_ws, _, _) = store
        .approve_workstream_proposal(
            &ApproveWorkstreamProposal {
                id: app_id,
                title: None,
                goal: None,
                priority: None,
                folders: None,
            },
            t("10:10"),
        )
        .unwrap();

    // Merge -> promotes Splunk template rule to ws_target.
    store
        .merge_workstream_proposal(
            &MergeWorkstreamProposal {
                id: mrg_id,
                workstream_id: ws_target.clone(),
            },
            t("10:12"),
        )
        .unwrap();

    // Discard -> template rule becomes Discard (24h TTL).
    store
        .discard_workstream_proposal(&DiscardWorkstreamProposal { id: dis_id }, t("10:15"))
        .unwrap();

    let active = store.active_fast_link_rules(t("10:16").into()).unwrap();
    let by_key: std::collections::BTreeMap<&str, _> =
        active.iter().map(|r| (r.rule_key.as_str(), r)).collect();
    assert_eq!(by_key.len(), 3);

    let tpl_app = by_key["tpl:app"];
    assert_eq!(
        tpl_app.target,
        FastLinkTarget::Workstreams(vec![approved_ws.id])
    );
    assert_eq!(tpl_app.last_hit_at, t("10:10").into());
    assert_eq!(
        tpl_app.expires_at,
        ts_plus(t("10:10"), TEMPLATE_RULE_TTL_SECS)
    );

    let tpl_mrg = by_key["tpl:mrg"];
    assert_eq!(tpl_mrg.target, FastLinkTarget::Workstreams(vec![ws_target]));
    assert_eq!(tpl_mrg.last_hit_at, t("10:12").into());

    let tpl_dis = by_key["tpl:dis"];
    assert_eq!(tpl_dis.target, FastLinkTarget::Discard);
    assert_eq!(tpl_dis.last_hit_at, t("10:15").into());
    assert_eq!(
        tpl_dis.expires_at,
        ts_plus(t("10:15"), TEMPLATE_RULE_TTL_SECS)
    );
}

#[test]
fn relink_event_updates_and_deletes_cached_fast_link_rules() {
    let mut store = world();
    let splunk = bridge("splunk");
    let ws_a = create_ws(&mut store, "fl4-ws-a", "Alpha");
    let ws_b = create_ws(&mut store, "fl4-ws-b", "Beta");
    let ws_c = create_ws(&mut store, "fl4-ws-c", "Gamma");
    store.begin_intake().unwrap();

    let (resp, _) = store
        .ingest_events(
            &splunk,
            &[
                make_event(
                    "splunk:event:app~1~A:1:31@1797328500031",
                    "splunk:search:armageddon/r1",
                    "10:01",
                    "event one",
                ),
                make_event(
                    "splunk:event:app~1~A:1:32@1797328500032",
                    "splunk:search:armageddon/r2",
                    "10:02",
                    "event two",
                ),
            ],
            t("10:03"),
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
                    event_id: "splunk:event:app~1~A:1:31@1797328500031".parse().unwrap(),
                    why: Some("Initial link".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone()],
                    },
                    fast_link_key: Some("tpl:r1".into()),
                },
                CategorizeItem {
                    bridge: splunk.clone(),
                    event_id: "splunk:event:app~1~A:1:32@1797328500032".parse().unwrap(),
                    why: Some("Initial link".into()),
                    action: CategorizeAction::Link {
                        workstream_ids: vec![ws_a.clone()],
                    },
                    fast_link_key: Some("tpl:r2".into()),
                },
            ],
            fast_link_rules: vec![
                template_rule(
                    "tpl:r1",
                    &splunk,
                    "splunk:search:armageddon/r1",
                    "event <*>",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone()]),
                    1,
                ),
                template_rule(
                    "tpl:r2",
                    &splunk,
                    "splunk:search:armageddon/r2",
                    "other <*>",
                    FastLinkRuleTargetInput::Workstreams(vec![ws_a.clone()]),
                    1,
                ),
            ],
        })
        .unwrap();

    // Relink r1 to [ws_b, ws_c] -> updates its template rule.
    store
        .relink_event(
            &RelinkEvent {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:31@1797328500031".parse().unwrap(),
                workstream_ids: vec![ws_b.clone(), ws_c.clone()],
            },
            t("10:20"),
        )
        .unwrap();

    // fast_link_key on event_categorizations is preserved across relink.
    let preserved_key: Option<String> = store
        .connection()
        .query_row(
            "SELECT fast_link_key FROM event_categorizations
             WHERE bridge_id = 'splunk' AND event_id = 'splunk:event:app~1~A:1:31@1797328500031'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(preserved_key.as_deref(), Some("tpl:r1"));

    let after_relink = store.active_fast_link_rules(t("10:21").into()).unwrap();
    let by_key: std::collections::BTreeMap<&str, _> = after_relink
        .iter()
        .map(|r| (r.rule_key.as_str(), r))
        .collect();
    assert_eq!(by_key.len(), 2);
    assert_eq!(
        by_key["tpl:r1"].target,
        FastLinkTarget::Workstreams(vec![ws_b, ws_c])
    );
    assert_eq!(by_key["tpl:r1"].last_hit_at, t("10:20").into());
    assert_eq!(
        by_key["tpl:r1"].expires_at,
        ts_plus(t("10:20"), TEMPLATE_RULE_TTL_SECS)
    );
    assert_eq!(
        by_key["tpl:r2"].target,
        FastLinkTarget::Workstreams(vec![ws_a])
    );

    // Unlink r2 (workstream_ids = []) -> deletes its template rule.
    store
        .relink_event(
            &RelinkEvent {
                bridge: splunk,
                event_id: "splunk:event:app~1~A:1:32@1797328500032".parse().unwrap(),
                workstream_ids: vec![],
            },
            t("10:25"),
        )
        .unwrap();

    let after_unlink = store.active_fast_link_rules(t("10:26").into()).unwrap();
    let remaining_keys: Vec<&str> = after_unlink.iter().map(|r| r.rule_key.as_str()).collect();
    assert_eq!(remaining_keys, vec!["tpl:r1"]);
    assert_eq!(count(&store, "fast_link_rules"), 1);
}

#[test]
fn apply_fast_links_allows_already_linked_event_on_archived_workstream_without_stalling() {
    let mut store = world();
    let splunk: BridgeId = "splunk".parse().unwrap();

    // Workstream linked to a Splunk search ref, then marked done.
    let (ws_head, _) = store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from("ws-archived-ref").unwrap(),
                title: "Finished Splunk stream".into(),
                goal: None,
                priority: Priority::Normal,
                links: vec![],
                folders: vec![],
            },
            t("09:00"),
        )
        .unwrap();
    let ws_done = ws_head.id;
    store
        .connection()
        .execute(
            "INSERT INTO workstream_links (workstream_id, ref, n) VALUES (?1, ?2, 0)",
            rusqlite::params![ws_done.as_str(), "splunk:search:armageddon/done-stream"],
        )
        .unwrap();
    store
        .update_workstream(
            &UpdateWorkstream {
                id: ws_done.clone(),
                title: None,
                goal: None,
                state: Some(WorkstreamState::Done),
                priority: None,
            },
            t("09:05"),
        )
        .unwrap();

    let cursor = store.begin_intake().unwrap();

    // Event auto-linked on ingest via workstream_links even though the workstream is Done.
    let ev1 = make_event(
        "splunk:event:app~1~A:1:41@1797328500041",
        "splunk:search:armageddon/done-stream",
        "09:10",
        "follow-up",
    );
    let ev2 = make_event(
        "splunk:event:app~1~A:1:42@1797328500042",
        "splunk:search:armageddon/other-stream",
        "09:11",
        "unrelated",
    );
    store
        .ingest_events_with_changes(&splunk, &[ev1, ev2], t("09:11"))
        .unwrap();

    let intake = store.intake_after(cursor, 10, 1024 * 1024).unwrap();
    assert_eq!(intake.len(), 2);
    assert_eq!(intake[0].workstreams.len(), 1);
    assert_eq!(intake[0].workstreams[0].id, ws_done);
    assert!(!intake[0].already_categorized);

    // Settling the already-linked event via apply_fast_links succeeds without Conflict.
    let res = store
        .apply_fast_links(&FastLinkBatch {
            at: t("09:12").into(),
            through: Some(intake[0].seq),
            items: vec![CategorizeItem {
                bridge: splunk.clone(),
                event_id: "splunk:event:app~1~A:1:41@1797328500041".parse().unwrap(),
                why: Some("Fast-linked (already linked)".into()),
                action: CategorizeAction::Link {
                    workstream_ids: vec![ws_done.clone()],
                },
                fast_link_key: None,
            }],
            rules: vec![],
        })
        .unwrap();
    assert!(res.wake_workstreams.is_empty());
    assert_eq!(store.intake_cursor().unwrap(), Some(intake[0].seq));

    // A NEW fast-link onto the same Done workstream is still rejected with Conflict.
    let err = store
        .apply_fast_links(&FastLinkBatch {
            at: t("09:13").into(),
            through: Some(intake[1].seq),
            items: vec![CategorizeItem {
                bridge: splunk,
                event_id: "splunk:event:app~1~A:1:42@1797328500042".parse().unwrap(),
                why: Some("Fast-linked (matching template)".into()),
                action: CategorizeAction::Link {
                    workstream_ids: vec![ws_done],
                },
                fast_link_key: Some("tpl:other".into()),
            }],
            rules: vec![],
        })
        .unwrap_err();
    assert!(matches!(err, crate::store::AgentsError::Conflict(_)));
}
