use super::*;
use crate::{
    api::{
        fake::{FakeDaemon, Goldens},
        store::{Config, StoreHandle},
    },
    app,
    clock::Clock,
    inbox::{group_fixtures, list::RowId},
    keys,
    settings_window::Page,
    shell::Shell,
    theme,
};
use armageddon_proto::local_api::{
    Notice, NoticeKind, Topic,
    proposals::{ApproveWorkstream, ProposalBrief, ProposalState, What},
    wire::{Push, Response, encode_line},
};
use gpui::{AnyWindowHandle, TestAppContext, VisualTestContext};
use gpui_component::Root;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct Recorder {
    behind: Cell<bool>,
    bells: RefCell<Vec<WindowId>>,
    banners: RefCell<Vec<(String, String, bool)>>,
}
impl Output for Rc<Recorder> {
    fn foreground(&self, w: &Window) -> bool {
        !self.behind.get() && w.is_window_active()
    }
    fn bell(&self, w: &mut Window) {
        self.bells.borrow_mut().push(w.window_handle().window_id());
    }
    fn banner(&self, title: &str, body: &str, sound: bool) {
        self.banners
            .borrow_mut()
            .push((title.into(), body.into(), sound));
    }
}

fn notice(n: usize) -> Notice {
    let p: Push =
        serde_json::from_slice(&Goldens::repo().unwrap().pushes("notifications")[n]).unwrap();
    serde_json::from_value(p.data).unwrap()
}

fn data(n: usize) -> Value {
    serde_json::to_value(notice(n)).unwrap()
}

#[test]
fn words_leave_inputs_and_secrets_out_of_both_surfaces() {
    let mut question = data(0);
    question["ask"]["what"] = json!({"ask":"question","question":"private"});
    let mut command = data(0);
    command["ask"]["what"]["call"] = json!({"call":"bash","command":"private"});
    let mut reply = data(3);
    reply["proposal"]["place"]["label"] = json!("#private\nApprove");
    reply["proposal"]["what"]["gist"] = json!({"text":"private"});
    for (payload, title) in [
        (question, "An agent has a question"),
        (command, "Permission needed"),
        (reply, "Reply posted"),
    ] {
        let words = words::words(&serde_json::from_value(payload).unwrap(), &[]);
        assert_eq!(words.title, title);
        assert_eq!(words.line, title);
        assert!(!words.body.contains("private"));
    }
    let words = words::words(&notice(3), &[]);
    assert_eq!(words.line, "Reply posted in #team-payments");
    assert_eq!(words.title, "Reply posted");
    assert!(!words.body.contains("#team-payments"));
}

#[test]
fn unknown_third_party_bridge_uses_hello_display_name_in_notifications() {
    let linear: armageddon_proto::local_api::Bridge = serde_json::from_value(json!({
        "id": "linear-work",
        "name": "linear-work",
        "mode": { "mode": "url", "base_url": "http://127.0.0.1:9999" },
        "enabled": true,
        "registered_at": "2026-12-15T09:00:00Z",
        "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
        "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
        "hello": {
            "at": "2026-12-15T09:00:00Z",
            "protocol": "1.0",
            "name": "linear-bridge",
            "version": "1.0.0",
            "display_name": "Linear",
            "icon": "layers",
            "system": "linear",
            "scopes": [],
            "event_kinds": [],
            "action_kinds": [],
            "request_kinds": [],
            "has_settings": false
        }
    }))
    .unwrap();
    let bridges = [linear];

    // Bridge permission ask uses hello.display_name and kind generically.
    let mut asked = data(0);
    asked["ask"]["what"]["call"]["bridge"] = json!("linear-work");
    asked["ask"]["what"]["call"]["kind"] = json!("query");
    let w = words::words(&serde_json::from_value(asked).unwrap(), &bridges);
    assert_eq!(w.title, "Allow a Linear query?");

    // Health notices (behind and recovered) use hello.display_name generically.
    let mut behind = data(4);
    behind["bridge"] = json!("linear-work");
    behind["what"] = json!("behind");
    let w = words::words(&serde_json::from_value(behind.clone()).unwrap(), &bridges);
    assert_eq!(w.title, "Linear is behind");

    behind["what"] = json!("recovered");
    let w = words::words(&serde_json::from_value(behind).unwrap(), &bridges);
    assert_eq!(w.title, "Linear caught up");
}

