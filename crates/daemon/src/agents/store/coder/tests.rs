//! The Coder's writer over a real core store: a failure core observed is claimed and bound
//! here, read back through its marker, and each phase a crash can leave is recovered from
//! the rows themselves.
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::governor::{Admit, Admitted, SystemWall, Ticket, Waiting};
use armageddon_agents::host::coder::{
    Claimed, CoderHost, CoderStore, Config, Draft, Fix, Key, Proposed, Snapshot,
};
use armageddon_agents::runtime::{BoxFuture, RuntimeError};
use armageddon_agents::{SessionId as Native, governor::RunId};
use armageddon_core::store::{
    CoderObserved, CoderOutcome, LedgerCharge, LedgerReservation, Mode, NewRequest, Registration,
    ResultCheck, Store,
};
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::agents::settings::PutAgentSettings;
use armageddon_proto::local_api::agents::{Failure, SessionState};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::CreateWorkstream;
use armageddon_proto::{BridgeId, Event, Hello, LoopbackUrl, PerItem, RequestOutcome};
use serde_json::{Value, json};

use super::Writer;
use crate::changes::Changes;
use crate::executor::Executor;
use crate::ingest::StatusBoard;
use crate::links::{Links, LinksConfig};
use crate::store::{StoreHandle, StoreThread};
use crate::supervisor::{Supervisor, SupervisorConfig};
use crate::timer::ManualTimer;

const PROJECT: &str = "gitlab:project:pay/api";
const PIPELINE: &str = "gitlab:pipeline:pay/api#5520";
const MR: &str = "gitlab:mr:pay/api!120";
const HEAD: &str = "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018";
const SOURCE: &str = "billing-minor-units";

fn gitlab() -> BridgeId {
    "gitlab".parse().unwrap()
}

fn ago(minutes: i64) -> jiff::Timestamp {
    jiff::Timestamp::now() - jiff::SignedDuration::from_mins(minutes)
}

fn read(s: &mut Store, at: jiff::Timestamp, subject: &str, fields: Value) -> String {
    let q = NewRequest {
        id: armageddon_core::ids::request_id(at).unwrap(),
        bridge: gitlab(),
        kind: "object".parse().unwrap(),
        params: serde_json::from_value(json!({"ref":subject})).unwrap(),
        deadline: (jiff::Timestamp::now() + jiff::SignedDuration::from_mins(30)).into(),
    };
    s.new_request(&q, at).unwrap();
    s.request_sent(&q.id, at).unwrap();
    let outcome: RequestOutcome = serde_json::from_value(json!({"request_id":q.id,
        "status":"completed","at":armageddon_proto::Timestamp::from(at),
        "result":{"ref":subject,"fields":fields}}))
    .unwrap();
    s.record_outcome(&q.bridge, &outcome, &ResultCheck::Valid, at)
        .unwrap();
    q.id.to_string()
}

fn one<T: rusqlite::types::FromSql>(db: &std::path::Path, q: &str) -> T {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(q, [], |r| r.get(0))
        .unwrap()
}

