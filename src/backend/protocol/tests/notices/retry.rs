//! Where a text can go when you try it again: to the place and under the conditions that you
//! approved it for, or nowhere.
use super::*;
use crate::live::tests::notices::new_secret;
use axum::{
    Router,
    http::{Method, StatusCode, Uri},
};
use std::cell::Cell;

/// A Jira site that can refuse comments and keeps those it took.
#[derive(Default)]
struct Site {
    refuse: AtomicBool,
    comments: Mutex<Vec<String>>,
}
impl Site {
    fn open(self: &Arc<Self>, rt: &Runtime) -> String {
        let site = self.clone();
        let service = Router::new().fallback(move |method: Method, uri: Uri, body: String| {
            let site = site.clone();
            async move {
                let path = uri.path();
                if method == Method::POST && path.ends_with("/issue/PAY-7/comment") {
                    if site.refuse.load(Ordering::SeqCst) {
                        return (StatusCode::FORBIDDEN, "{}".to_owned());
                    }
                    site.comments.lock().unwrap().push(body);
                    let made = json!({"id":"900","body":{},"created":"2026-12-21T10:00:00.000+0000","author":{"accountId":"557058:zed"}});
                    return (StatusCode::CREATED, made.to_string());
                }
                let answer = if path.ends_with("/myself") {
                    json!({"accountId":"557058:zed","displayName":"Zed Ward","accountType":"atlassian","active":true})
                } else if path.ends_with("/issue/PAY-7") {
                    json!({"key":"PAY-7","fields":{"summary":"Refunds fail","status":{"name":"Open"},"created":"2026-12-21T09:00:00.000+0000"}})
                } else {
                    json!({"issues":[],"isLast":true})
                };
                (StatusCode::OK, answer.to_string())
            }
        });
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        rt.spawn(async move { axum::serve(listener, service).await.unwrap() });
        url
    }
    fn comments(&self) -> Vec<String> {
        self.comments.lock().unwrap().clone()
    }
}

/// The real Jira bridge at the first of two sites, with a comment that this site refused.
/// The other one knows the same ticket and the same account.
fn refused_by_jira() -> (World, Id, [(String, Arc<Site>); 2]) {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(dir.path());
    let c = &mut Arc::make_mut(&mut app.state).connections[0];
    c.name = "Jira".into();
    c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(Source::Jira);
    let rt = runtime().unwrap();
    let sites = [(); 2].map(|()| {
        let site = Arc::<Site>::default();
        (site.open(&rt), site)
    });
    sites[0].1.refuse.store(true, Ordering::SeqCst);
    let bridge = jira_bridge::JiraBridge::with_gateway(sites[0].0.parse().unwrap());
    let server = rt.block_on(Sdk::new(bridge, env).start()).unwrap();
    let mut w = World {
        app,
        rx,
        service: Arc::default(),
        server: Some(server),
        rt,
        _dir: dir,
    };
    w.move_to(&sites[0].0, json!({}));
    w.push("/v1/events", json!({"events":[{
        "id":"jira:issue:PAY-7:created","kind":"ticket.created","subject":"jira:issue:PAY-7",
        "subject_title":"PAY-7 · Refunds fail","scope":"project:PAY","occurred_at":jiff::Timestamp::now(),
        "text":"Refunds fail since noon","url":"https://acme-sandbox.atlassian.net/browse/PAY-7","fields":{"status":"Open"}
    }]}));
    let (stream, event) = (w.app.state.streams[0].id, w.app.state.events[0].id);
    assert!(w.app.change(|s| {
        s.events[0].links.push(stream);
        s.events[0].pending = false;
        s.suggest_action(
            stream,
            Action {
                kind: "ticket.comment".into(),
                event,
                body: "We found it".into(),
                ..Default::default()
            },
            false,
            false,
        )
    }));
    let id = w.app.state.proposals[0].id;
    assert!(w.command(press(&w.app.state, id, "Approve")));
    assert_eq!(w.send(id), Status::Failed);
    (w, id, sites)
}

