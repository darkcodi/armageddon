//! A private app socket and a real terminal. The program is this test binary,
//! selected by absolute path and an exact test name, with no user settings.
use super::*;
use gpui::Focusable as _;
use std::{fs, path::Path};

const OPEN: &str = "agents.open_live";
const STARTED: &str = "agents.live_started";
const BACK: &str = "agents.hand_back";
const CHILD: &str = "agents::tests::live_tests::fixture_child";

#[test]
fn fixture_child() {
    if std::env::var("LIVE_FIXTURE").as_deref() != Ok("private handover") {
        return;
    }
    let mut names = std::env::vars_os().map(|(k, _)| k).collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["COLORTERM", "LIVE_FIXTURE", "TERM"]);
    assert_eq!(std::env::var("TERM").unwrap(), "xterm-256color");
    assert_eq!(std::env::var("COLORTERM").unwrap(), "truecolor");
    use std::io::{BufRead as _, Read as _, Write as _};
    let mut pid = fs::File::create_new("pid.tmp").unwrap();
    pid.lock().unwrap();
    write!(pid, "{}", std::process::id()).unwrap();
    fs::rename("pid.tmp", "pid").unwrap();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .take(256)
        .read_line(&mut line)
        .unwrap();
    fs::write("typed", line).unwrap();
}

fn offer(dir: &Path) -> Value {
    let live = fixtures::read("methods/agents.open_live.json")["response"]["result"]["live"].take();
    json!({"live":live,"program":std::env::current_exe().unwrap(),
        "args":["--exact",CHILD,"--nocapture"],"cwd":dir,"env":[["LIVE_FIXTURE","private handover"]]})
}
fn params() -> Value {
    let live = fixtures::read("methods/agents.open_live.json")["response"]["result"]["live"].take();
    json!({"session":fixtures::investigator().head.id,"live":live})
}

fn refusal() -> Response {
    serde_json::from_value(json!({"id":0,"error":{"code":"conflict","message":"fixture detail must not be displayed"}})).unwrap()
}

fn prepare(f: &FakeDaemon) {
    let h = offer(f.path().parent().unwrap());
    f.answer_with(OPEN, Response::ok(0, &h).unwrap());
    f.answer_with(STARTED, Response::ok(0, &json!({})).unwrap());
    f.answer_with(
        BACK,
        Response::ok(0, &fixtures::investigator().head).unwrap(),
    );
}

fn screen(
    cx: &mut TestAppContext,
    setup: impl FnOnce(&FakeDaemon),
) -> (Rig, &mut VisualTestContext) {
    open(cx, fixtures::investigator(), None, |f| {
        prepare(f);
        setup(f);
    })
}

fn panel(cx: &mut VisualTestContext) -> Option<live::Panel> {
    let id = fixtures::investigator().head.id;
    cx.update(|_, cx| live::owner(cx)?.read(cx).panel(&id, cx))
}

