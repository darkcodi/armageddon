use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle},
    },
    clock::Clock,
    keys,
};
use armageddon_proto::local_api::{
    agents::{AgentSession, SessionChange, SessionState, asks::AskRow, transcript::EntryWhat},
    wire::Response,
};
use gpui::{TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
fn every_session_state_has_its_own_words_and_glyph() {
    use words::{Glyph::*, Tone};
    let states: Vec<SessionState> =
        serde_json::from_value(fixtures::read("objects/agent-states.json")).unwrap();
    let rows = [
        (Paused, "Queued", Tone::Muted, "Waiting for a slot"),
        (Paused, "Queued", Tone::Muted, "Daily budget reached"),
        (Spinner, "Working", Tone::Accent, "running"),
        (Spinner, "Working", Tone::Accent, ""),
        (
            Dot,
            "Needs you",
            Tone::Needs,
            "wants to run a Splunk search",
        ),
        (
            Dot,
            "Needs you",
            Tone::Needs,
            "Round once on the invoice total, or keep rounding each line and add a correction line?",
        ),
        (Hollow, "Idle", Tone::Muted, ""),
        (Live, "Live", Tone::Muted, ""),
        (Done, "Done", Tone::Muted, "1 finding, 2 nitpicks held back"),
        (Done, "Done", Tone::Muted, ""),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "the build broke after a rebase",
        ),
        (Failed, "Failed", Tone::Failed, "Run budget reached"),
        (Failed, "Failed", Tone::Failed, "Exited with status 1"),
        (Failed, "Failed", Tone::Failed, "Stopped by signal 9"),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "Lost the connection to tools",
        ),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "Armageddon stopped during the run",
        ),
        (Hollow, "Stopped by you", Tone::Muted, ""),
    ];
    assert_eq!(states.len(), rows.len());
    for (s, want) in states.iter().zip(rows) {
        let actual = words::status(s);
        assert_eq!(
            (
                actual.glyph,
                actual.word,
                actual.tone,
                actual.detail.as_str()
            ),
            want
        );
        assert_eq!(actual.tone == Tone::Needs, s.needs_you());
    }
    assert_eq!(
        words::status(&states[2]).code.as_deref(),
        Some("cargo test -p billing")
    );
}

#[test]
fn replacement_and_older_pages_preserve_the_reading_order() {
    let mut data = data::Sessions::default();
    let mut s = fixtures::investigator();
    let id = s.head.id.clone();
    let older = s.entries.split_off(3);
    let mut changed = s.entries[1].clone();
    changed.what = EntryWhat::Words {
        text: "replaced".into(),
    };
    data.session_snapshot(Some(s));
    data.push(
        &id,
        SessionChange::Entry {
            entry: Box::new(changed.clone()),
        },
    );
    data.older(
        armageddon_proto::local_api::agents::transcript::TranscriptPage {
            entries: older,
            next: None,
        },
    );
    let entries = data.open.unwrap().entries;
    assert_eq!(
        entries.iter().map(|e| e.n).collect::<Vec<_>>(),
        (1..=8).collect::<Vec<_>>()
    );
    assert_eq!(entries[6], changed);
}

#[test]
fn only_backticks_style_words_and_invisible_controls_are_spelled_out() {
    use crate::inbox::markdown::Block;
    let blocks =
        transcript::paragraphs("<img> **bold** [click](file://x) \u{202e}\u{1b}\n\n`code`!");
    assert_eq!(blocks.len(), 2);
    let Block::Text(first) = &blocks[0] else {
        panic!()
    };
    assert_eq!(
        first[0].text,
        "<img> **bold** [click](file://x) \\u{202e}\\u{1b}"
    );
    assert_eq!(first[0].look, Default::default());
    let Block::Text(second) = &blocks[1] else {
        panic!()
    };
    assert!(second.iter().any(|p| p.look.code && p.text == "code"));
}

