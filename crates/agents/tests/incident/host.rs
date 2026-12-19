//! Private transaction double. Real governor and session/ask rows, no
//! provider, endpoint, transport, repository, or external clock.
use super::*;
use armageddon_agents::{
    AgentRuntime, Budget, Role, RuntimeCaps, RuntimeError, SessionHandle, SessionSpec,
    fake::ManualWall,
    governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger},
    host::{
        Backoff, Host, HostError, HostSessionId, HostStore, Launch, LaunchFor, Launcher, Parts,
        PermissionParts, Reasked, RunOutcome, StoreError, Turn,
        incident::{self as job, *},
        memory::{FakeRequests, FakeTools, MemoryStore},
    },
    mcp::RunRef,
    permissions::{PermissionConfig, PreAllowed},
    playbook::incident::{Channel, Destination, SavedSearch, Unit},
    runtime::BoxFuture,
};
use armageddon_proto::local_api::{
    AgentRole,
    agents::{
        Failure, SessionState,
        asks::{AskState, AskWhat, Call, PermissionChoice},
        settings::{AgentSettings, RoleSettings, TotalSettings},
        transcript::EntryWhat,
    },
};
use jiff::tz::TimeZone;
use std::{
    num::NonZeroU64,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Rows {
    claim: Option<Claim>,
    run: Option<RunRef>,
    reserved: Vec<(String, RequestCall, Timestamp, Window)>,
    dispatches: usize,
    published: Vec<usize>,
    drafts: usize,
    finished: Vec<&'static str>,
}

struct Writer {
    memory: MemoryStore,
    ledger: MemoryLedger,
    wall: Arc<ManualWall>,
    mode: &'static str,
    role: Mutex<Option<RoleSettings>>,
    rows: Mutex<Rows>,
    reached: Notify,
    go: Notify,
    launches: AtomicUsize,
}

fn role() -> RoleSettings {
    RoleSettings {
        role: AgentRole::Investigator,
        model: "configured".try_into().unwrap(),
        at_once: 1,
        per_run_micros: Some(100_000),
        per_day_micros: Some(200_000),
    }
}
fn lost() -> StoreError {
    StoreError::Failed("PRIVATE".into())
}

async fn wait<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap()
}