fn driving(rig: &Rig, cx: &mut VisualTestContext) -> u32 {
    wait(cx, |cx| {
        cx.debug_bounds("hand-back").is_some() && rig._dir.path().join("pid").exists()
    });
    let pid = fs::read_to_string(rig._dir.path().join("pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let mut key = params();
    key["pid"] = json!(pid);
    rig.expect(STARTED, key);
    pid
}

fn released(rig: &Rig, cx: &mut VisualTestContext) {
    wait(cx, |cx| panel(cx).is_none() && !rig.calls(BACK).is_empty());
    rig.expect(BACK, params());
    assert_eq!(rig.calls(STARTED).len(), 1);
}

#[gpui::test]
fn one_pid_and_the_terminal_keeps_typing_until_the_button_is_pressed(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    tabs(cx, 2);
    assert!(cx.debug_bounds("live-focus-tip").is_some());
    activate(cx);
    driving(&rig, cx);
    rig.expect(OPEN, json!({"session":params()["session"]}));
    assert!(cx.debug_bounds("session-workstream").is_none());
    let term = panel(cx).unwrap().terminal.unwrap();
    assert!(cx.update(|w, cx| term.focus_handle(cx).is_focused(w)));
    cx.simulate_keystrokes("g i g a tab escape ctrl-w");
    assert!(cx.update(|w, cx| term.focus_handle(cx).is_focused(w)));
    assert!(!cx.update(|w, _| w.has_pending_keystrokes()));
    cx.simulate_keystrokes("cmd-f6");
    assert!(!cx.update(|w, cx| term.focus_handle(cx).is_focused(w)));
    assert!(rig.calls(BACK).is_empty());
    cx.simulate_keystrokes("cmd-f6");
    assert!(cx.update(|w, cx| term.focus_handle(cx).is_focused(w)));
    cx.simulate_keystrokes("cmd-f6");
    activate(cx);
    released(&rig, cx);
}

#[gpui::test]
fn actual_pty_input_and_natural_exit_return_the_session(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-shift-f"
    } else {
        "ctrl-shift-f"
    });
    assert!(cx.debug_bounds("focus-menu").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    assert!(cx.debug_bounds("palette").is_none());
    click(cx, "search-tool");
    assert!(cx.debug_bounds("palette").is_some());
    cx.simulate_keystrokes("escape");
    click(cx, "focus-tool");
    assert!(cx.debug_bounds("focus-menu").is_some());
    cx.simulate_keystrokes("escape g i g a tab escape enter");
    released(&rig, cx);
    assert_eq!(
        fs::read(rig._dir.path().join("typed")).unwrap(),
        if cfg!(target_os = "macos") {
            &b"giga\t\x1b\n"[..]
        } else {
            &b"\x06\x0bgiga\t\x1b\n"[..]
        }
    );
}

#[gpui::test]
fn exit_before_registration_waits_for_its_reply(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(STARTED));
    click(cx, "open-live");
    driving(&rig, cx);
    cx.simulate_keystrokes("enter");
    wait(cx, |cx| panel(cx).is_some_and(|p| p.closing));
    assert!(rig.calls(BACK).is_empty());
    rig.reply(STARTED, json!({}));
    released(&rig, cx);
}

#[gpui::test]
fn refused_pid_still_closes_and_reaps(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.answer_with(STARTED, refusal()));
    click(cx, "open-live");
    released(&rig, cx);
    assert!(cx.debug_bounds("field-problem").is_some());
}

#[gpui::test]
fn failed_exec_returns_the_offer_without_a_pid(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| {
        let mut h = offer(f.path().parent().unwrap());
        h["program"] = json!(f.path().with_file_name("absent"));
        f.answer_with(OPEN, Response::ok(0, &h).unwrap());
    });
    click(cx, "open-live");
    wait(cx, |cx| cx.debug_bounds("field-problem").is_some());
    rig.expect(BACK, params());
    assert!(rig.calls(STARTED).is_empty());
}

#[gpui::test]
fn refusal_does_not_start_or_return_anything(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.answer_with(OPEN, refusal()));
    click(cx, "open-live");
    wait(cx, |cx| cx.debug_bounds("field-problem").is_some());
    assert!(rig.calls(STARTED).is_empty());
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn a_late_offer_after_navigation_is_never_launched(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(OPEN));
    click(cx, "open-live");
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    // The session ID and the socket match again. Only the initiating
    // view can distinguish this late offer from a new press here.
    cx.simulate_keystrokes("g i g a");
    wait(cx, |cx| {
        cx.debug_bounds(selector(&fixtures::investigator()))
            .is_some()
    });
    click(cx, selector(&fixtures::investigator()));
    wait(cx, |cx| {
        cx.update(|_, cx| ready(&fixtures::investigator().head.id, Capability::Decide, cx))
    });
    rig.reply(OPEN, offer(rig._dir.path()));
    wait(cx, |_| !rig.calls(BACK).is_empty());
    rig.expect(BACK, params());
    assert!(rig.calls(STARTED).is_empty());
    assert_eq!(rig.calls(OPEN).len(), 1);
}

fn live_page() -> AgentSession {
    let mut page = fixtures::investigator();
    page.head.state = serde_json::from_value(
        json!({"state":"live","since":"2026-12-15T11:26:30Z","live":params()["live"]}),
    )
    .unwrap();
    page
}

fn subscriptions(f: &FakeDaemon, included: bool) {
    subscriptions_with_more(f, included, u32::from(!included));
}

