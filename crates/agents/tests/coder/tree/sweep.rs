//! Restart and retention of private checkouts, against a writer double that
//! keeps many jobs. Real checkouts on disk, a paused wall clock.
#![allow(clippy::panic)]
use super::{
    GIT, Repo,
    cleanup::{create, other},
    driver::{Script, wait},
};
use armageddon_agents::{
    SessionId, SessionSpec,
    claude::leftovers::{self, Run},
    fake::ManualWall,
    git::coder::{Progress, Receipt, Step, push::Transport},
    governor::{Admit, GovernedRuntime, Governor, Limits, MemoryLedger, RunId},
    host::{
        HostSessionId, StoreError,
        coder::{Error as Error2, *},
    },
    model::RuntimeCaps,
    playbook::coder::plan::Binding,
    runtime::{AdmittedCoder, AgentRuntime, BoxFuture, RuntimeError, SessionHandle},
};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{Notify, mpsc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Push {
    None,
    Pending,
    Sent,
    Withdrawn,
}

pub(super) struct Row {
    pub(super) kept: Kept,
    pub(super) finished: jiff::Timestamp,
    /// A change.open or drafting step still wants the checkout.
    pub(super) needed: bool,
    pub(super) push: Push,
    pub(super) withdrawn: Option<&'static str>,
    pub(super) cleaned: bool,
    pub(super) settled: bool,
}

#[derive(Default)]
pub(super) struct Rows {
    pub(super) rows: Mutex<BTreeMap<HostSessionId, Row>>,
    /// Lose this many cleaned writes without committing them.
    pub(super) lose: Mutex<usize>,
    /// Hold the first page until released.
    pub(super) hold: Mutex<bool>,
    pub(super) held: Notify,
    pub(super) release: Notify,
    pub(super) cleaned: Notify,
}

impl Rows {
    fn rows(&self) -> MutexGuard<'_, BTreeMap<HostSessionId, Row>> {
        self.rows.lock().unwrap()
    }
    fn row(&self, c: &Claim) -> MutexGuard<'_, BTreeMap<HostSessionId, Row>> {
        let rows = self.rows();
        assert!(rows[c.session()].kept.claim == *c);
        rows
    }
}

fn unused<T>() -> Write<'static, T> {
    panic!("no job runs in these tests")
}

impl CoderStore for Rows {
    fn propose_push(&self, _: Claim, _: Draft) -> Write<'_, Proposed> {
        unused()
    }
    fn refuse_draft(&self, _: Claim, _: String) -> Write<'_, Proposed> {
        unused()
    }
    fn existing(&self, _: Key) -> Write<'_, Option<Claim>> {
        Box::pin(async { Ok(None) })
    }
    fn claim(&self, _: Key, _: SessionId) -> Write<'_, Claimed> {
        // Reached only by an unblocked host.
        Box::pin(async { Ok(Claimed::Refused) })
    }
    fn checkpoint(&self, _: Claim, _: Snapshot) -> Write<'_, bool> {
        unused()
    }
    fn fresh(&self, _: Claim) -> Write<'_, Option<Job>> {
        unused()
    }
    fn begin(
        &self,
        _: Claim,
        _: RunId,
    ) -> Write<'_, Option<armageddon_agents::governor::Reservation>> {
        unused()
    }
    fn cancel(&self, _: Claim) -> Write<'_, ()> {
        unused()
    }
    fn finish(&self, _: Finish) -> Write<'_, ()> {
        unused()
    }
    fn kept(&self, after: Option<HostSessionId>, limit: usize) -> Write<'_, Vec<Kept>> {
        Box::pin(async move {
            if std::mem::take(&mut *self.hold.lock().unwrap()) {
                self.held.notify_one();
                self.release.notified().await;
            }
            Ok(self
                .rows()
                .iter()
                .filter(|(id, r)| !r.cleaned && after.as_ref().is_none_or(|a| *id > a))
                .take(limit)
                .map(|(_, r)| r.kept.clone())
                .collect())
        })
    }
    fn interrupt(&self, c: Claim) -> Write<'_, bool> {
        Box::pin(async move {
            let mut rows = self.row(&c);
            let r = rows.get_mut(c.session()).unwrap();
            if r.kept.phase != (Phase::Open { started: false }) {
                return Ok(false);
            }
            r.kept.phase = Phase::Finished { uncertain: false };
            Ok(true)
        })
    }
    fn retire(&self, c: Claim, now: jiff::Timestamp, retain: Duration) -> Write<'_, bool> {
        Box::pin(async move {
            let mut rows = self.row(&c);
            let r = rows.get_mut(c.session()).unwrap();
            match r.kept.phase {
                Phase::Cleanup => return Ok(true),
                Phase::Finished { uncertain: false } => {}
                _ => panic!("only a finished, certain job can retire"),
            }
            let expired = now >= r.finished.checked_add(retain).unwrap();
            if (r.needed || r.push == Push::Pending) && !expired {
                return Ok(false);
            }
            if r.push == Push::Pending {
                r.push = Push::Withdrawn;
                r.withdrawn = Some("Checkout gone");
            }
            r.kept.phase = Phase::Cleanup;
            Ok(true)
        })
    }
    fn spawned(&self, _: Claim, _: RunId, _: Editor) -> Write<'_, bool> {
        unused()
    }
    fn settle(&self, c: Claim, run: Option<RunId>) -> Write<'_, bool> {
        Box::pin(async move {
            let mut rows = self.row(&c);
            let r = rows.get_mut(c.session()).unwrap();
            assert_eq!(r.kept.run, run);
            if !matches!(
                r.kept.phase,
                Phase::Open { started: true } | Phase::Finished { uncertain: true }
            ) {
                return Ok(false);
            }
            r.kept.phase = Phase::Finished { uncertain: false };
            r.settled = true;
            Ok(true)
        })
    }
    fn cleaned(&self, c: Claim) -> Write<'_, ()> {
        Box::pin(async move {
            let mut rows = self.row(&c);
            assert_eq!(rows[c.session()].kept.phase, Phase::Cleanup);
            let mut lose = self.lose.lock().unwrap();
            if *lose > 0 {
                *lose -= 1;
                return Err(StoreError::Failed("lost".into()));
            }
            rows.get_mut(c.session()).unwrap().cleaned = true;
            self.cleaned.notify_one();
            Ok(())
        })
    }
}

