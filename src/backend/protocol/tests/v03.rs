//! Bridges that came over from v0.3.0 go on with their old folders, tokens and
//! variables. Their keyring items are stand-ins.
use super::*;
use crate::backend::import;
use armageddon_bridge::sdk::{FileSecrets, Options, Scanned, SecretStore};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    thread,
};

const TOKEN: &str = "synthetic-token-of-v03";

/// The coordinator on a workspace that came over, after a restart.
fn imported(dir: &Path, more: &str) -> (Engine, Receiver<Update>) {
    import::tests::v03(&dir.join("armageddon.db"), more);
    drop(Backend::open(Context::default(), dir).unwrap());
    let (app, rx, _) = engine(dir);
    (app, rx)
}

/// The same, but its GitLab and Slack were connected here already.
fn taken_over(dir: &Path, more: &str) -> (Engine, Receiver<Update>) {
    import::tests::used(dir);
    import::tests::v03(&dir.join("armageddon-v0.3.db"), more);
    let (backend, _) = Backend::open(Context::default(), dir).unwrap();
    assert!(backend.submit(Command::Import).is_ok());
    wait("import", || backend.poll().filter(|s| s.imported));
    drop(backend);
    let (app, rx, _) = engine(dir);
    (app, rx)
}

fn named<'a>(s: &'a State, name: &str) -> &'a Connection {
    s.connections.iter().find(|c| c.name == name).unwrap()
}

fn resume(app: &mut Engine, name: &str) -> Id {
    let id = named(&app.state, name).id;
    assert!(app.change(|s| s.command(Command::Enable(id, true))));
    app.tick_bridges();
    id
}

/// All tests of this process share one stand-in for the keyring.
fn slot(token: &str, env: Value) -> (String, bridges::Entry) {
    let slot = uuid::Uuid::new_v4().to_string();
    let item = bridges::entry("armageddon", &format!("bridge-key/{slot}")).unwrap();
    let text = json!({"token":token,"env":env}).to_string();
    item.set_password(&text).unwrap();
    (slot, item)
}

fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(Instant::now() < end, "no {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// A GitLab that knows its user, and reports how it was asked.
fn gitlab() -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = crossbeam_channel::unbounded();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (mut head, mut byte) = (vec![], [0]);
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                head.push(byte[0]);
            }
            let head = String::from_utf8(head).unwrap();
            let body = if head.starts_with("GET /api/v4/user ") {
                r#"{"id":7,"username":"me","name":"Robin Doe"}"#
            } else {
                "[]"
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send(head);
        }
    });
    (url, rx)
}

/// The GitLab bridge after it was resumed, and its server.
fn back(dir: &Path, more: &str) -> (Engine, Receiver<Update>, Id, String, Receiver<String>) {
    let (url, asked) = gitlab();
    // As v0.3.0's bridge wrote them.
    let old = dir.join("bridges/gitlab");
    let put = json!({"base_revision":"r0","values":{"base_url":url,"projects":["pay/api"]},
        "secrets":{"token":TOKEN}});
    Settings::initialize(
        &old,
        &crate::providers::schema(Source::GitLab).unwrap(),
        FileSecrets::new(&old),
        serde_json::from_value(put).unwrap(),
        |_| vec![],
    )
    .unwrap();
    let secrets = old.join("secrets.json");
    assert!(fs::read_to_string(&secrets).unwrap().contains(TOKEN));

    let (mut app, rx) = imported(dir, more);
    assert!(secrets.exists());
    let id = resume(&mut app, "GitLab");
    pump(&mut app, &rx, |s| {
        let w = &s.connection(id).unwrap().wire;
        w.as_ref().unwrap().settings.is_some()
    });
    (app, rx, id, url, asked)
}

#[test]
fn a_built_in_bridge_goes_on_with_its_old_settings_and_token() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _rx, id, url, asked) = back(dir.path(), "");
    let c = app.state.connection(id).unwrap();
    let w = c.wire.as_ref().unwrap();
    assert_eq!((c.account.as_str(), c.status.as_str()), ("7", "Ready"));
    let settings = w.settings.as_ref().unwrap();
    assert_eq!(settings.values["base_url"], url);
    assert!(
        settings
            .secrets_set
            .iter()
            .any(|name| name.as_str() == "token")
    );
    let head = asked.try_iter().next().unwrap().to_lowercase();
    assert!(head.contains(&format!("authorization: bearer {TOKEN}\r\n")));
    // The secret isn't in a file anymore, and there's no second folder.
    let root = dir.path().join("bridges");
    assert!(!root.join("gitlab/secrets.json").exists());
    assert!(!root.join(&c.credential).exists());
}

