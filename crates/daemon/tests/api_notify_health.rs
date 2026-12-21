//! Source-health notices through real private sockets. A fresh subscription's
//! sequence tells us exactly how many notices were published, even in silence.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
mod common;

use armageddon_core::clock::Clock;
use armageddond::api::topics::Hold;
use armageddond::links::LinksConfig;
use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, url};
use common::fake::Fake;
use jiff::{SignedDuration, tz::TimeZone};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

struct World {
    h: Harness,
    clock: Arc<ManualTimer>,
    app: Client,
    fake: Fake,
    hold: watch::Sender<bool>,
    waiting: watch::Receiver<usize>,
}

async fn subscribe(c: &mut Client) -> u64 {
    let sub = c.ok("subscribe", json!({"topic":"notifications"})).await;
    assert_eq!(sub["snapshot"], json!([]));
    sub["seq"].as_u64().unwrap()
}

impl World {
    async fn new() -> Self {
        let at = TimeZone::system()
            .to_ambiguous_timestamp(jiff::civil::date(2026, 12, 15).at(10, 0, 0, 0))
            .earlier()
            .unwrap();
        let clock = Arc::new(ManualTimer::new(at));
        let (hold, held) = watch::channel(false);
        let (tx, waiting) = watch::channel(0);
        let h = Harness::start(Options {
            timer: clock.clone(),
            links: LinksConfig {
                health_every: Duration::from_secs(86400),
                ..LinksConfig::default()
            },
            topics_hold: Some(Hold {
                held,
                waiting: Arc::new(tx),
            }),
            ..Options::default()
        })
        .await;
        let fake = Fake::start().await;
        let app = h.app().await;
        let mut w = Self {
            h,
            clock,
            app,
            fake,
            hold,
            waiting,
        };
        w.register().await;
        w.hello().await;
        w.seq(0).await;
        w
    }

    async fn register(&mut self) {
        self.app
            .ok(
                "bridges.register",
                url("b1", "Private name", &self.fake.url),
            )
            .await;
    }

    fn declaration(&self) -> Value {
        let mut hello = common::hello(&self.fake.url);
        hello["scopes"][0]["interval_seconds"] = json!(10);
        hello
    }

    async fn hello(&self) {
        let (code, body) = self.h.push("b1", "/v1/hello", &self.declaration()).await;
        assert_eq!(code, 200, "{body}");
    }

    async fn status(&self, state: &str) {
        let (code, body) = self
            .h
            .push(
                "b1",
                "/v1/status",
                &json!({"state":state,"message":"private details"}),
            )
            .await;
        assert_eq!(code, 204, "{body}");
    }

    async fn scan(&self, n: u32, failed: bool) {
        let now = self.clock.now();
        let mut scan = json!({"scan_id":format!("scan-{n}"),"scope":"dms","events":0,
            "status":"complete","window":{"from":(now-SignedDuration::from_secs(10)).to_string(),"to":now.to_string()},
            "started_at":now.to_string(),"finished_at":now.to_string()});
        if failed {
            scan["status"] = json!("failed");
            scan["error"] = json!({"code":"rate_limited","message":"private report"});
        }
        let (code, body) = self
            .h
            .push("b1", "/v1/scans", &json!({"scans":[scan]}))
            .await;
        assert_eq!(code, 200, "{body}");
    }

    async fn seq(&mut self, n: u64) {
        assert_eq!(subscribe(&mut self.app).await, n);
    }

    async fn listen(&self) -> Client {
        let mut c = self.h.client("armctl").await;
        subscribe(&mut c).await;
        c
    }

    fn notice(&self, what: &str, lag: &str) -> Value {
        let mut data = json!({"at": self.clock.now().to_string(), "bridge":"b1","what":what,"lag":lag,"show":"in_app"});
        if matches!(lag, "stale" | "failing") {
            data["scope"] = json!("dms");
        }
        data
    }

    async fn hold(&mut self) -> (Client, u64) {
        self.hold.send_replace(true);
        // Wake a sleeping publisher. It enters the hold before its next pass.
        let mut reader = self.h.app().await;
        let mut id = reader.send("bridges.list", json!({})).await;
        tokio::select! {
            _ = self.waiting(1) => return (reader,id),
            _ = reader.reply(id) => {}
        }
        id = reader.send("bridges.list", json!({})).await;
        self.waiting(1).await;
        (reader, id)
    }