fn subscriptions_with_more(f: &FakeDaemon, included: bool, more: u32) {
    publish(f, live_page(), included, more);
}

fn publish(f: &FakeDaemon, page: AgentSession, included: bool, more: u32) {
    let mut list = fixtures::read("topics/agents.json")["response"]["result"].take();
    if included {
        list["snapshot"]["current"][0] = json!(page.head);
    } else {
        list["snapshot"]["current"]
            .as_array_mut()
            .unwrap()
            .remove(0);
    }
    list["snapshot"]["current_more"] = json!(more);
    let topic = format!("agent:{}", page.head.id.as_str());
    f.handle("subscribe", move |r| {
        let result = if r.params["topic"] == topic {
            json!({"topic":topic,"seq":9,"snapshot":page})
        } else if r.params["topic"] == "agents" {
            list.clone()
        } else {
            return None;
        };
        Some((Response::ok(r.id, &result).ok()?, vec![]))
    });
}

fn disconnect(rig: &Rig, cx: &mut VisualTestContext) {
    rig.fake.hang_up();
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
}

#[gpui::test]
fn a_cold_start_returns_a_lost_terminal_and_never_launches_from_the_snapshot(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = list_for(cx, live_page(), None, |f| {
        prepare(f);
        subscriptions(f, true);
    });
    wait(cx, |_| !rig.calls(BACK).is_empty());
    click(cx, selector(&live_page()));
    wait(cx, |cx| cx.debug_bounds("open-live").is_some());
    click(cx, "open-live");
    assert!(rig.calls(OPEN).is_empty());
    assert!(rig.calls(STARTED).is_empty());
    rig.expect(BACK, params());
}

fn adopt(cx: &mut TestAppContext, included: bool) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    let pid = driving(&rig, cx);
    wait(cx, |cx| {
        cx.update(|_, cx| live::owner(cx).unwrap().read(cx).registered())
    });
    subscriptions(&rig.fake, included);
    rig.fake
        .answer_with("agents.get", Response::ok(0, &live_page()).unwrap());
    disconnect(&rig, cx);
    assert!(panel(cx).unwrap().terminal.is_none());
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| {
        panel(cx).is_some_and(|p| p.terminal.is_some() && p.note.is_some())
    });
    assert_eq!(rig.calls("agents.get").len(), if included { 1 } else { 2 });
    assert_eq!(rig.calls(OPEN).len(), 1);
    assert_eq!(rig.calls(STARTED).len(), 1);
    assert!(rig.calls(BACK).is_empty());
    let t = panel(cx).unwrap().terminal.unwrap();
    assert_eq!(t.read_with(cx, |t, _| t.pid()), Some(pid));
    click(cx, "hand-back");
    released(&rig, cx);
}

#[gpui::test]
fn reconnect_keeps_the_confirmed_terminal(cx: &mut TestAppContext) {
    adopt(cx, true)
}

#[gpui::test]
fn reconnect_looks_up_a_child_omitted_from_the_bounded_list(cx: &mut TestAppContext) {
    adopt(cx, false)
}

#[gpui::test]
fn disconnect_before_registration_reaps_and_does_not_reregister(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(STARTED));
    click(cx, "open-live");
    driving(&rig, cx);
    subscriptions(&rig.fake, true);
    disconnect(&rig, cx);
    wait(cx, |cx| panel(cx).is_some_and(|p| p.closing));
    cx.executor().advance_clock(Duration::from_secs(1));
    released(&rig, cx);
}

#[gpui::test]
fn a_refused_hand_back_needs_an_explicit_retry(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.answer_with(BACK, refusal()));
    click(cx, "open-live");
    driving(&rig, cx);
    click(cx, "hand-back");
    wait(cx, |cx| cx.debug_bounds("retry-hand-back").is_some());
    rig.expect(BACK, params());
    // The old non-live head is not proof that this return took effect.
    rig.deliver(json!({"topic":"agent:ses_01JFN0000000000INVESTIGAT1","seq":10,"data":{"change":"entry","entry":{"n":9,"at":"2026-12-15T11:25:00Z","what":{"entry":"words","text":"here"}}}}));
    wait(cx, |cx| cx.debug_bounds("entry-9").is_some());
    assert!(cx.debug_bounds("retry-hand-back").is_some());
    rig.fake.answer_with(
        BACK,
        Response::ok(0, &fixtures::investigator().head).unwrap(),
    );
    click(cx, "retry-hand-back");
    assert!(rig.fake.wait_for(BACK, 2));
    assert_eq!(rig.calls(BACK), [params(), params()]);
    wait(cx, no_returns);
    assert!(cx.debug_bounds("field-problem").is_none());
    assert_eq!(rig.calls(STARTED).len(), 1);
}