async fn until(mut check: impl FnMut() -> bool) {
    wait(async {
        while !check() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

impl Writer {
    fn new(mode: &'static str) -> Arc<Self> {
        Arc::new(Self {
            memory: MemoryStore::default(),
            ledger: MemoryLedger::default(),
            wall: Arc::new(ManualWall::new(time(END).into(), TimeZone::UTC)),
            mode,
            role: Mutex::new(Some(role())),
            rows: Mutex::default(),
            reached: Notify::new(),
            go: Notify::new(),
            launches: AtomicUsize::new(0),
        })
    }
    fn now(&self) -> Timestamp {
        self.wall.now().into()
    }
    fn key(&self) -> IncidentKey {
        let row = checkout();
        IncidentKey {
            bridge: row.bridge,
            subject: row.event.subject,
            generation: 17,
        }
    }
    fn observe(&self) -> Incident {
        let mut spans = coverage();
        spans.gaps.clear();
        let mut from = FROM;
        if self.mode == "long" {
            from = "2026-12-15T09:00:00Z";
            spans.timeline[0].from = time(from);
        }
        if self.mode == "endpoint" {
            spans.timeline[1].to = time(AT);
        }
        if self.mode == "gap" {
            spans.timeline[1].from = time("2026-12-15T11:00:00Z");
        }
        observe(
            Trigger {
                coverage_from: time(from),
                ..trigger(&checkout())
            },
            &[],
            &spans,
            self.now(),
            mask,
        )
        .unwrap()
    }
    fn snapshot(&self, c: &Claim) -> Snapshot {
        let ask = self.mode.starts_with("ask");
        let channel = Channel {
            bridge: "slack".try_into().unwrap(),
            registration: [9; 16],
            account: "U0ZZZ".try_into().unwrap(),
            scope: "channel:C0456".try_into().unwrap(),
            to: "slack:channel:C0456".try_into().unwrap(),
        };
        Snapshot {
            session: c.candidate.session.clone(),
            workstream: c.workstream.clone(),
            current: self.observe(),
            settings: AgentSettings {
                revision: c.settings_revision,
                roles: vec![role()],
                total: TotalSettings {
                    at_once: 2,
                    per_day_micros: Some(200_000),
                },
                investigator_ask: if ask {
                    vec![c.source.bridge.clone()]
                } else {
                    vec![]
                },
                triage_timing: Default::default(),
            },
            search: c.mapping_revision.map(|revision| job::Search {
                revision,
                source: c.source.clone(),
                query: QUERY.into(),
                metric: "Checkout p95".into(),
                unit: Unit::Milliseconds,
                channel: (self.mode == "post").then_some(channel),
                request: REQUEST.try_into().unwrap(),
                deadline: time(NOW),
            }),
        }
    }
    async fn open(self: &Arc<Self>) -> Result<(Host, Governor), HostError> {
        let governor = Governor::open(
            Limits::new(Limit::new(2).per_day(0.2))
                .with(Role::Investigator, Limit::new(1).per_day(0.2)),
            Arc::new(self.ledger.clone()),
            self.wall.clone(),
        )
        .await
        .unwrap();
        let store = if self.mode == "absent" {
            self.memory.clone()
        } else {
            self.memory.clone().with_incidents(self.clone())
        };
        let writer = self.clone();
        let parts = Parts {
            store: Arc::new(store),
            runtime: Arc::new(GovernedRuntime::new(
                NoModel(self.clone()),
                governor.clone(),
            )),
            launcher: self.clone(),
            wall: self.wall.clone(),
            tools: Arc::new(FakeTools::new(self.memory.clone())),
            requests: Arc::new(FakeRequests::new(Reasked::Lost)),
            permissions: PermissionParts {
                config: PermissionConfig::new(Duration::from_secs(60)),
                pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
                backoff: Backoff {
                    first: Duration::from_millis(2),
                    most: Duration::from_millis(5),
                },
            },
        };
        let host = Host::open_with_settings(
            parts,
            Arc::new(move |r| {
                assert_eq!(r, Role::Investigator);
                writer.role.lock().unwrap().clone()
            }),
        )
        .await?;
        Ok((host, governor))
    }
    async fn ready(self: &Arc<Self>) -> (Host, HostSessionId) {
        let (host, _) = self.open().await.unwrap();
        let id = wait(host.start_incident(self.key())).await.unwrap();
        (host, id)
    }
    async fn ended(&self, host: &Host) -> SessionState {
        until(|| host.tasks() == (0, 0)).await;
        assert_eq!(self.launches.load(SeqCst), 0);
        assert_eq!(self.memory.sessions().len(), 1);
        self.memory.sessions().remove(0).state
    }
    async fn gate(&self) {
        self.reached.notify_one();
        self.go.notified().await;
    }
}

// Even an attempted launch or acquisition of a generic endpoint fails the test.
impl Launcher for Writer {
    fn launch(&self, _: LaunchFor) -> BoxFuture<'_, Result<Launch, String>> {
        self.launches.fetch_add(1, SeqCst);
        panic!("MCP launch")
    }
}
struct NoModel(Arc<Writer>);
impl AgentRuntime for NoModel {
    fn capabilities(&self) -> RuntimeCaps {
        panic!("runtime capabilities")
    }
    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        self.0.launches.fetch_add(1, SeqCst);
        panic!("model")
    }
    fn resume(&self, s: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        self.start(s)
    }
}

impl IncidentStore for Writer {
    fn claim(&self, key: IncidentKey, candidate: Candidate) -> Write<'_, Claimed> {
        Box::pin(async move {
            assert!(key == self.key());
            let i = self.observe();
            let claim = Claim {
                key,
                candidate,
                workstream: "ws_00000000000000000000000001".try_into().unwrap(),
                source: SavedSearch {
                    bridge: i.bridge().clone(),
                    registration: REG,
                    scope: i.scope().clone(),
                    subject: i.subject().clone(),
                },
                alert: i.alert().clone(),
                settings_revision: 3,
                mapping_revision: (self.mode != "bare").then_some(NonZeroU64::MIN),
            };
            {
                let mut r = self.rows.lock().unwrap();
                if let Some(old) = &r.claim {
                    return Ok(Claimed::Existing(old.candidate.session.clone()));
                }
                self.memory.seed_incident(&claim);
                r.claim = Some(claim.clone());
            }
            if self.mode == "caller" {
                self.gate().await;
            }
            if self.mode == "claim-lost" {
                return Err(lost());
            }
            Ok(Claimed::New(Box::new(claim)))
        })
    }

    fn begin(&self, begin: Begin) -> Write<'_, Option<Snapshot>> {
        Box::pin(async move {
            let Begin { run, record } = begin;
            let c = &run.claim;
            assert!(self.rows.lock().unwrap().claim.as_ref() == Some(c));
            let entries = self.ledger.entries();
            let open = entries
                .iter()
                .find(|e| e.reservation.session.as_deref() == Some(c.candidate.claude.as_str()))
                .unwrap();
            assert_eq!(open.reservation.most, Some(0));
            assert_eq!(open.reservation.role, Role::Investigator);
            assert!(open.charge.is_none());
            assert_eq!(
                run.id.0,
                format!("{}/{}", record.id, open.reservation.id.as_str())
            );
            self.memory
                .start_run(record.id.clone(), run.id.clone(), self.now())
                .await?;
            self.memory.save(record, self.now()).await?;
            self.rows.lock().unwrap().run = Some(run.id);
            if matches!(
                self.mode,
                "begin-lost" | "bad-page" | "bad-run" | "bad-phase"
            ) {
                return Err(lost());
            }
            if self.mode == "begin-stop" {
                self.gate().await;
            }
            let mut s = self.snapshot(c);
            match self.mode {
                "wrong-session" => s.session = "ses_00000000000000000000000009".try_into().unwrap(),
                "lost-route" => s.search = None,
                "disabled" => s.settings.roles[0].at_once = 0,
                "wrong-settings" => s.settings.revision += 1,
                _ => {}
            }
            Ok(Some(s))
        })
    }

    fn reserve(&self, reservation: Reservation) -> Write<'_, Option<Dispatch>> {
        Box::pin(async move {
            let mut s = self.snapshot(&reservation.run().claim);
            let row = self.memory.asks().pop();
            let key = reservation.key().to_owned();
            let saved = row.as_ref().and_then(|r| self.memory.ask_key(&r.id));
            let consent = match row.as_ref() {
                _ if self.mode == "ask-rule" => Consent::Rule,
                Some(row) if self.mode == "ask-wrong" => Consent::You {
                    row,
                    key: "another",
                },
                Some(row) => {
                    assert_eq!(Some(&row.id), reservation.ask());
                    Consent::You {
                        row,
                        key: saved.as_deref().unwrap(),
                    }
                }
                None => Consent::Preallowed,
            };
            match self.mode {
                "ask-replace" => s.search.as_mut().unwrap().source.registration = [4; 16],
                "ask-edit" => s.search.as_mut().unwrap().query = "different".into(),
                "ask-stale" => s.settings.revision += 1,
                _ => {}
            }
            let Some(d) = reservation.authorize(&s, consent) else {
                return Ok(None);
            };
            let a = d.authorized();
            assert_eq!(d.ask(), row.as_ref().map(|r| &r.id));
            assert_eq!(a.call(), &super::Search::new(vec![]).call);
            {
                let mut r = self.rows.lock().unwrap();
                assert!(r.reserved.is_empty());
                r.reserved
                    .push((key, a.call().clone(), a.started_at(), d.window()));
            }
            if self.mode == "reserve-lost" {
                return Err(lost());
            }
            if self.mode == "reserve-stop" {
                self.gate().await;
            }
            Ok(Some(d))
        })
    }

    fn resolve<'a>(&'a self, d: &'a Dispatch) -> Write<'a, bool> {
        Box::pin(async move {
            let mut s = self.snapshot(&d.run().claim);
            assert!(d.current(&s));
            {
                let mut r = self.rows.lock().unwrap();
                assert_eq!(r.reserved[0].0, d.key());
                assert_eq!(&r.reserved[0].1, d.authorized().call());
                assert_eq!(r.dispatches, 0);
                r.dispatches += 1;
            }
            if self.mode == "retry" || self.mode == "retry-drift" {
                // A simulated network failure. The writer still owns the same
                // reservation. Recheck before a second transport attempt.
                let first = d.authorized().call().clone();
                self.wall.set(time(RETURNED).into());
                s = self.snapshot(&d.run().claim);
                if self.mode == "retry-drift" {
                    s.search.as_mut().unwrap().query.push_str(" changed");
                }
                if !d.current(&s) {
                    return Ok(false);
                }
                assert_eq!(d.authorized().call(), &first);
                self.rows.lock().unwrap().dispatches += 1;
            }
            if matches!(self.mode, "held" | "timeout") {
                self.gate().await;
            }
            if self.mode == "uncertain" {
                return Err(lost());
            }
            self.wall.set(time(RETURNED).into());
            Ok(true)
        })
    }

    fn finish(&self, f: Finish) -> Write<'_, ()> {
        Box::pin(async move {
            let Finish {
                claim,
                run,
                mut record,
                outcome,
            } = f;
            let at = self.now();
            assert!(self.rows.lock().unwrap().claim.as_ref() == Some(&claim));
            assert_eq!(run, self.rows.lock().unwrap().run);
            if self.mode == "finish-lost" && !matches!(outcome, Outcome::Interrupted) {
                return Err(lost());
            }
            let label = match outcome {
                Outcome::Observed => "observed",
                Outcome::Denied => "denied",
                Outcome::Expired => "expired",
                Outcome::Interrupted => "interrupted",
                Outcome::Failed => "failed",
                Outcome::Stopped => "stopped",
                Outcome::Searched(d) => {
                    assert!(d.run().claim == claim);
                    let charge = self.ledger.entries().pop().unwrap().charge.unwrap();
                    assert_eq!(charge.usd, 0);
                    assert!(!charge.failed && !charge.estimated);
                    let mut s = self.snapshot(&claim);
                    if self.mode == "late-change" {
                        s.settings.revision += 1;
                    }
                    let mut search = super::Search::new(vec![
                        sample(1, AT, 910.),
                        sample(2, "2026-12-15T11:03:00Z", 905.25),
                    ]);
                    if self.mode == "malformed" {
                        search.outcome.events = 1;
                    }
                    if self.mode == "late" {
                        search.outcome.at = time(NOW);
                    }
                    if self.mode == "edge" {
                        search.hits[1] = sample(2, END, 904.);
                    }
                    let hits = search.hits.iter().map(change).collect::<Vec<_>>();
                    let hello = serde_json::from_value(super::draft::slack()).unwrap();
                    let destination =
                        s.search
                            .as_ref()
                            .and_then(|p| p.channel.as_ref())
                            .map(|c| Destination {
                                bridge: &c.bridge,
                                registration: &c.registration,
                                enabled: true,
                                hello: &hello,
                            });
                    if let Some(i) = d.settle(&s, search.checked(&hits), destination) {
                        let mut r = self.rows.lock().unwrap();
                        r.published.push(i.report.samples.len());
                        if let Some(d) = i.draft {
                            assert_eq!(d.unwrap().payload.to.as_str(), "slack:channel:C0456");
                            r.drafts += 1;
                        }
                        "searched"
                    } else {
                        record.state = SessionState::Failed {
                            why: Failure::Interrupted,
                            retry: false,
                        };
                        "rejected"
                    }
                }
            };
            if run.is_some() {
                let ended = match record.state {
                    SessionState::Stopped => RunOutcome::Stopped,
                    SessionState::Failed { .. } => RunOutcome::Failed,
                    _ => RunOutcome::Rested,
                };
                self.memory
                    .end_run(record.id.clone(), ended, at, Some(record.clone()))
                    .await?;
            } else {
                self.memory.save(record.clone(), at).await?;
            }
            for row in self.memory.asks() {
                assert!(!row.needs_you);
                self.memory
                    .append(
                        record.id.clone(),
                        row.asked_at,
                        EntryWhat::Ask { ask: Box::new(row) },
                    )
                    .await?;
            }
            self.rows.lock().unwrap().finished.push(label);
            if self.mode == "committed-lost" {
                return Err(lost());
            }
            Ok(())
        })
    }

    fn pending(&self, after: Option<HostSessionId>, limit: usize) -> Write<'_, Vec<Pending>> {
        Box::pin(async move {
            assert!((1..=16).contains(&limit));
            let rows = self.rows.lock().unwrap();
            let Some(c) = rows.claim.clone() else {
                return Ok(vec![]);
            };
            if !rows.finished.is_empty() || after.is_some() {
                return Ok(vec![]);
            }
            let mut record = self.memory.record(&c.candidate.session).unwrap();
            let mut run = rows.run.clone();
            match self.mode {
                "bad-page" => record.setup.first.kind = armageddon_agents::host::TurnKind::First,
                "bad-phase" => run = None,
                "bad-run" => run = Some(RunRef("other/session".into())),
                _ => {}
            }
            Ok(vec![Pending {
                record,
                claim: c,
                run,
                waiting: self
                    .memory
                    .asks()
                    .into_iter()
                    .find(|a| a.needs_you)
                    .map(Box::new),
            }])
        })
    }
}

