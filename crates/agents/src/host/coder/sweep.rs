//! Restart and retention for the private checkouts. Every removal goes
//! through the writer's Cleanup phase first, so a crash at any point leaves
//! a job the next sweep finishes. A job whose editor may still run is never
//! cleaned and never ages out.
use std::collections::BTreeSet;

use tokio::sync::Notify;

use super::{worker::write, *};
use crate::git::coder::{self as git, Progress, Step};

/// The longest a checkout is kept for a proposal that hasn't settled.
pub const RETAIN: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How often retention is checked without a finish to prompt it.
const EVERY: Duration = Duration::from_secs(60 * 60);
const PAGE: usize = 64;
/// coder-* entries read under the root at restart.
const LISTED: usize = 100_000;

/// What a restart found and did before the host took offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Open jobs that never began, closed as interrupted.
    pub interrupted: usize,
    /// Started jobs whose editor is proven gone, finished as interrupted.
    pub settled: usize,
    /// Of those, editor groups that were still ours and had to be killed.
    pub killed: usize,
    /// Jobs whose editor may still run: kept, and the host blocks new jobs.
    pub uncertain: usize,
    /// Commit stores no record names, removed.
    pub discarded: usize,
    /// coder-* entries with no job: counted and left alone.
    pub unknown: usize,
    /// The first sweep, run before recover returns.
    pub swept: Swept,
}

/// One pass over the kept jobs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub removed: usize,
    /// Still needed, open or uncertain.
    pub kept: usize,
    /// Owner, lock or directory didn't verify: left alone, retried later.
    pub changed: usize,
    /// In use by a live lease: retried later.
    pub busy: usize,
    /// Finished fixes proposed for a push: a card made, or the push refused.
    pub drafted: usize,
    /// Fixes that can't be drafted any more, refused for good with why: their checkout or
    /// commit changed, or their push can't be made.
    pub undraftable: usize,
    /// Closing stopped the pass between steps.
    pub stopped: bool,
    /// A writer call failed or lost its reply: the pass stopped, and the
    /// next one repeats whatever didn't commit.
    pub failed: bool,
}

#[derive(Default)]
pub(super) struct Sweeper {
    /// One pass at a time. Shutdown waits for it.
    running: tokio::sync::Mutex<()>,
    closed: watch::Sender<bool>,
    wake: Notify,
    started: Mutex<bool>,
}

impl Sweeper {
    pub(super) fn close(&self) {
        self.closed.send_replace(true);
        self.wake.notify_one();
    }

    fn closing(&self) -> bool {
        *self.closed.borrow()
    }

    /// After a finish, so a checkout nothing needs goes at once.
    pub(super) fn poke(&self) {
        self.wake.notify_one();
    }

    pub(super) async fn idle(&self, bound: Duration) -> Result<()> {
        tokio::time::timeout(bound, self.running.lock())
            .await
            .map(drop)
            .map_err(|_| Error::Uncertain)
    }
}

fn changed() -> Error {
    Error::Uncertain
}

/// The writer's page, checked for order and size like the review pages.
async fn page(store: &dyn CoderStore, after: &mut Option<HostSessionId>) -> Result<Vec<Kept>> {
    let rows = write(store.kept(after.clone(), PAGE)).await?;
    if rows.len() > PAGE {
        return Err(changed());
    }
    for k in &rows {
        if after.as_ref().is_some_and(|id| id >= k.claim.session()) {
            return Err(changed());
        }
        *after = Some(k.claim.session().clone());
    }
    Ok(rows)
}

/// A commit of the checkout is recorded: for a push, or as a fix still to propose.
fn recorded(k: &Kept) -> bool {
    k.commit || matches!(k.fix.as_deref(), Some(Fix::Ready(_)))
}

/// The snapshot must belong to the claim's own session.
fn owned(k: &Kept) -> bool {
    k.claim.checked_id(&k.claim.key).is_ok()
        && match &k.snapshot {
            None => true,
            Some(Snapshot::Creating(o)) => o.session() == k.claim.session(),
            Some(Snapshot::Prepared(r)) => r.session() == k.claim.session(),
        }
}

