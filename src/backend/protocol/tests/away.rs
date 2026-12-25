//! A bridge that can't sign in for a while, a renamed place, a new display name and an updated
//! bridge: what the person decided and what the bridge was watching stays.
use super::*;
use axum::{
    Router,
    extract::State as Shared,
    http::{Method, StatusCode, Uri},
};
use std::path::Path;

fn room(id: &str, label: &str) -> Value {
    json!({"id":id,"kind":"room","label":label,"interval_seconds":300})
}
fn signed_in(rooms: &[Value]) -> Value {
    json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"echo","state":"ok","account":{"id":"alice","display_name":"Alice"},"scopes":rooms,
        "event_kinds":["message.channel"],
        "action_kinds":[
            {"kind":"test.echo","label":"Test"},
            {"kind":"message.send","label":"Send"},
            {"kind":"message.react","label":"React"},
            {"kind":"x.echo.mark","label":"Mark","payload_schema":{"type":"object"}}
        ],
        "request_kinds":[{"kind":"test.ping"},{"kind":"scan"},{"kind":"search"},{"kind":"x.echo.peek"}]
    })
}
// What every built-in bridge says while its service can't be reached.
fn offline() -> Value {
    let mut h = signed_in(&[]);
    h["state"] = json!("error");
    h["message"] = json!("No network. Trying again in a minute");
    h["account"] = Value::Null;
    h["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"search"},{"kind":"x.echo.peek"}]);
    h
}
fn push(s: &mut State, path: &str, body: &Value) -> Result<Value, ApiError> {
    push_to(s, s.connections[0].id, path, body)
}
fn push_to(s: &mut State, id: Id, path: &str, body: &Value) -> Result<Value, ApiError> {
    ingest::apply(
        s,
        id,
        ingest::decode(path, &serde_json::to_vec(body).unwrap(), 1234)?,
    )
}
fn greet(s: &mut State, hello: &Value) {
    push(s, "/v1/hello", hello).unwrap();
}
fn time(at: Time) -> String {
    jiff::Timestamp::from_second(at).unwrap().to_string()
}
fn deliver(s: &mut State, n: u32, scope: &str, at: Time) {
    let event = json!({
        "id":format!("echo:msg:{n}"),"subject":format!("echo:msg:{n}"),"kind":"message.channel",
        "scope":scope,"occurred_at":time(at),"text":"hello","location":{"label":"Room","ref":"echo:channel:one"}
    });
    let answer = push(s, "/v1/events", &json!({"events":[event]})).unwrap();
    assert_eq!(answer["accepted"], 1);
}
fn scanned(s: &mut State, scope: &str, from: Time, to: Time) {
    let report = json!({
        "scan_id":format!("{scope}-{to}"),"scope":scope,"window":{"from":time(from),"to":time(to)},
        "status":"complete","events":0,"started_at":time(to),"finished_at":time(to)
    });
    let answer = push(s, "/v1/scans", &json!({"scans":[report]})).unwrap();
    assert_eq!(answer["accepted"], 1);
}
fn allow(s: &mut State, kind: &str, level: Policy) {
    let id = s.connections[0].id;
    s.command(Command::Policy(id, kind.into(), level)).unwrap();
}
fn policy(s: &State, kind: &str) -> Policy {
    let policies = &s.connections[0].policies;
    policies.get(kind).copied().unwrap_or_default()
}
// A write that waits for the person, whatever its permission.
fn draft(s: &mut State, kind: &str, body: &str) -> Id {
    let (stream, event) = (s.streams[0].id, s.events[0].id);
    let action = Action {
        event,
        kind: kind.into(),
        body: body.into(),
        ..Default::default()
    };
    s.suggest_action(stream, action, false, true).unwrap();
    let row = s.proposals.last().unwrap();
    assert_eq!(row.status, Status::Pending);
    row.id
}
/// A bridge that has watched two rooms for an hour, with one event and the person's permissions.
fn watching(dir: &Path) -> State {
    let (app, _, _) = engine(dir);
    let mut s = (*app.state).clone();
    let at = now();
    greet(
        &mut s,
        &signed_in(&[room("one", "One"), room("two", "Two")]),
    );
    s.connections[0].watches.clear();
    s.connections[0].prepare_scans(at - 3600, false);
    for scope in ["one", "two"] {
        scanned(&mut s, scope, at - 3600, at - 1200);
    }
    deliver(&mut s, 1, "one", at - 1800);
    s.events[0].links.push(s.streams[0].id);
    for (kind, level) in [
        ("message.react", Policy::Never),
        ("message.send", Policy::Countdown(60)),
        ("x.echo.mark", Policy::Always),
        ("search", Policy::Always),
        ("x.echo.peek", Policy::Never),
    ] {
        allow(&mut s, kind, level);
    }
    s
}
/// Start without a network, sign in later, then rename a room and the person.
fn starts() -> [Value; 3] {
    let rooms = [room("one", "Renamed"), room("two", "Two")];
    let mut renamed = signed_in(&rooms);
    renamed["account"]["display_name"] = json!("Alice B.");
    [
        offline(),
        signed_in(&[room("one", "One"), room("two", "Two")]),
        renamed,
    ]
}

/// The countdown on its page follows the bridge's own schedule.
#[test]
fn the_next_scan_is_an_interval_after_the_last_one_began() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let start = now();
    let mut n = 0;
    let mut report = |s: &mut State, scope: &str, began: Time, to: Time, request: Option<&str>| {
        n += 1;
        let mut report = json!({
            "scan_id":format!("next-{n}"),"scope":scope,"window":{"from":time(to-1200),"to":time(to)},
            "status":"complete","events":0,"started_at":time(began),"finished_at":time(began.max(now()))
        });
        if let Some(request) = request {
            report["request_id"] = json!(request);
        }
        let answer = push(s, "/v1/scans", &json!({"scans":[report]})).unwrap();
        assert_eq!(answer["accepted"], 1);
    };
    let next = |s: &State| s.connections[0].next_scan();

    // The scans took a while. They count from their beginning, and the earliest place is next.
    report(&mut s, "one", start - 40, start - 40, None);
    report(&mut s, "two", start - 30, start - 30, None);
    assert_eq!(next(&s), Some(start - 40 + 300));

    // Scan now doesn't move the schedule.
    let request = "req_00000000000000000000000000";
    let request_id = request.try_into().unwrap();
    s.connections[0].wire.as_mut().unwrap().scan = Some(request_id);
    report(&mut s, "one", start, start, Some(request));
    assert_eq!(next(&s), Some(start - 40 + 300));

    // The same hello again changes nothing, and a clock that is ahead can't delay it for long.
    let rooms = [room("one", "One"), room("two", "Two")];
    greet(&mut s, &signed_in(&rooms));
    assert_eq!(next(&s), Some(start - 40 + 300));
    report(&mut s, "one", start + 9000, start, None);
    report(&mut s, "two", start + 9000, start, None);
    assert!((start + 300..=now() + 300).contains(&next(&s).unwrap()));

    // Nobody knows while it is paused or can't reach its service.
    s.connections[0].enabled = false;
    assert_eq!(next(&s), None);
    s.connections[0].enabled = true;
    greet(&mut s, &offline());
    assert_eq!(next(&s), None);
    greet(&mut s, &signed_in(&rooms));
    assert!(next(&s).is_some());

    // It has started again, and says when it scans with its first report.
    s.recover();
    assert_eq!(next(&s), None);
    greet(&mut s, &signed_in(&rooms));
    assert_eq!(next(&s), None);
    report(&mut s, "one", start - 5, start - 5, None);
    assert_eq!(next(&s), Some(start - 5 + 300));

    // A place without an interval is never scanned by itself.
    let mut quiet = rooms;
    quiet[0]["interval_seconds"] = Value::Null;
    greet(&mut s, &signed_in(&quiet));
    assert_eq!(next(&s), None);
}

