//! A governed runtime with a private channel for each Ask launch. Tests release
//! individual events only after checking the corresponding committed snapshot.
use super::*;
use armageddon_agents::runtime::{AdmittedAssistant, BoxFuture, Command};
use armageddon_agents::{
    AgentEvent, AgentRuntime, RunResult, RuntimeCaps, RuntimeError, SessionHandle, SessionSpec,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;

pub(super) struct Runs {
    inputs: mpsc::Receiver<Input>,
    starts: Arc<AtomicUsize>,
    launcher: Arc<FakeLauncher>,
    inference: FakeInference,
}

pub(super) struct Input {
    pub session: String,
    pub resumed: bool,
    pub data: Value,
    events: mpsc::Sender<AgentEvent>,
}

impl Input {
    pub async fn emit(&self, event: AgentEvent) {
        self.events.send(event).await.unwrap();
    }

    pub async fn preview(&self, text: &str) {
        self.emit(AgentEvent::TextDelta {
            text: format!("{}\n", json!({"text": text})),
        })
        .await;
    }

    pub async fn answer(&self, rows: &[Value], citations: &[Value]) {
        let mut lines: Vec<_> = rows.iter().map(Value::to_string).collect();
        lines.push(json!({"turn":self.data["turn"],"citations":citations}).to_string());
        self.emit(AgentEvent::Result(RunResult {
            subtype: "success".into(),
            session_id: Some(self.session.clone()),
            result: Some(lines.join("\n")),
            ..Default::default()
        }))
        .await;
    }
}

impl Runs {
    pub async fn next(&mut self) -> Input {
        tokio::time::timeout(10 * SECOND, self.inputs.recv())
            .await
            .unwrap()
            .unwrap()
    }

    pub fn check(&self, expected: usize) {
        assert_eq!(self.starts.load(Ordering::SeqCst), expected);
        assert!(self.inputs.is_empty());
        assert!(self.launcher.launched().is_empty());
        assert!(self.inference.requests().is_empty());
    }
}

struct Scripted {
    inputs: mpsc::Sender<Input>,
    starts: Arc<AtomicUsize>,
}

impl AgentRuntime for Scripted {
    fn capabilities(&self) -> RuntimeCaps {
        FakeRuntime::default().capabilities()
    }

    fn start(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("Ask cannot use ordinary startup")
    }

    fn resume(&self, _: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        panic!("Ask cannot use ordinary resume")
    }

    fn admitted_assistant(
        &self,
        spec: AdmittedAssistant,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let inputs = self.inputs.clone();
        let session = spec.session().as_str().to_owned();
        let resumed = spec.resumed();
        let (commands, mut rx) = mpsc::channel(4);
        let (events, output) = mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(command) = rx.recv().await {
                match command {
                    Command::Send(text, reply) => {
                        let data = serde_json::from_str(text.lines().nth(2).unwrap()).unwrap();
                        events
                            .send(AgentEvent::Init {
                                session_id: session.clone(),
                                model: "scripted".into(),
                                tools: vec![],
                                mcp_servers: vec![],
                                version: "test".into(),
                            })
                            .await
                            .unwrap();
                        inputs
                            .send(Input {
                                session: session.clone(),
                                resumed,
                                data,
                                events: events.clone(),
                            })
                            .await
                            .unwrap();
                        let _ = reply.send(Ok(()));
                    }
                    Command::CloseInput(reply) | Command::Stop(reply) => {
                        let _ = reply.send(Ok(()));
                        let _ = events
                            .send(AgentEvent::Exited {
                                code: Some(0),
                                signal: None,
                            })
                            .await;
                        break;
                    }
                    Command::Interrupt(reply) => {
                        let _ = reply.send(Ok(()));
                    }
                    Command::Answer(..) => panic!("unexpected tool permission"),
                }
            }
        });
        Box::pin(async move { Ok(SessionHandle::new(commands, output, None, None)) })
    }
}

pub(super) async fn start_panel(h: &mut Harness) -> Runs {
    governed(h).await.0
}

pub(super) async fn governed(h: &mut Harness) -> (Runs, Governor) {
    let (tx, inputs) = mpsc::channel(8);
    let starts = Arc::new(AtomicUsize::new(0));
    let inference = FakeInference::default();
    let runtime = Scripted {
        inputs: tx,
        starts: starts.clone(),
    };
    let (launcher, gov) = start_with_driver(h, runtime, inference.clone(), MAX_LINE).await;
    (
        Runs {
            inputs,
            starts,
            launcher,
            inference,
        },
        gov,
    )
}
