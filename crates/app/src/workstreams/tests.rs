//! Real Shell, focus, and local API on a private socket.
use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle},
    },
    keys,
    shell::{Place, Shell},
};
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Request, Response, encode_line};
use gpui::{AppContext as _, TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const PAY: &str = "ws_01JFW0000000000000000PAY42";
const GET: &str = "workstreams.get";
const MARK: &str = "workstreams.mark_shown";

#[path = "board_tests.rs"]
mod board;
#[path = "create_tests.rs"]
mod create;
#[path = "move_tests.rs"]
mod moves;
#[path = "seen_tests.rs"]
mod seen;
const SECOND: &str = "prop_01JFP000000000000000000002";
struct Rig {
    shell: Entity<Shell>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}
fn golden() -> Value {
    serde_json::from_str::<Value>(include_str!(
        "../../../../fixtures/local_api/methods/workstreams.get.json"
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

fn enter(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[track_caller]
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
        assert!(Instant::now() < until, "Workstream did not settle");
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

    // A first bridge snapshot arriving during a search clears its results,
    // just like any later change of account. Start with both subscriptions ready.
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).is_some() && accounts(cx).is_some())
    });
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

    fn view(&self, cx: &mut VisualTestContext) -> Entity<Workstreams> {
        self.shell.read_with(cx, |s, _| s.streams().unwrap())
    }
    fn open(&self, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("g w");
        assert!(self.requests(GET).is_empty());
        cx.simulate_keystrokes("j enter");
        wait(cx, |_| !self.requests(GET).is_empty());
        assert_eq!(self.requests(GET)[0].params, json!({"id":PAY}));
    }
    fn ready(&self, cx: &mut VisualTestContext) {
        let view = self.view(cx);
        wait(cx, |cx| {
            view.read_with(cx, |v, cx| v.fresh(cx) && v.page.is_some() && !v.busy)
        });
    }
    fn changed(&self, seq: u64) {
        self.send(json!({"topic":"workstreams","seq":seq,"data":{"change":"changed","workstream":golden()["head"]}}));
    }
    fn answer(&self, method: &str, index: usize, body: Value) {
        let request = &self.requests(method)[index];
        self.send(json!({"id":request.id,"result":body}));
    }
    fn writes(&self) -> Vec<String> {
        self.fake
            .received()
            .into_iter()
            .map(|r| r.method)
            .filter(|m| {
                !matches!(
                    m.as_str(),
                    "subscribe"
                        | "unsubscribe"
                        | "hello"
                        | "proposals.get"
                        | "workstreams.list"
                        | "workstreams.get"
                        | "workstreams.timeline"
                )
            })
            .collect()
    }
}
fn page(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = rig(cx, |_| {});
    r.open(cx);
    r.ready(cx);
    (r, cx)
}

