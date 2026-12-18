//! The host's asks and questions over core's store: the agents crate's own suite
//! (`crates/agents/tests/asks_suite`), unchanged, with the daemon's [`CoreStore`] under it. The
//! same cases run over the MemoryStore there, so the two stores can't drift.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../../agents/tests/asks_suite/mod.rs"]
mod asks_suite;
#[path = "../../agents/tests/common/wait.rs"]
mod common;

mod store_under_test {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use armageddon_agents::host::memory::{Base, Watched};
    use armageddon_agents::host::{
        AskChanges, AskSaved, HostSessionId, HostStore, Interrupted, NewAsk, RunOutcome,
        SessionRecord, StoreError, ThreadKey,
    };
    use armageddon_agents::mcp::RunRef;
    use armageddon_agents::model::Role;
    use armageddon_agents::runtime::BoxFuture;
    use armageddon_core::store::Store;
    use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
    use armageddon_proto::local_api::agents::transcript::EntryWhat;
    use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
    use armageddon_proto::time::Timestamp;
    use armageddond::agents::CoreStore;
    use armageddond::store::{DEFAULT_CAPACITY, StoreThread};

    /// The workstreams the suite's sessions name: core keeps none in one it doesn't know.
    const WORKSTREAMS: [&str; 3] = [
        "ws_01JFZ0000000000000000000WS",
        "ws_00000000000000000000000001",
        "ws_00000000000000000000000002",
    ];

    /// Core's store in a folder of its own, on a store thread of its own, as the daemon runs it.
    #[derive(Clone)]
    pub struct TestCore {
        store: CoreStore,
        db: PathBuf,
        dir: Arc<tempfile::TempDir>,
        _thread: Arc<StoreThread>,
    }

    impl TestCore {
        fn open(dir: Arc<tempfile::TempDir>, db: PathBuf) -> Self {
            let (thread, handle) =
                StoreThread::spawn(Store::open(&db).unwrap(), DEFAULT_CAPACITY).unwrap();
            Self {
                store: CoreStore::new(handle),
                db,
                dir,
                _thread: Arc::new(thread),
            }
        }

        /// A call, waited for on a blocking thread: a paused clock doesn't move while a blocking
        /// task runs, as it would while this task only waited on the store's thread, and the
        /// runtime's other tasks run on meanwhile.
        fn waited<T, F>(&self, f: F) -> BoxFuture<'_, Result<T, StoreError>>
        where
            T: Send + 'static,
            F: for<'a> FnOnce(&'a CoreStore) -> BoxFuture<'a, Result<T, StoreError>>
                + Send
                + 'static,
        {
            let store = self.store.clone();
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    tokio::runtime::Handle::current().block_on(f(&store))
                })
                .await
                .unwrap()
            })
        }

        fn sql(db: &Path, sql: &str) {
            rusqlite::Connection::open(db)
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        }
    }

    impl Default for TestCore {
        fn default() -> Self {
            let dir = Arc::new(tempfile::tempdir().unwrap());
            let db = dir.path().join("armageddon.db");
            let core = Self::open(dir, db.clone());
            for (i, id) in WORKSTREAMS.iter().enumerate() {
                Self::sql(
                    &db,
                    &format!(
                        "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                         VALUES ('{id}', 'Workstream {i}', 'doing', 0, 0)"
                    ),
                );
            }
            core
        }
    }

    impl Base for TestCore {
        /// What a daemon that died here would find: the database as it stands, copied whole.
        fn copy(&self) -> Self {
            static COPIES: AtomicUsize = AtomicUsize::new(0);
            let n = COPIES.fetch_add(1, Ordering::Relaxed);
            let db = self.dir.path().join(format!("copy-{n}.db"));
            rusqlite::Connection::open(&self.db)
                .unwrap()
                .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
                .unwrap();
            Self::open(Arc::clone(&self.dir), db)
        }

        fn rule_origins(&self) -> Vec<(AskId, Timestamp)> {
            let db = rusqlite::Connection::open(&self.db).unwrap();
            let mut query = db
                .prepare(
                    "SELECT a.id, r.made_at FROM agent_rules r
                 JOIN agent_asks a ON a.seq = r.ask_seq ORDER BY r.seq",
                )
                .unwrap();
            query
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let ns: i64 = row.get(1)?;
                    Ok((
                        id.try_into().unwrap(),
                        jiff::Timestamp::from_nanosecond(ns.into()).unwrap().into(),
                    ))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        }
    }

    impl HostStore for TestCore {
        fn new_id(&self) -> Result<HostSessionId, StoreError> {
            self.store.new_id()
        }
        fn session(
            &self,
            id: HostSessionId,
        ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
            self.waited(move |s| s.session(id))
        }
        fn save(
            &self,
            record: SessionRecord,
            at: Timestamp,
        ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
            self.waited(move |s| s.save(record, at))
        }
        fn save_with_guides(
            &self,
            record: SessionRecord,
            guides: Vec<armageddon_proto::local_api::RuleId>,
            at: Timestamp,
        ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
            self.waited(move |s| s.save_with_guides(record, guides, at))
        }
        fn append(
            &self,
            id: HostSessionId,
            at: Timestamp,
            what: EntryWhat,
        ) -> BoxFuture<'_, Result<u64, StoreError>> {
            self.waited(move |s| s.append(id, at, what))
        }
        fn update(
            &self,
            id: HostSessionId,
            n: u64,
            what: EntryWhat,
        ) -> BoxFuture<'_, Result<(), StoreError>> {
            self.waited(move |s| s.update(id, n, what))
        }
        fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
            self.waited(move |s| s.open_sessions())
        }
        fn drafter_of(
            &self,
            thread: ThreadKey,
        ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
            self.waited(move |s| s.drafter_of(thread))
        }
        fn start_run(
            &self,
            session: HostSessionId,
            run: RunRef,
            at: Timestamp,
        ) -> BoxFuture<'_, Result<u32, StoreError>> {
            self.waited(move |s| s.start_run(session, run, at))
        }
        fn end_run(
            &self,
            session: HostSessionId,
            outcome: RunOutcome,
            at: Timestamp,
            next: Option<SessionRecord>,
        ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
            self.waited(move |s| s.end_run(session, outcome, at, next))
        }
        fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
            self.waited(move |s| s.interrupt_runs())
        }
        fn new_ask_id(&self) -> Result<AskId, StoreError> {
            self.store.new_ask_id()
        }
        fn ask(
            &self,
            a: NewAsk,
            next: Option<SessionRecord>,
        ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
            self.waited(move |s| s.ask(a, next))
        }
        fn answer_ask(
            &self,
            id: AskId,
            answer: Answer,
            at: Timestamp,
            next: SessionRecord,
        ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
            self.waited(move |s| s.answer_ask(id, answer, at, next))
        }
        fn withdraw_ask(
            &self,
            id: AskId,
            at: Timestamp,
            next: Option<SessionRecord>,
        ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
            self.waited(move |s| s.withdraw_ask(id, at, next))
        }
        fn expire_ask(
            &self,
            id: AskId,
            at: Timestamp,
            next: Option<SessionRecord>,
        ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
            self.waited(move |s| s.expire_ask(id, at, next))
        }
        fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
            self.waited(move |s| s.ask_row(id))
        }
        fn agent_rules(
            &self,
            workstream: WorkstreamId,
            role: Role,
        ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
            self.waited(move |s| s.agent_rules(workstream, role))
        }
    }

    pub type TestStore = Watched<TestCore>;
}