/// A failed pipeline on the person's coder project, observed with its two reads.
fn observed(db: &std::path::Path) -> (Store, Key) {
    let mut s = Store::open(db).unwrap();
    s.insert_bridge(&Registration {
        id: gitlab(),
        name: "gitlab".into(),
        created_at: ago(60).into(),
        enabled: true,
        removing: false,
        mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
    })
    .unwrap();
    let hello: Hello = serde_json::from_value(json!({
        "protocol": "1.0", "bridge": {"name": "gitlab", "version": "1"},
        "base_url": "http://127.0.0.1:47900", "system": "gitlab", "state": "ok",
        "account": {"id": "U0ZZZ", "name": "zzz", "display_name": "Zed Ward"},
        "scopes": [{"id": "project:pay/api", "label": "pay/api", "kind": "project"}],
        "event_kinds": ["pipeline.failed", "change.updated"], "action_kinds": [],
        "request_kinds": [{"kind": "object"}, {"kind": "change.diff"}]
    }))
    .unwrap();
    s.set_hello(&gitlab(), &hello, ago(50)).unwrap();
    let view = s
        .coder_projects(&GetCoderProjects { bridge: gitlab() })
        .unwrap();
    let op = ApplyCoderProject {
        bridge: gitlab(),
        revision: view.revision,
        change: CoderProjectChange::EnableLocalFixes {
            project: PROJECT.parse().unwrap(),
            account: "U0ZZZ".parse().unwrap(),
            directory: "/private/local/api.git".to_owned().try_into().unwrap(),
        },
    };
    let coder = s
        .apply_coder_project(&op, Some([7; 32]), ago(40))
        .unwrap()
        .projects[0]
        .id
        .clone();
    let mut settings = s.agent_settings().unwrap();
    for r in &mut settings.roles {
        if r.role == AgentRole::Coder {
            r.at_once = 1;
        }
    }
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
    let create: CreateWorkstream =
        serde_json::from_value(json!({"key": "ws-key", "title": "Fix !120"})).unwrap();
    let workstream = s.create_workstream(&create, ago(30)).unwrap().0.id;
    let event: Event = serde_json::from_value(json!({"id":PIPELINE,"subject":PIPELINE,
        "kind":"pipeline.failed","scope":"project:pay/api",
        "occurred_at":armageddon_proto::Timestamp::from(ago(5)),"refs":[MR],
        "location":{"ref":PROJECT,"label":"pay/api"},
        "fields":{"status":"failed","failed_jobs":["test_proration"]}}))
    .unwrap();
    let (r, _) = s
        .ingest_events(&gitlab(), &[PerItem::Valid(event)], ago(4))
        .unwrap();
    assert!(r.rejected.is_empty());
    let generation: i64 = one(db, "SELECT max(change_seq) FROM events");
    let change_read = read(
        &mut s,
        ago(3),
        MR,
        json!({"state":"opened","author":"zzz","source_branch":SOURCE,"target_branch":"main",
            "head_sha":HEAD,"pipeline_status":"failed","failed_jobs":["test_proration"],
            "approvals":0,"approvals_required":2}),
    );
    let pipeline_read = read(
        &mut s,
        ago(2),
        PIPELINE,
        json!({"status":"failed","ref":SOURCE,"sha":HEAD,"failed_jobs":["test_proration"],
            "duration_seconds":412}),
    );
    let registration: [u8; 16] = one(db, "SELECT registration FROM coder_projects");
    let generation = u64::try_from(generation).unwrap();
    s.coder_observed(&CoderObserved {
        generation,
        bridge: gitlab(),
        registration,
        coder,
        workstream,
        change: MR.parse().unwrap(),
        pipeline: PIPELINE.parse().unwrap(),
        head: HEAD.parse().unwrap(),
        failed: "test_proration".into(),
        observed_at: ago(1).into(),
        change_read: change_read.parse().unwrap(),
        pipeline_read: pipeline_read.parse().unwrap(),
    })
    .unwrap();
    let key = Key {
        bridge: gitlab(),
        registration,
        pipeline: PIPELINE.parse().unwrap(),
        change: MR.parse().unwrap(),
        generation,
    };
    (s, key)
}

struct World {
    dir: tempfile::TempDir,
    _thread: StoreThread,
    store: StoreHandle,
    executor: Arc<Executor>,
    changes: Arc<Changes>,
    writer: Arc<Writer>,
    key: Key,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let (s, key) = observed(&dir.path().join("private.db"));
    let (thread, store) = StoreThread::spawn(s, 4).unwrap();
    let clock = Arc::new(ManualTimer::new(jiff::Timestamp::now()));
    let changes = Arc::new(Changes::new());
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
        changes.clone(),
        Default::default(),
    );
    let writer = Arc::new(Writer {
        store: store.clone(),
        changes: changes.clone(),
        executor: executor.clone(),
    });
    World {
        dir,
        _thread: thread,
        store,
        executor,
        changes,
        writer,
        key,
    }
}

impl World {
    fn sql<T: rusqlite::types::FromSql>(&self, q: &str) -> T {
        one(&self.dir.path().join("private.db"), q)
    }

    async fn state(&self, session: String) -> SessionState {
        self.store
            .call(move |s| {
                Ok(s.session_brief(&session.parse().unwrap())
                    .unwrap()
                    .unwrap()
                    .state)
            })
            .await
            .unwrap()
    }

    fn host(&self) -> CoderHost {
        CoderHost::new(
            self.writer.clone(),
            Arc::new(Closed),
            Arc::new(SystemWall::new(jiff::tz::TimeZone::UTC)),
            Config {
                root: crate::agents::coder::private_root(self.dir.path()).unwrap(),
                claude_tmp: self.dir.path().join("claude-tmp"),
                git: "/usr/bin/git".into(),
                mask: armageddon_core::token::mask_all,
                transport: armageddon_agents::git::coder::push::Transport::new(
                    "/usr/bin/git".into(),
                    [],
                    std::time::Duration::from_secs(10),
                ),
            },
        )
    }
}

