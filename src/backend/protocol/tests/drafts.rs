//! Waiting drafts, from the event to the service and back. The bridges, the coordinator and the
//! agents' tool server are the real ones. The services are stand-ins on loopback.
use super::*;
use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use std::sync::Mutex;

mod again;
mod detour;
mod gitlab;
mod groups;
mod jira;
mod names;
mod policy;
mod reasons;
mod replacements;
mod saved;
mod sentry;
mod slack;
mod splunk;
mod told;

/// A time that many seconds ago, as most services write it.
fn ago(seconds: i64) -> String {
    let at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
    at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

/// A stand-in for a service. No answer is a 404.
trait Site: Send + 'static {
    fn answer(
        &mut self,
        method: &str,
        path: &str,
        query: &str,
        body: &Value,
    ) -> Option<(u16, Value)>;
}

fn serve<S: Site>(rt: &Runtime, site: &Arc<Mutex<S>>) -> String {
    let site = site.clone();
    rt.block_on(async move {
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: String| {
            let site = site.clone();
            async move {
                let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
                let query = uri.query().unwrap_or_default();
                let answer = site
                    .lock()
                    .unwrap()
                    .answer(method.as_str(), uri.path(), query, &body);
                let (code, body) = answer.unwrap_or((404, json!({})));
                let mut headers = HeaderMap::new();
                headers.insert("x-next-page", "".parse().unwrap());
                let text = if body.is_null() {
                    String::new()
                } else {
                    body.to_string()
                };
                (StatusCode::from_u16(code).unwrap(), headers, text)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    })
}

struct Rig {
    app: Engine,
    rx: Receiver<Update>,
    stream: Id,
    bridges: Vec<armageddon_bridge::sdk::Running>,
    rt: Runtime,
    tmp: tempfile::TempDir,
}

/// What an agent knows from the start of its turn.
struct Turn {
    task: Task,
    input: AgentInput,
}

impl Rig {
    /// One workstream and one connection, whose bridge has finished its first scan.
    fn new<B: Bridge>(
        rt: Runtime,
        source: Source,
        bridge: B,
        values: Value,
        secrets: Value,
    ) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, rx, env) = engine(tmp.path());
        // The coordinator's ticks send actions here, but never start an agent.
        Arc::make_mut(&mut app.state).settings.concurrency = 0;
        let mut rig = Self {
            stream: app.state.streams[0].id,
            app,
            rx,
            bridges: vec![],
            rt,
            tmp,
        };
        let id = rig.app.state.connections[0].id;
        rig.connect(id, env, source, bridge, values, secrets);
        rig
    }

    /// Another service beside the first one.
    fn add<B: Bridge>(&mut self, source: Source, bridge: B, values: Value, secrets: Value) -> Id {
        let mut state = (*self.app.state).clone();
        let name = source.name().to_ascii_lowercase();
        let env = add_bridge(&mut state, &mut self.app.protocol, self.tmp.path(), &name);
        let id = state.connections.last().unwrap().id;
        assert!(self.app.change(|s| {
            *s = state;
            Ok(())
        }));
        self.connect(id, env, source, bridge, values, secrets);
        id
    }

    fn connect<B: Bridge>(
        &mut self,
        id: Id,
        env: Env,
        source: Source,
        bridge: B,
        values: Value,
        secrets: Value,
    ) {
        assert!(self.app.change(|s| {
            let c = s.connections.iter_mut().find(|c| c.id == id).unwrap();
            c.name = source.name().into();
            c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(source);
            Ok(())
        }));
        let bridge = self.rt.block_on(Sdk::new(bridge, env).start()).unwrap();
        self.bridges.push(bridge);
        fn saved(c: &Connection) -> Option<&p::SettingsGet> {
            c.wire.as_ref()?.settings.as_ref()
        }
        self.wait(|s| saved(s.connection(id).unwrap()).is_some());
        let c = self.app.state.connection(id).unwrap();
        let base = saved(c).unwrap().revision.clone();
        let revision = c.revision;
        let put = json!({"base_revision": base, "values": values, "secrets": secrets});
        self.app
            .configure(id, revision, serde_json::from_value(put).unwrap());
        assert_eq!(self.app.state.notice, "");
        self.wait(|s| {
            let c = s.connection(id).unwrap();
            let w = c.wire.as_ref().unwrap();
            saved(c).is_some_and(|v| v.revision != base)
                && w.online
                && !c.scopes.is_empty()
                && c.scopes.iter().all(|scope| w.reports.contains_key(scope))
        });
    }

    fn wait(&mut self, until: impl Fn(&State) -> bool) {
        pump(&mut self.app, &self.rx, until);
    }

    /// Scan now. The bridge pushes the events before it says that it is done.
    fn scan_of(&mut self, id: Id) {
        self.app.scan_bridge(id);
        self.wait(|s| s.connection(id).unwrap().status != SCANNING);
        assert_eq!(self.app.state.connection(id).unwrap().status, "Complete");
    }
    fn scan(&mut self) {
        self.scan_of(self.app.state.connections[0].id);
    }

    /// The newest event of that kind with that text.
    fn event(&self, kind: &str, text: &str) -> Id {
        let events = &self.app.state.events;
        let found = events.iter().rev().find(|e| {
            e.data.target["v1"]["kind"] == kind
                && (e.data.body.contains(text) || e.data.title.contains(text))
        });
        found.unwrap_or_else(|| panic!("no {kind} with {text}")).id
    }

    fn link(&mut self, events: &[Id]) {
        let stream = self.stream;
        for &event in events {
            let revision = self.app.state.event(event).unwrap().revision;
            self.command(Command::Link {
                event,
                revision,
                remove: None,
                add: Some(stream),
            });
        }
    }

    fn command(&mut self, c: Command) {
        assert!(
            self.app.change(|s| s.command(c)),
            "{}",
            self.app.state.notice
        );
    }

    fn begin(&mut self, role: &str, event: Id) -> Turn {
        let stream = self.stream;
        let mut id = 0;
        assert!(self.app.change(|s| {
            id = s.queue(stream, role, "Go on".into(), vec![event]).id;
            Ok(())
        }));
        self.start(id)
    }
    /// A turn of an agent that may have worked before.
    fn resume(&mut self, role: &str, event: Id, session: u128) -> Turn {
        let stream = self.stream;
        let mut id = 0;
        assert!(self.app.change(|s| {
            let task = s.queue(stream, role, "Go on".into(), vec![event]);
            task.session = Some(LeadSession {
                id: uuid::Uuid::from_u128(session),
                through: 0,
            });
            id = task.id;
            Ok(())
        }));
        self.start(id)
    }
    fn start(&mut self, id: Id) -> Turn {
        let task = |s: &State| s.tasks.iter().find(|t| t.id == id).unwrap().clone();
        let input = self.app.state.input(&task(&self.app.state));
        let told = input.told.clone();
        assert!(self.app.change(|s| {
            let task = s.tasks.iter_mut().find(|t| t.id == id).unwrap();
            task.status = "Running".into();
            // Claude Code has begun with the input.
            s.tell(id, told);
            Ok(())
        }));
        let task = task(&self.app.state);
        Turn { task, input }
    }

    /// Tool calls of a running turn. Returns what the agent reads back.
    fn call(&mut self, turn: &Turn, calls: Vec<(&'static str, Value)>) -> Vec<String> {
        let (tx, done) = bounded(1);
        let job = claude::trial::turn(
            self.app.out.clone(),
            turn.input.clone(),
            turn.task.clone(),
            calls,
        );
        self.rt.spawn(async move {
            let _ = tx.send(job.await);
        });
        loop {
            crossbeam_channel::select! {
                recv(done) -> said => return said.unwrap(),
                recv(self.rx) -> msg => self.app.handle(msg.unwrap()),
                default(Duration::from_secs(10)) => panic!("The tool did not answer"),
            }
        }
    }

    /// The arguments of `propose_action`. The first event is the target.
    fn action(&self, kind: &str, body: &str, events: &[Id]) -> (&'static str, Value) {
        let events: Vec<_> = events
            .iter()
            .map(|id| self.app.state.event(*id).unwrap())
            .collect();
        let sources: Vec<_> = events.iter().map(|e| claude::trial::reference(e)).collect();
        let args = json!({
            "bridge": sources[0]["bridge"], "kind": kind, "why_now": "It is needed",
            "payload": {"event": events[0].id, "body": body}, "sources": sources,
        });
        ("propose_action", args)
    }

    fn propose(&mut self, turn: &Turn, kind: &str, body: &str, events: &[Id]) -> Id {
        let call = self.action(kind, body, events);
        let before = self.app.state.proposals.len();
        let said = self.call(turn, vec![call]);
        assert_eq!(self.app.state.proposals.len(), before + 1, "{said:?}");
        self.app.state.proposals.last().unwrap().id
    }

    /// The agent can't propose this. It is told why, and nobody sees a card.
    fn refused(&mut self, turn: &Turn, call: (&'static str, Value)) -> String {
        let before = self.app.state.proposals.len();
        let said = self.call(turn, vec![call]).remove(0);
        let cards = self.app.state.proposals[before..].iter();
        let cards: Vec<_> = cards.map(|p| (&p.status, &p.target)).collect();
        assert!(cards.is_empty(), "{cards:?} {said}");
        said
    }

    /// One turn of the Lead that proposes one action. Returns its card.
    fn lead(&mut self, kind: &str, body: &str, events: &[Id]) -> Id {
        let turn = self.begin("Lead", events[0]);
        let turn = self.prepared(turn, kind, events[0]);
        self.propose(&turn, kind, body, events)
    }
    /// An agent can only approve changes that it has looked at.
    fn prepared(&mut self, turn: Turn, kind: &str, event: Id) -> Turn {
        if kind != "change.approve" {
            return turn;
        }
        let look = json!({"event": event, "body": ""});
        let next = self.ask(&turn, "bridge_read__*__object", look);
        self.start(next)
    }

    /// A turn that looks an item up, and the next one, which proposes an action with the answer.
    fn look_up(&mut self, tool: &str, role: &str, event: Id, kind: &str, body: &str) -> Id {
        let turn = self.begin(role, event);
        let tool = match tool {
            "object" => "bridge_read__*__object",
            _ => "bridge_read__*__thread",
        };
        let args = json!({"params": {"event": event, "body": ""}, "why": "To be sure"});
        self.call(&turn, vec![(tool, args)]);
        let read = self.app.state.proposals.last().unwrap().id;
        assert_eq!(self.sent(read), Status::Sent, "{}", self.card(read).note);
        let tasks = &self.app.state.tasks;
        let next = tasks.iter().rfind(|t| t.bridge_reply.is_some());
        let turn = self.start(next.unwrap().id);
        self.propose(&turn, kind, body, &[event])
    }

    /// Looks something up in a running turn. Returns the next turn, which gets the answer.
    fn ask(&mut self, turn: &Turn, tool: &'static str, params: Value) -> Id {
        let before = self.app.state.proposals.len();
        let args = json!({"params": params, "why": "To be sure"});
        let said = self.call(turn, vec![(tool, args)]);
        assert_eq!(self.app.state.proposals.len(), before + 1, "{said:?}");
        let read = self.app.state.proposals.last().unwrap().id;
        if self.status(read) == Status::Pending {
            self.decide(read, true);
        }
        assert_eq!(self.sent(read), Status::Sent, "{}", self.card(read).note);
        let tasks = &self.app.state.tasks;
        let next = tasks.iter().rfind(|t| t.bridge_reply.is_some());
        next.unwrap().id
    }

    /// The queued review of outdated cards, in which the Lead proposes one action.
    fn review(&mut self, kind: &str, body: &str, events: &[Id]) -> Id {
        let tasks = &self.app.state.tasks;
        let task = tasks
            .iter()
            .find(|t| t.status == "Queued" && !t.recheck.is_empty());
        let turn = self.start(task.expect("no review is queued").id);
        let turn = self.prepared(turn, kind, events[0]);
        self.propose(&turn, kind, body, events)
    }

    fn card(&self, id: Id) -> &Proposal {
        self.app.state.proposal(id).unwrap()
    }
    fn status(&self, id: Id) -> Status {
        self.card(id).status.clone()
    }

    /// The person approves, and the coordinator sends it.
    fn approve(&mut self, id: Id) -> Status {
        self.decide(id, true);
        self.sent(id)
    }
    fn decide(&mut self, id: Id, approve: bool) {
        let revision = self.card(id).revision;
        self.command(Command::Decide {
            id,
            revision,
            approve,
        });
    }
    fn sent(&mut self, id: Id) -> Status {
        self.app.tick();
        self.wait(|s| s.proposal(id).unwrap().status != Status::Sending);
        self.status(id)
    }

    /// The outdated cards that queued Lead turns are asked to review.
    fn reviews(&self) -> Vec<Vec<Id>> {
        let tasks = self.app.state.tasks.iter();
        tasks
            .filter(|t| t.role == "Lead" && t.status == "Queued" && !t.recheck.is_empty())
            .map(|t| t.recheck.clone())
            .collect()
    }
}