#[test]
fn a_bridge_that_catches_up_scans_again_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    s.connections[0].watches.clear();
    s.connections[0].prepare_scans(now() - 7200, false);
    scanned(&mut s, "one", now() - 7200, now() - 3600);
    assert!(s.connections[0].next_scan().unwrap() <= now());
}

#[test]
fn permissions_outlast_an_offline_start_and_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let chosen = s.connections[0].policies.clone();
    s.recover();
    for hello in starts() {
        greet(&mut s, &hello);
        assert_eq!(s.connections[0].policies, chosen, "after {hello}");
        assert!(s.notice.is_empty());
    }
}

#[test]
fn waiting_drafts_outlast_an_offline_start_and_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let id = draft(&mut s, "message.send", "hello");
    let waiting = s.proposal(id).unwrap().clone();
    s.recover();
    for hello in starts() {
        greet(&mut s, &hello);
        assert_eq!(s.proposal(id), Some(&waiting), "after {hello}");
        // Nothing leaves while nobody is signed in, and the card can still be sent later.
        let away = hello["account"].is_null();
        assert_eq!(s.check_dispatch(&waiting).is_err(), away);
        assert_eq!(s.clone().decide(id, waiting.revision, true).is_err(), away);
    }
}

#[test]
fn places_and_their_coverage_outlast_an_offline_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let before = s.connections[0].clone();
    s.recover();
    for hello in starts() {
        greet(&mut s, &hello);
        let c = &s.connections[0];
        assert_eq!(c.scopes, before.scopes, "after {hello}");
        assert_eq!(c.watches, before.watches);
        assert_eq!(c.coverage, before.coverage);
        assert_eq!(c.interval, before.interval);
        let complete = |c: &Connection| c.wire.as_ref().unwrap().complete.clone();
        assert_eq!(complete(c), complete(&before));
    }
}

/// It works, but leaves out who is signed in, or what it watches.
#[test]
fn what_a_working_bridge_leaves_out_is_not_gone() {
    let mut nobody = signed_in(&[room("one", "One")]);
    nobody["account"] = Value::Null;
    nobody["action_kinds"] = json!([{"kind":"test.echo","label":"Test"}]);
    for hello in [nobody, signed_in(&[])] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        let id = draft(&mut s, "message.send", "hello");
        let before = s.connections[0].clone();
        greet(&mut s, &hello);
        let c = &s.connections[0];
        assert_eq!(c.scopes, before.scopes, "after {hello}");
        assert_eq!(c.watches, before.watches);
        assert_eq!(c.actions, before.actions);
        assert_eq!(c.policies, before.policies);
        assert_eq!(s.proposal(id).unwrap().status, Status::Pending);
    }
}