#[test]
fn a_resumed_bridge_finds_its_settings_again_after_an_earlier_build() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _rx, id, url, _) = back(dir.path(), "");
    let c = app.state.connection(id).unwrap().clone();
    drop(app);
    // It started the bridge in a folder of its own, where nothing is set up.
    let own = dir.path().join("bridges").join(&c.credential);
    fs::create_dir(&own).unwrap();
    import::tests::once::save_with_an_earlier_build(dir.path());
    let address = |id| {
        let (mut app, rx, _) = engine(dir.path());
        app.tick_bridges();
        let wire = |s: &State| s.connection(id).unwrap().wire.clone().unwrap();
        pump(&mut app, &rx, |s| wire(s).settings.is_some());
        let w = wire(&app.state);
        (
            w.settings.unwrap().values.get("base_url").cloned(),
            w.v03,
            w.replaced,
        )
    };
    let v03 = c.wire.unwrap().v03;
    assert!(v03.is_some());
    assert_eq!(address(id), (Some(json!(url)), v03.clone(), None));

    // What the person set up there since is newer. The rest only matters for a disconnect.
    let settings = json!({"revision":1,"values":{"base_url":"http://127.0.0.1:9"}});
    fs::write(own.join("settings.json"), settings.to_string()).unwrap();
    import::tests::once::save_with_an_earlier_build(dir.path());
    assert_eq!(address(id), (Some(json!("http://127.0.0.1:9")), None, v03));
}

#[test]
fn a_resumed_bridge_goes_on_where_it_stopped_and_keeps_what_was_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let until = now() - 3 * 60 * 60;
    let more = format!(
        "UPDATE scan_reports SET window_from={0}, window_to={0} WHERE bridge_id='gitlab';",
        until * 1_000_000_000
    );
    let (mut app, rx, id, _, asked) = back(dir.path(), &more);
    let complete = |s: &State| {
        let w = &s.connection(id).unwrap().wire;
        let done = w.as_ref().unwrap().complete.get("project:pay/api");
        done.unwrap().as_jiff().as_second()
    };
    pump(&mut app, &rx, |s| complete(s) > until);
    let from = asked.try_iter().find_map(|head| {
        let path = head.split(' ').nth(1)?;
        let url = url::Url::parse(&format!("http://gitlab{path}")).unwrap();
        let mut query = url.query_pairs().filter(|_| path.contains("pay%2Fapi/"));
        let (_, after) = query.find(|(name, _)| name == "updated_after")?;
        Some(after.parse::<jiff::Timestamp>().unwrap().as_second())
    });
    // Its scans overlap a little.
    assert!((until - 900..=until).contains(&from.unwrap()));

    // It said hello in its own words, which aren't those that were kept of it.
    let policies = &app.state.connection(id).unwrap().policies;
    let policies: Vec<_> = policies.iter().map(|(k, p)| (k.as_str(), *p)).collect();
    assert_eq!(
        policies,
        [
            ("change.approve", Policy::Never),
            ("change.diff", Policy::Never)
        ]
    );
}

/// A program with one place, that had an item at each of these times.
struct Runs(Vec<Time>);
impl Bridge for Runs {
    fn options(&self) -> Options {
        Options {
            scan_step: Duration::from_secs(30 * 86_400),
            ..Options::default()
        }
    }
    fn describe(&self) -> Describe {
        Describe::new("Deploys", "1.0", "deploys").event_kinds(["x.deploys.finished"])
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        let prod =
            json!({"id":"env:prod","kind":"environment","label":"prod","interval_seconds":300});
        Configured::ok()
            .account(serde_json::from_value(json!({"id":"bot"})).unwrap())
            .scope(serde_json::from_value(prod).unwrap())
    }
    async fn scan(&self, _: &p::hello::Scope, w: p::scans::Window, _: &Ctx) -> Scanned {
        let window = w.from().as_jiff().as_second()..w.to().as_jiff().as_second();
        let found = self.0.iter().filter(|at| window.contains(at)).map(|&at| {
            let id = format!("deploys:run:{at}");
            let at = jiff::Timestamp::from_second(at).unwrap();
            serde_json::from_value(json!({"id":id,"kind":"x.deploys.finished","subject":id,
                "scope":"env:prod","occurred_at":at,"text":"Failed"}))
            .unwrap()
        });
        Scanned::complete(found.collect())
    }
}