pub(super) struct World {
    pub(super) f: Repo,
    pub(super) store: Arc<Rows>,
    pub(super) wall: Arc<ManualWall>,
    pub(super) host: CoderHost,
    /// Directories by session number.
    pub(super) dirs: BTreeMap<usize, PathBuf>,
    pub(super) claims: BTreeMap<usize, Claim>,
}

fn claim(binding: &Binding) -> Claim {
    let c = &binding.candidate;
    Claim {
        key: Key {
            bridge: c.bridge.clone(),
            registration: c.registration,
            pipeline: c.pipeline.clone(),
            change: c.change.clone(),
            generation: 1,
        },
        native: SessionId::random(),
        binding: binding.clone(),
    }
}

/// The scripted Coder, whose leftovers live in a config folder of the test's.
struct Keeps(Script, PathBuf);

impl AgentRuntime for Keeps {
    fn admitted_coder(&self, spec: AdmittedCoder) -> Option<SessionHandle> {
        self.0.admitted_coder(spec)
    }
    fn forget(&self, run: &Run, step: Step) -> Result<Progress, leftovers::Error> {
        leftovers::remove(Some(&self.1), run, step)
    }
    fn capabilities(&self) -> RuntimeCaps {
        self.0.capabilities()
    }
    fn start(&self, s: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        self.0.start(s)
    }
    fn resume(&self, s: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        self.0.resume(s)
    }
}

pub(super) enum Disk {
    /// Only the lock: the Creating checkpoint never committed.
    Lock,
    Creating,
    Prepared,
}

impl World {
    pub(super) async fn new() -> Self {
        let f = Repo::new();
        let wall = Arc::new(ManualWall::new(
            "2026-12-15T11:24:00Z".parse().unwrap(),
            jiff::tz::TimeZone::UTC,
        ));
        let governor = Governor::open(
            Limits::proposed(),
            Arc::new(MemoryLedger::default()),
            wall.clone(),
        )
        .await
        .unwrap();
        let (tx, _) = mpsc::channel(1);
        let runtime: Arc<dyn Admit> = Arc::new(GovernedRuntime::new(
            Keeps(Script(tx), f.root.with_file_name("claude-config")),
            governor,
        ));
        let store = Arc::new(Rows::default());
        let host = Self::host(&f, &store, &runtime, &wall);
        Self {
            f,
            store,
            wall,
            host,
            dirs: BTreeMap::new(),
            claims: BTreeMap::new(),
        }
    }

