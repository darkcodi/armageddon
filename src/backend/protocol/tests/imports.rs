//! Imports of a connection's past, on their way through the coordinator. The bridge is a small
//! HTTP server that only notes what it is asked for. Each test answers in its place.
use super::*;
use crate::history::{Lookback, Progress};
use crate::scans::Window;
use axum::{
    Extension, Router,
    extract::{Path, State as Shared},
    routing::{delete, get, post},
};

const DAY: Time = 86_400;

type Calls = Arc<Mutex<Vec<Value>>>;
struct Rig {
    app: Engine,
    rx: Receiver<Update>,
    dir: tempfile::TempDir,
    _rt: Runtime,
    calls: Calls,
    /// The requests that it can stop working on.
    cancelled: Calls,
    seen: usize,
    hello: Value,
    /// When it has connected.
    at: Time,
}
/// A bridge that has just signed in for the first time.
fn rig(wanted: Lookback, places: &[&str]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let (app, rx, _) = engine(dir.path());
    let rt = runtime().unwrap();
    let calls = Calls::default();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let note = |Shared(calls): Shared<Calls>, body: String| async move {
        let call = serde_json::from_str(&body).unwrap();
        calls.lock().unwrap().push(call);
        (axum::http::StatusCode::ACCEPTED, r#"{"status":"accepted"}"#)
    };
    let cancelled = Calls::default();
    let cancel = |Extension(cancelled): Extension<Calls>, Path(id): Path<String>| async move {
        cancelled.lock().unwrap().push(json!(id));
        axum::http::StatusCode::NO_CONTENT
    };
    let settings = || async { r#"{"revision":"r0","values":{},"secrets_set":[]}"# };
    let save = |body: String| async move {
        if body.contains("refused") {
            (axum::http::StatusCode::CONFLICT, "{}")
        } else {
            let saved = r#"{"revision":"r1","restart_required":false}"#;
            (axum::http::StatusCode::OK, saved)
        }
    };
    let router = Router::new()
        .route("/v1/requests", post(note))
        .route("/v1/requests/{id}", delete(cancel))
        .route("/v1/settings", get(settings).put(save))
        .layer(Extension(cancelled.clone()))
        .with_state(calls.clone());
    rt.spawn(async move { axum::serve(listener, router).await });
    let hello = json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},
        "base_url":format!("http://127.0.0.1:{port}"),
        "system":"gitlab","account":{"id":"alice"},"state":"ok","scopes":[],
        "event_kinds":["change.commented","change.updated"],
        "action_kinds":[{"kind":"test.echo","label":"Test"},{"kind":"change.comment","label":"Comment"},
            {"kind":"change.approve","label":"Approve"}],
        "request_kinds":[{"kind":"test.ping"},{"kind":"scan"},{"kind":"object"},{"kind":"history"}],
        "preconditions":[{"name":"gitlab.head_sha","for":["change.approve","change.comment"],
            "about":"No new commits"}],
        "limits":{"history_seconds":10 * DAY}
    });
    let mut rig = Rig {
        app,
        rx,
        dir,
        _rt: rt,
        calls,
        cancelled,
        seen: 0,
        hello,
        at: 0,
    };
    rig.change(|s| s.connections[0].history.wanted = wanted);
    rig.watch(places);
    rig.at = rig.connection().history.sort_from.unwrap();
    rig
}
/// The settings for a site of Jira. An account has the same id on all of them.
fn jira(site: &str) -> Value {
    json!({"site":format!("https://{site}.atlassian.net"),"email":"sam@example.com"})
}
fn splunk(queries: Value) -> Value {
    json!({"base_url":"https://splunk.example.com:8089","queries":queries,"alert_owners":["zed"]})
}
fn time(at: Time) -> Value {
    json!(jiff::Timestamp::from_second(at).unwrap())
}
fn note(key: &str, scope: &str, at: Time) -> Value {
    json!({"id":format!("gitlab:note:{key}"),"kind":"change.commented","subject":"gitlab:mr:pay/api!1",
        "scope":scope,"occurred_at":time(at),"text":format!("Note {key}")})
}
fn of(call: &Value) -> (&str, Window) {
    let at = |v: &Value| {
        let at: jiff::Timestamp = v.as_str().unwrap().parse().unwrap();
        at.as_second()
    };
    let w = &call["params"]["window"];
    let window = Window {
        from: at(&w["from"]),
        to: at(&w["to"]),
    };
    (call["params"]["scope"].as_str().unwrap(), window)
}
impl Rig {
    fn change(&mut self, f: impl FnOnce(&mut State)) {
        assert!(self.app.change(|s| {
            f(s);
            Ok(())
        }));
    }
    fn command(&mut self, c: Command) {
        let done = self.app.change(|s| s.command(c));
        assert!(done, "{}", self.app.state.notice);
    }
    fn import(&mut self, back: Lookback) {
        self.command(Command::Import(self.connection().id, back));
    }
    fn connection(&self) -> &Connection {
        &self.app.state.connections[0]
    }
    fn state(&self) -> Progress {
        self.connection().import_summary(now()).state
    }
    /// What the bridge sends, and what it gets for it.
    fn push(&mut self, path: &str, body: Value) -> Value {
        let bytes = serde_json::to_vec(&body).unwrap();
        let push = ingest::decode(path, &bytes, 1234).unwrap();
        let id = self.connection().id;
        let session = self.app.protocol.running[&id].session.clone();
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        self.app.receive_wire(Message {
            session,
            push,
            reply,
        });
        answer.try_recv().unwrap().unwrap()
    }
    fn coverage(&self) -> Value {
        let mut s = (*self.app.state).clone();
        ingest::apply(&mut s, self.connection().id, Push::Coverage).unwrap()
    }
    /// Starts the bridge again after a pause.
    fn start(&mut self) {
        let (id, protocol) = (self.connection().id, &mut self.app.protocol);
        let server = protocol.server.as_ref().unwrap();
        let running = Running {
            session: server.register(id, token().unwrap()).unwrap(),
            child: None,
            next_health: now() + 300,
            failures: 0,
        };
        protocol.running.insert(id, running);
    }
    /// Saves other settings for a built-in bridge that has started with the first ones.
    fn configure(&mut self, source: Source, old: &Value, new: &Value) {
        let field = providers::token_field(source);
        self.change(|s| {
            let w = s.connections[0].wire.as_mut().unwrap();
            w.mode = BridgeMode::Builtin(source);
            let saved = json!({"revision":"r0","values":old,"secrets_set":[field]});
            w.settings = Some(serde_json::from_value(saved).unwrap());
        });
        let (id, revision) = (self.connection().id, self.connection().revision);
        let put = json!({"base_revision":"r0","values":new,"secrets":{field:"another"}});
        let put = serde_json::from_value(put).unwrap();
        self.app.configure(id, revision, put);
        assert_eq!(self.app.state.notice, "");
        assert_eq!(self.connection().status, "Saving settings…");
    }
    fn watch(&mut self, places: &[&str]) {
        let scope = |id: &&str| json!({"id":id,"kind":"room","label":id,"interval_seconds":300});
        self.hello["scopes"] = places.iter().map(scope).collect();
        self.change(|s| s.connections[0].wire.as_mut().unwrap().settings = None);
        self.push("/v1/hello", self.hello.clone());
        pump(&mut self.app, &self.rx, |s| {
            s.connections[0].wire.as_ref().unwrap().settings.is_some()
        });
    }
    /// What the bridge finds in its own scans.
    fn scan(&mut self, events: &[Value]) -> Value {
        self.push("/v1/events", json!({"events":events}))
    }
    /// The next window that it is asked for, if there is one.
    fn next(&mut self) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.app.tick();
            while let Ok(m) = self.rx.try_recv() {
                self.app.handle(m);
            }
            if let Some(call) = self.calls.lock().unwrap().get(self.seen) {
                self.seen += 1;
                assert_eq!(call["kind"], "history");
                return Some(call.clone());
            }
            let waits = self.connection().history.asked.as_ref();
            if waits.is_none_or(|asked| asked.answered) {
                return None;
            }
            assert!(Instant::now() < end, "the bridge was never asked");
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn bring(&mut self, call: &Value, events: &[Value]) -> Value {
        let mut events = events.to_vec();
        for e in &mut events {
            e["request_id"] = call["request_id"].clone();
        }
        self.push("/v1/events", json!({"events":events}))
    }
    fn report(&mut self, call: &Value, status: &str, window: Window) -> Value {
        let at = jiff::Timestamp::now();
        let mut report = json!({"scan_id":format!("s-{}", uuid::Uuid::new_v4()),"scope":of(call).0,
            "window":{"from":time(window.from),"to":time(window.to)},"status":status,"events":0,
            "started_at":at,"finished_at":at,"request_id":call["request_id"]});
        if status != "complete" {
            report["error"] = json!({"code":"upstream_error","message":"GitLab says 502."});
        }
        self.push("/v1/scans", json!({"scans":[report]}))
    }
    fn end(&mut self, call: &Value) -> Value {
        self.push(
            "/v1/outcomes",
            json!({"outcomes":[{"type":"request","request_id":call["request_id"],
            "status":"completed","at":jiff::Timestamp::now(),"events":0}]}),
        )
    }
    /// Answers a request with these events of its window.
    fn answer(&mut self, call: &Value, events: &[Value]) {
        let (scope, window) = of(call);
        let on = |e: &&Value| {
            let at: jiff::Timestamp = e["occurred_at"].as_str().unwrap().parse().unwrap();
            e["scope"] == scope && window.contains(at.as_second())
        };
        let events: Vec<_> = events.iter().filter(on).cloned().collect();
        if !events.is_empty() {
            assert_eq!(self.bring(call, &events)["rejected"], json!([]));
        }
        assert_eq!(self.report(call, "complete", window)["accepted"], 1);
        assert_eq!(self.end(call)["accepted"], 1);
    }
    /// Lets the import go on until nothing is left, and counts the requests.
    fn finish(&mut self, events: &[Value]) -> usize {
        let mut count = 0;
        while let Some(call) = self.next() {
            self.answer(&call, events);
            count += 1;
        }
        count
    }
    fn event(&self, key: &str) -> &Event {
        let key = format!("gitlab:note:{key}");
        let mut events = self.app.state.events.iter();
        events.find(|e| e.data.key == key).unwrap()
    }
    fn pending(&self) -> Vec<&str> {
        let events = self.app.state.events.iter().filter(|e| e.pending);
        events
            .map(|e| e.data.key.strip_prefix("gitlab:note:").unwrap())
            .collect()
    }
    /// The Sorting Hat looks at everything that waits, and links nothing.
    fn sort(&mut self) -> usize {
        let mut count = 0;
        self.change(|s| {
            s.begin_sort().unwrap();
            let task = s.tasks.last().unwrap().clone();
            count = task.events.len();
            let row = |&id| Routing {
                event: id,
                event_revision: s.event(id).unwrap().revision,
                reason: "Nothing fits".into(),
                ..Default::default()
            };
            let rows = task.events.iter().map(row).collect();
            s.apply_routing(&task, rows).unwrap();
            s.tasks.last_mut().unwrap().status = "Completed".into();
        });
        count
    }
    fn link(&mut self, key: &str) -> Id {
        let id = self.event(key).id;
        self.change(|s| {
            let stream = s.streams[0].id;
            let e = s.events.iter_mut().find(|e| e.id == id).unwrap();
            e.links.push(stream);
            e.pending = false;
        });
        id
    }
    /// What the Lead drafts after a look at the merge request.
    fn draft(&mut self, event: Id, kind: &str, body: &str) -> Proposal {
        self.change(|s| {
            let e = s.event(event).unwrap();
            let head = e.data.target["v1"]["fields"]["head_sha"].as_str();
            let (item, head) = (
                (e.connection, "gitlab:mr:pay/api!1"),
                head.unwrap_or_default(),
            );
            let (stream, head) = (s.streams[0].id, head.to_owned());
            let mut action = Action {
                event,
                kind: kind.into(),
                body: body.into(),
                ..Default::default()
            };
            action.aim.turn = Some(looked(s, stream, item, stale::COMMIT, &head));
            s.suggest_action(stream, action, false, false).unwrap();
        });
        let draft = self.app.state.proposals.last().unwrap().clone();
        assert_eq!(draft.status, Status::Pending, "{}", draft.note);
        draft
    }
}
/// Nothing has happened but that old events are here: no task, proposal, message, wake, batch,
/// notice or timer.
fn assert_quiet(before: &State, after: &State) {
    let mut after = after.clone();
    after.events = before.events.clone();
    after.connections = before.connections.clone();
    (after.next, after.intake_cursor) = (before.next, before.intake_cursor);
    assert!(after == *before, "{after:#?}");
}