struct Rig {
    shell: Entity<crate::shell::Shell>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    let (tx, rx) = flume::unbounded();
    let _watch = cx.update(|_, cx| {
        cx.observe(&Store::global(cx).unwrap(), move |_, _| {
            let _ = tx.send(());
        })
    });
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < until, "Agents did not settle");
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let b = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

fn selector(page: &AgentSession) -> &'static str {
    match page.head.id.as_str() {
        "ses_01JFN0000000000INVESTIGAT1" => "session-ses_01JFN0000000000INVESTIGAT1",
        "ses_01JFN000000000000000CODER2" => "session-ses_01JFN000000000000000CODER2",
        "ses_01JFN000000000000REVIEWER1" => "session-ses_01JFN000000000000REVIEWER1",
        _ => panic!("no fixture for this session"),
    }
}

fn list_for(
    cx: &mut TestAppContext,
    page: AgentSession,
    ask: Option<AskRow>,
    setup: impl FnOnce(&FakeDaemon),
) -> (Rig, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let topic = format!("agent:{}", page.head.id.as_str());
    let selector = selector(&page);
    fake.silence("agents.open_live");
    fake.answer_with("agents.get", Response::ok(0, &page).unwrap());
    if let Some(ask) = ask {
        fake.answer_with("agents.waiting", Response::ok(0, &ask).unwrap());
    }
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != topic {
            return None;
        }
        Some((
            Response::ok(r.id, &json!({"topic":topic,"seq":9,"snapshot":page})).ok()?,
            vec![],
        ))
    });
    setup(&fake);
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_secs(1)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("test"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        keys::bind(cx);
        cx.set_global(Clock::Fixed("2026-12-15T11:26:30Z".parse().unwrap()));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
        live::install(cx);
    });
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let shell = crate::app::main_shell(Default::default(), window, cx);
        view = Some(shell.clone());
        gpui_component::Root::new(shell, window, cx)
    });
    cx.update(|w, _| w.activate_window());
    cx.simulate_resize(size(px(1440.), px(900.)));
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });
    cx.simulate_keystrokes("g a");
    wait(cx, |cx| cx.debug_bounds(selector).is_some());
    (
        Rig {
            fake,
            shell: view.unwrap(),
            _dir: dir,
        },
        cx,
    )
}

fn open(
    cx: &mut TestAppContext,
    page: AgentSession,
    ask: Option<AskRow>,
    setup: impl FnOnce(&FakeDaemon),
) -> (Rig, &mut VisualTestContext) {
    let selector = selector(&page);
    let (rig, cx) = list_for(cx, page, ask, setup);
    click(cx, selector);
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .sessions
                .session_epoch
                >= 2
        })
    });
    (rig, cx)
}

impl Rig {
    fn calls(&self, m: &str) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == m)
            .map(|r| r.params)
            .collect()
    }
    fn expect(&self, m: &str, want: Value) {
        assert!(self.fake.wait_for(m, 1), "{m}");
        assert_eq!(self.calls(m), [want]);
    }
}

fn permission(cx: &mut TestAppContext, buttons: &[&'static str], want: Value) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        f.silence("agents.answer_permission")
    });
    assert!(cx.debug_bounds("agent-message").is_none());
    assert!(rig.calls("agents.waiting").is_empty());
    for &id in buttons {
        click(cx, id);
    }
    if want["choice"] == "deny_and_explain" {
        cx.simulate_input("try again");
        click(cx, "ask-submit");
    }
    assert!(cx.debug_bounds("ask-busy").is_some());
    rig.expect(
        "agents.answer_permission",
        json!({"ask":"ask_01JFQ00000000000000SPLUNK1","choice":want}),
    );
}