/// Some(killed) once no editor of this job can run, None while one may.
/// Without an identity nothing ever exec'd: the gate only opens after it.
async fn reconcile(k: &Kept) -> Option<bool> {
    let Some(editor) = k.editor else {
        return Some(false);
    };
    tokio::task::spawn_blocking(move || match editor.seen() {
        Ok(Seen::Gone) => Some(false),
        Ok(Seen::Ours) => editor.kill().then_some(true),
        Ok(Seen::Ambiguous) | Err(_) => None,
    })
    .await
    .ok()
    .flatten()
}

enum Drafted {
    /// Nothing to propose: no ready fix, or already drafted.
    None,
    Now,
    /// No push can be drafted, and why, in a whole sentence: its checkout or commit store
    /// changed, or its push can't be made.
    Never(String),
    /// In use: tried again at the next pass.
    Later,
}

/// The fix's checkout, or its record, isn't the one it was made in.
const COPY: &str = "The fix's private copy of your repository was changed after the fix was made.";
/// The connected repository or the approved setup changed since.
const SETUP: &str =
    "Your connected repository or the Coder's setup changed after the fix was made.";
/// The commit's files couldn't be recomputed from its sealed store.
const UNREAD: &str = "The fix's commit couldn't be read back to show its push.";

fn never(words: &str) -> Result<Drafted> {
    Ok(Drafted::Never(words.into()))
}

/// A finished, certain job's ready fix, once: its commit's files recomputed from the sealed
/// store under the checkout's lock, then proposed. The writer keeps the first answer.
async fn draft(shared: &Shared, k: &Kept) -> Result<Drafted> {
    let (Some(fix), false) = (&k.fix, k.drafted) else {
        return Ok(Drafted::None);
    };
    let Fix::Ready(ready) = fix.as_ref() else {
        return Ok(Drafted::None);
    };
    let (Some(Snapshot::Prepared(receipt)), Some(source)) = (&k.snapshot, &k.source) else {
        return never(COPY);
    };
    if !owned(k) {
        return never(COPY);
    }
    let config = &shared.config;
    let binding = &k.claim.binding;
    let (r, root, s, b) = (
        receipt.clone(),
        config.root.clone(),
        source.clone(),
        binding.clone(),
    );
    let parked = match tokio::task::spawn_blocking(move || r.recover(&root, &s, &b)).await {
        Ok(Ok(parked)) => parked,
        Ok(Err(git::Error::Busy)) => return Ok(Drafted::Later),
        Ok(Err(git::Error::Binding)) => return never(SETUP),
        _ => return never(COPY),
    };
    let preview = receipt
        .preview(
            &config.root,
            &config.git,
            source,
            binding,
            &parked,
            &ready.commit,
        )
        .await;
    drop(parked);
    let preview = match preview {
        Ok(preview) => preview,
        Err(git::Error::Busy) => return Ok(Drafted::Later),
        Err(_) => return never(UNREAD),
    };
    let draft = match crate::playbook::coder::draft::draft(binding, ready, &preview) {
        Ok(draft) => draft,
        Err(words) => return Ok(Drafted::Never(words)),
    };
    write(shared.store.propose_push(k.claim.clone(), draft)).await?;
    Ok(Drafted::Now)
}

enum Removal {
    Removed,
    Changed,
    Busy,
    Stopped,
}

/// A lock reads as held for an instant while any thread of this process
/// forks a child: the child shares the lock's open file until its exec. A
/// live lease stays held across these retries.
const BUSY: (usize, Duration) = (20, Duration::from_millis(10));