impl World {
    /// Save settings of the bridge and wait until it works with them.
    fn save(&mut self, at: usize, settings: Value) {
        pump(&mut self.app, &self.rx, |s| {
            s.connections[at].wire.as_ref().unwrap().settings.is_some()
        });
        let c = &self.app.state.connections[at];
        let saved = c.wire.as_ref().unwrap().settings.as_ref().unwrap();
        let mut put = json!({"base_revision":saved.revision});
        for (key, value) in settings.as_object().unwrap() {
            put[key] = value.clone();
        }
        self.configure(at, serde_json::from_value(put).unwrap());
    }
    fn configure(&mut self, at: usize, put: p::SettingsPut) {
        let c = &self.app.state.connections[at];
        let (id, revision) = (c.id, c.revision);
        self.app.configure(id, revision, put);
        assert_eq!(self.app.state.connections[at].revision, revision + 1);
        // It says that it is ready before or after it confirms the settings.
        let ready = Cell::new(false);
        pump(&mut self.app, &self.rx, |s| {
            let c = &s.connections[at];
            ready.set(ready.get() || c.status == "Ready");
            ready.get() && c.wire.as_ref().unwrap().settings.is_some() && !c.account.is_empty()
        });
    }
    /// Settings of the Jira bridge: this site and a new token, with other values on top.
    fn move_to(&mut self, site: &str, other: Value) {
        let mut values = json!({"site":site,"email":"zed@example.com","projects":["PAY"]});
        for (key, value) in other.as_object().unwrap() {
            values[key] = value.clone();
        }
        let token = format!("token-{}", self.app.state.connections[0].revision);
        self.save(0, json!({"values":values,"secrets":{"api_token":token}}));
    }
    /// Everything that could still get the text out, also buttons that the card no longer has.
    fn insist(&mut self, id: Id, reworded: Option<&str>) {
        let revision = |w: &Self| w.app.state.proposal(id).unwrap().revision;
        if let Some(body) = reworded {
            let (revision, body) = (revision(self), body.into());
            self.command(Command::Edit { id, revision, body });
        }
        for _ in 0..2 {
            let revision = revision(self);
            self.command(Command::Decide {
                id,
                revision,
                approve: true,
            });
            self.send(id);
        }
    }
    /// How often the Lead was asked to look at this text again.
    fn rechecks(&self, id: Id) -> usize {
        let tasks = self.app.state.tasks.iter();
        tasks.filter(|t| t.recheck == [id]).count()
    }
    /// The card is history: nothing waits for you, and it has no buttons.
    fn outdated(&self, id: Id, why: &str) {
        let p = self.app.state.proposal(id).unwrap();
        assert_eq!((&p.status, p.note.as_str()), (&Status::Superseded, why));
        assert_eq!(proposals(&self.app.state).count(), 0);
        let card = card(&self.app.state, id);
        assert!(card.page().contains(&"Outdated"));
        for button in ["Try again", "Edit", "Put aside", "Approve"] {
            assert!(!card.page().contains(&button), "{button}");
        }
    }
}

