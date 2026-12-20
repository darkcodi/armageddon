use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page,
    tests::{live, rooted, until},
};
use gpui::TestAppContext;

const GET: &str = "attention.get";
const SET: &str = "attention.set";

#[gpui::test]
async fn opening_attention_reads_once_and_never_writes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live()).await;
    let (_view, cx) = rooted(Page::Attention, cx);
    assert!(cx.debug_bounds("attention-page").is_some());
    assert!(daemon.wait_for(GET, 1));
    assert_eq!(
        daemon.received().iter().filter(|r| r.method == GET).count(),
        1
    );
    assert!(!daemon.received().iter().any(|r| r.method == SET));
    assert!(cx.debug_bounds("attention-save").is_none());
}
use super::*;
use crate::settings_window::{SettingsWindow, tests::click};
use armageddon_proto::local_api::{ApiError, wire::Response};
use gpui::{VisualTestContext, size};
use serde_json::{Value, json};

const SEARCH: &str = "search.query";

fn example() -> Attention {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/attention.get.json"
    ))
    .unwrap();
    serde_json::from_value(v["response"]["result"].clone()).unwrap()
}

struct Open {
    _dir: tempfile::TempDir,
    fake: FakeDaemon,
    store: Entity<Store>,
    view: Entity<SettingsWindow>,
    form: Entity<super::Page>,
}

async fn open(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    configure(&fake);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
    let (view, cx) = rooted(Page::Attention, cx);
    let form = view.read_with(cx, |v, _| v.attention.clone()).unwrap();
    until(&form, cx, |f| f.saved.is_some() || f.error.is_some()).await;
    cx.simulate_resize(size(px(1440.), px(1400.)));
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            fake,
            store,
            view,
            form,
        },
        cx,
    )
}

impl Open {
    fn edit(&self, key: Field, value: &str, cx: &mut VisualTestContext) {
        let input = self.form.read_with(cx, |f, _| f.inputs[&key].clone());
        cx.update(|window, cx| input.update(cx, |s, cx| s.set_value(value, window, cx)));
        cx.run_until_parked();
    }
    fn checked(&self, cx: &mut VisualTestContext) -> Attention {
        self.form.read_with(cx, |f, cx| f.checked(cx).unwrap())
    }
    fn writes(&self) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == SET)
            .map(|r| r.params)
            .collect()
    }
    fn navigate(&self, page: Page, cx: &mut VisualTestContext) {
        cx.update(|window, cx| self.view.update(cx, |v, cx| v.show(page, window, cx)));
        cx.run_until_parked();
    }
}

fn save(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    });
    cx.run_until_parked();
}

fn accept(fake: &FakeDaemon) {
    fake.handle(SET, |r| {
        let mut a: Attention = serde_json::from_value(r.params["attention"].clone()).ok()?;
        a.revision += 1;
        Some((Response::ok(r.id, &a).ok()?, vec![]))
    });
}

#[gpui::test]
async fn a_single_explicit_save_uses_the_whole_form_at_its_revision(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, accept).await;
    let mut a = example();
    assert_eq!(o.checked(cx), a);
    click(cx, "attention-Hours");
    click(cx, "weekday-5");
    o.edit(From, "00:00", cx);
    o.edit(To, "23:59", cx);
    a.working_hours.days.push(Weekday::Saturday);
    a.working_hours.from = ClockTime::parse("00:00").unwrap();
    a.working_hours.to = ClockTime::parse("23:59").unwrap();
    click(cx, "attention-Outside");
    click(cx, "outside-1");
    a.outside_hours = OutsideHours::AsUsual;
    click(cx, "attention-Duration");
    o.edit(Length, "73", cx);
    a.focus.minutes = 73;
    click(cx, "attention-Alerts");
    click(cx, "severity-2");
    click(cx, "alerts-on");
    a.focus.alerts.severities.push(Severity::Medium);
    a.focus.alerts.on = false;
    click(cx, "people-on");
    a.focus.people.on = false;
    click(cx, "promises");
    a.focus.promises_due = true;
    for (selector, choice) in [
        ("attention-Decisions", "notice-1"),
        ("attention-Asks", "notice-2"),
        ("attention-Actions", "notice-0"),
        ("attention-Health", "notice-1"),
    ] {
        click(cx, selector);
        click(cx, choice);
    }
    a.notifications = NotificationSettings {
        decisions: Show::BannerAndSound,
        asks: Show::InApp,
        actions: Show::Banner,
        bridge_health: Show::BannerAndSound,
    };
    click(cx, "attention-Am");
    o.edit(Morning, "21:00", cx);
    click(cx, "morning-on");
    click(cx, "attention-Pm");
    o.edit(Evening, "19:07", cx);
    a.briefings.morning.at = ClockTime::parse("21:00").unwrap();
    a.briefings.morning.on = false;
    a.briefings.end_of_day.at = ClockTime::parse("19:07").unwrap();
    o.navigate(Page::General, cx);
    save(cx);
    o.navigate(Page::Attention, cx);
    assert_eq!(o.checked(cx), a);
    assert!(o.writes().is_empty());
    click(cx, "attention-save");
    save(cx);
    assert!(o.fake.wait_for(SET, 1));
    until(&o.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(o.writes(), [json!({"attention":a})]);
    a.revision += 1;
    assert_eq!(o.checked(cx), a);
    assert!(cx.debug_bounds("attention-save").is_none());
}