    fn host(
        f: &Repo,
        store: &Arc<Rows>,
        runtime: &Arc<dyn Admit>,
        wall: &Arc<ManualWall>,
    ) -> CoderHost {
        CoderHost::new(
            store.clone(),
            runtime.clone(),
            wall.clone(),
            Config {
                root: f.root.clone(),
                claude_tmp: f.root.with_file_name("claude-tmp"),
                git: GIT.into(),
                mask: |s| Cow::Borrowed(s),
                transport: Transport::new(GIT.into(), [], std::time::Duration::from_secs(10)),
            },
        )
    }

    pub(super) async fn add(&mut self, n: usize, disk: Disk, phase: Phase) -> Option<Receipt> {
        let (source, binding) = other(&self.f, n);
        let (owner, made) = create(&self.f, &source, &binding, !matches!(disk, Disk::Lock)).await;
        let (snapshot, receipt) = match disk {
            Disk::Lock => (None, None),
            Disk::Creating => (Some(Snapshot::Creating(owner)), None),
            Disk::Prepared => {
                let r = made.unwrap();
                (Some(Snapshot::Prepared(r.clone())), Some(r))
            }
        };
        let claim = claim(&binding);
        self.dirs.insert(
            n,
            self.f
                .root
                .join(format!("coder-{}", source.current.session)),
        );
        self.claims.insert(n, claim.clone());
        self.store.rows().insert(
            claim.session().clone(),
            Row {
                kept: Kept {
                    claim,
                    snapshot,
                    phase,
                    commit: false,
                    fix: None,
                    drafted: false,
                    source: Some(source.clone()),
                    run: None,
                    editor: None,
                },
                finished: self.wall.now(),
                needed: false,
                push: Push::None,
                withdrawn: None,
                cleaned: false,
                settled: false,
            },
        );
        receipt
    }

    pub(super) fn edit(&self, n: usize, f: impl FnOnce(&mut Row)) {
        f(self
            .store
            .rows()
            .get_mut(self.claims[&n].session())
            .unwrap());
    }

    pub(super) fn get<T>(&self, n: usize, f: impl FnOnce(&Row) -> T) -> T {
        f(&self.store.rows()[self.claims[&n].session()])
    }

    /// Plants job `n`'s leftovers where its run would have left them.
    fn plant(&self, n: usize) -> crate::planted::Planted {
        let claim = &self.claims[&n];
        let run = Run {
            session: claim.native.clone(),
            cwd: self.dirs[&n].join("tree"),
            tmp: self
                .f
                .root
                .with_file_name("claude-tmp")
                .join(claim.native.as_str()),
        };
        crate::planted::plant(&self.f.root.with_file_name("claude-config"), &run)
    }

    pub(super) fn exists(&self, n: usize) -> bool {
        self.dirs[&n].symlink_metadata().is_ok()
    }

    pub(super) fn store_dir(&self, n: usize) -> PathBuf {
        let store = self.dirs[&n].join("commit");
        fs::create_dir_all(store.join("objects/ab")).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(store.join("objects/ab/cdef"), "object").unwrap();
        store
    }
}

pub(super) const FINISHED: Phase = Phase::Finished { uncertain: false };

