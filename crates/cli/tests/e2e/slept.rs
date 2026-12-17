//! SPEC §21.6, the laptop slept: one clock for the daemon and an in-process mock, stopped at
//! 19:00 and started again at 08:30. The bridge is stale until the catch-up arrives; the
//! catch-up comes in steps of at most an hour, each overlapping the last; then the night's gap
//! is closed and the night's events are there.
//!
//! One DM scope every 5 minutes, with a message at 18:10 (in its history),
//! one at 22:00 and one at 07:00. The coverage case runs on the story's
//! UTC clock. The briefing case uses the daemon's local working day.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::Pacer;
use armageddon_bridge::sdk::{
    Acted, Answered, Bridge, Clock, Configured, Ctx, Describe, Env, Options, Scanned, SecretStore,
    Settings,
};
use armageddon_core::clock::Clock as _;
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::hello::Scope;
use armageddon_proto::local_api::briefings::{Briefing, BriefingKind, Gap};
use armageddon_proto::requests::RequestCall;
use armageddon_proto::{ActionRequest, Problem, Window};
use armageddond::timer::{ManualTimer, Timer as _};
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::harness::{Api, DEADLINE, E2e, history_played, register_url, time};

const SCENARIO: &str = r#"
now = "2026-12-15T18:30:00Z"
history = "1h"

[bridge]
name = "slept"
version = "1.0.0"
system = "slack"
account = { id = "U0ZZZ", name = "zzz" }
event_kinds = ["message.dm"]

[settings]
schema = { type = "object" }

[[action]]
kind = "test.echo"
label = "Echo"

[[scope]]
id = "dms"
label = "Direct messages"
kind = "dms"
every = "5m"
history = [{ until = "18:30" }]

[people]
dana = { id = "U0DANA", name = "dana" }

[[event]]
id = "slack:msg:D1:1.0"
kind = "message.dm"
in = ["dms"]
at = "18:10"
by = "dana"
text = "Before you go: PAY-42?"

[[event]]
id = "slack:msg:D1:2.0"
kind = "message.dm"
in = ["dms"]
at = "2026-12-15T22:00:00Z"
by = "dana"
text = "Prod is fine, go to bed"

[[event]]
id = "slack:msg:D1:3.0"
kind = "message.dm"
in = ["dms"]
at = "2026-12-16T07:00:00Z"
by = "dana"
text = "Morning: standup moved"
"#;

/// The daemon's test clock, as the SDK's: its sleeps are the timer's, and end only while the
/// gate is open, so the test can move the time while the bridge waits to see it.
#[derive(Clone)]
struct Shared {
    timer: Arc<ManualTimer>,
    start: Timestamp,
    open: watch::Receiver<bool>,
    sleeping: Sleeping,
}

/// The SDK's sleeps going on, by when each ends. A sleep begun after the clock moved would
/// count from the new time, so the test moves it only once the sleep it means to end is there.
#[derive(Clone)]
struct Sleeping {
    ends: Arc<Mutex<Vec<(u64, Timestamp)>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
    told: watch::Sender<u64>,
}

impl Sleeping {
    fn new() -> Self {
        Self {
            ends: Arc::default(),
            next: Arc::default(),
            told: watch::channel(0).0,
        }
    }

    /// Notes a sleep to `end`; it is forgotten when the guard is dropped.
    fn begin(&self, end: Timestamp) -> Asleep {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        lock(&self.ends).push((id, end));
        self.told.send_replace(id);
        Asleep {
            ends: self.ends.clone(),
            id,
        }
    }

