//! The writer is a private transaction double. Real governor, checkout,
//! restricted launch, and a scripted executable with no model or account.
use super::{
    GIT, Repo, WHEN, card,
    common::{Dirs, fake_claude, w},
    inputs,
};
use armageddon_agents::{
    AgentRuntime, Role, RuntimeCaps, RuntimeError, SessionHandle, SessionSpec,
    claude::{
        ClaudeRuntime,
        leftovers::{self, Run},
    },
    fake::{ManualWall, review_nonce},
    git::coder::{Progress, Step},
    governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger},
    host::{
        Backoff, Host, HostError, HostSessionId, Parts, PermissionParts, Reasked, StoreError,
        memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore},
        review::*,
    },
    permissions::{PermissionConfig, PreAllowed},
    runtime::{AdmittedReviewer, BoxFuture},
};
use armageddon_proto::local_api::agents::{
    SessionState,
    settings::{MAX_ROLE_AT_ONCE, RoleSettings},
};
use jiff::tz::TimeZone;
use serde_json::json;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Script {
    runtime: ClaudeRuntime,
    writer: Arc<Writer>,
}

impl AgentRuntime for Script {
    fn capabilities(&self) -> RuntimeCaps {
        self.runtime.capabilities()
    }
    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("generic start")
    }
    fn resume(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("generic resume")
    }
    fn admitted_reviewer(
        &self,
        spec: AdmittedReviewer,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        let x = &self.writer;
        x.calls.fetch_add(1, SeqCst);
        let mode = x.mode();
        let payload = &card()["payload"];
        let item = |kind: &str, line: u32| {
            let mut position = payload["position"].clone();
            position["line"] = json!(line);
            json!({"kind":kind,"position":position,"text":payload["text"],
                "uncertainty":"Concurrent refill was not reproduced."})
        };
        let items = match mode {
            "empty" => vec![],
            "nit" => vec![item("nit", 114)],
            "story" => vec![item("nit", 114), item("issue", 118), item("nit", 116)],
            "many" => vec![item("issue", 118), item("issue", 116)],
            _ => vec![item("issue", 118)],
        };
        let result = json!({"review":review_nonce(&spec).unwrap(),"items":items});
        let step = if mode == "hold" {
            json!({"sleep_ms":10000})
        } else {
            json!({"emit":{"type":"result","subtype":"success","is_error":false,"session_id":"$SESSION",
            "total_cost_usd":0.02,"result":result.to_string()}})
        };
        let script = json!({"on_start":[{"emit":{"type":"system","subtype":"init","tools":["Read","Grep","Glob"],
            "mcp_servers":[],"session_id":"$SESSION"}}],"turns":[[step]]});
        fs::write(&x.d.script, script.to_string()).unwrap();
        // What Claude Code would leave of this run, in this runtime's config.
        let run = Run {
            session: spec.ticket().session.clone(),
            cwd: spec.cwd().canonicalize().unwrap(),
            tmp: spec.tmp().to_owned(),
        };
        x.planted
            .lock()
            .unwrap()
            .push(crate::planted::plant(&x.d.work.join(".claude"), &run));
        if x.link.load(SeqCst) {
            let folder = &x.planted.lock().unwrap()[0].folder;
            let parked = x.d.work.join("parked");
            fs::rename(folder, &parked).unwrap();
            std::os::unix::fs::symlink(&parked, folder).unwrap();
        }
        self.runtime.admitted_reviewer(spec)
    }
    fn forget(&self, run: &Run, step: Step) -> Result<Progress, leftovers::Error> {
        self.runtime.forget(run, step)
    }
}

#[derive(Default)]
struct Rows {
    job: Option<ReviewJob>,
    pending: BTreeMap<HostSessionId, ReviewPending>,
    snapshot: Option<ReviewSnapshot>,
    finished: Vec<&'static str>,
    batches: Vec<(usize, usize)>,
    packet_summaries: Vec<Option<String>>,
    pages: Vec<usize>,
    begins: usize,
}

struct Writer {
    repo: Repo,
    ledger: MemoryLedger,
    memory: MemoryStore,
    d: Dirs,
    mode: Mutex<&'static str>,
    rows: Mutex<Rows>,
    role: Mutex<Option<RoleSettings>>,
    calls: AtomicUsize,
    claims: AtomicUsize,
    at_gate: Notify,
    release: Notify,
    /// Each launched run's leftovers, planted as it starts.
    planted: Mutex<Vec<crate::planted::Planted>>,
    /// Make the slug folder a link as the run starts.
    link: AtomicBool,
}

