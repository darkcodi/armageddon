use super::*;

/// PAY-42, which can only move to In Review.
pub(super) struct Board {
    pub issue: Value,
    comments: Vec<Value>,
    history: Vec<Value>,
    pub writes: Vec<(String, Value)>,
    next: u64,
}

fn when(seconds: i64) -> String {
    ago(seconds).replace('Z', "+0000")
}
fn user(id: &str) -> Value {
    json!({"accountId": format!("557058:{id}"), "displayName": id, "accountType": "atlassian", "active": true})
}
fn doc(text: &str) -> Value {
    json!({"type": "doc", "version": 1, "content": [{"type": "paragraph", "content": [{"type": "text", "text": text}]}]})
}

impl Board {
    pub(super) fn new() -> Self {
        Self {
            issue: json!({"id": "10042", "key": "PAY-42", "fields": {
                "summary": "Refund rounding", "status": {"name": "In Progress"}, "priority": {"name": "High"},
                "issuetype": {"name": "Task"}, "assignee": user("zed"), "reporter": user("dana"),
                "creator": user("dana"), "project": {"key": "PAY", "name": "Payments"}, "labels": ["refunds"],
                "created": when(90000), "updated": when(200), "description": doc("Refunds round half up.")}}),
            comments: vec![],
            history: vec![],
            writes: vec![],
            next: 10300,
        }
    }
    fn id(&mut self) -> String {
        self.next += 1;
        self.issue["fields"]["updated"] = json!(when(0));
        self.next.to_string()
    }
    pub(super) fn comment(&mut self, by: &str, seconds: i64, body: Value) -> Value {
        let at = when(seconds);
        let row = json!({"id": self.id(), "author": user(by), "created": at, "updated": at, "body": body});
        self.comments.insert(0, row.clone());
        row
    }
    pub(super) fn change(&mut self, by: &str, field: &str, value: Value, text: &str) {
        self.issue["fields"][field] = value;
        let row = json!({"id": self.id(), "author": user(by), "created": when(1), "items": [
            {"field": field, "fieldtype": "jira", "fieldId": field, "from": "1", "fromString": "Before",
             "to": "2", "toString": text}]});
        self.history.push(row);
    }
    fn moved(&mut self, by: &str, status: &str) {
        self.change(by, "status", json!({"name": status}), status);
    }
}

impl Site for Board {
    fn answer(&mut self, method: &str, path: &str, _: &str, body: &Value) -> Option<(u16, Value)> {
        let path = path.strip_prefix("/rest/api/3/")?;
        let part = path.strip_prefix("issue/PAY-42").unwrap_or(path);
        if method != "GET" {
            self.writes.push((part.into(), body.clone()));
        }
        let page = |name: &str, rows: &[Value]| {
            let total = rows.len();
            (
                200,
                json!({"startAt": 0, "maxResults": 100, "total": total, "isLast": true, name: rows}),
            )
        };
        Some(match (method, part) {
            ("GET", "myself") => (200, user("zed")),
            (_, "search/jql") => (200, json!({"issues": [self.issue], "isLast": true})),
            ("GET", "") => (200, self.issue.clone()),
            ("GET", "/changelog") => page("values", &self.history),
            ("GET", "/comment") => page("comments", &self.comments),
            ("GET", "/transitions") => (
                200,
                json!({"transitions": [{"id": "21", "name": "Send to review",
                    "to": {"id": "1", "name": "In Review"}, "hasScreen": false, "fields": {}}]}),
            ),
            ("POST", "/comment") => (201, self.comment("zed", 0, body["body"].clone())),
            ("POST", "/transitions") => {
                self.moved("zed", "In Review");
                (204, Value::Null)
            }
            ("PUT", "/assignee") => (204, Value::Null),
            _ => return None,
        })
    }
}

pub(super) fn boot(board: Board) -> (Rig, Arc<Mutex<Board>>) {
    let rt = runtime().unwrap();
    let board = Arc::new(Mutex::new(board));
    let url = serve(&rt, &board);
    let rig = Rig::new(
        rt,
        Source::Jira,
        jira_bridge::JiraBridge::with_gateway(url.parse().unwrap()),
        json!({"site": url, "email": "zed@example.com", "projects": ["PAY"], "interval_minutes": 60}),
        json!({"api_token": "test-token"}),
    );
    (rig, board)
}

/// Dana asks a question on PAY-42, and the workstream has her comment.
pub(super) fn asked() -> (Rig, Arc<Mutex<Board>>, Id) {
    let mut board = Board::new();
    board.comment("dana", 200, doc("Is half to even right here?"));
    let (mut rig, board) = boot(board);
    let asked = rig.event("ticket.commented", "half to even");
    rig.link(&[asked]);
    (rig, board, asked)
}

#[test]
fn comments_and_changed_fields_do_not_outdate_a_draft() {
    let (mut rig, board, asked) = asked();
    let comment = rig.lead("ticket.comment", "Yes, finance confirmed it", &[asked]);
    let assign = rig.lead("ticket.assign", "me", &[asked]);
    {
        let mut board = board.lock().unwrap();
        board.comment("sam", 100, doc("Looks right to me too"));
        board.change("sam", "labels", json!(["refunds", "q3"]), "refunds q3");
        board.change("sam", "priority", json!({"name": "Low"}), "Low");
        board.change("sam", "summary", json!("Refund rounding, again"), "again");
    }
    rig.scan();
    rig.event("ticket.commented", "Looks right to me too");
    let later = rig.lead("ticket.transition", "In Review", &[asked]);
    assert_eq!(rig.approve(comment), Status::Sent);
    rig.scan();
    rig.event("ticket.commented", "finance confirmed");
    for card in [assign, later] {
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    }
    assert_eq!(board.lock().unwrap().writes.len(), 3);
    assert!(rig.reviews().is_empty());
}

