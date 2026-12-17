//! The entire backend is a pair of private channels. No command is executed.
#![allow(clippy::panic)]
use super::*;
use armageddon_agents::{
    AgentEvent as Event, AgentRuntime, Budget, Role, RunResult, RuntimeCaps, RuntimeError,
    SessionHandle, SessionId, SessionSpec,
    fake::{FakeRuntime, ManualWall},
    governor::{Admit, Admitted, GovernedRuntime, Governor, Limits, MemoryLedger, RunId, Ticket},
    playbook::coder::{
        driver::{Driver, End, Error as Failure, Waiter},
        plan::Coverage,
        result::{self, Assessment, Current, Editor, NoReport, Run},
    },
    runtime::{AdmittedCoder, BoxFuture, Command as Control},
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

pub(super) async fn wait<T>(f: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(8), f).await.unwrap()
}

pub(super) struct Script(pub(super) mpsc::Sender<Peer>);

pub(super) struct Peer {
    pub(super) spec: AdmittedCoder,
    pub(super) commands: mpsc::Receiver<Control>,
    events: mpsc::Sender<Event>,
}

impl AgentRuntime for Script {
    fn admitted_coder(&self, spec: AdmittedCoder) -> Option<SessionHandle> {
        let (tx, commands) = mpsc::channel(8);
        let (events, rx) = mpsc::channel(16);
        self.0
            .try_send(Peer {
                spec,
                commands,
                events,
            })
            .ok()?;
        Some(SessionHandle::new(tx, rx, Some(std::process::id()), None))
    }
    fn capabilities(&self) -> RuntimeCaps {
        FakeRuntime::new([]).capabilities()
    }
    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("ordinary launch")
    }
    fn resume(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("resume")
    }
}

struct Case {
    f: Repo,
    receipt: Receipt,
    ticket: Ticket,
    ledger: MemoryLedger,
    driver: Driver,
}

impl Case {
    async fn new() -> Self {
        let f = Repo::new();
        let receipt = f.create().await.unwrap();
        Self {
            f,
            receipt,
            ticket: Ticket {
                role: Role::Coder,
                session: SessionId::random(),
                resumed: false,
                budget: Some(Budget::fixed(0.25)),
            },
            ledger: MemoryLedger::default(),
            driver: Driver::default(),
        }
    }

    async fn admit(&self, backend: impl AgentRuntime + 'static, ticket: Ticket) -> Admitted {
        let governor = Governor::open(
            Limits::proposed(),
            Arc::new(self.ledger.clone()),
            Arc::new(ManualWall::new(
                "2026-01-01T00:00:00Z".parse().unwrap(),
                jiff::tz::TimeZone::UTC,
            )),
        )
        .await
        .unwrap();
        wait(GovernedRuntime::new(backend, governor).admit(ticket))
            .await
            .unwrap()
    }

    fn current<'a>(&'a self, id: &'a RunId) -> Current<'a> {
        Current {
            root: &self.f.root,
            git: Path::new(GIT),
            source: &self.f.source,
            binding: self.f.binding(),
            receipt: &self.receipt,
            run: id,
        }
    }
    fn bind(&self, id: &RunId) -> (Run, Editor) {
        let c = self.current(id);
        let lease = self
            .receipt
            .acquire(
                c.root,
                c.source,
                c.binding,
                RunRef(format!("{}/{}", c.binding.setup.session, id.as_str())),
            )
            .unwrap();
        result::bind(Repo::plan(&self.f.source.current), lease, c).unwrap()
    }

    fn locked(&self, id: &RunId) {
        assert!(self.driver.outstanding(id));
        assert_eq!(
            self.receipt
                .recover(&self.f.root, &self.f.source, self.f.binding())
                .err(),
            Some(Error::Busy)
        );
        assert!(self.ledger.entries()[0].charge.is_none());
    }

