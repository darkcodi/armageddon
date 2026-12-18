//! One transactional writer double and the same channel-only script as the driver.
#![allow(clippy::panic)]
use super::{
    super::{Receipt as Object, story},
    GIT, Repo,
    driver::{Peer, Script, wait},
};
use armageddon_agents::{
    Role, SessionId,
    fake::ManualWall,
    git::coder::{Error as TreeError, Receipt, push::Transport},
    governor::{
        Admit, Charge, Entry, GovernedRuntime, Governor, Ledger, LedgerError, Limits, MemoryLedger,
        Micros, Reservation, RunId,
    },
    host::{HostSessionId, StoreError, coder::*},
    playbook::coder::{plan::Coverage, result::Assessment},
    runtime::{AgentRuntime, BoxFuture, Command as Control},
};
use serde_json::json;
use std::{
    borrow::Cow,
    fs,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::{Notify, mpsc, watch};

fn object(r: Object) -> Read {
    Read {
        bridge: r.bridge,
        registration: r.registration,
        submitted_at: r.sent,
        received_at: r.received,
        call: r.call,
        outcome: r.outcome,
    }
}

fn job(repo: &Repo) -> Job {
    let mut s = story();
    let head = &repo.source.current.verified_head;
    s.change.edit(|v| v["fields"]["head_sha"] = json!(head));
    s.pipeline.edit(|v| v["fields"]["sha"] = json!(head));
    let binding = repo.binding().clone();
    let key = Key {
        bridge: s.bridge,
        registration: s.registration,
        pipeline: binding.candidate.pipeline.clone(),
        change: binding.candidate.change.clone(),
        generation: 7,
    };
    Job {
        claim: Claim {
            key,
            native: SessionId::random(),
            binding,
        },
        source: repo.source.clone(),
        evidence: Evidence {
            enabled: s.enabled,
            system: s.system,
            project: s.project,
            scope: s.scope,
            account: s.account.unwrap(),
            watched_since: s.since,
            registration: s.registration,
            trigger_registration: s.registration,
            trigger: s.row,
            change: object(s.change),
            pipeline: object(s.pipeline),
        },
    }
}

/// A claim's key and the reads its evidence was selected from read back whole.
#[test]
fn a_key_and_its_reads_read_back_whole() {
    let s = story();
    let selected = s.select().unwrap();
    let key = Key {
        bridge: s.bridge.clone(),
        registration: s.registration,
        pipeline: selected.pipeline,
        change: selected.change,
        generation: u64::MAX,
    };
    let bytes = serde_json::to_string(&key).unwrap();
    let back: Key = serde_json::from_str(&bytes).unwrap();
    assert!(back == key);
    assert_eq!(serde_json::to_string(&back).unwrap(), bytes);
    for r in [object(s.change), object(s.pipeline)] {
        let bytes = serde_json::to_string(&r).unwrap();
        let back: Read = serde_json::from_str(&bytes).unwrap();
        assert!(back == r);
        assert_eq!(serde_json::to_string(&back).unwrap(), bytes);
    }
}

#[derive(Default)]
struct Gate {
    entered: Notify,
    release: Notify,
}
impl Gate {
    async fn hold(&self) {
        self.entered.notify_one();
        self.release.notified().await;
    }
    async fn held(&self) {
        wait(self.entered.notified()).await;
    }
    fn open(&self) {
        self.release.notify_one();
    }
}

#[derive(Default)]
struct Book {
    ledger: MemoryLedger,
    hold: bool,
    gate: Gate,
}
impl Ledger for Book {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>> {
        self.ledger.reserve(r)
    }
    fn charge(&self, id: RunId, charge: Charge) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            if self.hold {
                self.gate.hold().await;
            }
            self.ledger.charge(id, charge).await
        })
    }
    fn since(&self, from: jiff::Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>> {
        self.ledger.since(from)
    }
    fn session_total(&self, s: String) -> BoxFuture<'_, Result<Option<Micros>, LedgerError>> {
        self.ledger.session_total(s)
    }
}

