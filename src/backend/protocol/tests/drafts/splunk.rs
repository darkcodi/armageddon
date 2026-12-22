use super::*;

/// The lines of one log, with when each was written.
struct Logs(Vec<(i64, Value)>);

impl Logs {
    fn line(&mut self, seconds: i64, text: &str) {
        let n = self.0.len();
        let row = json!({"_time": ago(seconds), "_raw": text, "_bkt": "app~8~4E1F", "_cd": format!("8:{n}"),
            "index": "app", "host": "gw-1", "source": "/var/log/gw.log", "sourcetype": "gw"});
        self.0.push((now() - seconds, row));
    }
}

impl Site for Logs {
    fn answer(&mut self, _: &str, path: &str, _: &str, body: &Value) -> Option<(u16, Value)> {
        if path == "/services/authentication/current-context" {
            let content = json!({"username": "svc-zed", "realname": "Zed"});
            let answer = json!({"entry": [{"name": "context", "content": content}]});
            return Some((200, answer));
        }
        let form: HashMap<_, _> = url::form_urlencoded::parse(body.as_str()?.as_bytes()).collect();
        let time = |key: &str| form.get(key)?.parse::<f64>().ok();
        let (from, to) = (time("earliest_time")?, time("latest_time")?);
        let rows: Vec<_> = self
            .0
            .iter()
            .rev()
            .filter(|(at, _)| from <= *at as f64 && (*at as f64) < to)
            .map(|(_, row)| row)
            .collect();
        Some((
            200,
            json!({"preview": false, "messages": [], "fields": [], "results": rows}),
        ))
    }
}

/// A watched query, and the line that it has found for the workstream.
fn gateway(rig: &mut Rig) -> (Id, Arc<Mutex<Logs>>, Id) {
    let logs = Arc::new(Mutex::new(Logs(vec![])));
    logs.lock().unwrap().line(150, "kvserver timeout");
    let url = serve(&rig.rt, &logs);
    let splunk = rig.add(
        Source::Splunk,
        splunk_bridge::SplunkBridge::new(),
        json!({"base_url": url, "queries": [{"name": "gateway", "query": "index=app"}], "interval_minutes": 60}),
        json!({"token": "test-token"}),
    );
    let line = rig.event("query.result", "kvserver timeout");
    rig.link(&[line]);
    (splunk, logs, line)
}

#[test]
fn a_new_log_line_does_not_outdate_a_draft_that_cites_an_earlier_one() {
    let (mut rig, lab, asked) = gitlab::asked();
    let (splunk, logs, line) = gateway(&mut rig);
    let comment = rig.lead("change.comment", "It timed out once", &[asked, line]);
    logs.lock().unwrap().line(20, "node proxy 502");
    rig.scan_of(splunk);
    rig.event("query.result", "node proxy");
    let later = rig.lead("change.comment", "Once at noon", &[asked, line]);
    for card in [comment, later] {
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    }
    assert_eq!(lab.lock().unwrap().writes.len(), 2);
    assert!(rig.reviews().is_empty());
}

/// Watched queries that all find the same three lines. The workstream has one of them.
fn watched(queries: &[&str]) -> (Rig, Arc<Mutex<gitlab::Lab>>, Id, [Id; 2]) {
    let (mut rig, lab, asked) = gitlab::asked();
    let mut logs = Logs(vec![]);
    for text in ["kvserver timeout", "kvserver timeout", "node proxy 502"] {
        logs.line(100, text);
    }
    let url = serve(&rig.rt, &Arc::new(Mutex::new(logs)));
    let query = |name| json!({"name": name, "query": format!("index=app {name}")});
    let queries: Vec<_> = queries.iter().map(query).collect();
    let splunk = rig.add(
        Source::Splunk,
        splunk_bridge::SplunkBridge::new(),
        json!({"base_url": url, "queries": queries, "interval_minutes": 60}),
        json!({"token": "test-token"}),
    );
    let line = rig.event("query.result", "kvserver timeout");
    rig.link(&[line]);
    (rig, lab, splunk, [asked, line])
}