#[tokio::test]
async fn observed_even_without_a_search_and_no_generic_session_reentry() {
    let w = Writer::new("bare");
    let (host, id) = w.ready().await;
    assert_eq!(
        w.ended(&host).await,
        SessionState::Done {
            summary: Some("Alert observed. No search configured.".into())
        }
    );
    let record = w.memory.record(&id).unwrap();
    assert_eq!(record.setup.role, Role::Investigator);
    assert!(!record.claude_started && record.setup.workstream.is_some());
    assert_eq!(record.cost_micros, Some(0));
    assert!(host.start(record.setup).await.is_err());
    assert!(host.message(&id, "new input").await.is_err());
    assert!(host.retry(&id).await.is_err());
    assert!(host.open_live(&id).await.is_err());
    assert!(host.more(&id, Turn::more("more"), 2).await.is_err());
    assert!(w.memory.entries(&id).is_empty());
    assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
    host.close().await;
    assert_eq!(w.memory.runs().len(), 1);
    assert_eq!(w.ledger.entries().len(), 1);
    assert_eq!(w.ledger.entries()[0].charge.as_ref().unwrap().usd, 0);
    let r = w.rows.lock().unwrap();
    assert_eq!(r.finished, ["observed"]);
    assert!(r.reserved.is_empty());
}

