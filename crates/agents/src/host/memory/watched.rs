//! [`Watched`]: a test's hold on any [`HostStore`]. It refuses or holds the calls a test
//! names, and keeps what the store answered, so the host's tests read the same things over the
//! MemoryStore and over the daemon's store (core's), and the two can't drift.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
use armageddon_proto::time::Timestamp;

use super::{Hold, MemoryStore, RunRow, Write};
use crate::host::store::{
    AskChanges, AskSaved, HostSessionId, HostStore, Interrupted, NewAsk, RunOutcome, SessionRecord,
    StoreError, ThreadKey,
};
use crate::mcp::RunRef;
use crate::model::Role;
use crate::runtime::BoxFuture;

/// A store a test can copy: what a daemon that died here would find when it starts again.
pub trait Base: HostStore + Clone + 'static {
    fn copy(&self) -> Self;
    /// Which ask made each rule, and when, in order of creation.
    fn rule_origins(&self) -> Vec<(AskId, Timestamp)>;
}

impl Base for MemoryStore {
    fn copy(&self) -> Self {
        MemoryStore::copy(self)
    }

    fn rule_origins(&self) -> Vec<(AskId, Timestamp)> {
        self.rules()
            .into_iter()
            .map(|r| (r.ask, r.made_at))
            .collect()
    }
}

#[derive(Default, Clone)]
struct Seen {
    log: Vec<Write>,
    sessions: BTreeMap<HostSessionId, SessionRecord>,
    entries: BTreeMap<HostSessionId, Vec<Entry>>,
    runs: Vec<RunRow>,
    /// Every ask, in the order asked, as the store last answered it.
    asks: Vec<AskRow>,
    refusals: BTreeMap<&'static str, usize>,
    holds: BTreeMap<&'static str, Hold>,
    calls: Vec<(&'static str, tokio::time::Instant)>,
}

/// `S`, watched: each call is counted and may be refused or held; what the store answered is
/// kept for the test to read at once.
#[derive(Clone)]
pub struct Watched<S> {
    inner: S,
    seen: Arc<Mutex<Seen>>,
}

impl<S: Default> Default for Watched<S> {
    fn default() -> Self {
        Self::new(S::default())
    }
}

impl<S> Watched<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            seen: Arc::default(),
        }
    }

    pub fn inner(&self) -> &S {
        &self.inner
    }

    fn lock(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session as the store last answered it.
    pub fn record(&self, id: &HostSessionId) -> Option<SessionRecord> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn entries(&self, id: &HostSessionId) -> Vec<Entry> {
        self.lock().entries.get(id).cloned().unwrap_or_default()
    }

    /// Every state written for the session, in order, a state written twice in a row once.
    pub fn states(&self, id: &HostSessionId) -> Vec<SessionState> {
        let mut out: Vec<SessionState> = Vec::new();
        for w in &self.lock().log {
            if let Write::Saved(r) = w
                && &r.id == id
                && out.last() != Some(&r.state)
            {
                out.push(r.state.clone());
            }
        }
        out
    }

    pub fn log(&self) -> Vec<Write> {
        self.lock().log.clone()
    }

    /// Refuses the next `n` calls named `call` (`ask`, `answer_ask`, `withdraw_ask`,
    /// `expire_ask`, `start_run`, `end_run`, `save`, …), as a store that fails for a while.
    pub fn refuse_next(&self, call: &'static str, n: usize) {
        self.lock().refusals.insert(call, n);
    }

    /// The next call named `call` waits until `go` is notified, once it has notified
    /// `reached`: a test acts in between.
    pub fn hold_next(&self, call: &'static str) -> Hold {
        let hold: Hold = (Arc::default(), Arc::default());
        self.lock().holds.insert(call, hold.clone());
        hold
    }

    /// Every call, refused or not, in order.
    pub fn calls(&self) -> Vec<&'static str> {
        self.lock().calls.iter().map(|c| c.0).collect()
    }

    /// When each call named `call` was made, refused or not.
    pub fn calls_at(&self, call: &str) -> Vec<tokio::time::Instant> {
        self.lock()
            .calls
            .iter()
            .filter(|c| c.0 == call)
            .map(|c| c.1)
            .collect()
    }

    pub fn runs(&self) -> Vec<RunRow> {
        self.lock().runs.clone()
    }

    /// Every ask, in the order asked, as the store last answered it.
    pub fn asks(&self) -> Vec<AskRow> {
        self.lock().asks.clone()
    }

    /// Counts the call; refuses it if the test said so; else waits out its hold, if any.
    async fn enter(&self, call: &'static str) -> Result<(), StoreError> {
        let hold = {
            let mut g = self.lock();
            g.calls.push((call, tokio::time::Instant::now()));
            if let Some(n) = g.refusals.get_mut(call)
                && *n > 0
            {
                *n -= 1;
                return Err(StoreError::Failed(format!("the store refused {call}")));
            }
            g.holds.remove(call)
        };
        if let Some((reached, go)) = hold {
            reached.notify_one();
            go.notified().await;
        }
        Ok(())
    }

    fn saved(&self, r: SessionRecord) {
        let mut g = self.lock();
        if g.sessions.get(&r.id) == Some(&r) {
            return;
        }
        g.log.push(Write::Saved(Box::new(r.clone())));
        g.sessions.insert(r.id.clone(), r);
    }

    fn rows(&self, rows: &[AskRow]) {
        let mut g = self.lock();
        for row in rows {
            match g.asks.iter_mut().find(|a| a.id == row.id) {
                Some(a) => *a = row.clone(),
                None => g.asks.push(row.clone()),
            }
        }
    }

    fn changes(&self, c: &AskChanges) {
        self.rows(&c.asked);
        self.rows(&c.removed);
    }
}