    async fn start(&self) -> Active {
        let (tx, mut rx) = mpsc::channel(1);
        let a = self.admit(Script(tx), self.ticket.clone()).await;
        let id = a.run().unwrap().clone();
        let (run, editor) = self.bind(&id);
        let prompt = editor.prompt().user().to_owned();
        let system = editor.prompt().system().to_owned();
        let report = json!({
            "task":editor.prompt().nonce(), "change":"changed", "summary":"A local edit.",
            "checks":[{"kind":"tests", "outcome":"passed"}]
        })
        .to_string();
        let (stop, signal) = oneshot::channel();
        let waiter = self
            .driver
            .start(
                a,
                self.ticket.session.clone(),
                editor,
                self.current(&id),
                self.f.root.with_file_name("claude-tmp").join("run"),
                signal,
            )
            .unwrap();
        let mut peer = rx.try_recv().unwrap();
        assert_eq!(peer.spec.ticket(), &self.ticket);
        assert_eq!(peer.spec.model(), "chosen");
        assert_eq!(peer.spec.cwd(), self.f.dir().join("tree"));
        assert_eq!(peer.spec.system(), system);
        let Control::Send(input, ack) = wait(peer.commands.recv()).await.unwrap() else {
            panic!("expected one turn");
        };
        assert!(input == prompt);
        ack.send(Ok(())).unwrap();
        Active {
            id,
            peer,
            stop,
            waiter,
            run,
            report,
        }
    }
}

struct Active {
    id: RunId,
    peer: Peer,
    stop: oneshot::Sender<()>,
    waiter: Waiter,
    run: Run,
    report: String,
}

impl Peer {
    fn emit(&self, event: Event) {
        self.events.try_send(event).unwrap();
    }
    fn init(&self) -> Event {
        Event::Init {
            session_id: self.spec.ticket().session.to_string(),
            model: "chosen".into(),
            tools: ["Read", "Grep", "Glob", "Edit", "Write", "Bash"]
                .into_iter()
                .map(String::from)
                .collect(),
            mcp_servers: vec![],
            version: "script".into(),
        }
    }
    fn result(&self, body: &str) -> RunResult {
        RunResult {
            subtype: "success".into(),
            session_id: Some(self.spec.ticket().session.to_string()),
            result: Some(body.to_owned()),
            cost_usd: Some(0.015),
            ..RunResult::default()
        }
    }
    pub(super) fn leader(&self) {
        self.emit(Event::Exited {
            code: Some(0),
            signal: None,
        });
    }
    pub(super) async fn report(&mut self, text: &str) {
        self.emit(self.init());
        self.emit(Event::Result(self.result(text)));
        let Control::CloseInput(ack) = wait(self.commands.recv()).await.unwrap() else {
            panic!("expected stdin closure");
        };
        ack.send(Ok(())).unwrap();
    }
    pub(super) async fn stopped(&mut self) {
        assert!(matches!(
            wait(self.commands.recv()).await,
            Some(Control::Interrupt(_))
        ));
        let Some(Control::Stop(ack)) = wait(self.commands.recv()).await else {
            panic!("expected Stop, never a grant or a second prompt");
        };
        let _ = ack.send(Ok(()));
    }
}

#[tokio::test]
async fn only_the_admitted_native_session_and_fresh_editor_can_start() {
    for drift in [
        "role", "resume", "budget", "native", "ledger", "checkout", "disabled", "stop",
    ] {
        let c = Case::new().await;
        let mut t = c.ticket.clone();
        match drift {
            "role" => t.role = Role::Reviewer,
            "resume" => t.resumed = true,
            "budget" => t.budget = None,
            "native" => t.session = SessionId::random(),
            _ => {}
        }
        let (tx, mut rx) = mpsc::channel(1);
        let a = c.admit(Script(tx), t).await;
        let id = if drift == "ledger" {
            RunId::random()
        } else {
            a.run().unwrap().clone()
        };
        let (_run, editor) = c.bind(&id);
        let (stop, signal) = oneshot::channel();
        let mut source = c.f.source.clone();
        match drift {
            "checkout" => fs::write(editor.cwd().join("plain"), "earlier edit").unwrap(),
            "disabled" => source.current.opted_in = false,
            "stop" => stop.send(()).unwrap(),
            _ => {}
        }
        let current = Current {
            source: &source,
            ..c.current(&id)
        };
        assert_eq!(
            c.driver
                .start(
                    a,
                    c.ticket.session.clone(),
                    editor,
                    current,
                    c.f.root.with_file_name("claude-tmp").join("run"),
                    signal
                )
                .err(),
            Some(Failure::Refused),
            "{drift}"
        );
        assert!(rx.try_recv().is_err());
        assert!(!c.driver.outstanding(&id));
    }
}