#[test]
fn the_settings_stay_open_while_a_bridge_says_the_same_again() {
    for hello in [offline(), signed_in(&[])] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        greet(&mut s, &hello);
        // They are read after every hello.
        let settings = json!({"revision":"r1","values":{"rooms":["one"]},"secrets_set":[]});
        let settings = serde_json::from_value(settings).unwrap();
        let (id, revision) = (s.connections[0].id, s.connections[0].revision);
        ingest::apply(&mut s, id, Push::Settings(revision, Some(settings))).unwrap();
        greet(&mut s, &hello);
        let w = s.connections[0].wire.as_ref().unwrap();
        assert!(w.settings.is_some(), "after {hello}");
    }
}

#[test]
fn what_came_in_before_a_late_sign_in_is_sorted() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    s.recover();
    let [offline, signed_in, _] = starts();
    greet(&mut s, &offline);
    greet(&mut s, &signed_in);
    // The last complete scan ended 20 minutes ago, and the bridge was first connected an hour ago.
    deliver(&mut s, 2, "one", now() - 600);
    deliver(&mut s, 3, "one", now() - 7200);
    let pending: Vec<_> = s.events.iter().map(|e| e.pending).collect();
    assert_eq!(pending, [true, true, false]);
}

#[test]
fn what_a_bridge_still_had_to_deliver_is_taken_while_it_cannot_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    s.recover();
    greet(&mut s, &offline());
    deliver(&mut s, 2, "one", now() - 1200);
    assert!(s.events[1].pending);
    scanned(&mut s, "one", now() - 1200, now() - 1100);
}

#[test]
fn a_first_sign_in_sorts_only_what_comes_in_from_then_on() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, _) = engine(dir.path());
    let mut s = (*app.state).clone();
    greet(&mut s, &offline());
    assert!(s.connections[0].watches.is_empty());
    greet(&mut s, &signed_in(&[room("one", "One")]));
    deliver(&mut s, 1, "one", now() - 60);
    deliver(&mut s, 2, "one", now() + 1);
    let pending: Vec<_> = s.events.iter().map(|e| e.pending).collect();
    assert_eq!(pending, [false, true]);
}

#[test]
fn an_updated_bridge_asks_again_only_for_what_changed_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    s.connections[0].name = "Rooms".into();
    let mark = draft(&mut s, "x.echo.mark", "{}");
    let send = draft(&mut s, "message.send", "hello");
    let mut h = signed_in(&[room("one", "One"), room("two", "Two")]);
    h["bridge"]["version"] = json!("2");
    h["action_kinds"][3]["payload_schema"] = json!({"type":"object","required":["everywhere"]});
    h["action_kinds"][2]["description"] = json!("Adds a reaction");
    h["request_kinds"][2]["label"] = json!("Search rooms");
    greet(&mut s, &h);
    assert_eq!(policy(&s, "x.echo.mark"), Policy::Ask);
    assert_eq!(policy(&s, "message.send"), Policy::Countdown(60));
    assert_eq!(policy(&s, "message.react"), Policy::Never);
    assert_eq!(policy(&s, "search"), Policy::Always);
    assert_eq!(policy(&s, "x.echo.peek"), Policy::Never);
    assert_eq!(s.proposal(mark).unwrap().status, Status::Superseded);
    let waiting = s.proposal(send).unwrap();
    assert_eq!(waiting.status, Status::Pending);
    s.check_dispatch(waiting).unwrap();
    assert_eq!(
        s.notice,
        "Rooms was updated. Some permissions are back to Ask."
    );
}

#[test]
fn an_updated_bridge_cannot_use_an_approval_given_before() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let id = draft(&mut s, "x.echo.mark", "{}");
    s.decide(id, s.proposal(id).unwrap().revision, true)
        .unwrap();
    s.check_dispatch(s.proposal(id).unwrap()).unwrap();
    let mut h = signed_in(&[room("one", "One"), room("two", "Two")]);
    h["action_kinds"][3]["description"] = json!("Marks it in every room");
    greet(&mut s, &h);
    assert!(s.check_dispatch(s.proposal(id).unwrap()).is_err());
}

/// Trying again is for what the person approved, and the bridge does something else now.
#[test]
fn an_updated_bridge_cannot_use_a_failed_approval_either() {
    for updated in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        let id = draft(&mut s, "x.echo.mark", "{}");
        let approve = |s: &mut State| s.decide(id, s.proposal(id).unwrap().revision, true);
        approve(&mut s).unwrap();
        s.dispatched(id, Err("The room is locked".into()));
        assert_eq!(s.proposal(id).unwrap().status, Status::Failed);
        let mut h = signed_in(&[room("one", "One"), room("two", "Two")]);
        if updated {
            h["action_kinds"][3]["description"] = json!("Marks it in every room");
        }
        greet(&mut s, &h);
        approve(&mut s).unwrap();
        let p = s.proposal(id).unwrap();
        let expected = if updated {
            Status::Superseded
        } else {
            Status::Sending
        };
        assert_eq!(p.status, expected, "{}", p.note);
    }
}