#[gpui::test]
async fn invalid_edits_cannot_write_and_revert_restores_the_enabled_empty_rule(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(GET, Response::ok(0, &Attention::default()).unwrap())
    })
    .await;
    assert_eq!(o.checked(cx), Attention::default());
    for (key, bad) in [
        (From, "9:00"),
        (From, "18:00"),
        (To, "00:00"),
        (To, "24:00"),
        (Morning, "17:30"),
        (Evening, "07:00"),
        (Length, "0"),
        (Length, "721"),
        (Length, "+2"),
        (Length, "1.5"),
        (Length, "4294967296"),
    ] {
        o.edit(key, bad, cx);
        assert!(
            o.form.read_with(cx, |f, cx| f.checked(cx).is_err()),
            "{bad}"
        );
        save(cx);
        click(cx, "attention-revert");
        assert_eq!(o.checked(cx), Attention::default());
    }
    click(cx, "attention-Hours");
    for day in [
        "weekday-0",
        "weekday-1",
        "weekday-2",
        "weekday-3",
        "weekday-4",
    ] {
        click(cx, day);
    }
    save(cx);
    click(cx, "attention-revert");
    click(cx, "morning-on");
    o.edit(Evening, "09:00", cx);
    save(cx);
    click(cx, "evening-on");
    o.edit(Length, "720", cx);
    assert_eq!(o.checked(cx).focus.minutes, 720);
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn refusal_conflict_then_explicit_reload(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    click(cx, "promises");
    let edited = o.checked(cx);
    for code in [ApiErrorCode::InvalidParams, ApiErrorCode::Conflict] {
        o.fake
            .answer_with(SET, Response::error(0, ApiError::new(code, "refused")));
        save(cx);
        until(&o.form, cx, |f| f.pending == Pending::Idle).await;
        assert_eq!(o.checked(cx), edited);
    }
    save(cx);
    assert_eq!(o.writes().len(), 2);
    assert!(o.form.read_with(cx, |f, _| f.conflict));
    let mut latest = example();
    latest.revision = 55;
    o.fake.answer_with(GET, Response::ok(0, &latest).unwrap());
    click(cx, "attention-revert");
    until(&o.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(o.checked(cx), latest);
}

#[gpui::test]
async fn disconnect_preserves_selection_and_never_replays_a_write(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| d.silence(SET)).await;
    click(cx, "attention-People");
    click(cx, "person-remove-0");
    let edited = o.checked(cx);
    save(cx);
    save(cx);
    assert!(o.fake.wait_for(SET, 1));
    o.fake.hang_up();
    until(&o.form, cx, |f| f.pending == Pending::Idle).await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&o.store, cx, |s| s.client().live()).await;
    assert_eq!(o.checked(cx), edited);
    assert_eq!(edited.focus.people.people.len(), 1);
    assert_eq!(o.writes().len(), 1);
    o.fake.speak(SET);
    accept(&o.fake);
    save(cx);
    until(&o.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(o.writes().len(), 2);
}

#[gpui::test]
async fn read_cannot_change_attention(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read","operate"]}),
            )
            .unwrap(),
        )
    })
    .await;
    click(cx, "promises");
    click(cx, "attention-Hours");
    assert!(o.form.read_with(cx, |f, _| f.panel.is_none()));
    assert_eq!(o.checked(cx), example());
    save(cx);
    assert!(o.writes().is_empty());
}