#[gpui::test]
fn allow_once_is_one_call_even_when_pressed_twice(cx: &mut TestAppContext) {
    permission(
        cx,
        &["allow-once", "allow-once"],
        json!({"choice":"allow_once"}),
    );
}
#[gpui::test]
fn an_offered_rule_can_be_made(cx: &mut TestAppContext) {
    permission(
        cx,
        &["permission-menu", "allow-always"],
        json!({"choice":"always_allow"}),
    );
}
#[gpui::test]
fn deny_once(cx: &mut TestAppContext) {
    permission(cx, &["deny"], json!({"choice":"deny"}));
}
#[gpui::test]
fn deny_and_explain(cx: &mut TestAppContext) {
    permission(
        cx,
        &["permission-menu", "deny-explain"],
        json!({"choice":"deny_and_explain","words":"try again"}),
    );
}

fn question(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (s, a) = fixtures::coder();
    let got = json!({"session":s.head.id,"ask":a.id});
    let (rig, cx) = open(cx, s, Some(a), |f| f.silence("agents.answer_question"));
    wait(cx, |cx| cx.debug_bounds("choice-1").is_some());
    rig.expect("agents.waiting", got);
    (rig, cx)
}
#[gpui::test]
fn a_choice_uses_its_zero_based_index(cx: &mut TestAppContext) {
    let (rig, cx) = question(cx);
    click(cx, "choice-1");
    rig.expect(
        "agents.answer_question",
        json!({"ask":"ask_01JFQ000000000000ROUNDING1","answer":{"answer":"choice","index":1}}),
    );
}
#[gpui::test]
fn writing_sends_the_words(cx: &mut TestAppContext) {
    let (rig, cx) = question(cx);
    click(cx, "write-answer");
    cx.simulate_input("Again");
    click(cx, "ask-submit");
    rig.expect(
        "agents.answer_question",
        json!({"ask":"ask_01JFQ000000000000ROUNDING1","answer":{"answer":"words","text":"Again"}}),
    );
}
#[gpui::test]
fn later_sends_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = question(cx);
    click(cx, "later");
    assert!(rig.fake.wait(|rs| rs.iter().any(|r| {
        r.method == "unsubscribe"
            && r.params["topic"]
                .as_str()
                .is_some_and(|t| t.starts_with("agent:"))
    })));
    assert!(rig.calls("agents.answer_question").is_empty());
}

#[gpui::test]
fn refusal_is_said_in_the_bar(cx: &mut TestAppContext) {
    let (_rig, cx) = open(cx, fixtures::investigator(), None, |fake| {
        fake.answer_with(
            "agents.answer_permission",
            serde_json::from_value(
                json!({"id":0,"error":{"code":"conflict","message":"do not display"}}),
            )
            .unwrap(),
        );
    });
    click(cx, "deny");
    wait(cx, |cx| cx.debug_bounds("field-problem").is_some());
    assert!(cx.debug_bounds("deny").is_some());
}

#[gpui::test]
fn send_goes_to_this_session(cx: &mut TestAppContext) {
    let mut page = fixtures::investigator();
    page.head.state = SessionState::Idle;
    let want = json!({"session":page.head.id,"text":"again"});
    let (rig, cx) = open(cx, page, None, |_| {});
    click(cx, "agent-message");
    cx.simulate_input("again");
    click(cx, "agent-send");
    rig.expect("agents.message", want);
}

#[gpui::test]
fn live_does_not_send(cx: &mut TestAppContext) {
    let mut page = fixtures::investigator();
    page.head.state =
        serde_json::from_value(fixtures::read("objects/agent-states.json")[7].clone()).unwrap();
    let (rig, cx) = open(cx, page, None, |_| {});
    click(cx, "agent-message");
    cx.simulate_input("hello");
    click(cx, "agent-send");
    assert!(rig.calls("agents.message").is_empty());
}

use armageddon_proto::local_api::agents::{
    AgentList, AgentsChange,
    asks::{Answer, AskBrief, AskWhat, PermissionChoice},
};

impl Rig {
    fn deliver(&self, value: Value) {
        let line = armageddon_proto::local_api::wire::encode_line(&value).unwrap();
        self.fake.send(&line).unwrap();
    }

    fn reply(&self, method: &str, result: Value) {
        let id = self
            .fake
            .received()
            .into_iter()
            .find(|r| r.method == method)
            .unwrap()
            .id;
        self.deliver(json!({"id":id,"result":result}));
    }
}