#[test]
fn a_permission_never_moves_from_a_lookup_to_an_action() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    allow(&mut s, "x.echo.peek", Policy::Always);
    let mut h = signed_in(&[room("one", "One"), room("two", "Two")]);
    h["request_kinds"].as_array_mut().unwrap().pop();
    greet(&mut s, &h);
    assert_eq!(policy(&s, "x.echo.peek"), Policy::Always);
    let peek = json!({"kind":"x.echo.peek","label":"Peek","payload_schema":{"type":"object"}});
    h["action_kinds"].as_array_mut().unwrap().push(peek);
    greet(&mut s, &h);
    assert_eq!(policy(&s, "x.echo.peek"), Policy::Ask);
    // An action that went away and came back may be another one.
    allow(&mut s, "x.echo.peek", Policy::Always);
    let peek = h["action_kinds"].as_array_mut().unwrap().pop().unwrap();
    greet(&mut s, &h);
    h["action_kinds"].as_array_mut().unwrap().push(peek);
    greet(&mut s, &h);
    assert_eq!(policy(&s, "x.echo.peek"), Policy::Ask);
}

#[test]
fn a_draft_whose_action_or_checks_are_gone_is_outdated() {
    for gone in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        let send = draft(&mut s, "message.send", "hello");
        let mark = draft(&mut s, "x.echo.mark", "{}");
        // Linked to another workstream or sorted since. That is no reason.
        s.events[0].revision += 1;
        let mut h = signed_in(&[room("one", "One"), room("two", "Two")]);
        if gone {
            h["action_kinds"].as_array_mut().unwrap().remove(1);
        } else {
            h["preconditions"] = json!([{"name":"echo.quiet","for":["message.send"],"about":"The room is quiet","default":true}]);
        }
        greet(&mut s, &h);
        assert_eq!(s.proposal(send).unwrap().status, Status::Superseded);
        assert_eq!(s.proposal(mark).unwrap().status, Status::Pending);
    }
}

#[test]
fn an_update_that_first_starts_offline_outdates_a_draft_too() {
    let check = json!([{"name":"echo.quiet","for":["message.send"],"about":"The room is quiet","default":true}]);
    let [mut offline, mut signed_in, _] = starts();
    offline["preconditions"] = check.clone();
    signed_in["preconditions"] = check;
    let mut failed = signed_in.clone();
    failed["state"] = json!("error");
    for (first, path, then) in [
        (offline, "/v1/hello", signed_in),
        // A custom bridge may name its account all the time and work again without a new hello.
        (failed, "/v1/status", json!({"state":"ok"})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        let send = draft(&mut s, "message.send", "hello");
        let mark = draft(&mut s, "x.echo.mark", "{}");
        s.recover();
        greet(&mut s, &first);
        push(&mut s, path, &then).unwrap();
        let row = s.proposal(send).unwrap();
        assert_eq!(row.status, Status::Superseded, "after {path}");
        assert_eq!(row.note, "The bridge was updated");
        s.check_dispatch(s.proposal(mark).unwrap()).unwrap();
    }
}

#[test]
fn a_draft_outlasts_a_start_after_its_event_was_linked_elsewhere_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let id = draft(&mut s, "message.send", "hello");
    s.command(Command::Create {
        name: "Another".into(),
        first: String::new(),
        group: String::new(),
    })
    .unwrap();
    s.command(Command::Link {
        event: s.events[0].id,
        revision: s.events[0].revision,
        add: Some(s.streams[1].id),
        remove: None,
    })
    .unwrap();
    let waiting = s.proposal(id).unwrap().clone();
    s.recover();
    for hello in starts() {
        greet(&mut s, &hello);
        assert_eq!(s.proposal(id), Some(&waiting), "after {hello}");
    }
}

#[test]
fn another_account_still_stops_the_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let id = draft(&mut s, "message.send", "hello");
    greet(&mut s, &offline());
    let mut h = signed_in(&[room("one", "One")]);
    h["account"]["id"] = json!("mallory");
    assert!(push(&mut s, "/v1/hello", &h).is_err());
    assert!(!s.connections[0].enabled);
    assert_eq!(
        s.connections[0].status,
        "Account or system changed. Register a separate bridge."
    );
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
}

/// Watches the rooms in its settings, once it can sign in.
struct Rooms(Arc<AtomicBool>);
impl Bridge for Rooms {
    fn describe(&self) -> Describe {
        Describe::new("Rooms", "1.0", "echo")
            .settings_schema(json!({"type":"object","properties":{"rooms":{"type":"array","items":{"type":"string"}}}}))
            .event_kinds(["message.channel"])
    }
    async fn configure(&self, settings: &Settings, _: &Ctx) -> Configured {
        if !self.0.load(Ordering::SeqCst) {
            return Configured::error("No network");
        }
        let alice = serde_json::from_value(json!({"id":"alice"})).unwrap();
        settings
            .value::<Vec<String>>("rooms")
            .unwrap_or_default()
            .iter()
            .fold(Configured::ok().account(alice), |c, name| {
                c.scope(
                    serde_json::from_value(json!({"id":name,"kind":"room","label":name})).unwrap(),
                )
            })
    }
}

