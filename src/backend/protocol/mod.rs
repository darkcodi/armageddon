//! The protocol server never owns SQLite. All deliveries go through the
//! coordinator, which answers only after a successful workspace commit.
mod body;
mod builtin;
mod calls;
mod ingest;
mod leftovers;
mod review;
mod runner;
mod schema;
mod server;
mod target;
mod trouble;
use super::*;
use armageddon_bridge::client::BridgeClient;
use armageddon_proto as p;
pub(super) use calls::{ready, request_id, trouble};
use error::ApiError;
use gitlab_bridge::actions::RESOLVE;
use ingest::Push;
#[cfg(test)]
pub(super) use runner::PROVIDER_SERVICE;
pub(crate) use runner::run_builtin;
use serde_json::{Value, json};
use server::error;
use server::{Server, Session};
use std::{path::PathBuf, process::Child};
pub(super) use target::{applies, example, own_format, system};
use tokio::runtime::Runtime;
use zeroize::Zeroizing;

fn runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
}

pub(crate) fn token() -> Result<Zeroizing<String>, String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "Could not generate token")?;
    Ok(Zeroizing::new(format!(
        "armb_{}",
        URL_SAFE_NO_PAD.encode(bytes)
    )))
}

impl State {
    pub(super) fn register(
        &mut self,
        c: Connection,
        secret: Zeroizing<String>,
    ) -> Result<(), String> {
        if self.demo || c.id != 0 || c.source != Source::Protocol {
            return Err("Invalid registration".into());
        }
        workspace::text(&c.name, 128)?;
        workspace::text(&c.address, 2048)?;
        let mode = c.wire.ok_or("Choose a bridge type")?.mode;
        let mut token = token()?;
        match mode {
            BridgeMode::Builtin(_) => return Err("Unsupported bridge".into()),
            BridgeMode::Command => {
                runner::command(&c.address)?;
            }
            BridgeMode::Url => {
                p::LoopbackUrl::try_from(c.address.as_str())
                    .map_err(|_| "Enter a local address such as http://127.0.0.1:49000")?;
                if secret.len() != 48
                    || !secret.starts_with("armb_")
                    || !secret
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                {
                    return Err("Invalid bridge token".into());
                }
                token = secret;
            }
        }
        self.add_registration(mode, c.name, c.address, &token)?;
        Ok(())
    }

    fn add_registration(
        &mut self,
        mode: BridgeMode,
        name: String,
        address: String,
        token: &str,
    ) -> Result<String, String> {
        let key = uuid::Uuid::new_v4().to_string();
        vault::set_bridge_token(&key, token)
            .map_err(|_| "Unlock the OS credential store to register a bridge")?;
        let id = self.id();
        self.connections.push(Connection {
            id,
            name,
            source: Source::Protocol,
            credential: key.clone(),
            address,
            enabled: true,
            revision: 1,
            interval: 5,
            status: "Starting bridge…".into(),
            wire: Some(Box::new(Registration {
                mode,
                ..Default::default()
            })),
            ..Default::default()
        });
        Ok(key)
    }
}

