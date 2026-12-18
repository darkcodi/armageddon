use super::*;
use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page, SettingsWindow,
    tests::{live, rooted, until},
};
use armageddon_proto::local_api::{ApiError, wire::Response};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

const LIST: &str = "rules.list";
const SHORT3: &str = "rule_01JFR000000000000000SHORT3";
const FORMAT: &str = "rule_01JFR000000000000000FORMAT";
const RANDOM: &str = "rule_01JFR000000000000000RANDOM";
const OPSASK: &str = "rule_01JFR000000000000000OPSASK";
const PMSAM: &str = "mem_01JFM0000000000000000PMSAM";
const BRITSH: &str = "mem_01JFM000000000000000BRITSH";

fn golden(method: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/local_api/methods/{method}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn params(method: &str) -> Value {
    golden(method)["request"]["params"].clone()
}

struct Open {
    _dir: tempfile::TempDir,
    daemon: FakeDaemon,
    view: Entity<SettingsWindow>,
    rules: Entity<Rules>,
}

async fn open(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    configure(&daemon);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
    let (view, cx) = rooted(Page::Rules, cx);
    let rules = view.read_with(cx, |v, _| v.rules.clone()).unwrap();
    until(&rules, cx, |r| {
        !r.reading && (r.book.is_some() || r.unread.is_some())
    })
    .await;
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            daemon,
            view,
            rules,
        },
        cx,
    )
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(leak(selector.to_owned())).is_some()
}

fn tap(cx: &mut VisualTestContext, selector: &str) {
    let at = cx
        .debug_bounds(leak(selector.to_owned()))
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    cx.simulate_click(at, gpui::Modifiers::default());
    cx.run_until_parked();
}

/// A key pressed and released through the window, as a person presses it.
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

impl Open {
    fn sent(&self, method: &str) -> Vec<Value> {
        self.daemon
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }

    fn writes(&self) -> usize {
        self.daemon
            .received()
            .iter()
            .filter(|r| {
                (r.method.starts_with("rules.") || r.method.starts_with("memories."))
                    && !matches!(r.method.as_str(), LIST | "rules.history")
            })
            .count()
    }

    fn rule(&self, id: &str, cx: &mut VisualTestContext) -> Option<Rule> {
        self.rules.read_with(cx, |r, _| {
            r.book
                .as_ref()?
                .rules
                .iter()
                .find(|r| r.id.as_str() == id)
                .cloned()
        })
    }

    fn memory(&self, id: &str, cx: &mut VisualTestContext) -> Option<Memory> {
        self.rules.read_with(cx, |r, _| {
            r.book
                .as_ref()?
                .memories
                .iter()
                .find(|m| m.id.as_str() == id)
                .cloned()
        })
    }

    fn note(&self, cx: &mut VisualTestContext) -> Option<&'static str> {
        self.rules.read_with(cx, |r, _| r.note.map(|(_, n)| n))
    }

    fn type_in(&self, words: &str, cx: &mut VisualTestContext) {
        let input = self
            .rules
            .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
        cx.update(|window, cx| input.update(cx, |i, cx| i.set_value(words, window, cx)));
        cx.run_until_parked();
    }

    fn field_value(&self, cx: &mut VisualTestContext) -> Option<String> {
        self.rules.read_with(cx, |r, cx| {
            r.field
                .as_ref()
                .map(|f| f.input.read(cx).value().to_string())
        })
    }

    fn problem(&self, cx: &mut VisualTestContext) -> Option<String> {
        self.rules
            .read_with(cx, |r, _| r.field.as_ref().and_then(|f| f.problem.clone()))
    }

    fn lists(&self) -> usize {
        self.sent(LIST).len()
    }

    async fn settle(&self, cx: &mut VisualTestContext) {
        let rules = self.rules.clone();
        for _ in 0..200 {
            cx.run_until_parked();
            if rules.read_with(cx, |r, _| {
                !r.reading && !r.writing && !matches!(r.history, Some((_, History::Loading)))
            }) {
                return;
            }
            cx.background_executor
                .timer(std::time::Duration::from_millis(10))
                .await;
        }
        panic!("the page never settled");
    }

    fn show(&self, page: Page, cx: &mut VisualTestContext) {
        cx.update(|window, cx| self.view.update(cx, |v, cx| v.show(page, window, cx)));
        cx.run_until_parked();
    }
}

fn error(code: ApiErrorCode, path: Option<&str>) -> Response {
    let mut e = ApiError::new(code, "refused");
    e.details.path = path.map(str::to_owned);
    Response::error(0, e)
}