#[tokio::test]
async fn one_frozen_window_and_one_zero_cost_search_with_or_without_a_route() {
    for (mode, from) in [
        ("post", FROM),
        ("long", "2026-12-15T10:45:00Z"),
        ("gap", "2026-12-15T11:00:00Z"),
    ] {
        let w = Writer::new(mode);
        let (host, id) = w.ready().await;
        assert!(matches!(w.ended(&host).await, SessionState::Done { .. }));
        assert!(w.memory.asks().is_empty());
        assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
        host.close().await;
        let r = w.rows.lock().unwrap();
        assert_eq!(r.reserved.len(), 1);
        assert_eq!(r.reserved[0].3, Window::new(time(from), time(END)).unwrap());
        assert_eq!(r.dispatches, 1);
        assert_eq!(r.published, [2]);
        assert_eq!(r.drafts, usize::from(mode == "post"));
    }
}

#[tokio::test]
async fn asks_for_the_exact_call_and_requires_a_human_once() {
    for mode in [
        "ask",
        "ask-deny",
        "ask-rule",
        "ask-wrong",
        "ask-edit",
        "ask-stale",
        "ask-replace",
    ] {
        let w = Writer::new(mode);
        let (host, id) = w.ready().await;
        until(|| !w.memory.asks().is_empty()).await;
        let row = w.memory.asks().pop().unwrap();
        assert_eq!(row.session, id);
        assert!(row.needs_you);
        let AskWhat::Permission(p) = row.what else {
            panic!()
        };
        assert!(p.always_allow.is_none());
        let Call::Bridge {
            bridge,
            params,
            why,
            ..
        } = p.call
        else {
            panic!()
        };
        assert_eq!(bridge.as_str(), "splunk");
        assert_eq!(
            serde_json::from_str::<Value>(&params).unwrap(),
            json!({"limit":50,"query":QUERY,"scope":"saved:checkout-p95"})
        );
        assert!(why.text.contains("60 seconds"));
        assert!(
            host.answer_permission(&row.id, PermissionChoice::AlwaysAllow, w.now())
                .await
                .is_err()
        );
        assert!(
            host.answer_permission(&row.id, PermissionChoice::AllowOnce, time(NOW))
                .await
                .is_err()
        );
        assert!(host.message(&id, "run").await.is_err());
        assert!(w.rows.lock().unwrap().reserved.is_empty());
        let choice = if mode == "ask-deny" {
            PermissionChoice::Deny
        } else {
            PermissionChoice::AllowOnce
        };
        host.answer_permission(&row.id, choice, w.now())
            .await
            .unwrap();
        let state = w.ended(&host).await;
        assert!(
            host.answer_permission(&row.id, PermissionChoice::AllowOnce, w.now())
                .await
                .is_err()
        );
        assert_eq!(w.memory.entries(&id).len(), 1);
        assert!(w.memory.rules().is_empty());
        let r = w.rows.lock().unwrap();
        assert_eq!(r.dispatches, usize::from(mode == "ask"), "{mode}");
        assert_eq!(r.reserved.len(), r.dispatches);
        assert_eq!(
            matches!(state, SessionState::Done { .. }),
            matches!(mode, "ask" | "ask-deny")
        );
    }
}

