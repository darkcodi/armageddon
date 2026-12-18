//! The stand-in for local git calls until M8d-push-exec: an approved push it is handed ends
//! `not_sent`, recorded as never run, and nothing waits on it.
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::effects::{Effect, Executed};
use armageddon_core::store::{Mode, PushDraft, Registration, Store};
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::proposals::{Approve, GetProposal, ProposalState};
use armageddon_proto::local_api::workstreams::CreateWorkstream;
use armageddon_proto::local_api::{StateName, What};
use armageddon_proto::{BridgeId, Hello, LoopbackUrl};
use serde_json::json;

use super::Executor;
use crate::changes::Changes;
use crate::ingest::StatusBoard;
use crate::links::{Links, LinksConfig};
use crate::store::StoreThread;
use crate::supervisor::{Supervisor, SupervisorConfig};
use crate::timer::ManualTimer;

fn t(hm: &str) -> jiff::Timestamp {
    format!("2026-12-15T{hm}:00Z").parse().unwrap()
}

fn gitlab() -> BridgeId {
    "gitlab".parse().unwrap()
}

/// A store with one approved push, the effects its approval returned, and the folder it is in.
fn approved() -> (
    Store,
    armageddon_proto::local_api::ProposalId,
    Vec<Effect>,
    tempfile::TempDir,
) {
    let db = tempfile::tempdir().unwrap();
    let mut s = Store::open(&db.path().join("private.db")).unwrap();
    s.insert_bridge(&Registration {
        id: gitlab(),
        name: "gitlab".into(),
        created_at: t("08:00").into(),
        enabled: true,
        removing: false,
        mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
    })
    .unwrap();
    let hello: Hello = serde_json::from_value(json!({
        "protocol": "1.0", "bridge": {"name": "gitlab", "version": "1"},
        "base_url": "http://127.0.0.1:47900", "system": "gitlab", "state": "ok",
        "account": {"id": "user-42", "name": "Me"},
        "scopes": [{"id": "project:pay/api", "label": "pay/api", "kind": "project"}],
        "event_kinds": ["pipeline.failed", "change.updated"], "action_kinds": [],
        "request_kinds": [{"kind": "object"}, {"kind": "change.diff"}]
    }))
    .unwrap();
    s.set_hello(&gitlab(), &hello, t("08:00")).unwrap();
    let view = s
        .coder_projects(&GetCoderProjects { bridge: gitlab() })
        .unwrap();
    let op = ApplyCoderProject {
        bridge: gitlab(),
        revision: view.revision,
        change: CoderProjectChange::EnableLocalFixes {
            project: "gitlab:project:pay/api".parse().unwrap(),
            account: "user-42".parse().unwrap(),
            directory: "/private/local/api.git".to_owned().try_into().unwrap(),
        },
    };
    let coder = s
        .apply_coder_project(&op, Some([7; 32]), t("11:00"))
        .unwrap()
        .projects[0]
        .id
        .clone();
    let create: CreateWorkstream =
        serde_json::from_value(json!({"key": "ws-key", "title": "Fix !120"})).unwrap();
    let workstream = s.create_workstream(&create, t("11:00")).unwrap().0.id;
    // A push is a finished Unverified Coder job's (V47): the fixture writes its failure, session
    // and job.
    rusqlite::Connection::open(db.path().join("private.db"))
        .unwrap()
        .execute_batch(&format!(
            "INSERT INTO requests (request_id, bridge_id, kind, params, deadline, state, created_at)
             VALUES ('req_c', 'gitlab', 'object', '{{}}', 0, 'created', 0),
                    ('req_p', 'gitlab', 'object', '{{}}', 0, 'created', 0);
             INSERT INTO coder_intake (generation, bridge_id, registration, coder_id, project,
               scope, change, pipeline, head, workstream, failed, observed_at, change_read,
               pipeline_read)
             VALUES (1, 'gitlab', zeroblob(16), '{coder}', 'gitlab:project:pay/api',
               'project:pay/api', 'gitlab:mr:pay/api!120', 'gitlab:pipeline:pay/api:900',
               '{base}', '{workstream}', 'test_proration', 0, 'req_c', 'req_p');
             INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
               started_at, ran_ms, host)
             VALUES ('ses_01JFN00000000000000000000A', 'coder', '', 'native-a', '',
               '{{\"state\":\"working\"}}', 'working', 0, 0, '{{}}');
             INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase,
               outcome, finished_at, result)
             VALUES (1, 'ses_01JFN00000000000000000000A', 'native-a', '{{}}', 0, 'finished',
               'unverified', 1, '{{}}');",
            coder = coder.as_str(),
            base = "a".repeat(40),
            workstream = workstream.as_str(),
        ))
        .unwrap();
    let draft = PushDraft {
        bridge: gitlab(),
        coder,
        session: "ses_01JFN00000000000000000000A".try_into().unwrap(),
        workstream,
        payload: serde_json::from_value(json!({
            "remote": "ssh://git@gitlab.example/pay/api.git",
            "branch": "armageddon/fix-5f1c", "new": "b".repeat(40),
            "project": "gitlab:project:pay/api", "change": "gitlab:mr:pay/api!120",
            "base": "a".repeat(40),
            "author": {"name": "Ana", "email": "ana@example.dev"},
            "committer": {"name": "Ana", "email": "ana@example.dev"},
            "message": "Fix test_proration\n",
        }))
        .unwrap(),
        push: serde_json::from_value(json!({"files": [{"path": "src/a.rs",
            "status": "modified", "old_mode": "regular", "new_mode": "regular",
            "hunks": [{"lines": [{"old": 1, "text": "a"}, {"new": 1, "text": "b"}]}]}]}))
        .unwrap(),
        packet: serde_json::from_value(json!({"why_now": "The fix for !120.",
            "provenance": {"by": "agent", "role": "coder",
                "session": "ses_01JFN00000000000000000000A"},
            "prepared_at": "2026-12-15T11:08:00Z"}))
        .unwrap(),
        pipeline: "gitlab:pipeline:pay/api:900".parse().unwrap(),
        evidence_at: t("11:05").into(),
    };
    let (id, _) = s.propose_push(&draft, t("11:10")).unwrap();
    let card = s.proposal(&GetProposal { id: id.clone() }).unwrap();
    let What::Action(brief) = &card.brief.what else {
        panic!("a suggestion")
    };
    let approve = Approve {
        id: id.clone(),
        revision: brief.revision,
        payload_hash: card.action.unwrap().payload_hash,
    };
    let effects = s.approve(&approve, t("11:12")).unwrap().effects;
    (s, id, effects, db)
}

