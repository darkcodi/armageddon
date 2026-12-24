//! The real bridge for Splunk between a fake Splunk and the coordinator. Every alert and every
//! exceeded limit needs a decision of its own. Only log lines may share one.
use super::*;
use crate::splunk::{Rule, cluster::normalize_event};
use axum::{Router, extract::State as Shared, http::Uri};

#[derive(Default)]
struct World {
    fired: Vec<Value>, // newest first, as Splunk lists them
    lines: Vec<(Time, Value)>,
    odd: bool, // which minutes have too many lines
}
type Fake = Arc<Mutex<World>>;

async fn answer(Shared(world): Shared<Fake>, uri: Uri, body: String) -> String {
    let form: HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes()).collect();
    let time = |key| form[key].parse::<f64>().unwrap() as Time;
    let world = world.lock().unwrap();
    match uri.path() {
        "/services/authentication/current-context" => {
            json!({"entry":[{"content":{"username":"reader"}}]})
        }
        "/servicesNS/-/-/alerts/fired_alerts/-" => json!({"entry":world.fired}),
        "/services/search/jobs" if form["search"].contains("stats count by") => {
            let rows: Vec<_> = (time("earliest_time")..time("latest_time"))
                .filter(|t| t % 60 == 0)
                .map(|t| {
                    let many = (t / 60 % 2 == 1) == world.odd;
                    json!({"bucket_start":t.to_string(),"count":if many {"41"} else {"3"}})
                })
                .collect();
            json!({"results":rows})
        }
        "/services/search/jobs" => {
            let window = time("earliest_time")..time("latest_time");
            let found = world.lines.iter().filter(|(at, _)| window.contains(at));
            json!({"results":found.map(|(_, row)| row).collect::<Vec<_>>()})
        }
        path => panic!("unexpected call to {path}"),
    }
    .to_string()
}

struct Splunk {
    app: Engine,
    rx: Receiver<Update>,
    env: Env,
    world: Fake,
    rt: Runtime,
    stream: Id,
    _dir: tempfile::TempDir,
}

impl Splunk {
    /// A connection that has watched these scopes for an hour.
    fn watching(scopes: &[&str], mut values: Value) -> Self {
        let rt = runtime().unwrap();
        let world = Fake::default();
        let fake = Router::new().fallback(answer).with_state(world.clone());
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        values["base_url"] = json!(format!("http://{}", listener.local_addr().unwrap()));
        values["interval_minutes"] = json!(10);
        rt.spawn(async move { axum::serve(listener, fake).await });
        let settings = serde_json::from_value(
            json!({"base_revision":"r0","values":values,"secrets":{"token":"test-splunk-token"}}),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rx, _) = engine(dir.path());
        let root = app.protocol.root.clone();
        let saved = app.change(|s| {
            s.connections = Default::default();
            s.connect_builtin(
                &root,
                Source::Splunk,
                "Splunk".into(),
                None,
                settings,
                Default::default(),
            )?;
            let c = &mut s.connections[0];
            c.scopes = scopes.iter().map(|s| s.to_string()).collect();
            c.prepare_scans(now() - 3600, false);
            Ok(())
        });
        assert!(saved, "{}", app.state.notice);
        let c = app.state.connections[0].clone();
        let srv = app.protocol.server.as_ref().unwrap();
        let token = bridges::secret(&c).unwrap();
        let env = Env {
            daemon: format!("http://127.0.0.1:{}", srv.port).parse().unwrap(),
            bridge_id: c.credential.parse().unwrap(),
            token: Token::new(token.to_string()).unwrap(),
            state_dir: root.join(&c.credential),
            port: 0,
        };
        let session = srv.register(c.id, token).unwrap();
        let running = Running {
            session,
            child: None,
            next_health: now() + 3000,
            failures: 0,
        };
        app.protocol.running.insert(c.id, running);
        let stream = app.state.streams[0].id;
        Self {
            app,
            rx,
            env,
            world,
            rt,
            stream,
            _dir: dir,
        }
    }

    fn fire(&self, alert: &str, severity: u8) {
        let fired = &mut self.world.lock().unwrap().fired;
        let at = now() - 60 + fired.len() as Time;
        let sid = format!("scheduler__ops__search__RMD5_at_{at}_{}", fired.len());
        fired.insert(
            0,
            json!({
                "name":format!("{sid}_{at}"),"acl":{"app":"search","owner":"ops"},
                "content":{"savedsearch_name":alert,"sid":sid,"severity":severity,"trigger_time":at}
            }),
        );
    }