#[tokio::test]
async fn invalid_or_ambiguous_transitions_never_publish_or_replay() {
    for mode in [
        "wrong-session",
        "lost-route",
        "disabled",
        "wrong-settings",
        "endpoint",
        "reserve-lost",
        "uncertain",
        "malformed",
        "late",
        "edge",
        "late-change",
        "ledger",
        "no-ledger",
    ] {
        let w = Writer::new(mode);
        w.ledger.fail_charge(mode == "ledger");
        w.ledger.fail_reserve(mode == "no-ledger");
        let (host, id) = w.ready().await;
        assert!(
            matches!(
                w.ended(&host).await,
                SessionState::Failed { retry: false, .. }
            ),
            "{mode}"
        );
        assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
        host.close().await;
        let r = w.rows.lock().unwrap();
        assert!(r.published.is_empty(), "{mode}");
        let dispatched = matches!(
            mode,
            "uncertain" | "malformed" | "late" | "edge" | "late-change" | "ledger"
        );
        assert_eq!(r.dispatches, usize::from(dispatched), "{mode}");
        assert_eq!(
            r.reserved.len(),
            usize::from(dispatched || mode == "reserve-lost")
        );
    }
}

#[tokio::test]
async fn caller_loss_cannot_release_the_claim() {
    let w = Writer::new("caller");
    let (host, _) = w.open().await.unwrap();
    let task = tokio::spawn({
        let h = host.clone();
        let k = w.key();
        async move { h.start_incident(k).await }
    });
    wait(w.reached.notified()).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let id = host.start_incident(w.key()).await.unwrap();
    w.go.notify_one();
    assert!(matches!(w.ended(&host).await, SessionState::Done { .. }));
    assert_eq!(id, w.memory.sessions()[0].id);
    assert_eq!(w.rows.lock().unwrap().dispatches, 1);
}