fn whole() -> AskRow {
    serde_json::from_value(
        fixtures::read("methods/agents.waiting.json")["response"]["result"].take(),
    )
    .unwrap()
}

#[gpui::test]
fn two_callbacks_before_the_next_frame_send_once(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        f.silence("agents.answer_permission")
    });
    let bar = cx.update(|_, cx| cx.new(|_| ask::AskBar::new(whole())));
    cx.update(|_, cx| {
        bar.update(cx, |bar, cx| {
            for _ in 0..2 {
                bar.answer(Answer::Permission(PermissionChoice::AllowOnce), cx);
            }
        })
    });
    // Stop is a barrier on the same connection.
    click(cx, "session-menu");
    click(cx, "agent-stop");
    rig.expect("agents.stop", json!({"session": whole().session}));
    assert_eq!(rig.calls("agents.answer_permission").len(), 1);
}

#[gpui::test]
fn an_ended_entry_retires_the_bar_before_the_head_or_the_reply(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        f.silence("agents.answer_permission")
    });
    click(cx, "deny");
    assert!(rig.fake.wait_for("agents.answer_permission", 1));
    let pushes = fixtures::read("topics/agent.json")["pushes"].take();
    rig.deliver(pushes[0].clone());
    wait(cx, |cx| cx.debug_bounds("entry-9").is_some());
    assert!(cx.debug_bounds("deny").is_none());
    assert!(cx.debug_bounds("agent-message").is_none());
    rig.deliver(pushes[1].clone());
    wait(cx, |cx| cx.debug_bounds("agent-message").is_some());
    rig.reply(
        "agents.answer_permission",
        pushes[0]["data"]["entry"]["what"]["ask"].clone(),
    );
    rig.deliver(pushes[2].clone());
    wait(cx, |cx| cx.debug_bounds("entry-10").is_some());
    assert!(cx.debug_bounds("agent-message").is_some());
    assert!(cx.debug_bounds("field-problem").is_none());
}

#[gpui::test]
fn removing_an_inbox_ask_retires_its_controls(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |_| {});
    assert!(cx.debug_bounds("deny").is_some());
    let ask =
        fixtures::read("topics/agent.json")["pushes"][0]["data"]["entry"]["what"]["ask"].take();
    rig.deliver(json!({"topic":"inbox","seq":5121,"data":{"change":"ask_removed","ask":ask}}));
    wait(cx, |cx| cx.debug_bounds("deny").is_none());
    assert!(cx.debug_bounds("agent-message").is_none());
    assert!(rig.calls("agents.waiting").is_empty());
}

#[gpui::test]
fn a_late_full_row_does_not_replace_a_new_head(cx: &mut TestAppContext) {
    let (mut page, ask) = fixtures::coder();
    page.head.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief::of(&ask)),
    };
    let mut head = page.head.clone();
    let (rig, cx) = open(cx, page, None, |f| f.silence("agents.waiting"));
    assert!(rig.fake.wait_for("agents.waiting", 1));
    assert!(cx.debug_bounds("write-answer").is_none());
    assert!(cx.debug_bounds("agent-message").is_none());
    head.state = SessionState::Idle;
    let topic = format!("agent:{}", head.id.as_str());
    rig.deliver(json!({"topic":topic,"seq":10,"data":{"change":"head","session":head}}));
    wait(cx, |cx| cx.debug_bounds("agent-message").is_some());
    rig.reply("agents.waiting", json!(ask));
    rig.deliver(json!({"topic":topic,"seq":11,"data":{"change":"entry","entry":{"n":5,"at":"2026-12-15T11:25:00Z","what":{"entry":"words","text":"done"}}}}));
    wait(cx, |cx| cx.debug_bounds("entry-5").is_some());
    assert!(cx.debug_bounds("write-answer").is_none());
    assert!(cx.debug_bounds("agent-message").is_some());
}