#[gpui::test]
fn changing_places_keeps_the_same_terminal(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    let t = panel(cx).unwrap().terminal.unwrap();
    cx.simulate_keystrokes("cmd-f6 g i");
    assert!(cx.debug_bounds("hand-back").is_none());
    assert!(rig.calls(BACK).is_empty());
    cx.simulate_keystrokes("g a");
    wait(cx, |cx| {
        cx.debug_bounds(selector(&fixtures::investigator()))
            .is_some()
    });
    click(cx, selector(&fixtures::investigator()));
    wait(cx, |cx| cx.debug_bounds("hand-back").is_some());
    assert_eq!(panel(cx).unwrap().terminal.unwrap(), t);
    click(cx, "hand-back");
    released(&rig, cx);
}

fn no_returns(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| live::owner(cx).unwrap().read(cx).returning() == 0)
}

fn push_list(rig: &Rig, head: &armageddon_proto::local_api::agents::SessionBrief) {
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":head}}));
}

fn push_head(rig: &Rig, page: &AgentSession) {
    rig.deliver(json!({"topic":format!("agent:{}",page.head.id.as_str()),"seq":10,"data":{"change":"head","session":page.head}}));
}

#[gpui::test]
fn another_sockets_live_session_becoming_working_releases_the_refused_return(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = open(cx, live_page(), None, |f| {
        prepare(f);
        subscriptions(f, true);
        f.answer_with(BACK, refusal());
    });
    wait(cx, |cx| cx.debug_bounds("retry-hand-back").is_some());
    let mut working = live_page();
    working.head.state = SessionState::Working { doing: None };
    push_list(&rig, &working.head);
    wait(cx, no_returns);
    assert!(cx.debug_bounds("field-problem").is_none());
    assert!(cx.debug_bounds("retry-hand-back").is_none());
    rig.expect(BACK, params());
    assert!(rig.calls(OPEN).is_empty());
    assert!(rig.calls(STARTED).is_empty());
    push_head(&rig, &working);
    wait(cx, |cx| {
        cx.update(|_, cx| {
            session::get(&working.head.id, cx)
                .is_some_and(|s| matches!(s.head.state, SessionState::Working { .. }))
        })
    });
    click(cx, "open-live");
    driving(&rig, cx);
    click(cx, "hand-back");
    wait(cx, |_| rig.calls(BACK).len() == 2);
}

#[gpui::test]
fn an_early_live_push_belongs_to_the_open_in_progress(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(OPEN));
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    click(cx, "allow-once");
    assert!(rig.calls("agents.answer_permission").is_empty());
    let page = live_page();
    push_list(&rig, &page.head);
    push_head(&rig, &page);
    wait(cx, |cx| {
        cx.update(|_, cx| {
            matches!(
                session::get(&page.head.id, cx).unwrap().head.state,
                SessionState::Live { .. }
            )
        })
    });
    assert!(rig.calls(BACK).is_empty());
    rig.reply(OPEN, offer(rig._dir.path()));
    driving(&rig, cx);
    assert!(rig.calls(BACK).is_empty());
    click(cx, "hand-back");
    released(&rig, cx);
    wait(cx, no_returns);
}

#[gpui::test]
fn a_different_live_id_before_the_reply_never_launches_the_offer(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(OPEN));
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    let mut h = offer(rig._dir.path());
    h["live"] = json!("live_01JFQ000000000000000000002");
    push_head(&rig, &live_page());
    rig.reply(OPEN, h.clone());
    wait(cx, |_| !rig.calls(BACK).is_empty());
    rig.expect(
        BACK,
        json!({"session":params()["session"],"live":h["live"]}),
    );
    assert!(rig.calls(STARTED).is_empty());
}