#[test]
fn the_release_check_of_an_import() {
    let mut rig = rig(Lookback::Days(30), &["a", "b"]);
    let at = rig.at;
    let past: Vec<_> = (1..=89)
        .flat_map(|day| {
            let on = |scope| note(&format!("{scope}{day}"), scope, at - day * DAY + 5);
            [on("a"), on("b")]
        })
        .collect();
    let before = rig.app.state.clone();
    let first = rig.next().unwrap();
    assert_eq!(
        of(&first),
        (
            "a",
            Window {
                from: at - 10 * DAY,
                to: at
            }
        )
    );
    assert_eq!(rig.state(), Progress::Running(0.));
    rig.answer(&first, &past);
    assert_eq!(rig.finish(&past), 5);
    assert_eq!(rig.state(), Progress::Complete);
    assert_eq!(rig.app.state.events.len(), 60);
    assert_eq!(rig.connection().import_summary(now()).events, 60);
    assert!(
        rig.app
            .state
            .events
            .iter()
            .all(|e| e.imported && !e.pending)
    );
    assert_quiet(&before, &rig.app.state);

    // Two are sorted by hand, one of them is taken out again.
    let linked = rig.link("a7");
    let gone = rig.link("a8");
    let stream = rig.app.state.streams[0].id;
    let command = Command::Link {
        event: gone,
        revision: rig.event("a8").revision,
        remove: Some(stream),
        add: None,
    };
    rig.command(command);
    rig.change(|s| s.tasks.iter_mut().for_each(|t| t.status = "Stopped".into()));

    // Another two months, with live activity in between, and a restart midway.
    rig.import(Lookback::Days(90));
    let from = rig.connection().history.from.unwrap();
    assert!((at - 90 * DAY..=at - 90 * DAY + 5).contains(&from));
    let before = rig.app.state.clone();
    for _ in 0..3 {
        let call = rig.next().unwrap();
        rig.answer(&call, &past);
    }
    assert_eq!(rig.scan(&[note("new", "a", now())])["accepted"], 1);
    let open = rig.next().unwrap();
    rig.bring(&open, &past[60..70]);
    let count = rig.app.state.events.len();
    reopen(&mut rig.app, rig.dir.path());
    assert_eq!(rig.app.state.events.len(), count);
    assert_eq!(rig.connection().history.sort_from, Some(at));
    // The bridge says hello again, and gets the very same request once more.
    let places = ["a", "b"];
    rig.watch(&places);
    let again = rig.next().unwrap();
    assert_eq!(again, open);
    rig.answer(&again, &past);
    rig.finish(&past);
    assert_eq!(rig.state(), Progress::Complete);
    assert_eq!(rig.app.state.events.len(), 178 + 1);
    let mut keys: Vec<_> = rig.app.state.events.iter().map(|e| &e.data.key).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 179, "nothing is here twice");

    let e = rig.app.state.event(linked).unwrap();
    assert_eq!(e.links, [stream]);
    let e = rig.app.state.event(gone).unwrap();
    assert!(e.links.is_empty() && !e.pending);
    assert_eq!(e.removed_links, [stream]);
    // Only the new one waits for the Sorting Hat, once.
    assert_eq!(rig.pending(), ["new"]);
    let mut after = (*rig.app.state).clone();
    after.sort_at = before.sort_at;
    assert_quiet(&before, &after);
    assert_eq!(rig.sort(), 1);
    rig.scan(&[note("new", "a", now()), note("a7", "a", at - 7 * DAY + 5)]);
    assert!(rig.pending().is_empty());
}