    fn log(&self, text: &str) {
        let lines = &mut self.world.lock().unwrap().lines;
        let at = now() - 60 + lines.len() as Time;
        let time = jiff::Timestamp::from_second(at).unwrap();
        let row = json!({
            "_time":time,"_raw":text,"_bkt":"app~1~4E1F","_cd":format!("1:{}", lines.len()),
            "index":"app","host":"gw-1","source":"/var/log/gw.log","sourcetype":"gw"
        });
        lines.push((at, row));
    }

    /// One run of the real bridge, until it has scanned every watch.
    fn scan(&mut self) {
        let bridge = Sdk::new(splunk_bridge::SplunkBridge::new(), self.env.clone())
            .secret_store(runner::Keyring(self.env.bridge_id.to_string()));
        let server = self.rt.block_on(bridge.start()).unwrap();
        let c = &self.app.state.connections[0];
        let done = c.coverage.len() + c.scopes.len();
        pump(&mut self.app, &self.rx, |s| {
            s.connections[0].coverage.len() >= done
        });
        self.rt.block_on(server.stop(Duration::from_millis(100)));
        let c = &self.app.state.connections[0];
        assert!(c.coverage.iter().all(|r| r.error.is_none() && !r.partial));
    }

    /// The Sorting Hat's turn. Returns the titles and texts it was asked about.
    fn sort(&mut self, links: impl Fn(&Event) -> Vec<Id>) -> Vec<String> {
        self.decide(|e| Routing {
            links: links(e),
            ..Default::default()
        })
    }
    fn decide(&mut self, route: impl Fn(&Event) -> Routing) -> Vec<String> {
        let started = self.app.change(|s| s.begin_sort());
        assert!(started, "nothing to sort: {}", self.app.state.notice);
        let t = self.app.state.tasks.last().unwrap().clone();
        let input = self.app.state.input(&t);
        let shown = input
            .events
            .iter()
            .map(|e| format!("{}: {}", e.data.title, e.data.body))
            .collect();
        let mut routing: Vec<_> = input
            .events
            .iter()
            .map(|e| Routing {
                event: e.id,
                event_revision: e.revision,
                reason: "Checked".into(),
                ..route(e)
            })
            .collect();
        crate::splunk::expand(input.log_groups, &mut routing);
        let turn = agents::Turn {
            output: AgentOutput {
                routing,
                ..Default::default()
            },
            patch: None,
            allowed: Default::default(),
        };
        self.app.change(|s| {
            s.complete(t.id, Ok(turn));
            Ok(())
        });
        assert!(
            self.app.state.notice.is_empty(),
            "{}",
            self.app.state.notice
        );
        shown
    }

    fn waiting(&self) -> Vec<&str> {
        let events = self.app.state.events.iter().filter(|e| e.pending);
        events.map(|e| e.data.title.as_str()).collect()
    }

    /// The events of every turn that a Lead was woken for.
    fn wakes(&self) -> Vec<&[Id]> {
        let tasks = self.app.state.tasks.iter().filter(|t| t.role == "Lead");
        tasks.map(|t| t.events.as_slice()).collect()
    }
}

#[test]
fn an_alert_never_shares_a_decision_with_a_similar_or_repeated_one() {
    let mut s = Splunk::watching(&["owner:ops"], json!({"alert_owners":["ops"]}));
    s.fire("Disk full on db1", 3);
    s.scan();
    s.sort(|_| vec![]);
    assert!(s.waiting().is_empty());

    // The skipped alert again, and a critical one with a similar name.
    s.fire("Disk full on db1", 3);
    s.fire("Disk full on db2", 6);
    s.scan();
    assert_eq!(s.waiting(), ["Disk full on db2", "Disk full on db1"]);
    assert!(s.app.state.sort_at.is_some());
    let stream = s.stream;
    let shown = s.sort(|e| {
        if e.data.title == "Disk full on db2" {
            vec![stream]
        } else {
            vec![]
        }
    });
    assert_eq!(shown.len(), 2, "{shown:?}");
    let links: Vec<_> = s.app.state.events.iter().map(|e| &e.links[..]).collect();
    assert_eq!(links, [&[][..], &[stream], &[]]);
    let last = s.app.state.batches.last().unwrap();
    assert!(!last.cached && last.decisions.iter().all(|r| r.log_group.is_none()));

    // Nor does another one follow the linked alert into its workstream.
    s.fire("Disk full on db3", 6);
    s.scan();
    assert_eq!(s.waiting(), ["Disk full on db3"]);
    assert!(s.app.state.events.last().unwrap().links.is_empty());
}