#[gpui::test]
async fn the_frames_rows_tools_and_switches(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    let rows = [
        format!("rule-{FORMAT}"),
        format!("rule-{SHORT3}"),
        format!("rule-{RANDOM}"),
        format!("rule-{OPSASK}"),
        "rules-add".into(),
        "rules-caption".into(),
        "memory-mem_01JFM000000000000000SHORTR".into(),
        format!("memory-{PMSAM}"),
        "memory-mem_01JFM0000000000000000TRAIN".into(),
        format!("memory-{BRITSH}"),
    ];
    let tops: Vec<_> = rows
        .iter()
        .map(|r| cx.debug_bounds(leak(r.clone())).expect(r).top())
        .collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "{tops:?}");
    assert!(drawn(cx, "rules-inbox"));
    // Edit only where the words are the rule: the guide.
    for (id, edit) in [
        (FORMAT, false),
        (SHORT3, true),
        (RANDOM, false),
        (OPSASK, false),
    ] {
        let key = format!("rule-{id}");
        assert!(drawn(cx, &format!("{key}-history")), "{id}");
        assert!(drawn(cx, &format!("{key}-delete")), "{id}");
        assert_eq!(drawn(cx, &format!("{key}-edit")), edit, "{id}");
        assert!(drawn(cx, &format!("{key}-switch")), "{id}");
    }
    let key = format!("memory-{PMSAM}");
    assert!(drawn(cx, &format!("{key}-edit")) && drawn(cx, &format!("{key}-delete")));
    assert!(!drawn(cx, &format!("{key}-history")) && !drawn(cx, &format!("{key}-switch")));
    // The head stays put: the rows scroll in the page under the title.
    let title = cx.debug_bounds("settings-title").unwrap();
    assert!(title.bottom() <= cx.debug_bounds(leak(rows[0].clone())).unwrap().top());
    assert_eq!(open.writes(), 0);
    assert_eq!(open.lists(), 1);
}

#[gpui::test]
async fn every_tool_draws_its_icon(cx: &mut TestAppContext) {
    let _ = cx;
    use gpui::AssetSource as _;
    for name in ["history", "edit", "delete"] {
        let path = format!("icons/16/{}.svg", icon_for(name));
        assert!(
            crate::assets::Assets.load(&path).unwrap().is_some(),
            "{path}"
        );
    }
}

#[gpui::test]
async fn hover_shows_a_rows_tools_in_room_already_kept(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    let key = format!("rule-{SHORT3}");
    let name = format!("{key}-name");
    let before = [&key, &name, &format!("{key}-delete")]
        .map(|s| cx.debug_bounds(leak(s.to_string())).unwrap());
    let shown = |cx: &mut VisualTestContext| {
        open.rules
            .read_with(cx, |r, _| r.tools_shown == [key.clone()])
    };
    assert!(!shown(cx));
    cx.simulate_mouse_move(before[0].center(), None, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shown(cx));
    let after = [&key, &name, &format!("{key}-delete")]
        .map(|s| cx.debug_bounds(leak(s.to_string())).unwrap());
    assert_eq!(before, after, "a hover moves nothing");
    let elsewhere = cx.debug_bounds("rules-caption").unwrap().center();
    cx.simulate_mouse_move(elsewhere, None, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!shown(cx));
}

#[gpui::test]
async fn a_toggle_sends_its_version_and_replaces_only_its_rule(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    let other = open.rule(SHORT3, cx);
    tap(cx, &format!("rule-{OPSASK}-switch"));
    open.settle(cx).await;
    assert_eq!(
        open.sent("rules.set_enabled"),
        [params("rules.set_enabled")]
    );
    let rule = open.rule(OPSASK, cx).unwrap();
    assert!(rule.enabled);
    assert_eq!(
        serde_json::to_value(&rule).unwrap(),
        golden("rules.set_enabled")["response"]["result"]
    );
    assert_eq!(open.rule(SHORT3, cx), other);
    assert_eq!(open.lists(), 1);
    // The answer's applied count is what the row says now.
    assert_eq!(rule.applied, 1);
    let bridges = open.rules.read_with(cx, |_, cx| bridges(cx));
    assert_eq!(rule_meta(&rule, &bridges), "Jira · you said · applied once");
}

