//! What the main window says when a bridge refuses a send or stops working.
use super::*;
use crate::live::tests::notices::{card, open, press, proposals, reword};

mod late;
mod retry;

const MISSED: &str = "Didn’t go through";
const KIND: &str = "x.echo.mark";
/// Longer than any restart, retry or short outage.
const LONG: u64 = 150;

/// A bridge that refuses or loses sight of an action while it is told to, and remembers
/// every attempt.
#[derive(Default)]
struct Service {
    refuse: AtomicBool,
    unsure: AtomicBool,
    tries: Mutex<Vec<(String, Value)>>,
}
struct Stand(Arc<Service>);
impl Bridge for Stand {
    fn describe(&self) -> Describe {
        Describe::new("Stand", "1.0", "echo")
            .settings_schema(json!({"type":"object","properties":{
                "room":{"type":"string"},
                "places":{"type":"array","items":{"type":"string"}},
                "minutes":{"type":"integer","default":5},
                "token":{"type":"string","format":"secret"}
            }}))
            .event_kinds(["message.channel"])
            .vendor_action(
                KIND,
                "Mark",
                json!({"type":"object","properties":{"name":{"type":"string"}}}),
                ["exists"],
            )
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        Configured::ok()
            .account(serde_json::from_value(json!({"id":"alice"})).unwrap())
            .scope(
                serde_json::from_value(json!({"id":"channel","kind":"room","label":"Channel"}))
                    .unwrap(),
            )
    }
    async fn act(&self, a: &p::ActionRequest, _: &Ctx) -> Acted {
        self.0
            .tries
            .lock()
            .unwrap()
            .push((a.idempotency_key.to_string(), json!(a.payload)));
        if self.0.unsure.load(Ordering::SeqCst) {
            Acted::unknown("The connection was lost")
        } else if self.0.refuse.load(Ordering::SeqCst) {
            Acted::failed(p::ErrorCode::UpstreamError, "You can't post here")
        } else {
            Acted::succeeded(p::Receipt::default())
        }
    }
}

struct World {
    app: Engine,
    rx: Receiver<Update>,
    service: Arc<Service>,
    server: Option<armageddon_bridge::sdk::Running>,
    rt: Runtime,
    _dir: tempfile::TempDir,
}

impl World {
    /// A running bridge with one event, linked to the only workstream.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rx, env) = engine(dir.path());
        let rt = runtime().unwrap();
        let service = Arc::<Service>::default();
        service.refuse.store(true, Ordering::SeqCst);
        let server = rt
            .block_on(Sdk::new(Stand(service.clone()), env).start())
            .unwrap();
        pump(&mut app, &rx, |s| {
            s.connections[0].wire.as_ref().unwrap().settings.is_some()
        });
        let mut w = Self {
            app,
            rx,
            service,
            server: Some(server),
            rt,
            _dir: dir,
        };
        w.push("/v1/events", json!({"events":[sample()]}));
        let stream = w.app.state.streams[0].id;
        assert!(w.app.change(|s| {
            s.events[0].links.push(stream);
            s.events[0].pending = false;
            Ok(())
        }));
        w
    }
    fn push(&mut self, path: &str, body: Value) {
        push(&mut self.app, path, body);
    }
    fn command(&mut self, c: Command) -> bool {
        self.app.change(|s| s.command(c))
    }
    fn allow(&mut self, level: Policy) {
        let id = self.app.state.connections[0].id;
        assert!(self.command(Command::Policy(id, KIND.into(), level)));
    }
    /// The end of a countdown.
    fn elapse(&mut self, id: Id) {
        assert!(self.app.change(|s| {
            let p = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
            p.status = Status::Countdown(now() - 1);
            Ok(())
        }));
        self.app.tick();
    }
    /// What the Lead proposes, waiting or sent by the bridge's permission.
    fn draft(&mut self) -> Id {
        self.draft_of("release")
    }
    fn draft_of(&mut self, name: &str) -> Id {
        let (stream, event) = (self.app.state.streams[0].id, self.app.state.events[0].id);
        assert!(self.app.change(|s| s.suggest_action(
            stream,
            Action {
                kind: KIND.into(),
                event,
                body: json!({"name":name}).to_string(),
                ..Default::default()
            },
            false,
            false
        )));
        self.app.state.proposals.last().unwrap().id
    }
    fn status(&self, id: Id) -> Status {
        self.app.state.proposal(id).unwrap().status.clone()
    }
    /// Let the coordinator send what is approved and wait for the answer.
    fn send(&mut self, id: Id) -> Status {
        self.app.tick();
        pump(&mut self.app, &self.rx, |s| {
            s.proposal(id).unwrap().status != Status::Sending
        });
        self.status(id)
    }
    /// An approved action that the service refused.
    fn refused(&mut self) -> Id {
        let id = self.draft();
        assert!(self.command(press(&self.app.state, id, "Approve")));
        assert_eq!(self.send(id), Status::Failed);
        id
    }
    fn tries(&self) -> Vec<(String, Value)> {
        self.service.tries.lock().unwrap().clone()
    }
}
impl Drop for World {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            self.rt.block_on(server.stop(Duration::from_millis(100)));
        }
    }
}