#[gpui::test]
fn a_reconnect_with_a_different_head_only_retires_our_child(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    wait(cx, |cx| {
        cx.update(|_, cx| live::owner(cx).unwrap().read(cx).registered())
    });
    disconnect(&rig, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| panel(cx).is_none());
    assert!(rig.calls(BACK).is_empty());
    assert_eq!(rig.calls(STARTED).len(), 1);
    assert!(no_returns(cx));
}

#[gpui::test]
fn closing_the_owning_window_ends_the_terminal(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    let closed = std::cell::Cell::new(false);
    wait(cx, |cx| {
        if !closed.replace(true) {
            cx.update(|w, _| w.remove_window());
        }
        !rig.calls(BACK).is_empty()
    });
    rig.expect(BACK, params());
    fs::File::open(rig._dir.path().join("pid"))
        .unwrap()
        .try_lock()
        .unwrap();
}

#[gpui::test]
fn quit_ends_the_program_before_the_app_goes_away(cx: &mut TestAppContext) {
    // end_all is process-wide. Isolate it from tests with other terminals.
    const NAME: &str = "agents::tests::live_tests::quit_ends_the_program_before_the_app_goes_away";
    if std::env::var("ISOLATED_QUIT").as_deref() != Ok(NAME) {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env_clear()
            .env("ISOLATED_QUIT", NAME)
            .env("TMPDIR", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let (rig, cx) = screen(cx, |_| {});
    cx.cx.update(crate::app::install_terminal_quit);
    click(cx, "open-live");
    driving(&rig, cx);
    let pid = fs::File::open(rig._dir.path().join("pid")).unwrap();
    assert!(pid.try_lock().is_err());
    cx.cx.quit();
    pid.try_lock().unwrap();
}

#[gpui::test]
fn failed_reconciliation_keeps_the_child_frozen_for_manual_return(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    wait(cx, |cx| {
        cx.update(|_, cx| live::owner(cx).unwrap().read(cx).registered())
    });
    subscriptions(&rig.fake, false);
    rig.fake.answer_with("agents.get", refusal());
    disconnect(&rig, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| {
        panel(cx).is_some_and(|p| {
            p.terminal.is_none()
                && !p.closing
                && p.note.is_some_and(|n| n.starts_with("Couldn’t confirm"))
        })
    });
    assert!(rig.calls(BACK).is_empty());
    click(cx, "hand-back");
    released(&rig, cx);
}

#[gpui::test]
fn a_fresh_push_beats_a_late_reconciliation_read(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    wait(cx, |cx| {
        cx.update(|_, cx| live::owner(cx).unwrap().read(cx).registered())
    });
    subscriptions(&rig.fake, false);
    rig.fake.silence("agents.get");
    disconnect(&rig, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |_| rig.calls("agents.get").len() == 2);
    push_list(&rig, &live_page().head);
    wait(cx, |cx| panel(cx).is_some_and(|p| p.terminal.is_some()));
    let req = rig
        .fake
        .received()
        .into_iter()
        .rev()
        .find(|r| r.method == "agents.get")
        .unwrap();
    rig.deliver(json!({"id":req.id,"result":fixtures::investigator()}));
    rig.deliver(json!({"topic":"agent:ses_01JFN0000000000INVESTIGAT1","seq":10,"data":{"change":"entry","entry":{"n":9,"at":"2026-12-15T11:25:00Z","what":{"entry":"words","text":"here"}}}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            session::get(&live_page().head.id, cx)
                .is_some_and(|p| p.entries.iter().any(|e| e.n == 9))
        })
    });
    assert!(panel(cx).is_some_and(|p| p.terminal.is_some()));
    click(cx, "hand-back");
    released(&rig, cx);
}

fn bounded(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    list_for(cx, fixtures::coder().0, None, |f| {
        prepare(f);
        subscriptions(f, false);
    })
}

fn refresh_list(rig: &Rig, cx: &mut VisualTestContext) {
    let epoch = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .sessions
                .list_epoch
        })
    };
    let old = epoch(cx);
    rig.deliver(json!({"topic":"lagged","data":{"topic":"agents","missed":1}}));
    wait(cx, |cx| epoch(cx) > old);
}

