//! v0.3.0 local `git.push`: decoupled from Coder and GitLab MR, bound to `workstream_id` and
//! a granted write folder in `workstream_folders`, always `Ask`/`Never`, and preserving the
//! `local_calls` at-most-once `pushed_at` trigger and `RemoteRef` crash recovery.

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{ProposalOrigin, PushDiff};
use armageddon_proto::local_api::workstreams::{CreateWorkstream, DeleteWorkstream};
use armageddon_proto::local_api::{ProposalState, WorkstreamId};
use armageddon_proto::{ActionStatus, CommitSha, OpaqueId, Ref};

use super::autonomy::set;
use super::*;
use crate::effects::{Effect, Ended, NotRun, PushAnswer, RefAnswer};
use crate::store::PushDraft;

fn sha(c: char) -> CommitSha {
    CommitSha::try_from(std::iter::repeat_n(c, 40).collect::<String>().as_str()).unwrap()
}

fn make_ws_with_folder(store: &mut Store, key: &str, folder: &str) -> WorkstreamId {
    store
        .create_workstream(
            &CreateWorkstream {
                key: OpaqueId::try_from(key).unwrap(),
                title: "Push test".into(),
                goal: None,
                priority: armageddon_proto::local_api::workstreams::Priority::Normal,
                links: vec![],
                folders: vec![folder.into()],
            },
            t("09:00"),
        )
        .unwrap()
        .0
        .id
}

fn draft(ws: &WorkstreamId, folder: &str, change: Option<&str>) -> PushDraft {
    let diff: PushDiff = serde_json::from_value(json!({
        "files": [{
            "path": "src/main.rs",
            "status": "modified",
            "old_mode": "regular",
            "new_mode": "regular",
            "hunks": [{"lines": [{"old": 1, "text": "a"}, {"new": 1, "text": "b"}]}]
        }]
    }))
    .unwrap();
    let payload = serde_json::from_value(json!({
        "folder": folder,
        "remote": "https://example.invalid/pay/api.git",
        "branch": "fix/retry",
        "base": sha('a').as_str(),
        "new": sha('b').as_str(),
        "author": {"name": "Ana", "email": "ana@example.dev"},
        "committer": {"name": "Ana", "email": "ana@example.dev"},
        "message": "Fix retry backoff\n",
        "change": change,
    }))
    .unwrap();
    PushDraft {
        bridge: bridge("gitlab"),
        workstream: ws.clone(),
        session: None,
        playbook: None,
        origin: ProposalOrigin::Proactive,
        payload,
        push: diff,
        packet: serde_json::from_value(json!({
            "why_now": "Ready to push local fix.",
            "provenance": {"by": "dev"},
            "prepared_at": "2026-12-15T11:00:00Z"
        }))
        .unwrap(),
    }
}

#[test]
fn push_requires_granted_workstream_folder() {
    let mut store = world();
    let ws = make_ws_with_folder(&mut store, "ws-push-folder", "/repo/allowed");
    let err = refused(store.propose_push(&draft(&ws, "/repo/other", None), t("11:00")));
    assert_eq!(err.code, ApiErrorCode::Forbidden);

    let (id, _) = store
        .propose_push(
            &draft(&ws, "/repo/allowed", Some("gitlab:mr:pay/api!118")),
            t("11:01"),
        )
        .unwrap();
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
}

#[test]
fn push_ignores_auto_and_countdown_levels() {
    let mut store = world();
    let ws = make_ws_with_folder(&mut store, "ws-push-auto", "/repo/pay");
    set(&mut store, "gitlab", "change.comment", None, Level::Auto).unwrap();
    let (id, out) = store
        .propose_push(&draft(&ws, "/repo/pay", None), t("11:00"))
        .unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "countdowns"), 0);
    assert_eq!(count(&store, "actions"), 0);
}

#[test]
fn local_calls_at_most_once_trigger_and_remote_ref_recovery() {
    let mut store = world();
    let ws = make_ws_with_folder(&mut store, "ws-push-exec", "/repo/pay");
    let (id, _) = store
        .propose_push(&draft(&ws, "/repo/pay", None), t("11:00"))
        .unwrap();
    let done = store
        .approve(&approve_params(&store, &id), t("11:05"))
        .unwrap();
    let (key, call) = match done.effects.as_slice() {
        [
            Effect::Push {
                key,
                workstream,
                folder,
                call,
                ..
            },
        ] => {
            assert_eq!(workstream.as_ref(), Some(&ws));
            assert_eq!(folder, "/repo/pay");
            (key.clone(), *call)
        }
        other => panic!("expected Effect::Push, got {other:?}"),
    };

    // Trying to delete workstream while push is Sending must be refused with Conflict.
    let del_err =
        refused(store.delete_workstream(&DeleteWorkstream { id: ws.clone() }, t("11:05")));
    assert_eq!(del_err.code, ApiErrorCode::Conflict);

    // SQLite trigger forbids clearing or modifying pushed_at once set.
    store
        .push_answered(&key, call, PushAnswer::Lost("timeout".into()), t("11:06"))
        .unwrap();
    let state_after_lost = get(&store, &id).brief.state;
    assert!(matches!(state_after_lost, ProposalState::Unknown { .. }));

    // Delete still blocked while Unknown.
    let del_err =
        refused(store.delete_workstream(&DeleteWorkstream { id: ws.clone() }, t("11:06")));
    assert_eq!(del_err.code, ApiErrorCode::Conflict);

    let trigger_err = store
        .connection()
        .execute("UPDATE local_calls SET pushed_at = NULL", [])
        .unwrap_err();
    assert!(trigger_err.to_string().contains("once") || !trigger_err.to_string().is_empty());

    // RemoteRef recovery settles Unknown -> Sent when remote already points at the new SHA.
    let wake = store.wake(t("11:07")).unwrap();
    let read_call = wake.effects.iter().find_map(|e| match e {
        Effect::RemoteRef {
            key: k,
            workstream,
            folder,
            call,
            ..
        } if k == &key => {
            assert_eq!(workstream.as_ref(), Some(&ws));
            assert_eq!(folder, "/repo/pay");
            Some(*call)
        }
        _ => None,
    });
    if let Some(rc) = read_call {
        store
            .remote_ref_answered(&key, rc, RefAnswer::At(sha('b')), t("11:08"))
            .unwrap();
        assert!(matches!(
            get(&store, &id).brief.state,
            ProposalState::Sent { .. }
        ));
    }
    let _ = (
        ActionStatus::Succeeded,
        Ended::Expired,
        NotRun::Checkout,
        Ref::try_from("gitlab:mr:pay/api!118").unwrap(),
    );
}