fn push(app: &mut Engine, path: &str, body: Value) {
    let id = app.state.connections[0].id;
    let push = ingest::decode(path, &serde_json::to_vec(&body).unwrap(), 1234).unwrap();
    assert!(app.change(|s| {
        // As for a real bridge, a refused hello still changes the record.
        let _ = ingest::apply(s, id, push);
        Ok(())
    }));
}

#[test]
fn a_refused_send_goes_out_once_after_try_again() {
    let mut w = World::new();
    let id = w.refused();
    let look = proposals(&w.app.state);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Mock") && !look.group(MISSED).is_empty());

    // Refused once more, it still waits for you.
    assert!(w.command(press(&w.app.state, id, "Try again")));
    assert_eq!(w.send(id), Status::Failed);
    assert_eq!(proposals(&w.app.state).count(), 1);
    // Nothing is sent without you.
    for _ in 0..5 {
        w.app.tick();
        w.app.reconcile_bridges(now() + 600);
    }
    assert_eq!(w.tries().len(), 2);

    w.service.refuse.store(false, Ordering::SeqCst);
    assert!(w.command(press(&w.app.state, id, "Try again")));
    assert_eq!(w.send(id), Status::Sent);
    let look = proposals(&w.app.state);
    assert_eq!(look.count(), 0);
    assert!(look.page().contains(&"All caught up"));
    let tries = w.tries();
    assert_eq!(tries.len(), 3);
    assert!(
        tries
            .iter()
            .all(|(_, text)| *text == json!({"name":"release"}))
    );
    // A repeated key would only return the first answer.
    assert!(tries[0].0 != tries[1].0 && tries[1].0 != tries[2].0);
}

#[test]
fn sends_by_permission_that_fail_wait_for_you_too() {
    let mut w = World::new();
    w.allow(Policy::Always);
    let id = w.draft();
    assert_eq!(w.status(id), Status::Sending);
    assert_eq!(w.send(id), Status::Failed);
    assert_eq!(proposals(&w.app.state).count(), 1);
    assert_eq!(w.tries().len(), 1);

    // A countdown that ends while the bridge can't send. Nobody has decided about it yet.
    let mut w = World::new();
    w.allow(Policy::Countdown(60));
    let id = w.draft();
    w.push("/v1/status", json!({"state":"error","message":"No route"}));
    w.elapse(id);
    assert_eq!(w.status(id), Status::Pending);
    assert_eq!(w.app.state.proposal(id).unwrap().note, INTERRUPTED);
    let look = proposals(&w.app.state);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Mock") && !look.group("Actions").is_empty());
    assert!(w.tries().is_empty());
    // Once the bridge is back, it takes one press.
    w.push("/v1/status", json!({"state":"ok"}));
    w.service.refuse.store(false, Ordering::SeqCst);
    assert!(w.command(press(&w.app.state, id, "Approve")));
    assert_eq!(w.send(id), Status::Sent);

    // Anything else that stops it is a failure with a reason.
    let mut w = World::new();
    w.service.unsure.store(true, Ordering::SeqCst);
    let unsure = w.draft();
    assert!(w.command(press(&w.app.state, unsure, "Approve")));
    w.allow(Policy::Countdown(60));
    let id = w.draft_of("hotfix");
    assert!(matches!(w.status(id), Status::Countdown(_)));
    assert_eq!(w.send(unsure), Status::Unknown);
    w.elapse(id);
    assert_eq!(w.status(id), Status::Failed);
    let why = "Resolve the unconfirmed operation for this destination first.";
    assert_eq!(w.app.state.proposal(id).unwrap().note, why);
    let look = proposals(&w.app.state);
    assert_eq!(look.count(), 2);
    assert!(look.dot("Mock") && !look.group(MISSED).is_empty());
    assert!(w.command(press(&w.app.state, unsure, "Verified not sent")));
    w.service.unsure.store(false, Ordering::SeqCst);
    w.service.refuse.store(false, Ordering::SeqCst);
    assert!(w.command(press(&w.app.state, id, "Try again")));
    assert_eq!(w.send(id), Status::Sent);
}

