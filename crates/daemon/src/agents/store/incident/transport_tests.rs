//! Sealed host reservations, a private V41 store and a scripted loopback bridge.
//! Successful reads close after the frozen receipt and confirmed zero charge.
#![allow(clippy::unwrap_used, clippy::panic)]
mod completion;
mod restart;
use super::{
    job,
    tests::{QUERY, evidence, owner, seed, t},
    writer::{Access, Writer},
};
use crate::{
    agents::{CoreLedger, CoreStore},
    changes::Changes,
    ingest::StatusBoard,
    links::{Links, LinksConfig},
    store::StoreThread,
    supervisor::{Supervisor, SupervisorConfig},
    timer::ManualTimer,
};
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::{
    fake::{FakeRuntime, ManualWall},
    governor::{
        Charge, Entry, GovernedRuntime, Governor, Ledger, LedgerError, Limits, Micros, Reservation,
        RunId,
    },
    host::{
        Host, HostSessionId, HostStore, Parts, PermissionParts, Reasked,
        memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore},
    },
    permissions::{PermissionConfig, PreAllowed},
};
use armageddon_core::{store::Store, token::Token};
use armageddon_proto::{
    RequestCall,
    local_api::agents::{SessionState, asks::PermissionChoice},
};
use axum::{Router, body::Bytes, http::StatusCode, routing::post};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

struct Call {
    body: Bytes,
    reply: oneshot::Sender<(StatusCode, Value)>,
}
impl Call {
    fn call(&self) -> RequestCall {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn answer(self, status: StatusCode, body: Value) {
        assert!(self.reply.send((status, body)).is_ok());
    }
    fn complete(self) {
        self.complete_at(t(25));
    }

    fn complete_at(self, at: armageddon_proto::Timestamp) {
        let id = self.call().request_id;
        self.answer(
            StatusCode::OK,
            json!({"status":"final","outcome":{
            "request_id":id,"status":"completed","events":0,"at":at}}),
        );
    }
}
struct Fixture {
    dir: tempfile::TempDir,
    thread: StoreThread,
    supervisor: Arc<Supervisor>,
    api: Arc<CoreStore>,
    host: Host,
    key: job::IncidentKey,
    clock: Arc<ManualTimer>,
    links: Arc<Links>,
    server: tokio::task::JoinHandle<()>,
    calls: mpsc::Receiver<Call>,
    carried: mpsc::Receiver<armageddon_core::effects::Executed>,
    /// The source's hello, for one that comes after the host has started.
    source: armageddon_proto::Hello,
}
const WAIT: Duration = Duration::from_secs(5);

/// How a fixture's daemon starts: its clock, a grant to alter as a restart reads it back,
/// whether its source has yet to say hello, and a gate its ledger's charges wait at.
struct Restart {
    at: armageddon_proto::Timestamp,
    tamper: Option<super::writer::Tamper>,
    quiet: bool,
    gate: Option<Arc<Gate>>,
}

impl Restart {
    fn at(at: armageddon_proto::Timestamp) -> Self {
        Self {
            at,
            tamper: None,
            quiet: false,
            gate: None,
        }
    }
}

/// Where the ledger's charges wait until the test opens it: a run that has settled stops
/// there, at its slot's charge.
struct Gate {
    reached: tokio::sync::Notify,
    open: tokio::sync::Semaphore,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            reached: tokio::sync::Notify::new(),
            open: tokio::sync::Semaphore::new(0),
        }
    }
}

impl Gate {
    async fn reached(&self) {
        timeout(WAIT, self.reached.notified())
            .await
            .expect("no charge reached the ledger");
    }
    fn open(&self) {
        self.open
            .add_permits(tokio::sync::Semaphore::MAX_PERMITS / 2);
    }
}

struct GatedLedger(CoreLedger, Arc<Gate>);