#[gpui::test]
fn a_lagged_snapshot_recovers_a_terminal_missing_at_startup_once(cx: &mut TestAppContext) {
    let (rig, cx) = bounded(cx);
    assert!(rig.calls(BACK).is_empty());
    let mut future = live_page();
    if let SessionState::Live { since, .. } = &mut future.head.state {
        *since = "2027-01-01T00:00:00Z".parse().unwrap();
    }
    publish(&rig.fake, future, true, 0);
    refresh_list(&rig, cx);
    click(cx, selector(&live_page()));
    wait(cx, |cx| cx.debug_bounds("open-live").is_some());
    rig.expect(BACK, params());
    wait(cx, no_returns);
    // The reply beat the push. Both the list and detail still show Live.
    refresh_list(&rig, cx);
    refresh_list(&rig, cx);
    rig.expect(BACK, params());
    assert!(rig.calls(OPEN).is_empty());
    assert!(rig.calls(STARTED).is_empty());
}

#[gpui::test]
fn a_push_can_reveal_an_old_live_even_when_the_list_stays_bounded(cx: &mut TestAppContext) {
    let (rig, cx) = list_for(cx, fixtures::coder().0, None, |f| {
        prepare(f);
        subscriptions_with_more(f, false, 2);
    });
    push_list(&rig, &live_page().head);
    wait(cx, |cx| cx.debug_bounds(selector(&live_page())).is_some());
    rig.expect(BACK, params());
    wait(cx, no_returns);
    refresh_list(&rig, cx);
    push_list(&rig, &live_page().head);
    wait(cx, |cx| cx.debug_bounds(selector(&live_page())).is_some());
    refresh_list(&rig, cx);
    rig.expect(BACK, params());
}

#[gpui::test]
fn a_fresh_session_snapshot_also_finds_the_omitted_terminal(cx: &mut TestAppContext) {
    let (rig, cx) = bounded(cx);
    let id = live_page().head.id;
    cx.update(|_, cx| {
        Store::global(cx)
            .unwrap()
            .update(cx, |s, cx| s.watch(Topic::Agent(id.clone()), cx))
    });
    wait(cx, |cx| {
        cx.update(|_, cx| ready(&id, Capability::Decide, cx))
    });
    rig.expect(BACK, params());
    wait(cx, no_returns);
    subscriptions(&rig.fake, true);
    refresh_list(&rig, cx);
    refresh_list(&rig, cx);
    rig.expect(BACK, params());
}

#[gpui::test]
fn already_visible_sessions_going_live_are_not_recovered(cx: &mut TestAppContext) {
    let (rig, cx) = bounded(cx);
    let mut coder = fixtures::coder().0.head;
    // A row already known as non-live changes even on the same clock tick.
    coder.state = live_page().head.state;
    push_list(&rig, &coder);
    refresh_list(&rig, cx);
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn a_complete_initial_list_ends_recovery_for_this_connection(cx: &mut TestAppContext) {
    let (rig, cx) = list_for(cx, fixtures::investigator(), None, prepare);
    push_list(&rig, &live_page().head);
    subscriptions(&rig.fake, true);
    refresh_list(&rig, cx);
    refresh_list(&rig, cx);
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn a_bounded_refresh_does_not_reclaim_an_opening_or_a_running_terminal(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        prepare(f);
        f.silence(OPEN);
        publish(f, fixtures::investigator(), true, 2);
    });
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    subscriptions_with_more(&rig.fake, true, 2);
    refresh_list(&rig, cx);
    assert!(rig.calls(BACK).is_empty());
    rig.reply(OPEN, offer(rig._dir.path()));
    driving(&rig, cx);
    refresh_list(&rig, cx);
    assert!(rig.calls(BACK).is_empty());
    click(cx, "hand-back");
    released(&rig, cx);
    wait(cx, no_returns);
    refresh_list(&rig, cx);
    refresh_list(&rig, cx);
    rig.expect(BACK, params());
}