#[tokio::test]
async fn the_default_runtime_refuses_without_a_generic_launch_or_charge() {
    let c = Case::new().await;
    let fake = FakeRuntime::new([]);
    let record = fake.record();
    let a = c.admit(fake, c.ticket.clone()).await;
    let id = a.run().unwrap().clone();
    let (run, editor) = c.bind(&id);
    let (_stop, signal) = oneshot::channel();
    assert_eq!(
        c.driver
            .start(
                a,
                c.ticket.session.clone(),
                editor,
                c.current(&id),
                c.f.root.with_file_name("claude-tmp").join("run"),
                signal
            )
            .err(),
        Some(Failure::Refused)
    );
    assert!(record.actions().is_empty());
    assert_eq!(
        run.finish(c.current(&id)).await.err(),
        Some(result::Error::Unconfirmed)
    );
    wait(async {
        while c.ledger.entries()[0].charge.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(c.ledger.entries()[0].charge.unwrap().usd, 0);
}

#[tokio::test]
async fn only_a_settled_and_fully_exited_script_can_report_unverified_checks() {
    let c = Case::new().await;
    let mut a = c.start().await;
    fs::write(a.peer.spec.cwd().join("plain"), "private edit").unwrap();
    a.peer.report(&a.report).await;
    a.peer.leader();
    tokio::task::yield_now().await;
    c.locked(&a.id);
    a.peer.spec.writers_gone();
    assert_eq!(wait(a.waiter.wait()).await, Ok(End::Reported));
    assert_eq!(c.ledger.charges()[&a.id], 1);
    assert_eq!(c.ledger.entries()[0].charge.unwrap().usd, 15000);
    let review = a.run.finish(c.current(&a.id)).await.unwrap();
    assert_eq!(review.assessment(), Assessment::Edits);
    assert_eq!(
        review.claim().unwrap().coverage,
        Coverage::PartialUnverified
    );
    assert_eq!(review.observed().unwrap().files()[0].path, "plain");
}

#[tokio::test]
async fn a_ledger_failure_withholds_the_review_after_confirmed_exit() {
    let c = Case::new().await;
    let mut a = c.start().await;
    c.ledger.fail_charge(true);
    fs::write(a.peer.spec.cwd().join("plain"), "keep").unwrap();
    a.peer.report(&a.report).await;
    a.peer.leader();
    a.peer.spec.writers_gone();
    assert_eq!(wait(a.waiter.wait()).await, Err(Failure::Settlement));
    assert_eq!(
        a.run.finish(c.current(&a.id)).await.err(),
        Some(result::Error::Unconfirmed)
    );
    assert!(c.ledger.entries()[0].charge.is_none());
    assert!(!c.driver.outstanding(&a.id));
    let p = c
        .receipt
        .recover(&c.f.root, &c.f.source, c.f.binding())
        .unwrap();
    assert_eq!(fs::read(p.cwd().join("plain")).unwrap(), b"keep");
}

#[tokio::test]
async fn stop_and_waiter_loss_cannot_release_an_active_writer() {
    for cancelled in [false, true] {
        let c = Case::new().await;
        let mut a = c.start().await;
        let mut waiter = Some(a.waiter);
        if cancelled {
            drop(waiter.take());
        } else {
            a.stop.send(()).unwrap();
        }
        a.peer.stopped().await;
        c.locked(&a.id);
        a.peer.leader();
        tokio::task::yield_now().await;
        c.locked(&a.id);
        fs::write(a.peer.spec.cwd().join("plain"), "last edit").unwrap();
        a.peer.spec.writers_gone();
        if let Some(w) = waiter {
            assert_eq!(wait(w.wait()).await, Ok(End::Stopped));
        } else {
            wait(async {
                while c.ledger.charges().is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await;
        }
        let review = a.run.finish(c.current(&a.id)).await.unwrap();
        assert_eq!(review.claim().err(), Some(NoReport::Stopped));
        assert_eq!(review.assessment(), Assessment::NoReport { edits: true });
        assert_eq!(c.ledger.charges()[&a.id], 1);
    }
}

#[tokio::test]
async fn a_missing_or_late_confirmation_keeps_the_run_outstanding_without_proof() {
    for missing in ["confirmation", "exit", "timeout"] {
        let c = Case::new().await;
        let mut a = c.start().await;
        a.peer.report(&a.report).await;
        let mut proof = Some(a.peer.spec);
        match missing {
            "exit" => {
                proof.take().unwrap().writers_gone();
                drop(a.peer.events);
            }
            _ => {
                a.peer
                    .events
                    .try_send(Event::Exited {
                        code: Some(0),
                        signal: None,
                    })
                    .unwrap();
                if missing == "confirmation" {
                    drop(proof.take());
                } else {
                    tokio::time::pause();
                }
            }
        }
        assert_eq!(
            timeout(Duration::from_secs(12), a.waiter.wait())
                .await
                .unwrap(),
            Err(Failure::Uncertain),
            "{missing}"
        );
        if let Some(late) = proof {
            tokio::time::resume();
            late.writers_gone();
        }
        assert_eq!(
            a.run.finish(c.current(&a.id)).await.err(),
            Some(result::Error::Unconfirmed)
        );
        c.locked(&a.id);
    }
}

#[tokio::test]
async fn permission_or_partial_events_and_bad_results_cannot_supply_a_report() {
    for fault in [
        "permission",
        "delta",
        "diagnostic",
        "sandbox",
        "init",
        "tools",
        "model",
        "session",
        "startup",
        "oversize",
        "duplicate",
    ] {
        let c = Case::new().await;
        let mut a = c.start().await;
        let p = &mut a.peer;
        let mut init = p.init();
        if let Event::Init {
            session_id,
            tools,
            model,
            ..
        } = &mut init
        {
            match fault {
                "init" => *session_id = SessionId::random().to_string(),
                "tools" => tools.push("mcp__armageddon__propose_action".into()),
                "model" => *model = "other".into(),
                _ => {}
            }
        }
        p.emit(init);
        let mut r = p.result(&a.report);
        match fault {
            "permission" => p.emit(Event::PermissionRequest(
                armageddon_agents::PermissionRequest {
                    request_id: armageddon_agents::RequestId("one".into()),
                    tool_use_id: None,
                    tool_name: "Bash".into(),
                    display_name: None,
                    input: json!({}),
                    blocked_path: None,
                    reason: None,
                    reason_type: None,
                },
            )),
            // The runtime answers every ask: one that reaches the driver fails it.
            "delta" => p.emit(Event::TextDelta { text: "x".into() }),
            "diagnostic" => p.emit(Event::Diagnostic { line: "x".into() }),
            "session" => r.session_id = Some(SessionId::random().to_string()),
            "sandbox" => r.startup_failure_reason = Some("sandbox_required_unavailable".into()),
            "startup" => r.startup_failure_reason = Some("other_reason".into()),
            "oversize" => r.result = Some("x".repeat(8193)),
            "duplicate" => {
                p.emit(Event::Result(r.clone()));
                let Some(Control::CloseInput(ack)) = wait(p.commands.recv()).await else {
                    panic!("missing close");
                };
                ack.send(Ok(())).unwrap();
            }
            _ => {}
        }
        p.emit(Event::Result(r));
        p.stopped().await;
        p.leader();
        a.peer.spec.writers_gone();
        // A host without the sandbox has an end of its own, with no report.
        let end = if fault == "sandbox" {
            End::Unavailable
        } else {
            End::Failed
        };
        assert_eq!(wait(a.waiter.wait()).await, Ok(end), "{fault}");
        let review = a.run.finish(c.current(&a.id)).await.unwrap();
        assert_eq!(review.claim().err(), Some(NoReport::Failed));
    }
}

#[tokio::test]
async fn a_real_turns_tool_work_between_init_and_result_is_part_of_it() {
    let c = Case::new().await;
    let mut a = c.start().await;
    fs::write(a.peer.spec.cwd().join("plain"), "private edit").unwrap();
    let p = &mut a.peer;
    p.emit(p.init());
    p.emit(Event::Text {
        text: "Looking.".into(),
    });
    p.emit(Event::ToolCall {
        id: "t".into(),
        name: "Edit".into(),
        input: json!({"file_path": "plain"}),
    });
    p.emit(Event::ToolResult {
        tool_use_id: "t".into(),
        content: json!("ok"),
        is_error: false,
    });
    p.emit(Event::PermissionCancelled {
        request_id: armageddon_agents::RequestId("gone".into()),
    });
    p.emit(Event::Result(p.result(&a.report)));
    let Some(Control::CloseInput(ack)) = wait(p.commands.recv()).await else {
        panic!("expected stdin closure");
    };
    ack.send(Ok(())).unwrap();
    p.leader();
    a.peer.spec.writers_gone();
    assert_eq!(wait(a.waiter.wait()).await, Ok(End::Reported));
    let review = a.run.finish(c.current(&a.id)).await.unwrap();
    assert_eq!(review.assessment(), Assessment::Edits);
}

#[tokio::test]
async fn stop_during_exit_and_an_unsuccessful_exit_discard_the_report() {
    for late_stop in [false, true] {
        let c = Case::new().await;
        let mut a = c.start().await;
        a.peer.report(&a.report).await;
        a.peer.emit(Event::Exited {
            code: Some(if late_stop { 0 } else { 1 }),
            signal: None,
        });
        tokio::task::yield_now().await;
        if late_stop {
            a.stop.send(()).unwrap();
        }
        a.peer.spec.writers_gone();
        let (end, lost) = if late_stop {
            (End::Stopped, NoReport::Stopped)
        } else {
            (End::Failed, NoReport::Failed)
        };
        assert_eq!(wait(a.waiter.wait()).await, Ok(end));
        assert_eq!(
            a.run.finish(c.current(&a.id)).await.unwrap().claim().err(),
            Some(lost)
        );
    }
}

// Keep the advanced clock in its own runtime, away from real checkout I/O.
async fn stalled(held: bool) {
    let c = Case::new().await;
    let mut a = c.start().await;
    let _ack = if held {
        a.peer.emit(a.peer.init());
        a.peer.emit(Event::Result(a.peer.result(&a.report)));
        let Some(Control::CloseInput(ack)) = wait(a.peer.commands.recv()).await else {
            panic!("expected close");
        };
        Some(ack)
    } else {
        None
    };
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(if held { 11 } else { 901 })).await;
    a.peer.stopped().await;
    c.locked(&a.id);
    a.peer.leader();
    a.peer.spec.writers_gone();
    assert_eq!(wait(a.waiter.wait()).await, Ok(End::Failed));
    assert!(!c.driver.outstanding(&a.id));
    assert!(c.ledger.entries()[0].charge.unwrap().failed);
}

#[tokio::test]
async fn a_silent_turn_has_a_deadline() {
    stalled(false).await;
}

#[tokio::test]
async fn an_unacknowledged_close_has_a_shorter_deadline() {
    stalled(true).await;
}