#[gpui::test]
fn a_goal_belongs_only_to_its_workstream_and_wraps_at_minimum_width(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    let mut with_goal = golden();
    with_goal["goal"] = json!("W".repeat(500));
    click(cx, "sidebar-row-6");
    wait(cx, |_| r.requests(GET).len() == 1);
    r.answer(GET, 0, with_goal.clone());
    r.ready(cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    let goal = cx.debug_bounds("ws-goal").unwrap();
    assert!(goal.right() <= px(1024.) && goal.size.height > px(40.));
    cx.simulate_resize(size(px(1440.), px(900.)));
    click(cx, "sidebar-row-5");
    wait(cx, |_| r.requests(GET).len() == 2);
    assert!(cx.debug_bounds("ws-goal").is_none());
    let other = r.requests(GET)[1].params["id"].clone();
    assert_ne!(other, PAY);
    r.answer(
        GET,
        1,
        json!({"head":{"id":other,"title":"Other","state":"next",
        "updated_at":"2026-12-15T11:24:00Z"}}),
    );
    r.ready(cx);
    assert!(cx.debug_bounds("ws-goal").is_none());
    click(cx, "sidebar-row-6");
    wait(cx, |_| r.requests(GET).len() == 3);
    r.answer(GET, 2, with_goal);
    r.ready(cx);
    assert!(cx.debug_bounds("ws-goal").is_some());
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn missing_and_blank_goals_leave_the_same_header(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let height = cx.debug_bounds("ws-head").unwrap().size.height;
    assert!(cx.debug_bounds("ws-goal").is_none());
    let mut blank = golden();
    blank["goal"] = json!("  \n  ");
    r.fake.answer_with(GET, Response::ok(0, &blank).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    assert!(cx.debug_bounds("ws-goal").is_none());
    assert_eq!(cx.debug_bounds("ws-head").unwrap().size.height, height);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn keyboard_opens_the_exact_decision_and_its_menu_leads_back(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut p = golden();
        p["goal"] = json!("**[refund](https://example.org)** <b>\u{202e}");
        f.answer_with(GET, Response::ok(0, &p).unwrap());
    });
    r.open(cx);
    r.ready(cx);
    assert!(cx.debug_bounds("ws-goal").is_some());
    cx.simulate_resize(size(px(1024.), px(680.)));
    let b = cx
        .debug_bounds("ws-decision-prop_01JFP000000000000000000002")
        .unwrap();
    assert!(b.right() <= px(1024.) && b.bottom() <= px(680.));
    // The goal adds no tab stops. Menu, three links, then the two decisions.
    cx.simulate_keystrokes("tab tab tab tab tab tab");
    enter(cx);
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, cx| {
            s.place() == Place::Inbox
                && s.inbox()
                    .read(cx)
                    .selected()
                    .is_some_and(|id| id.as_str() == SECOND)
        }) && cx
            .debug_bounds("prop_01JFP000000000000000000002-more")
            .is_some()
    });
    click(cx, "prop_01JFP000000000000000000002-more");
    click(cx, "open-stream");
    r.ready(cx);
    assert_eq!(r.requests(GET)[1].params, json!({"id":PAY}));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn sidebar_reorder_and_archive_keep_the_page_by_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    click(cx, "sidebar-row-6");
    r.ready(cx);
    assert_eq!(r.requests(GET)[0].params, json!({"id":PAY}));
    let mut h = golden()["head"].take();
    h["needs_you"] = json!(4);
    r.send(json!({"topic":"workstreams","seq":881,"data":{"change":"changed","workstream":h}}));
    wait(cx, |cx| {
        r.shell
            .read_with(cx, |s, _| s.place() == Place::Workstream(0))
    });
    let mut archived = golden();
    archived["head"]["state"] = json!("archived");
    r.fake.answer_with(GET, Response::ok(0, &archived).unwrap());
    r.send(json!({"topic":"workstreams","seq":882,"data":{"change":"removed","id":PAY}}));
    let v = r.view(cx);
    wait(cx, |cx| {
        v.read_with(cx, |v, _| {
            v.page.as_ref().unwrap().head.state == WorkstreamState::Archived
        })
    });
    assert!(cx.debug_bounds("ws-head").is_some());
    assert!(cx.debug_bounds("ws-menu").is_none());
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn a_burst_during_a_read_runs_one_more_and_rejects_the_old_result(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.open(cx);
    for seq in 881..885 {
        r.changed(seq);
    }
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 884)
    });
    assert_eq!(r.requests(GET).len(), 1);
    r.answer(GET, 0, golden());
    wait(cx, |_| r.requests(GET).len() == 2);
    assert!(r.view(cx).read_with(cx, |v, _| v.page.is_none()));
    r.answer(GET, 1, golden());
    r.ready(cx);
    assert_eq!(r.requests(GET).len(), 2);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn leaving_drops_a_late_page_without_triggering_another_read(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.open(cx);
    cx.simulate_keystrokes("g i");
    r.answer(GET, 0, golden());
    r.changed(881);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    assert!(r.shell.read_with(cx, |s, _| s.streams().is_none()
        && s.place() == Place::Inbox));
    assert_eq!(r.requests(GET).len(), 1);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn an_old_filter_reply_never_replaces_the_next_page(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let method = "workstreams.timeline";
    r.fake.silence(method);
    click(cx, "ws-show-all");
    wait(cx, |_| r.requests(method).len() == 1);
    assert_eq!(r.requests(method)[0].params, json!({"id":PAY,"limit":20}));
    click(cx, "ws-filter-1");
    wait(cx, |_| r.requests(method).len() == 2);
    assert_eq!(r.requests(method)[1].params["filter"], "messages");
    let second = golden()["timeline"][1].take();
    r.answer(method, 1, json!({"items":[second],"next":"opaque"}));
    r.answer(method, 0, json!({"items":[]}));
    wait(cx, |cx| cx.debug_bounds("ws-older").is_some());
    click(cx, "ws-older");
    wait(cx, |_| r.requests(method).len() == 3);
    assert_eq!(
        r.requests(method)[2].params,
        json!({"id":PAY,"filter":"messages","before":"opaque","limit":20})
    );
    r.answer(method, 2, json!({"items":[second]}));
    let v = r.view(cx);
    wait(cx, |cx| v.read_with(cx, |v, _| v.history.items.len() == 2));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn a_refused_note_keeps_the_words_and_never_leaks_the_error(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.answer_with(
        "workstreams.note",
        Response::error(
            0,
            ApiError::new(ApiErrorCode::Forbidden, "diagnostic-canary"),
        ),
    );
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_keystrokes("g w g i");
    click(cx, "ws-save");
    r.ready(cx);
    assert_eq!(
        r.requests("workstreams.note")[0].params,
        json!({"id":PAY,"text":"gwgi"})
    );
    assert!(r.view(cx).read_with(cx, |v, cx| {
        v.issue
            .as_ref()
            .is_some_and(|s| !s.contains("diagnostic-canary"))
            && v.form.as_ref().unwrap().input.read(cx).value() == "gwgi"
    }));
    assert_eq!(r.writes(), ["workstreams.note"]);
}

#[gpui::test]
fn a_stale_decision_never_selects_a_neighbour(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        let mut p = golden();
        p["decisions"][1]["what"]["revision"] = json!(3);
        fake.answer_with(GET, Response::ok(0, &p).unwrap());
    });
    r.open(cx);
    r.ready(cx);
    click(cx, "ws-decision-prop_01JFP000000000000000000002");
    r.ready(cx);
    assert!(r.view(cx).read_with(cx, |v, _| v.issue.is_some()));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn an_edited_card_keeps_its_text_on_sidebar_navigation(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    let inbox = r.shell.read_with(cx, |s, _| s.inbox().clone());
    inbox.update(cx, |v, cx| v.select(SECOND.parse().unwrap(), cx));
    wait(cx, |cx| {
        cx.debug_bounds("prop_01JFP000000000000000000002-more")
            .is_some()
    });
    cx.simulate_keystrokes("e");
    cx.simulate_input(" gw");
    click(cx, "sidebar-row-6");
    assert!(r.shell.read_with(cx, |s, _| s.place() == Place::Inbox));
    assert!(inbox.read_with(cx, |v, cx| v.card().unwrap().read(cx).editing()));
    assert!(r.requests(GET).is_empty() && r.writes().is_empty());
}

#[gpui::test]
fn a_mismatched_workstream_has_no_actions(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w enter");
    let view = r.view(cx);
    wait(cx, |cx| view.read_with(cx, |v, _| v.read_error.is_some()));
    assert!(view.read_with(cx, |v, _| v.page.is_none()));
    assert!(r.writes().is_empty());
}
#[gpui::test]
fn done_and_archived_are_requested_explicitly(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut head = golden()["head"].take();
        head["state"] = json!("archived");
        head["id"] = json!("ws_01JFW0000000000000000ARC42");
        head["needs_you"] = json!(0);
        f.answer_with(
            "workstreams.list",
            Response::ok(0, &json!({"workstreams":[head]})).unwrap(),
        );
    });
    cx.simulate_keystrokes("g w");
    assert!(r.requests("workstreams.list").is_empty());
    click(cx, "ws-include");
    let v = r.view(cx);
    wait(cx, |cx| {
        v.read_with(cx, |v, cx| {
            v.board
                .rows
                .iter()
                .any(|h| h.state == WorkstreamState::Archived)
                && v.fresh(cx)
        })
    });
    assert_eq!(
        r.requests("workstreams.list")[0].params,
        json!({"include_done":true})
    );
    assert!(r.writes().is_empty() && r.requests(GET).is_empty());
}

