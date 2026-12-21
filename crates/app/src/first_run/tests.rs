use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle, tests::until},
    },
    app,
    clock::Clock,
    keys,
    settings_window::Page,
    theme,
};
use armageddon_proto::local_api::wire::{Response, encode_line};
use gpui::{TestAppContext, VisualTestContext, px, size};
use gpui_component::{Root, WindowExt as _};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Rig {
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
    store: Entity<Store>,
    setup: Entity<Setup>,
    shell: Entity<crate::shell::Shell>,
}

fn rules() -> Value {
    let mut example: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/methods/autonomy.get.json"
    ))
    .unwrap();
    let mut rules = example["response"]["result"].take();
    rules["revision"] = json!("r1");
    rules
}

fn status(old: bool, done: bool) -> Value {
    let mut example: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/methods/status.json"
    ))
    .unwrap();
    let mut status = example["response"]["result"].take();
    if !old {
        status["events"] = json!(0);
        status["bridges"]["total"] = json!(0);
    }
    if done {
        status["first_run_done_at"] = json!("2026-12-15T11:20:00Z");
    }
    status
}

impl Rig {
    fn open(
        cx: &mut TestAppContext,
        old: bool,
        configure: impl FnOnce(&FakeDaemon),
    ) -> (Self, &mut VisualTestContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let bridges = if old {
            fake.goldens().snapshot("bridges").unwrap().snapshot.clone()
        } else {
            json!([])
        };
        fake.answer_with(
            "bridges.list",
            Response::ok(0, &json!({"bridges":bridges})).unwrap(),
        );
        fake.handle("subscribe", move |r| {
            if r.params["topic"] != "bridges" {
                return None;
            }
            Some((
                Response::ok(
                    r.id,
                    &json!({"topic":"bridges","seq":412,"snapshot":bridges}),
                )
                .ok()?,
                vec![],
            ))
        });
        fake.answer_with("status", Response::ok(0, &status(old, false)).unwrap());
        let levels = if old {
            rules()
        } else {
            json!({"kinds":[],"overrides":[],"revision":"r1"})
        };
        fake.answer_with("autonomy.get", Response::ok(0, &levels).unwrap());
        configure(&fake);
        let store = cx.update(|cx| {
            gpui_component::init(cx);
            theme::init(cx).unwrap();
            keys::bind(cx);
            cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
            let config = Config {
                socket: Ok(fake.path().to_owned()),
                cache: None,
                binary: None,
                backoff: vec![Duration::from_secs(1)],
                start_patience: Duration::from_secs(10),
                starter: Arc::new(|| panic!("no service")),
            };
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store.clone()));
            app::windows_for_tests(cx);
            install(cx);
            assert!(!active(cx));
            store
        });
        let mut shell_view = None;
        let (_, v) = cx.add_window_view(|w, cx| {
            let shell = app::main_shell(Default::default(), w, cx);
            shell_view = Some(shell.clone());
            Root::new(shell, w, cx)
        });
        let setup = v.update(|_, cx| {
            cx.global::<Gate>()
                .current
                .as_ref()
                .unwrap()
                .upgrade()
                .unwrap()
        });
        v.simulate_resize(size(px(1024.), px(680.)));
        (
            Self {
                fake,
                _dir: dir,
                store,
                setup,
                shell: shell_view.unwrap(),
            },
            v,
        )
    }

    async fn expect(&self, cx: &mut TestAppContext, expected: Step) {
        until(&self.store, cx, Store::has_bridges_snapshot).await;
        let (tx, rx) = flume::unbounded();
        let _watch = cx.update(|cx| {
            cx.observe(&self.setup, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            let (step, busy, message) = self
                .setup
                .read_with(cx, |s, _| (s.step, s.task.is_some(), s.message));
            if !busy {
                assert_eq!(step, expected, "{message:?}");
                assert_eq!(cx.update(|cx| active(cx)), step != Step::Done);
                return;
            }
            rx.recv_async().await.unwrap();
        }
    }

    fn writes(&self) -> usize {
        let requests = self.fake.received();
        assert!(
            requests
                .iter()
                .all(|r| !r.method.starts_with("autonomy.") || r.method == "autonomy.get")
        );
        assert!(!requests.iter().any(|r| r.method == "bridges.register"));
        requests
            .iter()
            .filter(|r| r.method == "first_run.done")
            .count()
    }
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let center = cx.debug_bounds(id).unwrap().center();
    cx.simulate_click(center, Default::default());
    cx.run_until_parked();
}

#[gpui::test]
async fn add_later_and_open_inbox_marks_once_after_review(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, false, |fake| {
        let marked = Arc::new(AtomicBool::new(false));
        let read = marked.clone();
        fake.handle("status", move |r| {
            Some((
                Response::ok(r.id, &status(false, read.load(Ordering::SeqCst))).ok()?,
                vec![],
            ))
        });
        fake.handle("first_run.done", move |r| {
            marked.store(true, Ordering::SeqCst);
            Some((Response::ok(r.id, &json!({})).ok()?, vec![]))
        });
    });
    rig.expect(cx, Step::Welcome).await;
    assert!(cx.debug_bounds("Welcome to Armageddon").is_some());
    cx.simulate_keystrokes("enter");
    rig.expect(cx, Step::Bridges).await;
    click(cx, "setup-other");
    rig.expect(cx, Step::Review).await;
    assert!(cx.debug_bounds("You approve every action").is_some());
    assert!(cx.debug_bounds("setup-preview").is_some());
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    rig.expect(cx, Step::Review).await;
    assert_eq!(rig.writes(), 0);
    click(cx, "setup-next");
    rig.expect(cx, Step::Ready).await;
    assert_eq!(rig.writes(), 0);
    cx.simulate_keystrokes("enter enter");
    rig.expect(cx, Step::Done).await;
    assert_eq!(rig.writes(), 1);
    assert!(cx.debug_bounds("setup-column").is_none());
    assert!(cx.update(|_, cx| open(cx).is_none()));
}