async fn remove(shared: &Shared, k: &Kept) -> Removal {
    let mut busy = 0;
    loop {
        if shared.sweep.closing() {
            return Removal::Stopped;
        }
        let root = shared.config.root.clone();
        let snapshot = k.snapshot.clone();
        let session = k.claim.session().clone();
        let step = tokio::task::spawn_blocking(move || match &snapshot {
            None => git::remove_unowned(&root, &session),
            Some(Snapshot::Creating(owner)) => owner.remove(&root, Step::DEFAULT),
            Some(Snapshot::Prepared(receipt)) => receipt.remove(&root, Step::DEFAULT),
        })
        .await;
        match step {
            Ok(Ok(Progress::Done)) => return Removal::Removed,
            Ok(Ok(Progress::More)) => tokio::task::yield_now().await,
            Ok(Err(git::Error::Busy)) if busy < BUSY.0 => {
                busy += 1;
                tokio::time::sleep(BUSY.1).await;
            }
            Ok(Err(git::Error::Busy)) => return Removal::Busy,
            _ => return Removal::Changed,
        }
    }
}

/// What a Coder run leaves with Claude Code: its session, its cwd under the
/// canonical root (as Claude Code's slug sees it, even once the checkout is
/// gone), and its own `CLAUDE_CODE_TMPDIR`.
fn leftovers(config: &super::Config, k: &Kept) -> crate::claude::leftovers::Run {
    let root = config
        .root
        .canonicalize()
        .unwrap_or_else(|_| config.root.clone());
    crate::claude::leftovers::Run {
        session: k.claim.native.clone(),
        cwd: git::tree(&root, k.claim.session()),
        tmp: config.claude_tmp.join(k.claim.native.as_str()),
    }
}

/// Claude Code's transcript and scratch of the run, in bounded steps.
async fn forget(shared: &Shared, k: &Kept) -> Removal {
    let run = leftovers(&shared.config, k);
    loop {
        if shared.sweep.closing() {
            return Removal::Stopped;
        }
        let runtime = shared.runtime.clone();
        let run = run.clone();
        match tokio::task::spawn_blocking(move || runtime.forget(&run, Step::DEFAULT)).await {
            Ok(Ok(Progress::Done)) => return Removal::Removed,
            Ok(Ok(Progress::More)) => tokio::task::yield_now().await,
            _ => return Removal::Changed,
        }
    }
}