#[test]
fn runs() {
    if let Ok(times) = std::env::var("RUNS") {
        let times = times.split(' ').map(|at| at.parse().unwrap()).collect();
        let bridge = armageddon_bridge::sdk::run(Runs(times));
        let _ = runtime().unwrap().block_on(bridge);
    }
}

#[test]
fn what_came_in_since_the_last_scan_of_v03_is_sorted() {
    const HOUR: Time = 3600;
    const DAY: Time = 24 * HOUR;
    // How long ago that scan and each item were, and whether the item waits to be sorted.
    for (until, more, items) in [
        // One was there already, but its source showed it only later.
        (3 * HOUR, "", [(HOUR, true), (3 * HOUR + 120, true)]),
        (20 * DAY, "", [(6 * DAY, true), (8 * DAY, false)]),
        // Its program was changed after it said hello, or it couldn't sign in at last.
        (3 * HOUR, "DELETE FROM hellos", [(HOUR, true), (60, true)]),
        (
            3 * HOUR,
            "UPDATE hellos SET hello=json_remove(hello,'$.account','$.scopes[0]')",
            [(HOUR, true), (60, true)],
        ),
        // The person had paused it. That time is history here too.
        (
            3 * HOUR,
            "UPDATE bridges SET enabled=0",
            [(HOUR, false), (60, false)],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let start = now();
        let times = items.map(|(ago, _)| (start - ago).to_string()).join(" ");
        let (mut app, rx) = imported(
            dir.path(),
            &format!(
                "UPDATE bridges SET path='{}', args=json_array('--exact','backend::protocol::tests::v03::runs')
                     WHERE bridge_id='deploys';
                 INSERT INTO bridge_env VALUES('deploys',1,'RUNS',0,'{times}');
                 UPDATE scan_reports SET window_from={1}, window_to={1} WHERE bridge_id='deploys';
                 {more};",
                std::env::current_exe().unwrap().display(),
                (start - until) * 1_000_000_000
            ),
        );
        resume(&mut app, "Deploys");
        let found = |s: &State, ago: Time| {
            let key = format!("deploys:run:{}", start - ago);
            let mut rows = s.events.iter();
            rows.find(|e| e.data.key == key).map(|e| e.pending)
        };
        pump(&mut app, &rx, |s| {
            items.iter().all(|(ago, _)| found(s, *ago).is_some())
        });
        for (ago, sorted) in items {
            assert_eq!(found(&app.state, ago), Some(sorted), "{until} {more} {ago}");
        }
    }
}

#[test]
fn what_v03_had_decided_is_never_sent_from_here() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _rx, id, ..) = back(dir.path(), "");
    let s = &app.state;
    let send = |p: &Proposal| matches!(p.change, Change::Action(_) | Change::Push);
    let sent: Vec<_> = s.proposals.iter().filter(|p| send(p)).collect();
    assert!(sent.iter().any(|p| p.change == Change::Push));
    for p in &sent {
        assert!(s.check_dispatch(p).unwrap_err().contains("v0.3.0"));
    }
    // Not even when it's bound to the bridge like a new one. Nothing else would stop it.
    let old = sent.iter().find(|p| p.body == "Could we cap the attempts?");
    let mut row = (**old.unwrap()).clone();
    row.status = Status::Pending;
    row.base = s.connection(id).unwrap().revision;
    row.payload["binding"] = s.bridge_binding(&row).unwrap();
    assert!(s.check_dispatch(&row).unwrap_err().contains("v0.3.0"));
    row.payload["v03"].take();
    assert_eq!(s.check_dispatch(&row), Ok(()));
}