#[test]
fn a_refused_text_that_you_change_waits_for_a_new_approval() {
    for level in [Policy::Ask, Policy::Always, Policy::Countdown(10)] {
        let mut w = World::new();
        w.allow(level);
        let id = w.draft();
        match level {
            Policy::Ask => assert!(w.command(press(&w.app.state, id, "Approve"))),
            Policy::Countdown(_) => w.elapse(id),
            _ => {}
        }
        assert_eq!(w.send(id), Status::Failed);
        assert!(w.command(reword(&w.app.state, id, r#"{"name":"other"}"#)));
        w.app.tick();
        assert_eq!(w.status(id), Status::Pending, "{level:?}");
        let look = proposals(&w.app.state);
        assert_eq!(look.count(), 1);
        assert!(look.dot("Mock") && !look.group("Actions").is_empty());
        w.service.refuse.store(false, Ordering::SeqCst);
        assert!(w.command(press(&w.app.state, id, "Approve")));
        assert_eq!(w.send(id), Status::Sent);
        let texts: Vec<_> = w.tries().into_iter().map(|(_, text)| text).collect();
        assert_eq!(texts, [json!({"name":"release"}), json!({"name":"other"})]);
    }
}

#[test]
fn a_late_confirmation_ends_the_choice_to_try_again() {
    let mut w = World::new();
    w.service.unsure.store(true, Ordering::SeqCst);
    let id = w.draft();
    assert!(w.command(press(&w.app.state, id, "Approve")));
    assert_eq!(w.send(id), Status::Unknown);
    assert_eq!(proposals(&w.app.state).count(), 1);
    assert!(w.command(press(&w.app.state, id, "Verified not sent")));
    assert!(card(&w.app.state, id).page().contains(&"Try again"));
    let retry = press(&w.app.state, id, "Try again");
    let mut late = w.app.state.proposal(id).unwrap().payload["wire"]["outcome"].clone();
    late["status"] = "succeeded".into();
    late["receipt"] = json!({});
    late.as_object_mut().unwrap().remove("error");
    w.push("/v1/outcomes", json!({"outcomes":[late]}));
    assert_eq!(w.status(id), Status::Sent);
    assert!(!w.command(retry));
    w.app.tick();
    assert_eq!(w.tries().len(), 1);
    assert_eq!(proposals(&w.app.state).count(), 0);
}

#[test]
fn an_answer_about_the_first_attempt_does_not_touch_the_second() {
    let mut w = World::new();
    w.service.unsure.store(true, Ordering::SeqCst);
    let id = w.draft();
    assert!(w.command(press(&w.app.state, id, "Approve")));
    assert_eq!(w.send(id), Status::Unknown);
    // Ask the bridge what became of it, and be quicker than its answer.
    w.app.reconcile_bridges(now() + 20);
    assert!(w.command(press(&w.app.state, id, "Verified not sent")));
    assert!(w.command(press(&w.app.state, id, "Try again")));
    loop {
        let update = w.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let answer = matches!(&update, Update::Wire(m) if !matches!(m.push, Push::Health(_)));
        w.app.handle(update);
        if answer {
            break;
        }
    }
    assert_eq!(w.status(id), Status::Sending);
    w.service.unsure.store(false, Ordering::SeqCst);
    w.service.refuse.store(false, Ordering::SeqCst);
    assert_eq!(w.send(id), Status::Sent);
    assert_eq!(w.tries().len(), 2);
}

#[test]
fn trying_again_keeps_every_check() {
    let mut w = World::new();
    let id = w.refused();
    let conn = w.app.state.connections[0].id;
    let (stream, event) = (w.app.state.streams[0].id, w.app.state.events[0].id);
    w.service.refuse.store(false, Ordering::SeqCst);
    let refused = |w: &mut World, why: &str| {
        assert!(!w.command(press(&w.app.state, id, "Try again")));
        assert_eq!(w.app.state.notice, why);
        w.app.tick();
        assert_eq!(w.status(id), Status::Failed);
        assert_eq!(proposals(&w.app.state).count(), 1);
        assert_eq!(w.tries().len(), 1);
    };
    w.allow(Policy::Never);
    refused(&mut w, "This operation is disabled");
    w.allow(Policy::Ask);
    w.push("/v1/status", json!({"state":"needs_settings"}));
    refused(&mut w, "Check the connected account before sending");
    w.push("/v1/status", json!({"state":"ok"}));
    let revision = w.app.state.events[0].revision;
    assert!(w.command(Command::Link {
        event,
        revision,
        add: None,
        remove: Some(stream)
    }));
    refused(&mut w, "Event is no longer linked");
    let revision = w.app.state.events[0].revision;
    assert!(w.command(Command::Link {
        event,
        revision,
        add: Some(stream),
        remove: None
    }));
    // A new token is a usual reason to try again.
    let c = &w.app.state.connections[0];
    let base = c.wire.as_ref().unwrap().settings.as_ref().unwrap();
    let put = json!({"base_revision":base.revision,"secrets":{"token":"fresh"}});
    w.app
        .configure(conn, c.revision, serde_json::from_value(put).unwrap());
    pump(&mut w.app, &w.rx, |s| {
        s.connections[0].wire.as_ref().unwrap().settings.is_some()
    });
    let mut changed = w.app.state.proposal(id).unwrap().clone();
    assert!(changed.base < w.app.state.connections[0].revision);
    let retry = press(&w.app.state, id, "Try again");

    // The text it answers was edited in the meantime: the Lead has to look again.
    let before = w.app.state.clone();
    let mut edited = sample();
    edited["text"] = json!("Never mind");
    w.push("/v1/events", json!({"events":[edited]}));
    assert!(w.command(press(&w.app.state, id, "Try again")));
    changed = w.app.state.proposal(id).unwrap().clone();
    assert_eq!(changed.status, Status::Superseded);
    assert_eq!(proposals(&w.app.state).count(), 0);
    assert!(w.app.state.tasks.iter().any(|t| t.recheck == [id]));
    assert_eq!(w.tries().len(), 1);

    // Without that edit it goes out with the newer settings.
    w.app.state = before;
    assert!(w.command(retry));
    assert_eq!(w.send(id), Status::Sent);
    assert_eq!(w.tries().len(), 2);
}

/// The bridges are asked first whether everything still holds. That can take a while, so what
/// has changed by then counts too.
#[test]
fn an_approval_is_checked_once_more_right_before_the_send() {
    fn reword(w: &mut World, id: Id, hash: bool) {
        assert!(w.app.change(|s| {
            let row = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
            let wire = &mut row.payload["wire"];
            wire["action"]["payload"]["name"] = "everything".into();
            if hash {
                let action = wire["action"].clone();
                let action: p::ActionRequest = serde_json::from_value(action).unwrap();
                wire["hash"] = json!(action.payload_hash().unwrap());
            }
            Ok(())
        }));
    }
    type Change = fn(&mut World, Id);
    let changes: [(&str, Change, Status); 6] = [
        ("nothing", |_, _| (), Status::Sent),
        (
            "the message it answers",
            |w, _| {
                let mut edited = sample();
                edited["text"] = json!("Never mind");
                w.push("/v1/events", json!({"events":[edited]}));
            },
            Status::Superseded,
        ),
        (
            "the permission",
            |w, _| w.allow(Policy::Never),
            Status::Failed,
        ),
        (
            "the workstream",
            |w, _| {
                let (e, stream) = (&w.app.state.events[0], w.app.state.streams[0].id);
                assert!(w.command(Command::Link {
                    event: e.id,
                    revision: e.revision,
                    add: None,
                    remove: Some(stream)
                }));
            },
            Status::Failed,
        ),
        ("its text", |w, id| reword(w, id, false), Status::Failed),
        (
            "its text and hash",
            |w, id| reword(w, id, true),
            Status::Failed,
        ),
    ];
    for (what, change, expected) in changes {
        let mut w = World::new();
        w.service.refuse.store(false, Ordering::SeqCst);
        let id = w.draft();
        assert!(w.command(press(&w.app.state, id, "Approve")));
        w.app.tick();
        assert!(w.app.state.proposal(id).unwrap().payload["wire"].is_object());
        change(&mut w, id);
        assert_eq!(w.send(id), expected, "{what}");
        assert_eq!(w.tries().is_empty(), what != "nothing", "{what}");
    }
}

// ---- Bridges ----

fn hello(state: &str, account: &str) -> Value {
    json!({
        "protocol":"1.0","bridge":{"name":"Jira","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"jira","account":{"id":account},"state":state,
        "scopes":[{"id":"PAY","kind":"project","label":"PAY","interval_seconds":300}],
        "event_kinds":["ticket.created"],"action_kinds":[{"kind":"test.echo","label":"Test"}],
        "request_kinds":[{"kind":"test.ping"}]
    })
}

/// A built-in Jira bridge that has just started.
fn jira(dir: &std::path::Path) -> Engine {
    let (mut app, _, _) = engine(dir);
    let c = &mut Arc::make_mut(&mut app.state).connections[0];
    c.name = "Jira".into();
    c.status = "Starting bridge…".into();
    c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(Source::Jira);
    app
}

fn shows(look: &crate::live::tests::notices::Look, start: &str) -> bool {
    look.page().iter().any(|s| s.starts_with(start))
}

/// The lines above Settings once the app has run for so long.
fn lines(app: &mut Engine, seconds: u64) -> Vec<String> {
    app.notice_bridges(Instant::now() + Duration::from_secs(seconds));
    let look = proposals(&app.state);
    look.lines().into_iter().map(str::to_owned).collect()
}

/// Change the saved record of a place that the bridge watches.
fn watch(app: &mut Engine, place: &str, field: &str, value: impl Into<Value>) {
    let c = &mut Arc::make_mut(&mut app.state).connections[0];
    let watch = c.watches.get_mut(place).unwrap();
    let mut saved = json!(watch);
    assert!(saved.get(field).is_some());
    saved[field] = value.into();
    *watch = serde_json::from_value(saved).unwrap();
}

#[test]
fn a_bridge_that_stays_offline_has_a_line_and_a_blip_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    assert!(lines(&mut app, LONG).is_empty(), "starting");
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    assert!(lines(&mut app, LONG).is_empty(), "healthy");

    // The program runs but can't reach the service.
    let down = || json!({"state":"error","message":"No route to host. Trying again in a minute"});
    push(&mut app, "/v1/status", down());
    assert!(lines(&mut app, 0).is_empty(), "just now");
    assert!(lines(&mut app, 60).is_empty(), "one retry");
    push(&mut app, "/v1/status", json!({"state":"ok"}));
    assert!(lines(&mut app, 80).is_empty());
    push(&mut app, "/v1/status", down());
    assert!(lines(&mut app, 100).is_empty(), "a second blip");
    assert_eq!(lines(&mut app, 100 + LONG), ["Jira is offline"]);
    assert!(shows(&open(&app.state, "Jira is offline"), "Offline"));
    // Back again, the line goes at once, before the coordinator looks again.
    push(&mut app, "/v1/status", json!({"state":"ok"}));
    assert!(proposals(&app.state).lines().is_empty());
    assert!(lines(&mut app, 100 + LONG).is_empty());

    // The program itself is gone.
    let id = app.state.connections[0].id;
    app.protocol.running.get_mut(&id).unwrap().failures = 3;
    app.tick();
    assert_eq!(
        app.state.connections[0].status,
        "Bridge health check failed"
    );
    assert!(lines(&mut app, 0).is_empty());
    assert_eq!(lines(&mut app, LONG), ["Jira is offline"]);

    // Paused by hand, it is no problem. Resumed, it has time to start.
    assert!(app.change(|s| s.command(Command::Enable(id, false))));
    assert!(lines(&mut app, LONG).is_empty());
    assert!(app.change(|s| s.command(Command::Enable(id, true))));
    assert!(lines(&mut app, LONG).is_empty());
}

#[test]
fn a_bridge_that_cannot_sign_in_says_so_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("needs_settings", "alice"));
    assert_eq!(lines(&mut app, 0), ["Jira can’t sign in"]);
    // Its page opens where that can be fixed.
    let page = open(&app.state, "Jira can’t sign in");
    assert!(shows(&page, "Can’t sign in") && shows(&page, "Check settings"));
    // Late scans are only a consequence, and other notes on the record don't hide it.
    watch(&mut app, "PAY", "failures", 3);
    assert_eq!(lines(&mut app, LONG), ["Jira can’t sign in"]);
    Arc::make_mut(&mut app.state).connections[0].status = "Settings saved".into();
    assert_eq!(lines(&mut app, LONG), ["Jira can’t sign in"]);
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    watch(&mut app, "PAY", "failures", 0);
    assert!(lines(&mut app, LONG).is_empty());
}

#[test]
fn a_bridge_is_behind_only_when_it_no_longer_catches_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    // The app was closed for two days.
    let start = now() - 2 * 86400;
    watch(&mut app, "PAY", "watched_since", start);
    assert!(lines(&mut app, 0).is_empty());
    for step in 1..=4 {
        // Each step fetches six hours, and takes a minute and a half.
        let to = start + step * 6 * 3600;
        watch(&mut app, "PAY", "covered", json!([{"from":start,"to":to}]));
        assert!(lines(&mut app, step as u64 * 90).is_empty(), "catching up");
    }
    assert_eq!(lines(&mut app, 4 * 90 + LONG), ["Jira is behind"]);
    // It stays until the bridge has caught up, not only until the next step.
    let to = start + 25 * 3600;
    watch(&mut app, "PAY", "covered", json!([{"from":start,"to":to}]));
    assert_eq!(lines(&mut app, 4 * 90 + LONG + 10), ["Jira is behind"]);
    watch(
        &mut app,
        "PAY",
        "covered",
        json!([{"from":start,"to":now()}]),
    );
    assert!(lines(&mut app, 4 * 90 + LONG + 20).is_empty());

    // One place that fails every time.
    watch(&mut app, "PAY", "failures", 3);
    assert!(lines(&mut app, 1000).is_empty());
    assert_eq!(lines(&mut app, 1000 + LONG), ["Jira is behind"]);
    watch(&mut app, "PAY", "failures", 0);
    // A rate limit alone delays nothing yet.
    push(
        &mut app,
        "/v1/status",
        json!({"state":"degraded","message":"Rate-limited until 11:40"}),
    );
    assert!(lines(&mut app, 2000).is_empty());
    assert!(lines(&mut app, 2000 + LONG).is_empty());
}