struct Rig {
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
    store: Entity<Store>,
    center: Entity<Center>,
    sink: Rc<Recorder>,
    main: AnyWindowHandle,
    shell: Entity<Shell>,
    seq: Cell<u64>,
}

impl Rig {
    async fn new(cx: &mut TestAppContext) -> Self {
        Self::with_fake(cx, |_| {}).await
    }

    async fn with_fake(cx: &mut TestAppContext, setup: impl FnOnce(&FakeDaemon)) -> Self {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        // The example snapshot has a morning sheet due. Hold it while
        // testing View in the Inbox, including custom group snapshots.
        fake.silence("briefings.get");
        setup(&fake);
        let sink = Rc::new(Recorder::default());
        let (store, center) = cx.update(|cx| {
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
                starter: std::sync::Arc::new(|| panic!("no external daemon")),
            };
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store.clone()));
            app::windows_for_tests(cx);
            attach(Box::new(sink.clone()), cx);
            app::reopen_main(cx);
            (store, cx.global::<Owner>().0.clone())
        });
        cx.run_until_parked();
        let main = cx.update(|cx| cx.windows()[0]);
        let shell = cx
            .update_window(main, |_, w, cx| {
                w.activate_window();
                w.root::<Root>()
                    .flatten()
                    .unwrap()
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Shell>()
                    .ok()
                    .unwrap()
            })
            .unwrap();
        let rig = Self {
            fake,
            _dir: dir,
            store,
            center,
            sink,
            main,
            shell,
            seq: Cell::new(61),
        };
        rig.ready(cx).await;
        rig
    }

    async fn until(&self, cx: &mut TestAppContext, done: impl Fn(&Store) -> bool) {
        let (tx, rx) = flume::unbounded();
        let _changes = cx.update(|cx| {
            cx.observe(&self.store, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            if self.store.read_with(cx, |s, _| done(s)) {
                return;
            }
            rx.recv_async().await.unwrap();
        }
    }
    async fn ready(&self, cx: &mut TestAppContext) {
        self.until(cx, |s| {
            s.has_bridges_snapshot()
                && s.has_inbox_snapshot()
                && s.client().has_snapshot(&Topic::Notifications)
        })
        .await
    }
    fn emit(&self, n: Notice, cx: &mut TestAppContext) {
        self.seq.set(self.seq.get() + 1);
        self.store.update(cx, |s, cx| {
            cx.emit(Notification {
                connection: s.client().connection().unwrap(),
                seq: self.seq.get(),
                notice: n,
            })
        });
        cx.run_until_parked();
    }
    fn current(&self, cx: &mut TestAppContext) -> Option<Key> {
        self.center
            .read_with(cx, |c, _| c.current.as_ref().map(|t| t.key))
    }
    fn selection(&self, cx: &mut TestAppContext) -> Option<RowId> {
        self.shell
            .read_with(cx, |s, cx| s.inbox().read(cx).notice_selection().cloned())
    }
    fn focus_view(&self, window: AnyWindowHandle, cx: &mut TestAppContext) {
        let focus = self
            .center
            .read_with(cx, |c, _| c.current.as_ref().unwrap().focus.clone());
        cx.update_window(window, |_, w, cx| focus.focus(w, cx))
            .unwrap();
        cx.run_until_parked();
    }
    fn press(&self, window: AnyWindowHandle, key: &str, cx: &mut TestAppContext) {
        self.focus_view(window, cx);
        cx.simulate_keystrokes(window, key);
        cx.run_until_parked();
    }
    fn settings(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.update(|cx| app::open_settings(Some(Page::Bridges), cx));
        cx.run_until_parked();
        let h = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find(|h| h.window_id() != self.main.window_id())
                .unwrap()
        });
        cx.update_window(h, |_, w, _| w.activate_window()).unwrap();
        cx.run_until_parked();
        h
    }
    fn unavailable(&self, cx: &mut TestAppContext) -> bool {
        self.center
            .read_with(cx, |c, _| c.current.as_ref().is_some_and(|t| t.unavailable))
    }
}