#[gpui::test]
fn no_operate_has_no_write_controls(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut hello: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/hello.json"
        ))
        .unwrap();
        hello["response"]["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello["response"].take()).unwrap());
    });
    r.open(cx);
    r.ready(cx);
    for name in ["ws-seen", "ws-menu", "ws-note"] {
        assert!(cx.debug_bounds(name).is_none());
    }
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn offline_keeps_the_page_and_does_not_replay_the_lost_write(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.silence(MARK);
    click(cx, "ws-seen");
    wait(cx, |_| !r.requests(MARK).is_empty());
    let v = r.view(cx);
    r.fake.hang_up();
    wait(cx, |cx| {
        v.read_with(cx, |v, cx| !v.busy && !v.fresh(cx) && v.issue.is_some())
    });
    assert!(cx.debug_bounds("ws-head").is_some());
    assert!(cx.debug_bounds("ws-seen").is_none());
    cx.executor().advance_clock(Duration::from_secs(1));
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert!(r.fake.connections() >= 2);
}

#[gpui::test]
fn mark_done_and_archive_only_target_this_workstream(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    for (key, state) in [("ws-done", "done"), ("ws-archive", "archived")] {
        click(cx, "ws-menu");
        click(cx, key);
        r.ready(cx);
        assert_eq!(
            r.requests("workstreams.set_state").last().unwrap().params,
            json!({"id":PAY,"state":state})
        );
    }
    assert_eq!(r.writes().len(), 2);
}

