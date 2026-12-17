//! M5's scripted day. Two bridges report the same event and person ids.
//! Focus changes the summary and what reaches the app, never the decisions.

use std::sync::Arc;
use std::time::Duration;

use armageddon_bridge::Pacer;
use armageddon_bridge::sdk::{Clock, Env, Log, Running, Sdk, Token};
use armageddon_core::clock::Clock as _;
use armageddon_mock::{Mock, Scenario, executions};
use armageddond::timer::{ManualTimer, Timer as _};
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};

use crate::harness::{Api, DEADLINE, E2e, history_played, register_url};
use crate::m4::{get, propose};

const MORNING: &str = r#"
now = "2026-12-15T08:59:00Z"
history = "1h"
[bridge]
name = "Office"
version = "1.0.0"
system = "slack"
account = { id = "U0ME", name = "me" }
event_kinds = ["message.dm", "message.mention", "alert.fired"]
[settings]
schema = { type = "object" }
[[action]]
kind = "test.echo"
label = "Echo"
[[scope]]
id = "day"
label = "Office"
kind = "day"
every = "1h"
history = [{ until = "08:59" }]
[people]
dana = { id = "U0DANA", name = "dana" }
sam = { id = "U0SAM", name = "sam" }

[[event]]
id = "slack:msg:D1:1.0"
kind = "message.dm"
in = ["day"]
at = "08:10"
by = "dana"
text = "Are we ready?"

[[event]]
id = "slack:msg:D2:2.0"
kind = "message.dm"
in = ["day"]
at = "08:11"
by = "sam"
text = "Lunch?"

[[event]]
id = "slack:msg:C1:3.0"
kind = "message.mention"
in = ["day"]
at = "08:12"
by = "dana"
text = "When is standup?"

[[event]]
id = "monitor:alert:1"
kind = "alert.fired"
in = ["day"]
at = "08:13"
title = "High latency"
fields = { severity = "high" }

[[event]]
id = "monitor:alert:2"
kind = "alert.fired"
in = ["day"]
at = "08:14"
title = "Service down"
fields = { severity = "critical" }

[[event]]
id = "monitor:alert:3"
kind = "alert.fired"
in = ["day"]
at = "08:15"
title = "Traffic up"
fields = { severity = "medium" }
"#;

fn local(hour: i8, minute: i8) -> Timestamp {
    TimeZone::system()
        .to_ambiguous_timestamp(jiff::civil::date(2026, 12, 15).at(hour, minute, 0, 0))
        .earlier()
        .unwrap()
}

#[derive(Clone)]
struct Shared(Arc<ManualTimer>);

impl Pacer for Shared {
    fn elapsed(&self) -> Duration {
        Duration::try_from(self.0.now().duration_since(local(8, 59))).unwrap()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.0.sleep(duration)
    }
}

impl Clock for Shared {
    fn now(&self) -> armageddon_proto::Timestamp {
        self.0.now().into()
    }
}

async fn office(e2e: &E2e, api: &mut Api, timer: &Arc<ManualTimer>, id: &str) -> Running {
    let (port, token) = register_url(api, id).await;
    let env = Env {
        daemon: e2e.base().as_str().try_into().unwrap(),
        bridge_id: id.try_into().unwrap(),
        token: Token::new(&token).unwrap(),
        state_dir: e2e.path(&format!("url-bridges/{id}")),
        port,
    };
    std::fs::create_dir_all(&env.state_dir).unwrap();
    let bridge = Sdk::new(Mock::new(Scenario::parse(MORNING).unwrap()), env)
        .clock(Shared(timer.clone()))
        .log(Log::to(|_, _| {}))
        .start()
        .await
        .unwrap();
    e2e.until("coverage", "the morning scan", async |api| {
        history_played(api, id).await.then_some(())
    })
    .await;
    bridge
}