#[derive(Default)]
pub(super) struct Record {
    claims: usize,
    owner: Option<Claim>,
    creating: bool,
    prepared: Option<Receipt>,
    run: Option<RunId>,
    cancelled: bool,
    stale: bool,
    pub(super) terminal: Option<Outcome>,
    pub(super) editor: Option<Editor>,
    /// What finish recorded with an Unverified outcome.
    pub(super) fix: Option<Fix>,
    /// Every draft that reached the writer, and the one answer it gave.
    pub(super) drafts: Vec<Draft>,
    pub(super) proposed: Option<Proposed>,
    /// Each why the writer was given for a job with no push: at finish, then at refuse_draft.
    pub(super) unproposed: Vec<String>,
}
pub(super) struct Store {
    pub(super) current: Mutex<Job>,
    row: Mutex<Record>,
    fault: &'static str,
    gate: Gate,
    book: Arc<Book>,
    cancelled: Notify,
    finished: Notify,
    seen: watch::Sender<Vec<&'static str>>,
}

impl Store {
    pub(super) fn row(&self) -> MutexGuard<'_, Record> {
        self.row.lock().unwrap()
    }
    async fn hold(&self, stage: &str) {
        if self.fault == stage {
            self.gate.hold().await;
        }
    }
    /// After the write committed, just before its reply.
    fn reply<T>(&self, stage: &'static str, answer: T) -> Result<T, StoreError> {
        self.seen.send_modify(|v| v.push(stage));
        if self.fault == stage {
            Err(StoreError::Failed("lost reply".into()))
        } else {
            Ok(answer)
        }
    }
}