#[tokio::test]
async fn restart_classifies_every_crash_point_and_removes_only_what_it_proves() {
    let mut w = World::new().await;
    // Crashes before any Coder ran: before Creating, during the copy, before begin.
    w.add(1, Disk::Lock, Phase::Open { started: false }).await;
    w.add(2, Disk::Creating, Phase::Open { started: false })
        .await;
    w.add(3, Disk::Prepared, Phase::Open { started: false })
        .await;
    // An editor may still run: its leader gone, a member of its group alive.
    let mut procs = super::reconcile::Procs::default();
    let orphaned = procs.orphaned();
    w.add(4, Disk::Prepared, Phase::Open { started: true })
        .await;
    w.add(5, Disk::Prepared, Phase::Finished { uncertain: true })
        .await;
    for n in [4, 5] {
        w.edit(n, |r| r.kept.editor = Some(orphaned));
    }
    // A crash before the commit store was sealed and recorded, still drafting.
    w.add(6, Disk::Prepared, FINISHED).await;
    w.edit(6, |r| r.needed = true);
    let half = w.store_dir(6);
    // A recorded, sealed store whose push is pending.
    w.add(7, Disk::Prepared, FINISHED).await;
    w.edit(7, |r| {
        r.kept.commit = true;
        r.push = Push::Pending;
    });
    let sealed = w.store_dir(7);
    // Retired, but its directory was swapped meanwhile.
    w.add(8, Disk::Prepared, FINISHED).await;
    let aside = w.f.root.join("aside");
    fs::rename(&w.dirs[&8], &aside).unwrap();
    fs::create_dir(&w.dirs[&8]).unwrap();
    fs::set_permissions(&w.dirs[&8], fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(aside.join("lock"), w.dirs[&8].join("lock")).unwrap();
    // A job whose recorded snapshot names another session's checkout.
    w.add(9, Disk::Prepared, FINISHED).await;
    w.add(10, Disk::Prepared, Phase::Open { started: true })
        .await;
    w.edit(10, |r| r.kept.editor = Some(orphaned));
    let foreign = w.get(10, |r| r.kept.snapshot.clone());
    w.edit(9, |r| r.kept.snapshot = foreign);
    // No job at all.
    let unknown = w.f.root.join("coder-ses_01JF00000000000000000000ZZ");
    fs::create_dir(&unknown).unwrap();

    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!(
        found,
        Recovered {
            interrupted: 3,
            settled: 0,
            killed: 0,
            uncertain: 3,
            discarded: 1,
            unknown: 1,
            swept: Swept {
                removed: 3,
                kept: 5,
                changed: 2,
                ..Swept::default()
            },
        }
    );
    for n in 1..=3 {
        assert!(!w.exists(n), "{n}");
        assert!(w.get(n, |r| r.cleaned), "{n}");
    }
    for n in 4..=10 {
        assert!(w.exists(n), "{n}");
        assert!(!w.get(n, |r| r.cleaned), "{n}");
    }
    assert!(!half.exists());
    assert!(sealed.join("objects/ab/cdef").exists());
    assert!(aside.join("tree/plain").exists() && unknown.exists());
    assert_eq!(w.get(8, |r| r.kept.phase), Phase::Cleanup);
    // An editor that may still run blocks every new job, and recovery runs once.
    let key = w.claims[&4].key.clone();
    assert_eq!(wait(w.host.offer(key)).await, Err(Error2::Busy));
    assert_eq!(wait(w.host.recover()).await, Err(Error2::Busy));
}

#[tokio::test]
async fn offers_wait_for_recovery_to_decide() {
    let mut w = World::new().await;
    w.add(1, Disk::Prepared, FINISHED).await;
    *w.store.hold.lock().unwrap() = true;
    let host = w.host.clone();
    let recovering = tokio::spawn(async move { host.recover().await });
    wait(w.store.held.notified()).await;
    let key = w.claims[&1].key.clone();
    assert_eq!(wait(w.host.offer(key.clone())).await, Err(Error2::Busy));
    w.store.release.notify_one();
    assert_eq!(wait(recovering).await.unwrap().unwrap().swept.removed, 1);
}

#[tokio::test]
async fn a_needed_checkout_is_kept_fourteen_days_and_then_withdrawn() {
    let mut w = World::new().await;
    w.add(1, Disk::Prepared, FINISHED).await;
    w.edit(1, |r| {
        r.kept.commit = true;
        r.push = Push::Pending;
    });
    w.add(2, Disk::Prepared, FINISHED).await;
    w.edit(2, |r| {
        r.kept.commit = true;
        r.push = Push::Sent;
    });
    w.add(3, Disk::Prepared, FINISHED).await;
    w.edit(3, |r| r.needed = true);

    // A Sent push doesn't need its checkout.
    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!((found.swept.removed, found.swept.kept), (1, 2));
    assert!(!w.exists(2) && w.exists(1) && w.exists(3));

    // Everything settled before the limit: gone at the next sweep, nothing withdrawn.
    w.edit(3, |r| r.needed = false);
    assert_eq!(wait(w.host.sweep()).await.removed, 1);
    assert!(!w.exists(3) && w.get(3, |r| r.withdrawn.is_none()));

    w.wall
        .advance(jiff::SignedDuration::from_hours(14 * 24 - 1));
    let early = wait(w.host.sweep()).await;
    assert_eq!((early.removed, early.kept), (0, 1));
    assert!(w.exists(1) && w.get(1, |r| r.push) == Push::Pending);

    // The hourly sweep, on the paused clock, retires it at 14 days.
    w.wall.advance(jiff::SignedDuration::from_hours(1));
    wait(async {
        while !w.get(1, |r| r.cleaned) {
            w.store.cleaned.notified().await;
        }
    })
    .await;
    assert!(!w.exists(1));
    assert_eq!(
        w.get(1, |r| (r.push, r.withdrawn)),
        (Push::Withdrawn, Some("Checkout gone"))
    );
    wait(w.host.shutdown()).await.unwrap();
}

#[tokio::test]
async fn a_crash_during_removal_or_a_lost_reply_is_finished_by_the_next_sweep() {
    let mut w = World::new().await;
    // Retired, then a crash after one bounded step.
    let one = w.add(1, Disk::Prepared, Phase::Cleanup).await.unwrap();
    for i in 0..2000 {
        fs::write(w.dirs[&1].join(format!("tree/{i}")), "").unwrap();
    }
    let step = Step {
        unlinks: 100,
        time: Duration::from_secs(60),
    };
    assert_eq!(
        super::cleanup::settled(|| one.remove(&w.f.root, step)),
        Ok(Progress::More)
    );
    // Retired, removed, then a crash before cleaned committed.
    let two = w.add(2, Disk::Prepared, Phase::Cleanup).await.unwrap();
    while super::cleanup::settled(|| two.remove(&w.f.root, Step::DEFAULT)).unwrap()
        == Progress::More
    {}
    // The first cleaned reply is lost.
    *w.store.lose.lock().unwrap() = 1;

    let found = wait(w.host.recover()).await.unwrap();
    assert!(found.swept.failed);
    assert!(!w.exists(1) && !w.exists(2));
    let again = wait(w.host.sweep()).await;
    assert!(!again.failed);
    assert!(w.get(1, |r| r.cleaned) && w.get(2, |r| r.cleaned));
    assert_eq!(found.swept.removed + again.removed, 2);
}

#[tokio::test]
async fn shutdown_stops_a_sweep_and_never_removes_a_live_lease() {
    let mut w = World::new().await;
    let receipt = w.add(1, Disk::Prepared, FINISHED).await.unwrap();
    let lease = receipt
        .acquire(
            &w.f.root,
            &other(&w.f, 1).0,
            &other(&w.f, 1).1,
            armageddon_agents::mcp::RunRef(format!("{}/run", w.claims[&1].session())),
        )
        .unwrap();
    let found = wait(w.host.recover()).await.unwrap();
    assert_eq!(found.swept.busy, 1);
    assert!(w.exists(1));
    drop(lease);
    // Finished after the restart, nothing needs it, and it comes first.
    w.add(0, Disk::Prepared, FINISHED).await;
    wait(w.host.shutdown()).await.unwrap();
    let stopped = wait(w.host.sweep()).await;
    assert!(stopped.stopped && stopped.removed == 0);
    assert!(w.exists(1) && w.exists(0));
    // Nothing is retired once closing.
    assert_eq!(w.get(0, |r| r.kept.phase), FINISHED);
}

#[tokio::test]
async fn claude_codes_copy_goes_before_the_checkout_and_a_changed_one_holds_both() {
    let mut w = World::new().await;
    w.add(1, Disk::Prepared, Phase::Cleanup).await;
    w.add(2, Disk::Prepared, Phase::Finished { uncertain: true })
        .await;
    w.add(3, Disk::Prepared, Phase::Cleanup).await;
    // Nothing left with Claude Code: done all the same.
    w.add(4, Disk::Prepared, Phase::Cleanup).await;
    w.add(5, Disk::Prepared, FINISHED).await;
    let one = w.plant(1);
    let two = w.plant(2);
    let three = w.plant(3);
    let five = w.plant(5);
    // Job 3's slug folder is a link: nothing goes through it.
    let parked = w.f.root.with_file_name("parked");
    fs::rename(&three.folder, &parked).unwrap();
    std::os::unix::fs::symlink(&parked, &three.folder).unwrap();

    // A plain sweep: recovery would settle job 2, which has no editor.
    let found = wait(w.host.sweep()).await;
    assert!(one.left().is_empty() && !w.exists(1) && w.get(1, |r| r.cleaned));
    assert_eq!(two.left().len(), 5, "an uncertain run keeps its copy");
    assert!(w.exists(2) && !w.get(2, |r| r.cleaned));
    assert!(
        w.exists(3) && !w.get(3, |r| r.cleaned),
        "the checkout waits for it"
    );
    assert!(
        parked
            .join(format!("{}.jsonl", three.run.session))
            .is_file()
    );
    assert!(!w.exists(4) && w.get(4, |r| r.cleaned));
    assert!(five.left().is_empty() && !w.exists(5) && w.get(5, |r| r.cleaned));
    assert_eq!(found.changed, 1);

    fs::remove_file(&three.folder).unwrap();
    fs::rename(&parked, &three.folder).unwrap();
    let again = wait(w.host.sweep()).await;
    assert_eq!(again.removed, 1);
    assert!(three.left().is_empty() && !w.exists(3) && w.get(3, |r| r.cleaned));
    wait(w.host.shutdown()).await.unwrap();
}