#[test]
fn an_event_exactly_at_the_cutoff_is_live() {
    let mut rig = rig(Lookback::Days(1), &["a"]);
    let at = rig.at;
    assert_eq!(rig.connection().watches["a"].watched_since(), at);
    let edge = [note("live", "a", at), note("old", "a", at - 1)];
    // Whether the import or the scan finds them first makes no difference.
    let call = rig.next().unwrap();
    rig.bring(&call, &edge);
    assert!(rig.pending().is_empty());
    rig.scan(&edge);
    assert_eq!(rig.pending(), ["live"]);
    assert!(rig.event("old").imported && !rig.event("live").imported);
    let more = [note("live2", "a", at), note("old2", "a", at - 1)];
    rig.scan(&more);
    rig.bring(&call, &more);
    assert_eq!(rig.pending(), ["live", "live2"]);
    // Delivered days later, it is still old.
    rig.scan(&[note("old3", "a", at - 1)]);
    assert_eq!(rig.pending(), ["live", "live2"]);
}

#[test]
fn an_import_and_a_scan_that_overlap_route_an_event_once() {
    let mut rig = rig(Lookback::Days(1), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    let (x, y) = (note("x", "a", at + 1), note("y", "a", at + 2));
    // The import is first with one of them, and the scan with the other.
    rig.bring(&call, std::slice::from_ref(&x));
    rig.scan(std::slice::from_ref(&y));
    for _ in 0..2 {
        rig.scan(&[x.clone(), y.clone()]);
        rig.bring(&call, &[x.clone(), y.clone()]);
    }
    assert_eq!(rig.pending(), ["x", "y"]);
    assert_eq!(rig.sort(), 2);
    for _ in 0..2 {
        rig.bring(&call, &[x.clone(), y.clone()]);
        rig.scan(&[x.clone(), y.clone()]);
    }
    assert!(rig.pending().is_empty());
    assert_eq!(rig.app.state.batches.len(), 1);
    assert_eq!(rig.app.state.events.len(), 2);
}

#[test]
fn an_import_leaves_the_record_of_the_scans_alone() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let now = jiff::Timestamp::now();
    let live = json!({"scan_id":"live","scope":"a","window":{"from":time(at - 300),"to":time(at)},
        "status":"complete","events":0,"started_at":now,"finished_at":now});
    rig.push("/v1/scans", json!({"scans":[live]}));
    let mut before = rig.connection().clone();
    let covered = rig.coverage();
    for status in ["complete", "partial", "failed"] {
        let call = rig.next().unwrap();
        assert!(of(&call).1.to <= at - 300);
        rig.bring(&call, &[note(status, "a", at - DAY)]);
        let window = of(&call).1;
        assert_eq!(rig.report(&call, status, window)["accepted"], 1);
        rig.end(&call);
        rig.change(|s| s.connections[0].history.scopes.get_mut("a").unwrap().due = 0);
    }
    let history = rig.connection().history.clone();
    assert_ne!(history, before.history);
    before.history = history;
    assert_eq!(*rig.connection(), before);
    assert_eq!(rig.coverage(), covered);
}