#[test]
fn a_late_answer_about_an_old_action_stays_in_view_and_wakes_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _rx) = imported(dir.path(), "");
    let mut s = (*app.state).clone();
    let mut rows = s.proposals.iter();
    let old = rows.find(|p| p.body == "Could we cap the attempts?");
    let old = old.unwrap().clone();
    let (bridge, events) = (s.carrier(&old).unwrap(), s.events.clone());
    let answer: p::ActionOutcome = serde_json::from_value(json!({
        "idempotency_key":old.payload["wire"]["key"],"status":"rejected",
        "at":"2026-12-10T11:36:00Z",
        "error":{"code":"precondition_failed","message":"Moved on",
            "field":"preconditions.gitlab.head_sha","found":"b".repeat(40)}
    }))
    .unwrap();
    calls::outcome(&mut s, bridge, p::Outcome::Action(answer)).unwrap();
    let p = s.proposal(old.id).unwrap();
    assert_eq!(p.status, Status::Failed);
    assert_eq!(p.note, "The merge request has new commits.");
    // The person puts it aside. Nothing here can send it again.
    let waits = |w: &Waiting| matches!(w, Waiting::Decision(q) if q.id == old.id);
    assert!(s.waiting().iter().any(waits));
    assert!(!s.can_send_again(p));
    // That was days ago, so it says nothing about the merge request today.
    assert_eq!(s.events, events);
    assert!(p.told.is_empty());
    assert!(s.tasks.is_empty());
}

#[test]
fn what_v03_had_sent_doesnt_keep_the_same_words_from_another_try() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _rx) = imported(dir.path(), "");
    let mut s = (*app.state).clone();
    let mut rows = s.proposals.iter();
    let old = rows.find(|p| p.body == "Yes, I'm on PAY-42 now.").unwrap();
    assert_eq!(old.status, Status::Sent);
    let mut new = Proposal {
        status: Status::Failed,
        undelivered: true,
        payload: Value::Null,
        ..old.clone()
    };
    new.payload["binding"] = s.bridge_binding(&new).unwrap();
    let id = s.propose(new);
    let revision = s.proposal(id).unwrap().revision;
    // Its bridge is still paused, and that is all that stops it.
    assert_eq!(
        s.decide(id, revision, true),
        Err("Check the bridge settings and rescan".into())
    );
}