#[test]
fn a_bridge_that_is_back_may_catch_up_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    push(&mut app, "/v1/status", json!({"state":"error"}));
    assert!(lines(&mut app, 0).is_empty());
    assert_eq!(lines(&mut app, LONG), ["Jira is offline"]);
    // Two hours later there is a lot to fetch.
    watch(&mut app, "PAY", "watched_since", now() - 2 * 3600);
    assert_eq!(lines(&mut app, 1000), ["Jira is offline"]);
    push(&mut app, "/v1/status", json!({"state":"ok"}));
    assert!(lines(&mut app, 1001).is_empty(), "catching up");
    assert!(lines(&mut app, 1060).is_empty(), "catching up");
    assert_eq!(lines(&mut app, 1001 + LONG), ["Jira is behind"]);

    // The same once a new token is accepted, also if it was late before.
    push(&mut app, "/v1/hello", hello("needs_settings", "alice"));
    assert_eq!(lines(&mut app, 2000), ["Jira can’t sign in"]);
    assert_eq!(lines(&mut app, 2000 + LONG), ["Jira can’t sign in"]);
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    assert!(lines(&mut app, 2001 + LONG).is_empty(), "catching up");
}

#[test]
fn one_late_place_does_not_hide_or_delay_another_problem() {
    let dir = tempfile::tempdir().unwrap();
    let two = || {
        let mut two = hello("ok", "alice");
        let mut place = two["scopes"][0].clone();
        place["id"] = json!("OPS");
        two["scopes"].as_array_mut().unwrap().push(place);
        two
    };
    // One place fails every time while the other catches up on two days.
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", two());
    let start = now() - 2 * 86400;
    watch(&mut app, "OPS", "watched_since", start);
    watch(&mut app, "PAY", "failures", 3);
    for (seconds, hours) in [(0, 1), (60, 6), (110, 12)] {
        let to = start + hours * 3600;
        watch(&mut app, "OPS", "covered", json!([{"from":start,"to":to}]));
        watch(&mut app, "PAY", "next_due", now() + seconds as i64);
        assert!(lines(&mut app, seconds).is_empty());
    }
    assert_eq!(lines(&mut app, 125), ["Jira is behind"]);

    // Places that become late during an outage don't make it a new one.
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", two());
    push(&mut app, "/v1/status", json!({"state":"error"}));
    assert!(lines(&mut app, 0).is_empty());
    for (seconds, place) in [(60, "PAY"), (110, "OPS")] {
        watch(&mut app, place, "watched_since", start);
        assert!(lines(&mut app, seconds).is_empty());
    }
    assert_eq!(lines(&mut app, 125), ["Jira is offline"]);
}

