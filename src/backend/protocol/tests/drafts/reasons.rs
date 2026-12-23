//! A bridge that isn't built with the SDK, so it can give every answer that the protocol allows.
use super::*;

pub(super) struct Desk {
    /// The next answers to `/v1/actions`, `/v1/check` and `/v1/requests`.
    pub action: (u16, Value),
    check: (u16, Value),
    request: (u16, Value),
    /// What it was asked, in order.
    pub seen: Vec<(String, Value)>,
    pub hello: Value,
}
impl Site for Desk {
    fn answer(&mut self, _: &str, path: &str, _: &str, body: &Value) -> Option<(u16, Value)> {
        self.seen.push((path.into(), body.clone()));
        Some(match path {
            "/v1/actions" => self.action.clone(),
            "/v1/check" => self.check.clone(),
            "/v1/requests" => self.request.clone(),
            _ => return None,
        })
    }
}
pub(super) fn refusal(code: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message}})
}

/// A bridge with one kind of action and its conditions. The workstream has all of the events.
pub(super) fn desk(
    source: Source,
    action: &str,
    checks: &[&str],
    mut events: Vec<Value>,
) -> (Rig, Arc<Mutex<Desk>>) {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, rx, _) = engine(tmp.path());
    let state = Arc::make_mut(&mut app.state);
    state.settings.concurrency = 0;
    state.connections[0].wire.as_mut().unwrap().mode = BridgeMode::Builtin(source);
    let rt = runtime().unwrap();
    let desk = Arc::new(Mutex::new(Desk {
        action: (202, json!({"status": "accepted"})),
        check: (200, json!({"status": "ok"})),
        request: (202, json!({"status": "accepted"})),
        seen: vec![],
        hello: Value::Null,
    }));
    let url = serve(&rt, &desk);
    let mut rig = Rig {
        stream: app.state.streams[0].id,
        app,
        rx,
        bridges: vec![],
        rt,
        tmp,
    };
    let checks: Vec<_> = checks
        .iter()
        .map(|name| {
            // The Slack bridge only offers this one.
            let offered = *name == "slack.thread_quiet_since";
            let kinds = if offered { vec![] } else { vec![action] };
            json!({"name": name, "for": kinds, "about": "It holds", "default": !offered})
        })
        .collect();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].clone()).collect();
    let hello = json!({
        "protocol": "1.0", "bridge": {"name": "Desk", "version": "1"}, "base_url": url,
        "system": source.name().to_ascii_lowercase(), "account": {"id": "zed"}, "state": "ok",
        "scopes": [{"id": "all", "kind": "project", "label": "All"}], "event_kinds": [kinds[0]],
        "action_kinds": [{"kind": action, "label": "Act"}, {"kind": "test.echo", "label": "Test"}],
        "request_kinds": [{"kind": "object"}, {"kind": "test.ping"}], "preconditions": checks,
    });
    desk.lock().unwrap().hello = hello.clone();
    push(&mut rig, "/v1/hello", hello);
    for event in &mut events {
        event["scope"] = json!("all");
    }
    push(&mut rig, "/v1/events", json!({"events": events}));
    let ids: Vec<_> = rig.app.state.events.iter().map(|e| e.id).collect();
    rig.link(&ids);
    (rig, desk)
}

/// A comment on each of two tickets.
pub(super) fn boot() -> (Rig, Arc<Mutex<Desk>>, [Id; 2]) {
    let events = [42, 43].map(|n| {
        json!({"id": format!("jira:comment:{n}"), "kind": "ticket.commented",
            "subject": format!("jira:issue:PAY-{n}"), "occurred_at": ago(60),
            "text": format!("Can you check {n}?"), "fields": {"status": "In Progress"}})
    });
    let checks = ["jira.exists", "jira.ticket_status"];
    let (rig, desk) = desk(Source::Jira, "ticket.comment", &checks, events.into());
    let ids = [42, 43].map(|n| rig.event("ticket.commented", &format!("check {n}")));
    (rig, desk, ids)
}

pub(super) fn push(rig: &mut Rig, path: &str, body: Value) {
    let id = rig.app.state.connections[0].id;
    let push = ingest::decode(path, body.to_string().as_bytes(), 1).unwrap();
    let mut answer = json!(null);
    assert!(rig.app.change(|s| {
        answer = ingest::apply(s, id, push).unwrap();
        Ok(())
    }));
    assert!(
        answer["rejected"].as_array().is_none_or(Vec::is_empty),
        "{answer}"
    );
}