#[test]
fn a_rule_that_an_earlier_version_learned_from_an_alert_is_not_used() {
    let mut s = Splunk::watching(&["owner:ops"], json!({"alert_owners":["ops"]}));
    s.fire("Disk full on db1", 3);
    s.scan();
    s.sort(|_| vec![]);
    let first = s.app.state.events[0].clone();
    let rule = Rule {
        id: 1000,
        pattern: normalize_event(&first),
        last_hit: now(),
        hits: 1,
        ..Default::default()
    };
    s.app.change(|state| {
        state.log_rules.clear();
        state.log_rules.push(rule.clone());
        Ok(())
    });
    // Linking the alert by hand must not turn the old rule into a route either.
    let stream = s.stream;
    let link = Command::Link {
        event: first.id,
        revision: first.revision,
        add: Some(stream),
        remove: None,
    };
    assert!(s.app.change(|state| state.command(link)));
    s.fire("Disk full on db2", 6);
    s.scan();
    assert_eq!(s.waiting(), ["Disk full on db2"]);
    assert_eq!(s.app.state.log_rules[0], rule);
}

#[test]
fn an_exceeded_limit_gets_its_own_decision_and_log_lines_still_share_one() {
    let mut s = Splunk::watching(
        &["query:errors", "query:timeouts"],
        json!({"queries":[
            {"name":"errors","query":"index=app level=ERROR","max_count":10,"bucket_minutes":1},
            {"name":"timeouts","query":"index=app timeout"}
        ]}),
    );
    for shard in [3, 14, 15] {
        s.log(&format!("ERROR timeout connecting to db shard {shard}"));
    }
    s.scan();
    assert_eq!(s.app.state.events.len(), 8);
    // Ten minutes of counts, every other one above the limit, and three lines.
    let shown = s.sort(|_| vec![]);
    let limits = |rows: &[String]| rows.iter().filter(|r| r.contains("the max of 10")).count();
    assert_eq!((limits(&shown), shown.len()), (5, 6), "{shown:?}");
    assert_eq!(s.app.state.log_rules.len(), 1);

    s.world.lock().unwrap().odd = true;
    s.log("ERROR timeout connecting to db shard 92");
    s.scan();
    let line = s
        .app
        .state
        .events
        .iter()
        .rfind(|e| e.data.title == "timeouts");
    assert!(!line.unwrap().pending, "a line with a known pattern");
    let waiting = s.waiting();
    assert!(!waiting.is_empty() && waiting.iter().all(|t| *t == "errors"));
    let count = waiting.len();
    assert_eq!(s.sort(|_| vec![]).len(), count);
}

#[test]
fn an_alert_wakes_its_lead_at_once_while_log_lines_wait() {
    let mut s = Splunk::watching(
        &["owner:ops", "query:timeouts"],
        json!({"alert_owners":["ops"],"queries":[{"name":"timeouts","query":"index=app timeout"}]}),
    );
    let stream = s.stream;
    s.log("ERROR timeout connecting to db shard 3");
    s.scan();
    s.sort(|_| vec![stream]);
    s.log("ERROR timeout connecting to db shard 14");
    s.scan();
    let ids: Vec<_> = s.app.state.events.iter().map(|e| e.id).collect();
    assert_eq!(s.wakes(), [&ids[..1]]);
    assert_eq!(s.app.state.log_wakes[0].waiting, ids[1..]);

    // The first alert takes the waiting line with it. Neither it nor its repeat waits.
    for n in 2..5 {
        s.fire("Disk full on db1", 6);
        s.scan();
        s.sort(|_| vec![stream]);
        let alert = s.app.state.events.last().unwrap().id;
        let wakes = s.wakes();
        assert_eq!(wakes.len(), n);
        assert_eq!(wakes[n - 1].last(), Some(&alert));
        assert_eq!(wakes[n - 1].len(), if n == 2 { 2 } else { 1 });
        assert_eq!(s.app.state.tasks.last().unwrap().log_wake, n == 2);
        assert!(s.app.state.log_wakes[0].waiting.is_empty());
    }
}