#[test]
fn a_bridge_that_ends_after_every_start_has_a_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    watch(&mut app, "PAY", "watched_since", now() - 2 * 3600);
    let id = app.state.connections[0].id;
    for start in 0..8 {
        // It is up for five seconds and gone for fifteen.
        push(&mut app, "/v1/status", json!({"state":"ok"}));
        let up = lines(&mut app, start * 20);
        push(&mut app, "/v1/status", json!({"state":"error"}));
        let down = lines(&mut app, start * 20 + 5);
        let shown = start * 20 >= 120;
        assert_eq!(!up.is_empty(), shown, "{start}");
        assert_eq!(!down.is_empty(), shown || start * 20 + 5 >= 120, "{start}");
    }
    assert!(app.state.troubled.contains(&id));
}

#[test]
fn a_scan_of_yours_that_took_too_long_is_no_lasting_problem() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    let id = app.state.connections[0].id;
    for refused in [false, true] {
        if refused {
            assert!(app.change(|s| {
                let _ = ingest::apply(s, id, Push::ScanFailed);
                Ok(())
            }));
        } else {
            let request = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q";
            let c = &mut Arc::make_mut(&mut app.state).connections[0];
            c.wire.as_mut().unwrap().scan = Some(request.try_into().unwrap());
            push(
                &mut app,
                "/v1/outcomes",
                json!({"outcomes":[{"type":"request","request_id":request,"status":"failed",
                    "at":"2026-01-01T00:00:00Z","events":0,
                    "error":{"code":"expired","message":"It took too long"}}]}),
            );
            assert_eq!(app.state.connections[0].status, "Scan failed");
        }
        for seconds in [0, LONG] {
            assert!(lines(&mut app, seconds).is_empty(), "{refused}");
        }
    }
    // Places that stay late are one.
    watch(&mut app, "PAY", "watched_since", now() - 2 * 3600);
    assert!(lines(&mut app, 0).is_empty());
    assert_eq!(lines(&mut app, LONG), ["Jira is behind"]);
}