/// An executor on `s`, at 11:12: it, its store, its changes and what must outlive it.
fn start(
    s: Store,
) -> (
    Arc<Executor>,
    crate::store::StoreHandle,
    Arc<Changes>,
    StoreThread,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let (thread, store) = StoreThread::spawn(s, 4).unwrap();
    let clock = Arc::new(ManualTimer::new(t("11:12")));
    let changes = Arc::new(Changes::new());
    let changes_kept = changes.clone();
    let supervisor = Arc::new(Supervisor::new(SupervisorConfig {
        daemon_url: "http://127.0.0.1:47999".to_owned(),
        state_root: dir.path().join("bridges"),
        records: dir.path().join("groups"),
        inherited_env: vec![],
        timing: Default::default(),
        clock: clock.clone(),
        changes: changes.clone(),
    }));
    let links = Links::new(
        LinksConfig {
            changes: changes.clone(),
            ..Default::default()
        },
        clock.clone(),
        store.clone(),
        Arc::new(StatusBoard::with_changes(changes.clone())),
        supervisor.clone(),
    );
    let executor = Executor::start(
        store.clone(),
        links,
        supervisor,
        clock,
        changes,
        Default::default(),
    );
    (executor, store, changes_kept, thread, dir)
}

#[tokio::test]
async fn a_new_week_reads_the_workstreams_list_again() {
    let (executor, store, changes, thread, _dir) = start(Store::open_in_memory().unwrap());
    changes.take();
    executor.carry(Executed::default());
    assert!(!changes.take().workstreams);
    executor.carry(Executed {
        board: true,
        ..Executed::default()
    });
    assert!(changes.take().workstreams);
    executor.shutdown().await;
    drop((executor, store, thread));
}

#[tokio::test]
async fn an_approved_push_ends_not_sent_and_never_runs() {
    let (s, id, effects, _db) = approved();
    assert!(
        matches!(effects.as_slice(), [Effect::Push { .. }]),
        "{effects:?}"
    );
    let (executor, store, changes, thread, _dir) = start(s);
    drop(changes);
    let mut changed = executor.changes();
    executor.carry(Executed {
        effects,
        ..Executed::default()
    });
    let change = tokio::time::timeout(Duration::from_secs(10), changed.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (change.from, change.to),
        (StateName::Sending, StateName::NotSent)
    );
    let state = store
        .call(move |s| Ok(s.proposal(&GetProposal { id }).unwrap().brief.state))
        .await
        .unwrap();
    let ProposalState::NotSent {
        precondition,
        found,
        ..
    } = state
    else {
        panic!("{state:?}")
    };
    // Only a Push answered as never run ends here, found nothing: git was not started.
    assert_eq!((precondition.as_str(), found), ("the local fix", None));
    executor.shutdown().await;
    // In memory: nothing to close, so the writer thread is left to end with its handles.
    drop((executor, store, thread));
}