#[gpui::test]
async fn banners_only_behind_and_one_bell_in_front(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let first = rig.selection(cx);
    for behind in [true, false] {
        rig.sink.behind.set(behind);
        for show in [Show::InApp, Show::Banner, Show::BannerAndSound] {
            rig.emit(notice(0).shown(show), cx);
            assert_eq!(rig.current(cx).is_none(), behind);
        }
    }
    let title = "Allow a Splunk search?";
    let body = "Investigator is paused until you answer";
    assert_eq!(
        &*rig.sink.banners.borrow(),
        &[
            (title.into(), body.into(), false),
            (title.into(), body.into(), true)
        ]
    );
    assert_eq!(&*rig.sink.bells.borrow(), &[rig.main.window_id()]);
    assert_eq!(rig.selection(cx), first);
    let settings = rig.settings(cx);
    assert!(rig.current(cx).is_none());
    rig.emit(notice(0).shown(Show::BannerAndSound), cx);
    assert_eq!(rig.current(cx).unwrap().window, settings.window_id());
    assert_eq!(rig.sink.bells.borrow().len(), 2);
    rig.press(settings, "escape", cx);
    assert!(rig.current(cx).is_none());
    assert_eq!(cx.update(|cx| app::settings_page(cx)), Some(Page::Bridges));
    rig.emit(notice(4), cx);
    cx.update_window(settings, |_, w, _| w.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(rig.current(cx).is_none());
}

#[gpui::test]
async fn socket_burst_expires_and_disconnect_forgets_the_toast(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let mut bytes = rig.fake.goldens().pushes("notifications").concat();
    bytes.extend(&rig.fake.goldens().pushes("bridges")[0]);
    rig.fake.send(&bytes).unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Bridges) == Some(413))
        .await;
    let old = rig.current(cx).unwrap();
    assert_eq!(old.seq, 66);
    cx.executor()
        .advance_clock(LIFETIME - Duration::from_millis(1));
    assert!(rig.current(cx).is_some());
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert!(rig.current(cx).is_none());
    rig.emit(notice(0), cx);
    rig.fake.hang_up();
    rig.until(cx, |s| s.client().offline()).await;
    assert!(rig.current(cx).is_none());
    cx.executor().advance_clock(Duration::from_secs(1));
    rig.ready(cx).await;
    assert!(rig.current(cx).is_none());
    rig.store.update(cx, |_, cx| {
        cx.emit(Notification {
            connection: old.connection,
            seq: 67,
            notice: notice(3),
        })
    });
    cx.run_until_parked();
    assert!(rig.current(cx).is_none());
}

#[gpui::test]
async fn view_belongs_to_one_waiting_ask_and_one_window(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let settings = rig.settings(cx);
    let first = rig.selection(cx);
    let mut wrong = data(0);
    wrong["ask"]["session"] = json!("ses_01JFN0000000000INVESTIGAT2");
    rig.emit(serde_json::from_value(wrong).unwrap(), cx);
    rig.press(settings, "enter", cx);
    assert!(rig.unavailable(cx));
    assert_eq!(rig.selection(cx), first);
    rig.emit(notice(1), cx);
    let old = rig.current(cx).unwrap();
    rig.emit(notice(0), cx);
    rig.center.update(cx, |c, cx| {
        c.view(old, cx);
        c.dismiss(old, cx)
    });
    assert_eq!(rig.selection(cx), first);
    rig.press(settings, "space", cx);
    let Notice::Asked { ask, .. } = notice(0) else {
        panic!("unexpected notification fixture")
    };
    assert_eq!(rig.selection(cx), Some(RowId::Ask(ask.session, ask.id)));
    assert!(rig.current(cx).is_none());
    assert!(
        !rig.fake
            .received()
            .iter()
            .any(|r| r.method.contains("answer") || r.method.contains("approve"))
    );
}

#[gpui::test]
async fn a_notice_leaves_the_due_briefing_in_front(cx: &mut TestAppContext) {
    let rig = Rig::with_fake(cx, |f| f.speak("briefings.get")).await;
    rig.until(cx, |s| s.client().has_snapshot(&Topic::Briefings))
        .await;
    assert!(rig.fake.wait_for("briefings.get", 1));
    // Observe a later push on the same socket before checking the modal.
    rig.fake
        .send(&rig.fake.goldens().pushes("bridges")[0])
        .unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Bridges) == Some(413))
        .await;
    let focus = cx
        .update_window(rig.main, |_, w, cx| {
            assert!(w.has_active_dialog(cx));
            w.focused(cx).unwrap()
        })
        .unwrap();
    rig.emit(notice(4), cx);
    assert!(
        cx.update_window(rig.main, |_, w, cx| {
            focus.is_focused(w) && w.has_active_dialog(cx) && overlay(w, cx, 0.).is_none()
        })
        .unwrap()
    );
    assert_eq!(cx.update(|cx| app::settings_page(cx)), None);
    assert!(
        !rig.fake
            .received()
            .iter()
            .any(|r| r.method == "briefings.seen")
    );
}