#[gpui::test]
async fn add_opens_the_existing_bridge_dialog_and_a_push_updates_the_page(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, false, |_| {});
    rig.expect(cx, Step::Welcome).await;
    click(cx, "setup-next");
    click(cx, "setup-add");
    assert_eq!(
        cx.update(|_, cx| app::settings_page(cx)),
        Some(Page::Bridges)
    );
    let settings = cx.update(|w, cx| {
        cx.windows()
            .into_iter()
            .find(|h| h.window_id() != w.window_handle().window_id())
            .unwrap()
    });
    assert!(
        cx.update_window(settings, |_, w, cx| w.has_active_dialog(cx))
            .unwrap()
    );
    let bridge = &rig.fake.goldens().snapshot("bridges").unwrap().snapshot[0];
    rig.fake
        .send(
            &encode_line(
                &json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":bridge}}),
            )
            .unwrap(),
        )
        .unwrap();
    until(&rig.store, cx, |s| s.bridges().len() == 1).await;
    rig.expect(cx, Step::Bridges).await;
    assert!(cx.debug_bounds("Connected").is_some());
    let mut stopped = bridge.clone();
    stopped["status"]["state"] = json!("stopped");
    rig.fake
        .send(
            &encode_line(
                &json!({"topic":"bridges","seq":414,"data":{"change":"changed","bridge":stopped}}),
            )
            .unwrap(),
        )
        .unwrap();
    until(&rig.store, cx, |s| {
        matches!(
            s.bridges()[0].status,
            armageddon_proto::local_api::BridgeStatus::Stopped { .. }
        )
    })
    .await;
    assert!(cx.debug_bounds("Connected").is_none());
    assert!(cx.debug_bounds("Stopped").is_some());
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn returning_users_keep_their_levels_and_a_change_invalidates_confirmation(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    assert!(cx.debug_bounds("Welcome back").is_some());
    click(cx, "setup-next");
    rig.expect(cx, Step::Review).await;
    assert!(cx.debug_bounds("Your automation settings").is_some());
    rig.setup.read_with(cx, |s, _| {
        let review = s.review.as_ref().unwrap();
        let rows = &review.rows;
        assert_eq!(
            rows.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(),
            [
                "Ask",
                "Ask",
                "Countdown 30 s",
                "Ask",
                "Never",
                "Always allow",
            ]
        );
    });
    cx.simulate_keystrokes("end");
    assert!(rig.setup.read_with(cx, |s, _| s.scroll.offset().y < px(0.)));
    let mut changed = rules();
    changed["revision"] = json!("replaced");
    rig.fake
        .answer_with("autonomy.get", Response::ok(0, &changed).unwrap());
    click(cx, "setup-next");
    rig.expect(cx, Step::Problem).await;
    assert_eq!(rig.setup.read_with(cx, |s, _| s.message), Some(CHANGED));
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn completed_setup_skips_all_steps_even_on_read_only(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |fake| {
        read_only(fake);
        fake.answer_with("status", Response::ok(0, &status(true, true)).unwrap());
    });
    rig.expect(cx, Step::Done).await;
    assert_eq!(rig.writes(), 0);
}