#[test]
fn all_alerts_reach_their_lead_when_log_lines_come_with_them() {
    let mut s = Splunk::watching(
        &["owner:ops", "query:timeouts"],
        json!({"alert_owners":["ops"],"queries":[{"name":"timeouts","query":"index=app timeout"}]}),
    );
    let stream = s.stream;
    let given = |s: &Splunk| {
        let t = s.app.state.tasks.last().unwrap();
        assert!(t.role == "Lead" && t.log_wake);
        let input = s.app.state.input(t);
        let alerts = input.events.iter().filter(|e| !crate::splunk::is_log(e));
        let titles: Vec<_> = alerts.map(|e| e.data.title.clone()).collect();
        let lines: usize = input.log_groups.iter().map(|g| g.occurrences).sum();
        (titles, lines, t.prompt.clone())
    };
    s.log("ERROR timeout connecting to db shard 3");
    for n in 0..20 {
        s.fire(&format!("Disk full on db{n}"), 6);
    }
    s.scan();
    s.sort(|_| vec![stream]);
    let (titles, lines, prompt) = given(&s);
    assert_eq!((titles.len(), lines), (20, 1), "{titles:?}");
    assert!(!prompt.contains("the last"), "{prompt}");

    // A suggestion that is accepted can bring more than one turn takes.
    for n in 20..30 {
        s.fire(&format!("Disk full on db{n}"), 6);
    }
    s.scan();
    s.sort(|_| vec![stream]);
    let ids: Vec<_> = s.app.state.events.iter().map(|e| e.id).collect();
    s.app.change(|s| {
        s.wake(stream, ids);
        Ok(())
    });
    let (titles, lines, prompt) = given(&s);
    assert_eq!((titles.len(), lines), (25, 1), "{titles:?}");
    assert!(titles.iter().any(|t| t.contains("db29")), "{titles:?}");
    assert!(prompt.contains("the last 25 of 30"), "{prompt}");
}

/// Splunk lists the newest alert first. So the newest one of a scan is saved first.
#[test]
fn a_lead_gets_the_newest_alerts_of_a_long_suggestion() {
    for lines in [0, 1] {
        let mut s = Splunk::watching(
            &["owner:ops", "query:timeouts"],
            json!({"alert_owners":["ops"],"queries":[{"name":"timeouts","query":"index=app timeout"}]}),
        );
        if lines > 0 {
            s.log("ERROR timeout connecting to db shard 3");
        }
        for n in 0..40 {
            s.fire(&format!("Disk full on db{n}"), 6);
        }
        s.scan();
        while !s.waiting().is_empty() {
            let known = s.app.state.proposals.last();
            let key = known.and_then(Proposal::pending_stream_key);
            let key = key.unwrap_or("new_disks".into());
            s.decide(|_| Routing {
                propose: "Disks".into(),
                proposal_key: key.clone(),
                ..Default::default()
            });
        }
        let [p] = &s.app.state.proposals[..] else {
            panic!("{:?}", s.app.state.proposals)
        };
        let accept = Command::Decide {
            id: p.id,
            revision: p.revision,
            approve: true,
        };
        assert!(s.app.change(|state| state.command(accept)));

        let t = s.app.state.tasks.last().unwrap();
        assert_eq!((t.role.as_str(), t.log_wake), ("Lead", lines > 0));
        assert!(t.prompt.contains("the last 25 of 40"), "{}", t.prompt);
        let input = s.app.state.input(t);
        let alerts = input.events.iter().filter(|e| !crate::splunk::is_log(e));
        let titles: Vec<_> = alerts.map(|e| e.data.title.clone()).collect();
        let newest: Vec<_> = (15..40).map(|n| format!("Disk full on db{n}")).collect();
        assert_eq!(titles, newest);
        let found: usize = input.log_groups.iter().map(|g| g.occurrences).sum();
        assert_eq!(found, lines);
    }
}
