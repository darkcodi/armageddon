//! A real SDK server and the desktop coordinator on temporary ports. No
//! provider calls, profile discovery, credential store or production commands.
use super::*;
use armageddon_bridge::sdk::{
    Acted, Answered, Bridge, Configured, Ctx, Describe, Env, Sdk, Settings, Token,
};
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

mod alerts;
mod answers;
mod away;
mod discover;
mod drafts;
mod events;
mod first_run;
mod imports;
mod items;
mod journey;
mod lab;
mod leftovers;
mod lookups;
mod notes;
mod notices;
mod replies;
mod told;

struct Mock(Arc<AtomicUsize>);
impl Bridge for Mock {
    fn describe(&self) -> Describe {
        Describe::new("Mock","1.0","echo")
        .settings_schema(json!({"type":"object","properties":{"room":{"type":"string"}}}))
        .event_kinds(["message.channel"])
        .request("search")
        .vendor_action("x.echo.mark","Mark",json!({"type":"object","required":["name"],"properties":{"name":{"type":"string"}}}),["exists"])
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        Configured::ok()
            .account(serde_json::from_value(json!({"id":"alice"})).unwrap())
            .scope(
                serde_json::from_value(json!({"id":"channel","kind":"room","label":"Channel"}))
                    .unwrap(),
            )
    }
    async fn act(&self, _: &p::ActionRequest, _: &Ctx) -> Acted {
        self.0.fetch_add(1, Ordering::SeqCst);
        Acted::succeeded(p::Receipt::default())
    }
    async fn request(&self, _: &p::RequestCall, _: &Ctx) -> Answered {
        Answered::events(vec![])
    }
}

fn add_bridge(state: &mut State, protocol: &mut Manager, dir: &std::path::Path, name: &str) -> Env {
    let srv = protocol.server.as_ref().unwrap();
    let token = token().unwrap();
    let env = Env {
        daemon: format!("http://127.0.0.1:{}", srv.port).parse().unwrap(),
        bridge_id: name.parse().unwrap(),
        token: Token::new(token.to_string()).unwrap(),
        state_dir: dir.join(name),
        port: 0,
    };
    let id = state.id();
    state.connections.push(Connection {
        id,
        enabled: true,
        source: Source::Protocol,
        credential: name.into(),
        wire: Some(Box::default()),
        revision: 1,
        ..Default::default()
    });
    protocol.running.insert(
        id,
        Running {
            session: srv.register(id, token).unwrap(),
            child: None,
            next_health: now() + 300,
            failures: 0,
        },
    );
    env
}

fn engine(dir: &std::path::Path) -> (Engine, Receiver<Update>, Env) {
    let (out, rx) = bounded(64);
    let mut protocol = Manager::new(dir.join("bridges"), out.clone(), &State::default());
    let srv = Server::bind(out.clone(), 0).unwrap();
    let (mut store, mut state) = Store::open(dir).unwrap();
    let old = state.clone();
    // Somebody who has done the setup.
    state.setup = Default::default();
    state.recover();
    state
        .command(Command::Create {
            name: "Mock".into(),
            first: String::new(),
            group: String::new(),
        })
        .unwrap();
    protocol.server = Some(srv);
    let env = add_bridge(&mut state, &mut protocol, dir, "mock");
    store.commit(&old, &state).unwrap();
    let app = Engine {
        protocol,
        store,
        state: Arc::new(state),
        out,
        sessions: dir.join("lead-sessions"),
        closing: Arc::default(),
        view: Arc::default(),
        ctx: Context::default(),
        jobs: HashMap::new(),
        permissions: HashMap::new(),
        check: None,
        sort_retry: 0,
        last_tick: now(),
        halted: false,
        started: Default::default(),
    };
    (app, rx, env)
}