#[test]
fn a_secret_stays_in_its_file_until_the_keyring_has_it() {
    #[derive(Default)]
    struct Mem(Mutex<BTreeMap<String, p::Secret>>, bool);
    impl SecretStore for Mem {
        fn all(&self) -> io::Result<BTreeMap<String, p::Secret>> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn apply(&self, changes: &BTreeMap<String, Option<p::Secret>>) -> io::Result<()> {
            if self.1 {
                return Err(io::Error::other("Locked"));
            }
            for (name, secret) in changes {
                let secret = secret.clone().unwrap();
                self.0.lock().unwrap().insert(name.clone(), secret);
            }
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("secrets.json");
    let text = json!({"token":TOKEN,"other":"old"}).to_string();
    fs::write(&file, &text).unwrap();
    let locked = Mem(Mutex::default(), true);
    assert!(runner::adopt(dir.path(), &locked).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), text);

    // One that was entered here already is newer.
    let store = Mem::default();
    let newer = BTreeMap::from([("other".to_owned(), Some(p::Secret::new("new")))]);
    store.apply(&newer).unwrap();
    runner::adopt(dir.path(), &store).unwrap();
    assert!(!file.exists());
    let saved = store.all().unwrap();
    assert_eq!(
        (saved["token"].expose(), saved["other"].expose()),
        (TOKEN, "new")
    );
    runner::adopt(dir.path(), &store).unwrap();

    // The bridge asks for what can't be read, and nothing is thrown away.
    fs::write(&file, "{").unwrap();
    runner::adopt(dir.path(), &store).unwrap();
    assert!(file.exists());
}

#[test]
fn a_bridge_that_runs_on_its_own_is_known_by_its_old_token() {
    let dir = tempfile::tempdir().unwrap();
    let token = token().unwrap();
    let (slot, item) = slot(&token, json!({}));
    // Only this test's bridge can be there.
    let own = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", own.local_addr().unwrap());
    let (mut app, rx) = imported(
        dir.path(),
        &format!(
            "UPDATE bridges SET keyring_generation='{slot}', url='{url}' WHERE bridge_id='notes';
             UPDATE hellos SET hello=json_set(hello,'$.base_url','{url}') WHERE bridge_id='notes';"
        ),
    );
    let id = resume(&mut app, "Notes");
    let c = app.state.connection(id).unwrap();
    assert_eq!(c.status, "Ready");
    let mut hello = json!(c.wire.as_ref().unwrap().hello);
    hello["bridge"]["version"] = json!("2");
    let server = app.protocol.server.as_ref().unwrap().port;
    let bearer = token.to_string();
    let said = thread::spawn(move || {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{server}/v1/hello"))
            .bearer_auth(bearer)
            .json(&hello)
            .send()
            .unwrap()
            .status()
    });
    pump(&mut app, &rx, |s| {
        s.connection(id).unwrap().wire.as_ref().unwrap().online
    });
    assert_eq!(said.join().unwrap(), 200);
    // It's kept like the others from now on.
    let c = app.state.connection(id).unwrap().clone();
    let kept = bridges::entry(bridges::SERVICE, &c.credential).unwrap();
    assert_eq!(kept.get_password().unwrap(), *token);
    item.delete_credential().unwrap();
    assert_eq!(bridges::secret(&c).unwrap(), token);
}

#[test]
fn a_program_starts_with_its_old_folder_and_variables() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("the work");
    fs::create_dir(&work).unwrap();
    let script = r#"printf "%s|" "$BUILDS_TOKEN" "$REGION" "$ARMAGEDDON_STATE_DIR" "$1" >part; mv part seen; sleep 60"#;
    let (slot, item) = slot("armb_", json!({"BUILDS_TOKEN":TOKEN}));
    let (mut app, _rx) = imported(
        dir.path(),
        &format!(
            "UPDATE bridges SET keyring_generation='{slot}', cwd='{}', path='/bin/sh',
                 args=json_array('-c','{script}','sh','two words') WHERE bridge_id='builds';
             INSERT INTO bridge_env(bridge_id, position, name, secret, value)
                 VALUES ('builds', 1, 'REGION', 0, 'eu west'), ('builds', 2, 'ARMAGEDDON_STATE_DIR', 0, '/x');",
            work.display()
        ),
    );
    resume(&mut app, "Builds");
    let seen = wait("output", || fs::read_to_string(work.join("seen")).ok());
    let state = dir.path().join("bridges/builds");
    assert_eq!(
        seen,
        format!("{TOKEN}|eu west|{}|two words|", state.display())
    );
    // Nobody else learns the secret.
    let c = named(&app.state, "Builds");
    assert!(!format!("{:?}", app.state).contains(TOKEN));
    assert_eq!(
        c.wire.as_ref().unwrap().v03.as_ref().unwrap().env["BUILDS_TOKEN"],
        None
    );

    // Without it the program isn't started, and says why.
    let id = c.id;
    item.delete_credential().unwrap();
    assert!(app.change(|s| s.command(Command::Enable(id, false))));
    resume(&mut app, "Builds");
    assert_eq!(
        named(&app.state, "Builds").status,
        "Its credentials from v0.3.0 are gone. Connect this bridge again."
    );
    assert!(!app.protocol.running.contains_key(&id));
}

#[test]
fn disconnecting_deletes_what_v03_had_stored() {
    for start in [imported, taken_over] {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("bridges/gitlab");
        fs::create_dir_all(&old).unwrap();
        for name in ["secrets.json", "settings.json"] {
            fs::write(old.join(name), "{}").unwrap();
        }
        let (slot, item) = slot("armb_", json!({}));
        let more =
            format!("UPDATE bridges SET keyring_generation='{slot}' WHERE bridge_id='gitlab'");
        let (mut app, _rx) = start(dir.path(), &more);
        app.change(|s| s.command(Command::ClearNotice));
        // Another one's stay.
        let slack = named(&app.state, "Slack").id;
        assert!(app.change(|s| s.command(Command::Disconnect(slack))));
        assert!(old.join("secrets.json").exists() && item.get_password().is_ok());
        let id = named(&app.state, "GitLab").id;
        assert!(app.change(|s| s.command(Command::Disconnect(id))));
        assert!(app.state.notice.is_empty(), "{}", app.state.notice);
        assert!(!old.join("secrets.json").exists() && item.get_password().is_err());
        assert!(old.join("settings.json").exists());
    }
}