fn save(app: &mut Engine, values: Value, secrets: Value) {
    let c = &app.state.connections[0];
    let saved = c.wire.as_ref().unwrap().settings.as_ref().unwrap();
    let put = json!({"base_revision":saved.revision,"values":values,"secrets":secrets});
    let (id, revision) = (c.id, c.revision);
    app.configure(id, revision, serde_json::from_value(put).unwrap());
    assert!(app.state.notice.is_empty(), "{}", app.state.notice);
}
fn announced(s: &State, state: p::BridgeState) -> bool {
    let w = s.connections[0].wire.as_ref().unwrap();
    w.online && w.settings.is_some() && w.hello.as_ref().is_some_and(|h| h.state == state)
}
/// Close the app and open it again on the same profile. The bridge keeps its folder and token.
fn reopen(mut app: Engine, profile: &Path, env: &mut Env) -> (Engine, Receiver<Update>) {
    assert!(app.change(|s| {
        s.recover();
        Ok(())
    }));
    drop(app);
    let (mut store, saved) = Store::open(profile).unwrap();
    let mut state = saved.clone();
    state.recover();
    store.commit(&saved, &state).unwrap();
    let spare = tempfile::tempdir().unwrap();
    let (mut app, rx, _) = engine(spare.path());
    let srv = Server::bind(app.out.clone(), 0).unwrap();
    env.daemon = format!("http://127.0.0.1:{}", srv.port).parse().unwrap();
    let id = state.connections[0].id;
    let token = Zeroizing::new(env.token.expose().to_string());
    app.protocol.running = HashMap::from([(
        id,
        Running {
            session: srv.register(id, token).unwrap(),
            child: None,
            next_health: now() + 300,
            failures: 0,
        },
    )]);
    app.protocol.server = Some(srv);
    app.store = store;
    app.state = Arc::new(state);
    (app, rx)
}

#[test]
fn a_place_leaves_only_when_the_person_removes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, mut env) = engine(tmp.path());
    let rt = runtime().unwrap();
    let up = Arc::new(AtomicBool::new(true));
    let start = |env: &Env| {
        rt.block_on(Sdk::new(Rooms(up.clone()), env.clone()).start())
            .unwrap()
    };
    let rooms = |s: &State| {
        let names = s.connections[0].watches.keys();
        names.cloned().collect::<Vec<_>>()
    };
    let server = start(&env);
    pump(&mut app, &rx, |s| announced(s, p::BridgeState::Ok));
    save(&mut app, json!({"rooms":["one","two"]}), json!({}));
    let ready = |s: &State| announced(s, p::BridgeState::Ok);
    pump(&mut app, &rx, |s| ready(s) && rooms(s) == ["one", "two"]);
    save(&mut app, json!({"rooms":["one"]}), json!({}));
    pump(&mut app, &rx, |s| ready(s) && rooms(s) == ["one"]);

    // Offline over a restart, and then for new settings.
    rt.block_on(server.stop(Duration::from_millis(100)));
    up.store(false, Ordering::SeqCst);
    let (mut app, rx) = reopen(app, tmp.path(), &mut env);
    let server = start(&env);
    pump(&mut app, &rx, |s| announced(s, p::BridgeState::Error));
    assert_eq!(rooms(&app.state), ["one"]);
    save(&mut app, json!({"rooms":[]}), json!({}));
    pump(&mut app, &rx, |s| announced(s, p::BridgeState::Error));
    assert_eq!(rooms(&app.state), ["one"]);

    // Signed in without any room, as the person wanted.
    up.store(true, Ordering::SeqCst);
    server.ctx().reconfigure();
    pump(&mut app, &rx, ready);
    assert!(rooms(&app.state).is_empty());
    rt.block_on(server.stop(Duration::from_millis(100)));
}

/// GitLab with one account, whose review every merge request waits for.
#[derive(Default)]
struct World {
    down: AtomicBool,
    reviews: Mutex<Vec<Value>>,
    written: Mutex<Vec<String>>,
}
async fn gitlab(
    Shared(world): Shared<Arc<World>>,
    method: Method,
    uri: Uri,
    body: String,
) -> (StatusCode, String) {
    let ann = json!({"id":1,"username":"ann","name":"Ann"});
    let reviews = world.reviews.lock().unwrap().clone();
    let path = uri.path();
    let one = |mr: &&Value| path.ends_with(&format!("/merge_requests/{}", mr["iid"]));
    if world.down.load(Ordering::SeqCst) {
        return (StatusCode::BAD_GATEWAY, "{}".into());
    }
    if method == Method::POST {
        world.written.lock().unwrap().push(format!("{path} {body}"));
        let note =
            json!({"id":950,"body":"Thanks","author":ann,"created_at":time(now()),"system":false});
        return (StatusCode::CREATED, note.to_string());
    }
    let found = if path == "/api/v4/user" {
        ann
    } else if path == "/api/v4/merge_requests"
        && uri.query().is_some_and(|q| q.contains("reviewer_id"))
    {
        json!(reviews)
    } else {
        reviews.iter().find(one).cloned().unwrap_or(json!([]))
    };
    (StatusCode::OK, found.to_string())
}
fn review(iid: u32, at: Time) -> Value {
    json!({
        "iid":iid,"project_id":3,"title":format!("Change {iid}"),"description":"Text","state":"opened",
        "created_at":time(at),"updated_at":time(at),"author":{"id":12,"username":"sam","name":"Sam"},
        "reviewers":[{"id":1,"username":"ann","name":"Ann"}],"source_branch":"b","target_branch":"main",
        "draft":false,"sha":"a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
        "web_url":format!("https://gitlab.example.com/pay/api/-/merge_requests/{iid}"),
        "references":{"full":format!("pay/api!{iid}")}
    })
}
fn on(s: &State, iid: u32) -> Option<&Event> {
    let subject = format!("gitlab:mr:pay/api!{iid}");
    s.events.iter().find(|e| e.data.target["object"] == subject)
}
/// The next second, so that what follows happened later than what came before.
fn next_second() -> Time {
    let before = now();
    while now() == before {
        thread::sleep(Duration::from_millis(20));
    }
    now()
}