#[gpui::test]
async fn an_edit_goes_on_enter_and_escape_leaves_it(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, &format!("rule-{SHORT3}-edit"));
    assert!(drawn(cx, &format!("rule-{SHORT3}-field")));
    assert_eq!(
        open.field_value(cx).as_deref(),
        Some("Keep Slack replies under three sentences")
    );
    open.type_in("Something else", cx);
    press(cx, "escape");
    assert!(open.field_value(cx).is_none());
    assert_eq!(open.writes(), 0);
    tap(cx, &format!("rule-{SHORT3}-edit"));
    open.type_in("Keep Slack replies under two sentences", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(open.sent("rules.edit"), [params("rules.edit")]);
    assert_eq!(
        open.rule(SHORT3, cx).unwrap().name,
        "Keep Slack replies under two sentences"
    );
    assert!(open.field_value(cx).is_none());
}

#[gpui::test]
async fn add_rule_adds_a_guide_for_the_chosen_drafts(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, "rules-add-link");
    assert!(drawn(cx, "rules-add-field"));
    // An empty field leaves on Enter.
    cx.simulate_keystrokes("enter");
    assert!(open.field_value(cx).is_none());
    tap(cx, "rules-add-link");
    open.type_in("Keep Jira comments to one paragraph", cx);
    tap(cx, "rules-doing");
    assert!(drawn(cx, "rules-doing-menu"));
    tap(cx, "rules-what-0");
    tap(cx, "rules-drafts-2");
    assert!(!drawn(cx, "rules-doing-menu"));
    let input = open
        .rules
        .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
    cx.update(|w, cx| gpui::Focusable::focus_handle(input.read(cx), cx).focus(w, cx));
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    let mut expected = params("rules.add");
    expected["does"].as_object_mut().unwrap().remove("kind");
    assert_eq!(open.sent("rules.add"), [expected]);
    let added: Rule =
        serde_json::from_value(golden("rules.add")["response"]["result"].clone()).unwrap();
    let book = open.rules.read_with(cx, |r, _| r.book.clone().unwrap());
    assert_eq!(book.rules.last(), Some(&added));
    assert!(open.field_value(cx).is_none());
}

#[gpui::test]
async fn the_doing_menu_works_by_keys(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, "rules-add-link");
    let button = open
        .rules
        .read_with(cx, |r, _| r.focus["rules-doing"].clone());
    cx.update(|w, cx| button.focus(w, cx));
    // Open at what the rule does; a choice opens its page, and Escape closes back to the
    // button with the field kept.
    press(cx, "enter");
    assert!(drawn(cx, "rules-doing-menu"));
    cx.simulate_keystrokes("down");
    press(cx, "enter");
    assert!(drawn(cx, "rules-doing-menu") && drawn(cx, "rules-places-0"));
    cx.simulate_keystrokes("escape");
    assert!(!drawn(cx, "rules-doing-menu"));
    assert!(cx.update(|w, _| button.is_focused(w)));
    // Again, into the drafts: for drafts, then one bridge.
    press(cx, "enter");
    press(cx, "enter");
    cx.simulate_keystrokes("down");
    press(cx, "enter");
    assert!(!drawn(cx, "rules-doing-menu"));
    let doing = open.rules.read_with(cx, |r, _| r.doing.clone());
    assert_eq!(doing, Doing::Drafts(Some("slack".parse().unwrap())));
    assert!(cx.update(|w, _| button.is_focused(w)));
    press(cx, "enter");
    cx.simulate_keystrokes("escape");
    assert!(!drawn(cx, "rules-doing-menu"));
    assert_eq!(open.writes(), 0);
}

/// A never rule, chosen from the places a bridge declared: the words and the part go together.
#[gpui::test]
async fn never_sends_to_a_declared_place(cx: &mut TestAppContext) {
    let mut back = golden("rules.add")["response"]["result"].clone();
    back["id"] = json!("rule_01JFR000000000000000NEWNV1");
    back["name"] = json!("Never post in #team-payments");
    back["does"] = json!({"does": "never", "bridge": "slack", "target": "slack:channel:C0123"});
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.add", Response::ok(0, &back).unwrap());
    })
    .await;
    tap(cx, "rules-add-link");
    open.type_in("Never post in #team-payments", cx);
    tap(cx, "rules-doing");
    tap(cx, "rules-what-1");
    // The places: every connected bridge's declared scopes that compose a ref, and no other
    // scope ("Direct messages" has none, so nothing could ever match a rule at it).
    let places = open
        .rules
        .read_with(cx, |_, cx| place_choices(&bridges(cx)));
    let at = places
        .iter()
        .position(|p| p.words == "Slack · #team-payments")
        .unwrap();
    assert!(places.iter().all(|p| p.words != "Slack · Direct messages"));
    tap(cx, &format!("rules-places-{at}"));
    assert!(!drawn(cx, "rules-doing-menu"));
    let input = open
        .rules
        .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
    cx.update(|w, cx| gpui::Focusable::focus_handle(input.read(cx), cx).focus(w, cx));
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(
        open.sent("rules.add"),
        [json!({
            "name": "Never post in #team-payments",
            "does": {"does": "never", "bridge": "slack", "target": "slack:channel:C0123"},
        })]
    );
    // The rule the daemon answered takes its place at the end of Rules.
    let shown = open.rules.read_with(cx, |r, _| r.book.clone().unwrap());
    assert_eq!(
        shown.rules.last().unwrap().id.as_str(),
        "rule_01JFR000000000000000NEWNV1"
    );
    assert!(open.field_value(cx).is_none());
}