#[gpui::test]
fn a_foreign_refusal_cannot_exhaust_recovery_of_an_omitted_live(cx: &mut TestAppContext) {
    let (rig, cx) = bounded(cx);
    // One omission, then an unknown session from another connection.
    // Even its time and the original session's time are identical.
    let mut other = live_page().head;
    other.id = "ses_01JFN0000000000INVESTIGAT2".parse().unwrap();
    let foreign = json!({"session":other.id, "live":params()["live"]});
    rig.fake.answer_with(BACK, refusal());
    push_list(&rig, &other);
    wait(cx, |cx| {
        cx.update(|_, cx| live::owner(cx).unwrap().read(cx).retry(&other.id).is_some())
    });
    rig.expect(BACK, foreign.clone());
    refresh_list(&rig, cx);
    push_list(&rig, &other);
    refresh_list(&rig, cx);
    rig.expect(BACK, foreign.clone());
    rig.fake.answer_with(
        BACK,
        Response::ok(0, &fixtures::investigator().head).unwrap(),
    );
    subscriptions(&rig.fake, true);
    refresh_list(&rig, cx);
    refresh_list(&rig, cx);
    assert_eq!(rig.calls(BACK), [foreign, params()]);
    assert!(rig.calls(OPEN).is_empty());
    assert!(rig.calls(STARTED).is_empty());
}

#[gpui::test]
fn a_bound_head_retires_an_outstanding_offer_without_spawning_or_returning(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = screen(cx, |f| f.silence(OPEN));
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    let mut page = live_page();
    page.head.automatic_review = true;
    push_head(&rig, &page);
    wait(cx, |cx| cx.debug_bounds("open-live").is_none());
    rig.reply(OPEN, offer(rig._dir.path()));
    wait(cx, |cx| {
        cx.update(|_, cx| !live::owner(cx).unwrap().read(cx).opening(&page.head.id))
    });
    assert!(panel(cx).is_none());
    cx.simulate_keystrokes("escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls(STARTED).is_empty());
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn recovery_skips_a_contradictory_automatic_live_head(cx: &mut TestAppContext) {
    let mut page = live_page();
    page.head.automatic_review = true;
    let (rig, cx) = open(cx, page.clone(), None, |f| {
        prepare(f);
        publish(f, page.clone(), true, 0);
    });
    assert!(cx.debug_bounds("retry-hand-back").is_none());
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn a_review_push_leaves_the_other_terminal_and_its_focus_alone(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |_| {});
    click(cx, "open-live");
    driving(&rig, cx);
    let page = fixtures::reviewer(fixtures::Review::Done, true);
    push_list(&rig, &page.head);
    wait(cx, |cx| cx.update(|_, cx| restricted(&page.head.id, cx)));
    let term = panel(cx).unwrap().terminal.unwrap();
    assert!(cx.update(|w, cx| term.focus_handle(cx).is_focused(w)));
    assert!(rig.calls(BACK).is_empty());
    click(cx, "hand-back");
    released(&rig, cx);
}

#[gpui::test]
fn an_incident_list_push_retires_a_pending_live_offer(cx: &mut TestAppContext) {
    let (rig, cx) = screen(cx, |f| f.silence(OPEN));
    click(cx, "open-live");
    assert!(rig.fake.wait_for(OPEN, 1));
    let (p, _) = fixtures::incident();
    push_list(&rig, &p.head);
    wait(cx, |cx| cx.debug_bounds("open-live").is_none());
    rig.reply(OPEN, offer(rig._dir.path()));
    wait(cx, |cx| {
        cx.update(|_, cx| !live::owner(cx).unwrap().read(cx).opening(&p.head.id))
    });
    assert!(panel(cx).is_none());
    assert!(rig.calls(STARTED).is_empty());
    assert!(rig.calls(BACK).is_empty());
}

#[gpui::test]
fn recovery_does_not_return_an_automatic_incident(cx: &mut TestAppContext) {
    let mut p = live_page();
    p.head.automatic_incident = true;
    let (rig, cx) = open(cx, p.clone(), None, |f| {
        prepare(f);
        publish(f, p.clone(), true, 0);
    });
    assert!(cx.debug_bounds("retry-hand-back").is_none());
    assert!(rig.calls(BACK).is_empty());
}