#[test]
fn failed_windows_are_tried_again_when_the_person_asks() {
    let mut rig = rig(Lookback::Days(20), &["a", "b"]);
    let mut failures = 0;
    while let Some(call) = rig.next() {
        let (scope, window) = of(&call);
        if scope == "b" {
            failures += 1;
            rig.report(&call, "failed", window);
            rig.end(&call);
            // Without the wait in between.
            rig.change(|s| s.connections[0].history.scopes.get_mut("b").unwrap().due = 0);
        } else {
            rig.answer(&call, &[]);
        }
    }
    // After six, one older window is tried too.
    assert_eq!(failures, 7);
    let summary = rig.connection().import_summary(now());
    assert_eq!(summary.state, Progress::Partial);
    assert!(summary.places[0].gaps.is_empty());
    let gap = &summary.places[1].gaps[0];
    assert_eq!(gap.why, "GitLab says 502.");
    assert_eq!(
        (gap.window.from, gap.window.to),
        (rig.at - 20 * DAY, rig.at)
    );
    rig.import(Lookback::Now);
    let old = note("b3", "b", rig.at - 3 * DAY);
    assert!(rig.finish(&[old]) > 0);
    assert_eq!(rig.state(), Progress::Complete);
    assert_eq!(rig.app.state.events.len(), 1);
}

#[test]
fn a_cancelled_import_still_takes_a_late_answer() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    let id = rig.connection().id;
    rig.app.cancel_import(id);
    assert_eq!(rig.state(), Progress::Cancelled);
    assert_eq!(rig.next(), None);
    let before = rig.app.state.clone();
    rig.answer(&call, &[note("late", "a", at - DAY)]);
    assert!(rig.event("late").imported && !rig.event("late").pending);
    assert_quiet(&before, &rig.app.state);
    let summary = rig.connection().import_summary(now());
    assert_eq!(summary.state, Progress::Cancelled);
    assert_eq!(summary.places[0].since, at - 10 * DAY);
    assert_eq!(rig.next(), None);
    rig.import(Lookback::Now);
    assert_eq!(rig.finish(&[]), 1);
    assert_eq!(rig.state(), Progress::Complete);
}

#[test]
fn the_end_of_a_request_can_overtake_its_report() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let call = rig.next().unwrap();
    assert_eq!(rig.end(&call)["accepted"], 1);
    let asked = rig.connection().history.asked.clone().unwrap();
    assert!(!asked.answered && asked.until <= now() + 60);
    let window = of(&call).1;
    rig.report(&call, "complete", window);
    assert_eq!(rig.connection().history.scopes["a"].covered, [window]);
    assert_eq!(rig.connection().history.scopes["a"].failures, 0);
    rig.end(&call);
    assert_ne!(rig.next(), None);
}

#[test]
fn a_bridge_that_refuses_a_window_is_left_alone_until_the_person_asks() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let call = rig.next().unwrap();
    let e = p::ErrorDetail::new(p::ErrorCode::InvalidParams, "Unknown window");
    let id = rig.connection().id;
    let request = serde_json::from_value(call["request_id"].clone()).unwrap();
    rig.change(|s| {
        ingest::apply(s, id, Push::Imported(request, Err(Box::new(e)))).unwrap();
    });
    assert_eq!(rig.next(), None);
    let summary = rig.connection().import_summary(now());
    assert_eq!(summary.state, Progress::Partial);
    assert_eq!(summary.places[0].gaps[0].why, "Unknown window");
    assert!(summary.can_retry());
    rig.import(Lookback::Now);
    assert_eq!(rig.finish(&[]), 2);
    assert_eq!(rig.state(), Progress::Complete);
}

#[test]
fn an_event_is_live_where_its_place_was_watched_already() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    // The second place is added later, and its scans begin later.
    rig.change(|s| {
        let c = &mut s.connections[0];
        c.scopes.push("b".into());
        c.prepare_scans(at + 1000, false);
    });
    rig.watch(&["a", "b"]);
    let call = rig.next().unwrap();
    assert_eq!(of(&call).0, "b");
    rig.bring(&call, &[note("x", "b", at + 500)]);
    rig.scan(&[note("x", "b", at + 500)]);
    assert!(rig.pending().is_empty() && rig.event("x").imported);
    rig.scan(&[note("x", "a", at + 500)]);
    assert_eq!(rig.pending(), ["x"]);
    assert_eq!(rig.sort(), 1);
    rig.scan(&[note("x", "b", at + 500), note("x", "a", at + 500)]);
    assert!(rig.pending().is_empty());
}

#[test]
fn only_a_known_request_can_bring_the_past() {
    let mut rig = rig(Lookback::Days(20), &["a", "b"]);
    let at = rig.at;
    let mut call = rig.next().unwrap();
    // It is only good for the place that was asked about.
    let rejected = rig.bring(&call, &[note("b1", "b", at - DAY)]);
    assert_eq!(rejected["rejected"][0]["error"]["code"], "invalid_field");
    // Without a place, it is that of the request.
    let mut e = note("a1", "a", at - DAY);
    e.as_object_mut().unwrap().remove("scope");
    assert_eq!(rig.bring(&call, &[e])["accepted"], 1);
    assert_eq!(rig.event("a1").data.scope, "a");

    call["request_id"] = json!("req_00000000000000000000000000");
    let reply = rig.bring(&call, &[note("a2", "a", at - DAY)]);
    assert_eq!(reply["rejected"][0]["error"]["code"], "invalid_field");
    let before = rig.connection().clone();
    let window = of(&call).1;
    let reply = rig.report(&call, "complete", window);
    assert_eq!(reply["rejected"][0]["error"]["code"], "not_found");
    assert_eq!(rig.end(&call)["rejected"][0]["error"]["code"], "not_found");
    assert_eq!(*rig.connection(), before);
    assert_eq!(rig.app.state.events.len(), 1);
}