#[test]
fn a_bridge_that_the_app_stopped_is_not_one_you_paused() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = jira(dir.path());
    push(&mut app, "/v1/hello", hello("ok", "alice"));
    push(&mut app, "/v1/hello", hello("ok", "bob"));
    assert!(!app.state.connections[0].enabled);
    assert_eq!(lines(&mut app, 0), ["Jira needs attention"]);
    let page = open(&app.state, "Jira needs attention");
    assert!(shows(&page, "Needs attention") && shows(&page, "Account or system changed"));
}

#[test]
fn connections_that_the_update_paused_ask_to_be_reconnected() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _, _) = engine(dir.path());
    let direct = |id, source: Source, enabled: bool, status: &str| Connection {
        id,
        source,
        name: source.name().into(),
        address: "https://example.com".into(),
        enabled,
        status: status.into(),
        credential: "old-key".into(),
        ..Default::default()
    };
    let s = Arc::make_mut(&mut app.state);
    s.connections.clear();
    s.connections
        .push(direct(20, Source::GitLab, true, "Ready"));
    s.connections
        .push(direct(21, Source::Jira, false, "Paused"));
    // The first start after the update, and the next one.
    for _ in 0..2 {
        s.recover();
        s.pause_direct_connections();
    }
    assert_eq!(lines(&mut app, 0), ["Reconnect GitLab"]);
    let page = open(&app.state, "Reconnect GitLab");
    assert!(page.page().contains(&"Reconnect GitLab"));

    // A second registration of the same service took over.
    let s = Arc::make_mut(&mut app.state);
    s.connections.push(Connection {
        id: 22,
        name: "GitLab".into(),
        source: Source::Protocol,
        enabled: true,
        status: "Starting bridge…".into(),
        wire: Some(Box::new(Registration {
            mode: BridgeMode::Builtin(Source::GitLab),
            ..Default::default()
        })),
        ..Default::default()
    });
    app.notice_bridges(Instant::now());
    assert!(proposals(&app.state).lines().is_empty());
}