fn lost() -> StoreError {
    StoreError::Failed("PRIVATE".into())
}

impl ReviewStore for Writer {
    fn config(&self) -> ReviewConfig {
        ReviewConfig {
            data: self.repo.data.clone(),
            git: GIT.into(),
            mask: |s| Cow::Borrowed(s),
        }
    }

    fn claim_review(&self, key: ReviewKey, candidate: ReviewCandidate) -> Write<'_, ReviewClaimed> {
        Box::pin(async move {
            self.claims.fetch_add(1, SeqCst);
            if self.mode() == "block" {
                self.release.notified().await;
            }
            let job = {
                let mut rows = self.rows.lock().unwrap();
                if let Some(j) = &rows.job {
                    assert!(j.claim.key == key);
                    return Ok(ReviewClaimed::Existing(j.record.id.clone()));
                }
                let (trigger, a, b, c, d) = inputs(&self.repo);
                let mut binding = self.repo.binding.clone();
                binding.session = candidate.session.clone();
                let workstream = Some("ws_01JFW0000000000000000PAY42".try_into().unwrap());
                let record = candidate.record(workstream.clone());
                let claim = ReviewClaim {
                    key,
                    binding,
                    claude: candidate.claude,
                    source: b"original".to_vec(),
                    trigger: trigger.event.id.clone(),
                    workstream,
                    object_read: a.request_id.clone(),
                    diff_read: c.request_id.clone(),
                };
                let bridge = self.repo.binding.bridge.clone();
                let job = ReviewJob {
                    claim: claim.clone(),
                    record: record.clone(),
                    mapping: self.repo.mapping.clone(),
                    trigger,
                    object: ReviewRead {
                        bridge: bridge.clone(),
                        call: a,
                        outcome: b,
                    },
                    diff: ReviewRead {
                        bridge,
                        call: c,
                        outcome: d,
                    },
                };
                self.memory.seed(record.clone());
                rows.pending.insert(
                    record.id.clone(),
                    ReviewPending {
                        claim,
                        record,
                        phase: ReviewPhase::Preparing(None),
                    },
                );
                rows.job = Some(job.clone());
                job
            };
            if self.mode() == "claim" {
                self.wait().await;
            }
            Ok(ReviewClaimed::New(Box::new(job)))
        })
    }

    fn prepare_review(&self, c: ReviewClaim, snapshot: ReviewSnapshot) -> Write<'_, bool> {
        Box::pin(async move {
            if self.mode() == "stage" {
                self.wait().await;
            }
            let mut rows = self.rows.lock().unwrap();
            let p = rows.pending.get_mut(&c.binding.session).unwrap();
            assert!(p.claim == c);
            p.phase = match &snapshot {
                ReviewSnapshot::Creating(owner) => {
                    assert!(matches!(p.phase, ReviewPhase::Preparing(None)));
                    assert!(!self.path(&p.record.id).join("meta").exists());
                    ReviewPhase::Preparing(Some(owner.clone()))
                }
                ReviewSnapshot::Prepared(receipt) => {
                    assert!(matches!(p.phase, ReviewPhase::Preparing(Some(_))));
                    if self.mode() == "orphan" {
                        return Err(lost());
                    }
                    ReviewPhase::Queued(receipt.clone())
                }
            };
            let prepared = matches!(snapshot, ReviewSnapshot::Prepared(_));
            rows.snapshot = Some(snapshot);
            if prepared && self.mode() == "queued" {
                return Err(lost());
            }
            Ok(true)
        })
    }

    fn await_review_publication(&self, c: ReviewClaim) -> Write<'_, bool> {
        Box::pin(async move {
            assert!(self.rows.lock().unwrap().pending[&c.binding.session].claim == c);
            if self.mode() == "unpublished" {
                self.wait().await;
            }
            Ok(self.mode() != "revoked")
        })
    }

    fn fresh_review(&self, c: ReviewClaim) -> Write<'_, Option<ReviewJob>> {
        Box::pin(async move {
            let mut j = self.rows.lock().unwrap().job.clone().unwrap();
            assert!(j.claim == c);
            match self.mode() {
                "unpublished" => {
                    self.at_gate.notify_one();
                    return Ok(None);
                }
                "stale" => return Ok(None),
                "source" => j.claim.source.push(0),
                "read" => j.diff.call.request_id = j.object.call.request_id.clone(),
                "bridge" => j.trigger.bridge = Some("other".try_into().unwrap()),
                "generation" => j.claim.key.sequence += 1,
                "mapping" => j.mapping.repository[0] ^= 1,
                "lease" => {
                    fs::write(self.path(&j.record.id).join("unexpected"), "changed").unwrap()
                }
                _ => {}
            }
            Ok(Some(j))
        })
    }

    fn begin_review(&self, b: ReviewBegin) -> Write<'_, bool> {
        Box::pin(async move {
            if self.mode() == "refuse" {
                return Ok(false);
            }
            {
                let mut rows = self.rows.lock().unwrap();
                let p = rows.pending.get_mut(&b.record.id).unwrap();
                assert!(p.claim == b.claim && matches!(p.phase, ReviewPhase::Queued(_)));
                assert_eq!(b.settings, self.role.lock().unwrap().clone().unwrap());
                assert_eq!(b.record.model, b.settings.model.as_str());
                assert!(matches!(b.record.state, SessionState::Working { .. }));
                let ledger = self.ledger.entries().pop().unwrap();
                assert!(ledger.charge.is_none());
                assert_eq!(ledger.reservation.most, b.settings.per_run_micros);
                assert_eq!(
                    b.run.0,
                    format!("{}/{}", b.record.id, ledger.reservation.id.as_str())
                );
                p.phase = ReviewPhase::Started(b.run);
                p.record = b.record.clone();
                self.memory.seed(b.record);
                rows.begins += 1;
            }
            if self.mode() == "begin" {
                return Err(lost());
            }
            if self.mode() == "starting" {
                self.wait().await;
            }
            Ok(true)
        })
    }

    fn finish_review(&self, f: ReviewFinish) -> Write<'_, bool> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            let id = &f.record.id;
            let p = rows.pending.get(id).unwrap();
            assert!(p.claim == f.claim);
            match &p.phase {
                ReviewPhase::Started(run) => assert_eq!(f.run.as_ref(), Some(run)),
                _ => assert!(f.run.is_none()),
            }
            assert!(f.record.ended_at.is_some() && f.record.running_since.is_none());
            let outcome = match f.outcome {
                ReviewOutcome::Complete(cards) => {
                    if self.mode() == "finish"
                        || self.ledger.entries().last().unwrap().charge.is_none()
                    {
                        return Err(lost());
                    }
                    assert_eq!(cards.head, self.repo.binding.head);
                    for (i, item) in cards.findings.iter().enumerate() {
                        assert_eq!(json!(item.packet.provenance)["session"], json!(id));
                        let mut expected = card()["payload"].clone();
                        if self.mode() == "many" && i == 1 {
                            expected["position"]["line"] = json!(116);
                        }
                        assert_eq!(json!(item.comment), expected);
                        rows.packet_summaries.push(item.packet.summary.clone());
                    }
                    rows.batches.push((cards.findings.len(), cards.held));
                    "complete"
                }
                ReviewOutcome::Stopped => "stopped",
                ReviewOutcome::Interrupted => "interrupted",
                ReviewOutcome::Failed => "failed",
                ReviewOutcome::Uncertain => "uncertain",
            };
            rows.finished.push(outcome);
            self.memory.seed(f.record.clone());
            rows.pending.remove(id);
            if outcome != "uncertain"
                && let Some(snapshot) = rows.snapshot.clone()
            {
                rows.pending.insert(
                    id.clone(),
                    ReviewPending {
                        claim: f.claim,
                        record: f.record,
                        phase: ReviewPhase::Cleanup(snapshot),
                    },
                );
                return Ok(true);
            }
            Ok(false)
        })
    }

    fn pending_reviews(
        &self,
        after: Option<HostSessionId>,
        limit: usize,
    ) -> Write<'_, Vec<ReviewPending>> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            assert!((1..=8).contains(&limit));
            rows.pages.push(limit);
            Ok(rows
                .pending
                .iter()
                .filter(|(id, _)| after.as_ref().is_none_or(|a| *id > a))
                .take(limit)
                .map(|(_, v)| v.clone())
                .collect())
        })
    }

    fn review_cleaned(&self, claim: ReviewClaim) -> Write<'_, ()> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            let id = &claim.binding.session;
            assert!(!self.path(id).exists());
            let p = rows.pending.remove(id).unwrap();
            assert!(p.claim == claim && matches!(p.phase, ReviewPhase::Cleanup(_)));
            Ok(())
        })
    }
}