// A focused GPUI button activates on release.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[gpui::test]
async fn keyboard_opens_compact_settings_edits_and_saves(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, accept).await;
    let selectors = [
        (0, Panel::Hours),
        (1, Panel::Outside),
        (2, Panel::Duration),
        (3, Panel::Alerts),
        (5, Panel::People),
        (8, Panel::Decisions),
        (9, Panel::Asks),
        (10, Panel::Actions),
        (11, Panel::Health),
        (12, Panel::Am),
        (14, Panel::Pm),
    ];
    for (index, panel) in selectors {
        o.navigate(Page::Attention, cx);
        for _ in 0..5 + index {
            cx.simulate_keystrokes("tab");
        }
        press(cx, "enter");
        assert_eq!(o.form.read_with(cx, |f, _| f.panel), Some(panel));
        press(cx, "space");
        assert!(o.form.read_with(cx, |f, _| f.panel.is_none()));
    }
    o.navigate(Page::Attention, cx);
    cx.simulate_keystrokes("tab tab tab tab tab");
    press(cx, "enter");
    cx.simulate_keystrokes("tab");
    press(cx, "space");
    assert!(!o.checked(cx).working_hours.days.contains(&Weekday::Monday));
    save(cx);
    assert!(o.fake.wait_for(SET, 1));
    until(&o.form, cx, |f| f.pending == Pending::Idle).await;
    let mut a = example();
    a.working_hours.days.remove(0);
    assert_eq!(o.writes(), [json!({"attention":a})]);
}

#[gpui::test]
async fn keyboard_reveals_the_briefing_times_in_a_short_window(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, accept).await;
    cx.simulate_resize(size(px(800.), px(680.)));
    o.navigate(Page::Attention, cx);
    for _ in 0..19 {
        cx.simulate_keystrokes("tab");
    }
    press(cx, "enter");
    assert_eq!(o.form.read_with(cx, |f, _| f.panel), Some(Panel::Pm));
    assert!(cx.debug_bounds("attention-Evening").unwrap().bottom() <= px(680.));
    cx.simulate_keystrokes("tab tab");
    o.edit(Evening, "18:04", cx);
    assert!(
        cx.debug_bounds("attention-Evening").unwrap().bottom()
            < cx.debug_bounds("attention-save").unwrap().top()
    );
    save(cx);
    assert!(o.fake.wait_for(SET, 1));
    assert_eq!(
        o.writes()[0]["attention"]["briefings"]["end_of_day"]["at"],
        "18:04"
    );
}

#[gpui::test]
async fn controls_fit_and_save_stays_within_the_window(cx: &mut TestAppContext) {
    let (_o, cx) = open(cx, |_| {}).await;
    click(cx, "promises");
    click(cx, "attention-Hours");
    for (w, h) in [(1440., 900.), (1024., 680.), (800., 680.), (720., 600.)] {
        cx.simulate_resize(size(px(w), px(h)));
        cx.run_until_parked();
        for id in [
            "attention-Hours",
            "weekday-6",
            "attention-To",
            "attention-Asks",
            "attention-Pm",
            "attention-save",
        ] {
            let bounds = cx.debug_bounds(id).unwrap();
            assert!(
                bounds.left() >= px(super::super::SIDEBAR_WIDTH) && bounds.right() <= px(w),
                "{id} at {w}"
            );
        }
        assert!(cx.debug_bounds("attention-save").unwrap().bottom() <= px(h));
    }
}

fn hit(bridge: &str, id: &str) -> Value {
    json!({"bridge":bridge,"actor":{"id":id,"name":"dana","display_name":"Dana\u{202e}\nKim"},"last_seen":"2026-12-15T11:18:00Z","matched":["Dana"]})
}