impl<S: Base> Watched<S> {
    /// What a daemon that died here would find: the store copied, and what the test saw of
    /// it, without its refusals and holds.
    pub fn copy(&self) -> Self {
        let mut seen = self.lock().clone();
        seen.refusals.clear();
        seen.holds.clear();
        seen.calls.clear();
        Self {
            inner: self.inner.copy(),
            seen: Arc::new(Mutex::new(seen)),
        }
    }

    /// The session as the store holds it after a write: kept, and logged if it changed. A
    /// write that changed nothing (an ask again, a withdrawal of one ended) logs nothing.
    async fn reread_session(&self, id: &HostSessionId) {
        if let Ok(Some(r)) = self.inner.session(id.clone()).await {
            self.saved(r);
        }
    }

    /// The ask as the store holds it now, kept.
    async fn reread(&self, id: &AskId) {
        if let Ok(Some(row)) = self.inner.ask_row(id.clone()).await {
            self.rows(&[row]);
        }
    }

    async fn after(&self, r: &Result<AskSaved, StoreError>) {
        if let Ok(saved) = r {
            self.reread_session(&saved.ask.session).await;
            self.rows(std::slice::from_ref(&saved.ask));
            self.changes(&saved.changes);
        }
    }
}

impl<S: Base> HostStore for Watched<S> {
    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        self.inner.new_id()
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        self.inner.session(id)
    }

    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.save_with_guides(record, Vec::new(), at)
    }

    fn save_with_guides(
        &self,
        record: SessionRecord,
        guides: Vec<armageddon_proto::local_api::RuleId>,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        Box::pin(async move {
            self.enter("save").await?;
            let id = record.id.clone();
            let r = self.inner.save_with_guides(record, guides, at).await;
            if let Ok(c) = &r {
                self.reread_session(&id).await;
                self.changes(c);
            }
            r
        })
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async move {
            self.enter("append").await?;
            let n = self.inner.append(id.clone(), at, what.clone()).await?;
            let e = Entry { n, at, what };
            let mut g = self.lock();
            g.log.push(Write::Appended(id.clone(), e.clone()));
            g.entries.entry(id).or_default().push(e);
            Ok(n)
        })
    }

    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.enter("update").await?;
            self.inner.update(id.clone(), n, what.clone()).await?;
            let mut g = self.lock();
            let entries = g.entries.entry(id.clone()).or_default();
            let Some(e) = entries.iter_mut().find(|e| e.n == n) else {
                return Ok(());
            };
            e.what = what;
            let e = e.clone();
            g.log.push(Write::Updated(id, e));
            Ok(())
        })
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        Box::pin(async move {
            self.enter("open_sessions").await?;
            self.inner.open_sessions().await
        })
    }

    fn drafter_of(
        &self,
        thread: ThreadKey,
    ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        self.inner.drafter_of(thread)
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>> {
        Box::pin(async move {
            self.enter("start_run").await?;
            let n = self
                .inner
                .start_run(session.clone(), run.clone(), at)
                .await?;
            self.lock().runs.push(RunRow {
                session,
                n,
                run,
                started_at: at,
                ended_at: None,
                outcome: None,
            });
            Ok(n)
        })
    }

    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        Box::pin(async move {
            self.enter("end_run").await?;
            let c = self
                .inner
                .end_run(session.clone(), outcome, at, next)
                .await?;
            self.reread_session(&session).await;
            self.changes(&c);
            let mut g = self.lock();
            if let Some(r) = g
                .runs
                .iter_mut()
                .rev()
                .find(|r| r.session == session && r.ended_at.is_none())
            {
                r.ended_at = Some(at);
                r.outcome = Some(outcome);
            }
            Ok(c)
        })
    }

    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
        Box::pin(async move {
            self.enter("interrupt_runs").await?;
            let i = self.inner.interrupt_runs().await?;
            self.changes(&i.asks);
            let known: Vec<HostSessionId> = self.lock().sessions.keys().cloned().collect();
            for id in &known {
                self.reread_session(id).await;
            }
            let mut g = self.lock();
            // The store ended them at its own time: the latest the test saw stands for it.
            let at = g.runs.iter().map(|r| r.started_at).max();
            for r in g.runs.iter_mut().filter(|r| r.ended_at.is_none()) {
                r.ended_at = at;
                r.outcome = Some(RunOutcome::Interrupted);
            }
            Ok(i)
        })
    }

    fn new_ask_id(&self) -> Result<AskId, StoreError> {
        self.inner.new_ask_id()
    }

    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            self.enter("ask").await?;
            let r = self.inner.ask(a, next).await;
            self.after(&r).await;
            r
        })
    }

    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            self.enter("answer_ask").await?;
            let r = self.inner.answer_ask(id.clone(), answer, at, next).await;
            self.after(&r).await;
            if matches!(r, Err(StoreError::AskEnded { .. })) {
                self.reread(&id).await;
            }
            r
        })
    }

    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            self.enter("withdraw_ask").await?;
            let r = self.inner.withdraw_ask(id, at, next).await;
            self.after(&r).await;
            r
        })
    }

    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            self.enter("expire_ask").await?;
            let r = self.inner.expire_ask(id, at, next).await;
            self.after(&r).await;
            r
        })
    }

    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
        self.inner.ask_row(id)
    }

    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        self.inner.agent_rules(workstream, role)
    }
}