/// A bridge that notes in its folder what it did.
struct Diary(PathBuf);
impl Bridge for Diary {
    fn describe(&self) -> Describe {
        Mock(Arc::default()).describe()
    }
    async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
        Mock(Arc::default()).configure(settings, ctx).await
    }
    async fn act(&self, a: &p::ActionRequest, _: &Ctx) -> Acted {
        let mut file = fs::File::options();
        let file = file.create(true).append(true).open(self.0.join("diary"));
        writeln!(file.unwrap(), "{}", a.idempotency_key.as_str()).unwrap();
        Acted::succeeded(p::Receipt::default())
    }
}

#[test]
fn diary() {
    if let Some(dir) = std::env::var_os("ARMAGEDDON_STATE_DIR") {
        let bridge = armageddon_bridge::sdk::run(Diary(dir.into()));
        let _ = runtime().unwrap().block_on(bridge);
    }
}

#[test]
fn an_unconfirmed_action_is_settled_by_its_bridge_and_not_sent_again() {
    // An action that the bridge did, before the answer got lost.
    let dir = tempfile::tempdir().unwrap();
    let before = tempfile::tempdir().unwrap();
    let state = dir.path().join("bridges/deploys");
    fs::create_dir_all(&state).unwrap();
    let (mut app, rx, env) = engine(before.path());
    let env = Env {
        state_dir: state.clone(),
        ..env
    };
    let rt = runtime().unwrap();
    let server = rt
        .block_on(Sdk::new(Diary(state.clone()), env).start())
        .unwrap();
    pump(&mut app, &rx, |s| {
        s.connections[0].wire.as_ref().unwrap().online
    });
    let seen = serde_json::from_value(sample()).unwrap();
    rt.block_on(server.ctx().push_events(vec![seen])).unwrap();
    pump(&mut app, &rx, |s| !s.events.is_empty());
    assert!(app.change(|s| {
        let stream = s.streams[0].id;
        s.events[0].links.push(stream);
        let action = Action {
            event: s.events[0].id,
            kind: "x.echo.mark".into(),
            body: r#"{"name":"done"}"#.into(),
            ..Default::default()
        };
        s.suggest_action(stream, action, false, false)?;
        let row = s.proposals.last().unwrap();
        s.decide(row.id, row.revision, true)
    }));
    app.tick();
    pump(&mut app, &rx, |s| s.proposals[0].status == Status::Sent);
    let key = app.state.proposals[0].payload["wire"]["key"]
        .as_str()
        .unwrap();
    let diary = || fs::read_to_string(state.join("diary")).unwrap();
    assert_eq!(diary(), format!("{key}\n"));
    rt.block_on(server.stop(Duration::from_millis(100)));

    let program = std::env::current_exe().unwrap();
    let (mut app, rx) = imported(
        dir.path(),
        &format!(
            "UPDATE bridges SET path='{}', args=json_array('--exact','backend::protocol::tests::v03::diary')
                 WHERE bridge_id='deploys';
             DELETE FROM hellos WHERE bridge_id='deploys';
             UPDATE proposals SET bridge_id='deploys', state=json_set(state,
                 '$.approval.idempotency_key','{key}',
                 '$.approval.at',strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 minutes')) WHERE seq=3;",
            program.display()
        ),
    );
    let question = |s: &State| {
        let mut rows = s.proposals.iter();
        rows.find(|p| p.payload["wire"]["key"] == key)
            .unwrap()
            .clone()
    };
    assert_eq!(question(&app.state).status, Status::Unknown);
    app.tick();
    let id = resume(&mut app, "Deploys");
    pump(&mut app, &rx, |s| {
        s.connection(id).unwrap().wire.as_ref().unwrap().online
    });
    app.tick();
    pump(&mut app, &rx, |s| question(s).status != Status::Unknown);
    let answer = question(&app.state);
    assert_eq!(answer.status, Status::Sent, "{}", answer.note);
    app.tick();
    assert_eq!(diary(), format!("{key}\n"));
}