#[gpui::test]
async fn bridge_view_checks_the_registration_and_settings_page(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    rig.emit(notice(4), cx);
    let mut push: Push = serde_json::from_slice(&rig.fake.goldens().pushes("bridges")[0]).unwrap();
    push.data["bridge"]["registered_at"] = json!("2026-12-15T11:20:00Z");
    rig.fake.send(&encode_line(&push).unwrap()).unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Bridges) == Some(413))
        .await;
    rig.press(rig.main, "enter", cx);
    assert!(rig.unavailable(cx));
    assert_eq!(cx.update(|cx| app::settings_page(cx)), None);
    rig.emit(notice(4), cx);
    rig.press(rig.main, "enter", cx);
    assert_eq!(
        cx.update(|cx| app::settings_page(cx)),
        Some(Page::Bridge("gitlab".try_into().unwrap()))
    );
}

#[gpui::test]
async fn a_proposal_must_still_have_the_notified_revision_state_and_approval(
    cx: &mut TestAppContext,
) {
    let rig = Rig::new(cx).await;
    let mut p: ProposalBrief = rig
        .store
        .read_with(cx, |s, _| s.inbox().unwrap().rows[3].clone());
    let at = p.created_at;
    let id = RowId::Proposal(p.id.clone());
    let mut changed = p.clone();
    let What::Action(a) = &mut changed.what else {
        panic!("unexpected notification fixture")
    };
    a.revision += 1;
    let before = rig.selection(cx);
    rig.emit(Notice::about(NoticeKind::Arrived, at, changed), cx);
    rig.press(rig.main, "enter", cx);
    assert!(rig.unavailable(cx));
    assert_eq!(rig.selection(cx), before);
    rig.emit(Notice::about(NoticeKind::Arrived, at, p.clone()), cx);
    rig.press(rig.main, "enter", cx);
    assert_eq!(rig.selection(cx), Some(id.clone()));
    for (seq, kind) in (5121..).zip([NoticeKind::Failed, NoticeKind::Unknown]) {
        rig.emit(notice(1), cx);
        rig.press(rig.main, "space", cx);
        assert_ne!(rig.selection(cx), Some(id.clone()));
        let mut state = data(3)["proposal"]["state"].clone();
        if kind == NoticeKind::Unknown {
            state = json!({"state":"unknown","since":at,"approval":state["approval"]});
        } else {
            state["state"] = json!("failed");
            state.as_object_mut().unwrap().remove("receipt");
        }
        p.state = serde_json::from_value::<ProposalState>(state.clone()).unwrap();
        let push = Push {
            topic: Topic::Inbox,
            seq,
            data: json!({"change":"row","row":p}),
        };
        rig.fake.send(&encode_line(&push).unwrap()).unwrap();
        rig.until(cx, |s| s.client().seq(&Topic::Inbox) == Some(seq))
            .await;
        let mut wrong = p.clone();
        state["approval"]["idempotency_key"] =
            data(2)["proposal"]["state"]["approval"]["idempotency_key"].clone();
        wrong.state = serde_json::from_value(state).unwrap();
        rig.emit(Notice::about(kind, at, wrong), cx);
        rig.press(rig.main, "enter", cx);
        assert!(rig.unavailable(cx));
        assert_ne!(rig.selection(cx), Some(id.clone()));
        rig.emit(Notice::about(kind, at, p.clone()), cx);
        rig.press(rig.main, "enter", cx);
        assert_eq!(rig.selection(cx), Some(id.clone()));
    }
}

