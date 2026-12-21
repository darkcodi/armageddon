//! The action menu and Not now's context menu share the same preferences.
use super::*;
use gpui::{Anchor, MouseButton, anchored, deferred};

/// Every item either menu can show, each with a focus handle of its own.
const ITEMS: [&str; 14] = [
    "show-raw",
    "walkthrough",
    "investigate",
    "open-stream",
    "defer",
    "reject",
    "dismiss",
    "not-like-this",
    "feedback",
    "defer-hour",
    "defer-tomorrow",
    "defer-replies",
    "defer-monday",
    "pick-time",
];

/// The Defer panel's items: the rest are the main menu's.
fn in_defer(id: &str) -> bool {
    id.starts_with("defer-") || id == "pick-time"
}

pub(super) struct Controls {
    items: Vec<FocusHandle>,
    held: bool,
}

impl Controls {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            items: ui::menu_items(ITEMS.len(), cx),
            held: false,
        }
    }

    /// Item `id`'s handle; every id the menus draw is in [`ITEMS`].
    fn handle(&self, id: &str) -> Option<&FocusHandle> {
        let at = ITEMS.iter().position(|i| *i == id)?;
        self.items.get(at)
    }

    /// Puts the focus on item `id`.
    fn focus(&self, id: &str, w: &mut Window, cx: &mut App) {
        if let Some(h) = self.handle(id) {
            h.focus(w, cx);
        }
    }
}

#[derive(Clone)]
enum Choice {
    Raw,
    Act(Act),
    Defer,
    Hour,
    Tomorrow,
    Monday,
    Pick,
    Negative,
    Feedback,
}

impl Card {
    pub(super) fn more(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("{}-more", self.proposal.brief.id);
        let more = ui::icon_button_sized(
            SharedString::from(id.clone()),
            "ellipsis",
            IconSize::Large,
            &self.more_focus,
            cx.theme().background,
            window,
            cx,
        )
        .on_click(cx.listener(|c, _, w, cx| {
            c.menu = !c.menu;
            c.defer_open = false;
            if c.menu {
                c.menu_focus.focus("show-raw", w, cx);
            }
            cx.notify();
        }));
        div()
            .relative()
            .debug_selector(move || id.clone())
            .child(more)
            .children(self.menu.then(|| self.popup(false, cx)))
            .into_any_element()
    }