impl CoderHost {
    /// Once, before the first offer after a start. Closes the jobs a crash
    /// left open before they began, removes commit stores no record names,
    /// and blocks new jobs while an editor may still run. Then sweeps in the
    /// background until shutdown: after each finish and every hour.
    pub async fn recover(&self) -> Result<Recovered> {
        {
            let state = self.state();
            let mut started = self
                .0
                .sweep
                .started
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.closing || state.active.is_some() || *started {
                return Err(Error::Busy);
            }
            *started = true;
        }
        // Offers only look up existing jobs until recovery has decided.
        // An error below leaves the host blocked: it fails closed.
        self.state().uncertain = true;
        let shared = &self.0;
        let store = shared.store.as_ref();
        let mut found = Recovered::default();
        let mut seen = BTreeSet::new();
        let mut after = None;
        loop {
            let rows = page(store, &mut after).await?;
            if rows.is_empty() {
                break;
            }
            for k in rows {
                seen.insert(k.claim.session().as_str().to_owned());
                match k.phase {
                    Phase::Open { started: true } | Phase::Finished { uncertain: true } => {
                        match reconcile(&k).await {
                            Some(killed)
                                if write(store.settle(k.claim.clone(), k.run.clone())).await? =>
                            {
                                found.settled += 1;
                                found.killed += usize::from(killed);
                            }
                            _ => found.uncertain += 1,
                        }
                    }
                    Phase::Open { started: false } => {
                        if write(store.interrupt(k.claim.clone())).await? {
                            found.interrupted += 1;
                        } else {
                            // It began after all: an editor may have run.
                            found.uncertain += 1;
                        }
                    }
                    Phase::Finished { uncertain: false } if !recorded(&k) && owned(&k) => {
                        let Some(Snapshot::Prepared(receipt)) = k.snapshot else {
                            continue;
                        };
                        let root = shared.config.root.clone();
                        let discarded =
                            tokio::task::spawn_blocking(move || receipt.discard_store(&root)).await;
                        if matches!(discarded, Ok(Ok(true))) {
                            found.discarded += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let root = shared.config.root.clone();
        let listed = tokio::task::spawn_blocking(move || git::listed(&root, LISTED))
            .await
            .map_err(|_| changed())?
            .map_err(|_| changed())?;
        found.unknown = listed.iter().filter(|s| !seen.contains(*s)).count();
        if found.unknown > 0 {
            tracing::warn!(
                count = found.unknown,
                "private Coder checkouts without a job are left in place"
            );
        }
        self.state().uncertain = found.uncertain > 0;
        found.swept = self.sweep().await;
        let host = self.clone();
        tokio::spawn(async move { host.sweeping().await });
        Ok(found)
    }

    async fn sweeping(&self) {
        let sweep = &self.0.sweep;
        let mut closed = sweep.closed.subscribe();
        loop {
            let next = self
                .0
                .wall
                .now()
                .checked_add(EVERY)
                .unwrap_or(jiff::Timestamp::MAX);
            tokio::select! {
                biased;
                _ = closed.wait_for(|v| *v) => return,
                () = sweep.wake.notified() => {}
                () = self.0.wall.sleep_until(next) => {}
            }
            // A failed pass is retried at the next prompt or hour.
            self.sweep().await;
        }
    }

    /// One pass: retire what nothing needs, then remove it in bounded steps.
    pub async fn sweep(&self) -> Swept {
        let mut swept = Swept::default();
        if self.pass(&mut swept).await.is_err() {
            swept.failed = true;
        }
        swept
    }

    async fn pass(&self, swept: &mut Swept) -> Result<()> {
        let shared = &self.0;
        let _one = shared.sweep.running.lock().await;
        let store = shared.store.as_ref();
        let mut after = None;
        loop {
            let rows = page(store, &mut after).await?;
            if rows.is_empty() {
                return Ok(());
            }
            for k in rows {
                if shared.sweep.closing() {
                    swept.stopped = true;
                    return Ok(());
                }
                match k.phase {
                    Phase::Open { .. } | Phase::Finished { uncertain: true } => {
                        swept.kept += 1;
                        continue;
                    }
                    Phase::Finished { uncertain: false } => {
                        // A fix not yet proposed keeps its checkout until it is.
                        match draft(shared, &k).await? {
                            Drafted::None => {}
                            Drafted::Now => swept.drafted += 1,
                            Drafted::Never(why) => {
                                // Kept as the job's refusal, with the Coder's note: final.
                                write(store.refuse_draft(k.claim.clone(), why)).await?;
                                swept.undraftable += 1;
                            }
                            Drafted::Later => {
                                swept.kept += 1;
                                continue;
                            }
                        }
                        let now = shared.wall.now();
                        if !write(store.retire(k.claim.clone(), now, RETAIN)).await? {
                            swept.kept += 1;
                            continue;
                        }
                    }
                    Phase::Cleanup => {}
                }
                if !owned(&k) {
                    swept.changed += 1;
                    continue;
                }
                // Claude Code's copy first: the checkout names its folder.
                match forget(shared, &k).await {
                    Removal::Removed => {}
                    Removal::Changed | Removal::Busy => {
                        swept.changed += 1;
                        continue;
                    }
                    Removal::Stopped => {
                        swept.stopped = true;
                        return Ok(());
                    }
                }
                match remove(shared, &k).await {
                    Removal::Removed => {
                        write(store.cleaned(k.claim.clone())).await?;
                        swept.removed += 1;
                    }
                    Removal::Changed => swept.changed += 1,
                    Removal::Busy => swept.busy += 1,
                    Removal::Stopped => {
                        swept.stopped = true;
                        return Ok(());
                    }
                }
            }
        }
    }
}