fn role() -> RoleSettings {
    serde_json::from_value(
        json!({"role":"reviewer","model":"chosen","at_once":1,"per_run_micros":250000}),
    )
    .unwrap()
}

impl Writer {
    fn new(mode: &'static str) -> Arc<Self> {
        Arc::new(Self {
            repo: Repo::new(),
            ledger: MemoryLedger::default(),
            memory: MemoryStore::default(),
            d: Dirs::new(&json!({})),
            mode: Mutex::new(mode),
            rows: Mutex::default(),
            role: Mutex::new(Some(role())),
            calls: AtomicUsize::new(0),
            claims: AtomicUsize::new(0),
            planted: Mutex::default(),
            link: AtomicBool::new(false),
            at_gate: Notify::new(),
            release: Notify::new(),
        })
    }
    fn mode(&self) -> &'static str {
        *self.mode.lock().unwrap()
    }
    async fn wait(&self) {
        self.at_gate.notify_one();
        self.release.notified().await;
    }
    fn key(&self) -> ReviewKey {
        ReviewKey {
            bridge: self.repo.binding.bridge.clone(),
            change: self.repo.binding.change.clone(),
            sequence: 73,
        }
    }
    fn path(&self, id: &HostSessionId) -> PathBuf {
        self.repo
            .data
            .join("worktrees")
            .join(format!("review-{id}"))
    }
    async fn open(self: &Arc<Self>) -> (Host, Governor) {
        let wall = Arc::new(ManualWall::new(WHEN.parse().unwrap(), TimeZone::UTC));
        let gov = Governor::open(
            Limits::new(Limit::new(2)).with(Role::Reviewer, Limit::new(1)),
            Arc::new(self.ledger.clone()),
            wall.clone(),
        )
        .await
        .unwrap();
        let mut env = self.d.parent_env();
        env.retain(|(k, _)| k != "HOME" && k != "CLAUDE_CONFIG_DIR" && k != "PATH");
        env.extend([
            ("HOME".into(), self.d.work.clone().into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ]);
        let executable = if self.mode() == "missing" {
            self.d.work.join("missing")
        } else {
            fake_claude()
        };
        let runtime = Script {
            runtime: ClaudeRuntime::new(executable, env).with_grace(Duration::from_millis(100)),
            writer: self.clone(),
        };
        let store = if self.mode() == "absent" {
            self.memory.clone()
        } else {
            self.memory.clone().with_reviews(self.clone())
        };
        let parts = Parts {
            store: Arc::new(store),
            runtime: Arc::new(GovernedRuntime::new(runtime, gov.clone())),
            launcher: Arc::new(FakeLauncher::new(&self.d.work)),
            wall,
            tools: Arc::new(FakeTools::new(self.memory.clone())),
            requests: Arc::new(FakeRequests::new(Reasked::Lost)),
            permissions: PermissionParts {
                config: PermissionConfig::new(Duration::from_secs(60)),
                pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
                backoff: Backoff {
                    first: Duration::from_millis(5),
                    most: Duration::from_millis(50),
                },
            },
        };
        let writer = self.clone();
        let host = w(Host::open_with_settings(
            parts,
            Arc::new(move |r| {
                assert_eq!(r, Role::Reviewer);
                writer.role.lock().unwrap().clone()
            }),
        ))
        .await
        .unwrap();
        (host, gov)
    }
    fn finished(&self) -> Vec<&'static str> {
        self.rows.lock().unwrap().finished.clone()
    }
}