/// The object of a line is the query or lookup that found it last. The line stays the same.
#[test]
fn a_line_that_two_queries_find_does_not_outdate_a_draft_that_cites_it() {
    let (mut rig, lab, splunk, [asked, line]) = watched(&["gateway", "errors"]);
    let comment = rig.lead("change.comment", "It timed out once", &[asked, line]);
    for _ in 0..2 {
        rig.scan_of(splunk);
        let note = &rig.card(comment).note;
        assert_eq!(rig.status(comment), Status::Pending, "{note}");
    }
    assert!(rig.reviews().is_empty());
    assert_eq!(rig.approve(comment), Status::Sent);
    assert_eq!(lab.lock().unwrap().writes.len(), 1);
}

/// A lookup finds a line that the query has, and a new one before the query does.
#[test]
fn a_search_that_finds_a_line_does_not_outdate_a_draft_that_cites_it() {
    let (mut rig, lab, asked) = gitlab::asked();
    let (splunk, logs, line) = gateway(&mut rig);
    rig.command(Command::Policy(splunk, "search".into(), Policy::Always));
    let mut cards = vec![rig.lead("change.comment", "It timed out once", &[asked, line])];
    let object = |rig: &Rig, id| rig.app.state.event(id).unwrap().data.target["object"].clone();
    let query = object(&rig, line);
    logs.lock().unwrap().line(20, "node proxy 502");
    let turn = rig.begin("Lead", line);
    let name = format!("bridge_read__*{splunk}__search");
    let args = json!({"params": {"event": line, "body": "index=app"}, "why": "More lines"});
    rig.call(&turn, vec![(name.leak(), args)]);
    let read = rig.app.state.proposals.last().unwrap().id;
    assert_eq!(rig.sent(read), Status::Sent, "{}", rig.card(read).note);
    let new = rig.event("query.result", "node proxy");
    rig.link(&[new]);
    assert_eq!(object(&rig, line), query);
    assert_ne!(object(&rig, new), query);
    // Citing them works, before and after the query finds both.
    for (text, line) in [("Once at noon", line), ("The proxy, too", new)] {
        cards.push(rig.lead("change.comment", text, &[asked, line]));
    }
    rig.scan_of(splunk);
    assert_eq!(object(&rig, new), query);
    for card in cards {
        let note = &rig.card(card).note;
        assert_eq!(rig.status(card), Status::Pending, "{note}");
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    }
    assert!(rig.reviews().is_empty());
    assert_eq!(lab.lock().unwrap().writes.len(), 3);
}

/// Repeated lines wait for a while before they start a turn. New commits take them along.
#[test]
fn a_turn_for_log_lines_and_new_commits_is_a_review_too() {
    let (mut rig, lab, _, [asked, line]) = watched(&["gateway"]);
    policy::permit(&mut rig, "change.comment", Policy::Always);
    lab.lock().unwrap().push(1, gitlab::NEXT);
    let first = rig.lead("change.comment", "It timed out once", &[asked, line]);
    assert_eq!(rig.sent(first), Status::Superseded);
    let turns = |rig: &Rig| rig.app.state.tasks.iter().filter(|t| t.log_wake).count();
    let before = turns(&rig);

    // Another line of the same query is no news about the merge request.
    let other = rig.event("query.result", "node proxy");
    rig.link(&[other]);
    assert_eq!(turns(&rig), before + 1);
    assert!(rig.app.state.tasks.last().unwrap().recheck.is_empty());

    let events = &rig.app.state.events;
    let same = |e: &&Event| e.source == Source::Splunk && ![line, other].contains(&e.id);
    let repeated = events.iter().find(same).unwrap().id;
    rig.link(&[repeated]);
    assert_eq!(turns(&rig), before + 1);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    assert_eq!(turns(&rig), before + 2);
    let wake = rig.app.state.tasks.last().unwrap();
    assert_eq!(wake.events, [repeated, commit]);
    assert_eq!(wake.recheck, [first]);
}