struct Closed;

impl Admit for Closed {
    fn admit(&self, _: Ticket) -> BoxFuture<'_, Result<Admitted, RuntimeError>> {
        Box::pin(async { Err(RuntimeError::Gone) })
    }
    fn waiting(&self, _: &str) -> Option<Waiting> {
        None
    }
}

async fn claim(w: &World) -> armageddon_agents::host::coder::Job {
    match w
        .writer
        .claim(w.key.clone(), Native::random())
        .await
        .unwrap()
    {
        Claimed::New(job) => *job,
        _ => panic!("a new claim"),
    }
}

#[tokio::test]
async fn a_claim_binds_the_observed_failure_and_reads_back_through_its_marker() {
    let w = world();
    assert!(w.writer.existing(w.key.clone()).await.unwrap().is_none());
    w.changes.take();
    let job = claim(&w).await;
    let c = &job.claim;
    assert!(c.key == w.key);
    assert_eq!(c.binding.candidate.pipeline.as_str(), PIPELINE);
    assert_eq!(c.binding.candidate.change.as_str(), MR);
    assert!(w.changes.take().agents);
    // The same key finds its first owner; a second native id is never used.
    let again = w
        .writer
        .claim(w.key.clone(), Native::random())
        .await
        .unwrap();
    assert!(matches!(again, Claimed::Existing(ref o) if **o == *c));
    assert!(w.writer.existing(w.key.clone()).await.unwrap().as_ref() == Some(c));
    // The record reads back through the daemon's own load, marker and all.
    let core = crate::agents::store::CoreStore::new(w.store.clone());
    let record = armageddon_agents::host::HostStore::session(&core, c.session().clone())
        .await
        .unwrap()
        .unwrap();
    assert!(record.is_coder());
    assert_eq!(record.setup.role, armageddon_agents::Role::Coder);
    w.executor.shutdown().await;
}