#[gpui::test]
fn wrong_session_or_ask_never_enables_an_answer(cx: &mut TestAppContext) {
    let (page, mut row) = fixtures::coder();
    let id = row.session.clone();
    row.session = whole().session;
    let (rig, cx) = open(cx, page, Some(row.clone()), |_| {});
    wait(cx, |cx| cx.debug_bounds("ask-reload").is_some());
    assert!(cx.debug_bounds("choice-1").is_none());
    row.session = id;
    row.id = whole().id;
    rig.fake
        .answer_with("agents.waiting", Response::ok(0, &row).unwrap());
    click(cx, "ask-reload");
    assert!(rig.fake.wait_for("agents.waiting", 2));
    wait(cx, |cx| cx.debug_bounds("ask-reload").is_some());
    assert!(cx.debug_bounds("choice-1").is_none());
    assert!(cx.debug_bounds("agent-message").is_none());
}

#[gpui::test]
fn read_alone_cannot_allow_or_stop(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        let mut hello = fixtures::read("methods/hello.json")["response"].take();
        hello["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello).unwrap());
    });
    click(cx, "open-live");
    assert!(rig.calls("agents.open_live").is_empty());
    click(cx, "allow-once");
    assert!(cx.debug_bounds("ask-busy").is_none());
    click(cx, "session-menu");
    click(cx, "agent-stop");
    cx.simulate_keystrokes("escape escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.answer_permission").is_empty());
    assert!(rig.calls("agents.stop").is_empty());
}

#[gpui::test]
fn a_long_unbroken_call_wraps_and_only_offers_the_rule_it_has(cx: &mut TestAppContext) {
    let (mut page, _) = fixtures::coder();
    let mut ask = whole();
    ask.session = page.head.id.clone();
    let AskWhat::Permission(p) = &mut ask.what else {
        panic!()
    };
    p.always_allow = None;
    let long = "z".repeat(6000);
    p.call = armageddon_proto::local_api::agents::asks::Call::Bash {
        command: long.clone(),
        blocked_path: None,
        reason: None,
    };
    assert_eq!(ask::call_text(p), format!("{}\n{long}", p.tool.text));
    page.head.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief::of(&ask)),
    };
    let (_rig, cx) = open(cx, page, Some(ask), |_| {});
    cx.simulate_resize(size(px(1024.), px(680.)));
    wait(cx, |cx| cx.debug_bounds("permission-call").is_some());
    let call = cx.debug_bounds("permission-call").unwrap();
    assert!(call.size.height > px(1000.), "{call:?}");
    assert!(call.right() <= px(1024.));
    assert!(cx.debug_bounds("allow-once").unwrap().bottom() <= px(680.));
    click(cx, "permission-menu");
    assert!(cx.debug_bounds("allow-always").is_none());
    let explain = cx.debug_bounds("deny-explain").unwrap();
    assert!(explain.bottom() <= px(680.), "{explain:?}");
}

#[gpui::test]
fn paging_back_keeps_the_first_visible_entry_in_place(cx: &mut TestAppContext) {
    let mut page = fixtures::investigator();
    let entry = page.entries[0].clone();
    let entries = |start, end| {
        (start..=end)
            .rev()
            .map(|n| {
                let mut entry = entry.clone();
                entry.n = n;
                entry.what = EntryWhat::Words {
                    text: format!("line {n}"),
                };
                entry
            })
            .collect::<Vec<_>>()
    };
    page.entries = entries(51, 100);
    page.next = Some(serde_json::from_value(json!("old")).unwrap());
    let want = json!({"session":page.head.id,"before":"old","limit":50});
    let (rig, cx) = open(cx, page, None, |f| f.silence("agents.transcript"));
    // Each wheel movement measures the next stretch of a variable-height list.
    for _ in 0..12 {
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(px(700.), px(450.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(300.))),
            ..Default::default()
        });
        cx.run_until_parked();
        if cx.debug_bounds("entry-51").is_some() {
            break;
        }
    }
    assert!(cx.debug_bounds("entry-51").is_some());
    rig.expect("agents.transcript", want);
    let y = cx.debug_bounds("entry-51").unwrap().top();
    rig.reply("agents.transcript", json!({"entries":entries(1,50)}));
    wait(cx, |cx| cx.debug_bounds("older-entries").is_none());
    assert_eq!(cx.debug_bounds("entry-51").unwrap().top(), y);
}