#[test]
fn a_refused_action_shows_the_bridges_reason() {
    let (mut rig, desk, [ticket, _]) = boot();
    let mut invalid = refusal("invalid_payload", "The payload is not valid");
    invalid["error"]["problems"] =
        json!([{"path": "payload.text", "message": "At most 100 characters"}]);
    for (code, body, note) in [
        (
            422,
            invalid,
            "The payload is not valid · At most 100 characters",
        ),
        (
            422,
            refusal("invalid_field", "The ticket is locked"),
            "The ticket is locked",
        ),
        (
            409,
            refusal("conflict", "This key was used before"),
            "This key was used before",
        ),
        (
            400,
            refusal("invalid_json", "The body is not JSON"),
            "The body is not JSON",
        ),
        (
            401,
            refusal("unauthorized", "Another token is needed"),
            "Another token is needed",
        ),
        (
            404,
            refusal("not_found", "There is no such ticket"),
            "There is no such ticket",
        ),
        (
            422,
            refusal("invalid_field", " \n "),
            "Bridge failed or refused this action",
        ),
        (
            422,
            json!("<html>No JSON</html>"),
            "Bridge rejected the action or its preconditions",
        ),
    ] {
        desk.lock().unwrap().action = (code, body);
        let card = rig.lead("ticket.comment", "Checked", &[ticket]);
        assert_eq!(
            rig.approve(card),
            Status::Failed,
            "{code}: {}",
            rig.card(card).note
        );
        assert_eq!(rig.card(card).note, note, "{code}");
    }
    // It may have been done after all of these.
    for code in [408, 429, 500, 503, 302] {
        desk.lock().unwrap().action = (code, refusal("unavailable", "Try later"));
        let card = rig.lead("ticket.comment", &format!("Checked {code}"), &[ticket]);
        assert_eq!(rig.approve(card), Status::Unknown, "{code}");
        assert_eq!(
            rig.card(card).note,
            "Unknown: checking the original action key"
        );
        rig.decide(card, false);
    }
    assert!(rig.reviews().is_empty());
}

#[test]
fn a_failed_action_shows_the_bridges_reason() {
    let (mut rig, _desk, [ticket, _]) = boot();
    for (status, error, end, note) in [
        (
            "failed",
            json!({"code": "upstream_error", "message": "Jira answered 500"}),
            Status::Failed,
            "Jira answered 500",
        ),
        (
            "rejected",
            json!({"code": "invalid_payload", "message": "It can move to: Done"}),
            Status::Failed,
            "It can move to: Done",
        ),
        (
            "failed",
            json!({"code": "upstream_error", "message": ""}),
            Status::Failed,
            "Bridge failed or refused this action",
        ),
        (
            "unknown",
            json!({"code": "upstream_error", "message": "The connection broke"}),
            Status::Unknown,
            "Unknown: verify the destination before retrying",
        ),
    ] {
        let card = rig.lead("ticket.comment", "Checked", &[ticket]);
        rig.decide(card, true);
        rig.app.tick();
        rig.wait(|s| s.proposal(card).unwrap().payload["wire"].is_object());
        let key = rig.card(card).payload["wire"]["key"].clone();
        let outcome = json!({"type": "action", "idempotency_key": key, "status": status, "at": ago(0), "error": error});
        push(&mut rig, "/v1/outcomes", json!({"outcomes": [outcome]}));
        assert_eq!(rig.status(card), end);
        assert_eq!(rig.card(card).note, note);
    }
    assert!(rig.reviews().is_empty());
}

#[test]
fn a_reason_is_short_plain_and_cannot_pass_for_our_own_words() {
    let (mut rig, desk, [ticket, _]) = boot();
    let mut note = |message: &str| {
        desk.lock().unwrap().action = (422, refusal("invalid_field", message));
        let card = rig.lead("ticket.comment", "Checked", &[ticket]);
        assert_eq!(rig.approve(card), Status::Failed, "{message}");
        rig.card(card).note.clone()
    };
    let long = note(&"No room. ".repeat(400));
    assert!(long.starts_with("No room. No room.") && long.chars().count() <= 500);
    assert_eq!(
        note("One\r\n\ttwo\u{1b}[31m\u{202e}\u{0} three"),
        "One two[31m three"
    );
    let token = note(&format!("Bearer armb_{} was refused", "x".repeat(43)));
    assert_eq!(token, "Bearer armb_[redacted] was refused");
    // These two would decide what becomes of the card.
    for ours in [
        "Unknown: it may have worked",
        "Outdated · Write another one",
    ] {
        assert!(note(ours).ends_with(ours));
    }
}