/// An ask rule: one declared kind at one of its bridge's declared scopes.
#[gpui::test]
async fn always_asks_for_one_kind_at_one_scope(cx: &mut TestAppContext) {
    let mut back = golden("rules.add")["response"]["result"].clone();
    back["id"] = json!("rule_01JFR000000000000000NEWAS1");
    back["name"] = json!("Ask before moving PAY tickets");
    back["does"] = json!({
        "does": "ask", "bridge": "jira", "kind": "ticket.transition", "scope": "project:PAY"
    });
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.add", Response::ok(0, &back).unwrap());
    })
    .await;
    tap(cx, "rules-add-link");
    open.type_in("Ask before moving PAY tickets", cx);
    tap(cx, "rules-doing");
    tap(cx, "rules-what-2");
    // The kinds: every connected bridge's declared kinds but test.echo, each with its bridge.
    let kinds = open.rules.read_with(cx, |_, cx| kind_choices(&bridges(cx)));
    let at = kinds
        .iter()
        .position(|k| k.words == "Jira · Move an issue")
        .unwrap();
    assert!(kinds.iter().all(|k| !k.words.contains("Echo")));
    tap(cx, &format!("rules-kinds-{at}"));
    assert!(drawn(cx, "rules-doing-menu") && drawn(cx, "rules-scopes-0"));
    // Then the kind's bridge's scopes.
    tap(cx, "rules-scopes-0");
    assert!(!drawn(cx, "rules-doing-menu"));
    let input = open
        .rules
        .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
    cx.update(|w, cx| gpui::Focusable::focus_handle(input.read(cx), cx).focus(w, cx));
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(
        open.sent("rules.add"),
        [json!({
            "name": "Ask before moving PAY tickets",
            "does": {
                "does": "ask", "bridge": "jira", "kind": "ticket.transition",
                "scope": "project:PAY"
            },
        })]
    );
    let shown = open.rules.read_with(cx, |r, _| r.book.clone().unwrap());
    assert_eq!(
        shown.rules.last().unwrap().id.as_str(),
        "rule_01JFR000000000000000NEWAS1"
    );
}

#[gpui::test]
async fn a_memorys_edit_goes_with_its_version(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, &format!("memory-{PMSAM}-edit"));
    open.type_in("Dana is the PM for PAY; Sam and Marco review pay/api", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(open.sent("memories.edit"), [params("memories.edit")]);
    assert_eq!(
        open.memory(PMSAM, cx).unwrap().text,
        "Dana is the PM for PAY; Sam and Marco review pay/api"
    );
}

#[gpui::test]
async fn a_removed_row_stays_with_undo_which_brings_it_back(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, &format!("rule-{RANDOM}-delete"));
    open.settle(cx).await;
    assert_eq!(open.sent("rules.remove"), [params("rules.remove")]);
    let key = format!("rule-{RANDOM}");
    assert!(open.rule(RANDOM, cx).unwrap().removed);
    assert!(drawn(cx, &format!("{key}-undo")));
    assert!(!drawn(cx, &format!("{key}-switch")) && !drawn(cx, &format!("{key}-delete")));
    tap(cx, &format!("{key}-undo"));
    open.settle(cx).await;
    assert_eq!(open.sent("rules.undo"), [params("rules.undo")]);
    assert!(!open.rule(RANDOM, cx).unwrap().removed);
    assert!(drawn(cx, &format!("{key}-switch")) && !drawn(cx, &format!("{key}-undo")));
    // A memory the same.
    let key = format!("memory-{BRITSH}");
    tap(cx, &format!("{key}-delete"));
    open.settle(cx).await;
    assert_eq!(open.sent("memories.remove"), [params("memories.remove")]);
    assert!(open.memory(BRITSH, cx).unwrap().removed);
    tap(cx, &format!("{key}-undo"));
    open.settle(cx).await;
    assert_eq!(open.sent("memories.undo"), [params("memories.undo")]);
    assert!(!open.memory(BRITSH, cx).unwrap().removed);
    assert_eq!(open.lists(), 1);
}