fn pump(app: &mut Engine, rx: &Receiver<Update>, until: impl Fn(&State) -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !until(&app.state) {
        let msg = rx.recv_deadline(end).unwrap_or_else(|_| {
            panic!(
                "Timed out with {:?} and {:?}",
                app.state.connections[0].status,
                app.state.proposals.last()
            )
        });
        app.handle(msg);
        assert!(!app.halted);
    }
}
/// Starts the app again with what it has saved. Its bridges are still there.
fn reopen(app: &mut Engine, dir: &std::path::Path) {
    let other = tempfile::tempdir().unwrap();
    // A profile can only be open once.
    app.store = Store::open(other.path()).unwrap().0;
    let (mut store, saved) = Store::open(dir).unwrap();
    let mut state = saved.clone();
    state.recover();
    state.settings = app.state.settings.clone();
    for wire in state.connections.iter_mut().filter_map(|c| c.wire.as_mut()) {
        wire.online = true;
    }
    store.commit(&saved, &state).unwrap();
    (app.store, app.state) = (store, Arc::new(state));
}
/// A turn of the Lead that has looked at an item.
fn looked(s: &mut State, stream: Id, item: (Id, &str), field: usize, value: &str) -> Id {
    let at = s.id();
    let task = s.queue(stream, "Lead", "Go on".into(), vec![]);
    task.status = "Completed".into();
    let id = task.id;
    let look = Told {
        about: (item.0, item.1.into()),
        field,
        value: value.into(),
        at,
        way: Way::Look,
        event: None,
    };
    s.tell(id, [look]);
    id
}
fn sample() -> Value {
    json!({"id":"echo:msg:1","kind":"message.channel","subject":"echo:msg:1","scope":"channel","occurred_at":jiff::Timestamp::now(),"text":"hello"})
}
#[test]
fn sdk_and_desktop_exchange_settings_coverage_reads_and_one_approved_write() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(tmp.path());
    let rt = runtime().unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let server = rt
        .block_on(Sdk::new(Mock(writes.clone()), env).start())
        .unwrap();
    pump(&mut app, &rx, |s| {
        s.connections[0].wire.as_ref().unwrap().settings.is_some()
    });
    let c = &app.state.connections[0];
    assert_eq!(c.actions, ["x.echo.mark"]);
    assert_eq!(c.reads, ["search"]);
    let id = c.id;
    let base = c
        .wire
        .as_ref()
        .unwrap()
        .settings
        .as_ref()
        .unwrap()
        .revision
        .clone();
    app.configure(
        id,
        c.revision,
        serde_json::from_value(json!({"base_revision":base,"values":{"room":"ops"}})).unwrap(),
    );
    pump(&mut app, &rx, |s| {
        s.connections[0]
            .wire
            .as_ref()
            .unwrap()
            .settings
            .as_ref()
            .is_some_and(|v| v.revision != base)
    });
    let at = jiff::Timestamp::now();
    let report=serde_json::from_value(json!({"scan_id":"scan-1","scope":"channel","window":{"from":"2026-01-02T00:00:00Z","to":at},"status":"complete","events":1,"started_at":at,"finished_at":at})).unwrap();
    rt.block_on(
        server
            .ctx()
            .push_scan(vec![serde_json::from_value(sample()).unwrap()], report),
    )
    .unwrap();
    pump(&mut app, &rx, |s| !s.connections[0].coverage.is_empty());
    assert_eq!(app.state.events.len(), 1);
    let stream = app.state.streams[0].id;
    let event = app.state.events[0].id;
    for (kind, body, read) in [
        ("search", "hello", true),
        ("x.echo.mark", r#"{"name":"approved"}"#, false),
    ] {
        assert!(app.change(|s| {
            if !s.events[0].links.contains(&stream) {
                s.events[0].links.push(stream);
            }
            s.suggest_action(
                stream,
                Action {
                    kind: kind.into(),
                    event,
                    body: body.into(),
                    ..Default::default()
                },
                read,
                false,
            )
        }));
        let row = app.state.proposals.last().unwrap();
        let (pid, rev) = (row.id, row.revision);
        if read {
            assert_eq!(row.status, Status::Sending);
        } else {
            assert_eq!(row.status, Status::Pending);
            assert_eq!(writes.load(Ordering::SeqCst), 0);
            assert!(app.change(|s| s.decide(pid, rev, true)));
        }
        app.tick();
        pump(&mut app, &rx, |s| {
            s.proposal(pid).unwrap().status != Status::Sending
        });
        assert_eq!(app.state.proposal(pid).unwrap().status, Status::Sent);
    }
    let pid = app.state.proposals.last().unwrap().id;
    assert!(app.change(|s| {
        let row = s.proposals.iter_mut().find(|p| p.id == pid).unwrap();
        row.payload["wire"]["outcome"] = Value::Null;
        row.status = Status::Unknown;
        Ok(())
    }));
    app.reconcile_bridges(now() + 30);
    pump(&mut app, &rx, |s| {
        s.proposal(pid).unwrap().status == Status::Sent
    });
    assert_eq!(writes.load(Ordering::SeqCst), 1);

    // A settings change invalidates a pending approval before the bridge
    // can acknowledge the new configuration.
    assert!(app.change(|s| s.suggest_action(
        stream,
        Action {
            kind: "x.echo.mark".into(),
            event,
            body: r#"{"name":"pending"}"#.into(),
            ..Default::default()
        },
        false,
        false
    )));
    let draft = app.state.proposals.last().unwrap().clone();
    let c = &app.state.connections[0];
    let base = c
        .wire
        .as_ref()
        .unwrap()
        .settings
        .as_ref()
        .unwrap()
        .revision
        .clone();
    app.configure(
        id,
        c.revision,
        serde_json::from_value(json!({"base_revision":base,"values":{"room":"changed"}})).unwrap(),
    );
    assert_eq!(
        app.state.proposal(draft.id).unwrap().status,
        Status::Superseded
    );
    assert!(app.state.check_dispatch(&draft).is_err());
    pump(&mut app, &rx, |s| {
        s.connections[0].wire.as_ref().unwrap().settings.is_some()
    });
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    rt.block_on(server.stop(Duration::from_millis(100)));
    drop(app);
    let (_, saved) = Store::open(tmp.path()).unwrap();
    assert_eq!(saved.events[0].data.body, "hello");
    assert_eq!(saved.proposal(pid).unwrap().status, Status::Sent);
    assert!(!saved.connection(id).unwrap().wire.as_ref().unwrap().online);
}

