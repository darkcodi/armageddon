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

#[test]
fn a_new_log_line_does_not_outdate_a_draft_that_cites_an_earlier_one() {
    let (mut rig, lab, asked) = gitlab::asked();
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