#[gpui::test]
fn earlier_pages_and_retry_use_the_selected_row(cx: &mut TestAppContext) {
    let (rig, cx) = open(cx, fixtures::investigator(), None, |f| {
        f.silence("agents.retry")
    });
    cx.simulate_keystrokes("escape");
    click(cx, "earlier");
    wait(cx, |cx| {
        cx.debug_bounds("session-ses_01JFN0000000000000DRAFTER0")
            .is_some()
    });
    rig.expect(
        "agents.list",
        json!({"before":"agents-p1-08:42","limit":50}),
    );
    click(cx, "retry-session");
    rig.expect(
        "agents.retry",
        json!({"session":"ses_01JFN000000000000000CODER1"}),
    );
    assert_eq!(rig.calls("agents.get").len(), 1);
}

#[test]
fn list_updates_keep_the_daemons_order_and_ask_again_on_a_tie() {
    let snapshot: AgentList = serde_json::from_value(
        fixtures::read("topics/agents.json")["response"]["result"]["snapshot"].take(),
    )
    .unwrap();
    let mut rows = data::Sessions::default();
    rows.list_snapshot(Some(snapshot.clone()));
    let mut coder = snapshot.current[1].clone();
    coder.state = SessionState::Idle;
    let change = |s| AgentsChange::Changed {
        session: Box::new(s),
    };
    assert!(!rows.change(change(coder.clone())));
    coder.started_at = snapshot.current[2].started_at;
    assert!(rows.change(change(coder.clone())));
    rows.change(AgentsChange::Removed { id: coder.id });
    let list = rows.list.unwrap();
    assert_eq!(
        list.current,
        [snapshot.current[0].clone(), snapshot.current[2].clone()]
    );
    assert_eq!(list.earlier, snapshot.earlier);
}

// GPUI activates a focused button on release, provided focus hasn't moved.
fn enter(cx: &mut VisualTestContext, down: bool) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    if down {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        });
    } else {
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    }
    cx.run_until_parked();
}

fn tabs(cx: &mut VisualTestContext, n: usize) {
    for _ in 0..n {
        cx.simulate_keystrokes("tab");
    }
}

fn activate(cx: &mut VisualTestContext) {
    enter(cx, true);
    enter(cx, false);
}

fn keyboard_choice(cx: &mut TestAppContext, index: usize) {
    let (s, a) = fixtures::coder();
    let (rig, cx) = list_for(cx, s.clone(), Some(a.clone()), |f| {
        f.silence("agents.answer_question")
    });
    // After G A, three places, five workstreams, health, Settings, Investigator, Coder.
    tabs(cx, 12);
    activate(cx);
    assert!(
        cx.debug_bounds("session-ses_01JFN000000000000000CODER2")
            .is_none(),
        "Coder opened"
    );
    wait(cx, |cx| cx.debug_bounds("choice-1").is_some());
    rig.expect("agents.get", json!({"session":s.head.id}));
    tabs(cx, 4 + index);
    activate(cx);
    assert!(cx.debug_bounds("ask-busy").is_some());
    rig.expect(
        "agents.answer_question",
        json!({"ask":a.id,"answer":{"answer":"choice","index":index}}),
    );
}

#[gpui::test]
fn tab_opens_coder_and_chooses_first_answer(cx: &mut TestAppContext) {
    keyboard_choice(cx, 0);
}
#[gpui::test]
fn tab_opens_coder_and_chooses_second_answer(cx: &mut TestAppContext) {
    keyboard_choice(cx, 1);
}