    /// Waits, within the deadline, for a sleep that ends by `by`.
    async fn until_one_ends_by(&self, by: Timestamp) {
        let mut told = self.told.subscribe();
        let wait = async {
            while !lock(&self.ends).iter().any(|(_, end)| *end <= by) {
                if told.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::time::timeout(DEADLINE, wait)
            .await
            .unwrap_or_else(|_| panic!("the bridge never slept until {by}"));
    }
}

struct Asleep {
    ends: Arc<Mutex<Vec<(u64, Timestamp)>>>,
    id: u64,
}

impl Drop for Asleep {
    fn drop(&mut self) {
        lock(&self.ends).retain(|(id, _)| *id != self.id);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pacer for Shared {
    fn elapsed(&self) -> Duration {
        Duration::try_from(self.timer.now().duration_since(self.start)).unwrap_or_default()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        let end = self.timer.now() + jiff::SignedDuration::try_from(duration).unwrap_or_default();
        let slept = self.timer.sleep(duration);
        let asleep = self.sleeping.begin(end);
        let mut open = self.open.clone();
        async move {
            let _asleep = asleep;
            slept.await;
            let _ = open.wait_for(|open| *open).await;
        }
    }
}

impl Clock for Shared {
    fn now(&self) -> armageddon_proto::Timestamp {
        armageddon_proto::Timestamp::from(self.timer.now())
    }
}

/// The mock, with each window it was asked to scan written down.
struct Recorder {
    mock: Mock,
    windows: Arc<Mutex<Vec<Window>>>,
}

impl Bridge for Recorder {
    fn describe(&self) -> Describe {
        self.mock.describe()
    }

    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        self.mock.validate(settings)
    }

    fn restart_required(&self, old: &Settings, new: &Settings) -> bool {
        self.mock.restart_required(old, new)
    }

    fn configure(&self, settings: &Settings, ctx: &Ctx) -> impl Future<Output = Configured> + Send {
        self.mock.configure(settings, ctx)
    }

    fn act(&self, action: &ActionRequest, ctx: &Ctx) -> impl Future<Output = Acted> + Send {
        self.mock.act(action, ctx)
    }

    fn check_payload(&self, action: &ActionRequest) -> Vec<Problem> {
        self.mock.check_payload(action)
    }

    fn scan(
        &self,
        scope: &Scope,
        window: Window,
        ctx: &Ctx,
    ) -> impl Future<Output = Scanned> + Send {
        self.windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(window);
        self.mock.scan(scope, window, ctx)
    }

    fn request(&self, call: &RequestCall, ctx: &Ctx) -> impl Future<Output = Answered> + Send {
        self.mock.request(call, ctx)
    }

    fn check_params(&self, call: &RequestCall) -> Vec<Problem> {
        self.mock.check_params(call)
    }

    fn options(&self) -> Options {
        Bridge::options(&self.mock)
    }

    fn secrets(&self) -> Option<Box<dyn SecretStore>> {
        self.mock.secrets()
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// `dms`'s coverage, as the daemon tells it.
async fn dms(api: &mut Api) -> Value {
    let coverage = api.ok("coverage", json!({"bridge": "slept"})).await;
    coverage["scopes"][0].clone()
}

struct Night {
    e2e: E2e,
    api: Api,
    timer: Arc<ManualTimer>,
    gate: watch::Sender<bool>,
    windows: Arc<Mutex<Vec<Window>>>,
    bridge: armageddon_bridge::sdk::Running,
    evening: Timestamp,
    complete: Timestamp,
    first_step: usize,
}

/// Play through the last evening scan. Close the gate while the SDK
/// is asleep so the daemon can observe the missing coverage first.
async fn pause_after(evening: Timestamp, complete: Timestamp) -> Night {
    let timer = Arc::new(ManualTimer::new(evening));
    let e2e = E2e::start_on(timer.clone()).await;
    let mut api = e2e.api().await;
    let (port, token) = register_url(&mut api, "slept").await;
    let (gate, open) = watch::channel(true);
    let windows = Arc::new(Mutex::new(Vec::new()));
    let recorder = Recorder {
        mock: Mock::new(Scenario::parse(SCENARIO).unwrap()),
        windows: windows.clone(),
    };
    let env = Env {
        daemon: e2e.base().as_str().try_into().unwrap(),
        bridge_id: "slept".try_into().unwrap(),
        token: armageddon_bridge::sdk::Token::new(&token).unwrap(),
        state_dir: e2e.path("url-bridges/slept"),
        port,
    };
    std::fs::create_dir_all(&env.state_dir).unwrap();
    let sleeping = Sleeping::new();
    let shared = Shared {
        timer: timer.clone(),
        start: evening,
        open,
        sleeping: sleeping.clone(),
    };
    let bridge = armageddon_bridge::sdk::Sdk::new(recorder, env)
        .clock(shared)
        .log(armageddon_bridge::sdk::Log::to(|_, _| {}))
        .start()
        .await
        .unwrap();

    e2e.until("coverage", "the history played", async |api| {
        history_played(api, "slept").await.then_some(())
    })
    .await;
    while timer.now() < complete {
        let step = timer.now() + jiff::SignedDuration::from_mins(5);
        sleeping.until_one_ends_by(step).await;
        timer.advance(Duration::from_secs(5 * 60));
        let now = timer.now();
        e2e.until("coverage", "the scan up to now", async |api| {
            (time(&dms(api).await["complete_until"]) == Some(now)).then_some(())
        })
        .await;
    }

    sleeping
        .until_one_ends_by(complete + jiff::SignedDuration::from_mins(5))
        .await;
    gate.send_replace(false);
    let first_step = windows.lock().unwrap().len();
    Night {
        e2e,
        api,
        timer,
        gate,
        windows,
        bridge,
        evening,
        complete,
        first_step,
    }
}

impl Night {
    async fn stale(&mut self) -> Value {
        let morning = self.timer.now();
        let scope = dms(&mut self.api).await;
        assert_eq!(scope["health"]["state"], "stale", "{scope}");
        assert_eq!(
            time(&scope["complete_until"]),
            Some(self.complete),
            "{scope}"
        );
        let bridge_now = self.api.ok("bridges.get", json!({"id": "slept"})).await;
        assert_eq!(bridge_now["coverage"]["stale"], 1, "{bridge_now}");
        let gap = scope["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| time(&g["from"]) == Some(self.complete))
            .cloned();
        assert_eq!(
            gap.as_ref().and_then(|g| time(&g["to"])),
            Some(morning),
            "the night is a gap: {scope}"
        );

        scope
    }

    async fn catch_up(&mut self) -> Value {
        let morning = self.timer.now();
        self.gate.send_replace(true);
        self.e2e
            .until("coverage", "the catch-up through now", async |api| {
                (time(&dms(api).await["complete_until"]) == Some(morning)).then_some(())
            })
            .await;
        let scope = dms(&mut self.api).await;
        assert_eq!(scope["health"]["state"], "fresh", "{scope}");
        for gap in scope["gaps"].as_array().unwrap() {
            let (from, to) = (time(&gap["from"]).unwrap(), time(&gap["to"]).unwrap());
            assert!(
                to <= self.evening || from >= morning,
                "a gap left: {gap} in {scope}"
            );
        }

        // In steps: each at most an hour, each from 5 minutes before where the last ended.
        let steps: Vec<(Timestamp, Timestamp)> = self.windows.lock().unwrap()[self.first_step..]
            .iter()
            .map(|w| (w.from().as_jiff(), w.to().as_jiff()))
            .collect();
        let overlap = jiff::SignedDuration::from_mins(5);
        let hour = jiff::SignedDuration::from_hours(1);
        assert_eq!(
            steps.first().map(|s| s.0),
            Some(self.complete - overlap),
            "{steps:?}"
        );
        assert_eq!(steps.last().map(|s| s.1), Some(morning), "{steps:?}");
        assert!(steps.len() >= 14, "{} steps: {steps:?}", steps.len());
        for pair in steps.windows(2) {
            let ((_, to), (from, _)) = (pair[0], pair[1]);
            assert_eq!(from, to - overlap, "{steps:?}");
        }
        for (from, to) in &steps {
            assert!(to.duration_since(*from) <= hour, "{steps:?}");
        }

        // The night's events.
        let found = self
            .api
            .ok("events.search", json!({"text": "", "bridge": "slept"}))
            .await;
        let mut ids: Vec<&str> = found["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["event"]["id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            ["slack:msg:D1:1.0", "slack:msg:D1:2.0", "slack:msg:D1:3.0"]
        );
        found
    }

    async fn stop(mut self) {
        self.bridge.stop(Duration::from_secs(5)).await;
        self.e2e.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_laptop_slept_from_19_00_to_08_30() {
    let mut night = pause_after(at("2026-12-15T18:30:00Z"), at("2026-12-15T19:00:00Z")).await;
    night.timer.set(at("2026-12-16T08:30:00Z"));
    night.stale().await;
    night.catch_up().await;
    night.stop().await;
}

async fn morning(api: &mut Api, at: Timestamp, since: Timestamp) -> Briefing {
    let sheet: Briefing =
        serde_json::from_value(api.ok("briefings.get", json!({"kind":"morning"})).await).unwrap();
    assert_eq!(sheet.kind, BriefingKind::Morning);
    assert_eq!(sheet.at.as_jiff(), at);
    assert_eq!(sheet.since.as_jiff(), since);
    assert_eq!(sheet.gaps.more, 0);
    sheet
}

#[tokio::test(flavor = "multi_thread")]
async fn the_morning_briefing_names_the_gap_then_counts_the_overnight_arrivals() {
    // The mock shifts the story to the clock at first start. Use the
    // daemon's zone without touching TZ or changing Attention settings.
    let zone = TimeZone::system();
    let local = |day, hour, minute| {
        zone.to_ambiguous_timestamp(jiff::civil::date(2026, 12, day).at(hour, minute, 0, 0))
            .earlier()
            .unwrap()
    };
    let evening = local(15, 18, 30);
    let complete = local(15, 18, 55);
    let wake = local(16, 8, 30);
    let slot = local(16, 8, 45);
    let mut night = pause_after(evening, complete).await;
    let settings = night.api.ok("attention.get", json!({})).await;
    assert_eq!(
        settings["briefings"]["morning"],
        json!({"on":true,"at":"08:45"})
    );

    // The evening's last app decision sets the cutoff, after history
    // arrived. Reading coverage at lid close must not move it.
    assert_eq!(night.api.ok("first_run.done", json!({})).await, json!({}));
    let status = night.api.ok("status", json!({})).await;
    assert_eq!(time(&status["first_run_done_at"]), Some(complete));
    night.timer.set(local(15, 19, 0));
    let last = dms(&mut night.api).await;
    assert_eq!(last["health"]["state"], "fresh");
    assert_eq!(time(&last["complete_until"]), Some(complete));

    night.timer.set(wake);
    let stale = night.stale().await;
    assert_eq!(time(&stale["health"]["since"]), Some(local(15, 19, 10)));
    // Today's app decisions also cannot move yesterday's cutoff.
    night.api.ok("focus.stop", json!({})).await;
    let mut sub = night.e2e.api().await;
    let topic = json!({"topic":"briefings"});
    assert_eq!(
        sub.ok("subscribe", topic.clone()).await["snapshot"],
        json!({})
    );
    let early = night
        .api
        .call("briefings.get", json!({"kind":"morning"}))
        .await;
    assert_eq!(early["error"]["code"], "not_found", "{early}");

    night.timer.set(slot);
    let due = json!({"kind":"morning","at":slot.to_string()});
    let push = sub.push(DEADLINE).await.expect("morning due");
    assert_eq!(push["topic"], "briefings");
    assert_eq!(push["data"], json!({"due":due}));
    let before = morning(&mut night.api, slot, complete).await;
    assert_eq!(before.new_events, 0);
    // Bridge outages and scope gaps have different meanings. Only
    // complete scan reports can close this watched scope's gap.
    let scopes = |b: &Briefing| {
        b.gaps
            .rows
            .iter()
            .filter(|g| g.scope.is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        scopes(&before),
        [Gap {
            bridge: "slept".try_into().unwrap(),
            scope: Some("dms".try_into().unwrap()),
            from: complete.into(),
            to: slot.into(),
        }]
    );

    let found = night.catch_up().await;
    let mut arrivals: Vec<_> = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["event"]["id"].as_str().unwrap(),
                time(&row["event"]["occurred_at"]).unwrap(),
                time(&row["received_at"]).unwrap(),
            )
        })
        .collect();
    arrivals.sort_unstable();
    assert_eq!(
        arrivals,
        [
            ("slack:msg:D1:1.0", local(15, 18, 10), evening),
            ("slack:msg:D1:2.0", local(15, 22, 0), slot),
            ("slack:msg:D1:3.0", local(16, 7, 0), slot)
        ]
    );
    let after = morning(&mut night.api, slot, complete).await;
    assert!(scopes(&after).is_empty(), "{:?}", after.gaps);
    assert_eq!(after.new_events, 2);
    let current = night.api.ok("subscribe", topic.clone()).await;
    assert_eq!(current["snapshot"], json!({"due":due}));
    assert_eq!(current["seq"], push["seq"]);

    assert_eq!(night.api.ok("briefings.seen", due.clone()).await, json!({}));
    let cleared = sub.push(DEADLINE).await.expect("morning seen");
    assert_eq!(cleared["topic"], "briefings");
    assert_eq!(cleared["seq"], push["seq"].as_u64().unwrap() + 1);
    assert_eq!(cleared["data"], json!({}));
    assert_eq!(night.api.ok("briefings.seen", due).await, json!({}));
    let last = night.e2e.api().await.ok("subscribe", topic).await;
    assert_eq!(last["snapshot"], json!({}));
    assert_eq!(last["seq"], cleared["seq"]);
    assert_eq!(morning(&mut night.api, slot, complete).await, after);
    night.stop().await;
}