impl Ledger for GatedLedger {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>> {
        self.0.reserve(r)
    }
    fn charge(&self, id: RunId, charge: Charge) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            self.1.reached.notify_one();
            let _ = self.1.open.acquire().await;
            self.0.charge(id, charge).await
        })
    }
    fn since(&self, from: jiff::Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>> {
        self.0.since(from)
    }
    fn session_total(&self, session: String) -> BoxFuture<'_, Result<Option<Micros>, LedgerError>> {
        self.0.session_total(session)
    }
}
impl Fixture {
    async fn new(ask: bool, max: u32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (s, k) = seed(
            Store::open(&dir.path().join("private.db")).unwrap(),
            true,
            false,
            ask,
        );
        let claim = owner(&evidence(&s, &k));
        Self::attach(dir, s, claim, max, None).await
    }

    async fn attach(
        dir: tempfile::TempDir,
        s: Store,
        claim: job::Claim,
        max: u32,
        capture: Option<mpsc::Sender<job::Finish>>,
    ) -> Self {
        Self::attach_at(dir, s, claim, max, capture, Restart::at(t(25))).await
    }

    /// The daemon and its wall both starting at `at`.
    async fn attach_at(
        dir: tempfile::TempDir,
        s: Store,
        claim: job::Claim,
        max: u32,
        capture: Option<mpsc::Sender<job::Finish>>,
        Restart {
            at,
            tamper,
            quiet,
            gate,
        }: Restart,
    ) -> Self {
        let k = &claim.key;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (send, calls) = mpsc::channel(5);
        let router = Router::new().route(
            "/v1/requests",
            post(move |body: Bytes| {
                let send = send.clone();
                async move {
                    let (reply, rx) = oneshot::channel();
                    let _ = send.send(Call { body, reply }).await;
                    let (code, body) = rx.await.unwrap_or((StatusCode::BAD_REQUEST, json!({})));
                    (
                        code,
                        [("content-type", "application/json")],
                        body.to_string(),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut hello = s
            .hellos()
            .unwrap()
            .into_iter()
            .find(|r| r.bridge == k.bridge)
            .unwrap()
            .hello;
        hello.base_url = url.parse().unwrap();
        let slack = s
            .hellos()
            .unwrap()
            .into_iter()
            .find(|r| r.bridge.as_str() == "slack")
            .unwrap();
        let (thread, store) = StoreThread::spawn(s, 12).unwrap();
        let clock = Arc::new(ManualTimer::new(at.as_jiff()));
        let changes = Arc::new(Changes::new());
        let supervisor = Arc::new(Supervisor::new(SupervisorConfig {
            daemon_url: url,
            state_root: dir.path().join("bridges"),
            records: dir.path().join("groups"),
            inherited_env: vec![],
            timing: Default::default(),
            clock: clock.clone(),
            changes: changes.clone(),
        }));
        let links = Links::new(
            LinksConfig {
                max_open_requests: max,
                changes: changes.clone(),
                ..Default::default()
            },
            clock.clone(),
            store.clone(),
            Arc::new(StatusBoard::with_changes(changes.clone())),
            supervisor.clone(),
        );
        links.add(&k.bridge, true, true, t(10).as_jiff());
        links.set_token(&k.bridge, Some(Token::generate().unwrap()));
        if !quiet {
            links.hello_accepted(&k.bridge, &hello, Default::default(), t(10).as_jiff());
        }
        if claim.mapping_revision.is_some() {
            let mut local = slack.hello;
            local.base_url = hello.base_url.clone();
            links.add(&slack.bridge, true, true, t(10).as_jiff());
            links.set_token(&slack.bridge, Some(Token::generate().unwrap()));
            links.hello_accepted(&slack.bridge, &local, Default::default(), t(10).as_jiff());
        }
        let mut api = CoreStore::with_changes(store.clone(), changes.clone());
        let (tx, carried) = mpsc::channel(4);
        api.incident_carry = Some(Arc::new(completion::Marks(tx)));
        api.investigations = Some(Arc::new(Writer {
            store: store.clone(),
            changes,
            timer: clock.clone(),
            access: Access::Scripted(links.clone()),
            carry: api.incident_carry.clone(),
            tamper,
        }));
        let api = Arc::new(api);
        let wall = Arc::new(ManualWall::new(at.as_jiff(), jiff::tz::TimeZone::UTC));
        let ledger: Arc<dyn Ledger> = match gate {
            None => Arc::new(CoreLedger::new(store)),
            Some(gate) => Arc::new(GatedLedger(CoreLedger::new(store), gate)),
        };
        let governor = Governor::open(Limits::proposed(), ledger, wall.clone())
            .await
            .unwrap();
        let role = claim.candidate.role;
        let store: Arc<dyn HostStore> = match capture {
            None => api.clone(),
            Some(tx) => Arc::new(MemoryStore::default().with_incidents(Arc::new(
                completion::Capture {
                    writer: api.investigations.clone().unwrap(),
                    wall: wall.clone(),
                    clock: clock.clone(),
                    tx,
                },
            ))),
        };
        let host = Host::open_with_settings(
            Parts {
                store,
                wall,
                launcher: Arc::new(FakeLauncher::new(dir.path())),
                runtime: Arc::new(GovernedRuntime::new(FakeRuntime::new([]), governor)),
                requests: Arc::new(FakeRequests::new(Reasked::Lost)),
                tools: Arc::new(FakeTools::new(MemoryStore::default())),
                permissions: PermissionParts {
                    config: PermissionConfig::new(Duration::from_secs(60)),
                    pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
                    backoff: Default::default(),
                },
            },
            Arc::new(move |_| Some(role.clone())),
        )
        .await
        .unwrap();
        Self {
            dir,
            thread,
            supervisor,
            api,
            host,
            key: claim.key,
            clock,
            links,
            server,
            calls,
            carried,
            source: hello,
        }
    }

    /// The source bridge says hello, as after a restart.
    fn hello(&self) {
        self.links.hello_accepted(
            &self.key.bridge,
            &self.source,
            Default::default(),
            armageddon_core::clock::Clock::now(&*self.clock),
        );
    }
    async fn start(&self) -> HostSessionId {
        timeout(WAIT, self.host.start_incident(self.key.clone()))
            .await
            .unwrap()
            .unwrap()
    }
    async fn next(&mut self) -> Call {
        timeout(WAIT, self.calls.recv())
            .await
            .expect("no search reached the private bridge")
            .unwrap()
    }
    fn count(&self, sql: &str) -> i64 {
        rusqlite::Connection::open(self.dir.path().join("private.db"))
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
    async fn ended(&self) {
        timeout(WAIT, async {
            while self.host.tasks() != (0, 0) {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
    }
    async fn close(self) {
        drop(self.shut().await);
    }
    /// Closes in the daemon's order, the host first, and keeps its folder.
    async fn shut(mut self) -> tempfile::TempDir {
        timeout(WAIT, self.host.close()).await.unwrap();
        self.links.shutdown().await;
        self.server.abort();
        let _ = self.server.await;
        assert!(self.calls.try_recv().is_err());
        drop((self.links, self.api, self.host));
        // Off the runtime: a task that still holds the store can run on and let it go.
        let thread = self.thread;
        timeout(WAIT, tokio::task::spawn_blocking(move || thread.join()))
            .await
            .expect("a task still holds the store")
            .unwrap();
        self.dir
    }
}

#[tokio::test]
async fn permission_and_preapproval_each_send_one_exact_saved_search() {
    for ask in [false, true] {
        let mut f = Fixture::new(ask, 1).await;
        let id = f.start().await;
        if ask {
            let a = timeout(WAIT, async {
                loop {
                    if let SessionState::NeedsYou { ask } =
                        f.api.session(id.clone()).await.unwrap().unwrap().state
                    {
                        break ask.id;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(f.count("SELECT count(*) FROM requests"), 0);
            f.host
                .answer_permission(&a, PermissionChoice::AllowOnce, t(25))
                .await
                .unwrap();
        }
        let post = f.next().await;
        let call = post.call();
        assert_eq!(call.kind.as_str(), "search");
        assert!(
            Value::Object(call.params) == json!({"query":QUERY,"limit":50,"scope":"saved:latency"})
        );
        assert_eq!(call.deadline, t(30));
        f.api.changes.watch_session(&id);
        post.complete();
        f.ended().await;
        assert!(matches!(
            f.api.session(id.clone()).await.unwrap().unwrap().state,
            SessionState::Done { .. }
        ));
        use armageddon_proto::local_api::agents::transcript::EntryWhat;
        let entries = f.api.changes.take_entries(&id).unwrap();
        let mut rows = entries.rows.values().map(|(entry, _)| &entry.what);
        if ask {
            assert!(matches!(rows.next(), Some(EntryWhat::Ask { .. })));
        }
        assert!(
            matches!(rows.next(), Some(EntryWhat::Words { text }) if text.contains("0 samples") && text.contains("unknown"))
        );
        assert!(rows.next().is_none());
        assert!(
            !serde_json::to_string(&entries.rows)
                .unwrap()
                .contains("index=fixture")
        );
        assert_eq!(
            f.count("SELECT count(*) FROM incident_reads WHERE state='ready' AND attempts=1"),
            1
        );
        assert_eq!(
            f.count("SELECT count(*) FROM agent_ledger WHERE usd=0 AND failed=0"),
            1
        );
        assert_eq!(f.start().await, id);
        f.ended().await;
        assert!(f.api.changes.take_entries(&id).is_none());
        assert_eq!(
            f.count("SELECT count(*) FROM agent_entries"),
            1 + i64::from(ask)
        );
        f.close().await;
    }
}

impl Fixture {
    fn held(&self) -> tokio::sync::OwnedSemaphorePermit {
        let p = self.links.action_caller(&self.key.bridge).unwrap().permits;
        let n = u32::try_from(p.available_permits()).unwrap();
        assert!(n > 0);
        p.try_acquire_many_owned(n).unwrap()
    }

    async fn stage(&self, sql: &str) {
        timeout(WAIT, async {
            while self.count(sql) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn push(&self, request: armageddon_proto::RequestId) {
        use crate::agents::tests::drop_waiter;
        let bridge = self.key.bridge.clone();
        let changes = self.api.changes.clone();
        drop_waiter(
            &self.api.store,
            self.api.store.call(move |s| {
                let outcome = serde_json::from_value(json!({"request_id":request,
                "status":"completed","at":t(25),"events":0}))
                .unwrap();
                let (_, receipt) = s.record_outcome_with_changes(
                    &bridge,
                    &outcome,
                    &armageddon_core::store::ResultCheck::None,
                    t(25).as_jiff(),
                )?;
                changes.requests(receipt);
                Ok(())
            }),
        )
        .await;
    }

    async fn backoff(&self, post: Call) {
        let before = self.clock.sleepers();
        post.answer(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":{
            "code":"unavailable","message":QUERY,"retryable":true}}),
        );
        timeout(WAIT, async {
            while self.clock.sleepers() <= before {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
    }

    async fn revoke(&self, notify: bool) {
        let changes = self.api.changes.clone();
        self.api
            .store
            .call(move |s| {
                let mut settings = s.agent_settings().unwrap();
                settings.investigator_ask = vec!["splunk".try_into().unwrap()];
                s.put_agent_settings(
                    &armageddon_proto::local_api::agents::settings::PutAgentSettings { settings },
                )
                .unwrap();
                if notify {
                    changes.recheck_reads();
                }
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn retries_use_identical_bytes_and_exact_ordinals_then_fail_privately() {
    let mut f = Fixture::new(false, 1).await;
    f.start().await;
    let mut post = f.next().await;
    let bytes = post.body.clone();
    for (index, seconds) in [1, 2, 4].into_iter().enumerate() {
        f.backoff(post).await;
        f.api.changes.recheck_reads();
        f.clock
            .advance(Duration::from_secs(seconds) - Duration::from_millis(1));
        assert!(f.calls.try_recv().is_err());
        f.clock.advance(Duration::from_millis(1));
        post = f.next().await;
        assert!(post.body == bytes);
        assert_eq!(
            f.count("SELECT attempts FROM incident_reads"),
            index as i64 + 2
        );
    }
    post.answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error":{
        "code":"unavailable","message":QUERY,"retryable":true}}),
    );
    f.ended().await;
    assert_eq!(
        f.count("SELECT count(*) FROM incident_reads WHERE state='failed' AND attempts=4"),
        1
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM requests WHERE state='failed' AND error NOT LIKE '%fixture%'"
        ),
        1
    );
    f.close().await;
}

#[tokio::test]
async fn first_push_wins_during_http_backoff_or_after_acceptance() {
    for stage in ["http", "backoff", "accepted", "pending"] {
        let mut f = Fixture::new(false, 1).await;
        let id = f.start().await;
        let post = f.next().await;
        let request = post.call().request_id;
        match stage {
            "http" => {}
            "backoff" => f.backoff(post).await,
            _ => {
                post.answer(
                    if stage == "accepted" {
                        StatusCode::ACCEPTED
                    } else {
                        StatusCode::OK
                    },
                    json!({"status":stage}),
                );
                f.stage("SELECT count(*) FROM requests WHERE state='sent'")
                    .await;
            }
        }
        f.push(request.clone()).await;
        f.ended().await;
        f.push(request).await;
        assert!(matches!(
            f.api.session(id).await.unwrap().unwrap().state,
            SessionState::Done { .. }
        ));
        assert_eq!(f.count("SELECT count(*) FROM agent_entries"), 1);
        assert_eq!(
            f.count("SELECT count(*) FROM incident_reads WHERE state='ready' AND attempts=1"),
            1
        );
        assert_eq!(
            f.count("SELECT count(*) FROM agent_ledger WHERE failed=0 AND usd=0"),
            1
        );
        f.close().await;
    }
}

#[tokio::test]
async fn an_open_limit_or_lost_authority_never_permits_a_post() {
    let f = Fixture::new(false, 0).await;
    f.start().await;
    f.ended().await;
    assert_eq!(f.count("SELECT count(*) FROM requests"), 0);
    f.close().await;
    for stop in [
        "revoked", "missed", "retired", "deadline", "stop", "shutdown",
    ] {
        let f = Fixture::new(false, 1).await;
        let mut held = Some(f.held());
        let session = f.start().await;
        f.stage("SELECT count(*) FROM incident_reads WHERE attempts=0")
            .await;
        match stop {
            "revoked" => f.revoke(true).await,
            "missed" => {
                f.revoke(false).await;
                drop(held.take());
            }
            "retired" => f.links.retire_sender(&f.key.bridge),
            "deadline" => f.clock.set(t(30).as_jiff()),
            "stop" => timeout(WAIT, f.host.stop(&session)).await.unwrap().unwrap(),
            _ => timeout(WAIT, f.host.close()).await.unwrap(),
        }
        f.ended().await;
        drop(held);
        assert_eq!(f.count("SELECT attempts FROM incident_reads"), 0, "{stop}");
        // A shutdown leaves the reserved read and its run open for the next start.
        let (failed, open) = if stop == "shutdown" { (0, 1) } else { (1, 0) };
        assert_eq!(
            f.count("SELECT count(*) FROM agent_ledger WHERE failed=1"),
            failed,
            "{stop}"
        );
        assert_eq!(
            f.count("SELECT count(*) FROM agent_ledger WHERE charged_at IS NULL"),
            open,
            "{stop}"
        );
        f.close().await;
    }
}

#[tokio::test]
async fn authority_loss_cancels_backoff_or_an_accepted_wait_without_a_timer_tick() {
    for accepted in [true, false] {
        let mut f = Fixture::new(false, 1).await;
        f.start().await;
        let post = f.next().await;
        let id = post.call().request_id;
        if accepted {
            post.answer(StatusCode::ACCEPTED, json!({"status":"accepted"}));
            f.stage("SELECT count(*) FROM requests WHERE state='sent'")
                .await;
        } else {
            f.backoff(post).await;
        }
        f.revoke(true).await;
        f.ended().await;
        f.clock.advance(Duration::from_secs(4));
        f.push(id).await;
        assert_eq!(
            f.count("SELECT count(*) FROM incident_reads WHERE attempts=1 AND state='stale'"),
            1
        );
        f.close().await;
    }
}

#[tokio::test]
async fn lost_attempt_acknowledgement_does_not_advance_the_local_ordinal() {
    use crate::agents::tests::drop_waiter;
    let mut f = Fixture::new(false, 1).await;
    let session = f.start().await;
    let post = f.next().await;
    let id = post.call().request_id;
    f.backoff(post).await;
    // Simulate the writer committing ordinal two while its waiter leaves.
    // The live transport still has only the first acknowledgement.
    drop_waiter(
        &f.api.store,
        f.api.store.call(move |s| {
            assert!(
                s.attempt_incident_request(&session, &id, 2, t(25), |_| true)
                    .unwrap()
            );
            Ok(())
        }),
    )
    .await;
    assert_eq!(f.count("SELECT attempts FROM incident_reads"), 2);
    f.clock.advance(Duration::from_secs(1));
    f.ended().await;
    assert_eq!(f.count("SELECT attempts FROM incident_reads"), 2);
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE failed=1"),
        1
    );
    f.close().await;
}

#[tokio::test]
async fn an_unmatched_final_and_a_late_success_never_clear_failure() {
    let mut f = Fixture::new(false, 1).await;
    f.start().await;
    let post = f.next().await;
    let request = post.call().request_id;
    post.answer(
        StatusCode::OK,
        json!({"status":"final","outcome":{
        "request_id":"req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q","status":"completed","events":0,"at":t(25)}}),
    );
    f.ended().await;
    f.push(request).await;
    assert_eq!(
        f.count("SELECT count(*) FROM incident_reads WHERE state='failed' AND attempts=1"),
        1
    );
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE failed=1"),
        1
    );
    f.close().await;
}

#[tokio::test]
async fn replacing_the_client_ends_the_original_backoff_immediately() {
    let mut f = Fixture::new(false, 1).await;
    f.start().await;
    let post = f.next().await;
    f.backoff(post).await;
    f.links
        .set_token(&f.key.bridge, Some(Token::generate().unwrap()));
    f.ended().await;
    assert_eq!(f.count("SELECT attempts FROM incident_reads"), 1);
    f.close().await;
}

#[tokio::test]
async fn the_checked_first_push_can_include_the_original_alert_and_a_metric() {
    let mut f = Fixture::new(false, 1).await;
    let id = f.start().await;
    f.api.changes.watch_session(&id);
    let post = f.next().await;
    let request = post.call().request_id;
    post.answer(StatusCode::ACCEPTED, json!({"status":"accepted"}));
    f.stage("SELECT count(*) FROM requests WHERE state='sent'")
        .await;
    let changes = f.api.changes.clone();
    let bridge = f.key.bridge.clone();
    f.api
        .store
        .call(move |s| {
            let rows = [
                json!({"id":"splunk:fired:21","kind":"alert.fired","request_id":request,
            "scope":"saved:latency","subject":"splunk:search:ops/p95","occurred_at":t(21),
            "fields":{"severity":"high","value":910,"threshold":800,"query":"untrusted"}}),
                json!({"id":"splunk:sample:22","kind":"query.result","request_id":request,
                "scope":"saved:latency","subject":"splunk:search:ops/p95","occurred_at":t(22),
                "fields":{"metric":"Latency","value":433,"unit":"%","span_seconds":60}}),
            ]
            .map(|v| serde_json::from_value(v).unwrap());
            let events = s.ingest_events_with_changes(&bridge, &rows, t(25).as_jiff())?;
            assert!(events.response.rejected.is_empty());
            changes.recheck_reads();
            let result = serde_json::from_value(json!({"request_id":request,"status":"completed",
            "at":t(25),"events":2}))
            .unwrap();
            let (_, receipt) = s.record_outcome_with_changes(
                &bridge,
                &result,
                &armageddon_core::store::ResultCheck::None,
                t(25).as_jiff(),
            )?;
            changes.requests(receipt);
            Ok(())
        })
        .await
        .unwrap();
    f.ended().await;
    assert_eq!(f.count("SELECT count(*) FROM incident_hits"), 2);
    let entries = f.api.changes.take_entries(&id).unwrap();
    let text = serde_json::to_string(&entries.rows).unwrap();
    assert!(text.contains("1 sample") && text.contains("433"));
    assert!(!text.contains("untrusted") && !text.contains("index=fixture"));
    assert_eq!(
        f.count("SELECT count(*) FROM incident_reads WHERE state='ready'"),
        1
    );
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE failed=0"),
        1
    );
    f.close().await;
}