/// Jira checks the status itself. The app only passes on what it says.
#[test]
fn a_draft_for_a_ticket_that_moved_is_outdated_when_jira_says_so() {
    for scanned in [false, true] {
        let (mut rig, board, asked) = asked();
        let comment = rig.lead("ticket.comment", "Yes, finance confirmed it", &[asked]);
        board.lock().unwrap().moved("sam", "Done");
        if scanned {
            rig.scan();
            rig.event("ticket.transitioned", "Done");
        }
        assert_eq!(rig.status(comment), Status::Pending);
        assert_eq!(rig.approve(comment), Status::Superseded);
        assert_eq!(rig.card(comment).note, "The status is now Done.");
        assert_eq!(rig.reviews(), [[comment]]);
        assert!(board.lock().unwrap().writes.is_empty());

        // The replacement is for the status that Jira gave, also before the next scan.
        let again = rig.review("ticket.comment", "Yes, and it is done", &[asked]);
        assert_eq!(rig.status(again), Status::Pending);
        assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
        assert!(rig.reviews().is_empty());
    }
}

/// What Jira said counts for the ticket, whichever of its comments the agent answers.
#[test]
fn a_replacement_is_for_the_status_that_jira_gave_with_several_comments() {
    for target in [0, 1] {
        let mut board = Board::new();
        board.comment("dana", 200, doc("Is half to even right here?"));
        board.comment("sam", 100, doc("And for partial refunds?"));
        let (mut rig, board) = boot(board);
        let comments = ["half to even", "partial refunds"];
        let comments = comments.map(|text| rig.event("ticket.commented", text));
        rig.link(&comments);
        let target = [comments[target]];
        let comment = rig.lead("ticket.comment", "Yes, finance confirmed it", &target);
        board.lock().unwrap().moved("sam", "Done");
        assert_eq!(rig.approve(comment), Status::Superseded);
        let again = rig.review("ticket.comment", "Yes, and it is done", &target);
        assert!(rig.card(again).target.ends_with("Done"));
        assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    }
}

#[test]
fn a_ticket_that_moves_during_a_turn_outdates_its_draft() {
    let (mut rig, board, asked) = asked();
    let turn = rig.begin("Lead", asked);
    board.lock().unwrap().moved("sam", "Done");
    rig.scan();
    // The agent answers without knowing it.
    let comment = rig.propose(&turn, "ticket.comment", "I will do it today", &[asked]);
    assert!(rig.card(comment).target.ends_with("In Progress"));
    assert_eq!(rig.approve(comment), Status::Superseded);
    assert_eq!(rig.card(comment).note, "The status is now Done.");
    let again = rig.review("ticket.comment", "It is done", &[asked]);
    assert!(rig.card(again).target.ends_with("Done"));
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
}

#[test]
fn a_draft_after_a_lookup_is_for_the_status_that_it_found() {
    let (mut rig, board, asked) = asked();
    let id = rig.app.state.connections[0].id;
    rig.command(Command::Policy(id, "object".into(), Policy::Always));
    board.lock().unwrap().moved("sam", "Done");
    let comment = rig.look_up("object", "Lead", asked, "ticket.comment", "It is done");
    assert!(rig.card(comment).target.ends_with("Done"));
    assert_eq!(
        rig.approve(comment),
        Status::Sent,
        "{}",
        rig.card(comment).note
    );
}

/// A comment on a merge request that cites the ticket. Jira is asked before GitLab gets it.
#[test]
fn a_cited_ticket_that_moved_outdates_the_draft() {
    for scanned in [false, true] {
        let (mut rig, board, ticket) = asked();
        let lab = Arc::new(Mutex::new(gitlab::Lab::new()));
        lab.lock()
            .unwrap()
            .note(gitlab::DANA, 200, "Does this need a ticket?");
        let url = serve(&rig.rt, &lab);
        rig.add(
            Source::GitLab,
            gitlab_bridge::GitLabBridge::default(),
            json!({"base_url": url, "projects": ["pay/api"], "interval_minutes": 60}),
            json!({"token": "test-token"}),
        );
        let asked = rig.event("change.commented", "need a ticket");
        rig.link(&[asked]);
        let comment = rig.lead(
            "change.comment",
            "PAY-42, still in progress",
            &[asked, ticket],
        );
        // Another comment there is no reason to stop it, but another status is.
        board
            .lock()
            .unwrap()
            .comment("sam", 100, doc("Looks right to me too"));
        board.lock().unwrap().moved("sam", "Done");
        if scanned {
            rig.scan();
            rig.event("ticket.transitioned", "Done");
        }
        assert_eq!(rig.status(comment), Status::Pending);
        assert_eq!(rig.approve(comment), Status::Superseded);
        assert_eq!(rig.card(comment).note, "A ticket it cites is now Done.");
        assert_eq!(rig.reviews(), [[comment]]);
        assert!(lab.lock().unwrap().writes.is_empty());
        // The replacement is for the status that Jira gave, also before the next scan.
        let again = rig.review("change.comment", "PAY-42, which is done", &[asked, ticket]);
        assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
        assert_eq!(lab.lock().unwrap().writes.len(), 1);
    }
}

#[test]
fn a_refusal_says_which_statuses_a_ticket_can_move_to() {
    let (mut rig, board, asked) = asked();
    let released = rig.lead("ticket.transition", "Released", &[asked]);
    assert_eq!(rig.approve(released), Status::Failed);
    let note = &rig.card(released).note;
    assert!(note.contains("It can move to: In Review"), "{note}");
    assert!(board.lock().unwrap().writes.is_empty());
    assert!(rig.reviews().is_empty());
}