#[gpui::test]
async fn sent_finds_the_exact_approval_on_the_decided_page(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let Notice::About { proposal, .. } = notice(2) else {
        panic!("unexpected notification fixture")
    };
    let id = RowId::Proposal(proposal.id.clone());
    let mut other = data(3)["proposal"].clone();
    other["id"] = json!("prop_01JFP000000000000000000099");
    let page = json!({"rows":[other,proposal]});
    rig.fake.handle("proposals.list", move |r| {
        assert_eq!(r.params["filter"], "decided");
        Some((Response::ok(r.id, &page).unwrap(), vec![]))
    });
    rig.emit(notice(0), cx);
    rig.press(rig.main, "space", cx);
    let pushes = rig.fake.goldens().pushes("inbox");
    rig.fake.send(&pushes[..2].concat()).unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Inbox) == Some(5122))
        .await;
    assert_ne!(rig.selection(cx), Some(id.clone()));
    let mut wrong = data(2);
    wrong["proposal"]["state"]["approval"]["idempotency_key"] =
        data(3)["proposal"]["state"]["approval"]["idempotency_key"].clone();
    let before = rig.selection(cx);
    for (ix, n) in [serde_json::from_value(wrong).unwrap(), notice(2)]
        .into_iter()
        .enumerate()
    {
        let (tx, rx) = flume::unbounded();
        let _sub = cx.update(|cx| {
            cx.observe(&rig.center, move |_, _| {
                let _ = tx.send(());
            })
        });
        rig.emit(n, cx);
        rig.press(rig.main, "enter", cx);
        assert!(rig.fake.wait_for("proposals.list", ix + 1));
        while rig.current(cx).is_some() && !rig.unavailable(cx) {
            rx.recv_async().await.unwrap();
            cx.run_until_parked();
        }
        if ix == 0 {
            assert!(rig.unavailable(cx));
            assert_eq!(rig.selection(cx), before)
        }
    }
    assert_eq!(rig.selection(cx), Some(id));
    assert!(rig.current(cx).is_none());
}

#[gpui::test]
async fn a_notice_neither_steals_focus_nor_leaves_an_open_editor(cx: &mut TestAppContext) {
    use crate::inbox::card::{Card, Size};
    let rig = Rig::new(cx).await;
    let row = crate::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap()
    .api
    .proposals
    .into_iter()
    .find(|p| p.brief.id.as_str().ends_with("001"))
    .unwrap();
    let id = row.brief.id.clone();
    let (card, focus) = cx
        .update_window(rig.main, |_, w, cx| {
            let bridges = rig.store.read(cx).bridges().to_vec();
            let card = cx.new(|cx| Card::new(row, &bridges, Size::Full, cx));
            rig.shell
                .update(cx, |s, cx| s.show_card(id.clone(), card.clone(), cx));
            card.update(cx, |card, cx| card.edit(w, cx));
            (card, w.focused(cx).unwrap())
        })
        .unwrap();
    rig.emit(notice(0), cx);
    assert!(
        cx.update_window(rig.main, |_, w, _| focus.is_focused(w))
            .unwrap()
    );
    rig.press(rig.main, "enter", cx);
    assert!(rig.unavailable(cx));
    assert!(card.read_with(cx, |card, _| card.editing()));
    assert_eq!(rig.selection(cx), Some(RowId::Proposal(id)));
    let settings = rig.settings(cx);
    cx.update_window(settings, |_, w, cx| {
        let view = w
            .root::<Root>()
            .flatten()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<crate::settings_window::SettingsWindow>()
            .ok()
            .unwrap();
        view.update(cx, |view, cx| view.open_add(w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let field = cx
        .update_window(settings, |_, w, cx| w.focused(cx).unwrap())
        .unwrap();
    rig.emit(notice(4), cx);
    assert!(
        cx.update_window(settings, |_, w, cx| field.is_focused(w)
            && w.has_active_dialog(cx)
            && overlay(w, cx, 0.).is_none())
            .unwrap()
    );
}

#[gpui::test]
async fn a_late_decided_page_cannot_open_a_different_toast(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let pushes = rig.fake.goldens().pushes("inbox");
    rig.fake.send(&pushes[..2].concat()).unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Inbox) == Some(5122))
        .await;
    let before = rig.selection(cx);
    rig.fake.silence("proposals.list");
    rig.emit(notice(2), cx);
    rig.press(rig.main, "enter", cx);
    assert!(rig.fake.wait_for("proposals.list", 1));
    let call = rig
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == "proposals.list")
        .unwrap();
    rig.emit(notice(0), cx);
    let key = rig.current(cx).unwrap();
    let mut reply =
        encode_line(&Response::ok(call.id, &json!({"rows":[data(2)["proposal"]]})).unwrap())
            .unwrap();
    reply.extend(&rig.fake.goldens().pushes("bridges")[0]);
    rig.fake.send(&reply).unwrap();
    rig.until(cx, |s| s.client().seq(&Topic::Bridges) == Some(413))
        .await;
    assert!(rig.current(cx) == Some(key));
    assert_eq!(rig.selection(cx), before);
}

#[gpui::test]
async fn tab_reaches_view_and_escape_dismisses_without_choosing_a_row(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    rig.emit(notice(0), cx);
    let first = rig.selection(cx);
    let focus = rig
        .center
        .read_with(cx, |c, _| c.current.as_ref().unwrap().focus.clone());
    for _ in 0..64 {
        cx.simulate_keystrokes(rig.main, "tab");
        cx.run_until_parked();
        if cx
            .update_window(rig.main, |_, w, _| focus.is_focused(w))
            .unwrap()
        {
            break;
        }
    }
    assert!(
        cx.update_window(rig.main, |_, w, _| focus.is_focused(w))
            .unwrap()
    );
    cx.simulate_keystrokes(rig.main, "escape");
    cx.run_until_parked();
    assert!(rig.current(cx).is_none());
    assert_eq!(rig.selection(cx), first);
}

#[gpui::test]
async fn settings_can_reopen_the_inbox_at_the_exact_ask(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    let settings = rig.settings(cx);
    cx.update_window(rig.main, |_, w, _| w.remove_window())
        .unwrap();
    cx.run_until_parked();
    rig.emit(notice(0), cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    rig.press(settings, "enter", cx);
    let main = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .find(|h| h.window_id() != settings.window_id())
            .unwrap()
    });
    let Notice::Asked { ask, .. } = notice(0) else {
        panic!("unexpected notification fixture")
    };
    cx.update_window(main, |_, w, cx| {
        let shell = w
            .root::<Root>()
            .flatten()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Shell>()
            .ok()
            .unwrap();
        assert_eq!(
            shell.read(cx).inbox().read(cx).notice_selection(),
            Some(&RowId::Ask(ask.session, ask.id))
        );
    })
    .unwrap();
}