#[gpui::test]
fn tab_to_retry_never_opens_the_row(cx: &mut TestAppContext) {
    let (rig, cx) = list_for(cx, fixtures::investigator(), None, |f| {
        f.silence("agents.retry")
    });
    tabs(cx, 17);
    activate(cx);
    assert!(cx.debug_bounds("retry-session").is_some());
    rig.expect(
        "agents.retry",
        json!({"session":"ses_01JFN000000000000000CODER1"}),
    );
    assert!(rig.calls("agents.get").is_empty());
}

#[gpui::test]
fn a_key_held_across_replacement_does_not_answer_the_next_question(cx: &mut TestAppContext) {
    let (mut page, mut row) = fixtures::coder();
    let (rig, cx) = question(cx);
    tabs(cx, 4);
    enter(cx, true);
    row.id = whole().id;
    page.head.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief::of(&row)),
    };
    rig.fake
        .answer_with("agents.waiting", Response::ok(0, &row).unwrap());
    rig.deliver(json!({"topic":format!("agent:{}",page.head.id.as_str()),"seq":10,"data":{"change":"head","session":page.head}}));
    wait(cx, |cx| {
        rig.calls("agents.waiting").len() == 2 && cx.debug_bounds("choice-1").is_some()
    });
    enter(cx, false);
    activate(cx);
    assert!(cx.debug_bounds("ask-busy").is_none());
    click(cx, "later");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.answer_question").is_empty());
}

#[gpui::test]
fn tab_skips_read_only_answers_and_reaches_later(cx: &mut TestAppContext) {
    let (s, a) = fixtures::coder();
    let (rig, cx) = open(cx, s, Some(a), |f| {
        let mut hello = fixtures::read("methods/hello.json")["response"].take();
        hello["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello).unwrap());
    });
    wait(cx, |cx| cx.debug_bounds("choice-1").is_some());
    tabs(cx, 3);
    activate(cx);
    assert!(cx.debug_bounds("later").is_none());
    assert!(rig.calls("agents.answer_question").is_empty());
}

#[test]
fn tool_bridge_and_command_are_literal_and_include_the_reason() {
    let AskWhat::Permission(mut p) = whole().what else {
        panic!()
    };
    let text = ask::call_text(&p);
    assert!(
        text.starts_with("mcp__armageddon__bridge_request\nsplunk search\n{"),
        "{text}"
    );
    assert!(ask::explanation(&p.call).unwrap().contains("p95"));
    p.tool.text = "Bash".into();
    p.call = serde_json::from_value(json!({"call":"bash","command":"echo \u{202e}abc\t\nnext","reason":{"text":"why","chars":3},"blocked_path":{"text":"a\u{202e}","chars":2}})).unwrap();
    assert_eq!(ask::call_text(&p), "Bash\necho \\u{202e}abc\\u{9}\nnext");
    assert_eq!(
        ask::explanation(&p.call).unwrap(),
        "Outside the working folders · a\\u{202e}\nwhy"
    );
}

#[path = "live_tests.rs"]
mod live_tests;

#[gpui::test]
fn palette_does_not_leave_an_agents_message(cx: &mut TestAppContext) {
    let mut page = fixtures::investigator();
    page.head.state = SessionState::Idle;
    let want = json!({"session":page.head.id,"text":"again"});
    let (rig, cx) = open(cx, page, None, |_| {});
    click(cx, "agent-message");
    cx.simulate_input("ag");
    click(cx, "search-tool");
    assert!(cx.debug_bounds("palette-row-0").is_some());
    cx.simulate_keystrokes("down");
    activate(cx);
    assert!(cx.debug_bounds("palette-message").is_some());
    cx.simulate_keystrokes("escape");
    cx.simulate_input("ain");
    assert!(rig.calls("agents.message").is_empty());
    click(cx, "agent-send");
    rig.expect("agents.message", want);
}

#[path = "review_tests.rs"]
mod review;

#[path = "link_tests.rs"]
mod links;

#[path = "incident_tests.rs"]
mod incident;