#[tokio::test]
async fn stop_drains_begin_and_reserve_before_any_delivery() {
    for mode in ["begin-stop", "reserve-stop", "held"] {
        let w = Writer::new(mode);
        let (host, id) = w.ready().await;
        wait(w.reached.notified()).await;
        let (result, ()) =
            tokio::join!(biased;host.stop(&id),async{if mode!="held"{w.go.notify_one();}});
        result.unwrap();
        assert_eq!(w.ended(&host).await, SessionState::Stopped);
        assert_eq!(
            w.rows.lock().unwrap().dispatches,
            usize::from(mode == "held")
        );
        assert!(w.rows.lock().unwrap().published.is_empty());
        assert!(w.memory.runs()[0].ended_at.is_some());
        assert!(w.ledger.entries()[0].charge.is_some());
    }
}

#[tokio::test]
async fn stopping_or_expiring_the_prompt_closes_the_ordinary_ask() {
    for expire in [false, true] {
        let w = Writer::new("ask");
        let (host, id) = w.ready().await;
        until(|| !w.memory.asks().is_empty()).await;
        if expire {
            w.wall.set(time(NOW).into());
        } else {
            host.stop(&id).await.unwrap();
        }
        w.ended(&host).await;
        let row = w.memory.asks().pop().unwrap();
        if expire {
            assert!(matches!(row.state, AskState::Expired { .. }));
        } else {
            assert!(matches!(row.state, AskState::Withdrawn { .. }));
        }
        assert!(
            host.answer_permission(&row.id, PermissionChoice::AllowOnce, w.now())
                .await
                .is_err()
        );
        assert!(w.rows.lock().unwrap().reserved.is_empty());
        assert!(w.memory.rules().is_empty());
    }
}