#[gpui::test]
async fn no_open_window_delivers_only_a_requested_banner(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    cx.update_window(rig.main, |_, w, _| w.remove_window())
        .unwrap();
    cx.run_until_parked();
    let mut health = data(4);
    health["what"] = json!("behind");
    health["bridge"] = json!("splunk");
    let health: Notice = serde_json::from_value(health).unwrap();
    rig.emit(health.clone().shown(Show::InApp), cx);
    rig.emit(health.shown(Show::BannerAndSound), cx);
    assert_eq!(
        &*rig.sink.banners.borrow(),
        &[(
            "Splunk is behind".into(),
            "View bridge health in Settings".into(),
            true
        )]
    );
    assert!(rig.sink.bells.borrow().is_empty());
    assert!(rig.current(cx).is_none());
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

async fn group_rig(cx: &mut TestAppContext) -> (Rig, ApproveWorkstream) {
    let cards = crate::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap();
    let mut many = group_fixtures::Many::new(cards.api.proposals);
    many.broadcast();
    let expected = serde_json::from_value(many.method["request"]["params"].take()).unwrap();
    let rig = Rig::with_fake(cx, |f| many.serve(f)).await;
    let inbox = rig.shell.read_with(cx, |s, _| s.inbox().clone());
    inbox.update(cx, |v, cx| {
        v.select("prop_01JFP000000000000000000001".parse().unwrap(), cx)
    });
    cx.condition(&inbox, |v, _| v.card().is_some()).await;
    cx.run_until_parked();
    (rig, expected)
}

impl Rig {
    async fn open_review(&self, expected: &ApproveWorkstream, cx: &mut TestAppContext) -> u64 {
        let mut main = VisualTestContext::from_window(self.main, cx);
        let heading = main
            .debug_bounds("review-ws_01JFW0000000000000000PAY42")
            .unwrap();
        main.simulate_click(heading.center(), Default::default());
        let inbox = self.shell.read_with(cx, |s, _| s.inbox().clone());
        cx.condition(&inbox, |v, _| v.notice_review().is_some())
            .await;
        cx.run_until_parked();
        let (visit, request) = inbox.read_with(cx, |v, _| v.notice_review().unwrap());
        assert_eq!(&request, expected);
        visit
    }

    fn check_review(&self, visit: u64, expected: &ApproveWorkstream, cx: &mut TestAppContext) {
        self.shell.read_with(cx, |s, cx| {
            assert_eq!(
                s.inbox().read(cx).notice_review(),
                Some((visit, expected.clone()))
            );
        });
        let mut main = VisualTestContext::from_window(self.main, cx);
        assert!(main.debug_bounds("approve-all").is_some());
        assert!(main.debug_bounds("channel-audience").is_some());
        assert!(
            !self
                .fake
                .received()
                .iter()
                .any(|r| r.method.contains("approve") || r.method.contains("answer"))
        );
    }

    fn leave_review(&self, cx: &mut TestAppContext) {
        cx.update_window(self.main, |_, w, cx| {
            w.activate_window();
            self.shell
                .read(cx)
                .inbox()
                .read(cx)
                .list_focus()
                .focus(w, cx);
        })
        .unwrap();
        cx.simulate_keystrokes(self.main, "escape");
        cx.run_until_parked();
        assert!(
            VisualTestContext::from_window(self.main, cx)
                .debug_bounds("approve-all")
                .is_none()
        );
    }
}

#[gpui::test]
async fn view_in_either_window_preserves_the_group_review(cx: &mut TestAppContext) {
    let (rig, expected) = group_rig(cx).await;
    let visit = rig.open_review(&expected, cx).await;
    let before = rig.selection(cx);
    for from_settings in [false, true] {
        let source = if from_settings {
            rig.settings(cx)
        } else {
            rig.main
        };
        rig.emit(notice(2), cx);
        let stale = rig.current(cx).unwrap();
        rig.emit(notice(0), cx);
        let current = rig.current(cx).unwrap();
        rig.focus_view(source, cx);
        rig.center.update(cx, |c, cx| {
            c.view(stale, cx);
            c.dismiss(stale, cx);
        });
        assert!(rig.current(cx) == Some(current));
        assert!(!rig.unavailable(cx));
        cx.simulate_keystrokes(source, "enter");
        cx.run_until_parked();
        rig.check_review(visit, &expected, cx);
        assert_eq!(rig.selection(cx), before);
        assert!(rig.unavailable(cx));
        assert_eq!(cx.read(|cx| cx.active_window()), Some(source));
    }

    rig.leave_review(cx);
    let settings = rig.settings(cx);
    rig.emit(notice(0), cx);
    rig.press(settings, "space", cx);
    let Notice::Asked { ask, .. } = notice(0) else {
        panic!("expected an ask")
    };
    assert_eq!(rig.selection(cx), Some(RowId::Ask(ask.session, ask.id)));
}

#[gpui::test]
async fn a_held_decided_reply_cannot_replace_a_group_review(cx: &mut TestAppContext) {
    let (rig, expected) = group_rig(cx).await;
    let settings = rig.settings(cx);
    rig.fake.silence("proposals.list");
    rig.emit(notice(2), cx);
    rig.press(settings, "enter", cx);
    assert!(rig.fake.wait_for("proposals.list", 1));
    let call = rig
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == "proposals.list")
        .unwrap();
    let visit = rig.open_review(&expected, cx).await;
    let before = rig.selection(cx);
    // The source is still focused and the Decided page matches. Only the
    // group opened on the target since View requested this page.
    let key = rig.current(cx).unwrap();
    assert!(rig.center.update(cx, |c, cx| c.can_view(key, cx)));
    let page = json!({"rows":[data(2)["proposal"]]});
    rig.fake
        .send(&encode_line(&Response::ok(call.id, &page).unwrap()).unwrap())
        .unwrap();
    cx.condition(&rig.center, |c, _| {
        c.current.as_ref().is_none_or(|t| t.unavailable)
    })
    .await;
    cx.run_until_parked();
    rig.check_review(visit, &expected, cx);
    assert_eq!(rig.selection(cx), before);
    assert!(rig.unavailable(cx));
    assert_eq!(cx.read(|cx| cx.active_window()), Some(settings));

    rig.leave_review(cx);
    rig.fake.speak("proposals.list");
    rig.fake
        .answer_with("proposals.list", Response::ok(0, &page).unwrap());
    rig.emit(notice(2), cx);
    rig.press(rig.main, "enter", cx);
    cx.condition(&rig.center, |c, _| {
        c.current.as_ref().is_none_or(|t| t.unavailable)
    })
    .await;
    let Notice::About { proposal, .. } = notice(2) else {
        panic!("expected a proposal")
    };
    assert_eq!(rig.selection(cx), Some(RowId::Proposal(proposal.id)));
}