/// Leaving the page drops what only this visit showed: the removed row and an open history,
/// even before the page reads again.
#[gpui::test]
async fn leaving_the_page_drops_a_removed_row_and_an_open_history(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, &format!("rule-{RANDOM}-delete"));
    open.settle(cx).await;
    assert!(drawn(cx, &format!("rule-{RANDOM}-undo")));
    tap(cx, &format!("rule-{SHORT3}-history"));
    open.settle(cx).await;
    assert!(drawn(cx, &format!("rule-{SHORT3}-version-0")));
    // The read on return never comes back.
    open.daemon.silence(LIST);
    open.show(Page::Attention, cx);
    open.show(Page::Rules, cx);
    assert_eq!(open.lists(), 2);
    assert!(open.rules.read_with(cx, |r, _| r.reading));
    assert!(open.rule(RANDOM, cx).is_none());
    assert!(!drawn(cx, &format!("rule-{RANDOM}")));
    assert!(!drawn(cx, &format!("rule-{SHORT3}-versions")));
    assert!(drawn(cx, &format!("rule-{SHORT3}")));
}

#[gpui::test]
async fn history_opens_in_place_and_undoes_the_last_change(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        let mut back = golden(LIST)["response"]["result"]["rules"][1].clone();
        assert_eq!(back["id"], SHORT3);
        back["version"] = json!(4);
        f.answer_with("rules.undo", Response::ok(0, &back).unwrap());
    })
    .await;
    let key = format!("rule-{SHORT3}");
    tap(cx, &format!("{key}-history"));
    open.settle(cx).await;
    assert_eq!(open.sent("rules.history"), [params("rules.history")]);
    let row = cx.debug_bounds(leak(key.clone())).unwrap();
    let lines = [0, 1].map(|n| cx.debug_bounds(leak(format!("{key}-version-{n}"))).unwrap());
    assert!(row.bottom() <= lines[0].top() && lines[0].bottom() <= lines[1].top());
    assert!(
        lines[1].bottom()
            < cx.debug_bounds(leak(format!("rule-{RANDOM}")))
                .unwrap()
                .top()
    );
    assert!(drawn(cx, &format!("{key}-history-undo")));
    // Pressed again, it closes; another's opens alone.
    tap(cx, &format!("{key}-history"));
    assert!(!drawn(cx, &format!("{key}-versions")));
    tap(cx, &format!("rule-{FORMAT}-history"));
    open.settle(cx).await;
    tap(cx, &format!("{key}-history"));
    open.settle(cx).await;
    assert!(!drawn(cx, &format!("rule-{FORMAT}-history-undo")));
    assert!(!drawn(cx, &format!("rule-{FORMAT}-version-0")));
    tap(cx, &format!("{key}-history-undo"));
    open.settle(cx).await;
    assert_eq!(
        open.sent("rules.undo"),
        [json!({"id": SHORT3, "version": 2})]
    );
    assert!(!drawn(cx, &format!("{key}-version-0")));
}

#[gpui::test]
async fn one_version_has_nothing_to_undo(cx: &mut TestAppContext) {
    let (_open, cx) = open(cx, |f| {
        let mut one = golden("rules.history")["response"]["result"].clone();
        one["versions"].as_array_mut().unwrap().truncate(1);
        f.answer_with("rules.history", Response::ok(0, &one).unwrap());
    })
    .await;
    tap(cx, &format!("rule-{FORMAT}-history"));
    cx.run_until_parked();
    assert!(drawn(cx, &format!("rule-{FORMAT}-version-0")));
    assert!(!drawn(cx, &format!("rule-{FORMAT}-history-undo")));
}

#[gpui::test]
async fn a_conflict_reads_again_and_keeps_nothing_stale(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.set_enabled", error(ApiErrorCode::Conflict, None));
    })
    .await;
    tap(cx, &format!("rule-{RANDOM}-delete"));
    open.settle(cx).await;
    tap(cx, &format!("rule-{SHORT3}-history"));
    open.settle(cx).await;
    assert!(drawn(cx, &format!("rule-{SHORT3}-version-0")));
    tap(cx, &format!("rule-{OPSASK}-switch"));
    open.settle(cx).await;
    assert_eq!(open.lists(), 2);
    assert_eq!(open.note(cx), Some(CHANGED));
    assert!(drawn(cx, "rules-note"));
    assert!(!drawn(cx, &format!("rule-{SHORT3}-version-0")));
    assert!(!open.rule(RANDOM, cx).unwrap().removed);
    assert!(!drawn(cx, &format!("rule-{RANDOM}-undo")));
    assert!(!open.rule(OPSASK, cx).unwrap().enabled);
}