#[gpui::test]
fn watch_uses_the_link_and_kinds_the_person_chose(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-watch");
    cx.simulate_input("change.merged");
    click(cx, "ws-subject-1");
    click(cx, "ws-save");
    r.ready(cx);
    assert_eq!(
        r.requests("workstreams.watch")[0].params,
        json!({"id":PAY,"watch":{"subject":"gitlab:mr:pay/api!123","kinds":["change.merged"]}})
    );
    assert_eq!(r.writes().len(), 1);
}

#[gpui::test]
fn commitment_preserves_words_and_civil_due_date(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-promise");
    cx.simulate_input("Check **this** <i>again</i>");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("2026-12-23");
    click(cx, "ws-save");
    r.ready(cx);
    assert_eq!(
        r.requests("commitments.add")[0].params,
        json!({"workstream":PAY,"text":"Check **this** <i>again</i>","due":"2026-12-23"})
    );
    assert_eq!(r.writes().len(), 1);
}

// The manual commitment and Sam's watch are already on PAY-42. As in
// the agent's reply evidence, only the confirmed reply identifies Dana.
fn with_reply_promise(confirmed: bool) -> Value {
    let reply: Value =
        serde_json::from_str(include_str!("../../../../fixtures/cards/reply-dana.json")).unwrap();
    let mut page = golden();
    let mut promise = json!({
        "id": "cmt_01JFC000000000000000000002",
        "text": reply["payload"]["text"],
        "due": "2026-12-16",
        "created_at": "2026-12-15T11:24:00Z"
    });
    if confirmed {
        promise["to"] = reply["cause"]["by"].clone();
    }
    page["commitments"].as_array_mut().unwrap().push(promise);
    page
}