#[gpui::test]
async fn a_toast_does_not_take_the_focus_menu_or_its_decision(cx: &mut TestAppContext) {
    toast_during_overlay(cx, "cmd-shift-f", "ctrl-shift-f", Shell::focus_menu_open).await;
}

#[gpui::test]
async fn a_toast_does_not_take_the_palette_or_its_selection(cx: &mut TestAppContext) {
    toast_during_overlay(cx, "cmd-k", "ctrl-k", Shell::palette_open).await;
}

async fn toast_during_overlay(
    cx: &mut TestAppContext,
    mac: &str,
    linux: &str,
    open: fn(&Shell) -> bool,
) {
    let rig = Rig::new(cx).await;
    let before = rig.selection(cx);
    let shortcut = if cfg!(target_os = "macos") {
        mac
    } else {
        linux
    };
    cx.simulate_keystrokes(rig.main, shortcut);
    cx.run_until_parked();
    assert!(rig.shell.read_with(cx, |s, _| open(s)));
    rig.emit(notice(0), cx);
    let key = rig.current(cx).unwrap();
    let Notice::Asked { ask, .. } = notice(0) else {
        panic!("ask fixture")
    };
    let dest = Destination::Inbox(RowId::Ask(ask.session, ask.id));
    let opened = cx
        .update_window(rig.main, |_, w, cx| {
            rig.shell.update(cx, |s, cx| s.notice_open(dest, w, cx))
        })
        .unwrap();
    assert!(!opened);
    assert!(
        VisualTestContext::from_window(rig.main, cx)
            .debug_bounds("notice-view")
            .is_none()
    );
    rig.center.update(cx, |center, cx| center.view(key, cx));
    cx.run_until_parked();
    assert_eq!(rig.selection(cx), before);
    assert!(rig.shell.read_with(cx, |s, _| open(s)));
    cx.simulate_keystrokes(rig.main, "escape");
    cx.run_until_parked();
    assert!(!rig.shell.read_with(cx, |s, _| open(s)));
    assert_eq!(rig.selection(cx), before);
    assert!(
        rig.fake
            .received()
            .iter()
            .all(|r| !r.method.starts_with("focus."))
    );
}