#[gpui::test]
async fn a_conflict_drops_an_open_field(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("memories.edit", error(ApiErrorCode::Conflict, None));
    })
    .await;
    tap(cx, &format!("memory-{PMSAM}-edit"));
    open.type_in("Dana is the PM", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert!(open.field_value(cx).is_none());
    assert_eq!(open.lists(), 2);
    assert_eq!(open.note(cx), Some(CHANGED));
}

#[gpui::test]
async fn a_gone_item_reads_again_and_says_so(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.remove", error(ApiErrorCode::NotFound, None));
        f.answer_with("memories.remove", error(ApiErrorCode::NotFound, None));
    })
    .await;
    tap(cx, &format!("rule-{RANDOM}-delete"));
    open.settle(cx).await;
    assert_eq!((open.lists(), open.note(cx)), (2, Some(RULE_GONE)));
    tap(cx, &format!("memory-{BRITSH}-delete"));
    open.settle(cx).await;
    assert_eq!((open.lists(), open.note(cx)), (3, Some(MEMORY_GONE)));
    let under = open.rules.read_with(cx, |r, _| r.note.map(|(u, _)| u));
    assert_eq!(under, Some(Under::Memory));
}

#[gpui::test]
async fn refused_words_stay_in_the_field_with_why(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with(
            "rules.add",
            error(ApiErrorCode::InvalidParams, Some("name")),
        );
        f.answer_with(
            "rules.edit",
            error(ApiErrorCode::InvalidParams, Some("does")),
        );
    })
    .await;
    tap(cx, "rules-add-link");
    open.type_in("Keep it short", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(open.field_value(cx).as_deref(), Some("Keep it short"));
    assert_eq!(open.problem(cx).as_deref(), Some(REFUSED_WORDS));
    assert_eq!(open.lists(), 1);
    // Typing clears it.
    cx.simulate_input("r");
    assert_eq!(open.field_value(cx).as_deref(), Some("Keep it shortr"));
    assert_eq!(open.problem(cx), None);
    press(cx, "escape");
    // Refused elsewhere: the page reads again.
    tap(cx, &format!("rule-{SHORT3}-edit"));
    open.type_in("Other words", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!((open.lists(), open.note(cx)), (2, Some(RULE_REFUSED)));
    assert!(open.field_value(cx).is_none());
}

#[gpui::test]
async fn without_decide_on_the_write_nothing_reloads(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.set_enabled", error(ApiErrorCode::Forbidden, None));
    })
    .await;
    tap(cx, &format!("rule-{OPSASK}-switch"));
    open.settle(cx).await;
    assert_eq!((open.lists(), open.note(cx)), (1, Some(NO_DECIDE)));
}

#[gpui::test]
async fn a_lost_write_reads_again_and_keeps_words_not_shown(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.edit", error(ApiErrorCode::Internal, None));
        f.answer_with("memories.edit", error(ApiErrorCode::Internal, None));
        // The third read shows the memory's new words: that edit went through.
        let mut list = golden(LIST)["response"]["result"].clone();
        list["memories"][1]["text"] = json!("Dana is the PM");
        list["memories"][1]["version"] = json!(2);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let old = golden(LIST)["response"]["result"].clone();
        f.handle(LIST, move |r| {
            let book = if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                &old
            } else {
                &list
            };
            Some((Response::ok(r.id, book).ok()?, vec![]))
        });
    })
    .await;
    tap(cx, &format!("rule-{SHORT3}-edit"));
    open.type_in("Keep Slack replies short", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!((open.lists(), open.note(cx)), (2, Some(LOST)));
    assert_eq!(
        open.field_value(cx).as_deref(),
        Some("Keep Slack replies short")
    );
    press(cx, "escape");
    tap(cx, &format!("memory-{PMSAM}-edit"));
    open.type_in("Dana is the PM", cx);
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(open.lists(), 3);
    assert!(open.field_value(cx).is_none(), "the list shows its words");
}