#[gpui::test]
fn a_late_recipient_and_removal_refresh_promised_without_losing_a_note(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.open(cx);
    let view = r.view(cx);
    let shown = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            let p = v.page.as_ref().unwrap();
            assert_eq!(p.head.id.as_str(), PAY);
            json!(p.commitments)
        })
    };
    let unconfirmed = with_reply_promise(false);
    let confirmed = with_reply_promise(true);
    r.answer(GET, 0, unconfirmed.clone());
    r.ready(cx);
    assert_eq!(shown(cx), unconfirmed["commitments"]);
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_input("Keep");
    // These pushes all carry exactly the already displayed head.
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.changed(882);
    r.changed(883);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 883)
    });
    assert_eq!(r.requests(GET).len(), 2);
    r.answer(GET, 1, golden());
    wait(cx, |_| r.requests(GET).len() == 3);
    assert_eq!(shown(cx), unconfirmed["commitments"]);
    r.answer(GET, 2, confirmed.clone());
    r.ready(cx);
    assert_eq!(shown(cx), confirmed["commitments"]);
    cx.simulate_input(" this");
    r.changed(884);
    wait(cx, |_| r.requests(GET).len() == 4);
    r.answer(GET, 3, golden());
    r.ready(cx);
    assert_eq!(shown(cx), golden()["commitments"]);
    cx.simulate_input(" note");
    assert!(view.read_with(cx, |v, cx| {
        v.form.as_ref().unwrap().input.read(cx).value() == "Keep this note"
    }));
    assert_eq!(r.requests(GET).len(), 4);
    assert!(
        r.requests(GET)
            .iter()
            .all(|q| q.params == json!({"id":PAY}))
    );
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn reconnect_replaces_promises_even_at_the_same_workstream_sequence(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.open(cx);
    r.answer(GET, 0, with_reply_promise(true));
    r.ready(cx);
    let view = r.view(cx);
    let before = cx.update(|_, cx| version(cx).unwrap());
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_none()));
    assert!(view.read_with(cx, |v, cx| {
        !v.fresh(cx) && v.page.as_ref().unwrap().commitments.len() == 2
    }));
    // Let the new socket serve the manual-only fixture, including if a
    // bridge snapshot arriving during the read invalidates its account stamp.
    r.fake.speak(GET);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |_| r.requests(GET).len() >= 2);
    r.ready(cx);
    let after = cx.update(|_, cx| version(cx).unwrap());
    assert_eq!(after.sequence, before.sequence);
    assert_ne!(after.connection, before.connection);
    assert_eq!(r.requests(GET)[1].params, json!({"id":PAY}));
    assert_eq!(
        view.read_with(cx, |v, _| json!(v.page.as_ref().unwrap().commitments)),
        golden()["commitments"]
    );
    assert!(r.writes().is_empty());
}

fn pay_ask(fake: &FakeDaemon, held: bool) {
    let mut payload: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/topics/inbox.json"
    ))
    .unwrap();
    let snapshot = &mut payload["response"]["result"]["snapshot"];
    snapshot["asks"][0]["workstream"]["id"] = json!(PAY);
    if held {
        snapshot["focus"] =
            json!({"started_at":"2026-12-15T11:23:00Z","until":"2026-12-15T15:56:00Z","held":1});
    }
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "inbox" {
            return None;
        }
        Some((
            Response::ok(r.id, &payload["response"]["result"]).ok()?,
            vec![],
        ))
    });
}

const ASK: &str = "ws-decision-ses_01JFN0000000000INVESTIGAT1-ask_01JFQ00000000000000SPLUNK1";

