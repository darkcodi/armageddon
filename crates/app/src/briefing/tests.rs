//! Real Shell, focus, and local API on a private socket.
use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle},
    },
    clock::Clock,
    keys,
};
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Request, Response, encode_line};
use gpui::{TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const PAY: &str = "ws_01JFW0000000000000000PAY42";
const GET: &str = "briefings.get";
const SEEN: &str = "briefings.seen";
const FIRST: &str = "prop_01JFP000000000000000000001";
struct Rig {
    shell: Entity<Shell>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}
fn golden() -> Value {
    serde_json::from_str::<Value>(include_str!(
        "../../../../fixtures/local_api/methods/briefings.get.json"
    ))
    .unwrap()["response"]["result"]
        .take()
}
fn click(cx: &mut VisualTestContext, name: &'static str) {
    let b = cx
        .debug_bounds(name)
        .unwrap_or_else(|| panic!("missing {name}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

fn key(cx: &mut VisualTestContext, k: &'static str, held: bool) {
    let keystroke = gpui::Keystroke::parse(k).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: held,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    let (tx, rx) = flume::unbounded();
    let _watch = cx.update(|_, cx| {
        cx.observe(&Store::global(cx).unwrap(), move |_, _| {
            let _ = tx.send(());
        })
    });
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < until, "Briefing did not settle");
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn rig(cx: &mut TestAppContext, setup: impl FnOnce(&FakeDaemon)) -> (Rig, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let cards = crate::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap()
    .api
    .proposals;
    fake.handle("proposals.get", move |r| {
        let p = cards
            .iter()
            .find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    setup(&fake);
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_secs(1)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        keys::bind(cx);
        cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
    });
    let mut root = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let shell = crate::app::main_shell(Default::default(), w, cx);
        root = Some(shell.clone());
        gpui_component::Root::new(shell, w, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });

    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .has_snapshot(&Topic::Coverage)
        })
    });
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    (
        Rig {
            shell: root.unwrap(),
            fake,
            _dir: dir,
        },
        cx,
    )
}
impl Rig {
    fn requests(&self, method: &str) -> Vec<Request> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }
    fn send(&self, msg: Value) {
        self.fake.send(&encode_line(&msg).unwrap()).unwrap();
    }
}
impl Rig {
    fn start(&self, cx: &mut VisualTestContext) {
        cx.update(|w, cx| self.shell.update(cx, |s, cx| s.watch_briefings(w, cx)));
        wait(cx, |cx| cx.update(|_, cx| review(cx).is_some()));
    }
    fn opened(&self, cx: &mut VisualTestContext) -> bool {
        self.shell.read_with(cx, |s, _| s.briefing.sheet.is_some())
    }
    fn open(&self, cx: &mut VisualTestContext) {
        self.start(cx);
        wait(cx, |cx| cx.debug_bounds("briefing-finish").is_some());
    }
    fn push(&self, seq: u64, data: Value) {
        self.send(json!({"topic":"briefings","seq":seq,"data":data}));
    }
    fn until_seq(&self, cx: &mut VisualTestContext, n: u64) {
        wait(cx, |cx| {
            cx.update(|_, cx| {
                Store::global(cx)
                    .unwrap()
                    .read(cx)
                    .client()
                    .seq(&Topic::Briefings)
                    == Some(n)
            })
        });
    }
}
fn morning() -> Value {
    json!({"kind":"morning","at":"2026-12-15T08:45:00Z"})
}
fn readonly(fake: &FakeDaemon) {
    fake.set_hello(
        Response::ok(
            1,
            &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":["read"]}),
        )
        .unwrap(),
    );
}