#[gpui::test]
async fn unserved_says_so_and_a_reopen_fills_it(cx: &mut TestAppContext) {
    let served = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = served.clone();
    let (open, cx) = open(cx, move |f| {
        let list = golden(LIST)["response"]["result"].clone();
        f.handle(LIST, move |r| {
            Some((
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    Response::ok(r.id, &list).ok()?
                } else {
                    Response::error(r.id, ApiError::new(ApiErrorCode::UnknownMethod, LIST))
                },
                vec![],
            ))
        });
    })
    .await;
    assert_eq!(open.rules.read_with(cx, |r, _| r.unread), Some(UNSERVED));
    assert!(drawn(cx, "rules-unread"));
    assert!(!drawn(cx, "rules-group"));
    served.store(true, std::sync::atomic::Ordering::SeqCst);
    open.show(Page::Attention, cx);
    open.show(Page::Rules, cx);
    open.settle(cx).await;
    assert!(drawn(cx, "rules-group") && !drawn(cx, "rules-unread"));
}

#[gpui::test]
async fn a_failed_read_says_so(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with(LIST, error(ApiErrorCode::Internal, None));
    })
    .await;
    assert_eq!(open.rules.read_with(cx, |r, _| r.unread), Some(READ_FAILED));
}

#[gpui::test]
async fn read_only_draws_no_way_to_write(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.set_hello(
            Response::ok(
                1,
                &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":["read"]}),
            )
            .unwrap(),
        );
    })
    .await;
    assert!(drawn(cx, "rules-group"));
    assert!(!drawn(cx, "rules-add"));
    assert!(!drawn(cx, "rules-inbox"));
    let words = open
        .rules
        .read_with(cx, |r, cx| can(Capability::Decide, cx) || r.writing);
    assert!(!words);
    for target in [
        format!("rule-{OPSASK}-switch"),
        format!("rule-{RANDOM}-delete"),
        format!("rule-{SHORT3}-edit"),
        format!("memory-{PMSAM}-delete"),
    ] {
        tap(cx, &target);
    }
    open.settle(cx).await;
    assert_eq!(open.writes(), 0);
    assert!(open.field_value(cx).is_none());
}

#[gpui::test]
async fn tab_reaches_the_tools_which_show_and_press_once(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    let key = format!("rule-{RANDOM}");
    let delete = open
        .rules
        .read_with(cx, |r, _| r.focus[&format!("{key}-delete")].clone());
    let history = open
        .rules
        .read_with(cx, |r, _| r.focus[&format!("{key}-history")].clone());
    let shown = |cx: &mut VisualTestContext| open.rules.read_with(cx, |r, _| r.tools_shown.clone());
    assert!(shown(cx).is_empty());
    cx.update(|w, cx| history.focus(w, cx));
    cx.run_until_parked();
    assert_eq!(
        shown(cx),
        std::slice::from_ref(&key),
        "a focused tool shows its row's"
    );
    cx.simulate_keystrokes("tab");
    assert!(
        cx.update(|w, _| delete.is_focused(w)),
        "history, then delete"
    );
    press(cx, "enter");
    open.settle(cx).await;
    assert_eq!(open.sent("rules.remove").len(), 1);
}

#[gpui::test]
async fn at_the_limit_add_rule_goes_and_the_caption_says_why(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        let mut list = golden(LIST)["response"]["result"].clone();
        let one = list["rules"][1].clone();
        let rules: Vec<Value> = (0..MAX_RULES)
            .map(|i| {
                let mut r = one.clone();
                r["id"] = json!(format!("rule_01JFR{i:0>18}MAX"));
                r
            })
            .collect();
        list["rules"] = json!(rules);
        f.answer_with(LIST, Response::ok(0, &list).unwrap());
    })
    .await;
    assert!(!drawn(cx, "rules-add"));
    assert!(drawn(cx, "rules-caption") && !drawn(cx, "rules-inbox"));
    let _ = open;
}

#[gpui::test]
async fn a_field_refuses_an_edit_past_the_limit(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, &format!("memory-{PMSAM}-edit"));
    let fits = "x".repeat(MAX_MEMORY_CHARS);
    open.type_in(&fits, cx);
    open.type_in(&format!("{fits}x"), cx);
    assert_eq!(open.field_value(cx), Some(fits));
    press(cx, "escape");
    tap(cx, "rules-add-link");
    let fits = "y".repeat(MAX_RULE_NAME_CHARS);
    open.type_in(&fits, cx);
    open.type_in(&format!("{fits}y"), cx);
    assert_eq!(open.field_value(cx), Some(fits));
}

#[gpui::test]
async fn a_history_that_cant_be_read_says_so_in_place(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with("rules.history", error(ApiErrorCode::Internal, None));
    })
    .await;
    let key = format!("rule-{SHORT3}");
    tap(cx, &format!("{key}-history"));
    open.settle(cx).await;
    let failed = open
        .rules
        .read_with(cx, |r, _| matches!(r.history, Some((_, History::Failed))));
    assert!(failed);
    assert!(drawn(cx, &format!("{key}-versions")));
    assert!(!drawn(cx, &format!("{key}-version-0")));
    assert_eq!(open.lists(), 1);
}