#[gpui::test]
fn the_waiting_ask_opens_without_answering_and_keeps_a_typed_explanation(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| pay_ask(f, false));
    r.open(cx);
    r.ready(cx);
    click(cx, ASK);
    wait(cx, |cx| cx.debug_bounds("allow-once").is_some());
    click(cx, "permission-menu");
    click(cx, "deny-explain");
    cx.simulate_input("Leave this for later.");
    click(cx, "sidebar-row-6");
    assert!(cx.debug_bounds("ask-submit").is_some());
    assert_eq!(r.requests(GET).len(), 1);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn focus_does_not_reveal_the_held_ask(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| pay_ask(f, true));
    r.open(cx);
    r.ready(cx);
    assert!(cx.debug_bounds(ASK).is_none());
    assert!(r.writes().is_empty());
}

#[test]
fn notes_and_event_text_are_literal_and_escape_controls() {
    use markdown::Block;
    let blocks = words::literal("**[x](https://example.org)** <b>\u{202e} hi\u{1b}");
    let Block::Text(pieces) = &blocks[0] else {
        panic!("not plain text")
    };
    assert_eq!(pieces.len(), 1);
    assert_eq!(pieces[0].look, Default::default());
    assert_eq!(
        pieces[0].text,
        r"**[x](https://example.org)** <b>\u{202e} hi\u{1b}"
    );
}
#[gpui::test]
fn held_key_cannot_start_a_state_change(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    cx.simulate_keystrokes("tab");
    enter(cx);
    cx.simulate_keystrokes("tab tab tab tab");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(r.writes().is_empty());
    enter(cx);
    r.ready(cx);
    assert_eq!(r.writes(), ["workstreams.set_state"]);
}