#[test]
fn a_refused_token_shows_with_the_real_program() {
    use axum::{Router, http::StatusCode};
    let dir = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(dir.path());
    let c = &mut Arc::make_mut(&mut app.state).connections[0];
    c.name = "Jira".into();
    c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(Source::Jira);
    let rt = runtime().unwrap();
    let accept = Arc::new(AtomicBool::new(false));
    let service = Router::new().fallback({
        let accept = accept.clone();
        move |uri: axum::http::Uri| async move {
            if !accept.load(Ordering::SeqCst) {
                return (StatusCode::UNAUTHORIZED, String::from("{}"));
            }
            let body = if uri.path().ends_with("/myself") {
                json!({"accountId":"557058:zed","displayName":"Zed Ward","accountType":"atlassian","active":true})
            } else {
                json!({"issues":[],"isLast":true})
            };
            (StatusCode::OK, body.to_string())
        }
    });
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    rt.spawn(async move { axum::serve(listener, service).await.unwrap() });
    let bridge = jira_bridge::JiraBridge::with_gateway(url.parse().unwrap());
    let server = rt.block_on(Sdk::new(bridge, env).start()).unwrap();
    let save = |app: &mut Engine| {
        pump(app, &rx, |s| {
            s.connections[0].wire.as_ref().unwrap().settings.is_some()
        });
        let c = &app.state.connections[0];
        let base = c.wire.as_ref().unwrap().settings.as_ref().unwrap();
        let put = json!({"base_revision":base.revision,"values":{"site":url,"email":"zed@example.com","projects":["PAY"]},"secrets":{"api_token":"test-token"}});
        app.configure(c.id, c.revision, serde_json::from_value(put).unwrap());
    };
    save(&mut app);
    pump(&mut app, &rx, |s| {
        s.connections[0]
            .status
            .contains("refused the email and token")
    });
    app.tick();
    assert_eq!(proposals(&app.state).lines(), ["Jira can’t sign in"]);
    let page = open(&app.state, "Jira can’t sign in");
    assert!(shows(
        &page,
        "Check settings · Jira refused the email and token"
    ));
    accept.store(true, Ordering::SeqCst);
    save(&mut app);
    pump(&mut app, &rx, |s| !s.connections[0].account.is_empty());
    assert!(proposals(&app.state).lines().is_empty());
    rt.block_on(server.stop(Duration::from_millis(100)));
}

#[test]
fn a_failed_card_names_its_reason_and_offers_the_same_places_as_a_new_one() {
    let mut w = World::new();
    let id = w.refused();
    let card = card(&w.app.state, id);
    let page = card.page();
    let at = |name: &str| page.iter().position(|s| *s == name).unwrap();
    assert!(at("Put aside") < at("Edit") && at("Edit") < at("Try again"));
}