#[test]
fn a_place_that_is_gone_gets_nothing_and_a_new_one_gets_its_past() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    rig.change(|s| s.connections[0].wire.as_mut().unwrap().edited = true);
    rig.watch(&["b"]);
    let reply = rig.bring(&call, &[note("a1", "a", at - DAY)]);
    assert_eq!(reply["rejected"].as_array().unwrap().len(), 1);
    let window = of(&call).1;
    let reply = rig.report(&call, "complete", window);
    assert_eq!(reply["rejected"].as_array().unwrap().len(), 1);
    // The bridge isn't kept busy with it.
    let call = rig.next().unwrap();
    assert_eq!(of(&call).0, "b");
    rig.answer(&call, &[note("b1", "b", at - DAY)]);
    rig.finish(&[]);
    assert_eq!(rig.state(), Progress::Complete);
    // Back again, nothing of its past has been read yet.
    rig.watch(&["a", "b"]);
    assert!(rig.finish(&[note("a1", "a", at - DAY)]) > 0);
    assert_eq!(rig.app.state.events.len(), 2);
    assert_eq!(rig.state(), Progress::Complete);
}

#[test]
fn a_bridge_without_history_is_never_asked() {
    let mut rig = rig(Lookback::Now, &["a"]);
    assert_eq!(rig.state(), Progress::NotAsked);
    assert_eq!(rig.next(), None);
    rig.hello["request_kinds"] = json!([{"kind":"test.ping"}]);
    rig.watch(&["a"]);
    let id = rig.connection().id;
    let before = rig.connection().history.clone();
    assert!(
        !rig.app
            .change(|s| s.command(Command::Import(id, Lookback::Days(7))))
    );
    assert!(rig.app.state.notice.contains("can't import older events"));
    assert_eq!(rig.connection().history, before);

    rig.change(|s| {
        s.connections[0].history = Default::default();
        s.connections[0].history.wanted = Lookback::Days(7);
    });
    rig.watch(&["a"]);
    assert_eq!(rig.state(), Progress::Unsupported);
    assert_eq!(rig.next(), None);
    // An update of the bridge can bring it.
    rig.hello["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"history"}]);
    rig.watch(&["a"]);
    assert!(rig.finish(&[]) > 0);
    assert_eq!(rig.state(), Progress::Complete);
}

#[test]
fn the_dates_wait_for_a_bridge_that_can_sign_in() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    rig.change(|s| {
        let c = &mut s.connections[0];
        c.history = Default::default();
        c.history.wanted = Lookback::Days(20);
        c.account.clear();
        // It has named its places days ago, but was never able to read them.
        c.watches.clear();
        c.prepare_scans(now() - 5 * DAY, false);
    });
    let hello = rig.hello.clone();
    rig.hello["state"] = json!("needs_settings");
    rig.hello.as_object_mut().unwrap().remove("account");
    rig.watch(&["a"]);
    assert_eq!(rig.connection().history.from, None);
    assert_eq!(rig.state(), Progress::Waiting);
    assert_eq!(rig.next(), None);
    rig.hello = hello;
    let at = now();
    rig.watch(&["a"]);
    let c = rig.connection();
    let since = c.history.sort_from.unwrap();
    assert!((at..=now()).contains(&since));
    assert_eq!(c.watches["a"].watched_since(), since);
    assert_eq!(c.history.from, Some(since - 20 * DAY));
    assert!(rig.next().is_some());
}

#[test]
fn a_pause_holds_an_import_and_another_server_starts_it_over() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let id = rig.connection().id;
    let call = rig.next().unwrap();
    let events = [note("a1", "a", at - DAY)];
    rig.answer(&call, &events);
    let open = rig.next().unwrap();
    rig.command(Command::Enable(id, false));
    assert_eq!(rig.state(), Progress::Waiting);
    // Bridges don't get another request, and theirs isn't overdue.
    rig.app.tick_imports(now());
    assert!(rig.connection().history.asked.is_some());
    rig.command(Command::Enable(id, true));
    rig.start();
    rig.watch(&["a"]);
    assert_eq!(rig.next(), Some(open.clone()));
    rig.answer(&open, &events);
    // No scan had run before the pause, so they begin only now, maybe a second later.
    rig.finish(&events);
    assert_eq!(rig.state(), Progress::Complete);

    let (one, two) = (jira("one"), jira("two"));
    rig.configure(Source::Jira, &one, &two);
    assert_eq!(rig.connection().history.from, Some(at - 20 * DAY));
    let reply = rig.bring(&open, &events);
    assert_eq!(reply["rejected"].as_array().unwrap().len(), 1);
    rig.watch(&["a"]);
    assert!(rig.finish(&events) >= 2);
    assert_eq!(rig.app.state.events.len(), 1);
    // Without the connection, its events stay.
    rig.command(Command::Disconnect(id));
    rig.app.tick_imports(now());
    assert_eq!(rig.app.state.events.len(), 1);
}

#[test]
fn another_server_is_read_up_to_the_move() {
    let mut rig = rig(Lookback::Days(20), &["assigned"]);
    // Connected five days ago, and scanned ever since.
    let since = now() - 5 * DAY;
    rig.change(|s| {
        let c = &mut s.connections[0];
        c.history = Default::default();
        c.history.wanted = Lookback::Days(20);
        c.watches.clear();
        c.prepare_scans(since, false);
        c.signed_in(since);
    });
    let at = jiff::Timestamp::now();
    let live = json!({"scan_id":"live","scope":"assigned","window":{"from":time(since),"to":at},
        "status":"complete","events":0,"started_at":at,"finished_at":at});
    rig.push("/v1/scans", json!({"scans":[live]}));
    let first = rig.next().unwrap();
    rig.answer(&first, &[]);
    rig.finish(&[]);
    assert_eq!(rig.state(), Progress::Complete);

    rig.configure(Source::Jira, &jira("one"), &jira("two"));
    rig.watch(&["assigned"]);
    let open = rig.next().unwrap();
    // Its live scans go on from now, so nothing else brings this one.
    let found = [note("two", "assigned", now() - 2 * DAY)];
    // The bridge moves on before it has answered. That request says nothing about its scans.
    rig.configure(Source::Jira, &jira("two"), &jira("three"));
    let before = rig.connection().watches.clone();
    let reply = rig.report(&open, "complete", of(&open).1);
    assert_eq!(reply["rejected"][0]["error"]["code"], "not_found");
    assert_eq!(rig.connection().watches, before);
    rig.watch(&["assigned"]);
    rig.finish(&found);
    assert_eq!(rig.state(), Progress::Complete);
    assert_eq!(rig.app.state.events.len(), 1);
    assert!(rig.pending().is_empty());
    // Sorting starts where it did.
    let c = rig.connection();
    assert_eq!(c.watches["assigned"].watched_since(), since);
    assert_eq!(c.history.sort_from, Some(since));
}