#[gpui::test]
async fn local_search_disambiguates_by_bridge_and_id_and_pages(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        accept(d);
        d.handle(SEARCH, |r| {
            let result = if r.params.get("before").is_some() {
                json!({"people":[hit("jira","U0DANA")]})
            } else {
                json!({"people":[hit("slack","U0DANA"),hit("slack","U2")],"next":"cursor-1"})
            };
            Some((Response::ok(r.id, &result).ok()?, vec![]))
        });
    })
    .await;
    click(cx, "attention-People");
    o.edit(Query, "Dana", cx);
    click(cx, "people-search");
    until(&o.form, cx, |f| f.search.next.is_some()).await;
    click(cx, "person-add-0");
    assert_eq!(o.checked(cx), example());
    click(cx, "person-add-1");
    let mut wanted = example();
    let person = |bridge, id| serde_json::from_value::<Person>(hit(bridge, id)).unwrap();
    wanted.focus.people.people.push(person("slack", "U2"));
    assert_eq!(o.checked(cx), wanted);
    click(cx, "people-search");
    until(&o.form, cx, |f| f.search.next.is_some()).await;
    click(cx, "people-next");
    until(&o.form, cx, |f| f.search.hits.len() == 1).await;
    click(cx, "person-add-0");
    wanted.focus.people.people.push(person("jira", "U0DANA"));
    let calls = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == SEARCH)
        .map(|r| r.params)
        .collect::<Vec<_>>();
    assert_eq!(
        calls[0],
        json!({"text":"Dana","section":"people","limit":5})
    );
    assert_eq!(calls[2]["before"], "cursor-1");
    assert_eq!(o.checked(cx), wanted);
    save(cx);
    assert!(o.fake.wait_for(SET, 1));
    assert_eq!(o.writes(), [json!({"attention":wanted})]);
    assert_eq!(
        people::visible("Dana\u{202e}\nKim"),
        r"Dana\u{202e}\u{a}Kim"
    );
    assert_ne!(people::visible("\\u{202e}"), people::visible("\u{202e}"));
}

fn answer(fake: &FakeDaemon, index: usize, id: &str) {
    assert!(fake.wait_for(SEARCH, index + 1));
    let call = fake
        .received()
        .into_iter()
        .filter(|r| r.method == SEARCH)
        .nth(index)
        .unwrap();
    let response = json!({"id":call.id,"result":{"people":[hit("jira",id)]}});
    fake.send(format!("{response}\n").as_bytes()).unwrap();
}

#[gpui::test]
async fn stale_results_cannot_replace_a_query_or_a_selection(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| d.silence(SEARCH)).await;
    click(cx, "attention-People");
    for query in [" ", &"x".repeat(201)] {
        o.edit(Query, query, cx);
        click(cx, "people-search");
    }
    assert!(!o.fake.received().iter().any(|r| r.method == SEARCH));
    for query in ["old", "new"] {
        o.edit(Query, query, cx);
        click(cx, "people-search");
    }
    answer(&o.fake, 1, "fresh");
    until(&o.form, cx, |f| !f.search.hits.is_empty()).await;
    answer(&o.fake, 0, "obsolete");
    // The next reply is a barrier on the same socket.
    let barrier = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| o.store.update(cx, |s, _| s.call(&GetAttention {})))
    };
    barrier(cx).await.unwrap();
    cx.run_until_parked();
    assert_eq!(
        o.form
            .read_with(cx, |f, _| f.search.hits[0].actor.id.to_string()),
        "fresh"
    );
    click(cx, "person-add-0");
    click(cx, "people-search");
    click(cx, "person-remove-0");
    let edited = o.checked(cx);
    answer(&o.fake, 2, "another");
    barrier(cx).await.unwrap();
    cx.run_until_parked();
    assert_eq!(edited, o.checked(cx));
    assert!(o.form.read_with(cx, |f, _| f.search.hits.is_empty()));
}

#[gpui::test]
async fn a_full_people_list_rejects_another_without_dropping_anyone(cx: &mut TestAppContext) {
    let mut a = example();
    a.focus.people.people = (0..MAX_PEOPLE)
        .map(|i| serde_json::from_value(hit("slack", &format!("U{i}"))).unwrap())
        .collect();
    let (o, cx) = open(cx, |d| {
        d.answer_with(GET, Response::ok(0, &a).unwrap());
        d.answer_with(
            SEARCH,
            Response::ok(0, &json!({"people":[hit("jira","U0")]})).unwrap(),
        );
    })
    .await;
    click(cx, "attention-People");
    o.edit(Query, "dana", cx);
    click(cx, "people-search");
    until(&o.form, cx, |f| !f.search.hits.is_empty()).await;
    click(cx, "person-add-0");
    assert_eq!(o.checked(cx), a);
    save(cx);
    assert!(o.writes().is_empty());
}