#[tokio::test]
async fn role_and_total_capacity_gate_even_a_bare_investigation() {
    for mode in ["role", "total", "stop", "off", "settings"] {
        let w = Writer::new("bare");
        let (host, g) = w.open().await.unwrap();
        let budget = Some(Budget::fixed(0.01));
        let mut held = vec![];
        if mode == "total" {
            for _ in 0..2 {
                held.push(g.permit(Role::Drafter, budget).await.unwrap());
            }
        } else {
            held.push(g.permit(Role::Investigator, budget).await.unwrap());
        }
        let id = host.start_incident(w.key()).await.unwrap();
        let rec = w.memory.record(&id).unwrap();
        until(|| g.waiting(rec.claude.as_str()).is_some()).await;
        assert!(w.memory.runs().is_empty());
        match mode {
            "stop" => host.stop(&id).await.unwrap(),
            "off" => {
                g.set_limits(Limits::new(Limit::new(2)).with(Role::Investigator, Limit::new(0)))
            }
            "settings" => *w.role.lock().unwrap() = None,
            _ => {}
        }
        drop(held);
        let state = w.ended(&host).await;
        match mode {
            "role" | "total" => assert!(matches!(state, SessionState::Done { .. })),
            "stop" => assert_eq!(state, SessionState::Stopped),
            _ => assert!(matches!(state, SessionState::Failed { retry: false, .. })),
        }
        assert_eq!(
            w.memory.runs().len(),
            usize::from(matches!(mode, "role" | "total"))
        );
    }
}

#[tokio::test]
async fn only_transport_can_retry_the_identical_reservation_while_current() {
    for mode in ["retry", "retry-drift"] {
        let w = Writer::new(mode);
        let (host, _) = w.ready().await;
        let state = w.ended(&host).await;
        assert_eq!(w.ledger.entries().len(), 1);
        assert_eq!(w.memory.runs().len(), 1);
        let r = w.rows.lock().unwrap();
        assert_eq!(r.reserved.len(), 1);
        if mode == "retry" {
            assert!(matches!(state, SessionState::Done { .. }));
            assert_eq!(r.dispatches, 2);
            assert_eq!(r.published, [2]);
        } else {
            assert!(matches!(state, SessionState::Failed { retry: false, .. }));
            assert_eq!(r.dispatches, 1);
            assert!(r.published.is_empty());
        }
    }
}

#[tokio::test]
async fn a_search_held_past_its_deadline_cannot_publish_or_start_again() {
    let w = Writer::new("timeout");
    let (host, id) = w.ready().await;
    wait(w.reached.notified()).await;
    w.wall.set(time(NOW).into());
    assert!(matches!(
        w.ended(&host).await,
        SessionState::Failed { retry: false, .. }
    ));
    assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
    host.close().await;
    let r = w.rows.lock().unwrap();
    assert!(r.published.is_empty());
    assert_eq!(r.dispatches, 1);
    assert_eq!(r.reserved.len(), 1);
}