#[test]
fn a_place_that_reads_something_else_now_gets_its_past_again() {
    let query =
        |spl: &str| json!([{"name":"errors","query":spl},{"name":"slow","query":"index=web"}]);
    let sentry = |environment: &str| {
        json!({"base_url":"https://sentry.io","organization":"acme","projects":["api"],
            "environments":[environment]})
    };
    for (source, places, old, new) in [
        (
            Source::Splunk,
            &["query:errors", "query:slow", "owner:zed"][..],
            splunk(query("index=app level=EROR")),
            splunk(query("index=app level=ERROR")),
        ),
        (
            Source::Sentry,
            &["project:api", "assigned"],
            sentry("prod"),
            sentry("production"),
        ),
    ] {
        let mut rig = rig(Lookback::Days(20), places);
        rig.finish(&[]);
        assert_eq!(rig.state(), Progress::Complete);
        rig.configure(source, &old, &new);
        // The place has the same name as before. The others have nothing new.
        rig.watch(places);
        assert_ne!(rig.state(), Progress::Complete);
        let found = places.iter().map(|id| note(id, id, rig.at - 3 * DAY));
        let found: Vec<_> = found.collect();
        rig.finish(&found);
        assert_eq!(rig.state(), Progress::Complete);
        let events = rig.app.state.events.iter();
        let events: Vec<_> = events.map(|e| e.data.scope.as_str()).collect();
        assert_eq!(events, places[..1]);
    }
}

#[test]
fn another_query_can_get_the_name_of_an_old_one() {
    let one = json!({"name":"one","query":"index=app"});
    let mut rig = rig(Lookback::Days(20), &["query:one"]);
    let first = splunk(json!([one]));
    rig.finish(&[]);
    // These change nothing about what it finds.
    let mut same = one.clone();
    (same["max_lines"], same["min_count"]) = (json!(200), Value::Null);
    let same = splunk(json!([same]));
    rig.configure(Source::Splunk, &first, &same);
    rig.watch(&["query:one"]);
    assert_eq!(rig.state(), Progress::Complete);

    let none = splunk(json!([]));
    rig.configure(Source::Splunk, &same, &none);
    rig.watch(&["owner:zed"]);
    rig.finish(&[]);
    let other = splunk(json!([{"name":"one","query":"index=web"}]));
    rig.configure(Source::Splunk, &none, &other);
    rig.watch(&["owner:zed", "query:one"]);
    rig.finish(&[note("web", "query:one", rig.at - 3 * DAY)]);
    assert_eq!(rig.state(), Progress::Complete);
    assert_eq!(rig.app.state.events.len(), 1);
}

#[test]
fn nothing_is_asked_of_a_bridge_that_can_have_its_old_settings() {
    let mut rig = rig(Lookback::Days(20), &["assigned"]);
    let open = rig.next().unwrap();
    rig.configure(Source::Jira, &jira("one"), &jira("two"));
    // It stops working on what it was asked for, and can still be at the first site.
    let end = Instant::now() + Duration::from_secs(10);
    while *rig.cancelled.lock().unwrap() != [open["request_id"].clone()] {
        assert!(Instant::now() < end, "the bridge goes on with it");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.next(), None);
    pump(&mut rig.app, &rig.rx, |s| {
        s.connections[0].status == "Settings saved"
    });
    assert_eq!(rig.next(), None);
    rig.watch(&["assigned"]);
    assert!(rig.next().is_some());
}

#[test]
fn a_bridge_that_refuses_new_settings_goes_on_with_its_import() {
    let mut rig = rig(Lookback::Days(20), &["assigned"]);
    rig.configure(Source::Jira, &jira("one"), &jira("refused"));
    assert_eq!(rig.next(), None);
    // It says no hello after that.
    pump(&mut rig.app, &rig.rx, |s| {
        s.connections[0].status.contains("refused")
    });
    rig.finish(&[]);
    assert_eq!(rig.state(), Progress::Complete);
}

#[test]
fn an_import_never_outdates_a_draft_or_counts_as_news() {
    let push = |n: usize, head: &str, at: Time| {
        json!({"id":format!("gitlab:version:pay/api!1:{n}"),"kind":"change.updated",
            "subject":"gitlab:mr:pay/api!1","scope":"a","occurred_at":time(at),"fields":{"head_sha":head}})
    };
    let sha = |c: &str| c.repeat(40);
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let context = |text: &str| json!([{"id":"gitlab:note:0","text":text}]);
    let mut live = note("live", "a", at + 1);
    live["fields"] = json!({"head_sha":sha("b")});
    live["context"] = context("Why?");
    rig.scan(std::slice::from_ref(&live));
    let event = rig.link("live");
    let approval = rig.draft(event, "change.approve", "approve");
    let comment = rig.draft(event, "change.comment", "Looks good");
    assert!(rig.app.state.check_dispatch(&comment).is_ok());
    let before = rig.app.state.clone();

    // Old pushes, comments that were read with some other commit, and another reading of the
    // live one with an edited thread.
    let call = rig.next().unwrap();
    let mut old = note("old", "a", at - DAY);
    old["fields"] = json!({"head_sha":sha("c")});
    let mut again = live.clone();
    again["fields"] = json!({"head_sha":sha("c")});
    again["context"] = context("Why not?");
    again["text"] = json!("Another text");
    let found = [
        push(1, &sha("a"), at - 3 * DAY),
        old,
        again,
        push(2, &sha("d"), at - DAY),
    ];
    assert_eq!(rig.bring(&call, &found)["accepted"], 3);
    assert_quiet(&before, &rig.app.state);
    let s = &rig.app.state;
    assert_eq!(s.event(event).unwrap(), before.event(event).unwrap());
    for draft in [&approval, &comment] {
        assert!(s.outdated(draft, draft.id).is_none());
        assert!(s.behind(draft).is_none());
        assert!(s.check_dispatch(draft).is_ok());
    }
    // Not after a restart either, which looks through everything.
    reopen(&mut rig.app, rig.dir.path());
    let s = &rig.app.state;
    assert_eq!(s.proposal(approval.id).unwrap().status, Status::Pending);
    assert_eq!(s.proposal(comment.id).unwrap().status, Status::Pending);
    assert!(s.tasks.iter().all(|t| t.status == "Completed"));

    // A scan that finds a new commit still does.
    rig.scan(&[push(3, &sha("e"), at + 5)]);
    let s = &rig.app.state;
    assert_eq!(s.proposal(approval.id).unwrap().status, Status::Superseded);
}