#[test]
fn a_push_is_pushed_or_asks_did_it_push() {
    let push = crate::inbox::push::tests::pushes()[2].brief.clone();
    for (what, want) in [("sent", "Branch pushed"), ("unknown", "Did it push?")] {
        let mut n = data(3);
        n["what"] = json!(what);
        n["proposal"] = json!(push);
        let words = words::words(&serde_json::from_value(n).unwrap(), &[]);
        assert_eq!(words.title, want);
        assert!(!words.body.contains("armageddon/"));
    }
}

/// Enter or Space on View views once: its key, not also GPUI's click on the release. A decided
/// notice keeps View drawn while its page loads, so it shows the count.
#[gpui::test]
async fn view_views_once_per_press(cx: &mut TestAppContext) {
    let rig = Rig::new(cx).await;
    rig.fake.silence("proposals.list");
    let views = |cx: &mut TestAppContext| rig.center.read_with(cx, |c, _| c.views);
    for (n, k) in [(1, "enter"), (2, "space")] {
        rig.emit(notice(2), cx);
        rig.focus_view(rig.main, cx);
        let mut v = gpui::VisualTestContext::from_window(rig.main, cx);
        let keystroke = gpui::Keystroke::parse(k).unwrap();
        v.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        v.simulate_event(gpui::KeyUpEvent { keystroke });
        v.run_until_parked();
        assert_eq!(views(cx), n, "{k}");
        rig.center.update(cx, |c, cx| c.clear(cx));
    }
    let lists = rig.fake.received();
    assert_eq!(
        lists
            .iter()
            .filter(|r| r.method == "proposals.list")
            .count(),
        2
    );
}
