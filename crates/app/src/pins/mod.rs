//! Pins (plan §4 M9, frames `pins` and `pins-blocks`): live panels, each a head and its
//! blocks, in a grid of four columns (two when narrow), a wide pin across two.
//!
//! Nothing on a pin is a link: no text is read for one, and everything a pin says is drawn as
//! written, with what would hide itself as its escape. A choice, a button or a tick only
//! answers the pin's owner (`pins.press`, on the version drawn): it opens nothing, starts
//! nothing and goes nowhere in the app. Anything it leads to comes as its own card.

mod blocks;
pub(crate) mod data;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use armageddon_proto::local_api::pins::{Pin, PinBy, Press, PressPin, UnpinPin};
use armageddon_proto::local_api::{ApiErrorCode, PinId, Topic, WorkstreamId};
use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use crate::api::client::CallError;
use crate::api::store::Store;
use crate::clock::Clock;
use crate::theme::States;
use crate::ui::{self, IconSize};

/// What the page says when the daemon doesn't serve pins, or they haven't come.
pub(crate) const UNSERVED: &str = "Pins aren't available yet.";
/// What it says when nothing is pinned.
pub(crate) const EMPTY: &str = "Nothing is pinned.";
/// In place of the blocks of a pin past its bounds.
pub(crate) const UNSHOWN: &str = "This pin can't be shown";
/// Under a block whose press found its agent finished (or the store briefly away).
pub(crate) const AGENT_GONE: &str = "Its agent has finished, so this goes nowhere";

/// The grid's gap, and the width under which it has two columns.
const GAP: f32 = 16.;
const NARROW: f32 = 1200.;

pub(crate) struct Pins {
    workstream_id: Option<WorkstreamId>,
    chat_visible: bool,
    rail_width: Option<f32>,
    chat_width: Option<f32>,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    local: HashMap<PinId, data::Local>,
    /// Each pin's ⋯ and its checklist items' focus.
    handles: HashMap<String, FocusHandle>,
    /// The pin whose ⋯ menu is open.
    menu: Option<PinId>,
    /// Each input block's field, by its key, and what listens for its Enter.
    inputs: HashMap<
        String,
        (
            gpui::Entity<gpui_component::input::InputState>,
            gpui::Subscription,
        ),
    >,
    _timer: gpui::Task<()>,
}

impl Pins {
    pub(crate) fn show_chat(&mut self, show: bool, cx: &mut Context<Self>) {
        self.chat_visible = show;
        if !show {
            self.chat_width = Some(0.);
        } else {
            self.chat_width = None;
        }
        cx.notify();
    }

    pub(crate) fn layout(&self) -> (f32, f32) {
        (
            self.rail_width.unwrap_or(-1.),
            self.chat_width.unwrap_or(-1.),
        )
    }