#[test]
fn a_condition_that_no_longer_holds_outdates_the_card() {
    let (mut rig, desk, [ticket, other]) = boot();
    let mut error = refusal("precondition_failed", "jira.ticket_status: found Done");
    error["error"]["field"] = json!("preconditions.jira.ticket_status");
    error["error"]["found"] = json!("Done");
    desk.lock().unwrap().action = (422, error);
    let first = rig.lead("ticket.comment", "On it", &[ticket]);
    assert_eq!(rig.approve(first), Status::Superseded);
    assert_eq!(rig.card(first).note, "The status is now Done.");
    assert_eq!(rig.reviews(), [[first]]);

    // Its replacement is for the status that the bridge found.
    let posts = |desk: &Arc<Mutex<Desk>>| {
        let seen = &desk.lock().unwrap().seen;
        let actions = seen.iter().filter(|(path, _)| path == "/v1/actions");
        actions.map(|(_, body)| body.clone()).collect::<Vec<_>>()
    };
    let second = rig.review("ticket.comment", "It is done", &[ticket]);
    assert_eq!(rig.approve(second), Status::Superseded);
    assert_eq!(rig.reviews(), [[second]]);
    let status = |post: &Value| post["preconditions"]["jira.ticket_status"]["status"].clone();

    // Another event says otherwise in between, but the ticket is still done.
    let back = json!({"id": "jira:comment:44", "kind": "ticket.commented", "scope": "all",
        "subject": "jira:issue:PAY-42", "occurred_at": ago(10), "text": "Not yet",
        "fields": {"status": "In Review"}});
    push(&mut rig, "/v1/events", json!({"events": [back]}));
    let turn = rig.begin("Lead", ticket);
    let look = rig.action("ticket.comment", "I will look", &[ticket]);
    let said = rig.refused(&turn, look);
    assert!(said.contains("The status is now In Review."), "{said}");
    let third = rig.propose(&turn, "ticket.comment", "I will look", &[ticket]);
    assert_eq!(rig.approve(third), Status::Superseded);
    let fourth = rig.review("ticket.comment", "It is done after all", &[ticket]);
    assert_eq!(rig.approve(fourth), Status::Superseded);
    let statuses: Vec<_> = posts(&desk).iter().map(status).collect();
    assert_eq!(statuses, ["In Progress", "Done", "In Review", "Done"]);

    // What the bridge found is about that ticket only.
    desk.lock().unwrap().action = (202, json!({"status": "accepted"}));
    let elsewhere = rig.lead("ticket.comment", "Checked", &[other]);
    rig.decide(elsewhere, true);
    rig.app.tick();
    rig.wait(|_| posts(&desk).len() == 5);
    assert_eq!(status(&posts(&desk)[4]), "In Progress");
    assert_eq!(rig.status(elsewhere), Status::Sending);
}

#[test]
fn a_cited_item_that_cannot_be_checked_says_why() {
    let (mut rig, desk, [ticket, other]) = boot();
    let failed = |name: &str, found: &str| json!({"status": "failed", "precondition": name, "found": found, "message": "It is gone"});
    let unsupported = json!({"status": "unsupported", "precondition": "jira.exists", "message": "Not checked here"});
    for (code, body, note) in [
        (
            200,
            failed("jira.exists", "absent"),
            "Something it cites no longer exists.",
        ),
        (
            200,
            failed("jira.ticket_status", " Done\n"),
            "A ticket it cites is now Done.",
        ),
        (
            200,
            failed("x.quota", "3"),
            "Supporting evidence could not be verified · It is gone",
        ),
        (
            200,
            unsupported,
            "Supporting evidence could not be verified · Not checked here",
        ),
        (
            422,
            refusal("invalid_field", "No such ticket"),
            "Supporting evidence could not be verified · No such ticket",
        ),
        (
            500,
            json!(null),
            "Supporting evidence could not be verified",
        ),
    ] {
        desk.lock().unwrap().check = (code, body);
        // Each one is outdated, and the Lead is asked to look at it again.
        let events = [ticket, other];
        let card = if rig.reviews().is_empty() {
            rig.lead("ticket.comment", "Checked", &events)
        } else {
            rig.review("ticket.comment", "Checked", &events)
        };
        assert_eq!(
            rig.approve(card),
            Status::Superseded,
            "{}",
            rig.card(card).note
        );
        assert_eq!(rig.card(card).note, note);
    }
    // Each time it is asked about the cited ticket only, as the draft knew it.
    let seen = &desk.lock().unwrap().seen;
    let statuses = seen.iter().map(|(path, asked)| {
        assert_eq!(path, "/v1/check");
        let asked = &asked["preconditions"];
        assert_eq!(asked["jira.exists"]["ticket"], "jira:issue:PAY-43");
        asked["jira.ticket_status"]["status"].clone()
    });
    let mut statuses: Vec<_> = statuses.collect();
    statuses.dedup();
    assert_eq!(statuses, ["In Progress", "Done"]);
}

