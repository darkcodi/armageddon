//! The Coder's writer over a real core store: a failure core observed is claimed and bound
//! here, read back through its marker, and each phase a crash can leave is recovered from
//! the rows themselves.
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::governor::{Admit, Admitted, SystemWall, Ticket, Waiting};
use armageddon_agents::host::HostSessionId;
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
    s.apply_coder_project(&op, Some([7; 32]), ago(40)).unwrap();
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
    s.create_workstream(&create, ago(30)).unwrap();
    let key = failure(&mut s, db, 0);
    (s, key)
}

/// Failure `n` observed: MR !12n's pipeline #552n failed, read and recorded as M8d will.
fn failure(s: &mut Store, db: &std::path::Path, n: u32) -> Key {
    let (pipeline, mr) = (
        format!("gitlab:pipeline:pay/api#552{n}"),
        format!("gitlab:mr:pay/api!12{n}"),
    );
    let coder: String = one(db, "SELECT id FROM coder_projects");
    let workstream: String = one(db, "SELECT id FROM workstreams");
    let event: Event = serde_json::from_value(json!({"id":pipeline,"subject":pipeline,
        "kind":"pipeline.failed","scope":"project:pay/api",
        "occurred_at":armageddon_proto::Timestamp::from(ago(5)),"refs":[mr],
        "location":{"ref":PROJECT,"label":"pay/api"},
        "fields":{"status":"failed","failed_jobs":["test_proration"]}}))
    .unwrap();
    let (r, _) = s
        .ingest_events(&gitlab(), &[PerItem::Valid(event)], ago(4))
        .unwrap();
    assert!(r.rejected.is_empty());
    let generation: i64 = one(db, "SELECT max(change_seq) FROM events");
    let change_read = read(
        s,
        ago(3),
        &mr,
        json!({"state":"opened","author":"zzz","source_branch":SOURCE,"target_branch":"main",
            "head_sha":HEAD,"pipeline_status":"failed","failed_jobs":["test_proration"],
            "approvals":0,"approvals_required":2}),
    );
    let pipeline_read = read(
        s,
        ago(2),
        &pipeline,
        json!({"status":"failed","ref":SOURCE,"sha":HEAD,"failed_jobs":["test_proration"],
            "duration_seconds":412}),
    );
    let registration: [u8; 16] = one(db, "SELECT registration FROM coder_projects");
    let generation = u64::try_from(generation).unwrap();
    s.coder_observed(&CoderObserved {
        generation,
        bridge: gitlab(),
        registration,
        coder: coder.try_into().unwrap(),
        workstream: workstream.parse().unwrap(),
        change: mr.parse().unwrap(),
        pipeline: pipeline.parse().unwrap(),
        head: HEAD.parse().unwrap(),
        failed: "test_proration".into(),
        observed_at: ago(1).into(),
        change_read: change_read.parse().unwrap(),
        pipeline_read: pipeline_read.parse().unwrap(),
    })
    .unwrap();
    Key {
        bridge: gitlab(),
        registration,
        pipeline: pipeline.parse().unwrap(),
        change: mr.parse().unwrap(),
        generation,
    }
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
    world_over(dir, s, key)
}

/// A restart: the same data folder, its store opened afresh, and a new writer.
async fn reopen(w: World) -> World {
    w.executor.shutdown().await;
    let World { dir, key, .. } = w;
    let s = Store::open(&dir.path().join("private.db")).unwrap();
    world_over(dir, s, key)
}

fn world_over(dir: tempfile::TempDir, s: Store, key: Key) -> World {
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
    claim_of(w, w.key.clone()).await
}

