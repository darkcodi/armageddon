use super::*;

/// One issue that keeps firing.
struct Watchtower {
    issue: Value,
    /// Newest first, as Sentry gives it.
    activity: Vec<Value>,
    writes: Vec<Value>,
    next: u64,
}

fn user(id: &str, name: &str) -> Value {
    json!({"id": id, "username": name, "name": name, "email": format!("{name}@example.com")})
}

impl Watchtower {
    fn new() -> Self {
        Self {
            issue: json!({
                "id": "4001", "shortId": "PAYMENTS-API-1A", "title": "TimeoutError: read timed out",
                "permalink": "https://acme.sentry.io/issues/4001/", "metadata": {}, "isBookmarked": false,
                "project": {"id": "101", "slug": "payments-api", "name": "payments-api"},
                "assignedTo": {"type": "user", "id": "42", "name": "zed"}, "culprit": "payments.client in send",
                "level": "error", "status": "unresolved", "substatus": "ongoing", "priority": "high",
                "count": "12", "userCount": 3, "isUnhandled": true, "firstSeen": ago(200), "lastSeen": ago(100)
            }),
            activity: vec![],
            writes: vec![],
            next: 9000,
        }
    }
    fn note(&mut self, by: Value, seconds: i64, text: &str) -> Value {
        self.next += 1;
        let row = json!({"id": self.next.to_string(), "type": "note", "user": by, "sentry_app": null,
            "data": {"text": text}, "dateCreated": ago(seconds)});
        self.activity.insert(0, row.clone());
        row
    }
}

impl Site for Watchtower {
    fn answer(
        &mut self,
        method: &str,
        path: &str,
        query: &str,
        body: &Value,
    ) -> Option<(u16, Value)> {
        let path = path.strip_prefix("/api/0/")?;
        let part = path.strip_prefix("organizations/acme/issues/4001/");
        if method != "GET" {
            self.writes.push(body.clone());
        }
        Some(match (method, part.unwrap_or(path)) {
            ("GET", "users/me/") => (200, user("42", "zed")),
            ("GET", "organizations/acme/") => {
                (200, json!({"id": "7", "slug": "acme", "name": "Acme"}))
            }
            ("GET", "projects/acme/payments-api/") => (
                200,
                json!({"id": "101", "slug": "payments-api", "name": "Payments API"}),
            ),
            ("GET", "organizations/acme/issues/") if query.contains("is%3Aresolved") => {
                (200, json!([]))
            }
            ("GET", "organizations/acme/issues/") => (200, json!([self.issue])),
            ("GET", "") => (200, self.issue.clone()),
            ("GET", "activities/") => (200, json!({"activity": self.activity})),
            ("POST", "comments/") => {
                let text = body["text"].as_str()?;
                (201, self.note(user("42", "zed"), 0, text))
            }
            ("PUT", "") => (200, body.clone()),
            _ => return None,
        })
    }
}

fn boot(tower: Watchtower) -> (Rig, Arc<Mutex<Watchtower>>) {
    let rt = runtime().unwrap();
    let tower = Arc::new(Mutex::new(tower));
    let url = serve(&rt, &tower);
    let rig = Rig::new(
        rt,
        Source::Sentry,
        sentry_bridge::SentryBridge::new(),
        json!({"base_url": url, "organization": "acme", "projects": ["payments-api"], "interval_minutes": 60}),
        json!({"token": "test-token"}),
    );
    (rig, tower)
}

#[test]
fn an_issue_that_fires_again_keeps_its_drafts() {
    let mut tower = Watchtower::new();
    tower.note(user("19", "dana"), 150, "Is this the new client?");
    let (mut rig, tower) = boot(tower);
    let fired = rig.event("alert.fired", "TimeoutError");
    let asked = rig.event("ticket.commented", "new client");
    rig.link(&[fired, asked]);
    let answer = rig.lead("ticket.comment", "Yes, since noon", &[asked, fired]);
    let assign = rig.lead("ticket.assign", "me", &[fired]);

    {
        // Sentry names an issue after its latest event.
        let mut tower = tower.lock().unwrap();
        tower.issue["title"] = json!("TimeoutError: connect timed out");
        tower.issue["count"] = json!("13");
        tower.issue["lastSeen"] = json!(ago(0));
        tower.note(user("19", "dana"), 50, "It happens again");
    }
    rig.scan();
    rig.event("alert.fired", "connect timed out");
    let mute = rig.lead("ticket.transition", "ignored", &[fired, asked]);
    for card in [answer, assign, mute] {
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
        rig.scan();
    }
    assert_eq!(tower.lock().unwrap().writes.len(), 3);
    assert!(rig.reviews().is_empty());
}

/// Dana resolves the issue after the agent has looked at it.
#[test]
fn an_issue_that_was_resolved_is_told_at_once() {
    for level in [Policy::Ask, Policy::Countdown(60), Policy::Always] {
        for (kind, body) in [
            ("ticket.transition", "ignored"),
            ("ticket.comment", "On it"),
        ] {
            let (mut rig, tower) = boot(Watchtower::new());
            policy::permit(&mut rig, kind, level);
            let fired = rig.event("alert.fired", "TimeoutError");
            rig.link(&[fired]);
            let turn = rig.begin("Lead", fired);
            let object = "bridge_read__*__object";
            let next = rig.ask(&turn, object, json!({"event": fired}));
            {
                let mut tower = tower.lock().unwrap();
                tower.issue["status"] = json!("resolved");
                tower.issue["lastSeen"] = json!(ago(0));
                let by = user("19", "dana");
                let row = json!({"id": "9100", "type": "set_resolved", "user": by,
                    "sentry_app": null, "data": {}, "dateCreated": ago(0)});
                tower.activity.insert(0, row);
            }
            rig.scan();
            rig.event("alert.resolved", "Resolved");
            let turn = rig.start(next);
            let draft = rig.action(kind, body, &[fired]);
            let before = rig.app.state.proposals.len();
            let said = rig.call(&turn, vec![draft.clone()]).remove(0);
            let why =
                "The status is now resolved. Look at its current version, then propose this again.";
            assert_eq!(
                rig.app.state.proposals.len(),
                before,
                "{kind} {level:?}: {said}"
            );
            assert!(said.contains(why), "{said}");
            let card = rig.propose(&turn, kind, body, &[fired]);
            assert_eq!(rig.status(card), Status::Pending);
            assert!(rig.card(card).target.ends_with("resolved"));
            assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
            assert_eq!(tower.lock().unwrap().writes.len(), 1);
        }
    }
}