/// A Coder's record whose marker was lost is never loaded as an ordinary session.
#[tokio::test]
async fn a_coder_record_without_its_marker_is_refused_on_load() {
    let w = world();
    let job = claim(&w).await;
    let id = job.claim.session().clone();
    let db = rusqlite::Connection::open(w.dir.path().join("private.db")).unwrap();
    let changed = db
        .execute(
            "UPDATE agent_sessions SET host=json_set(host, '$.setup.first.kind', 'first')
             WHERE id=?1 AND json_extract(host, '$.setup.first.kind')='coder'",
            [id.as_str()],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let core = crate::agents::store::CoreStore::new(w.store.clone());
    let loaded = armageddon_agents::host::HostStore::session(&core, id).await;
    assert_eq!(
        loaded.err(),
        Some(armageddon_agents::host::StoreError::Conflict(
            "Missing coder marker.".into()
        ))
    );
    w.executor.shutdown().await;
}

#[tokio::test]
async fn a_key_that_names_another_failure_or_change_is_refused() {
    let w = world();
    let mut other = w.key.clone();
    other.change = "gitlab:mr:pay/api!121".parse().unwrap();
    let refused = w.writer.claim(other, Native::random()).await.unwrap();
    assert!(matches!(refused, Claimed::Refused));
    let mut other = w.key.clone();
    other.generation += 1;
    let refused = w.writer.claim(other, Native::random()).await.unwrap();
    assert!(matches!(refused, Claimed::Refused));
    assert_eq!(w.sql::<i64>("SELECT count(*) FROM coder_jobs"), 0);
    w.executor.shutdown().await;
}

fn owner(session: &str) -> Value {
    let (binding, generation) = ([1u8; 32], [5u8; 32]);
    json!({"session":session,"binding":binding,"directory":[1,2],"lock":[3,4],
        "generation":generation})
}

/// Through the writer, the phases up to `step`: 1 Creating, 2 Prepared, 3 Started on run-1.
async fn advance(w: &World, c: &armageddon_agents::host::coder::Claim, step: usize) {
    let session = c.session().as_str().to_owned();
    if step >= 1 {
        let o = serde_json::from_value(owner(&session)).unwrap();
        assert!(
            w.writer
                .checkpoint(c.clone(), Snapshot::Creating(o))
                .await
                .unwrap()
        );
    }
    if step >= 2 {
        let zero = [0u8; 32];
        let r = serde_json::from_value(json!({"owner":owner(&session),"tree":[1,1],
            "meta":[1,2],"pointer":[1,3],"admin":zero,"original":zero}))
        .unwrap();
        assert!(
            w.writer
                .checkpoint(c.clone(), Snapshot::Prepared(r))
                .await
                .unwrap()
        );
    }
    if step >= 3 {
        let native = c.native.as_str().to_owned();
        w.store
            .call(move |s| {
                Ok(s.ledger_reserve(&LedgerReservation {
                    run: "run-1".into(),
                    role: AgentRole::Coder,
                    most: None,
                    at: jiff::Timestamp::now().into(),
                    session: Some(native),
                }))
            })
            .await
            .unwrap()
            .unwrap();
        let run = RunId::kept("run-1".to_owned());
        assert!(w.writer.begin(c.clone(), run).await.unwrap().is_some());
    }
}

/// Each phase a crash can leave, written through the writer, and what a restart's recovery
/// makes of it on the real rows.
#[tokio::test]
async fn a_restart_recovers_each_phase_a_crash_left_from_the_rows() {
    for step in 0..5 {
        let w = world();
        let job = claim(&w).await;
        let c = job.claim.clone();
        let session = c.session().as_str().to_owned();
        advance(&w, &c, step.min(3)).await;
        if step == 4 {
            let (k, sid) = (super::key(&c.key), session.clone());
            w.store
                .call(move |s| {
                    let claim = s.coder_existing(&k).unwrap().unwrap();
                    assert_eq!(claim.session.as_str(), sid);
                    Ok(s.finish_coder(
                        &claim,
                        Some("run-1"),
                        jiff::Timestamp::now().into(),
                        |_, _| (CoderOutcome::UncertainExit, None),
                    ))
                })
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        let found = w.host().recover().await.unwrap();
        let (interrupted, settled) = if step < 3 { (1, 0) } else { (0, 1) };
        assert_eq!(
            (found.interrupted, found.settled, found.uncertain),
            (interrupted, settled, 0),
            "{step}"
        );
        let outcome = if step == 4 {
            "uncertain_exit"
        } else {
            "interrupted"
        };
        assert_eq!(
            w.sql::<String>("SELECT outcome FROM coder_jobs"),
            outcome,
            "{step}"
        );
        assert_eq!(
            w.state(session).await,
            SessionState::Failed {
                why: Failure::Interrupted,
                retry: false
            },
            "{step}"
        );
        w.executor.shutdown().await;
    }
}

/// A record the writer can't read back whole leaves recovery closed.
#[tokio::test]
async fn a_snapshot_of_another_session_fails_recovery_closed() {
    let w = world();
    let job = claim(&w).await;
    let bytes = serde_json::to_vec(&owner("ses_01JFN00000000000000000000Z")).unwrap();
    let k = super::key(&job.claim.key);
    w.store
        .call(move |s| {
            let claim = s.coder_existing(&k).unwrap().unwrap();
            Ok(s.coder_checkpoint(
                &claim,
                armageddon_core::store::CoderSnapshot::Creating(bytes),
                jiff::Timestamp::now().into(),
            ))
        })
        .await
        .unwrap()
        .unwrap();
    let host = w.host();
    assert!(host.recover().await.is_err());
    assert_eq!(w.sql::<String>("SELECT phase FROM coder_jobs"), "creating");
    w.executor.shutdown().await;
}

/// Charge run-1 and finish the job Unverified with `result`, as the writer's finish would.
async fn unverified(w: &World, c: &armageddon_agents::host::coder::Claim, result: String) {
    let k = super::key(&c.key);
    w.store
        .call(move |s| {
            s.ledger_charge(
                "run-1",
                &LedgerCharge {
                    usd: 10_000,
                    at: jiff::Timestamp::now().into(),
                    failed: false,
                    session_total: None,
                    estimated: false,
                },
            )
            .unwrap();
            let claim = s.coder_existing(&k).unwrap().unwrap();
            Ok(s.finish_coder(
                &claim,
                Some("run-1"),
                jiff::Timestamp::now().into(),
                |_, _| (CoderOutcome::Unverified, Some(result)),
            ))
        })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// A fix as the worker hands it to finish: committed, for the MR's own branch.
fn ready() -> Value {
    let signature = json!({"name": "Ana", "email": "ana@example.dev"});
    let seal = [9u8; 32];
    json!({"ready": {
        "commit": {"sha": "b".repeat(40), "base": HEAD, "tree": "e".repeat(40),
            "left_out": [], "signature": signature, "at": 1_765_796_400,
            "message": "Fix test_proration for !120\n", "store": [1, 2], "seal": seal},
        "remote": "ssh://git@gitlab.example/pay/api.git", "branch": SOURCE,
        "author": signature, "committer": signature,
        "evidence_at": armageddon_proto::Timestamp::from(ago(3))}})
}

fn draft(session: &str) -> Draft {
    Draft {
        payload: serde_json::from_value(json!({
            "remote": "ssh://git@gitlab.example/pay/api.git", "branch": SOURCE,
            "new": "b".repeat(40), "project": PROJECT, "change": MR, "base": HEAD,
            "author": {"name": "Ana", "email": "ana@example.dev"},
            "committer": {"name": "Ana", "email": "ana@example.dev"},
            "message": "Fix test_proration for !120\n"}))
        .unwrap(),
        push: serde_json::from_value(json!({"files": [{"path": "src/proration.rs",
            "status": "modified", "old_mode": "regular", "new_mode": "regular",
            "hunks": [{"lines": [{"old": 42, "text": "a"}, {"new": 42, "text": "b"}]}]}]}))
        .unwrap(),
        packet: serde_json::from_value(json!({"why_now": "The fix for !120's failed pipeline.",
            "provenance": {"by": "agent", "role": "coder", "session": session},
            "prepared_at": armageddon_proto::Timestamp::from(ago(0))}))
        .unwrap(),
        pipeline: PIPELINE.parse().unwrap(),
        evidence_at: ago(3).into(),
    }
}

/// The fix a finish recorded reads back in Kept, with the checkout's source, and its push
/// is proposed once: the card, then the same card for the same claim.
#[tokio::test]
async fn a_ready_fix_is_kept_with_its_source_and_proposed_once() {
    let w = world();
    let job = claim(&w).await;
    let c = job.claim.clone();
    advance(&w, &c, 3).await;
    unverified(
        &w,
        &c,
        json!({"assessment": "edits", "fix": ready()}).to_string(),
    )
    .await;
    let kept = w.writer.kept(None, 8).await.unwrap();
    let [k] = &kept[..] else { panic!("one job") };
    assert!(matches!(k.fix.as_deref(), Some(Fix::Ready(r)) if r.branch.as_str() == SOURCE));
    assert!(!k.drafted);
    let source = k.source.as_ref().unwrap();
    assert_eq!(source.directory.as_str(), "/private/local/api.git");
    assert!(source.current == c.binding.setup);
    w.changes.take();
    let session = c.session().as_str().to_owned();
    let Proposed::Card(card) = w
        .writer
        .propose_push(c.clone(), draft(&session))
        .await
        .unwrap()
    else {
        panic!("a card")
    };
    let told = w.changes.take();
    assert!(told.proposals && told.workstreams);
    assert_eq!(
        w.sql::<String>("SELECT draft FROM coder_jobs"),
        card.as_str()
    );
    let again = w
        .writer
        .propose_push(c.clone(), draft(&session))
        .await
        .unwrap();
    assert_eq!(again, Proposed::Card(card));
    assert_eq!(w.sql::<i64>("SELECT count(*) FROM pushes"), 1);
    assert!(w.writer.kept(None, 8).await.unwrap()[0].drafted);
    // Retired once its pending push is past keeping: the card goes stale with its checkout,
    // and the app is told.
    w.changes.take();
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60);
    assert!(w.writer.retire(c, later, Duration::ZERO).await.unwrap());
    assert_eq!(w.sql::<String>("SELECT stale_why FROM pushes"), "checkout");
    assert!(w.changes.take().proposals);
    w.executor.shutdown().await;
}

/// A withheld fix has nothing to push: no card, and the job stays undrafted.
#[tokio::test]
async fn a_withheld_fix_is_never_proposed() {
    let w = world();
    let job = claim(&w).await;
    let c = job.claim.clone();
    advance(&w, &c, 3).await;
    unverified(
        &w,
        &c,
        json!({"assessment": "edits", "fix": {"withheld": "The edits touch CI files."}})
            .to_string(),
    )
    .await;
    let kept = w.writer.kept(None, 8).await.unwrap();
    assert!(matches!(kept[0].fix.as_deref(), Some(Fix::Withheld(_))));
    let session = c.session().as_str().to_owned();
    let gone = w
        .writer
        .propose_push(c.clone(), draft(&session))
        .await
        .unwrap();
    assert_eq!(gone, Proposed::Gone);
    assert_eq!(w.sql::<i64>("SELECT count(*) FROM pushes"), 0);
    assert!(!w.writer.kept(None, 8).await.unwrap()[0].drafted);
    w.executor.shutdown().await;
}