async fn claim_of(w: &World, key: Key) -> armageddon_agents::host::coder::Job {
    match w.writer.claim(key, Native::random()).await.unwrap() {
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

/// The run a job's editor is charged on: one per job.
fn run_of(c: &armageddon_agents::host::coder::Claim) -> String {
    format!("run-{}", c.native.as_str())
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
        let (native, run) = (c.native.as_str().to_owned(), run_of(c));
        w.store
            .call(move |s| {
                Ok(s.ledger_reserve(&LedgerReservation {
                    run,
                    role: AgentRole::Coder,
                    most: None,
                    at: jiff::Timestamp::now().into(),
                    session: Some(native),
                }))
            })
            .await
            .unwrap()
            .unwrap();
        let run = RunId::kept(run_of(c));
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
            let (k, sid, run) = (super::key(&c.key), session.clone(), run_of(&c));
            w.store
                .call(move |s| {
                    let claim = s.coder_existing(&k).unwrap().unwrap();
                    assert_eq!(claim.session.as_str(), sid);
                    Ok(s.finish_coder(
                        &claim,
                        Some(run.as_str()),
                        jiff::Timestamp::now().into(),
                        |_, _| (CoderOutcome::UncertainExit, None, None),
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

/// Charge the job's run and finish it Unverified with `result`, as the writer's finish would.
async fn unverified(w: &World, c: &armageddon_agents::host::coder::Claim, result: String) {
    let (k, run) = (super::key(&c.key), run_of(c));
    w.store
        .call(move |s| {
            s.ledger_charge(
                &run,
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
                Some(run.as_str()),
                jiff::Timestamp::now().into(),
                |_, _| (CoderOutcome::Unverified, Some(result), None),
            ))
        })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// A fix as the worker hands it to finish: committed, for the MR's own branch. Only git makes
/// agents' `Commit`, so this is its JSON, read back through agents' own `Fix` here: a shape that
/// drifts from theirs fails at this line, never later as a job with no fix.
fn ready() -> Value {
    let signature = json!({"name": "Ana", "email": "ana@example.dev"});
    let seal = [9u8; 32];
    let ready = json!({"ready": {
        "commit": {"sha": "b".repeat(40), "base": HEAD, "tree": "e".repeat(40),
            "left_out": [], "identity": {"author": signature, "committer": signature},
            "at": 1_765_796_400, "message": "Fix test_proration for !120\n",
            "store": [1, 2], "seal": seal},
        "remote": "ssh://git@gitlab.example/pay/api.git", "branch": SOURCE,
        "author": signature, "committer": signature,
        "evidence_at": armageddon_proto::Timestamp::from(ago(3))}});
    let fix: Fix = serde_json::from_value(ready.clone()).expect("agents' Fix reads the fixture");
    let Fix::Ready(r) = &fix else {
        panic!("not a ready fix: {fix:?}")
    };
    assert_eq!(r.commit.identity().author.email(), "ana@example.dev");
    serde_json::to_value(&fix).unwrap()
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

/// A draft must be exactly the recorded fix's push. One that differs in any field is refused
/// for good, in words, and leaves no card.
#[tokio::test]
async fn a_draft_that_differs_from_its_fix_in_any_field_is_refused_for_good() {
    use armageddon_proto::local_action::GitPush;
    type Case = (&'static str, fn(&mut GitPush));
    let cases: [Case; 7] = [
        ("new", |p| p.new = "d".repeat(40).parse().unwrap()),
        ("base", |p| p.base = "d".repeat(40).parse().unwrap()),
        ("remote", |p| {
            p.remote = "ssh://git@gitlab.example/pay/web.git".parse().unwrap();
        }),
        ("branch", |p| p.branch = "fix/other".parse().unwrap()),
        ("author", |p| p.author.name = "Bo".into()),
        ("committer", |p| p.committer.email = "bo@example.dev".into()),
        ("message", |p| p.message = "Another fix\n".into()),
    ];
    for (name, change) in cases {
        let w = world();
        let c = claim(&w).await.claim;
        advance(&w, &c, 3).await;
        unverified(
            &w,
            &c,
            json!({"assessment": "edits", "fix": ready()}).to_string(),
        )
        .await;
        let session = c.session().as_str().to_owned();
        let mut d = draft(&session);
        change(&mut d.payload);
        let words = "The push isn't the fix this job made.".to_owned();
        let refused = w.writer.propose_push(c.clone(), d).await.unwrap();
        assert_eq!(refused, Proposed::Refused(words.clone()), "{name}");
        // Final: the fix's own push later gets the same answer.
        let again = w.writer.propose_push(c, draft(&session)).await.unwrap();
        assert_eq!(again, Proposed::Refused(words.clone()), "{name}");
        assert_eq!(
            w.sql::<String>("SELECT draft_refused FROM coder_jobs"),
            words,
            "{name}"
        );
        assert_eq!(w.sql::<i64>("SELECT count(*) FROM pushes"), 0, "{name}");
        w.executor.shutdown().await;
    }
}

/// A record that no longer reads back holds up only its own job. A snapshot that doesn't
/// read back leaves that job out of every page; a fix that doesn't reads as none. The good
/// job beside them is kept, drafted and retired, and recovery passes.
#[tokio::test]
async fn an_unreadable_record_holds_up_only_its_own_job() {
    let w = world();
    let db = w.dir.path().join("private.db");
    let mut keys = Vec::new();
    for n in [1, 2] {
        let db = db.clone();
        keys.push(w.store.call(move |s| Ok(failure(s, &db, n))).await.unwrap());
    }
    // Claimed in this order, a millisecond apart, so their sessions page in this order.
    let mut jobs = Vec::new();
    for key in [keys[0].clone(), w.key.clone(), keys[1].clone()] {
        jobs.push(claim_of(&w, key).await.claim);
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    }
    let [unread, good, fixless] = &jobs[..] else {
        panic!("three jobs")
    };
    let k = super::key(&unread.key);
    w.store
        .call(move |s| {
            let claim = s.coder_existing(&k).unwrap().unwrap();
            Ok(s.coder_checkpoint(
                &claim,
                armageddon_core::store::CoderSnapshot::Creating(br#"{"shape":2}"#.to_vec()),
                jiff::Timestamp::now().into(),
            ))
        })
        .await
        .unwrap()
        .unwrap();
    for c in [good, fixless] {
        advance(&w, c, 3).await;
    }
    unverified(
        &w,
        good,
        json!({"assessment": "edits", "fix": ready()}).to_string(),
    )
    .await;
    let later = json!({"assessment": "edits", "fix": {"ready": {"commit": {"identity": 2}}}});
    unverified(&w, fixless, later.to_string()).await;

    // One job a page: a page whose only row is left out never ends the sweep early.
    let (mut seen, mut after) = (Vec::new(), None);
    loop {
        let page = w.writer.kept(after.clone(), 1).await.unwrap();
        let Some(k) = page.last() else { break };
        after = Some(k.claim.session().clone());
        seen.push(k.claim.session().clone());
    }
    assert_eq!(seen, [good.session().clone(), fixless.session().clone()]);
    let kept = w.writer.kept(None, 8).await.unwrap();
    assert!(matches!(kept[0].fix.as_deref(), Some(Fix::Ready(_))));
    assert!(kept[1].fix.is_none());

    let session = good.session().as_str().to_owned();
    let card = w.writer.propose_push(good.clone(), draft(&session)).await;
    assert!(matches!(card, Ok(Proposed::Card(_))), "{card:?}");
    let host = w.host();
    host.recover().await.unwrap();
    let phase = |c: &armageddon_agents::host::coder::Claim| {
        w.sql::<String>(&format!(
            "SELECT phase FROM coder_jobs WHERE session_id='{}'",
            c.session().as_str()
        ))
    };
    // The fixless job had nothing to wait for: retired. The good one waits on its card.
    assert!(matches!(phase(fixless).as_str(), "cleanup" | "closed"));
    assert_eq!(phase(good), "finished");
    assert_eq!(phase(unread), "creating");
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60);
    assert!(
        w.writer
            .retire(good.clone(), later, Duration::ZERO)
            .await
            .unwrap()
    );
    host.shutdown().await.unwrap();
    w.executor.shutdown().await;
}

/// The notes on the job's workstream, oldest first: (text, author).
fn notes(w: &World) -> Vec<(String, String)> {
    let db = rusqlite::Connection::open(w.dir.path().join("private.db")).unwrap();
    db.prepare("SELECT text,author FROM notes ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn by_the_coder(text: &str) -> Vec<(String, String)> {
    vec![(text.into(), r#"{"by":"agent","role":"coder"}"#.into())]
}

/// The job's run charged, then its Unverified finish handed to the writer as the worker
/// hands it, with `fix`.
async fn finished(w: &World, c: &armageddon_agents::host::coder::Claim, fix: Option<Fix>) {
    use armageddon_agents::host::coder::{Finish, Outcome};
    use armageddon_agents::playbook::coder::result::Review;
    let run = run_of(c);
    w.store
        .call(move |s| {
            Ok(s.ledger_charge(
                &run,
                &LedgerCharge {
                    usd: 10_000,
                    at: jiff::Timestamp::now().into(),
                    failed: false,
                    session_total: None,
                    estimated: false,
                },
            ))
        })
        .await
        .unwrap()
        .unwrap();
    let outcome = Outcome::Unverified(Box::new(Review::empty()));
    let run = Some(RunId::kept(run_of(c)));
    w.writer
        .finish(Finish::fake(c.clone(), run, outcome, fix))
        .await
        .unwrap();
}

/// A fix withheld at its finish, and a Coder that left nothing to commit: each finish leaves
/// the Coder's one note saying why there's no push, written with the finish itself, and a
/// restart adds none.
#[tokio::test]
async fn a_finish_with_no_push_leaves_the_coders_one_note_across_a_restart() {
    let cases = [
        (
            Some(Fix::Withheld("The edits touch CI files.".into())),
            "No push was proposed. The edits touch CI files.",
        ),
        (
            None,
            "No push was proposed. The Coder's work couldn't be checked.",
        ),
    ];
    for (fix, words) in cases {
        let w = world();
        let c = claim(&w).await.claim;
        advance(&w, &c, 3).await;
        w.changes.take();
        finished(&w, &c, fix.clone()).await;
        assert_eq!(notes(&w), by_the_coder(words));
        assert!(w.changes.take().workstreams, "{words}");
        let w = reopen(w).await;
        let session = c.session().as_str().to_owned();
        let gone = w
            .writer
            .propose_push(c.clone(), draft(&session))
            .await
            .unwrap();
        assert_eq!(gone, Proposed::Gone);
        assert_eq!(notes(&w), by_the_coder(words));
        w.executor.shutdown().await;
    }
}

/// A draft the sweep can't make is refused for good through the writer: the job keeps the
/// refusal, the Coder's note says why, and after a restart neither a refusal nor the fix's
/// own push adds a card or a note.
#[tokio::test]
async fn a_draft_that_cant_be_made_is_refused_once_with_the_coders_note() {
    let why = "The fix's commit couldn't be read back to show its push.";
    let w = world();
    let c = claim(&w).await.claim;
    advance(&w, &c, 3).await;
    finished(&w, &c, serde_json::from_value(ready()).unwrap()).await;
    assert_eq!(notes(&w), vec![]);
    w.changes.take();
    let refused = w.writer.refuse_draft(c.clone(), why.into()).await.unwrap();
    assert_eq!(refused, Proposed::Refused(why.into()));
    assert!(w.changes.take().workstreams);
    let note = by_the_coder(&format!("No push was proposed. {why}"));
    assert_eq!(notes(&w), note);
    assert!(w.writer.kept(None, 8).await.unwrap()[0].drafted);
    let w = reopen(w).await;
    let again = w
        .writer
        .refuse_draft(c.clone(), "Other.".into())
        .await
        .unwrap();
    assert_eq!(again, Proposed::Refused(why.into()));
    let session = c.session().as_str().to_owned();
    let proposed = w.writer.propose_push(c, draft(&session)).await.unwrap();
    assert_eq!(proposed, Proposed::Refused(why.into()));
    assert_eq!(w.sql::<i64>("SELECT count(*) FROM pushes"), 0);
    assert_eq!(notes(&w), note);
    w.executor.shutdown().await;
}

/// A push refused when proposed leaves the Coder's one note with its words, across a restart;
/// a card leaves none, even when a refusal follows.
#[tokio::test]
async fn a_refused_push_leaves_one_note_and_a_card_none() {
    let w = world();
    let c = claim(&w).await.claim;
    advance(&w, &c, 3).await;
    finished(&w, &c, serde_json::from_value(ready()).unwrap()).await;
    let session = c.session().as_str().to_owned();
    let mut d = draft(&session);
    d.payload.message = "Another fix\n".into();
    w.changes.take();
    let refused = w.writer.propose_push(c.clone(), d).await.unwrap();
    assert!(matches!(refused, Proposed::Refused(_)));
    assert!(w.changes.take().workstreams);
    let note = by_the_coder("No push was proposed. The push isn't the fix this job made.");
    assert_eq!(notes(&w), note);
    let w = reopen(w).await;
    w.writer.propose_push(c, draft(&session)).await.unwrap();
    assert_eq!(notes(&w), note);
    w.executor.shutdown().await;
    // A card: no note, now or after a refusal is asked for.
    let w = world();
    let c = claim(&w).await.claim;
    advance(&w, &c, 3).await;
    finished(&w, &c, serde_json::from_value(ready()).unwrap()).await;
    let session = c.session().as_str().to_owned();
    let card = w
        .writer
        .propose_push(c.clone(), draft(&session))
        .await
        .unwrap();
    assert!(matches!(card, Proposed::Card(_)));
    let still = w.writer.refuse_draft(c, "Words.".into()).await.unwrap();
    assert_eq!(still, card);
    assert_eq!(notes(&w), vec![]);
    w.executor.shutdown().await;
}

/// Runs `sql` on the store's file with `trigger` lifted for it and put back: how an upgrade's
/// migration rewrites a row that a running daemon never may.
fn rewrite(w: &World, trigger: &str, sql: &str) {
    let db = rusqlite::Connection::open(w.dir.path().join("private.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let kept: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = ?1",
            [trigger],
            |r| r.get(0),
        )
        .unwrap();
    db.execute_batch(&format!(
        "BEGIN; DROP TRIGGER {trigger}; {sql}; {kept}; COMMIT;"
    ))
    .unwrap();
}

/// Job `c`'s binding as `f` rewrites it.
fn rebind(w: &World, c: &armageddon_agents::host::coder::Claim, f: impl FnOnce(&str) -> String) {
    let session = c.session().as_str().to_owned();
    let binding: String = w.sql(&format!(
        "SELECT binding FROM coder_jobs WHERE session_id='{session}'"
    ));
    let binding = f(&binding).replace('\'', "''");
    rewrite(
        w,
        "coder_binding_fixed",
        &format!("UPDATE coder_jobs SET binding='{binding}' WHERE session_id='{session}'"),
    );
}

/// The push of job `c` can't run: its record doesn't read back as its job's.
async fn no_push(w: &World, c: &armageddon_agents::host::coder::Claim) -> bool {
    let session = c.session().as_str().parse().unwrap();
    w.store
        .call(move |s| Ok(super::push_job(s, &session)))
        .await
        .unwrap()
        .unwrap()
        .is_none()
}

/// Every session a sweep sees, a page of one at a time: a page whose only row is left out
/// never ends it early.
async fn swept(w: &World) -> Vec<HostSessionId> {
    let (mut seen, mut after) = (Vec::new(), None);
    loop {
        let page = w.writer.kept(after.clone(), 1).await.unwrap();
        let Some(k) = page.last() else { break };
        after = Some(k.claim.session().clone());
        seen.push(k.claim.session().clone());
    }
    seen
}

/// A claim an upgrade reshaped (its binding no longer reads, or reads but writes back other
/// bytes) leaves its job out of every page, with the good job beside it kept, swept and
/// proposed. Asked for by its own key, it is an error, and only that key's.
#[tokio::test]
async fn a_claim_that_no_longer_reads_back_holds_up_only_its_own_job() {
    fn another_shape(_: &str) -> String {
        r#"{"shape":2}"#.to_owned()
    }
    fn a_field_it_no_longer_has(b: &str) -> String {
        let mut v: Value = serde_json::from_str(b).unwrap();
        v["retired"] = json!(1);
        serde_json::to_string(&v).unwrap()
    }
    fn its_fields_in_another_order(b: &str) -> String {
        // The daemon's build may keep a Value's key order (agents enables serde_json's
        // preserve_order, and any run with agents in the graph unifies it in) or sort it.
        // A fresh Map filled in reverse differs from the stored bytes either way: with the
        // order kept it is the reversed order, without it the Map sorts, itself another
        // order than the struct wrote. The guard proves the drift was built.
        let v: Value = serde_json::from_str(b).unwrap();
        let mut map = serde_json::Map::new();
        for (k, value) in v.as_object().unwrap().iter().rev() {
            map.insert(k.clone(), value.clone());
        }
        let reordered = serde_json::to_string(&Value::Object(map)).unwrap();
        assert_ne!(reordered, b, "another order moves its fields");
        reordered
    }
    type Drift = fn(&str) -> String;
    let drifts: [(&str, Drift); 3] = [
        ("another shape", another_shape),
        ("a field it no longer has", a_field_it_no_longer_has),
        ("its fields in another order", its_fields_in_another_order),
    ];
    for (drift, f) in drifts {
        let w = world();
        let db = w.dir.path().join("private.db");
        let other = w.store.call(move |s| Ok(failure(s, &db, 1))).await.unwrap();
        let broken = claim_of(&w, other.clone()).await.claim;
        tokio::time::sleep(Duration::from_millis(3)).await;
        let good = claim_of(&w, w.key.clone()).await.claim;
        let phase = || {
            w.sql::<String>(&format!(
                "SELECT phase FROM coder_jobs WHERE session_id='{}'",
                broken.session().as_str()
            ))
        };
        let before = phase();
        rebind(&w, &broken, f);

        assert_eq!(swept(&w).await, [good.session().clone()], "{drift}");
        let kept = w.writer.kept(None, 8).await.unwrap();
        assert_eq!(kept.len(), 1, "{drift}");
        assert!(w.writer.existing(other.clone()).await.is_err(), "{drift}");
        assert!(no_push(&w, &broken).await, "{drift}");
        assert!(
            w.writer.claim(other, Native::random()).await.is_err(),
            "{drift}"
        );
        let again = w.writer.existing(w.key.clone()).await.unwrap();
        assert!(again.as_ref() == Some(&good), "{drift}");

        advance(&w, &good, 3).await;
        unverified(
            &w,
            &good,
            json!({"assessment": "edits", "fix": ready()}).to_string(),
        )
        .await;
        let session = good.session().as_str().to_owned();
        let card = w.writer.propose_push(good.clone(), draft(&session)).await;
        assert!(matches!(card, Ok(Proposed::Card(_))), "{drift}: {card:?}");
        let host = w.host();
        host.recover().await.unwrap();
        assert_eq!(phase(), before, "{drift}: left as it was");
        host.shutdown().await.unwrap();
        w.executor.shutdown().await;
    }
}

/// A claim that reads back but names another job's failure means the store can't be trusted:
/// the sweep stops, as for a snapshot of another session, and the key's own calls refuse.
#[tokio::test]
async fn a_claim_that_names_another_job_stops_the_sweep() {
    let w = world();
    let db = w.dir.path().join("private.db");
    let other = w.store.call(move |s| Ok(failure(s, &db, 1))).await.unwrap();
    let broken = claim_of(&w, other.clone()).await.claim;
    let good = claim_of(&w, w.key.clone()).await.claim;
    let theirs: String = w.sql(&format!(
        "SELECT binding FROM coder_jobs WHERE session_id='{}'",
        good.session().as_str()
    ));
    rebind(&w, &broken, |_| theirs);
    assert!(w.writer.kept(None, 8).await.is_err());
    assert!(w.writer.existing(other).await.is_err());
    assert!(
        no_push(&w, &broken).await,
        "its push can't run, and nothing else stops"
    );
    w.executor.shutdown().await;
}

/// A checkout directory an upgrade's rules no longer accept leaves its project's jobs out of
/// the page; the page itself still answers.
#[tokio::test]
async fn a_directory_that_no_longer_reads_back_leaves_its_jobs_out() {
    let w = world();
    let c = claim_of(&w, w.key.clone()).await.claim;
    assert_eq!(swept(&w).await, [c.session().clone()]);
    rewrite(
        &w,
        "coder_fixed",
        "UPDATE coder_projects SET directory='private/local/api.git'",
    );
    assert!(swept(&w).await.is_empty());
    assert!(w.writer.kept(None, 8).await.unwrap().is_empty());
    w.executor.shutdown().await;
}