    pub(super) fn not_now(&self, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.ready(Method::ProposalsDismiss, cx);
        let target = self.preference_target(cx.entity_id(), cx);
        let button = ui::button(
            SharedString::from(format!("{}-not-now", self.proposal.brief.id)),
            "Not now",
            ButtonKind::Secondary,
            ButtonHeight::Main,
            Self::state_of(ready),
            cx,
        )
        .track_focus(&self.more_focus)
        .when(ready, |b| {
            b.on_click(cx.listener(|_, _, _, cx| cx.emit(Act::Dismiss)))
        });
        div()
            .relative()
            .id("suggestion-menu")
            .debug_selector(|| "not-now".into())
            .when_some(target, |v, t| {
                v.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |c, _, w, cx| {
                        w.prevent_default();
                        c.context_menu(t, w, cx);
                    }),
                )
                .on_key_down(cx.listener(
                    move |c, e: &gpui::KeyDownEvent, w, cx| {
                        let k = &e.keystroke;
                        if c.more_focus.is_focused(w)
                            && !e.is_held
                            && !e.prefer_character_input
                            && ((matches!(k.key.as_str(), "menu" | "contextmenu" | "context-menu")
                                && k.modifiers == gpui::Modifiers::none())
                                || (k.key == "f10" && k.modifiers == gpui::Modifiers::shift()))
                        {
                            c.context_menu(t, w, cx);
                        }
                    },
                ))
            })
            .child(button)
            .children(self.menu.then(|| self.popup(true, cx)))
            .into_any_element()
    }

    fn context_menu(&mut self, t: PreferenceTarget, w: &mut Window, cx: &mut Context<Self>) {
        if self.current_preference(t, cx) {
            self.menu = true;
            self.defer_open = false;
            self.menu_focus.focus("not-like-this", w, cx);
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(in crate::inbox) fn dismiss_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.defer_open
            && !matches!(self.proposal.brief.what, What::Suggestion(_))
            && self.preference_target(cx.entity_id(), cx).is_some()
        {
            self.menu_focus.focus("defer", w, cx);
        } else {
            self.menu = false;
            self.focus.focus(w, cx);
        }
        self.defer_open = false;
        cx.notify();
    }

    pub(in crate::inbox) fn open_defer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.menu = true;
        self.defer_open = true;
        self.menu_focus.focus("defer-hour", w, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::inbox) fn defer_tomorrow(&mut self, cx: &mut Context<Self>) {
        self.preset(Choice::Tomorrow, cx);
    }

    // Evaluate calendar presets at activation. Never use the clock from a render.
    fn preset(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let now = Clock::current(cx);
        let at = match choice {
            Choice::Hour => now.checked_add(1.hour()).ok(),
            Choice::Tomorrow => TimeZone::try_system()
                .ok()
                .map(|tz| tomorrow_nine(now, &tz)),
            Choice::Monday => TimeZone::try_system().ok().map(|tz| monday_nine(now, &tz)),
            _ => None,
        };
        if let Some(at) = at.filter(|t| *t > now) {
            cx.emit(Act::Defer(Defer::Time { at: at.into() }));
        } else {
            self.set_refusal(
                Some("That local time isn’t available. Pick another time.".into()),
                cx,
            );
        }
    }

    fn choose(
        &mut self,
        choice: Choice,
        target: Option<PreferenceTarget>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.menu {
            return;
        }
        let local = matches!(
            choice,
            Choice::Raw
                | Choice::Act(Act::Walkthrough(_) | Act::Investigate(_) | Act::OpenWorkstream(_))
        );
        if !local && !target.is_some_and(|t| self.current_preference(t, cx)) {
            return;
        }
        if matches!(choice, Choice::Defer) {
            self.open_defer(w, cx);
            return;
        }
        self.menu = false;
        self.defer_open = false;
        self.more_focus.focus(w, cx);
        cx.notify();
        match choice {
            Choice::Raw => self.view.raw = !self.view.raw,
            Choice::Act(a) => cx.emit(a),
            Choice::Hour | Choice::Tomorrow | Choice::Monday => self.preset(choice, cx),
            Choice::Negative | Choice::Feedback | Choice::Pick => {
                if let Some(t) = target {
                    if matches!(choice, Choice::Negative) {
                        self.send_preference(t, preferences::Request::Feedback(None), None, w, cx);
                    } else {
                        preferences::open(t, matches!(choice, Choice::Pick), w, cx);
                    }
                }
            }
            Choice::Defer => {}
        }
    }

    fn popup(&self, suggestion: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let subtle = States::current(cx).foreground_subtle.0;
        let target = self.preference_target(cx.entity_id(), cx);
        // The items drawn, in their order, so ↑ and ↓ go through them.
        let drawn = std::cell::RefCell::new(Vec::new());
        let item = |id: &'static str,
                    glyph: Option<&'static str>,
                    label: String,
                    key: Option<&'static str>,
                    choice: Choice| {
            drawn.borrow_mut().push(id);
            h_flex()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(28.))
                .px(px(6.))
                .border_2()
                .border_color(gpui::transparent_black())
                .gap(px(8.))
                .rounded(px(6.))
                .items_center()
                .when_some(self.menu_focus.handle(id), |s, h| s.track_focus(h))
                .bg(t.popover)
                .when(id == "defer" && self.defer_open, |s| s.bg(t.accent))
                .hover(|s| s.bg(t.accent))
                .focus_visible(|s| s.border_color(t.ring))
                .children(glyph.map(|g| icon(g, 16, t.muted_foreground)))
                .child(
                    text(13., 400, t.popover_foreground, label)
                        .min_w_0()
                        .truncate(),
                )
                .children(key.map(|k| div().ml_auto().pl(px(8.)).child(text(12., 400, subtle, k))))
                .when(id == "defer", |s| {
                    s.child(div().ml_auto().child(icon("chevron-right", 12, subtle)))
                })
                .on_click(cx.listener(move |c, e: &gpui::ClickEvent, w, cx| {
                    if e.click_count() <= 1 {
                        c.choose(choice.clone(), target, w, cx);
                    }
                }))
        };
        let panel = |width| {
            v_flex()
                .w(px(width))
                .p(px(4.))
                .rounded(px(10.))
                .bg(t.popover)
                .shadow_lg()
                .border_1()
                .border_color(t.border)
                .occlude()
        };
        let sep = || div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(t.border);
        let investigate = self.investigation(cx.entity_id(), cx);
        let walk = self.walkthrough(cx.entity_id(), cx);
        let ws = self
            .proposal
            .brief
            .workstream
            .as_ref()
            .filter(|_| self.size != Size::Workstream);
        let mut menu = panel(244.);
        if !suggestion {
            let raw = if self.view.raw {
                "Show preview"
            } else {
                "Show raw"
            };
            menu = menu.child(item("show-raw", None, raw.into(), None, Choice::Raw));
            if let Some(target) = walk {
                menu = menu.child(item(
                    "walkthrough",
                    Some("footprints"),
                    "Walk me through".into(),
                    Some("W"),
                    Choice::Act(Act::Walkthrough(target)),
                ));
            }
            if let Some(i) = investigate {
                menu = menu.child(item(
                    "investigate",
                    Some("search-code"),
                    "Investigate further…".into(),
                    Some("I"),
                    Choice::Act(Act::Investigate(i)),
                ));
            }
            if let Some(ws) = ws {
                menu = menu.child(item(
                    "open-stream",
                    None,
                    "Open workstream".into(),
                    None,
                    Choice::Act(Act::OpenWorkstream(ws.id.clone())),
                ));
            }
            if target.is_some() {
                menu = menu
                    .child(sep())
                    .child(item(
                        "defer",
                        Some("clock"),
                        "Defer".into(),
                        None,
                        Choice::Defer,
                    ))
                    .child(item(
                        "reject",
                        Some("x"),
                        "Reject".into(),
                        Some("R"),
                        Choice::Act(Act::Reject),
                    ))
                    .child(item(
                        "dismiss",
                        Some("archive"),
                        "Dismiss".into(),
                        Some("X"),
                        Choice::Act(Act::Dismiss),
                    ))
                    .child(sep());
            }
        }
        if target.is_some() {
            menu = menu
                .child(item(
                    "not-like-this",
                    Some("eye-off"),
                    "Don't bring me things like this".into(),
                    None,
                    Choice::Negative,
                ))
                .child(item(
                    "feedback",
                    Some("message-square"),
                    "Feedback…".into(),
                    None,
                    Choice::Feedback,
                ));
        }
        let submenu = (self.defer_open && target.is_some()).then(|| {
            let offset = if suggestion {
                0.
            } else {
                37. + 28.
                    * (u8::from(walk.is_some())
                        + u8::from(investigate.is_some())
                        + u8::from(ws.is_some())) as f32
            };
            panel(220.)
                .mt(px(offset))
                .child(item(
                    "defer-hour",
                    None,
                    "For 1 hour".into(),
                    None,
                    Choice::Hour,
                ))
                .child(item(
                    "defer-tomorrow",
                    None,
                    "Until tomorrow 9:00".into(),
                    Some("D"),
                    Choice::Tomorrow,
                ))
                .when_some(self.reply_watch(), |p, (name, watch)| {
                    p.child(item(
                        "defer-replies",
                        None,
                        format!("Until {} replies", crate::agents::words::visible(&name)),
                        None,
                        Choice::Act(Act::Defer(Defer::Event(watch))),
                    ))
                })
                .child(item(
                    "defer-monday",
                    None,
                    "Until Monday".into(),
                    None,
                    Choice::Monday,
                ))
                .child(sep())
                .child(item(
                    "pick-time",
                    None,
                    "Pick a time…".into(),
                    None,
                    Choice::Pick,
                ))
        });
        // Each panel takes ↑ ↓ Home End over its own items.
        let keys = |defer: bool| {
            let items: Vec<FocusHandle> = drawn
                .borrow()
                .iter()
                .filter(|id| in_defer(id) == defer)
                .filter_map(|id| self.menu_focus.handle(id).cloned())
                .collect();
            cx.listener(move |card, e: &gpui::KeyDownEvent, w, cx| {
                if ui::menu_key(e, &items, w, cx) {
                    cx.stop_propagation();
                    return;
                }
                if e.is_held || e.prefer_character_input || e.keystroke.modifiers.modified() {
                    return;
                }
                let choice = match (defer, e.keystroke.key.as_str()) {
                    (false, "w") => walk.map(|t| Choice::Act(Act::Walkthrough(t))),
                    (false, "i") => investigate.map(|t| Choice::Act(Act::Investigate(t))),
                    (false, "r") if !suggestion && target.is_some() => {
                        Some(Choice::Act(Act::Reject))
                    }
                    (false, "x") if !suggestion && target.is_some() => {
                        Some(Choice::Act(Act::Dismiss))
                    }
                    (true, "d") => Some(Choice::Tomorrow),
                    _ => None,
                };
                if let Some(choice) = choice {
                    card.choose(choice, target, w, cx);
                    cx.stop_propagation();
                }
            })
        };
        let menu = menu.on_key_down(keys(false));
        let submenu = submenu.map(|s| s.on_key_down(keys(true)));
        let show_main = !suggestion || !self.defer_open;
        let popup = h_flex()
            .key_context("InboxMenu")
            .id(SharedString::from(format!(
                "more-{}-{}-{}",
                cx.entity_id(),
                self.visit,
                target.map_or(0, |v| v.version)
            )))
            .items_start()
            .gap(px(4.))
            .on_mouse_down_out(cx.listener(|c, _, _, cx| {
                c.menu = false;
                c.defer_open = false;
                cx.notify();
            }))
            .capture_key_down(cx.listener(|c, e: &gpui::KeyDownEvent, _, _| {
                c.menu_focus.held = e.is_held || e.prefer_character_input
            }))
            .capture_key_up(cx.listener(|c, _: &gpui::KeyUpEvent, w, _| {
                if c.menu_focus.held {
                    w.prevent_default();
                }
            }))
            .children(submenu)
            .when(show_main, |p| p.child(menu));
        div()
            .absolute()
            .top(px(36.))
            .right_0()
            .w(px(0.))
            .h(px(0.))
            .child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(popup),
                )
                .with_priority(2),
            )
            .into_any_element()
    }
}

#[cfg(test)]
impl Card {
    /// The menu item with the focus, if one has it.
    #[allow(dead_code)]
    pub(in crate::inbox) fn menu_focused(&self, w: &Window) -> Option<&'static str> {
        ITEMS
            .into_iter()
            .find(|id| self.menu_focus.handle(id).is_some_and(|h| h.is_focused(w)))
    }
}

#[test]
fn every_item_the_menus_draw_has_a_handle() {
    // The menus' code, above this test (whose own text would match).
    let src = include_str!("menu.rs");
    let src = src.split("#[cfg(test)]").next().unwrap_or_default();
    let items: Vec<&str> = src
        .split("item(")
        .skip(1)
        .filter_map(|rest| rest.trim_start().strip_prefix('"')?.split('"').next())
        .collect();
    // Each of ITEMS is drawn somewhere, and nothing else is.
    assert_eq!(items.len(), ITEMS.len(), "{items:?}");
    for id in items {
        assert!(ITEMS.contains(&id), "{id} has no handle");
    }
}