#[test]
fn a_draft_for_something_imported_stands_when_more_of_it_comes() {
    let on = |key: &str, at: Time, head: &str| {
        let mut e = note(key, "a", at);
        e["fields"] = json!({"head_sha":head.repeat(40)});
        e
    };
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    rig.bring(&call, &[on("first", at - 2 * DAY, "b")]);
    let event = rig.link("first");
    let draft = rig.draft(event, "change.approve", "approve");
    let before = rig.app.state.clone();
    // It was read later, and the merge request has another commit by then.
    rig.bring(
        &call,
        &[on("second", at - DAY, "c"), on("third", at - 3 * DAY, "d")],
    );
    assert_quiet(&before, &rig.app.state);
    assert!(rig.app.state.check_dispatch(&draft).is_ok());
    reopen(&mut rig.app, rig.dir.path());
    let status = |rig: &Rig| rig.app.state.proposal(draft.id).unwrap().status.clone();
    assert_eq!(status(&rig), Status::Pending);
    // Only a scan says that it is so now.
    rig.scan(&[on("live", at + 1, "c")]);
    assert_eq!(status(&rig), Status::Superseded);
}

#[test]
fn an_old_push_is_not_what_a_lead_goes_by() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let head = |c: &str| json!({"head_sha":c.repeat(40)});
    let push = |n: Time, c: &str| {
        json!({"id":format!("gitlab:version:pay/api!1:{n}"),"kind":"change.updated","scope":"a",
            "subject":"gitlab:mr:pay/api!1","occurred_at":time(at - 9 * DAY + n),"fields":head(c)})
    };
    let mut old = note("old", "a", at - 9 * DAY);
    old["fields"] = head("b");
    let mut live = note("live", "a", at + 1);
    live["fields"] = head("c");
    rig.scan(&[live]);
    let call = rig.next().unwrap();
    rig.bring(&call, &[push(1, "a"), old]);
    let basis = |rig: &mut Rig, keys: &[&str]| {
        let mut s = (*rig.app.state).clone();
        let of = |key: &&str| s.events.iter().find(|e| e.data.key.ends_with(key)).unwrap();
        let events: Vec<_> = keys.iter().map(|key| of(key).clone()).collect();
        let turn = s.queue(1, "Lead", "Look".into(), vec![]).id;
        s.tell(turn, events.iter().flat_map(crate::backend::told::says));
        let mut action = Action {
            event: 0,
            ..Default::default()
        };
        action.aim.turn = Some(turn);
        let ids: Vec<_> = events.iter().map(|e| e.id).collect();
        s.basis(&action, &ids)[ids[0].to_string()]["head_sha"].clone()
    };
    // The live event tells how it is, whichever comes first. Among old ones, a comment was read
    // with the commit of that day, and a push only tells its own.
    for keys in [[":live", "!1:1"], ["!1:1", ":live"]] {
        assert_eq!(basis(&mut rig, &keys), head("c")["head_sha"]);
    }
    for keys in [[":old", "!1:1"], ["!1:1", ":old"]] {
        assert_eq!(basis(&mut rig, &keys), head("b")["head_sha"]);
        let events = &rig.app.state.events;
        let of = |key: &str| events.iter().find(|e| e.data.key.ends_with(key)).unwrap();
        let newest = stale::newest(keys.iter().map(|key| of(key)), stale::COMMIT);
        assert_eq!(newest.unwrap().1, head("b")["head_sha"]);
    }
}

#[test]
fn an_import_is_no_reason_to_say_the_same_again() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    rig.scan(&[note("one", "a", at + 1), note("two", "a", at + 2)]);
    let (one, two) = (rig.link("one"), rig.link("two"));
    let sent = rig.draft(one, "change.comment", "Looks good");
    rig.change(|s| {
        let p = s.proposals.iter_mut().find(|p| p.id == sent.id).unwrap();
        p.status = Status::Sent;
    });
    let repeats = |rig: &Rig| {
        let s = &rig.app.state;
        let mut again = sent.clone();
        (again.id, again.events) = (0, vec![two]);
        s.repeats(&again, s.next)
    };
    assert!(repeats(&rig).is_err());
    let call = rig.next().unwrap();
    rig.bring(&call, &[note("old", "a", at - DAY)]);
    assert!(repeats(&rig).is_err());
    // A new comment is.
    rig.scan(&[note("three", "a", at + 3)]);
    assert_eq!(repeats(&rig), Ok(false));
}

#[test]
fn a_push_that_the_import_finds_first_outdates_a_draft_once_the_scan_has_it() {
    let sha = |c: &str| c.repeat(40);
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let mut live = note("live", "a", at + 1);
    live["fields"] = json!({"head_sha":sha("b")});
    rig.scan(&[live]);
    let event = rig.link("live");
    let draft = rig.draft(event, "change.approve", "approve");
    let push = json!({"id":"gitlab:version:pay/api!1:9","kind":"change.updated","subject":"gitlab:mr:pay/api!1",
        "scope":"a","occurred_at":time(at + 9),"fields":{"head_sha":sha("c")}});
    let call = rig.next().unwrap();
    rig.bring(&call, std::slice::from_ref(&push));
    assert_eq!(
        rig.app.state.proposal(draft.id).unwrap().status,
        Status::Pending
    );
    rig.scan(&[push]);
    assert_eq!(
        rig.app.state.proposal(draft.id).unwrap().status,
        Status::Superseded
    );
    assert!(rig.app.state.events.last().unwrap().pending);
}