fn read_only(fake: &FakeDaemon) {
    fake.set_hello(
        Response::ok(
            0,
            &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":["read","operate"]}),
        )
        .unwrap(),
    );
}

#[gpui::test]
async fn no_decide_allows_manual_entry_without_a_write(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, false, read_only);
    rig.expect(cx, Step::Problem).await;
    click(cx, "setup-other");
    rig.expect(cx, Step::Done).await;
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn an_ack_without_a_timestamp_does_not_finish_or_retry(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    click(cx, "setup-next");
    rig.expect(cx, Step::Review).await;
    click(cx, "setup-next");
    rig.expect(cx, Step::Ready).await;
    click(cx, "setup-next");
    rig.expect(cx, Step::Problem).await;
    assert_eq!(rig.setup.read_with(cx, |s, _| s.message), Some(UNCERTAIN));
    assert_eq!(rig.writes(), 1);
}

#[gpui::test]
async fn a_timed_out_read_cannot_replace_a_later_page(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    rig.fake.silence("status");
    click(cx, "setup-next");
    assert!(rig.fake.wait_for("status", 2));
    cx.executor().advance_clock(Duration::from_secs(8));
    cx.run_until_parked();
    assert_eq!(rig.setup.read_with(cx, |s, _| s.step), Step::Problem);
    let id = rig
        .fake
        .received()
        .iter()
        .rev()
        .find(|r| r.method == "status")
        .unwrap()
        .id;
    rig.fake.speak("status");
    rig.fake
        .send(&encode_line(&Response::ok(id, &status(true, true)).unwrap()).unwrap())
        .unwrap();
    click(cx, "setup-next");
    rig.expect(cx, Step::Bridges).await;
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn lost_reply_is_reconciled_on_the_next_hello_without_another_write(cx: &mut TestAppContext) {
    let (tx, rx) = flume::bounded(1);
    let (rig, cx) = Rig::open(cx, true, |fake| {
        fake.silence("first_run.done");
        fake.handle("first_run.done", move |_| {
            let _ = tx.try_send(());
            None
        });
    });
    rig.expect(cx, Step::Bridges).await;
    let first = rig.setup.read_with(cx, |s, _| s.connection.unwrap());
    assert!(cx.update(|_, cx| can_add(first, cx)));
    assert!(!cx.update(|_, cx| app::notice_open(
        crate::notifications::Destination::Bridge("slack".try_into().unwrap()),
        |_| true,
        cx
    )));
    click(cx, "setup-next");
    rig.expect(cx, Step::Review).await;
    assert!(!cx.update(|_, cx| can_add(first, cx)));
    click(cx, "setup-next");
    rig.expect(cx, Step::Ready).await;
    click(cx, "setup-next");
    rx.recv_async().await.unwrap();
    rig.fake
        .answer_with("status", Response::ok(0, &status(true, true)).unwrap());
    rig.fake.hang_up();
    until(&rig.store, cx, |s| s.client().offline()).await;
    assert_eq!(rig.setup.read_with(cx, |s, _| s.step), Step::Offline);
    cx.executor().advance_clock(Duration::from_secs(1));
    rig.expect(cx, Step::Done).await;
    assert_ne!(rig.setup.read_with(cx, |s, _| s.connection), Some(first));
    assert_eq!(rig.writes(), 1);
}

#[gpui::test]
async fn replacement_during_the_final_check_cancels_it(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    click(cx, "setup-next");
    rig.expect(cx, Step::Review).await;
    rig.fake.silence("status");
    click(cx, "setup-next");
    assert!(rig.fake.wait_for("status", 3));
    let mut bridge = rig.fake.goldens().snapshot("bridges").unwrap().snapshot[0].clone();
    bridge["registered_at"] = json!("2026-12-15T11:23:00Z");
    rig.fake
        .send(
            &encode_line(
                &json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":bridge}}),
            )
            .unwrap(),
        )
        .unwrap();
    until(&rig.store, cx, |s| {
        serde_json::to_value(&s.bridges()[0]).unwrap()["registered_at"] == bridge["registered_at"]
    })
    .await;
    assert_eq!(rig.setup.read_with(cx, |s, _| s.message), Some(CHANGED));
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn offline_setup_defers_to_cancel_and_allows_manual_use(cx: &mut TestAppContext) {
    use crate::api::start::{Operation, Outcome};
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = flume::unbounded();
    cx.executor().allow_parking();
    let store = cx.update(|cx| {
        gpui_component::init(cx);
        theme::init(cx).unwrap();
        keys::bind(cx);
        let config = Config {
            socket: Ok(dir.path().join("missing.sock")),
            cache: None,
            binary: None,
            backoff: vec![Duration::from_secs(3600)],
            start_patience: Duration::from_secs(10),
            starter: Arc::new(|| panic!("no fallback")),
        };
        let manager = Arc::new(move |op, _| {
            tx.send(op).unwrap();
            Outcome::Setup
        });
        let store = cx.new(|cx| Store::with_service(config, Some(manager), cx));
        cx.set_global(StoreHandle(store.clone()));
        app::windows_for_tests(cx);
        install(cx);
        store
    });
    until(&store, cx, |s| s.setup_offer().is_some()).await;
    assert_eq!(rx.try_recv(), Ok(Operation::Start));
    let (_, v) = cx.add_window_view(|w, cx| {
        let shell = app::main_shell(Default::default(), w, cx);
        Root::new(shell, w, cx)
    });
    v.run_until_parked();
    click(v, "setup-next");
    assert!(v.update(|w, cx| w.has_active_dialog(cx)));
    v.simulate_keystrokes("enter");
    assert!(!v.update(|w, cx| w.has_active_dialog(cx)));
    assert!(v.update(|_, cx| active(cx)));
    click(v, "setup-other");
    assert!(!v.update(|_, cx| active(cx)));
    assert!(rx.is_empty());
}

#[gpui::test]
async fn a_pending_settings_open_preserves_autonomy_during_first_run(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    let connection = rig.setup.read_with(cx, |s, _| s.connection.unwrap());
    let before = cx.update(|_, cx| {
        let before = cx.windows().len();
        app::open_settings(Some(Page::Autonomy), cx);
        app::first_bridge(connection, None, cx);
        before
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(app::settings_page(cx), Some(Page::Autonomy));
        assert_eq!(cx.windows().len(), before + 1);
    });
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn a_delayed_new_workstream_command_cannot_interrupt_setup(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    until(&rig.store, cx, |s| {
        s.client()
            .has_snapshot(&armageddon_proto::local_api::Topic::Workstreams)
    })
    .await;
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    cx.update(|w, cx| rig.shell.update(cx, |s, cx| s.new_workstream(w, cx)));
    cx.run_until_parked();
    assert!(!cx.update(|w, cx| w.has_active_dialog(cx)));
    assert!(cx.debug_bounds("setup-column").is_some());
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn add_leaves_an_existing_settings_page_alone(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, true, |_| {});
    rig.expect(cx, Step::Bridges).await;
    cx.update(|_, cx| app::open_settings(Some(Page::Autonomy), cx));
    cx.run_until_parked();
    click(cx, "jira");
    assert_eq!(
        cx.update(|_, cx| app::settings_page(cx)),
        Some(Page::Autonomy)
    );
    cx.simulate_keystrokes("end");
    click(cx, "setup-add");
    assert_eq!(
        cx.update(|_, cx| app::settings_page(cx)),
        Some(Page::Autonomy)
    );
    assert!(rig.setup.read_with(cx, |s, _| s.message.is_some()));
    assert_eq!(rig.writes(), 0);
}

#[gpui::test]
async fn first_tool_and_review_navigation_never_enable_a_bridge(cx: &mut TestAppContext) {
    let (rig, cx) = Rig::open(cx, false, |_| {});
    rig.expect(cx, Step::Welcome).await;
    click(cx, "setup-next");
    rig.expect(cx, Step::Bridges).await;
    for builtin in armageddon_proto::local_api::BuiltinBridge::ALL {
        assert!(cx.debug_bounds(builtin.as_str()).is_some());
    }
    click(cx, "setup-next");
    rig.expect(cx, Step::Review).await;
    click(cx, "setup-other");
    rig.expect(cx, Step::Bridges).await;
    click(cx, "jira");
    assert_eq!(
        cx.update(|_, cx| app::settings_page(cx)),
        Some(Page::NativeBridge(
            armageddon_proto::local_api::BuiltinBridge::Jira
        ))
    );
    assert_eq!(rig.writes(), 0);
}