#[test]
fn unauthenticated_requests_and_mismatched_endpoints_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, env) = engine(dir.path());
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(env.daemon.endpoint("/v1/coverage"))
        .send()
        .unwrap();
    assert_eq!(response.status(), 401);
    let bearer = app
        .protocol
        .running
        .values()
        .next()
        .unwrap()
        .session
        .token
        .as_str();
    let echoed = format!(
        r#"{{"state":"error","message":"Bearer {}"}}"#,
        bearer.replace("armb_", r"\u0061rmb_")
    );
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(env.daemon.endpoint("/v1/status"))
        .bearer_auth(bearer)
        .header("content-type", "application/json")
        .body(echoed)
        .send()
        .unwrap();
    assert_eq!(response.status(), 422);
    let mut state = (*app.state).clone();
    let id = state.connections[0].id;
    state.connections[0].wire.as_mut().unwrap().mode = BridgeMode::Url;
    state.connections[0].address = "http://127.0.0.1:9999".into();
    assert_eq!(
        ingest::apply(&mut state, id, Push::Coverage).unwrap_err().0,
        p::ErrorCode::HelloRequired
    );
    let h = json!({"protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:8888","system":"echo","state":"ok","scopes":[],"event_kinds":[],"action_kinds":[{"kind":"test.echo","label":"Test"}],"request_kinds":[{"kind":"test.ping"}]});
    let push = ingest::decode("/v1/hello", &serde_json::to_vec(&h).unwrap(), 1234).unwrap();
    assert_eq!(
        ingest::apply(&mut state, id, push).unwrap_err().0,
        p::ErrorCode::InvalidHello
    );
}