/// The open menu lies over the rows below it: the pointer on it hovers nothing beneath.
#[gpui::test]
async fn the_drafts_menu_lies_over_the_rows_below(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, "rules-add-link");
    tap(cx, "rules-doing");
    tap(cx, "rules-what-0");
    let last = open
        .rules
        .read_with(cx, |_, cx| draft_choices(&bridges(cx)).len() - 1);
    let item = cx
        .debug_bounds(leak(format!("rules-drafts-{last}")))
        .unwrap();
    let under = ["rules-caption", "memory-group"]
        .into_iter()
        .find_map(|s| cx.debug_bounds(s).filter(|b| b.contains(&item.center())));
    assert!(under.is_some(), "the menu reaches over what follows");
    cx.simulate_mouse_move(item.center(), None, gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(open.rules.read_with(cx, |r, _| r.hovered.clone()), None);
    tap(cx, &format!("rules-drafts-{last}"));
    assert!(!drawn(cx, "rules-doing-menu"));
    assert!(matches!(
        open.rules.read_with(cx, |r, _| r.doing.clone()),
        Doing::Drafts(Some(_))
    ));
}

/// Splunk's hello declares only `test.echo`: nothing is drafted there.
#[test]
fn the_drafts_menu_offers_connected_bridges_that_draft() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/local_api/topics/bridges.json"
    );
    let topic: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut bridges: Vec<Bridge> =
        serde_json::from_value(topic["response"]["result"]["snapshot"].clone()).unwrap();
    let ids = |b: &[Bridge]| {
        draft_choices(b)
            .into_iter()
            .map(|c| c.map(|id| id.as_str().to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&bridges),
        [
            None,
            Some("slack"),
            Some("jira"),
            Some("gitlab"),
            Some("confluence")
        ]
        .map(|c| c.map(str::to_owned))
    );
    assert_eq!(bridges[3].id.as_str(), "splunk");
    bridges[1].enabled = false;
    bridges[2].hello = None;
    assert_eq!(
        ids(&bridges),
        [None, Some("slack"), Some("confluence")].map(|c| c.map(str::to_owned))
    );
}

/// An old daemon, from before never and ask rules, refuses the part: the words and the choice
/// stay, the line says why, and nothing reloads.
#[gpui::test]
async fn an_old_daemon_refuses_the_part_and_keeps_the_words(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |f| {
        f.answer_with(
            "rules.add",
            error(ApiErrorCode::InvalidParams, Some("does")),
        );
    })
    .await;
    tap(cx, "rules-add-link");
    open.type_in("Never post in #team-payments", cx);
    tap(cx, "rules-doing");
    tap(cx, "rules-what-1");
    tap(cx, "rules-places-0");
    let input = open
        .rules
        .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
    cx.update(|w, cx| gpui::Focusable::focus_handle(input.read(cx), cx).focus(w, cx));
    cx.simulate_keystrokes("enter");
    open.settle(cx).await;
    assert_eq!(
        open.field_value(cx).as_deref(),
        Some("Never post in #team-payments")
    );
    assert_eq!(open.problem(cx).as_deref(), Some(OLD_DAEMON));
    assert_eq!(open.lists(), 1);
    // The choice is kept too, so a change of mind is one press away.
    assert!(matches!(
        open.rules.read_with(cx, |r, _| r.doing.clone()),
        Doing::Never { .. }
    ));
    // Typing clears the line, as any field problem does.
    cx.simulate_input("r");
    assert_eq!(open.problem(cx), None);
}

/// A fresh add starts from what a rule does: guiding all drafts, whatever the last one chose.
#[gpui::test]
async fn the_doing_resets_when_the_add_row_reopens(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    tap(cx, "rules-add-link");
    tap(cx, "rules-doing");
    tap(cx, "rules-what-1");
    tap(cx, "rules-places-0");
    assert!(matches!(
        open.rules.read_with(cx, |r, _| r.doing.clone()),
        Doing::Never { .. }
    ));
    let input = open
        .rules
        .read_with(cx, |r, _| r.field.as_ref().unwrap().input.clone());
    cx.update(|w, cx| gpui::Focusable::focus_handle(input.read(cx), cx).focus(w, cx));
    press(cx, "escape");
    assert!(open.field_value(cx).is_none());
    tap(cx, "rules-add-link");
    assert_eq!(
        open.rules.read_with(cx, |r, _| r.doing.clone()),
        Doing::Drafts(None)
    );
}