#[tokio::test]
async fn an_unacknowledged_claim_is_interrupted_without_a_run_on_restart() {
    let w = Writer::new("claim-lost");
    let (host, _) = w.open().await.unwrap();
    assert!(host.start_incident(w.key()).await.is_err());
    wait(host.close()).await;
    let id = w.memory.sessions().pop().unwrap().id;
    let (host, _) = w.open().await.unwrap();
    assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
    assert_eq!(
        w.ended(&host).await,
        SessionState::Failed {
            why: Failure::Interrupted,
            retry: false
        }
    );
    assert!(w.memory.runs().is_empty());
    assert!(w.ledger.entries().is_empty());
    assert!(w.rows.lock().unwrap().reserved.is_empty());
}

#[tokio::test]
async fn failed_permission_writes_close_the_run_without_a_dispatch() {
    for call in ["ask", "answer_ask", "expire_ask"] {
        let w = Writer::new("ask");
        w.memory.refuse_next(call, 1);
        let (host, _) = w.ready().await;
        if call != "ask" {
            until(|| !w.memory.asks().is_empty()).await;
            let row = w.memory.asks().pop().unwrap();
            if call == "answer_ask" {
                assert!(
                    host.answer_permission(&row.id, PermissionChoice::AllowOnce, w.now())
                        .await
                        .is_err()
                );
            } else {
                w.wall.set(time(NOW).into());
            }
        }
        assert!(
            matches!(
                w.ended(&host).await,
                SessionState::Failed { retry: false, .. }
            ),
            "{call}"
        );
        assert!(w.memory.asks().iter().all(|row| !row.needs_you));
        assert!(w.memory.runs()[0].ended_at.is_some());
        assert!(w.rows.lock().unwrap().reserved.is_empty());
        assert!(w.ledger.entries()[0].charge.as_ref().unwrap().failed);
    }
}

#[tokio::test]
async fn restart_closes_uncertain_ownership_before_generic_recovery() {
    for mode in [
        "begin-lost",
        "finish-lost",
        "committed-lost",
        "held",
        "bad-run",
        "bad-phase",
        "bad-page",
    ] {
        let w = Writer::new(mode);
        let (host, id) = w.ready().await;
        if mode == "held" {
            wait(w.reached.notified()).await;
        } else {
            until(|| host.tasks() == (0, 0)).await;
        }
        wait(host.close()).await;
        let calls = w.rows.lock().unwrap().dispatches;
        let reopened = w.open().await;
        if mode.starts_with("bad-") {
            assert!(reopened.is_err(), "{mode}");
            assert!(w.rows.lock().unwrap().finished.is_empty());
            continue;
        }
        let (host, _) = reopened.unwrap();
        assert_eq!(host.start_incident(w.key()).await.unwrap(), id);
        let state = w.ended(&host).await;
        if mode == "committed-lost" {
            assert!(matches!(state, SessionState::Done { .. }));
            assert_eq!(w.rows.lock().unwrap().published, [2]);
        } else {
            assert_eq!(
                state,
                SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: false
                },
                "{mode}"
            );
            assert!(w.rows.lock().unwrap().published.is_empty());
        }
        assert!(host.retry(&id).await.is_err());
        assert!(host.message(&id, "try again").await.is_err());
        host.close().await;
        assert_eq!(w.rows.lock().unwrap().dispatches, calls);
        assert_eq!(w.rows.lock().unwrap().finished.len(), 1);
        assert_eq!(w.memory.runs().len(), 1);
        assert!(w.memory.runs()[0].ended_at.is_some());
        assert_eq!(w.launches.load(SeqCst), 0);
    }
}

#[tokio::test]
async fn missing_store_or_role_never_falls_back_to_a_model() {
    for mode in ["absent", "disabled"] {
        let w = Writer::new(mode);
        let (host, _) = w.open().await.unwrap();
        if mode == "disabled" {
            w.role.lock().unwrap().as_mut().unwrap().at_once = 0;
        }
        assert!(host.start_incident(w.key()).await.is_err());
        assert!(w.memory.sessions().is_empty());
        assert!(w.ledger.entries().is_empty());
        assert_eq!(w.launches.load(SeqCst), 0);
    }
}

#[path = "host/session.rs"]
mod session;