#[test]
fn a_failed_lookup_tells_the_person_and_the_agent_why() {
    let (mut rig, desk, [ticket, _]) = boot();
    let id = rig.app.state.connections[0].id;
    rig.command(Command::Policy(id, "object".into(), Policy::Always));
    for role in ["Lead", "Subagent"] {
        for (code, body, reason) in [
            (
                422,
                refusal("invalid_params", "PAY-42 is hidden from you"),
                "PAY-42 is hidden from you",
            ),
            (404, json!(null), "Bridge request failed"),
        ] {
            desk.lock().unwrap().request = (code, body);
            let turn = rig.begin(role, ticket);
            let args = json!({"params": {"event": ticket, "body": ""}, "why": "To see it"});
            rig.call(&turn, vec![("bridge_read__*__object", args)]);
            let card = rig.app.state.proposals.last().unwrap().id;
            assert_eq!(rig.sent(card), Status::Failed);
            assert_eq!(rig.card(card).note, reason);
            told(&rig, role, reason);
        }
        // The bridge took it, and says later that it failed.
        desk.lock().unwrap().request = (202, json!({"status": "accepted"}));
        let turn = rig.begin(role, ticket);
        let args = json!({"params": {"event": ticket, "body": ""}, "why": "To see it"});
        rig.call(&turn, vec![("bridge_read__*__object", args)]);
        rig.app.tick();
        let card = rig.app.state.proposals.last().unwrap();
        let (card, key) = (card.id, card.payload["wire"]["key"].clone());
        let outcome = json!({"type": "request", "request_id": key, "status": "failed", "at": ago(0),
            "error": {"code": "upstream_error", "message": "Jira answered 403"}});
        push(&mut rig, "/v1/outcomes", json!({"outcomes": [outcome]}));
        assert_eq!(rig.status(card), Status::Failed);
        assert_eq!(rig.card(card).note, "Jira answered 403");
        told(&rig, role, "Jira answered 403");
    }
}
/// The agent goes on with a turn that has the answer.
fn told(rig: &Rig, role: &str, reason: &str) {
    let mut tasks = rig.app.state.tasks.iter();
    let next = tasks.rfind(|t| t.status == "Queued" && t.role == role);
    let next = next.expect("It isn't told");
    let answer = rig.app.state.input(next).answers.pop().unwrap();
    assert_eq!(answer.text, format!("Read failed · {reason}"));
}

#[test]
fn the_lead_learns_why_its_action_was_not_done() {
    let (mut rig, desk, [ticket, _]) = boot();
    desk.lock().unwrap().action = (422, refusal("invalid_field", "The ticket is locked"));
    let card = rig.lead("ticket.comment", "Checked", &[ticket]);
    let quiet = rig.app.state.tasks.len();
    assert_eq!(rig.approve(card), Status::Failed);
    // Approving an action that fails wakes Lead once dispatch finishes.
    assert_eq!(rig.app.state.tasks.len(), quiet + 1);
    let wake = rig.app.state.tasks.last().unwrap();
    assert_eq!(wake.role, "Lead");
    assert!(wake.prompt.contains("failed"), "{}", wake.prompt);
    let row = |rig: &mut Rig| {
        let turn = rig.begin("Lead", ticket);
        let context = crate::runtime::context(&turn.input, None, None).unwrap();
        let context: Value = serde_json::from_slice(&context).unwrap();
        let rows = context["proposals"].as_array().unwrap();
        rows.iter().find(|p| p["id"] == card).cloned()
    };
    let failed = row(&mut rig).expect("The Lead isn't told");
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["reason"], "The ticket is locked");
    // It has seen it by the time it drafts another one.
    rig.lead("ticket.comment", "Checked again", &[ticket]);
    assert_eq!(row(&mut rig), None);
}