/// Take in one update. The settings, which are there, must stay.
fn says_hello(app: &mut Engine, rx: &Receiver<Update>) -> bool {
    let update = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let hello = matches!(&update, Update::Wire(m) if matches!(m.push, Push::Hello(_)));
    app.handle(update);
    let w = app.state.connections[0].wire.as_ref().unwrap();
    assert!(w.settings.is_some(), "the settings are gone");
    hello
}

#[test]
fn gitlab_goes_on_where_it_was_after_a_start_without_a_network() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, mut env) = engine(tmp.path());
    let rt = runtime().unwrap();
    let world = Arc::new(World::default());
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(gitlab).with_state(world.clone());
    rt.spawn(async move { axum::serve(listener, router).await.unwrap() });
    let start = |env: &Env| {
        rt.block_on(Sdk::new(gitlab_bridge::GitLabBridge::new(), env.clone()).start())
            .unwrap()
    };
    world.reviews.lock().unwrap().push(review(7, now() - 60));
    let server = start(&env);
    pump(&mut app, &rx, |s| {
        announced(s, p::BridgeState::NeedsSettings)
    });
    save(
        &mut app,
        json!({"base_url":url,"interval_minutes":5,"request_budget_per_min":600}),
        json!({"token":"synthetic"}),
    );
    pump(&mut app, &rx, |s| {
        let mut watches = s.connections[0].watches.values();
        on(s, 7).is_some() && watches.len() == 2 && watches.all(|w| !w.covered.is_empty())
    });
    let id = app.state.connections[0].id;
    for (kind, level) in [
        ("change.approve", Policy::Never),
        ("change.comment", Policy::Always),
        ("thread", Policy::Always),
    ] {
        assert!(app.change(|s| s.command(Command::Policy(id, kind.into(), level))));
    }
    let chosen = app.state.connections[0].policies.clone();
    assert!(app.change(|s| {
        let stream = s.streams[0].id;
        s.events[0].links.push(stream);
        draft(s, "change.comment", "Thanks");
        Ok(())
    }));
    let waiting = app.state.proposals[0].clone();
    rt.block_on(server.stop(Duration::from_secs(1)));

    // Someone asks for a review while the app is closed, and the VPN isn't up at the next start.
    world.down.store(true, Ordering::SeqCst);
    world.reviews.lock().unwrap().push(review(8, next_second()));
    let (mut app, rx) = reopen(app, tmp.path(), &mut env);
    let server = start(&env);
    pump(&mut app, &rx, |s| announced(s, p::BridgeState::Error));
    assert!(on(&app.state, 8).is_none());
    // It tries again every minute. Whoever corrects its address meanwhile must not lose the form.
    for _ in 0..3 {
        server.ctx().reconfigure();
        while !says_hello(&mut app, &rx) {}
    }
    next_second();
    world.down.store(false, Ordering::SeqCst);
    server.ctx().reconfigure();
    pump(&mut app, &rx, |s| on(s, 8).is_some());
    assert!(on(&app.state, 8).unwrap().pending, "listed, but not sorted");
    assert_eq!(app.state.connections[0].policies, chosen);

    // The comment written before is still good, and goes out once.
    assert_eq!(app.state.proposals[0], waiting);
    assert!(world.written.lock().unwrap().is_empty());
    assert!(app.change(|s| s.decide(waiting.id, waiting.revision, true)));
    app.tick();
    pump(&mut app, &rx, |s| s.proposals[0].status == Status::Sent);
    let written = world.written.lock().unwrap().clone();
    assert_eq!(written.len(), 1);
    assert!(written[0].contains("/merge_requests/7/notes") && written[0].contains("Thanks"));
    rt.block_on(server.stop(Duration::from_millis(100)));
}

#[test]
fn a_countdown_waits_for_a_bridge_that_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let saved = watching(dir.path());
    let other = tempfile::tempdir().unwrap();
    let (mut app, _, _) = engine(other.path());
    assert!(app.change(|s| {
        *s = saved;
        Ok(())
    }));
    assert!(app.change(|s| {
        let id = draft(s, "message.send", "hello");
        greet(s, &offline());
        let row = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
        row.status = Status::Countdown(now() - 1);
        Ok(())
    }));
    let before = app.state.proposals[0].clone();
    app.tick();
    let row = &app.state.proposals[0];
    assert_eq!(row.status, Status::Pending);
    assert_eq!(row.note, "Timer interrupted. Review before sending.");
    assert_eq!(row.revision, before.revision + 1);
}

/// Asleep the computer doesn't count down, and its clock can be set.
#[test]
fn a_countdown_does_not_run_out_while_the_computer_sleeps() {
    for slept in [600, -600] {
        let dir = tempfile::tempdir().unwrap();
        let saved = watching(dir.path());
        let other = tempfile::tempdir().unwrap();
        let (mut app, _, _) = engine(other.path());
        assert!(app.change(|s| {
            *s = saved;
            let id = draft(s, "message.send", "hello");
            let row = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
            row.status = Status::Countdown(now() - 1);
            Ok(())
        }));
        app.last_tick = now() - slept;
        app.tick();
        let row = &app.state.proposals[0];
        assert_eq!(row.status, Status::Pending, "after {slept} s");
        assert_eq!(row.note, "Timer interrupted. Review before sending.");
    }
}