async fn until(done: impl Fn() -> bool) {
    w(async {
        while !done() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}
async fn drain(host: &Host) {
    until(|| host.tasks() == (0, 0)).await;
}

#[tokio::test]
async fn exactly_one_governed_review_even_after_caller_loss_and_duplicate_ready() {
    let x = Writer::new("claim");
    let (host, _) = x.open().await;
    let h = host.clone();
    let key = x.key();
    let caller = tokio::spawn(async move { h.start_review(key).await });
    w(x.at_gate.notified()).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let id = w(host.start_review(x.key())).await.unwrap();
    assert!(host.retry(&id).await.is_err());
    assert!(host.open_live(&id).await.is_err());
    assert!(host.message(&id, "no").await.is_err());
    x.release.notify_one();
    drain(&host).await;
    assert_eq!(x.finished(), ["complete"]);
    assert_eq!(x.rows.lock().unwrap().batches, [(1, 0)]);
    assert_eq!(x.calls.load(SeqCst), 1);
    assert_eq!(x.ledger.entries()[0].charge.unwrap().usd, 20000);
    let args = x.d.argv();
    assert!(args.windows(2).any(|w| w == ["--model", "chosen"]));
    assert!(args.windows(2).any(|w| w == ["--max-budget-usd", "0.25"]));
    assert!(!x.path(&id).exists());
    let record = x.memory.record(&id).unwrap();
    assert_eq!(record.cost_micros, Some(20000));
    assert_eq!(
        record.state,
        SessionState::Done {
            summary: Some("1 finding".into())
        }
    );
    assert_eq!(
        x.rows.lock().unwrap().packet_summaries,
        [Some("1 finding".into())]
    );
    assert_eq!(record.setup.cwd, PathBuf::from("review"));
    assert!(record.setup.prompt.is_none() && record.queued_turn.is_none());
    assert!(x.memory.entries(&id).is_empty() && x.memory.runs().is_empty());
    assert!(host.start(record.setup).await.is_err());
    assert!(host.retry(&id).await.is_err());
    assert!(host.open_live(&id).await.is_err());
    assert!(host.message(&id, "no").await.is_err());
    assert_eq!(host.start_review(x.key()).await.unwrap(), id);
    w(host.close()).await;
    assert_eq!(x.calls.load(SeqCst), 1);
}

#[tokio::test]
async fn done_and_every_packet_show_the_same_finding_and_nitpick_counts() {
    for (mode, count, held, summary) in [
        ("empty", 0, 0, "0 findings"),
        ("nit", 0, 1, "0 findings, 1 nitpick held back"),
        ("story", 1, 2, "1 finding, 2 nitpicks held back"),
        ("many", 2, 0, "2 findings"),
    ] {
        let x = Writer::new(mode);
        let (h, _) = x.open().await;
        let id = h.start_review(x.key()).await.unwrap();
        drain(&h).await;
        let rows = x.rows.lock().unwrap();
        assert_eq!(rows.batches, [(count, held)]);
        assert_eq!(rows.packet_summaries, vec![Some(summary.to_owned()); count]);
        assert_eq!(
            x.memory.record(&id).unwrap().state,
            SessionState::Done {
                summary: Some(summary.into())
            }
        );
        assert!(!x.path(&id).exists());
    }
}

async fn unpublished() -> (Arc<Writer>, HostSessionId, Host, Governor) {
    let x = Writer::new("queued");
    let (host, _) = x.open().await;
    let id = w(host.start_review(x.key())).await.unwrap();
    drain(&host).await;
    w(host.close()).await;
    assert!(matches!(
        x.rows.lock().unwrap().pending.get(&id).map(|p| &p.phase),
        Some(ReviewPhase::Queued(_))
    ));
    *x.mode.lock().unwrap() = "unpublished";
    let (host, g) = x.open().await;
    w(x.at_gate.notified()).await;
    (x, id, host, g)
}

#[tokio::test]
async fn recovered_checkout_waits_for_publication_before_admission() {
    let (x, id, h, g) = unpublished().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(x.ledger.entries().is_empty(), "admitted before publication");
    assert!(g.status().queue.is_empty());
    assert!(x.finished().is_empty());
    assert_eq!(x.calls.load(SeqCst), 0);
    {
        let rows = x.rows.lock().unwrap();
        let p = &rows.pending[&id];
        let ReviewPhase::Queued(receipt) = &p.phase else {
            panic!()
        };
        let run = super::RunRef(format!("{id}/probe"));
        drop(
            receipt
                .acquire(&x.repo.data, &x.repo.mapping, &p.claim.binding, run)
                .unwrap(),
        );
    }
    tokio::time::resume();
    *x.mode.lock().unwrap() = "normal";
    x.release.notify_one();
    drain(&h).await;
    assert_eq!(x.finished(), ["complete"]);
    assert_eq!(x.calls.load(SeqCst), 1);
    assert_eq!(x.ledger.entries().len(), 1);
    assert!(!x.path(&id).exists());
}

#[tokio::test]
async fn cancelled_publication_waits_never_admit_or_replay() {
    for mode in ["stop", "close", "revoked", "disabled"] {
        never_admit(mode).await;
    }
}

#[tokio::test]
async fn publication_timeout_never_admits_or_replays() {
    never_admit("timeout").await;
}

#[tokio::test]
async fn publication_at_the_deadline_never_admits_or_replays() {
    never_admit("late").await;
}

async fn never_admit(mode: &'static str) {
    let (x, id, h, _) = unpublished().await;
    match mode {
        "stop" => w(h.stop(&id)).await.unwrap(),
        "close" => w(h.close()).await,
        "timeout" | "late" => {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(60)).await;
            if mode == "late" {
                *x.mode.lock().unwrap() = "normal";
                x.release.notify_one();
            }
            tokio::time::resume();
        }
        _ => {
            if mode == "disabled" {
                *x.role.lock().unwrap() = None;
            }
            *x.mode.lock().unwrap() = mode;
            x.release.notify_one();
        }
    }
    drain(&h).await;
    let expected = if matches!(mode, "stop" | "close") {
        "stopped"
    } else {
        "failed"
    };
    assert_eq!(x.finished(), [expected], "{mode}");
    assert!(!x.path(&id).exists());
    assert!(h.retry(&id).await.is_err());
    w(h.close()).await;
    *x.mode.lock().unwrap() = "normal";
    *x.role.lock().unwrap() = Some(role());
    let (next, _) = x.open().await;
    drain(&next).await;
    assert!(x.ledger.entries().is_empty(), "{mode}");
    assert_eq!(x.calls.load(SeqCst), 0, "{mode}");
    assert_eq!(x.rows.lock().unwrap().begins, 0);
    w(next.close()).await;
}

#[tokio::test]
async fn recovered_publication_is_rechecked_after_capacity() {
    let (x, id, h, g) = unpublished().await;
    let held = g.permit(Role::Reviewer, None).await.unwrap();
    *x.mode.lock().unwrap() = "normal";
    x.release.notify_one();
    until(|| !g.status().queue.is_empty()).await;
    *x.mode.lock().unwrap() = "stale";
    drop(held);
    drain(&h).await;
    assert_eq!(x.finished(), ["failed"]);
    assert_eq!(x.calls.load(SeqCst), 0);
    assert_eq!(x.rows.lock().unwrap().begins, 0);
    assert!(!x.path(&id).exists());
}

#[tokio::test]
async fn only_an_unstarted_queued_receipt_can_resume_and_a_partial_copy_is_reclaimed() {
    for (mode, expect, launches) in [
        ("queued", "complete", 1),
        ("orphan", "interrupted", 0),
        ("begin", "uncertain", 0),
        ("finish", "uncertain", 1),
    ] {
        let x = Writer::new(mode);
        let (host, _) = x.open().await;
        let id = w(host.start_review(x.key())).await.unwrap();
        drain(&host).await;
        assert!(x.path(&id).exists(), "{mode}");
        assert!(x.finished().is_empty());
        w(host.close()).await;
        *x.mode.lock().unwrap() = "normal";
        for _ in 0..2 {
            let (h, _) = x.open().await;
            drain(&h).await;
            assert_eq!(x.calls.load(SeqCst), launches, "{mode}");
            assert_eq!(x.finished(), [expect], "{mode}");
            assert_eq!(x.path(&id).exists(), expect == "uncertain", "{mode}");
            assert!(h.retry(&id).await.is_err());
            w(h.close()).await;
        }
    }
}

#[tokio::test]
async fn only_the_same_current_job_and_intact_checkout_may_start() {
    for mode in [
        "stale",
        "generation",
        "source",
        "read",
        "bridge",
        "mapping",
        "lease",
        "refuse",
        "reserve",
        "missing",
    ] {
        let x = Writer::new(mode);
        let (h, _) = x.open().await;
        x.ledger.fail_reserve(mode == "reserve");
        let id = w(h.start_review(x.key())).await.unwrap();
        drain(&h).await;
        assert_eq!(x.finished(), ["failed"], "{mode}");
        assert!(matches!(
            x.memory.record(&id).unwrap().state,
            SessionState::Failed { retry: false, .. }
        ));
        assert_eq!(
            x.calls.load(SeqCst),
            usize::from(mode == "missing"),
            "{mode}"
        );
        assert!(!x.d.log.exists());
        assert_eq!(x.path(&id).exists(), mode == "lease", "{mode}");
        assert!(x.rows.lock().unwrap().batches.is_empty());
        until(|| x.ledger.entries().iter().all(|e| e.charge.is_some())).await;
        assert!(
            x.ledger
                .entries()
                .iter()
                .all(|e| e.charge.unwrap().usd == 0)
        );
    }
}

#[tokio::test]
async fn ledger_failure_does_not_publish_or_authorize_cleanup() {
    let x = Writer::new("charge");
    let (h, _) = x.open().await;
    x.ledger.fail_charge(true);
    let id = w(h.start_review(x.key())).await.unwrap();
    drain(&h).await;
    assert!(x.path(&id).exists());
    assert_eq!(x.calls.load(SeqCst), 1);
    assert!(x.rows.lock().unwrap().batches.is_empty());
    w(h.close()).await;
    assert_eq!(x.finished(), ["uncertain"]);
    x.ledger.fail_charge(false);
    let (h, _) = x.open().await;
    drain(&h).await;
    assert_eq!(x.finished(), ["uncertain"]);
    assert_eq!(x.calls.load(SeqCst), 1);
    assert!(x.path(&id).exists());
}

#[tokio::test]
async fn stop_and_shutdown_wait_for_the_reader_and_never_replay() {
    for close in [false, true] {
        let x = Writer::new("hold");
        let (h, _) = x.open().await;
        let id = h.start_review(x.key()).await.unwrap();
        until(|| !x.d.stdin().is_empty()).await;
        assert!(x.path(&id).exists());
        if !close {
            w(h.stop(&id)).await.unwrap();
        }
        w(h.close()).await;
        assert_eq!(x.finished(), ["stopped"]);
        assert!(!x.path(&id).exists());
        assert!(x.ledger.entries()[0].charge.is_some());
        let (h, _) = x.open().await;
        drain(&h).await;
        assert_eq!(x.calls.load(SeqCst), 1);
    }
}

#[tokio::test]
async fn changed_settings_stop_and_repository_replacement_while_waiting_prevent_launch() {
    for mode in ["changed", "disabled", "replaced", "stop"] {
        let x = Writer::new(mode);
        let (h, g) = x.open().await;
        let held = g.permit(Role::Reviewer, None).await.unwrap();
        let id = h.start_review(x.key()).await.unwrap();
        until(|| !g.status().queue.is_empty()).await;
        match mode {
            "changed" => x.role.lock().unwrap().as_mut().unwrap().per_run_micros = None,
            "disabled" => *x.role.lock().unwrap() = None,
            "replaced" => fs::rename(&x.repo.src, x.repo.src.with_extension("gone")).unwrap(),
            _ => w(h.stop(&id)).await.unwrap(),
        }
        drop(held);
        drain(&h).await;
        assert_eq!(
            x.finished(),
            [if mode == "stop" { "stopped" } else { "failed" }],
            "{mode}"
        );
        assert!(!x.path(&id).exists());
        assert_eq!(x.calls.load(SeqCst), 0);
        assert_eq!(x.rows.lock().unwrap().begins, 0);
    }
}

#[tokio::test]
async fn settings_are_rechecked_even_if_begin_was_held() {
    let x = Writer::new("starting");
    let (h, _) = x.open().await;
    let id = h.start_review(x.key()).await.unwrap();
    w(x.at_gate.notified()).await;
    x.role.lock().unwrap().as_mut().unwrap().model = "different".try_into().unwrap();
    x.release.notify_one();
    drain(&h).await;
    assert_eq!(x.finished(), ["failed"]);
    assert_eq!(x.calls.load(SeqCst), 0);
    assert!(!x.path(&id).exists());
}

#[tokio::test]
async fn absent_writer_or_settings_and_excess_claims_never_reach_the_store() {
    let x = Writer::new("absent");
    let (h, _) = x.open().await;
    assert!(h.start_review(x.key()).await.is_err());
    *x.mode.lock().unwrap() = "block";
    let (h, _) = x.open().await;
    *x.role.lock().unwrap() = None;
    assert!(h.start_review(x.key()).await.is_err());
    assert_eq!(x.claims.load(SeqCst), 0);
    *x.role.lock().unwrap() = Some(role());
    let mut tasks = vec![];
    for _ in 0..MAX_ROLE_AT_ONCE {
        let h = h.clone();
        let key = x.key();
        tasks.push(tokio::spawn(async move { h.start_review(key).await }));
    }
    until(|| x.claims.load(SeqCst) == MAX_ROLE_AT_ONCE as usize).await;
    assert!(matches!(
        h.start_review(x.key()).await,
        Err(HostError::Busy)
    ));
    x.release.notify_waiters();
    for t in tasks {
        w(t).await.unwrap().unwrap();
    }
    drain(&h).await;
    assert_eq!(x.calls.load(SeqCst), 1);
}

#[tokio::test]
async fn a_held_begin_cannot_launch_after_the_source_or_checkout_changes() {
    for checkout in [false, true] {
        let x = Writer::new("starting");
        let (h, _) = x.open().await;
        let id = h.start_review(x.key()).await.unwrap();
        w(x.at_gate.notified()).await;
        if checkout {
            fs::write(x.path(&id).join("unexpected"), "changed").unwrap();
        } else {
            fs::rename(&x.repo.src, x.repo.src.with_extension("gone")).unwrap();
        }
        x.release.notify_one();
        drain(&h).await;
        assert_eq!(x.calls.load(SeqCst), 0);
        assert_eq!(x.finished(), ["failed"]);
        assert_eq!(x.path(&id).exists(), checkout);
    }
}

#[tokio::test]
async fn recovery_reads_bounded_pages_without_skipping_rows_as_they_close() {
    let x = Writer::new("normal");
    let candidate = ReviewCandidate {
        session: super::SESSION.try_into().unwrap(),
        claude: armageddon_agents::SessionId::random(),
        settings: role(),
        at: serde_json::from_value(json!(WHEN)).unwrap(),
    };
    x.claim_review(x.key(), candidate).await.unwrap();
    {
        let mut rows = x.rows.lock().unwrap();
        let initial = rows.pending.values().next().unwrap().clone();
        for i in 1..19 {
            let mut p = initial.clone();
            let id = HostSessionId::try_from(format!("ses_{i:026}")).unwrap();
            p.claim.binding.session = id.clone();
            p.record.id = id.clone();
            rows.pending.insert(id, p);
        }
    }
    let (host, _) = x.open().await;
    drain(&host).await;
    let rows = x.rows.lock().unwrap();
    assert_eq!(rows.finished, ["interrupted"; 19]);
    assert!(rows.pending.is_empty());
    assert!(rows.pages.len() >= 4);
    assert_eq!(x.calls.load(SeqCst), 0);
}

#[tokio::test]
async fn stopping_during_the_ownership_write_drains_staging_before_returning() {
    let x = Writer::new("stage");
    let (h, _) = x.open().await;
    let id = w(h.start_review(x.key())).await.unwrap();
    w(x.at_gate.notified()).await;
    assert!(x.path(&id).join("lock").is_file());
    assert!(!x.path(&id).join("meta").exists());
    w(h.stop(&id)).await.unwrap();
    assert!(!x.path(&id).exists());
    assert_eq!(x.finished(), ["stopped"]);
    assert!(x.ledger.entries().is_empty());
    assert_eq!(x.calls.load(SeqCst), 0);
}

#[tokio::test]
async fn claude_codes_copy_goes_with_the_checkout_and_an_uncertain_run_keeps_both() {
    let x = Writer::new("normal");
    let (host, _) = x.open().await;
    let id = w(host.start_review(x.key())).await.unwrap();
    drain(&host).await;
    assert_eq!(x.finished(), ["complete"]);
    assert!(!x.path(&id).exists());
    let left = x.planted.lock().unwrap().pop().unwrap().left();
    assert!(left.is_empty(), "{left:?}");
    w(host.close()).await;

    // Left uncertain, both stay.
    let x = Writer::new("finish");
    let (host, _) = x.open().await;
    let id = w(host.start_review(x.key())).await.unwrap();
    drain(&host).await;
    w(host.close()).await;
    *x.mode.lock().unwrap() = "normal";
    let (h, _) = x.open().await;
    drain(&h).await;
    assert_eq!(x.finished(), ["uncertain"]);
    assert!(x.path(&id).exists());
    assert_eq!(x.planted.lock().unwrap()[0].left().len(), 5);
    w(h.close()).await;
}

#[tokio::test]
async fn a_changed_copy_holds_the_cleanup_and_the_restart_finishes_it() {
    let x = Writer::new("normal");
    x.link.store(true, SeqCst);
    let (host, _) = x.open().await;
    let id = w(host.start_review(x.key())).await.unwrap();
    drain(&host).await;
    w(host.close()).await;
    assert_eq!(x.finished(), ["complete"]);
    assert!(
        x.path(&id).exists(),
        "the checkout waits for Claude Code's copy"
    );
    let (folder, session) = {
        let p = &x.planted.lock().unwrap()[0];
        (p.folder.clone(), p.run.session.clone())
    };
    let parked = x.d.work.join("parked");
    assert!(parked.join(format!("{session}.jsonl")).is_file());
    assert!(x.rows.lock().unwrap().pending.contains_key(&id));

    fs::remove_file(&folder).unwrap();
    fs::rename(&parked, &folder).unwrap();
    let (h, _) = x.open().await;
    until(|| !x.rows.lock().unwrap().pending.contains_key(&id)).await;
    drain(&h).await;
    assert!(!x.path(&id).exists());
    let left = x.planted.lock().unwrap()[0].left();
    assert!(left.is_empty(), "{left:?}");
    w(h.close()).await;
}