pub(super) struct Manager {
    pub(super) root: PathBuf,
    out: Sender<Update>,
    server: Option<Server>,
    running: HashMap<Id, Running>,
    retry: HashMap<Id, Time>,
    reconcile: HashMap<Id, Time>,
    trouble: HashMap<Id, trouble::Trouble>,
    /// The window of the past that each bridge has been asked for since it said hello.
    asked: HashMap<Id, p::RequestId>,
    /// Ends the bridges that a crash left. No bridge starts before that.
    leftovers: Option<JoinHandle<()>>,
}
struct Running {
    session: Arc<Session>,
    child: Option<Child>,
    next_health: Time,
    failures: u32,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.session.active.store(false, Ordering::Release);
        if let Some(child) = self.child.take() {
            drop(crate::runtime::Managed(child));
        }
    }
}
impl Manager {
    pub(super) fn new(root: PathBuf, out: Sender<Update>, state: &State) -> Self {
        // What holds the folder of any other one can be a program that you run yourself.
        let own = state.connections.iter().filter(|c| {
            let mode = c.wire.as_ref().map(|w| w.mode);
            c.enabled && mode.is_some_and(|mode| mode != BridgeMode::Url)
        });
        let left = leftovers::find(&root, own.map(|c| c.credential.as_str()));
        Self {
            leftovers: (!left.is_empty())
                .then(|| thread::spawn(|| leftovers::end(left, leftovers::GRACE))),
            root,
            out,
            server: None,
            running: HashMap::new(),
            retry: HashMap::new(),
            reconcile: HashMap::new(),
            trouble: HashMap::new(),
            asked: HashMap::new(),
        }
    }
    pub(super) fn retire(&mut self, next: &State) {
        self.running.retain(|id, _| {
            next.connection(*id)
                .is_some_and(|c| c.enabled && c.wire.is_some())
        });
        self.retry
            .retain(|id, _| next.connection(*id).is_some_and(|c| c.enabled));
        self.asked.retain(|id, _| next.connection(*id).is_some());
    }
    fn start(&mut self, c: &Connection) -> Result<(), String> {
        if self.server.is_none() {
            self.server = Some(Server::start(self.out.clone())?);
        }
        let srv = self.server.as_ref().ok_or("No bridge listener")?;
        let token = bridges::secret(c)?;
        if matches!(
            c.wire.as_ref().map(|w| w.mode),
            Some(BridgeMode::Builtin(_))
        ) {
            vault::migrate_provider(&c.credential);
        }
        let session = srv.register(c.id, token)?;
        let child = runner::launch(c, &self.root, srv.port, &session.token)
            .map_err(|_| "Could not start the bridge. Check its command.")?;
        if let Some(child) = &child {
            // The bridge works without it. Only a crash would leave it running for good.
            let _ = leftovers::record(&self.root, &c.credential, child);
        }
        self.running.insert(
            c.id,
            Running {
                session,
                child,
                next_health: now() + 60,
                failures: 0,
            },
        );
        Ok(())
    }
    fn client(&self, c: &Connection) -> Result<Arc<BridgeClient>, String> {
        let w = c
            .wire
            .as_ref()
            .filter(|w| w.online && c.enabled)
            .ok_or("Bridge is offline")?;
        let h = w.hello.as_ref().ok_or("Awaiting hello")?;
        let r = self.running.get(&c.id).ok_or("Bridge stopped")?;
        BridgeClient::new(h.base_url.clone(), &r.session.token)
            .map(Arc::new)
            .map_err(|_| "Invalid bridge endpoint".into())
    }
    fn schedule<F: Future<Output = Push> + Send + 'static>(&self, id: Id, job: F) {
        if let (Some(srv), Some(r)) = (&self.server, self.running.get(&id)) {
            let session = r.session.clone();
            srv.rt.spawn(async move {
                if !session.active.load(Ordering::Acquire) {
                    return;
                }
                let push = job.await;
                let _ = session.submit(push).await;
            });
        }
    }
}

pub(super) struct Message {
    session: Arc<Session>,
    push: Push,
    reply: tokio::sync::oneshot::Sender<Result<Value, ApiError>>,
}