const REWORDED: [Option<&str>; 2] = [None, Some(r#"{"name":"reworded"}"#)];

#[test]
fn what_you_approved_for_one_site_never_reaches_another() {
    for reworded in [None, Some("We found it, sorry")] {
        let (mut w, id, [_, (production, site)]) = refused_by_jira();
        let account = w.app.state.connections[0].account.clone();
        w.move_to(&production, json!({}));
        assert_eq!(w.app.state.connections[0].account, account);
        w.insist(id, reworded);
        assert_eq!(site.comments(), [""; 0], "went to a site you never saw");
        w.outdated(id, "Connection changed");
    }
}

#[test]
fn a_new_token_and_other_places_keep_the_choice_to_try_again() {
    let (mut w, id, [(sandbox, site), _]) = refused_by_jira();
    site.refuse.store(false, Ordering::SeqCst);
    w.move_to(
        &sandbox,
        json!({"projects":["PAY","OPS"],"interval_minutes":7}),
    );
    assert_eq!(proposals(&w.app.state).count(), 1);
    assert!(w.command(press(&w.app.state, id, "Try again")));
    assert_eq!(w.send(id), Status::Sent);
    assert_eq!(site.comments().len(), 1);
}

#[test]
fn a_custom_bridge_can_keep_its_address_in_any_setting_but_not_in_a_secret() {
    // The form also writes out what was left to its default.
    let mut w = World::new();
    let id = w.refused();
    let bridge = w.app.state.connections[0].id;
    let Command::BridgeSettings(_, revision, put) =
        new_secret(&w.app.state, bridge, "token", "fresh")
    else {
        panic!("not a change of settings")
    };
    assert!(!put.values.is_empty());
    assert_eq!(revision, w.app.state.connections[0].revision);
    w.service.refuse.store(false, Ordering::SeqCst);
    w.configure(0, *put);
    assert!(w.command(press(&w.app.state, id, "Try again")));
    assert_eq!(w.send(id), Status::Sent);

    for reworded in REWORDED {
        let mut w = World::new();
        let id = w.refused();
        w.save(0, json!({"values":{"room":"ops"}}));
        w.outdated(id, "Connection changed");
        w.insist(id, reworded);
        assert_eq!(w.tries().len(), 1);
        w.outdated(id, "Connection changed");
    }
}

#[test]
fn only_a_new_address_takes_a_built_in_bridge_elsewhere() {
    let mut w = World::new();
    let id = w.refused();
    let start = w.app.state.clone();
    let mut after = |source, old: &Value, change: Value| {
        let mut new = old.clone();
        for (key, value) in change.as_object().unwrap() {
            new[key] = value.clone();
        }
        let mut s = (*start).clone();
        let c = &mut s.connections[0];
        let wire = c.wire.as_mut().unwrap();
        wire.mode = BridgeMode::Builtin(source);
        wire.hello.as_mut().unwrap().settings_schema = providers::schema(source).ok();
        let saved = wire.settings.as_mut().unwrap();
        saved.values = serde_json::from_value(old.clone()).unwrap();
        let mut put = json!({"base_revision":saved.revision,"values":new});
        if source.needs_token() {
            put["secrets"] = json!({(providers::token_field(source)):"fresh"});
        }
        let (bridge, revision) = (c.id, c.revision);
        w.app.state = Arc::new(s);
        let put = serde_json::from_value(put).unwrap();
        w.app.configure(bridge, revision, put);
        assert_eq!(w.app.state.connections[0].revision, revision + 1);
        w.status(id)
    };
    let sentry = json!({"base_url":"https://sentry.io","organization":"acme"});
    for (source, old, address) in [
        (
            Source::Jira,
            json!({"site":"https://acme.atlassian.net","email":"zed@example.com"}),
            json!({"site":"https://acme-sandbox.atlassian.net"}),
        ),
        (
            Source::GitLab,
            json!({"base_url":"https://git.example.com"}),
            json!({"base_url":"https://gitlab.com"}),
        ),
        (
            Source::Splunk,
            json!({"base_url":"https://splunk.example.com:8089","alert_owners":["zed"]}),
            json!({"base_url":"https://splunk.example.com:9089"}),
        ),
        (
            Source::Sentry,
            sentry.clone(),
            json!({"base_url":"https://errors.example.com"}),
        ),
        (Source::Sentry, sentry, json!({"organization":"acme-eu"})),
    ] {
        assert_eq!(after(source, &old, address), Status::Superseded);
        let other = json!({"interval_minutes":7,"request_budget_per_min":30});
        assert_eq!(after(source, &old, other), Status::Failed, "{source:?}");
    }
    // The address was left to its default, or there is none.
    let address = json!({"base_url":"https://sentry.io"});
    let kept = after(Source::Sentry, &json!({"organization":"acme"}), address);
    assert_eq!(kept, Status::Failed);
    let mentions = json!({"watch_mentions":true});
    let kept = after(Source::Slack, &mentions, json!({"watch_dms":true}));
    assert_eq!(kept, Status::Failed);
}

#[test]
fn a_send_that_was_on_its_way_while_the_address_changed_ends_there() {
    for reworded in REWORDED {
        // Nobody knew what became of it. It turns out to be missing.
        let mut w = World::new();
        w.service.unsure.store(true, Ordering::SeqCst);
        let id = w.draft();
        assert!(w.command(press(&w.app.state, id, "Approve")));
        assert_eq!(w.send(id), Status::Unknown);
        w.save(0, json!({"values":{"room":"ops"}}));
        assert_eq!(w.status(id), Status::Unknown, "you still have to look");
        assert!(w.command(press(&w.app.state, id, "Verified not sent")));
        w.insist(id, reworded);
        assert_eq!(w.tries().len(), 1);
        w.outdated(id, "Connection changed");

        // Approved a moment before the settings were saved.
        let mut w = World::new();
        let id = w.draft();
        assert!(w.command(press(&w.app.state, id, "Approve")));
        w.app.tick();
        assert_eq!(w.status(id), Status::Sending);
        w.save(0, json!({"values":{"room":"ops"}}));
        assert_eq!(w.send(id), Status::Failed);
        assert_eq!(proposals(&w.app.state).count(), 1, "it didn't go out");
        w.insist(id, reworded);
        assert!(w.tries().is_empty());
        w.outdated(id, "Connection changed");
    }
}

#[test]
fn a_failure_from_before_the_update_needs_the_same_bridge() {
    for (changed, reworded) in [(false, None), (true, REWORDED[0]), (true, REWORDED[1])] {
        let mut w = World::new();
        let id = w.refused();
        w.service.refuse.store(false, Ordering::SeqCst);
        let hello = json!(w.app.state.connections[0].wire.as_ref().unwrap().hello);
        // As the version before left it. It didn't note which settings changed.
        let mut s = (*w.app.state).clone();
        s.proposals[0].undelivered = false;
        let mut old = json!(s.connections[0]);
        old.as_object_mut().unwrap().remove("moved");
        s.connections[0] = serde_json::from_value(old).unwrap();
        s.connections[0].revision += u64::from(changed);
        s.recover();
        w.app.state = Arc::new(s);
        w.push("/v1/hello", hello);
        w.insist(id, reworded);
        if changed {
            assert_eq!(w.tries().len(), 1);
            w.outdated(id, "Connection changed");
        } else {
            assert_eq!(w.status(id), Status::Sent);
            assert_eq!(w.tries().len(), 2);
        }
    }
}

#[test]
fn evidence_from_another_address_supports_nothing() {
    for unsure in [false, true] {
        let mut w = World::new();
        let env = add_bridge(
            Arc::make_mut(&mut w.app.state),
            &mut w.app.protocol,
            w._dir.path(),
            "evidence",
        );
        let other = Sdk::new(Stand(Arc::default()), env).start();
        let other = w.rt.block_on(other).unwrap();
        pump(&mut w.app, &w.rx, |s| {
            s.connections[1].wire.as_ref().unwrap().settings.is_some()
        });
        w.service.unsure.store(unsure, Ordering::SeqCst);
        let (stream, target) = (w.app.state.streams[0].id, w.app.state.events[0].id);
        assert!(w.app.change(|s| {
            let bytes = serde_json::to_vec(&json!({"events":[sample()]})).unwrap();
            let push = ingest::decode("/v1/events", &bytes, 1234).unwrap();
            let id = s.connections[1].id;
            assert_eq!(ingest::apply(s, id, push).unwrap()["accepted"], 1);
            s.events[1].links.push(stream);
            let action = Action {
                kind: KIND.into(),
                event: target,
                depends_on: vec![s.events[1].id],
                body: r#"{"name":"release"}"#.into(),
                ..Default::default()
            };
            s.suggest_action(stream, action, false, false)
        }));
        let id = w.app.state.proposals[0].id;
        assert!(w.command(press(&w.app.state, id, "Approve")));
        assert!(matches!(w.send(id), Status::Failed | Status::Unknown));
        w.save(1, json!({"values":{"room":"ops"}}));
        if unsure {
            assert!(w.command(press(&w.app.state, id, "Verified not sent")));
        }
        w.insist(id, None);
        assert_eq!(w.tries().len(), 1);
        w.outdated(id, "Connection changed");
        w.rt.block_on(other.stop(Duration::from_millis(100)));
    }
}

#[test]
fn a_failed_text_you_reword_is_outdated_once_its_evidence_changed() {
    let mut w = World::new();
    let id = w.refused();
    w.service.refuse.store(false, Ordering::SeqCst);
    let mut edited = sample();
    edited["text"] = json!("Never mind, it works again");
    w.push("/v1/events", json!({"events":[edited]}));
    let revision = w.app.state.proposal(id).unwrap().revision;
    assert!(w.command(Command::Edit {
        id,
        revision,
        body: REWORDED[1].unwrap().into(),
    }));
    let event = w.app.state.events[0].id;
    w.outdated(id, &format!("Custom bridge updated event #{event}."));
    assert_eq!(w.rechecks(id), 1);
    w.insist(id, REWORDED[1]);
    assert_eq!(w.tries().len(), 1);
}

#[test]
fn a_text_never_goes_out_under_other_conditions_than_you_approved() {
    let (mut w, id, [(_, site), _]) = refused_by_jira();
    site.refuse.store(false, Ordering::SeqCst);
    let p = w.app.state.proposal(id).unwrap();
    let approved = &p.payload["wire"]["action"]["preconditions"];
    assert!(!approved.as_object().unwrap().is_empty());
    // An updated program no longer checks the ticket's status before it comments.
    let mut hello = json!(w.app.state.connections[0].wire.as_ref().unwrap().hello);
    for check in hello["preconditions"].as_array_mut().unwrap() {
        let kinds = check["for"].as_array_mut().unwrap();
        kinds.retain(|kind| kind != "ticket.comment");
    }
    w.push("/v1/hello", hello);
    assert!(w.command(press(&w.app.state, id, "Try again")));
    w.send(id);
    assert_eq!(site.comments(), [""; 0]);
    w.outdated(id, "The approved destination or evidence changed");
    assert_eq!(w.rechecks(id), 1);
}

#[test]
fn a_named_item_of_another_site_is_not_reached_either() {
    let (mut w, first, [_, (production, site)]) = refused_by_jira();
    let (stream, connection) = (w.app.state.streams[0].id, w.app.state.connections[0].id);
    let mut turn = None;
    w.app.change(|s| {
        let about = (connection, "jira:issue:PAY-7");
        turn = Some(looked(s, stream, about, stale::STATUS, "Open"));
        Ok(())
    });
    assert!(w.app.change(|s| s.suggest_action(
        stream,
        Action {
            kind: "ticket.comment".into(),
            body: "By its name".into(),
            aim: crate::domain::Aim {
                item: Some(crate::domain::Item {
                    connection,
                    id: "jira:issue:PAY-7".into(),
                    title: "PAY-7 · Refunds fail".into(),
                    url: "https://acme-sandbox.atlassian.net/browse/PAY-7".into(),
                }),
                turn,
                ..Default::default()
            },
            ..Default::default()
        },
        false,
        false,
    )));
    let id = w.app.state.proposals.last().unwrap().id;
    assert_ne!(id, first);
    assert!(w.command(press(&w.app.state, id, "Approve")));
    assert_eq!(w.send(id), Status::Failed);
    w.move_to(&production, json!({}));
    w.insist(id, None);
    assert_eq!(site.comments(), [""; 0], "went to a site you never saw");
    w.outdated(id, "Connection changed");
}