    async fn waiting(&mut self, n: usize) {
        tokio::time::timeout(
            Duration::from_secs(10),
            self.waiting.wait_for(|count| *count >= n),
        )
        .await
        .unwrap()
        .unwrap();
    }
}

#[tokio::test]
async fn health_edges_are_independent_and_shared_without_repeating_on_reads_or_severity_changes() {
    let mut w = World::new().await;
    let mut a = w.listen().await;
    let mut b = w.listen().await;
    w.status("degraded").await;
    w.seq(1).await;
    let notice = a.push().await;
    assert_eq!(notice["data"], w.notice("behind", "degraded"));
    assert_eq!(notice, b.push().await);
    w.status("degraded").await;
    w.seq(1).await;
    w.status("error").await;
    w.seq(1).await;
    for i in 1..=2 {
        w.scan(i, true).await;
    }
    w.seq(1).await;
    w.scan(3, true).await;
    w.seq(2).await;
    assert_eq!(a.push().await["data"], w.notice("behind", "failing"));
    w.scan(3, true).await;
    w.scan(4, true).await;
    w.seq(2).await;
    w.status("ok").await;
    w.seq(3).await;
    assert_eq!(a.push().await["data"], w.notice("recovered", "failed"));
    w.scan(5, false).await;
    w.seq(4).await;
    assert_eq!(a.push().await["data"], w.notice("recovered", "failing"));
    w.app.ok("bridges.list", json!({})).await;
    w.hello().await;
    w.seq(4).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn overdue_read_and_clock_rollback_do_not_repeat_a_stale_deadline() {
    let mut w = World::new().await;
    let mut notices = w.listen().await;
    let before = w.clock.now();
    w.clock.advance(Duration::from_secs(30));
    w.seq(0).await;
    let (mut reader, first) = w.hold().await;
    w.clock.advance(Duration::from_nanos(1));
    let next = w.app.send("bridges.get", json!({"id":"b1"})).await;
    w.waiting(2).await;
    w.hold.send_replace(false);
    assert_eq!(w.app.reply(next).await["result"]["coverage"]["stale"], 1);
    reader.reply(first).await;
    w.seq(1).await;
    assert_eq!(notices.push().await["data"], w.notice("behind", "stale"));
    w.clock.set(before);
    w.hello().await;
    w.seq(1).await;
    w.clock.advance(Duration::from_secs(31));
    w.seq(1).await;
    for i in 1..=3 {
        w.scan(i, true).await;
    }
    w.seq(1).await;
    w.scan(4, false).await;
    w.seq(2).await;
    assert_eq!(
        notices.push().await["data"],
        w.notice("recovered", "failing")
    );
    w.h.stop_now().await;
}

#[tokio::test]
async fn focus_and_working_hours_consume_edges_and_the_next_edge_uses_current_settings() {
    let mut w = World::new().await;
    let mut form = w.app.ok("attention.get", json!({})).await;
    form["working_hours"]["from"] = json!("11:00");
    let mut saved = w.app.ok("attention.set", json!({"attention":form})).await;
    w.status("error").await;
    w.seq(0).await;
    saved["working_hours"]["from"] = json!("09:00");
    saved["notifications"]["bridge_health"] = json!("banner_and_sound");
    w.app.ok("attention.set", json!({"attention":saved})).await;
    w.seq(0).await;
    let mut notices = w.listen().await;
    w.status("ok").await;
    w.seq(1).await;
    let mut expected = w.notice("recovered", "failed");
    expected["show"] = json!("banner_and_sound");
    assert_eq!(notices.push().await["data"], expected);
    w.app.ok("focus.start", json!({})).await;
    w.status("degraded").await;
    w.seq(1).await;
    w.status("ok").await;
    w.seq(1).await;
    w.app.ok("focus.stop", json!({})).await;
    w.seq(1).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn missing_policy_discards_the_edge_and_repair_does_not_replay_it() {
    let mut w = World::new().await;
    let db = rusqlite::Connection::open(w.h.data.join("armageddon.db")).unwrap();
    db.execute("UPDATE attention SET settings='invalid'", [])
        .unwrap();
    w.status("error").await;
    w.seq(0).await;
    db.execute("UPDATE attention SET settings=NULL", [])
        .unwrap();
    w.status("error").await;
    w.seq(0).await;
    w.status("ok").await;
    w.seq(1).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn archive_and_return_in_one_batch_do_not_make_a_recovery() {
    let mut w = World::new().await;
    w.clock.advance(Duration::from_secs(31));
    w.seq(1).await;
    let (mut reader, first) = w.hold().await;
    let mut hello = w.declaration();
    hello["scopes"].as_array_mut().unwrap().remove(0);
    assert_eq!(w.h.push("b1", "/v1/hello", &hello).await.0, 200);
    w.hello().await;
    w.hold.send_replace(false);
    reader.reply(first).await;
    w.seq(1).await;
    w.clock.advance(Duration::from_secs(31));
    w.seq(2).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn moving_the_endpoint_starts_a_new_watch() {
    let mut w = World::new().await;
    w.status("error").await;
    w.seq(1).await;
    w.fake = Fake::start().await;
    w.app
        .ok("bridges.update", url("b1", "Private name", &w.fake.url))
        .await;
    w.hello().await;
    w.seq(1).await;
    w.status("error").await;
    w.seq(2).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn a_replacement_and_an_off_on_pair_between_reads_each_start_silently() {
    let mut w = World::new().await;
    w.status("error").await;
    w.seq(1).await;
    let (mut reader, first) = w.hold().await;
    w.app.ok("bridges.remove", json!({"id":"b1"})).await;
    let register = w
        .app
        .send("bridges.register", url("b1", "Private name", &w.fake.url))
        .await;
    w.waiting(2).await;
    w.hello().await;
    w.hold.send_replace(false);
    reader.reply(first).await;
    assert!(w.app.reply(register).await.get("result").is_some());
    w.seq(1).await;
    w.status("error").await;
    w.seq(2).await;
    let (mut reader, first) = w.hold().await;
    let mut other = w.h.app().await;
    let off = w
        .app
        .send("bridges.set_enabled", json!({"id":"b1","enabled":false}))
        .await;
    w.waiting(2).await;
    let on = other
        .send("bridges.set_enabled", json!({"id":"b1","enabled":true}))
        .await;
    w.waiting(3).await;
    w.status("ok").await;
    w.hold.send_replace(false);
    reader.reply(first).await;
    assert!(w.app.reply(off).await.get("result").is_some());
    assert!(other.reply(on).await.get("result").is_some());
    w.seq(2).await;
    w.status("error").await;
    w.seq(3).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn restart_and_archival_do_not_announce_a_stored_failure_or_a_recovery() {
    let mut w = World::new().await;
    for i in 1..=3 {
        w.scan(i, true).await;
    }
    w.seq(1).await;
    w.h.restart().await;
    w.app = w.h.app().await;
    w.seq(0).await;
    let mut hello = w.declaration();
    hello["scopes"].as_array_mut().unwrap().remove(0);
    assert_eq!(w.h.push("b1", "/v1/hello", &hello).await.0, 200);
    w.seq(0).await;
    w.hello().await;
    w.seq(0).await;
    w.scan(4, false).await;
    w.seq(1).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn a_timer_alone_announces_stale_only_while_watched() {
    let mut w = World::new().await;
    w.app
        .ok("bridges.set_enabled", json!({"id":"b1","enabled":false}))
        .await;
    w.clock.advance(Duration::from_secs(31));
    w.seq(0).await;
    w.app
        .ok("bridges.set_enabled", json!({"id":"b1","enabled":true}))
        .await;
    w.seq(0).await;
    let mut notices = w.listen().await;
    w.clock.advance(Duration::from_secs(31));
    assert_eq!(notices.push().await["data"], w.notice("behind", "stale"));
    w.scan(1, false).await;
    assert_eq!(notices.push().await["data"], w.notice("recovered", "stale"));
    w.seq(2).await;
    w.h.stop_now().await;
}

#[tokio::test]
async fn a_quiet_category_suppresses_only_new_notifications_while_selected() {
    let mut w = World::new().await;
    let mut form = w.app.ok("attention.get", json!({})).await;
    form["notifications"]["bridge_health"] = json!("collect_quietly");
    let mut saved = w.app.ok("attention.set", json!({"attention":form})).await;
    assert_eq!(saved["notifications"]["bridge_health"], "collect_quietly");
    w.status("error").await;
    w.seq(0).await;
    saved["notifications"]["bridge_health"] = json!("banner");
    w.app.ok("attention.set", json!({"attention":saved})).await;
    w.seq(0).await;
    w.status("ok").await;
    w.seq(1).await;
    w.h.stop_now().await;
}