#[test]
fn all_five_unconfigured_sdks_announce_their_settings_and_capabilities() {
    fn check(b: impl Bridge, name: &str, action: Option<&str>) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, rx, env) = engine(tmp.path());
        let rt = runtime().unwrap();
        let server = rt.block_on(Sdk::new(b, env).start()).unwrap();
        pump(&mut app, &rx, |s| {
            s.connections[0].wire.as_ref().unwrap().settings.is_some()
        });
        let c = &app.state.connections[0];
        let h = c.wire.as_ref().unwrap().hello.as_ref().unwrap();
        assert_eq!(h.system.as_str(), name);
        assert!(h.settings_schema.is_some());
        assert!(c.reads.iter().any(|k| k == "search"));
        if let Some(kind) = action {
            assert!(c.actions.iter().any(|k| k == kind))
        } else {
            assert!(c.actions.is_empty())
        }
        rt.block_on(server.stop(Duration::from_millis(100)));
    }
    check(
        gitlab_bridge::GitLabBridge::new(),
        "gitlab",
        Some("change.approve"),
    );
    check(
        jira_bridge::JiraBridge::new(),
        "jira",
        Some("ticket.assign"),
    );
    check(
        sentry_bridge::SentryBridge::new(),
        "sentry",
        Some("ticket.transition"),
    );
    check(
        slack_bridge::SlackBridge::new(),
        "slack",
        Some("message.reply"),
    );
    check(splunk_bridge::SplunkBridge::new(), "splunk", None);
}

#[test]
fn command_child() {
    if std::env::var("ARMAGEDDON_BRIDGE_ID").as_deref() == Ok("test-bridge-command") {
        let _ = runtime()
            .unwrap()
            .block_on(armageddon_bridge::sdk::run(Mock(Arc::default())));
    }
}

#[test]
fn command_mode_launches_with_a_private_state_directory_and_stops_on_pause() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(tmp.path());
    let executable = std::env::current_exe().unwrap();
    let id = app.state.connections[0].id;
    let c = &mut Arc::make_mut(&mut app.state).connections[0];
    c.credential = "test-bridge-command".into();
    c.address = format!(
        "'{}' --exact backend::protocol::tests::command_child",
        executable.display()
    );
    let srv = app.protocol.server.as_ref().unwrap();
    let child = runner::launch(c, &app.protocol.root, srv.port, env.token.expose())
        .unwrap()
        .unwrap();
    app.protocol.running.get_mut(&id).unwrap().child = Some(child);
    pump(&mut app, &rx, |s| {
        s.connections[0].wire.as_ref().unwrap().settings.is_some()
    });
    let c = &app.state.connections[0];
    assert!(app.protocol.root.join(&c.credential).is_dir());
    assert_eq!(c.account, "alice");
    assert!(app.change(|s| s.command(Command::Enable(id, false))));
    assert!(app.protocol.running.is_empty());
    assert!(
        !app.state
            .connection(id)
            .unwrap()
            .wire
            .as_ref()
            .unwrap()
            .online
    );
}