/// Two bridges that work, each with an event in the same workstream.
fn two(dir: &Path) -> Engine {
    let (mut app, _, _) = engine(dir);
    let state = Arc::make_mut(&mut app.state);
    add_bridge(state, &mut app.protocol, dir, "other");
    for (i, name) in ["Chat", "Rooms"].into_iter().enumerate() {
        state.connections[i].name = name.into();
        let id = state.connections[i].id;
        push_to(state, id, "/v1/hello", &signed_in(&[room("one", "One")])).unwrap();
        let mut event = sample();
        event["scope"] = json!("one");
        event["location"] = json!({"label":"Room","ref":"echo:channel:one"});
        push_to(state, id, "/v1/events", &json!({"events":[event]})).unwrap();
        state.events[i].links.push(state.streams[0].id);
    }
    app
}
/// A message through the first bridge that cites an item of the second one.
fn cite(s: &mut State) -> Result<(), String> {
    let action = Action {
        event: s.events[0].id,
        kind: "message.send".into(),
        body: "hello".into(),
        depends_on: vec![s.events[1].id],
        ..Default::default()
    };
    s.suggest_action(s.streams[0].id, action, false, false)
}

#[test]
fn a_countdown_waits_for_a_bridge_that_the_draft_cites() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two(dir.path());
    assert!(app.change(|s| {
        allow(s, "message.send", Policy::Countdown(60));
        cite(s)?;
        push_to(s, s.connections[1].id, "/v1/hello", &offline()).unwrap();
        assert!(matches!(s.proposals[0].status, Status::Countdown(_)));
        s.proposals[0].status = Status::Countdown(now() - 1);
        Ok(())
    }));
    app.tick();
    let row = &app.state.proposals[0];
    assert_eq!(row.status, Status::Pending, "{}", row.note);
    assert_eq!(row.note, "Timer interrupted. Review before sending.");
}

#[test]
fn nothing_goes_out_by_itself_after_a_bridge_it_needs_was_away() {
    for (away, name) in [(1, "Rooms"), (0, "Chat")] {
        for level in [Policy::Always, Policy::Countdown(1)] {
            let dir = tempfile::tempdir().unwrap();
            let mut app = two(dir.path());
            let id = app.state.connections[away].id;
            assert!(app.change(|s| {
                allow(s, "message.send", level);
                push_to(s, id, "/v1/hello", &offline()).unwrap();
                cite(s)
            }));
            let waiting = app.state.proposals[0].clone();
            assert_eq!(waiting.status, Status::Pending);
            let note = format!("{name} was unavailable. Review before sending.");
            assert_eq!(waiting.note, note);
            assert!(app.change(|s| {
                push_to(s, id, "/v1/hello", &signed_in(&[room("one", "One")])).unwrap();
                Ok(())
            }));
            app.tick();
            assert_eq!(app.state.proposals[0], waiting);
            let (id, revision) = (waiting.id, waiting.revision);
            assert!(app.change(|s| s.decide(id, revision, true)));
        }
    }
}

#[test]
fn a_draft_can_be_changed_while_its_bridge_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, _) = engine(dir.path());
    let mut s = (*app.state).clone();
    let mut works = signed_in(&[room("one", "One")]);
    works["system"] = json!("slack");
    works["preconditions"] = json!([{"name":"slack.exists","for":["message.send"],"about":"It is still there","default":true}]);
    // A custom bridge may leave out its checks while it can't sign in.
    let mut offline = offline();
    offline["system"] = json!("slack");
    greet(&mut s, &works);
    deliver(&mut s, 1, "one", now());
    s.events[0].links.push(s.streams[0].id);
    let id = draft(&mut s, "message.send", "hello");
    greet(&mut s, &offline);
    s.command(Command::Edit {
        id,
        revision: 1,
        body: "hello again".into(),
    })
    .unwrap();
    let changed = s.proposal(id).unwrap().clone();
    assert_eq!(
        s.check_dispatch(&changed).unwrap_err(),
        "Check the connected account before sending"
    );
    greet(&mut s, &works);
    assert_eq!(s.proposal(id), Some(&changed));
    s.check_dispatch(&changed).unwrap();
}

#[test]
fn a_lookup_is_refused_at_once_while_its_bridge_is_away() {
    for level in [Policy::Ask, Policy::Always] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = watching(dir.path());
        allow(&mut s, "search", level);
        greet(&mut s, &offline());
        let action = Action {
            event: s.events[0].id,
            kind: "search".into(),
            body: "hello".into(),
            ..Default::default()
        };
        let refused = s.suggest_action(s.streams[0].id, action, true, false);
        assert_eq!(
            refused.unwrap_err(),
            "Check the connected account before sending"
        );
        assert!(s.proposals.is_empty());
    }
}

#[test]
fn a_bridge_that_never_named_an_account_gets_no_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, _) = engine(dir.path());
    let mut s = (*app.state).clone();
    let mut hello = signed_in(&[room("one", "One")]);
    hello["account"] = Value::Null;
    greet(&mut s, &hello);
    deliver(&mut s, 1, "one", now());
    let (stream, event) = (s.streams[0].id, s.events[0].id);
    s.events[0].links.push(stream);
    let action = Action {
        event,
        kind: "message.send".into(),
        body: "hello".into(),
        ..Default::default()
    };
    let refused = s.suggest_action(stream, action, false, false).unwrap_err();
    assert_eq!(refused, "Check the connected account before sending");
    assert!(s.proposals.is_empty());
}