impl CoderStore for Store {
    fn existing(&self, key: Key) -> Write<'_, Option<Claim>> {
        Box::pin(async move {
            self.hold("lookup").await;
            Ok(self.row().owner.clone().filter(|c| c.key == key))
        })
    }
    fn claim(&self, key: Key, native: SessionId) -> Write<'_, Claimed> {
        Box::pin(async move {
            let job = {
                let mut r = self.row();
                r.claims += 1;
                let mut job = self.current.lock().unwrap();
                if key != job.claim.key {
                    return Ok(Claimed::Refused);
                }
                if self.fault == "swapped" {
                    let mut other = job.claim.clone();
                    other.key.generation += 1;
                    return Ok(Claimed::Existing(Box::new(other)));
                }
                if let Some(c) = &r.owner {
                    return Ok(Claimed::Existing(Box::new(c.clone())));
                }
                job.claim.native = if self.fault == "native" {
                    SessionId::random()
                } else {
                    native
                };
                r.owner = Some(job.claim.clone());
                job.clone()
            };
            self.hold("claim").await;
            self.reply("lost claim", Claimed::New(Box::new(job)))
        })
    }
    fn checkpoint(&self, c: Claim, s: Snapshot) -> Write<'_, bool> {
        Box::pin(async move {
            if matches!(s, Snapshot::Creating(_)) {
                self.hold("creating").await;
            }
            let mut r = self.row();
            assert!(r.owner.as_ref() == Some(&c) && r.prepared.is_none());
            match s {
                Snapshot::Creating(owner) => {
                    assert!(!r.creating);
                    assert_eq!(owner.session(), c.session());
                    if self.fault == "refuse creating" {
                        return Ok(false);
                    }
                    r.creating = true;
                    self.reply("lost creating", true)
                }
                Snapshot::Prepared(receipt) => {
                    assert!(r.creating);
                    r.prepared = Some(receipt);
                    self.reply("lost prepared", true)
                }
            }
        })
    }
    fn fresh(&self, c: Claim) -> Write<'_, Option<Job>> {
        Box::pin(async move {
            let r = self.row();
            assert!(r.owner.as_ref() == Some(&c) && r.prepared.is_some());
            Ok((!r.cancelled && !r.stale).then(|| self.current.lock().unwrap().clone()))
        })
    }
    fn begin(&self, c: Claim, run: RunId) -> Write<'_, Option<Reservation>> {
        Box::pin(async move {
            let mut reservation = {
                let mut r = self.row();
                assert!(r.owner.as_ref() == Some(&c) && r.prepared.is_some());
                assert!(!r.cancelled && r.run.replace(run.clone()).is_none());
                let entry = self
                    .book
                    .ledger
                    .entries()
                    .into_iter()
                    .find(|e| e.reservation.id == run)
                    .unwrap();
                assert!(entry.charge.is_none());
                entry.reservation
            };
            self.hold("begin").await;
            match self.fault {
                "reviewer" => reservation.role = Role::Reviewer,
                "interactive" => reservation.session = Some(SessionId::random().to_string()),
                "budget" => reservation.most = None,
                "other run" => reservation.id = RunId::random(),
                _ => {}
            }
            self.reply("lost begin", Some(reservation))
        })
    }
    fn cancel(&self, c: Claim) -> Write<'_, ()> {
        Box::pin(async move {
            let mut r = self.row();
            assert!(r.owner.as_ref() == Some(&c));
            r.cancelled = true;
            self.cancelled.notify_one();
            self.reply("lost cancel", ())
        })
    }
    fn finish(&self, f: Finish) -> Write<'_, ()> {
        Box::pin(async move {
            self.hold("finish").await;
            let mut r = self.row();
            assert!(r.owner.as_ref() == Some(&f.claim));
            assert_eq!(f.run, r.run);
            let (outcome, fix) = f.decided(!r.stale, r.cancelled);
            r.unproposed.extend(unproposed(&outcome, fix.as_ref()));
            r.fix = fix;
            if matches!(outcome, Outcome::Unverified(_)) {
                let id = r.run.as_ref().unwrap();
                assert!(
                    self.book
                        .ledger
                        .entries()
                        .iter()
                        .any(|e| &e.reservation.id == id && e.charge.is_some())
                );
            }
            assert!(r.terminal.replace(outcome).is_none());
            self.finished.notify_one();
            self.reply("lost finish", ())
        })
    }
    /// The job once it has finished certain, as the sweep reads it.
    fn kept(&self, after: Option<HostSessionId>, _: usize) -> Write<'_, Vec<Kept>> {
        Box::pin(async move {
            let r = self.row();
            let (Some(claim), Some(terminal)) = (&r.owner, &r.terminal) else {
                return Ok(vec![]);
            };
            if after.is_some_and(|a| &a >= claim.session())
                || matches!(terminal, Outcome::UncertainExit | Outcome::Unsettled)
            {
                return Ok(vec![]);
            }
            Ok(vec![Kept {
                claim: claim.clone(),
                snapshot: r.prepared.clone().map(Snapshot::Prepared),
                phase: Phase::Finished { uncertain: false },
                commit: false,
                fix: r.fix.clone().map(Box::new),
                drafted: r.proposed.is_some(),
                source: Some(self.current.lock().unwrap().source.clone()),
                run: r.run.clone(),
                editor: r.editor,
            }])
        })
    }
    fn interrupt(&self, _: Claim) -> Write<'_, bool> {
        panic!("no restart here")
    }
    /// Every checkout is still needed here.
    fn retire(&self, _: Claim, _: jiff::Timestamp, _: std::time::Duration) -> Write<'_, bool> {
        Box::pin(async { Ok(false) })
    }
    fn cleaned(&self, _: Claim) -> Write<'_, ()> {
        panic!("no restart here")
    }
    fn spawned(&self, c: Claim, run: RunId, editor: Editor) -> Write<'_, bool> {
        Box::pin(async move {
            let mut r = self.row();
            assert!(r.owner.as_ref() == Some(&c) && r.run.as_ref() == Some(&run));
            // The leader as it is now: the script's own process, or the gate's stub.
            assert_eq!(editor, Editor::observe(editor.pid).unwrap());
            if self.fault == "refuse spawned" {
                return Ok(false);
            }
            assert!(r.editor.replace(editor).is_none());
            drop(r);
            self.reply("lost spawned", true)
        })
    }
    fn settle(&self, _: Claim, _: Option<RunId>) -> Write<'_, bool> {
        panic!("no restart here")
    }
    /// Once per job: the first answer is kept and given again. A lost reply
    /// ("lost draft") has committed all the same.
    fn propose_push(&self, c: Claim, draft: Draft) -> Write<'_, Proposed> {
        Box::pin(async move {
            let mut r = self.row();
            if r.owner.as_ref() != Some(&c)
                || !matches!(r.terminal, Some(Outcome::Unverified(_)))
                || !matches!(r.fix, Some(Fix::Ready(_)))
            {
                return Ok(Proposed::Gone);
            }
            if let Some(answer) = r.proposed.clone() {
                return Ok(answer);
            }
            let answer = match self.fault {
                "refuse draft" => {
                    Proposed::Refused("Local fixes are no longer enabled here.".into())
                }
                _ => Proposed::Card(format!("prop_{:026}", r.drafts.len() + 1).parse().unwrap()),
            };
            r.drafts.push(draft);
            r.proposed = Some(answer.clone());
            drop(r);
            self.reply("lost draft", answer)
        })
    }
    fn refuse_draft(&self, c: Claim, why: String) -> Write<'_, Proposed> {
        Box::pin(async move {
            let mut r = self.row();
            if r.owner.as_ref() != Some(&c)
                || !matches!(r.terminal, Some(Outcome::Unverified(_)))
                || !matches!(r.fix, Some(Fix::Ready(_)))
            {
                return Ok(Proposed::Gone);
            }
            if let Some(answer) = r.proposed.clone() {
                return Ok(answer);
            }
            let answer = Proposed::Refused(why.clone());
            r.unproposed.push(why);
            r.proposed = Some(answer.clone());
            Ok(answer)
        })
    }
}