impl Engine {
    pub(super) fn tick_bridges(&mut self) {
        let leftovers = &mut self.protocol.leftovers;
        if leftovers.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        *leftovers = None;
        let at = now();
        self.reconcile_bridges(at);
        self.protocol.retire(&self.state);
        if self.protocol.running.is_empty()
            && !self
                .state
                .connections
                .iter()
                .any(|c| c.enabled && c.wire.is_some())
        {
            self.protocol.server = None;
            return;
        }
        let snapshot = self.state.clone();
        for c in snapshot
            .connections
            .iter()
            .filter(|c| c.enabled && c.wire.is_some())
        {
            let id = c.id;
            let err = if let Some(r) = self.protocol.running.get_mut(&id) {
                if let Some(status) = r.child.as_mut().and_then(|p| p.try_wait().ok().flatten()) {
                    Some((
                        if status.code() == Some(78) {
                            i64::MAX
                        } else {
                            at + 15
                        },
                        if status.code() == Some(75) {
                            "Another copy of this bridge is still running.".into()
                        } else {
                            "Bridge exited. Check its configuration.".into()
                        },
                    ))
                } else if r.failures >= 3 {
                    Some((at + 15, "Bridge health check failed".into()))
                } else {
                    if r.next_health <= at {
                        r.next_health = at + 60;
                        if let Ok(client) = self.protocol.client(c) {
                            self.protocol.schedule(id, async move {
                                Push::Health(client.health().await.result.ok())
                            });
                        } else if let Some(r) = self.protocol.running.get_mut(&id) {
                            r.failures += 1;
                        }
                    }
                    None
                }
            } else if self.protocol.retry.get(&id).is_none_or(|t| *t <= at) {
                self.protocol.start(c).err().map(|e| (at + 30, e))
            } else {
                None
            };
            if let Some((next, error)) = err {
                self.protocol.running.remove(&id);
                self.protocol.retry.insert(id, next);
                self.change(|s| {
                    let (c, mut w) = connection(s, id)?;
                    w.online = false;
                    c.status = error;
                    c.wire = Some(w);
                    Ok(())
                });
            }
        }
    }
    pub(super) fn receive_wire(&mut self, m: Message) {
        let Message {
            session,
            push,
            reply,
        } = m;
        let id = session.id;
        if !self
            .protocol
            .running
            .get(&id)
            .is_some_and(|r| Arc::ptr_eq(&session, &r.session))
            || reply.is_closed()
        {
            return;
        }
        if self.halted || self.closing.load(Ordering::Acquire) {
            return;
        }
        if let Push::Checked(pid) = push {
            if let Err(e) = self.checked(id, pid) {
                self.change(|s| {
                    s.dispatched(pid, Err(e));
                    Ok(())
                });
            }
            let _ = reply.send(Ok(Value::Null));
            return;
        }
        if matches!(push, Push::Hello(_)) {
            self.protocol.asked.remove(&id);
        }
        let refresh = matches!(push, Push::Hello(_) | Push::Configured(..));
        let restart = matches!(&push,Push::Configured(_,Ok(answer)) if answer.restart_required)
            && self
                .protocol
                .running
                .get(&id)
                .is_some_and(|r| r.child.is_some());
        if let Push::Health(ref health) = push
            && let Some(r) = self.protocol.running.get_mut(&id)
        {
            if health.is_none() {
                r.failures += 1;
                return;
            }
            r.failures = 0;
        }
        let mut answer = Err(ApiError::unavailable("Workspace unavailable"));
        let ok = self.change(|s| {
            answer = ingest::apply(s, id, push);
            Ok(())
        });
        if ok && answer.is_ok() && restart {
            self.protocol.running.remove(&id);
            self.change(|s| {
                let (c, mut w) = connection(s, id)?;
                w.online = false;
                c.wire = Some(w);
                c.status = "Restarting bridge…".into();
                Ok(())
            });
        } else if ok
            && answer.is_ok()
            && refresh
            && let Some(c) = self.state.connection(id)
            && let Ok(client) = self.protocol.client(c)
        {
            let rev = c.revision;
            self.protocol.schedule(id, async move {
                Push::Settings(rev, client.settings().await.ok())
            });
        }
        let _ = reply.send(if ok {
            answer
        } else {
            Err(ApiError::unavailable("Workspace unavailable"))
        });
    }
}
// Taking the registration permits mutating the parent and the protocol
// state together. Always put it back before returning to the writer.
fn connection(s: &mut State, id: Id) -> Result<(&mut Connection, Box<Registration>), String> {
    let c = s
        .connections
        .iter_mut()
        .find(|c| c.id == id && c.enabled)
        .ok_or("Connection removed")?;
    let w = c.wire.take().ok_or("Not a v1 bridge")?;
    Ok((c, w))
}

#[cfg(test)]
mod tests;