async fn policy(app: &mut Api) {
    let mut settings = app.ok("attention.get", json!({})).await;
    // Compress the working day so both quiet boundaries fit between scans.
    settings["working_hours"] = json!({"days":["tuesday"],"from":"09:00","to":"09:04"});
    settings["outside_hours"] = json!("collect_quietly");
    settings["focus"] = json!({
        "minutes":2, "promises_due":false,
        "alerts":{"on":true,"severities":["critical","high"]},
        "people":{"on":true,"people":[{"bridge":"work","actor":{"id":"U0DANA","name":"dana"}}]}
    });
    settings["notifications"]["decisions"] = json!("banner_and_sound");
    let saved = app.ok("attention.set", json!({"attention":settings})).await;
    settings["revision"] = json!(1);
    assert_eq!(saved, settings);
    assert_eq!(app.ok("attention.get", json!({})).await, saved);
}

struct Topic {
    api: Api,
    name: &'static str,
    seq: u64,
}

impl Topic {
    async fn open(e2e: &E2e, name: &'static str) -> (Self, Value) {
        let mut api = e2e.api().await;
        let mut sub = api.ok("subscribe", json!({"topic":name})).await;
        assert_eq!(sub["topic"], name);
        let seq = sub["seq"].as_u64().unwrap();
        (Self { api, name, seq }, sub["snapshot"].take())
    }

    async fn next(&mut self) -> Value {
        let mut push = self.api.push(DEADLINE).await.expect("missing topic push");
        self.seq += 1;
        assert_eq!(push["topic"], self.name, "{push}");
        assert_eq!(push["seq"], self.seq, "{push}");
        push["data"].take()
    }
}

struct Day<'a> {
    e2e: &'a E2e,
    app: Api,
    timer: Arc<ManualTimer>,
    inbox: Topic,
    notices: Topic,
    rows: Vec<Value>,
    focus: Option<Value>,
}