pub(super) struct World {
    pub(super) repo: Repo,
    pub(super) store: Arc<Store>,
    governor: Governor,
    pub(super) runtime: Arc<dyn Admit>,
    pub(super) wall: Arc<ManualWall>,
    pub(super) host: CoderHost,
    peers: mpsc::Receiver<Peer>,
}
fn answer(nonce: &str, change: &str) -> String {
    json!({"task":nonce,"change":change,"summary":"A local edit.",
        "checks":[{"kind":"tests","outcome":"passed"}]})
    .to_string()
}
fn label(o: &Outcome) -> &'static str {
    match o {
        Outcome::Unverified(_) => "unverified",
        Outcome::Failed => "failed",
        Outcome::Unavailable => "unavailable",
        Outcome::Stale => "stale",
        Outcome::Stopped => "stopped",
        Outcome::Unsettled => "unsettled",
        Outcome::UncertainExit => "uncertain exit",
    }
}
pub(super) fn config(repo: &Repo) -> Config {
    Config {
        root: repo.root.clone(),
        claude_tmp: repo.root.with_file_name("claude-tmp"),
        git: GIT.into(),
        mask: |s| Cow::Borrowed(s),
        transport: Transport::new(
            GIT.into(),
            [
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("HOME".into(), home(repo).into_os_string()),
            ],
            std::time::Duration::from_secs(10),
        ),
    }
}
/// The person's own HOME for git: no global config until a test writes one.
pub(super) fn home(repo: &Repo) -> std::path::PathBuf {
    repo.root.with_file_name("home")
}
impl World {
    pub(super) async fn new(fault: &'static str) -> Self {
        Self::with(fault, |tx, _| Script(tx)).await
    }
    /// The same host and writer double over another runtime.
    pub(super) async fn with<R: AgentRuntime + 'static>(
        fault: &'static str,
        runtime: impl FnOnce(mpsc::Sender<Peer>, &Repo) -> R,
    ) -> Self {
        Self::over(Repo::new(), fault, runtime).await
    }
    /// The same over another repository.
    pub(super) async fn over<R: AgentRuntime + 'static>(
        repo: Repo,
        fault: &'static str,
        runtime: impl FnOnce(mpsc::Sender<Peer>, &Repo) -> R,
    ) -> Self {
        let book = Arc::new(Book {
            hold: fault == "charge",
            ..Book::default()
        });
        let wall = Arc::new(ManualWall::new(
            "2026-12-15T11:24:00Z".parse().unwrap(),
            jiff::tz::TimeZone::UTC,
        ));
        let governor = Governor::open(Limits::proposed(), book.clone(), wall.clone())
            .await
            .unwrap();
        let (tx, peers) = mpsc::channel(2);
        let runtime = Arc::new(GovernedRuntime::new(runtime(tx, &repo), governor.clone()));
        let store = Arc::new(Store {
            current: Mutex::new(job(&repo)),
            row: Mutex::default(),
            fault,
            gate: Gate::default(),
            book,
            cancelled: Notify::new(),
            finished: Notify::new(),
            seen: watch::channel(vec![]).0,
        });
        let host = CoderHost::new(store.clone(), runtime.clone(), wall.clone(), config(&repo));
        Self {
            repo,
            store,
            governor,
            runtime,
            wall,
            host,
            peers,
        }
    }
    fn key(&self) -> Key {
        self.store.current.lock().unwrap().claim.key.clone()
    }
    fn session(&self) -> HostSessionId {
        self.repo.binding().setup.session.clone()
    }
    pub(super) async fn offer(&self) {
        assert_eq!(wait(self.host.offer(self.key())).await, Ok(self.session()));
    }
    fn submit(&self) -> tokio::task::JoinHandle<Result<HostSessionId, Error>> {
        let host = self.host.clone();
        let key = self.key();
        tokio::spawn(async move { host.offer(key).await })
    }
    fn stop(&self) -> tokio::task::JoinHandle<Result<(), Error>> {
        let host = self.host.clone();
        let id = self.session();
        tokio::spawn(async move { host.stop(&id).await })
    }
    pub(super) async fn finished(&self) {
        wait(self.store.finished.notified()).await;
    }
    fn ledger(&self) -> &MemoryLedger {
        &self.store.book.ledger
    }
    fn locked(&self) {
        assert_eq!(
            self.store
                .row()
                .prepared
                .as_ref()
                .unwrap()
                .recover(&self.repo.root, &self.repo.source, self.repo.binding())
                .err(),
            Some(TreeError::Busy)
        );
        assert_eq!(self.governor.status().total.running, 1);
        assert!(self.ledger().entries()[0].charge.is_none());
    }
    pub(super) async fn peer(&mut self) -> (Peer, String) {
        let mut p = wait(self.peers.recv()).await.unwrap();
        {
            let r = self.store.row();
            assert!(r.run.is_some());
            assert_eq!(p.spec.ticket().session, r.owner.as_ref().unwrap().native);
        }
        let Some(Control::Send(input, ack)) = wait(p.commands.recv()).await else {
            panic!("missing prompt")
        };
        ack.send(Ok(())).unwrap();
        // The editor execs only after the writer holds its identity.
        let gate = p.spec.take_gate().unwrap();
        assert!(
            wait(tokio::task::spawn_blocking(move || gate.opened()))
                .await
                .unwrap()
        );
        assert!(self.store.row().editor.is_some());
        let nonce = input
            .lines()
            .find_map(|l| l.strip_prefix("<<<DATA ")?.strip_suffix(">>>"))
            .unwrap();
        (p, answer(nonce, "changed"))
    }
    pub(super) async fn report(&mut self, bytes: &[u8]) {
        let (mut p, answer) = self.peer().await;
        fs::write(p.spec.cwd().join("plain"), bytes).unwrap();
        p.report(&answer).await;
        p.leader();
        p.spec.writers_gone();
    }
    fn edit(&self, f: impl FnOnce(&mut Job)) {
        f(&mut self.store.current.lock().unwrap());
    }
    fn other(&self) -> Key {
        let mut key = self.key();
        key.generation += 1;
        key
    }
    async fn reached(&self, stage: &'static str) {
        let mut seen = self.store.seen.subscribe();
        wait(seen.wait_for(|v| v.contains(&stage))).await.unwrap();
    }
    pub(super) fn outcome(&self) -> &'static str {
        self.store.row().terminal.as_ref().map_or("open", label)
    }
    /// The unrecorded or unsettled job holds every later start.
    pub(super) async fn uncertain(&mut self) {
        assert_eq!(wait(self.host.offer(self.other())).await, Err(Error::Busy));
        assert_eq!(wait(self.host.offer(self.key())).await, Ok(self.session()));
        assert_eq!(wait(self.host.shutdown()).await, Err(Error::Uncertain));
        assert_eq!(self.store.row().claims, 1);
        assert!(self.peers.try_recv().is_err());
    }
    pub(super) fn kept(&self, bytes: &[u8]) {
        let dir = self.repo.dir().join("tree");
        assert_eq!(fs::read(dir.join("plain")).unwrap(), bytes);
    }
    pub(super) async fn replay(&mut self) {
        let host = CoderHost::new(
            self.store.clone(),
            self.runtime.clone(),
            self.wall.clone(),
            config(&self.repo),
        );
        assert_eq!(wait(host.offer(self.key())).await, Ok(self.session()));
        wait(host.shutdown()).await.unwrap();
        assert!(self.peers.try_recv().is_err());
    }
    pub(super) async fn released(&self) {
        wait(async {
            while self.governor.status().total.running != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }
}

#[tokio::test]
async fn duplicate_offers_and_lost_waiters_share_one_local_run() {
    let mut w = World::new("claim").await;
    let first = w.submit();
    w.store.gate.held().await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    let duplicate = w.submit();
    w.store.gate.open();
    assert_eq!(wait(duplicate).await.unwrap(), Ok(w.session()));
    w.offer().await;
    w.report(b"local").await;
    w.finished().await;
    assert_eq!(w.store.row().claims, 1);
    let Some(Outcome::Unverified(review)) = w.store.row().terminal.take() else {
        panic!("missing local observations")
    };
    assert_eq!(review.assessment(), Assessment::Edits);
    assert_eq!(
        review.claim().unwrap().coverage,
        Coverage::PartialUnverified
    );
    assert_eq!(w.ledger().entries()[0].charge.unwrap().usd, 15000);
    assert_eq!(w.governor.status().total.running, 0);
    w.replay().await;
    assert_eq!(w.ledger().entries().len(), 1);
}

#[tokio::test]
async fn a_saturated_lookup_never_creates_or_starts_a_second_job() {
    let mut w = World::new("lookup").await;
    w.offer().await;
    let (mut p, answer) = w.peer().await;
    w.offer().await;
    let host = w.host.clone();
    let other = w.other();
    let waiting = tokio::spawn(async move { host.offer(other).await });
    w.store.gate.held().await;
    p.report(&answer).await;
    p.leader();
    p.spec.writers_gone();
    w.finished().await;
    w.released().await;
    // Capacity has returned, yet the waiting lookup still only looks.
    w.store.gate.open();
    assert_eq!(wait(waiting).await.unwrap(), Err(Error::Busy));
    assert_eq!(w.store.row().claims, 1);
    assert_eq!(w.outcome(), "unverified");
    assert_eq!(w.ledger().entries().len(), 1);
    assert!(w.peers.try_recv().is_err());
}

#[tokio::test]
async fn stop_while_the_charge_is_held_keeps_ownership_until_settled() {
    let mut w = World::new("charge").await;
    w.offer().await;
    w.report(b"held").await;
    w.store.book.gate.held().await;
    w.locked();
    let stop = w.stop();
    wait(w.store.cancelled.notified()).await;
    w.locked();
    assert!(!stop.is_finished());
    w.store.book.gate.open();
    assert_eq!(wait(stop).await.unwrap(), Ok(()));
    assert_eq!(w.outcome(), "stopped");
    assert_eq!(w.ledger().entries()[0].charge.unwrap().usd, 15000);
    w.released().await;
    w.kept(b"held");
    w.replay().await;
}

#[tokio::test]
async fn lost_writer_replies_never_start_again_and_release_unstarted_charges() {
    for fault in [
        "lost claim",
        "lost creating",
        "lost prepared",
        "lost begin",
        "lost finish",
    ] {
        let mut w = World::new(fault).await;
        let first = wait(w.host.offer(w.key())).await;
        assert_eq!(first.is_ok(), fault != "lost claim", "{fault}");
        if fault == "lost finish" {
            w.report(b"finished").await;
            w.finished().await;
            assert_eq!(w.outcome(), "unverified");
            w.kept(b"finished");
        } else {
            w.reached(fault).await;
            assert_eq!(w.outcome(), "open", "{fault}");
        }
        w.uncertain().await;
        w.released().await;
        {
            let r = w.store.row();
            assert_eq!(r.creating, fault != "lost claim", "{fault}");
            assert_eq!(
                r.run.is_some(),
                matches!(fault, "lost begin" | "lost finish")
            );
        }
        let charges: Vec<_> = w
            .ledger()
            .entries()
            .iter()
            .map(|e| e.charge.map(|c| c.usd))
            .collect();
        match fault {
            "lost begin" => assert_eq!(charges, [Some(0)]),
            "lost finish" => assert_eq!(charges, [Some(15000)]),
            _ => assert!(charges.is_empty(), "{fault}"),
        }
    }
}

#[tokio::test]
async fn drift_before_or_during_the_run_is_stale() {
    for stage in ["claim", "begin", "turn"] {
        for drift in ["account", "settings", "head", "pipeline", "cancelled"] {
            let mut w = World::new(if stage == "turn" { "" } else { stage }).await;
            let mut turn = None;
            let offer = w.submit();
            if stage == "turn" {
                turn = Some(w.peer().await);
            } else {
                w.store.gate.held().await;
            }
            let parent = w.repo.parent.clone();
            w.edit(|j| match drift {
                "account" => j.evidence.account.display_name = Some("Someone Else".into()),
                "settings" => j.claim.binding.setup.settings_revision += 1,
                "head" => j.source.current.verified_head = parent.parse().unwrap(),
                "pipeline" => j.evidence.pipeline.registration[0] ^= 1,
                _ => {}
            });
            if drift == "cancelled" {
                w.store.row().stale = true;
            }
            w.store.gate.open();
            if let Some((mut p, answer)) = turn {
                p.report(&answer).await;
                p.leader();
                p.spec.writers_gone();
            }
            assert_eq!(wait(offer).await.unwrap(), Ok(w.session()), "{drift}");
            w.finished().await;
            assert_eq!(w.outcome(), "stale", "{stage} {drift}");
            w.released().await;
            assert!(w.peers.try_recv().is_err());
            assert_eq!(w.store.row().run.is_some(), stage != "claim");
            // Admitted but never started: closed at $0. The host stays usable.
            let charges: Vec<_> = w
                .ledger()
                .entries()
                .iter()
                .map(|e| e.charge.unwrap().usd)
                .collect();
            let charged = if stage == "turn" { 15000 } else { 0 };
            assert_eq!(charges, [charged], "{stage} {drift}");
            assert_eq!(wait(w.host.shutdown()).await, Ok(()));
        }
    }
}

#[tokio::test]
async fn a_claim_for_another_job_or_session_is_never_adopted() {
    for fault in ["swapped", "native"] {
        let mut w = World::new(fault).await;
        assert_eq!(wait(w.host.offer(w.key())).await, Err(Error::Refused));
        assert!(!w.store.row().creating);
        if fault == "native" {
            w.uncertain().await;
        } else {
            assert_eq!(wait(w.host.shutdown()).await, Ok(()));
        }
        assert!(w.ledger().entries().is_empty());
        assert!(!w.repo.dir().exists());
    }
}

#[tokio::test]
async fn a_failure_that_no_longer_selects_closes_its_claim_as_stale() {
    let mut w = World::new("").await;
    w.edit(|j| j.evidence.account.id = "U0OTHER".parse().unwrap());
    assert_eq!(wait(w.host.offer(w.key())).await, Err(Error::Refused));
    w.finished().await;
    assert_eq!(w.outcome(), "stale");
    assert!(!w.store.row().creating);
    assert!(w.ledger().entries().is_empty());
    assert!(!w.repo.dir().exists());
    assert_eq!(wait(w.host.shutdown()).await, Ok(()));
    assert!(w.peers.try_recv().is_err());
}

#[tokio::test]
async fn only_the_reserved_coder_run_can_begin() {
    for fault in ["reviewer", "interactive", "budget", "other run"] {
        let mut w = World::new(fault).await;
        w.offer().await;
        w.reached("lost begin").await;
        w.uncertain().await;
        w.released().await;
        assert_eq!(w.outcome(), "open", "{fault}");
        assert_eq!(w.ledger().entries()[0].charge.unwrap().usd, 0, "{fault}");
    }
}

#[tokio::test]
async fn stop_during_preparation_or_shutdown_during_the_turn_reports_nothing() {
    let mut w = World::new("creating").await;
    w.offer().await;
    w.store.gate.held().await;
    let stop = w.stop();
    wait(w.store.cancelled.notified()).await;
    w.store.gate.open();
    assert_eq!(wait(stop).await.unwrap(), Ok(()));
    assert_eq!(w.outcome(), "stopped");
    {
        let r = w.store.row();
        assert!(r.creating && r.prepared.is_none() && r.run.is_none());
    }
    assert!(w.ledger().entries().is_empty());
    assert!(w.peers.try_recv().is_err());

    let mut w = World::new("").await;
    w.offer().await;
    let (mut p, _) = w.peer().await;
    fs::write(p.spec.cwd().join("plain"), "partial").unwrap();
    let host = w.host.clone();
    let shutdown = tokio::spawn(async move { host.shutdown().await });
    p.stopped().await;
    w.locked();
    p.leader();
    p.spec.writers_gone();
    assert_eq!(wait(shutdown).await.unwrap(), Ok(()));
    assert_eq!(w.outcome(), "stopped");
    assert!(w.store.row().cancelled);
    assert!(w.ledger().entries()[0].charge.is_some());
    w.kept(b"partial");
    assert_eq!(wait(w.host.offer(w.key())).await, Err(Error::Closed));
}

#[tokio::test]
async fn an_unproven_exit_or_unsettled_charge_keeps_files_and_blocks_new_starts() {
    let mut w = World::new("").await;
    w.offer().await;
    let (mut p, answer) = w.peer().await;
    fs::write(p.spec.cwd().join("plain"), "unproven").unwrap();
    p.report(&answer).await;
    p.leader();
    // The backend never confirms that the last writer has gone.
    drop(p);
    w.finished().await;
    assert_eq!(w.outcome(), "uncertain exit");
    w.locked();
    w.uncertain().await;
    w.locked();
    w.kept(b"unproven");

    // Stop cannot turn an unproven exit into a definite one.
    let mut w = World::new("").await;
    w.offer().await;
    let (mut p, _) = w.peer().await;
    let stop = w.stop();
    p.stopped().await;
    drop(p);
    assert_eq!(wait(stop).await.unwrap(), Err(Error::Uncertain));
    assert_eq!(w.outcome(), "uncertain exit");
    assert!(w.store.row().cancelled);
    w.locked();
    w.uncertain().await;

    let mut w = World::new("").await;
    w.store.book.ledger.fail_charge(true);
    w.offer().await;
    w.report(b"unsettled").await;
    w.finished().await;
    assert_eq!(w.outcome(), "unsettled");
    assert!(w.ledger().entries()[0].charge.is_none());
    w.uncertain().await;
    w.kept(b"unsettled");
}

#[tokio::test]
async fn stale_or_cancelled_settlement_never_reports() {
    for late in ["stale", "cancelled"] {
        let mut w = World::new("finish").await;
        w.offer().await;
        w.report(b"late").await;
        w.store.gate.held().await;
        if late == "stale" {
            w.store.row().stale = true;
        } else {
            w.store.row().cancelled = true;
        }
        w.store.gate.open();
        w.finished().await;
        assert_eq!(
            w.outcome(),
            if late == "stale" { "stale" } else { "stopped" }
        );
        assert_eq!(w.ledger().entries()[0].charge.unwrap().usd, 15000);
        // The edits' fix is never recorded with a late finish.
        assert_eq!(w.store.row().fix, None);
        w.kept(b"late");
        assert_eq!(wait(w.host.shutdown()).await, Ok(()));
    }
}

#[tokio::test]
async fn a_blocked_report_with_edits_stays_unverified() {
    let mut w = World::new("").await;
    w.offer().await;
    let (mut p, answer) = w.peer().await;
    fs::write(p.spec.cwd().join("plain"), "attempt").unwrap();
    p.report(&answer.replace("\"changed\"", "\"blocked\""))
        .await;
    p.leader();
    p.spec.writers_gone();
    w.finished().await;
    let Some(Outcome::Unverified(review)) = w.store.row().terminal.take() else {
        panic!("missing local observations")
    };
    assert_eq!(review.assessment(), Assessment::Blocked { edits: true });
    // Only a reported, observed fix is committed for a push.
    assert_eq!(w.store.row().fix, None);
    assert_eq!(
        review.claim().unwrap().coverage,
        Coverage::PartialUnverified
    );
    w.kept(b"attempt");
}

#[tokio::test]
async fn a_preparation_refused_or_failed_before_its_checkpoint_is_definite() {
    for case in ["missing source", "refuse creating"] {
        let mut w = World::new(case).await;
        let moved = w.repo.src.with_extension("moved");
        if case == "missing source" {
            fs::rename(&w.repo.src, &moved).unwrap();
        }
        w.offer().await;
        w.finished().await;
        assert_eq!(
            w.outcome(),
            if case == "missing source" {
                "failed"
            } else {
                "stale"
            }
        );
        {
            let r = w.store.row();
            assert!(
                !r.creating && r.prepared.is_none() && r.run.is_none(),
                "{case}"
            );
        }
        assert!(w.ledger().entries().is_empty());
        // Nothing could have started, so the host stays available.
        assert_eq!(wait(w.host.shutdown()).await, Ok(()), "{case}");
        assert!(w.peers.try_recv().is_err());
    }
}

#[tokio::test]
async fn an_editor_whose_identity_is_not_recorded_never_execs() {
    for case in ["refuse spawned", "lost spawned"] {
        let mut w = World::new(case).await;
        w.offer().await;
        let mut p = wait(w.peers.recv()).await.unwrap();
        let gate = p.spec.take_gate().unwrap();
        // The release is dropped: the stub would exit without exec'ing.
        assert!(
            !wait(tokio::task::spawn_blocking(move || gate.opened()))
                .await
                .unwrap()
        );
        // A script that ignores the gate and reports anyway is still a failure.
        let Some(Control::Send(input, ack)) = wait(p.commands.recv()).await else {
            panic!("missing prompt")
        };
        ack.send(Ok(())).unwrap();
        let nonce = input
            .lines()
            .find_map(|l| l.strip_prefix("<<<DATA ")?.strip_suffix(">>>"))
            .unwrap();
        fs::write(p.spec.cwd().join("plain"), "attempt").unwrap();
        p.report(&answer(nonce, "changed")).await;
        p.leader();
        p.spec.writers_gone();
        w.finished().await;
        assert_eq!(w.outcome(), "failed", "{case}");
        assert_eq!(w.store.row().editor.is_some(), case == "lost spawned");
        w.released().await;
    }
}