#[gpui::test]
fn an_invalid_watch_then_a_removed_link_cannot_save(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-watch");
    cx.simulate_input("change.merged");
    click(cx, "ws-save");
    assert!(r.writes().is_empty());
    click(cx, "ws-subject-1");
    let mut p = golden();
    p["links"].as_array_mut().unwrap().remove(1);
    r.fake.answer_with(GET, Response::ok(0, &p).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    click(cx, "ws-save");
    assert!(r.writes().is_empty());
    assert!(r.view(cx).read_with(cx, |v, _| v.form.is_some()));
}

#[test]
fn the_timeline_dates_a_send_by_its_outcome() {
    let p: Workstream = serde_json::from_value(golden()).unwrap();
    let sent = &p.timeline[5];
    assert_eq!(timeline::at(sent), "2026-12-14T18:02:01Z".parse().unwrap());
}

#[gpui::test]
fn every_timeline_filter_starts_at_the_top(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let method = "workstreams.timeline";
    r.fake.answer_with(
        method,
        Response::ok(0, &json!({"items":[],"next":"older"})).unwrap(),
    );
    click(cx, "ws-show-all");
    for (i, (key, filter)) in [
        ("ws-filter-2", Some("as_you")),
        ("ws-filter-3", Some("agents")),
        ("ws-filter-4", Some("pipelines")),
        ("ws-filter-1", Some("messages")),
        ("ws-filter-0", None),
    ]
    .into_iter()
    .enumerate()
    {
        wait(cx, |cx| cx.debug_bounds("ws-older").is_some());
        click(cx, key);
        wait(cx, |_| r.requests(method).len() == i + 2);
        let params = &r.requests(method)[i + 1].params;
        assert_eq!(params["id"], PAY);
        assert_eq!(params.get("filter"), filter.map(|x| json!(x)).as_ref());
        assert!(params.get("before").is_none());
    }
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn a_watch_keeps_the_chosen_person_on_the_same_subject_only(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-watch");
    assert!(cx.debug_bounds("ws-person-1").is_none());
    click(cx, "ws-subject-2");
    click(cx, "ws-person-1");
    click(cx, "ws-subject-1");
    click(cx, "ws-person-1");
    click(cx, "ws-subject-1");
    click(cx, "ws-save");
    r.ready(cx);
    let watch = &r.requests("workstreams.watch")[0].params["watch"];
    assert_eq!(watch["subject"], "gitlab:mr:pay/api!123");
    assert_eq!(watch["by"], golden()["since_looked"][2]["event"]["actor"]);
    assert_eq!(r.writes(), ["workstreams.watch"]);
}

#[gpui::test]
fn a_toast_leaves_an_open_note_and_the_inbox_selection_alone(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_keystrokes("n o t e");
    let selection = |cx: &mut VisualTestContext| {
        r.shell
            .read_with(cx, |s, cx| s.inbox().read(cx).notice_selection().cloned())
    };
    let before = selection(cx);
    let dest = RowId::Proposal(SECOND.parse().unwrap());
    assert_ne!(before.as_ref(), Some(&dest));
    let opened = cx.update(|w, cx| {
        r.shell.update(cx, |s, cx| {
            s.notice_open(crate::notifications::Destination::Inbox(dest), w, cx)
        })
    });
    cx.run_until_parked();
    assert!(!opened);
    assert_eq!(selection(cx), before);
    assert!(
        r.view(cx)
            .read_with(cx, |v, cx| v.form.as_ref().unwrap().input.read(cx).value()
                == "note")
    );
    assert!(r.writes().is_empty());
}

/// Settings → Rules' Inbox link leaves an open note alone too; with none, it opens the Inbox.
#[gpui::test]
fn the_rules_inbox_link_leaves_an_open_note_alone(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_keystrokes("n o t e");
    let place = r.shell.read_with(cx, |s, _| s.place());
    assert_ne!(place, crate::shell::Place::Inbox);
    let opened = cx.update(|w, cx| r.shell.update(cx, |s, cx| s.open_inbox(w, cx)));
    cx.run_until_parked();
    assert!(!opened);
    assert_eq!(r.shell.read_with(cx, |s, _| s.place()), place);
    let view = r.view(cx);
    view.update(cx, |v, cx| {
        v.form = None;
        cx.notify();
    });
    let opened = cx.update(|w, cx| r.shell.update(cx, |s, cx| s.open_inbox(w, cx)));
    cx.run_until_parked();
    assert!(opened);
    assert_eq!(
        r.shell.read_with(cx, |s, _| s.place()),
        crate::shell::Place::Inbox
    );
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn palette_navigation_leaves_a_workstream_note_in_its_field(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_input("pay");
    click(cx, "search-tool");
    assert!(cx.debug_bounds("palette-row-0").is_some());
    cx.simulate_keystrokes("down");
    enter(cx);
    assert!(cx.debug_bounds("palette-message").is_some());
    cx.simulate_keystrokes("escape");
    cx.simulate_input("-42");
    assert!(
        r.view(cx)
            .read_with(cx, |v, cx| v.form.as_ref().unwrap().input.read(cx).value()
                == "pay-42")
    );
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn clicking_a_timeline_event_opens_triage_inspector_and_run_navigates_to_agents(
    cx: &mut TestAppContext,
) {
    let (r, cx) = page(cx);
    cx.simulate_resize(size(px(1440.), px(1600.)));
    cx.run_until_parked();
    // Click an event row on the workstream page ("Since you last looked" or Timeline).
    let target = if cx.debug_bounds("ws-event-seen-0").is_some() {
        "ws-event-seen-0"
    } else {
        "ws-event-tl-0"
    };
    click(cx, target);
    wait(cx, |cx| cx.debug_bounds("triage-audit-decision").is_some());
    assert!(
        r.fake
            .received()
            .iter()
            .any(|req| req.method == "events.triage"),
        "expected events.triage call"
    );
    assert!(cx.debug_bounds("event-triage-inspector").is_some());
    assert!(cx.debug_bounds("triage-run-0").is_some());

    // Clicking a run row opens the session in Agents.
    click(cx, "triage-run-0");
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, _| s.place()) == Place::Agents
    });
}