    pub(crate) fn set_layout(&mut self, rail_width: f32, chat_width: f32, cx: &mut Context<Self>) {
        self.rail_width = Some(rail_width);
        self.chat_width = Some(chat_width);
        self.chat_visible = chat_width > 0.;
        cx.notify();
    }
    #[cfg(test)]
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self::with_workstream(None, cx)
    }

    pub(crate) fn for_workstream(workstream_id: WorkstreamId, cx: &mut Context<Self>) -> Self {
        Self::with_workstream(Some(workstream_id), cx)
    }

    fn with_workstream(workstream_id: Option<WorkstreamId>, cx: &mut Context<Self>) -> Self {
        // "12 min ago" and a pin's `until` move without a push.
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        if let Some(store) = Store::global(cx) {
            store.update(cx, |s, cx| s.watch(Topic::Pins, cx));
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            cx.on_release(|_, cx| {
                if let Some(store) = Store::global(cx) {
                    store.update(cx, |s, cx| s.unwatch(&Topic::Pins, cx));
                }
            })
            .detach();
        }
        Self {
            workstream_id,
            chat_visible: true,
            rail_width: None,
            chat_width: None,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            local: HashMap::new(),
            handles: HashMap::new(),
            menu: None,
            inputs: HashMap::new(),
            _timer: timer,
        }
    }

    /// The pin `id` as the store has it now.
    fn pin_now(&self, id: &PinId, cx: &App) -> Option<Pin> {
        let store = Store::global(cx)?;
        let client = store.read(cx).client();
        client
            .pins
            .as_ref()?
            .pins
            .iter()
            .find(|p| &p.id == id)
            .cloned()
    }

    fn handle(&mut self, key: String, cx: &App) -> FocusHandle {
        self.handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// Sends `press` on block `block` of `pin`, at the version drawn. It answers only the
    /// pin's owner; what comes back replaces the pin when newer.
    fn press(&mut self, pin: &Pin, block: usize, press: Press, cx: &mut Context<Self>) {
        if pin.resting {
            return;
        }
        let Some(id) = pin.blocks.get(block).and_then(|b| b.id()).cloned() else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let (live, wake) = {
            let client = store.read(cx).client();
            (
                client.live() && client.has_snapshot(&Topic::Pins),
                client.pin_wake(&pin.id),
            )
        };
        if !live {
            return;
        }
        let at = data::Stamp {
            version: pin.version,
            wake,
        };
        let local = self.local.entry(pin.id.clone()).or_default();
        if !local.ready(at) {
            return;
        }
        local.pressing = Some(block);
        local.said = None;
        let params = PressPin {
            pin: pin.id.clone(),
            version: pin.version,
            block: id,
            press,
        };
        let answer = store.update(cx, |s, _| s.call(&params));
        let pin_id = pin.id.clone();
        let by_agent = matches!(pin.by, PinBy::Agent { .. });
        let input = matches!(params.press, Press::Input { .. });
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                let local = this.local.entry(pin_id).or_default();
                local.pressing = None;
                match result {
                    Ok(pin) => {
                        if let Some(store) = Store::global(cx) {
                            store.update(cx, |s, cx| s.pin_answered(pin, cx));
                        }
                        local.changing.remove(&block);
                        // The owner took the words: the field clears.
                        if input {
                            local.clear = Some(block);
                        }
                    }
                    Err(e) => {
                        let (words, gone) = refused(&e, by_agent);
                        if gone {
                            local.stopped = Some(at);
                        }
                        local.said = Some(data::Said {
                            block: Some(block),
                            words,
                            at: gone.then_some(at),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes `pin` off the page: it goes when the topic says it went.
    fn unpin(&mut self, pin: &Pin, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(store) = Store::global(cx) else {
            return;
        };
        let params = UnpinPin {
            pin: pin.id.clone(),
        };
        let answer = store.update(cx, |s, _| s.call(&params));
        let id = pin.id.clone();
        let by_agent = matches!(pin.by, PinBy::Agent { .. });
        cx.spawn(async move |this, cx| {
            if let Err(e) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    this.local.entry(id).or_default().said = Some(data::Said {
                        block: None,
                        words: refused(&e, by_agent).0,
                        at: None,
                    });
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn head(
        &mut self,
        pin: &Pin,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let (muted, fg) = (theme.muted_foreground, theme.foreground);
        let surface = states.surface.0;
        let now = Clock::current(cx);
        let tz = TimeZone::system();
        let by = match &pin.by {
            PinBy::You => "You".to_owned(),
            PinBy::Bridge { bridge } => crate::identity::source_display_name(bridge.as_str()),
            PinBy::Agent { kind, .. } => crate::agents::words::role(*kind).to_owned(),
        };
        // A bridge behind says so in place of its name: "GitLab is rate-limited".
        let behind = pin.bridge.as_ref().and_then(|b| {
            let store = Store::global(cx)?;
            let client = store.read(cx).client();
            let data = client.data();
            let summary = &data.inbox.as_ref()?.summary;
            crate::inbox::words::source_behind(b, &summary.behind, &data.bridges, now)
        });
        let when = ago(pin.updated_at.as_jiff(), now, &tz);
        let id = pin.id.as_str().to_owned();
        let more_id = format!("pin-{id}-more");
        let focus = self.handle(more_id.clone(), cx);
        let unpin = self.handle(format!("pin-{id}-unpin"), cx);
        let open = self.menu.as_ref() == Some(&pin.id);
        let shown = open || focus.is_focused(window);
        let more = {
            let pin_id = pin.id.clone();
            ui::icon_button_sized(
                SharedString::from(more_id.clone()),
                "ellipsis",
                IconSize::Small,
                &focus,
                surface,
                window,
                cx,
            )
            .debug_selector({
                let s = more_id.clone();
                move || s.clone()
            })
            .on_click({
                let unpin = unpin.clone();
                cx.listener(move |this, _, w, cx| {
                    this.menu = if this.menu.as_ref() == Some(&pin_id) {
                        None
                    } else {
                        // Open, the focus goes to its item, as in every menu.
                        unpin.focus(w, cx);
                        Some(pin_id.clone())
                    };
                    cx.notify();
                })
            })
        };
        let group = SharedString::from(format!("pin-{id}"));
        let byline = h_flex()
            .gap(px(4.))
            .min_w_0()
            .child(match behind {
                Some(words) => h_flex()
                    .gap(px(4.))
                    .child(ui::icon("circle-dashed", 14, states.degraded.foreground.0))
                    .child(t(12., 400, states.degraded.foreground.0, words))
                    .into_any_element(),
                None => t(12., 400, muted, visible(&by)).into_any_element(),
            })
            .child(t(12., 400, muted, format!("· {when}")));
        h_flex()
            .items_start()
            .gap(px(8.))
            .mb(px(16.))
            .min_h(px(36.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .min_w_0()
                            .when(pin.waits_on_you && !pin.resting, |s| {
                                s.child(ui::dot(states.needs_you.solid.0).debug_selector({
                                    let s = format!("pin-{id}-waits");
                                    move || s.clone()
                                }))
                            })
                            .child(t(13., 600, fg, visible(&pin.title)).min_w_0()),
                    )
                    .child(byline),
            )
            .child(
                div()
                    .relative()
                    .mt(px(-4.))
                    .mr(px(-8.))
                    .when(!shown, |s| {
                        s.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                    })
                    .child(more)
                    .when(open, |s| {
                        s.child(self.menu_panel(pin, live, (&unpin, &focus), cx))
                    }),
            )
            .into_any_element()
    }

    /// The ⋯ menu: Unpin. Its keys are a menu's, and Escape closes it back to ⋯.
    fn menu_panel(
        &self,
        pin: &Pin,
        live: bool,
        (unpin, more): (&FocusHandle, &FocusHandle),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme();
        let item = format!("pin-{}-unpin", pin.id.as_str());
        let target = pin.clone();
        let items = vec![unpin.clone()];
        let more = more.clone();
        div()
            .absolute()
            .top(px(28.))
            .right_0()
            .w(px(160.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(t.popover)
            .shadow_lg()
            .border_1()
            .border_color(t.border)
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(move |_, e: &gpui::KeyDownEvent, w, cx| {
                if ui::menu_key(e, &items, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(move |this, _: &crate::keys::Dismiss, w, cx| {
                this.menu = None;
                more.focus(w, cx);
                cx.notify();
            }))
            .child(
                h_flex()
                    .id(SharedString::from(item.clone()))
                    .debug_selector(move || item.clone())
                    .track_focus(unpin)
                    .h(px(28.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(t.ring))
                    .items_center()
                    .hover(|s| s.bg(t.accent))
                    .when(!live, |s| s.opacity(ui::DISABLED_OPACITY))
                    .child(ui::text(13., 400, t.popover_foreground, "Unpin"))
                    .when(live, |s| {
                        s.on_click(cx.listener(move |this, _, _, cx| this.unpin(&target, cx)))
                    }),
            )
            .into_any_element()
    }

    fn pin(
        &mut self,
        pin: &Pin,
        columns: u16,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let surface = if self.workstream_id.is_some() && !cx.theme().mode.is_dark() {
            cx.theme().background
        } else {
            States::current(cx).surface.0
        };
        let muted = cx.theme().muted_foreground;
        let head = self.head(pin, live, window, cx);
        let id = pin.id.as_str().to_owned();
        let wake = Store::global(cx)
            .map(|s| s.read(cx).client().pin_wake(&pin.id))
            .unwrap_or(0);
        let at = data::Stamp {
            version: pin.version,
            wake,
        };
        let local = self.local.entry(pin.id.clone()).or_default();
        if pin.resting {
            local.changing.clear();
        }
        let ready = live && !pin.resting && local.ready(at);
        let mut card = v_flex()
            .id(SharedString::from(format!("pin-{id}")))
            .group(SharedString::from(format!("pin-{id}")))
            .debug_selector({
                let s = format!("pin-{id}");
                move || s.clone()
            })
            .relative()
            .min_w_0()
            .bg(surface)
            .when(self.workstream_id.is_some(), |s| {
                s.border_1().border_color(cx.theme().border)
            })
            .rounded(px(12.))
            .pt(px(16.))
            .px(px(20.))
            .pb(px(20.))
            .when(pin.wide && columns > 1, |s| s.col_span(2))
            .child(head);
        if let Some(words) = local.said(None, at) {
            card = card.child(said(words, cx));
        }
        if !showable(pin) {
            return card.child(t(13., 400, muted, UNSHOWN)).into_any_element();
        }
        let shown: Vec<usize> = (0..pin.blocks.len())
            .filter(|i| blocks::drawn(&pin.blocks[*i]))
            .collect();
        let mut previous = None;
        for (n, &i) in shown.iter().enumerate() {
            let block = &pin.blocks[i];
            let last = n + 1 == shown.len();
            let gap = blocks::gap(previous, block);
            let drawn = blocks::draw(self, pin, i, ready, window, cx);
            let words = self
                .local
                .get(&pin.id)
                .and_then(|l| l.said(Some(i), at))
                .map(|w| said(w, cx));
            use armageddon_proto::local_api::pins::Block;
            // A row of buttons at the end sits at the pin's foot, unless it follows a field.
            let foot = last
                && matches!(block, Block::Buttons(_))
                && !matches!(previous, Some(Block::Input { .. }));
            // Sections one after another are ruled apart.
            let ruled = matches!(
                (previous, block),
                (Some(Block::Section { .. }), Block::Section { .. })
            );
            let rule = cx.theme().border;
            card = card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .when(foot, |s| s.mt_auto().pt(px(16.)))
                    .when(!foot && previous.is_some(), |s| s.mt(px(gap)))
                    .when(ruled, |s| s.border_t_1().border_color(rule).pt(px(8.)))
                    .child(drawn)
                    .children(words),
            );
            previous = Some(block);
        }
        card.into_any_element()
    }
}

/// Whether `pin` is within its bounds, its unknown blocks (which this build leaves out) aside.
pub(crate) fn showable(pin: &Pin) -> bool {
    let mut known = pin.clone();
    known
        .blocks
        .retain(|b| !matches!(b, armageddon_proto::local_api::pins::Block::Unknown));
    known.check().is_ok()
}

/// What a refused press or unpin says, and whether it found the pin's agent finished: only an
/// agent's pin has one to finish. What the daemon refuses as invalid, or as unavailable on a pin
/// no agent owns ("This pin takes no answers."), it says in its own words, and the pin stays
/// pressable.
fn refused(e: &CallError, by_agent: bool) -> (String, bool) {
    match e {
        CallError::Api(e) if e.code == ApiErrorCode::Unavailable && by_agent => {
            (AGENT_GONE.to_owned(), true)
        }
        CallError::Api(e)
            if matches!(
                e.code,
                ApiErrorCode::InvalidParams | ApiErrorCode::Unavailable
            ) && !e.message.trim().is_empty() =>
        {
            (visible(&e.message), false)
        }
        e => (crate::api::words::call_error(e).to_owned(), false),
    }
}

fn said(words: &str, cx: &App) -> AnyElement {
    t(
        12.,
        400,
        States::current(cx).failed.foreground.0,
        words.to_owned(),
    )
    .mt(px(8.))
    .into_any_element()
}

/// "just now", "12 min ago"; from an hour, the time ("08:45"), or the day and time.
fn ago(at: jiff::Timestamp, now: jiff::Timestamp, tz: &TimeZone) -> String {
    match now.as_second() - at.as_second() {
        ..60 => "just now".to_owned(),
        secs @ 60..3600 => format!("{} min ago", secs / 60),
        _ => crate::clock::when(at, now, tz),
    }
}

/// Text a pin shows, as written: what would hide itself drawn as its escape.
pub(crate) fn visible(s: &str) -> String {
    crate::agents::words::visible(s)
}

/// A pin's text, kept for the tests as it is drawn.
pub(crate) fn t(
    size: f32,
    weight: u16,
    color: gpui::Hsla,
    s: impl Into<SharedString>,
) -> gpui::Div {
    let s = s.into();
    #[cfg(test)]
    tests::probe::put(&s);
    ui::text(size, weight, color, s)
}

impl Render for Pins {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let (list, live) = match Store::global(cx) {
            Some(store) => {
                let client = store.read(cx).client();
                (
                    client.pins.clone(),
                    client.live() && client.has_snapshot(&Topic::Pins),
                )
            }
            None => (None, false),
        };
        let now = Clock::current(cx);
        let embedded = self.workstream_id.is_some();
        let columns: u16 = if embedded {
            let width = f32::from(window.viewport_size().width);
            let rail = self.rail_width.unwrap_or_else(|| {
                if crate::shell::Shell::is_narrow(window) {
                    0.
                } else {
                    crate::sidebars::main_width(window, false, cx)
                }
            });
            let chat = self.chat_width.unwrap_or_else(|| {
                if !self.chat_visible {
                    0.
                } else {
                    crate::sidebars::lead_chat_width(window, (width - rail).max(0.), cx)
                }
            });
            pin_columns(width - rail - chat)
        } else if f32::from(window.viewport_size().width) < NARROW {
            2
        } else {
            4
        };
        let body: AnyElement = match list {
            None => t(13., 400, muted, UNSERVED).into_any_element(),
            Some(list) => {
                let pins: Vec<Pin> = list
                    .pins
                    .into_iter()
                    .filter(|p| p.until.is_none_or(|u| u.as_jiff() > now))
                    .filter(|p| match &self.workstream_id {
                        Some(ws) => p.workstream_id.as_ref() == Some(ws),
                        None => true,
                    })
                    .collect();
                if pins.is_empty() {
                    t(13., 400, muted, EMPTY).into_any_element()
                } else {
                    let cards: Vec<AnyElement> = pins
                        .iter()
                        .map(|p| self.pin(p, columns, live, window, cx))
                        .collect();
                    div()
                        .grid()
                        .grid_cols(columns)
                        .gap(px(GAP))
                        .w_full()
                        .children(cards)
                        .into_any_element()
                }
            }
        };
        v_flex()
            .id("pins")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(if embedded {
                v_flex().w_full().px(px(28.)).py(px(24.)).child(body)
            } else {
                v_flex()
                    .w_full()
                    .pt(px(crate::shell::BAR_HEIGHT + 12.))
                    .px(px(40.))
                    .pb(px(40.))
                    .child(div().mb(px(24.)).child(t(22., 600, fg, "Pins")))
                    .child(body)
            })
    }
}

fn pin_columns(width: f32) -> u16 {
    ((width - 56. + GAP) / (290. + GAP)).floor().max(1.) as u16
}

#[test]
fn workstream_pins_allow_for_two_gutters_and_the_gap() {
    assert_eq!(pin_columns(647.), 1);
    assert_eq!(pin_columns(652.), 2);
    assert_eq!(pin_columns(958.), 3);
}