impl Day<'_> {
    /// Read the summary on the existing socket first. In particular, no
    /// attention.get or fresh subscription can expire Focus for the timer.
    async fn summary(&mut self) {
        let push = self.inbox.next().await;
        assert_eq!(push["change"], "summary", "{push}");
        let summary = &push["summary"];
        assert_eq!(summary["needs_you"], self.rows.len());
        assert_eq!(summary.get("focus"), self.focus.as_ref());

        let (inbox, mut snapshot) = Topic::open(self.e2e, "inbox").await;
        assert_eq!(inbox.seq, self.inbox.seq);
        let rows = snapshot.as_object_mut().unwrap().remove("rows").unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), self.rows.len());
        for row in &self.rows {
            assert!(rows.contains(row), "lost {row}");
        }
        assert_eq!(&snapshot, summary);
    }

    /// The publisher finishes each batch before serving another subscribe.
    /// Check silence by sequence, without waiting for a timeout.
    async fn check_notices(&self, expected: u64) -> Topic {
        let (fresh, snapshot) = Topic::open(self.e2e, "notifications").await;
        assert_eq!(snapshot, json!([]));
        assert_eq!(
            fresh.seq,
            self.notices.seq + expected,
            "unexpected notice count"
        );
        fresh
    }

    async fn add(&mut self, bridge: &str, event: &str, reason: Value, notify: bool) -> Value {
        let key = format!("decision-{}", self.rows.len());
        let id = propose(&mut self.app, json!({
            "key":key, "workstream":{"target":"none"}, "bridge":bridge,
            "kind":"test.echo", "payload":{"text":key},
            "packet":{"why_now":"test","provenance":{"by":"dev"},"prepared_at":self.timer.now().to_string()},
            "context":{"events":[event]}
        })).await;
        let change = self.inbox.next().await;
        assert_eq!(change["change"], "row", "{change}");
        let row = &change["row"];
        assert_eq!(row["id"], id);
        assert_eq!(row["state"]["state"], "pending");
        assert_eq!(row["needs_you"], true);
        assert_eq!(row["breaks_through"], reason, "{bridge} {event}");
        let card = get(&mut self.app, &id).await;
        assert_eq!(&card["brief"], row);
        let source = &card["action"]["context"]["events"][0];
        assert_eq!(source["bridge"], bridge);
        assert_eq!(source["event"]["id"], event);
        if let Some(focus) = &mut self.focus
            && reason.is_null()
        {
            focus["held"] = json!(focus["held"].as_u64().unwrap() + 1);
        }
        self.rows.push(row.clone());
        self.summary().await;
        self.check_notices(u64::from(notify)).await;
        if notify {
            let notice = self.notices.next().await;
            assert_eq!(notice["what"], "arrived");
            assert_eq!(notice["show"], "banner_and_sound");
            assert_eq!(&notice["proposal"], row);
        }
        source["event"].clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_selected_dms_and_severe_alerts_reach_you_during_focus() {
    let timer = Arc::new(ManualTimer::new(local(8, 59)));
    let mut e2e = E2e::start_dev(timer.clone()).await;
    let mut app = e2e.api().await;
    let work = office(&e2e, &mut app, &timer, "work").await;
    let other = office(&e2e, &mut app, &timer, "other").await;
    policy(&mut app).await;
    let (inbox, empty) = Topic::open(&e2e, "inbox").await;
    assert_eq!(empty["needs_you"], 0);
    let (notices, snapshot) = Topic::open(&e2e, "notifications").await;
    assert_eq!(snapshot, json!([]));
    let mut day = Day {
        e2e: &e2e,
        app,
        timer: timer.clone(),
        inbox,
        notices,
        rows: vec![],
        focus: None,
    };
    let sam = "slack:msg:D2:2.0";
    let dana = "slack:msg:D1:1.0";
    let dm = json!({"rule":"direct_message","from":{"id":"U0DANA","name":"dana"}});
    day.add("work", sam, Value::Null, false).await;
    timer.set(local(9, 0));
    day.add("work", sam, Value::Null, true).await;

    let focus =
        json!({"started_at":local(9,0).to_string(),"until":local(9,2).to_string(),"held":2});
    assert_eq!(day.app.ok("focus.start", json!({})).await, focus);
    day.focus = Some(focus);
    day.summary().await;
    day.check_notices(0).await;
    let selected = day.add("work", dana, dm.clone(), true).await;
    let elsewhere = day.add("other", dana, Value::Null, false).await;
    assert_eq!(elsewhere["kind"], "message.dm");
    assert_eq!(elsewhere["actor"], selected["actor"]);
    let mention = day
        .add("work", "slack:msg:C1:3.0", Value::Null, false)
        .await;
    assert_eq!(mention["kind"], "message.mention");
    assert_eq!(mention["actor"], selected["actor"]);
    day.add("work", sam, Value::Null, false).await;
    day.add(
        "work",
        "monitor:alert:1",
        json!({"rule":"alert","severity":"high"}),
        true,
    )
    .await;
    day.add(
        "work",
        "monitor:alert:2",
        json!({"rule":"alert","severity":"critical"}),
        true,
    )
    .await;
    timer.advance(Duration::from_secs(119));
    let medium = day.add("work", "monitor:alert:3", Value::Null, false).await;
    assert_eq!(medium["fields"]["severity"], "medium");

    timer.advance(Duration::from_secs(1));
    day.focus = None;
    day.summary().await;
    // On reconnect the first push must be the new decision, never a held one.
    day.notices = day.check_notices(0).await;
    day.add("work", sam, Value::Null, true).await;
    timer.set(local(9, 4));
    day.add("work", sam, Value::Null, false).await;
    day.add("work", dana, dm, true).await;

    drop(day);
    for (id, bridge) in [("work", work), ("other", other)] {
        bridge.stop(Duration::from_secs(5)).await;
        assert!(
            executions(&e2e.path(&format!("url-bridges/{id}")))
                .unwrap()
                .is_empty()
        );
    }
    e2e.stop().await;
}