#[test]
fn an_import_changes_only_what_nobody_has_dealt_with() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    let keys = ["free", "linked", "removed", "cited", "suggested", "queued"];
    let found = keys.map(|key| note(key, "a", at - DAY));
    rig.bring(&call, &found);
    rig.scan(&[note("scanned", "a", at - DAY), note("waiting", "a", at + 1)]);
    let linked = rig.link("linked");
    let [removed, cited, suggested, queued] =
        ["removed", "cited", "suggested", "queued"].map(|key| rig.event(key).id);
    rig.change(|s| {
        let stream = s.streams[0].id;
        let event = |s: &mut State, id: Id| s.events.iter().position(|e| e.id == id).unwrap();
        let i = event(s, removed);
        s.events[i].removed_links.push(stream);
        s.resort(queued, 1).unwrap();
        s.propose(Proposal {
            stream,
            events: vec![linked, cited],
            change: Change::Action("change.comment".into()),
            ..Default::default()
        });
        s.propose(Proposal {
            events: vec![suggested],
            change: Change::Create,
            body: "Payments".into(),
            ..Default::default()
        });
    });
    let before = rig.app.state.clone();
    let all = keys.iter().chain(&["scanned", "waiting"]);
    let edited: Vec<_> = all
        .map(|key| {
            let mut e = note(key, "a", at - DAY);
            e["text"] = json!("Newer");
            e["location"] = json!({"label":"Elsewhere","ref":"gitlab:project:other"});
            e
        })
        .collect();
    let reply = rig.bring(&call, &edited);
    assert_eq!(reply["updated"], 8);
    assert_quiet(&before, &rig.app.state);
    let changed = before.events.iter().zip(rig.app.state.events.iter());
    let changed = changed.filter(|(old, new)| old != new);
    let changed: Vec<_> = changed.map(|(_, new)| new.data.key.as_str()).collect();
    assert_eq!(changed, ["gitlab:note:free"]);
    let free = rig.event("free");
    assert_eq!((free.data.body.as_str(), free.revision), ("Newer", 2));
    assert_eq!((free.changed, free.imported), (0, true));
    // Once a scan has read it, an import has nothing to add either.
    let mut free = edited[0].clone();
    free["fields"] = json!({"head_sha":"b".repeat(40)});
    rig.scan(std::slice::from_ref(&free));
    let read = rig.event("free").clone();
    assert!(read.imported && read.changed == 0);
    free["fields"] = json!({"head_sha":"c".repeat(40)});
    rig.bring(&call, &[free]);
    assert_eq!(*rig.event("free"), read);
    // The person can still send an imported one to the Sorting Hat, and a retry leaves it there.
    assert_eq!(rig.pending(), ["queued", "waiting"]);
}

#[test]
fn a_scan_that_finds_an_edit_of_something_imported_is_news() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let call = rig.next().unwrap();
    rig.bring(&call, &[note("x", "a", at - DAY)]);
    let event = rig.link("x");
    let draft = rig.draft(event, "change.comment", "I agree");
    let mut e = note("x", "a", at - DAY);
    rig.scan(std::slice::from_ref(&e));
    assert_eq!(
        rig.app.state.proposal(draft.id).unwrap().status,
        Status::Pending
    );
    e["text"] = json!("Never mind");
    rig.scan(&[e]);
    assert_eq!(
        rig.app.state.proposal(draft.id).unwrap().status,
        Status::Superseded
    );
    let e = rig.event("x");
    assert!(e.imported && !e.pending);
}

#[test]
fn imported_events_are_listed_by_their_own_time() {
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    rig.scan(&[note("new", "a", at + 1)]);
    let call = rig.next().unwrap();
    let days = |n: Time| note(&format!("d{n}"), "a", at - n * DAY);
    rig.bring(&call, &[days(2), days(9), days(5)]);
    let newest = rig.app.state.newest_events();
    let keys: Vec<_> = newest.iter().map(|e| e.data.body.as_str()).collect();
    assert_eq!(keys, ["Note new", "Note d2", "Note d5", "Note d9"]);
}

/// How long one push takes in a workspace with a long history. The rest of the time that an
/// import needs belongs to the bridge.
#[test]
#[ignore = "a measurement, run it with --nocapture"]
fn what_a_push_costs_with_many_stored_events() {
    const STORED: usize = 50_000;
    let mut rig = rig(Lookback::Days(20), &["a"]);
    let at = rig.at;
    let full = |n: usize| {
        let mut e = note(&n.to_string(), "a", at - DAY - n as Time);
        e["text"] = json!("One slow client starves the other when both share a budget. ".repeat(6));
        e["subject_title"] = json!("!1 Retry budget for the payment client");
        e["actor"] = json!({"id":"19","name":"dana","display_name":"Dana Kim"});
        e["location"] = json!({"ref":"gitlab:project:pay/api","label":"pay/api"});
        e["url"] = json!(format!(
            "https://gitlab.example.com/pay/api/-/merge_requests/1#note_{n}"
        ));
        e["context"] = json!([{"id":"gitlab:note:0","actor":{"id":"7","name":"sam"},"text":"Why two budgets?"}]);
        e["refs"] = json!(["jira:issue:PAY-421", "gitlab:mr:pay/api!2"]);
        e["fields"] =
            json!({"head_sha":"a".repeat(40),"status":"opened","path":"src/client.rs","line":31});
        e
    };
    let call = rig.next().unwrap();
    let mut slowest = Duration::ZERO;
    let start = Instant::now();
    for batch in 0..STORED / 500 {
        let events: Vec<_> = (batch * 500..(batch + 1) * 500).map(full).collect();
        let start = Instant::now();
        assert_eq!(rig.bring(&call, &events)["accepted"], 500);
        slowest = slowest.max(start.elapsed());
    }
    println!(
        "{STORED} events in {:?}, the slowest 500 in {slowest:?}",
        start.elapsed()
    );
    let again: Vec<_> = (0..500).map(full).collect();
    for (what, events) in [("500 again", &again[..]), ("one again", &again[..1])] {
        let start = Instant::now();
        rig.bring(&call, events);
        println!("{what} in {:?}", start.elapsed());
    }
    let start = Instant::now();
    rig.scan(&[note("new", "a", at + 1)]);
    println!("one from a scan in {:?}", start.elapsed());
    let window = of(&call).1;
    let start = Instant::now();
    rig.report(&call, "complete", window);
    println!("a report in {:?}", start.elapsed());
}