#[test]
fn a_draft_that_cites_a_paused_bridge_is_refused_and_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = two(dir.path());
    assert!(app.change(|s| {
        s.command(Command::Enable(s.connections[1].id, false))?;
        cite(s)
    }));
    let waiting = app.state.proposals[0].clone();
    let approved = app.change(|s| s.decide(waiting.id, waiting.revision, true));
    app.tick();
    assert_eq!(app.state.proposals[0], waiting);
    assert!(!approved);
}

#[test]
fn a_draft_can_be_sent_once_every_bridge_it_needs_is_back() {
    struct Cited(Arc<AtomicBool>);
    impl Bridge for Cited {
        fn describe(&self) -> Describe {
            Describe::new("Cited", "1.0", "echo").event_kinds(["message.channel"])
        }
        async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
            if self.0.load(Ordering::SeqCst) {
                Mock(Arc::default()).configure(settings, ctx).await
            } else {
                Configured::error("No network")
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(tmp.path());
    let state = Arc::make_mut(&mut app.state);
    let other = add_bridge(state, &mut app.protocol, tmp.path(), "other");
    state.connections[1].name = "Rooms".into();
    let rt = runtime().unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let up = Arc::new(AtomicBool::new(true));
    let target = Sdk::new(Mock(writes.clone()), env);
    let target = rt.block_on(target.start()).unwrap();
    let cited = Sdk::new(Cited(up.clone()), other);
    let cited = rt.block_on(cited.start()).unwrap();
    let says = |s: &State, i: usize, state: p::BridgeState| {
        let w = s.connections[i].wire.as_ref().unwrap();
        w.online && w.hello.as_ref().is_some_and(|h| h.state == state)
    };
    let work = |s: &State| (0..2).all(|i| says(s, i, p::BridgeState::Ok));
    pump(&mut app, &rx, work);
    assert!(app.change(|s| {
        for i in 0..2 {
            let events = json!({"events":[sample()]});
            push_to(s, s.connections[i].id, "/v1/events", &events).unwrap();
            s.events[i].links.push(s.streams[0].id);
        }
        let action = Action {
            event: s.events[0].id,
            kind: "x.echo.mark".into(),
            body: r#"{"name":"approved"}"#.into(),
            depends_on: vec![s.events[1].id],
            ..Default::default()
        };
        s.suggest_action(s.streams[0].id, action, false, false)
    }));
    let waiting = app.state.proposals[0].clone();
    assert_eq!(waiting.status, Status::Pending);

    // The bridge it writes through works all the time.
    up.store(false, Ordering::SeqCst);
    cited.ctx().reconfigure();
    pump(&mut app, &rx, |s| says(s, 1, p::BridgeState::Error));
    let approved = app.change(|s| s.decide(waiting.id, waiting.revision, true));
    app.tick();
    assert_eq!(app.state.proposals[0], waiting);
    assert!(!approved);
    assert_eq!(
        app.state.notice,
        "Check the Rooms bridge before sending. This draft cites one of its items."
    );

    up.store(true, Ordering::SeqCst);
    cited.ctx().reconfigure();
    pump(&mut app, &rx, work);
    app.tick();
    assert_eq!(app.state.proposals[0], waiting);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(app.change(|s| s.decide(waiting.id, waiting.revision, true)));
    app.tick();
    pump(&mut app, &rx, |s| s.proposals[0].status == Status::Sent);
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    rt.block_on(target.stop(Duration::from_millis(100)));
    rt.block_on(cited.stop(Duration::from_millis(100)));
}

#[test]
fn a_cited_pipeline_without_a_merge_request_needs_no_bridge() {
    for (kind, subject, sent) in [
        ("change.pipeline", "gitlab:pipeline:pay/api:77", true),
        ("message.channel", "echo:msg:1", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = two(dir.path());
        let id = app.state.connections[1].id;
        assert!(app.change(|s| {
            let cited = s.events.iter_mut().find(|e| e.connection == id).unwrap();
            cited.data.target["v1"]["kind"] = json!(kind);
            cited.data.target["v1"]["subject"] = json!(subject);
            cite(s)?;
            push_to(s, id, "/v1/hello", &offline()).unwrap();
            Ok(())
        }));
        let p = app.state.proposals[0].clone();
        let approved = app.change(|s| s.decide(p.id, p.revision, true));
        assert_eq!(approved, sent, "{subject}: {}", app.state.notice);
    }
}

#[test]
fn what_a_resumed_bridge_catches_up_on_goes_to_the_sorting_hat() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = watching(dir.path());
    let id = s.connections[0].id;
    // Paused overnight, resumed in the morning.
    s.command(Command::Enable(id, false)).unwrap();
    s.command(Command::Enable(id, true)).unwrap();
    greet(
        &mut s,
        &signed_in(&[room("one", "One"), room("two", "Two")]),
    );
    // The bridge backfills the paused gap.
    deliver(&mut s, 2, "two", now() - 600);
    let caught_up = s.events.last().unwrap();
    assert_eq!(caught_up.data.key, "echo:msg:2");
    assert!(caught_up.pending, "the Sorting Hat sees it");
}