#[gpui::test]
fn one_get_one_deliberate_seen_and_no_repeat(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(SEEN));
    r.open(cx);
    assert_eq!(r.requests(GET)[0].params, json!({"kind":"morning"}));
    r.push(41, json!({"due":morning()}));
    r.until_seq(cx, 41);
    key(cx, "enter", true);
    assert!(r.requests(SEEN).is_empty());
    key(cx, "enter", false);
    wait(cx, |_| !r.requests(SEEN).is_empty());
    key(cx, "enter", false);
    click(cx, "briefing-finish");
    r.push(42, json!({}));
    r.push(43, json!({"due":morning()}));
    r.until_seq(cx, 43);
    assert!(!r.opened(cx));
    assert_eq!(r.requests(GET).len(), 1);
    assert_eq!(r.requests(SEEN).len(), 1);
    assert_eq!(r.requests(SEEN)[0].params, morning());
}

#[gpui::test]
fn escape_does_not_acknowledge_even_on_reconnect(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.open(cx);
    key(cx, "escape", false);
    assert!(!r.opened(cx));
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| review(cx).is_none()));
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| cx.update(|_, cx| review(cx).is_some()));
    assert_eq!(r.requests(GET).len(), 1);
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn no_historical_or_read_only_acknowledgement(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, readonly);
    r.open(cx);
    click(cx, "briefing-finish");
    assert!(!r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_get_for_a_previous_day_never_shows_or_marks_its_contents(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut old = golden();
        old["at"] = json!("2026-12-14T08:45:00Z");
        f.answer_with(GET, Response::ok(0, &old).unwrap());
    });
    r.start(cx);
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, _| s.briefing.failed.is_some())
    });
    assert!(!r.opened(cx));
    r.fake.answer_with(GET, Response::ok(0, &golden()).unwrap());
    cx.deactivate_window();
    cx.run_until_parked();
    cx.update(|w, _| w.activate_window());
    wait(cx, |cx| cx.debug_bounds("briefing-row-0-0").is_some());
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_held_read_cannot_cross_a_gap_even_for_the_same_occurrence(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.start(cx);
    wait(cx, |_| r.requests(GET).len() == 1);
    let first = r.requests(GET)[0].id;
    r.push(42, json!({}));
    wait(cx, |_| r.requests(GET).len() == 2);
    r.send(json!({"id":first,"result":golden()}));
    r.push(41, json!({"due":morning()}));
    r.until_seq(cx, 41);
    assert!(!r.opened(cx));
    r.send(json!({"id":r.requests(GET)[1].id,"result":golden()}));
    wait(cx, |cx| r.opened(cx));
    r.push(42, json!({}));
    r.until_seq(cx, 42);
    assert!(!r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn catching_up_replaces_coverage_in_place_and_retires_old_controls(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.open(cx);
    assert!(cx.debug_bounds("briefing-row-4-0").is_some());
    let old = r.shell.read_with(cx, |s, _| s.briefing.serial);
    let mut caught = golden();
    caught["gaps"] = json!({});
    r.fake.answer_with(GET, Response::ok(0, &caught).unwrap());
    r.fake
        .send(&r.fake.goldens().pushes("coverage")[0])
        .unwrap();
    wait(cx, |cx| cx.debug_bounds("briefing-row-4-0").is_none());
    cx.update(|w, cx| {
        r.shell
            .update(cx, |s, cx| s.act(old, Action::Finish, w, cx))
    });
    assert!(r.opened(cx));
    assert_eq!(r.requests(GET).len(), 2);
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_due_briefing_waits_for_the_palette_to_close(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    assert!(cx.debug_bounds("palette").is_some());
    r.start(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(r.requests(GET).is_empty());
    assert!(cx.debug_bounds("palette").is_some());
    key(cx, "escape", false);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn focus_menu_and_dialog_take_priority(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-shift-f"
    } else {
        "ctrl-shift-f"
    });
    assert!(cx.debug_bounds("focus-menu").is_some());
    r.start(cx);
    assert!(r.requests(GET).is_empty());
    key(cx, "escape", false);
    cx.update(|w, cx| {
        w.open_dialog(cx, |d, _, _| d.child("Review"));
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(r.requests(GET).is_empty());
    cx.update(|w, cx| w.close_dialog(cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn needs_you_navigates_by_exact_id_and_never_marks_seen(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.open(cx);
    click(cx, "briefing-row-0-0");
    assert!(!r.opened(cx));
    assert!(r.shell.read_with(
        cx,
        |s, cx| matches!(s.inbox.read(cx).selected(),Some(id) if id.as_str()==FIRST)
    ));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn missing_decision_stays_on_the_sheet_without_a_substitute(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut p = golden();
        p["needs_you"]["rows"][0]["proposal"]["id"] = json!("prop_01JFP000000000000000000099");
        f.answer_with(GET, Response::ok(0, &p).unwrap());
    });
    r.open(cx);
    click(cx, "briefing-row-0-0");
    assert!(r.shell.read_with(cx, |s, _| {
        s.briefing.sheet.as_ref().unwrap().error.is_some()
    }));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn workstream_navigation_uses_only_its_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.open(cx);
    click(cx, "briefing-row-1-0");
    wait(cx, |_| !r.requests("workstreams.get").is_empty());
    assert_eq!(r.requests("workstreams.get")[0].params["id"], PAY);
    assert!(!r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn evening_expands_four_and_acknowledges_its_own_time(cx: &mut TestAppContext) {
    let due = json!({"kind":"end_of_day","at":"2026-12-15T17:30:00Z"});
    let (r, cx) = rig(cx, |f| {
        let row = golden()["needs_you"]["rows"][0]["proposal"].clone();
        let reply = json!({"kind":"end_of_day","at":due["at"],"since":morning()["at"],"done":{"rows":vec![row;6],"more":u32::MAX}});
        f.answer_with(GET, Response::ok(0, &reply).unwrap());
        let slot = due.clone();
        f.handle("subscribe", move |q| {
            if q.params["topic"] != "briefings" {
                return None;
            }
            Some((
                Response::ok(
                    q.id,
                    &json!({"topic":"briefings","seq":40,"snapshot":{"due":slot}}),
                )
                .unwrap(),
                vec![],
            ))
        });
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    r.open(cx);
    assert!(cx.debug_bounds("briefing-finish").unwrap().bottom() < px(680.));
    assert!(cx.debug_bounds("briefing-row-0-4").is_none());
    click(cx, "briefing-more");
    assert!(cx.debug_bounds("briefing-row-0-5").is_some());
    click(cx, "briefing-finish");
    wait(cx, |cx| !r.opened(cx));
    assert_eq!(r.requests(SEEN)[0].params, due);
}

#[gpui::test]
fn refused_seen_cannot_be_replayed(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(
            SEEN,
            Response::error(0, ApiError::new(ApiErrorCode::Forbidden, "untrusted")),
        )
    });
    r.open(cx);
    click(cx, "briefing-finish");
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, _| {
            s.briefing.sheet.as_ref().is_some_and(|p| p.error.is_some())
        })
    });
    click(cx, "briefing-finish");
    assert!(!r.opened(cx));
    assert_eq!(r.requests(SEEN).len(), 1);
}

#[gpui::test]
fn backward_tab_reveals_the_last_row_above_start(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_resize(size(px(1024.), px(680.)));
    r.open(cx);
    key(cx, "shift-tab", false);
    let row = cx.debug_bounds("briefing-row-4-0").unwrap();
    assert!(
        row.bottom() + px(24.) <= cx.debug_bounds("briefing-finish").unwrap().top(),
        "{row:?}"
    );
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_live_editor_keeps_the_keys_and_no_read_starts(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    let inbox = r.shell.read_with(cx, |s, _| s.inbox.clone());
    cx.update(|_, cx| inbox.update(cx, |v, cx| v.select(FIRST.parse().unwrap(), cx)));
    wait(cx, |cx| {
        inbox.read_with(cx, |v, cx| {
            v.card()
                .is_some_and(|c| c.read(cx).proposal().brief.id.as_str() == FIRST)
        })
    });
    cx.simulate_keystrokes("e end x");
    assert!(inbox.read_with(cx, |v, cx| !v.can_interrupt(cx)));
    r.start(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(r.requests(GET).is_empty());
    assert!(r.requests("proposals.save_draft").is_empty());
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_lost_seen_result_is_never_retried_with_a_new_hello(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(SEEN));
    r.open(cx);
    click(cx, "briefing-finish");
    wait(cx, |_| !r.requests(SEEN).is_empty());
    readonly(&r.fake);
    r.fake.hang_up();
    wait(cx, |cx| !r.opened(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| {
        cx.update(|_, cx| review(cx).is_some_and(|r| !r.decide))
    });
    assert_eq!(r.requests(SEEN).len(), 1);
    assert_eq!(r.requests(GET).len(), 1);
}

#[gpui::test]
fn an_ask_opens_its_own_session_and_question_without_answering(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let ask = f.goldens().snapshot("inbox").unwrap().snapshot["asks"][0].clone();
        let mut p = golden();
        p["needs_you"]["rows"] = json!([{"type":"ask","ask":ask}]);
        f.answer_with(GET, Response::ok(0, &p).unwrap());
    });
    r.open(cx);
    click(cx, "briefing-row-0-0");
    assert!(!r.opened(cx));
    assert!(cx.debug_bounds("allow-once").is_some());
    assert!(r.requests(SEEN).is_empty());
    assert!(
        !r.fake
            .received()
            .iter()
            .any(|q| q.method.starts_with("agents."))
    );
}

#[gpui::test]
fn the_gap_leads_to_its_registered_bridge_only(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    r.open(cx);
    click(cx, "briefing-row-4-0");
    assert!(cx.update(|_,cx|matches!(crate::app::settings_page(cx),Some(crate::settings_window::Page::Bridge(id)) if id.as_str()=="splunk")));
    assert!(!r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn losing_active_window_while_reading_requires_a_new_read(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.start(cx);
    wait(cx, |_| !r.requests(GET).is_empty());
    cx.deactivate_window();
    cx.run_until_parked();
    r.send(json!({"id":r.requests(GET)[0].id,"result":golden()}));
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, _| s.briefing.reading.is_none())
    });
    assert!(!r.opened(cx));
    r.fake.speak(GET);
    cx.update(|w, _| w.activate_window());
    wait(cx, |cx| r.opened(cx));
    assert_eq!(r.requests(GET).len(), 2);
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_gap_does_not_take_settings_out_of_an_autonomy_review(cx: &mut TestAppContext) {
    use crate::settings_window::Page;
    let (r, cx) = rig(cx, |_| {});
    cx.update(|_, cx| {
        crate::app::windows_for_tests(cx);
        crate::app::open_settings(Some(Page::Autonomy), cx);
    });
    wait(cx, |cx| {
        cx.update(|_, cx| crate::app::settings_page(cx) == Some(Page::Autonomy))
    });
    cx.update(|w, _| w.activate_window());
    r.open(cx);
    click(cx, "briefing-row-4-0");
    assert_eq!(
        cx.update(|_, cx| crate::app::settings_page(cx)),
        Some(Page::Autonomy)
    );
    assert!(r.opened(cx));
    assert!(r.shell.read_with(cx, |s, _| {
        s.briefing
            .sheet
            .as_ref()
            .unwrap()
            .error
            .unwrap()
            .contains("Settings")
    }));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_gap_waits_for_the_settings_dialog_to_close(cx: &mut TestAppContext) {
    use crate::settings_window::{Page, SettingsWindow};
    let (r, cx) = rig(cx, |_| {});
    cx.update(|_, cx| {
        crate::app::windows_for_tests(cx);
        crate::app::open_settings(Some(Page::Bridges), cx);
    });
    wait(cx, |cx| {
        cx.update(|_, cx| crate::app::settings_page(cx) == Some(Page::Bridges))
    });
    let settings = cx.update(|w, cx| {
        let handle = cx
            .windows()
            .into_iter()
            .find(|h| h.window_id() != w.window_handle().window_id())
            .unwrap();
        handle
            .update(cx, |_, w, cx| {
                let root = w.root::<gpui_component::Root>().flatten().unwrap();
                let view = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<SettingsWindow>()
                    .ok()
                    .unwrap();
                view.update(cx, |s, cx| s.open_add(w, cx));
            })
            .unwrap();
        w.activate_window();
        handle
    });
    r.open(cx);
    click(cx, "briefing-row-4-0");
    assert!(r.opened(cx));
    cx.update(|w, cx| {
        assert_eq!(crate::app::settings_page(cx), Some(Page::Bridges));
        settings
            .update(cx, |_, w, cx| {
                assert!(w.has_active_dialog(cx));
                w.close_dialog(cx);
            })
            .unwrap();
        w.activate_window();
    });
    cx.run_until_parked();
    click(cx, "briefing-row-4-0");
    assert_eq!(
        cx.update(|_, cx| crate::app::settings_page(cx)),
        Some(Page::Bridge("splunk".try_into().unwrap()))
    );
    assert!(!r.opened(cx));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_gap_cannot_open_a_replacement_with_the_same_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    r.open(cx);
    let mut b = cx.update(|_, cx| {
        Store::global(cx)
            .unwrap()
            .read(cx)
            .bridges()
            .iter()
            .find(|b| b.id.as_str() == "splunk")
            .unwrap()
            .clone()
    });
    b.registered_at = "2026-12-15T11:23:00Z".parse().unwrap();
    r.send(json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Bridges)
                == Some(413)
        })
    });
    click(cx, "briefing-row-4-0");
    assert!(cx.update(|_, cx| crate::app::settings_page(cx).is_none()));
    assert!(r.shell.read_with(cx, |s, _| {
        s.briefing.sheet.as_ref().unwrap().error.is_some()
    }));
    assert!(r.requests(SEEN).is_empty());
}

#[gpui::test]
fn a_dismissed_sheet_cannot_finish_opening_a_bridge(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    r.open(cx);
    cx.update(|w, cx| {
        r.shell.update(cx, |s, cx| {
            let action = Action::Bridge(
                "splunk".try_into().unwrap(),
                "2026-12-03T16:40:00Z".parse().unwrap(),
            );
            s.act(s.briefing.serial, action, w, cx);
            assert!(s.briefing.sheet.as_ref().unwrap().opening_bridge);
            s.dismiss_briefing(w, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| crate::app::settings_page(cx).is_none()));
    assert!(r.requests(SEEN).is_empty());
}

/// Enter or Space on a row acts once: its key, not also GPUI's click on the release. A row
/// that stays (its decision is gone) shows the act count.
#[gpui::test]
fn a_row_acts_once_per_press(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut p = golden();
        p["needs_you"]["rows"][0]["proposal"]["id"] = json!("prop_01JFP000000000000000000099");
        f.answer_with(GET, Response::ok(0, &p).unwrap());
    });
    r.open(cx);
    let row = r
        .shell
        .read_with(cx, |s, _| {
            let sheet = s.briefing.sheet.as_ref().unwrap();
            sheet.page.focus.borrow().get("briefing-row-0-0").cloned()
        })
        .unwrap();
    cx.update(|w, cx| row.focus(w, cx));
    cx.run_until_parked();
    let acts = |cx: &mut VisualTestContext| r.shell.read_with(cx, |s, _| s.briefing.acts);
    for (n, k) in [(1, "enter"), (2, "space")] {
        key(cx, k, false);
        assert_eq!(acts(cx), n, "{k}");
        assert!(r.shell.read_with(cx, |s, _| {
            s.briefing.sheet.as_ref().unwrap().error.is_some()
        }));
    }
    // A held key still acts on nothing.
    key(cx, "enter", true);
    assert_eq!(acts(cx), 2);
    assert!(r.requests(SEEN).is_empty());
}