/// Claude Code, which the Slack bridge runs, needs the user's name to find its login in the macOS
/// Keychain.
#[test]
fn a_bridge_gets_the_user_name_but_no_credentials() {
    // The environment changes in a process of its own.
    const DIR: &str = "ARMAGEDDON_TEST_BRIDGE_ENVIRONMENT";
    if let Some(dir) = std::env::var_os(DIR) {
        let c = Connection {
            credential: "bridge".into(),
            address: "/bin/sh -c 'env > seen'".into(),
            wire: Some(Box::default()),
            ..Default::default()
        };
        let mut child = runner::launch(&c, dir.as_ref(), 1, "token")
            .unwrap()
            .unwrap();
        assert!(child.wait().unwrap().success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env(DIR, dir.path())
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .env("USER", "dana")
        .env("LOGNAME", "dana")
        .env("ANTHROPIC_API_KEY", "synthetic")
        .env("SSH_AUTH_SOCK", "private")
        .args([
            "--exact",
            "backend::protocol::tests::a_bridge_gets_the_user_name_but_no_credentials",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let seen = std::fs::read_to_string(dir.path().join("bridge/seen")).unwrap();
    for given in ["USER=dana", "LOGNAME=dana"] {
        assert!(seen.lines().any(|l| l == given), "{given} is missing");
    }
    for kept in ["ANTHROPIC_API_KEY", "SSH_AUTH_SOCK"] {
        assert!(!seen.contains(kept), "{kept} was passed on");
    }
}

#[test]
fn edits_and_tombstones_invalidate_the_reviewed_target_and_replays_are_inert() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, _) = engine(dir.path());
    let mut state = (*app.state).clone();
    let id = state.connections[0].id;
    let h = json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"echo","account":{"id":"alice"},"state":"ok","scopes":[{"id":"channel","kind":"channel","label":"Channel"}],
        "event_kinds":["message.channel"],"action_kinds":[{"kind":"test.echo","label":"Test"},{"kind":"message.send","label":"Send"}],
        "request_kinds":[{"kind":"test.ping"}]
    });
    let push = ingest::decode("/v1/hello", &serde_json::to_vec(&h).unwrap(), 1234).unwrap();
    ingest::apply(&mut state, id, push).unwrap();
    let mut event = sample();
    event["location"] = json!({"label":"Room","ref":"echo:channel:one"});
    let push = |s: &mut State, e: &Value| {
        let bytes = serde_json::to_vec(&json!({"events":[e,{"bad":true}]})).unwrap();
        ingest::apply(s, id, ingest::decode("/v1/events", &bytes, 1234).unwrap()).unwrap()
    };
    let result = push(&mut state, &event);
    assert_eq!(result["accepted"], 1);
    assert_eq!(result["rejected"][0]["index"], 1);
    let stream = state.streams[0].id;
    state.events[0].links.push(stream);
    state
        .suggest_action(
            stream,
            Action {
                event: state.events[0].id,
                kind: "message.send".into(),
                body: "hello".into(),
                ..Default::default()
            },
            false,
            false,
        )
        .unwrap();
    let draft = state.proposals.last().unwrap().clone();
    assert_eq!(push(&mut state, &event)["duplicates"], 1);
    assert!(state.check_dispatch(&draft).is_ok());
    let unhealthy = ingest::decode("/v1/status", br#"{"state":"error"}"#, 1234).unwrap();
    ingest::apply(&mut state, id, unhealthy).unwrap();
    assert!(state.check_dispatch(&draft).is_err());
    let healthy = ingest::decode("/v1/status", br#"{"state":"ok"}"#, 1234).unwrap();
    ingest::apply(&mut state, id, healthy).unwrap();
    assert!(state.check_dispatch(&draft).is_ok());
    let mut changed = draft.clone();
    changed.body = "other text".into();
    assert!(state.check_dispatch(&changed).is_err());
    event["location"]["ref"] = json!("echo:channel:other");
    assert_eq!(push(&mut state, &event)["duplicates"], 1);
    assert!(state.check_dispatch(&draft).is_err());
    assert_eq!(state.proposals.last().unwrap().status, Status::Superseded);
    event["deleted"] = json!(true);
    assert_eq!(push(&mut state, &event)["updated"], 1);
    assert!(!state.events[0].pending);
    assert!(state.events[0].data.body.is_empty());
    assert_eq!(state.events.len(), 1);
}

#[test]
fn a_failed_check_on_a_second_bridge_prevents_the_approved_write() {
    use armageddon_bridge::sdk::CheckOutcome;
    struct Evidence(Arc<AtomicUsize>);
    impl Bridge for Evidence {
        fn describe(&self) -> Describe {
            Describe::new("Evidence", "1.0", "jira")
                .event_kinds(["ticket.created"])
                .precondition_decl(
                    "jira.ticket_status",
                    std::iter::empty::<&str>(),
                    None,
                    "The ticket is still open",
                    true,
                )
        }
        async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
            Configured::ok()
                .account(serde_json::from_value(json!({"id":"bob"})).unwrap())
                .scope(
                    serde_json::from_value(json!({"id":"queue","kind":"queue","label":"Queue"}))
                        .unwrap(),
                )
        }
        async fn check_preconditions(&self, req: &p::CheckRequest, _: &Ctx) -> CheckOutcome {
            let name = "jira.ticket_status".parse().unwrap();
            if req.preconditions.as_map().get("jira.ticket_status")
                == Some(&json!({"ticket":"jira:issue:PAY-42","status":"Open"}))
            {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            CheckOutcome::failed(name, "Closed", None)
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(tmp.path());
    let evidence = add_bridge(
        Arc::make_mut(&mut app.state),
        &mut app.protocol,
        tmp.path(),
        "evidence",
    );
    let rt = runtime().unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let target = rt
        .block_on(Sdk::new(Mock(writes.clone()), env).start())
        .unwrap();
    let other = rt
        .block_on(Sdk::new(Evidence(checks.clone()), evidence).start())
        .unwrap();
    pump(&mut app, &rx, |s| {
        s.connections
            .iter()
            .all(|c| c.wire.as_ref().unwrap().online)
    });
    let ticket = json!({
        "id":"jira:issue:PAY-42","subject":"jira:issue:PAY-42","scope":"queue",
        "kind":"ticket.created","occurred_at":jiff::Timestamp::now(),"fields":{"status":"Open"}
    });
    assert!(app.change(|s| {
        let stream = s.streams[0].id;
        for (i, event) in [sample(), ticket].into_iter().enumerate() {
            let bytes = serde_json::to_vec(&json!({"events":[event]})).unwrap();
            let push = ingest::decode("/v1/events", &bytes, 1234).unwrap();
            let id = s.connections[i].id;
            assert_eq!(ingest::apply(s, id, push).unwrap()["accepted"], 1);
            s.events[i].links.push(stream);
        }
        s.suggest_action(
            stream,
            Action {
                event: s.events[0].id,
                depends_on: vec![s.events[1].id],
                kind: "x.echo.mark".into(),
                body: r#"{"name":"approved"}"#.into(),
                ..Default::default()
            },
            false,
            false,
        )?;
        let row = s.proposals.last().unwrap();
        s.decide(row.id, row.revision, true)
    }));
    app.tick();
    pump(&mut app, &rx, |s| {
        s.proposals.last().unwrap().status != Status::Sending
    });
    assert_eq!(
        app.state.proposals.last().unwrap().status,
        Status::Superseded
    );
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    rt.block_on(target.stop(Duration::from_millis(100)));
    rt.block_on(other.stop(Duration::from_millis(100)));
}

#[test]
fn replacing_a_direct_connection_is_explicit_and_preserves_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _, _) = engine(tmp.path());
    let id = app.state.next + 1;
    let key = uuid::Uuid::new_v4().to_string();
    let saved = bridges::entry(bridges::SERVICE, &key).unwrap();
    saved.set_password("synthetic-gitlab-token").unwrap();
    assert!(app.change(|s| {
        assert_eq!(id, s.id());
        s.connections.push(Connection {
            id,
            source: Source::GitLab,
            name: "Team".into(),
            address: "https://gitlab.example.com".into(),
            credential: key,
            interval: 5,
            revision: 2,
            enabled: true,
            policies: [("change.approve".into(), Policy::Always)].into(),
            ..Default::default()
        });
        let event = s.id();
        s.events.push(Event {
            id: event,
            connection: id,
            links: vec![1],
            ..Default::default()
        });
        s.proposals.push(Proposal {
            change: Change::Action("change.approve".into()),
            events: vec![event],
            status: Status::Pending,
            ..Default::default()
        });
        s.pause_direct_connections();
        s.pause_direct_connections();
        Ok(())
    }));
    let c = app.state.connection(id).unwrap();
    assert!(!c.enabled);
    assert!(c.policies.is_empty());
    assert_eq!(c.revision, 3);
    assert_eq!(app.state.proposals[0].status, Status::Superseded);
    assert!(!app.change(|s| s.command(Command::Enable(id, true))));
    let root = app.protocol.root.clone();
    let connect = |s: &mut State, rev, site: &str| {
        let put=serde_json::from_value(json!({"base_revision":"r0","values":{"base_url":site,"projects":["team/app"],"interval_minutes":5}})).unwrap();
        s.connect_builtin(
            &root,
            Source::GitLab,
            "Team".into(),
            Some((id, rev)),
            put,
            Default::default(),
        )
    };
    assert!(!app.change(|s| connect(s, 2, "https://gitlab.example.com")));
    assert!(!app.change(|s| connect(s, 3, "https://elsewhere.example.com")));
    assert_eq!(saved.get_password().unwrap(), "synthetic-gitlab-token");
    assert!(app.change(|s| connect(s, 3, "https://gitlab.example.com")));
    assert!(app.state.connection(id).is_none());
    let next = app.state.connections.last().unwrap();
    assert_eq!(next.builtin(), Some(Source::GitLab));
    assert!(next.policies.is_empty() && next.enabled);
    assert_ne!(next.id, id);
    assert_eq!(app.state.events[0].connection, id);
    assert_eq!(app.state.events[0].links, [1]);
    assert!(matches!(saved.get_password(), Err(keyring::Error::NoEntry)));
    assert!(matches!(
        bridges::entry(PROVIDER_SERVICE, &next.credential)
            .unwrap()
            .get_password(),
        Err(keyring::Error::NoEntry)
    ));
    let vault_json = bridges::entry(vault::VAULT_SERVICE, vault::VAULT_ACCOUNT)
        .unwrap()
        .get_password()
        .unwrap();
    let vault_data: Value = serde_json::from_str(&vault_json).unwrap();
    assert_eq!(
        vault_data["providers"][&next.credential]["token"],
        "synthetic-gitlab-token"
    );
    let file = std::fs::read_to_string(root.join(&next.credential).join("settings.json")).unwrap();
    assert!(!file.contains("synthetic-gitlab-token"));
    assert_eq!(
        serde_json::from_str::<Value>(&file).unwrap()["values"]["projects"],
        json!(["team/app"])
    );
}

#[test]
fn editing_a_provider_address_cannot_forward_a_saved_token() {
    let saved: p::SettingsGet = serde_json::from_value(
        json!({"revision":"r2","values":{"base_url":"https://gitlab.com"},"secrets_set":["token"]}),
    )
    .unwrap();
    let mut put: p::SettingsPut = serde_json::from_value(
        json!({"base_revision":"r2","values":{"base_url":"https://another.example.com"}}),
    )
    .unwrap();
    assert!(providers::validate_edit(Source::GitLab, &saved, &put).is_err());
    put.secrets.insert(
        "token".parse().unwrap(),
        Some(p::Secret::new("replacement")),
    );
    providers::validate_edit(Source::GitLab, &saved, &put).unwrap();
}

#[test]
fn bridge_scans_arriving_after_window_end_and_scan_now_stay_complete() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(dir.path());
    let id = app.state.connections[0].id;
    let at = now();
    let time = |s| jiff::Timestamp::from_second(s).unwrap();
    let hello = json!({
        "protocol":"1.0","bridge":{"name":"GitLab","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"gitlab","account":{"id":"42","name":"zed"},"state":"ok",
        "scopes":[
            {"id":"mine","kind":"author","label":"My merge requests","interval_seconds":300},
            {"id":"reviews","kind":"reviewer","label":"Reviews","interval_seconds":300}
        ],
        "event_kinds":["change.commented"],
        "action_kinds":[{"kind":"test.echo","label":"Test"}],
        "request_kinds":[{"kind":"scan"},{"kind":"test.ping"}]
    });
    let apply = |app: &mut Engine, path: &str, body: Value| {
        let push = ingest::decode(path, &serde_json::to_vec(&body).unwrap(), 1234).unwrap();
        assert!(app.change(|s| {
            ingest::apply(s, id, push).unwrap();
            Ok(())
        }));
    };
    apply(&mut app, "/v1/hello", hello);

    // First complete scans start 1 s after hello's interval lookback and finish
    // before now() (arriving 2 s after window.to), just like a real GitLab poll.
    let report = |scan_id: &str, scope: &str, from, to| {
        json!({
            "scan_id": scan_id, "scope": scope,
            "window": {"from": time(from), "to": time(to)},
            "status": "complete", "events": 0,
            "started_at": time(to), "finished_at": time(at)
        })
    };
    apply(
        &mut app,
        "/v1/scans",
        json!({"scans":[
            report("s-1", "mine", at - 299, at - 2),
            report("s-2", "reviews", at - 299, at - 2)
        ]}),
    );
    let c = app.state.connection(id).unwrap();
    for scope in ["mine", "reviews"] {
        let w = &c.watches[scope];
        assert!(!w.incomplete(), "{scope} should not be incomplete");
        assert!(w.gaps(w.covered.last().unwrap().to).is_empty(), "{scope}");
        assert_eq!(c.watch_health(scope, w, at), crate::scans::Health::Fresh);
    }

    // A follow-up Scan now report arriving after its window end keeps the watch complete.
    apply(
        &mut app,
        "/v1/scans",
        json!({"scans":[report("s-3", "mine", at - 299, at - 1)]}),
    );
    let c = app.state.connection(id).unwrap();
    assert!(!c.watches["mine"].incomplete());
    assert!(
        c.watches["mine"]
            .gaps(c.watches["mine"].covered.last().unwrap().to)
            .is_empty()
    );
    let _ = (rx, env);
}

#[test]
fn sdk_slow_scheduled_and_manual_scans_are_complete_and_survive_restart() {
    struct SlowScan;
    impl Bridge for SlowScan {
        fn options(&self) -> armageddon_bridge::sdk::Options {
            armageddon_bridge::sdk::Options {
                max_concurrent_scans: 2,
                ..armageddon_bridge::sdk::Options::default()
            }
        }
        fn describe(&self) -> Describe {
            Describe::new("SlowGitLab", "1.0", "gitlab").event_kinds(["change.commented"])
        }
        async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
            Configured::ok()
                .account(serde_json::from_value(json!({"id":"42","name":"zed"})).unwrap())
                .scope(
                    serde_json::from_value(
                        json!({"id":"mine","kind":"author","label":"Mine","interval_seconds":300}),
                    )
                    .unwrap(),
                )
                .scope(
                    serde_json::from_value(
                        json!({"id":"reviews","kind":"reviewer","label":"Reviews","interval_seconds":300}),
                    )
                    .unwrap(),
                )
        }
        async fn scan(
            &self,
            _: &p::hello::Scope,
            _: p::Window,
            ctx: &Ctx,
        ) -> armageddon_bridge::sdk::Scanned {
            // Ensure the report always arrives at least 1 s after window.to.
            ctx.sleep(Duration::from_millis(1100)).await;
            armageddon_bridge::sdk::Scanned::complete(vec![])
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(dir.path());
    let id = app.state.connections[0].id;
    let rt = runtime().unwrap();
    let server = rt.block_on(Sdk::new(SlowScan, env).start()).unwrap();

    // Wait for initial scheduled scans for both scopes to arrive.
    pump(&mut app, &rx, |s| {
        s.connection(id).is_some_and(|c| {
            c.coverage.len() >= 2
                && ["mine", "reviews"]
                    .iter()
                    .all(|scope| c.watches.get(*scope).is_some_and(|w| !w.covered.is_empty()))
        })
    });
    let c = app.state.connection(id).unwrap();
    for scope in ["mine", "reviews"] {
        let w = &c.watches[scope];
        assert!(!w.incomplete(), "initial {scope}: {w:?}");
        assert!(w.gaps(w.covered.last().unwrap().to).is_empty(), "{scope}");
        assert_eq!(c.watch_health(scope, w, now()), crate::scans::Health::Fresh);
    }

    // Trigger "Scan now" and verify both scopes remain complete.
    let before = c.coverage.len();
    app.scan_bridge(id);
    pump(&mut app, &rx, |s| {
        s.connection(id)
            .is_some_and(|c| c.status == "Complete" && c.coverage.len() >= before + 2)
    });
    let c = app.state.connection(id).unwrap();
    for scope in ["mine", "reviews"] {
        let w = &c.watches[scope];
        assert!(!w.incomplete(), "manual {scope}: {w:?}");
        assert!(w.gaps(w.covered.last().unwrap().to).is_empty(), "{scope}");
        assert_eq!(c.watch_health(scope, w, now()), crate::scans::Health::Fresh);
    }

    rt.block_on(server.stop(Duration::from_millis(200)));
    reopen(&mut app, dir.path());
    let c = app.state.connection(id).unwrap();
    for scope in ["mine", "reviews"] {
        let w = &c.watches[scope];
        assert!(!w.incomplete(), "reopened {scope}: {w:?}");
        assert!(w.gaps(w.covered.last().unwrap().to).is_empty(), "{scope}");
    }
}
