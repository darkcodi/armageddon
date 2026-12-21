//! Settings › Bridges' pages: the list (frames `bridges`, `bridges-empty`) and a bridge's own
//! page (frames `bridge-overview`, `bridge-coverage`), and what their buttons do.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{
    BuiltinBridge, NewMode, RegenerateToken, RegisterBridge, RemoveBridge, RestartBridge,
    RevealToken, ScanNow, SetBridgeEnabled, TestBridge,
};
use std::collections::HashSet;
use std::time::Duration;

use armageddon_proto::local_api::coverage::{CoverageReport, ScopeHealth};
use armageddon_proto::local_api::{Bridge, BridgeStatus, Call, Mode, ScopeCoverage};
use armageddon_proto::scans::ScanStatus;
use gpui::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::form_view::FormView;
use super::{COPIED_SHOWN, Confirming, NOTE_SHOWN, Page, SettingsWindow};
use crate::api::client::CallError;
use crate::api::store::{self, Store};
use crate::api::words::call_error;
use crate::bridges::timeline::{self, Kind, Status};
use crate::bridges::token::Token;
use crate::bridges::words::{self, Action, At, Glyph, Line};
use crate::clock::{Clock, when};
use crate::dialogs::{self, Confirm};
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, Choice, StyledExt as _, dot, glyph_box, icon, text,
};

/// Only the current page's Restart. A failure survives automatic retries until a run.
pub(super) struct Restart {
    id: BridgeId,
    pressed: jiff::Timestamp,
    reason: Option<String>,
}

/// How often a bridge's page fetches its coverage again, with no change to prompt it.
pub const COVERAGE_EVERY: Duration = Duration::from_secs(5 * 60);
/// The least time between two fetches that a change prompts.
pub const COVERAGE_AT_MOST: Duration = Duration::from_secs(10);

/// When to fetch a page's coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    Now,
    After(Duration),
    /// Not until the next look.
    Later,
}

/// When to fetch: at once for a page just shown or after [`COVERAGE_EVERY`]; after a change, at
/// once unless the last fetch was within [`COVERAGE_AT_MOST`], then when that is up.
pub fn coverage_due(new_page: bool, changed: bool, since: Option<Duration>) -> Due {
    match since {
        _ if new_page => Due::Now,
        None => Due::Now,
        Some(since) if since >= COVERAGE_EVERY => Due::Now,
        Some(since) if changed && since >= COVERAGE_AT_MOST => Due::Now,
        Some(since) if changed => Due::After(COVERAGE_AT_MOST - since),
        Some(_) => Due::Later,
    }
}

/// A full-width bar: the 680 column less a row's 16 a side.
#[cfg(test)]
pub(super) const BAR_WIDTH: f32 = super::COLUMN_WIDTH - 34.;

/// The bridge column including its page gutters.
fn column() -> gpui::Div {
    v_flex()
        .w_full()
        .max_w(px(super::COLUMN_WIDTH + 64.))
        .mx_auto()
        .px(px(32.))
        .pt(px(8.))
        .pb(px(56.))
}

/// A group of rows on the surface, rounded 12, as the mock's `.group`.
pub(super) fn group(cx: &App) -> gpui::Div {
    let t = cx.theme();
    v_flex()
        .bg(if t.mode.is_dark() {
            States::current(cx).surface.0
        } else {
            t.background
        })
        .rounded(px(12.))
        .border_1()
        .border_color(t.border)
}

/// Full-width hairlines separate the rows within each settings group.
pub(super) fn group_row(first: bool, cx: &App) -> gpui::Div {
    let border = States::current(cx).border_subtle.0;
    h_flex()
        .relative()
        .min_h(px(50.))
        .px(px(18.))
        .py(px(13.))
        .gap(px(12.))
        .items_center()
        .when(!first, |s| {
            s.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(border),
            )
        })
}

/// A bridge's glyph in Settings' nav: the list's, and none when all is well, so the nav and
/// the list never disagree.
pub(super) fn nav_glyph(bridge: &Bridge, at: At) -> Option<Glyph> {
    match words::list_line(bridge, at).glyph {
        Glyph::Good | Glyph::None => None,
        g => Some(g),
    }
}

/// Show the same health as the list, including the quiet connected and off states.
pub(super) fn nav_mark(bridge: Option<&Bridge>, cx: &App) -> (Hsla, Option<(&'static str, Hsla)>) {
    let s = States::current(cx);
    let Some(bridge) = bridge else {
        return (cx.theme().border, None);
    };
    let (now, tz) = now(cx);
    let at = At { now, tz: &tz };
    match nav_glyph(bridge, at) {
        Some(Glyph::Failed) => (
            s.needs_you.solid.0,
            Some(("Failed", s.needs_you.foreground.0)),
        ),
        Some(Glyph::Needs) => (
            s.needs_you.solid.0,
            Some(("Set up", s.needs_you.foreground.0)),
        ),
        Some(Glyph::Degraded) => (
            s.degraded.solid.0,
            Some(("Behind", s.degraded.foreground.0)),
        ),
        Some(Glyph::Working) => (s.working.solid.0, None),
        _ if bridge.enabled => (s.good.solid.0, None),
        _ => (cx.theme().border, None),
    }
}

/// A state line's glyph, `size` across: the list's are 14, as are the head's.
fn glyph(glyph: Glyph, id: SharedString, needs_dot: f32, cx: &App) -> Option<AnyElement> {
    let states = States::current(cx);
    let el = match glyph {
        Glyph::Good => icon("circle-check", 14, states.good.foreground.0).into_any_element(),
        Glyph::Degraded => {
            icon("circle-dashed", 14, states.degraded.foreground.0).into_any_element()
        }
        Glyph::Needs => dot(states.needs_you.solid.0)
            .size(px(needs_dot))
            .into_any_element(),
        Glyph::Failed => icon("circle-x", 14, states.failed.foreground.0).into_any_element(),
        Glyph::Working => ui::spinner(id, states.working.solid.0).into_any_element(),
        Glyph::None => return None,
    };
    Some(glyph_box().size(px(14.)).child(el).into_any_element())
}

/// The colour a line's words take: its state's, or muted when all is well or off.
fn words_colour(glyph: Glyph, cx: &App) -> Hsla {
    let states = States::current(cx);
    match glyph {
        Glyph::Degraded => states.degraded.foreground.0,
        Glyph::Needs => states.needs_you.foreground.0,
        Glyph::Failed => states.failed.foreground.0,
        Glyph::Good | Glyph::Working | Glyph::None => cx.theme().muted_foreground,
    }
}

/// Now, and the zone times are said in.
fn now(cx: &App) -> (jiff::Timestamp, TimeZone) {
    (Clock::current(cx), TimeZone::system())
}

/// Add bridge…: opens the dialog, when the daemon would take a register.
fn add_button(
    label: &'static str,
    kind: ButtonKind,
    height: ButtonHeight,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let state = store::acting("add-bridge", cx);
    let button = ui::button("add-bridge", label, kind, height, state, cx);
    let button = if state == ButtonState::Ready {
        button.on_click(cx.listener(|this, _, window, cx| {
            this.open_add(window, cx);
        }))
    } else {
        button
    };
    div()
        .debug_selector(|| "add-bridge".into())
        .child(button)
        .into_any_element()
}

/// Finds the primary registered bridge occupying `builtin`'s native slot (preferring the
/// canonical id `builtin.as_str()`, else the first matching `Mode::Builtin`).
pub(super) fn primary_native_bridge(
    bridges: &[Bridge],
    builtin: BuiltinBridge,
) -> Option<(usize, &Bridge)> {
    bridges
        .iter()
        .enumerate()
        .find(|(_, b)| b.mode == Mode::Builtin { builtin } && b.id.as_str() == builtin.as_str())
        .or_else(|| {
            bridges
                .iter()
                .enumerate()
                .find(|(_, b)| b.mode == Mode::Builtin { builtin })
        })
}

impl SettingsWindow {
    /// Settings › Bridges (frame `bridges`): the five native bridges (always shown, disabled by
    /// default), followed by any custom bridges, then Add bridge….
    pub(super) fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (now, tz) = now(cx);
        let at = At { now, tz: &tz };
        let bridges = self.bridges.clone();
        let mut claimed = HashSet::new();
        let mut native_rows = Vec::with_capacity(BuiltinBridge::ALL.len());
        for builtin in BuiltinBridge::ALL {
            let first = false;
            if let Some((ix, bridge)) = primary_native_bridge(&bridges, builtin) {
                claimed.insert(ix);
                native_rows.push(self.list_row(ix, bridge, first, at, window, cx));
            } else {
                native_rows.push(self.native_list_row(builtin, first, window, cx));
            }
        }
        let custom_rows: Vec<AnyElement> = bridges
            .iter()
            .enumerate()
            .filter(|(ix, _)| !claimed.contains(ix))
            .enumerate()
            .map(|(pos, (ix, bridge))| self.list_row(ix, bridge, pos == 0, at, window, cx))
            .collect();
        let muted = cx.theme().muted_foreground;
        let has_custom = !custom_rows.is_empty();
        column()
            .child(h_flex().gap(px(10.)).mb(px(20.))
                .child(text(14.,400,muted,"Armageddon reads your tools through these.").flex_1())
                .child(add_button("Add bridge…",ButtonKind::Secondary,ButtonHeight::Regular,cx)))
            .child(group(cx).child(group_row(true,cx).min_h(px(36.)).py(px(8.))
                .child(text(12.,500,muted,"Bridge").w(px(172.)))
                .child(text(12.,500,muted,"State").flex_1())
                .child(text(12.,500,muted,"On").w(px(36.)).text_center()))
                .children(native_rows))
            .when(!has_custom, |s|s.child(text(13.,400,muted,"No custom bridges yet. Add a program Armageddon runs or a URL a bridge serves.").mt(px(16.))))
            .when(has_custom, |s| {
                s.child(group_label_at("Custom", 24.))
                    .child(group(cx).children(custom_rows))
            })
    }

    fn native_list_row(
        &mut self,
        builtin: BuiltinBridge,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let slug = builtin.as_str();
        let on = self.enabling_native.contains(&builtin);
        let note = self
            .native_note
            .as_ref()
            .filter(|(kind, _)| *kind == builtin)
            .map(|(_, line)| line.clone());
        let (mark, colour, words) = if let Some(note) = note {
            let colour = words_colour(note.glyph, cx);
            let mark = glyph(
                note.glyph,
                format!("native-list-glyph-{slug}").into(),
                7.,
                cx,
            );
            (mark, colour, note.words)
        } else if on {
            let mark = glyph(
                Glyph::Working,
                format!("native-list-glyph-{slug}").into(),
                7.,
                cx,
            );
            (mark, muted, "Starting".to_owned())
        } else {
            (None, muted, format!("Off · {}", builtin.description()))
        };
        let switch = self.native_switch(builtin, false, window, cx);
        group_row(first, cx)
            .id(SharedString::from(format!("native-bridge-row-{slug}")))
            .debug_selector(move || format!("native-bridge-row-{slug}"))
            .min_h(px(56.))
            .cursor_pointer()
            .hover(|s| s.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(Page::NativeBridge(builtin), window, cx)
            }))
            .child(
                h_flex()
                    .gap(px(10.))
                    .w(px(172.))
                    .child(ui::builtin_logo(builtin, 24., cx))
                    .child(
                        text(13., 500, fg, builtin.label())
                            .debug_selector(move || format!("native-bridge-name-{slug}"))
                            .truncate(),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .flex_1()
                    .min_w_0()
                    .children(mark)
                    .child(
                        text(13., 400, colour, words)
                            .debug_selector(move || format!("native-bridge-line-{slug}"))
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .child(switch)
            .into_any_element()
    }

    fn list_row(
        &mut self,
        ix: usize,
        bridge: &Bridge,
        first: bool,
        at: At,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg = cx.theme().foreground;
        let subtle = States::current(cx).foreground_subtle.0;
        let line = words::list_line(bridge, at);
        let off = !self.enabled(bridge) && !matches!(bridge.status, BridgeStatus::Removing { .. });
        // Off, the name and the badge are dimmed, as the mock's `.br-row.off`.
        let dim = if off { 0.55 } else { 1. };
        let colour = words_colour(line.glyph, cx);
        // The list leaves well alone: no glyph for a good line.
        let mark = match line.glyph {
            Glyph::Good => None,
            g => glyph(g, format!("list-glyph-{ix}").into(), 7., cx),
        };
        let page = Page::Bridge(bridge.id.clone());
        let switch = self.switch(bridge, false, window, cx);
        if let Mode::Builtin { builtin } = bridge.mode {
            let id = bridge.id.clone();
            return group_row(false, cx)
                .id(("bridge-row", ix))
                .debug_selector(move || format!("bridge-row-{ix}"))
                .min_h(px(56.))
                .cursor_pointer()
                .hover(|r| r.bg(cx.theme().list_hover))
                .on_click(cx.listener(move |this, _, w, cx| this.show(page.clone(), w, cx)))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .w(px(172.))
                        .child(ui::builtin_logo(builtin, 24., cx))
                        .child(
                            text(13., 500, fg, crate::identity::bridge_display_name(bridge))
                                .truncate()
                                .min_w_0()
                                .debug_selector(move || format!("bridge-name-{ix}")),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .flex_1()
                        .min_w_0()
                        .children(mark)
                        .child(
                            text(13., 400, colour, line.words)
                                .min_w_0()
                                .truncate()
                                .debug_selector(move || format!("bridge-line-{ix}")),
                        )
                        .when(!line.until.is_empty(), |s| {
                            s.child(text(12., 400, colour, line.until).flex_none())
                        }),
                )
                .when(words::missing_secret(bridge), |s| {
                    s.child(
                        ui::button(
                            SharedString::from(format!("fix-token-{ix}")),
                            "Re-enter token",
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            ButtonState::Ready,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            this.show(Page::Bridge(id.clone()), w, cx);
                            this.fill_in(&id, w, cx);
                        })),
                    )
                })
                .child(switch)
                .into_any_element();
        }
        group_row(first, cx)
            .id(("bridge-row", ix))
            .debug_selector(move || format!("bridge-row-{ix}"))
            .min_h(px(64.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.show(page.clone(), window, cx)))
            .child(ui::bridge_badge(bridge, 32., cx).opacity(dim))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(13., 500, fg, bridge.name.clone())
                            .debug_selector(move || format!("bridge-name-{ix}"))
                            .truncate()
                            .opacity(dim),
                    )
                    .child(
                        h_flex()
                            .mt(px(2.))
                            .gap(px(6.))
                            .min_w_0()
                            .children(mark)
                            .child(
                                // The message, then when it ends, whole, as one line of text.
                                h_flex()
                                    .min_w_0()
                                    .child(
                                        text(12., 400, colour, line.words)
                                            .debug_selector(move || format!("bridge-line-{ix}"))
                                            .min_w_0()
                                            .truncate(),
                                    )
                                    .when(!line.until.is_empty(), |s| {
                                        s.child(
                                            text(12., 400, colour, line.until)
                                                .debug_selector(move || {
                                                    format!("bridge-until-{ix}")
                                                })
                                                .whitespace_nowrap()
                                                .flex_none(),
                                        )
                                    }),
                            ),
                    ),
            )
            .child({
                // The mode stays whole; the version, the bridge's own text, ends with an
                // ellipsis before it takes more than 30 % of the row from the name.
                let (mode, version) = words::mode_and_version(bridge);
                h_flex()
                    .debug_selector(move || format!("bridge-version-{ix}"))
                    .min_w_0()
                    .max_w(relative(0.3))
                    .child(
                        text(12., 400, subtle, mode)
                            .debug_selector(move || format!("bridge-mode-{ix}"))
                            .whitespace_nowrap()
                            .flex_none(),
                    )
                    .when_some(version, |s, version| {
                        s.child(
                            text(12., 400, subtle, format!(" · {version}"))
                                .min_w_0()
                                .truncate()
                                .tabular(),
                        )
                    })
            })
            .child(switch)
            .into_any_element()
    }

    /// Whether the bridge is on, or is being turned on.
    pub(super) fn enabled(&self, bridge: &Bridge) -> bool {
        self.enabling
            .get(&bridge.id)
            .copied()
            .unwrap_or(bridge.enabled)
    }

    /// The bridge's switch, in the list (`on_page` false) or on its page.
    fn switch(
        &mut self,
        bridge: &Bridge,
        on_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = bridge.id.clone();
        let focus = self
            .switch_focus
            .entry((id.clone(), on_page))
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let on = self.enabled(bridge);
        let ready = store::acting("bridge-enabled", cx) == ButtonState::Ready
            && !self.busy.contains(&(id.clone(), "bridge-enabled"))
            && !matches!(bridge.status, BridgeStatus::Removing { .. });
        let choice = if ready {
            Choice::Ready
        } else {
            Choice::Disabled
        };
        let surface = if on_page {
            cx.theme().background
        } else {
            States::current(cx).surface.0
        };
        let this = cx.entity();
        let toggle: ui::OnChoice = Box::new(move |_, cx| {
            let id = id.clone();
            this.update(cx, |this, cx| this.set_enabled(id, !on, cx));
        });
        let selector = if on_page {
            "page-switch"
        } else {
            "list-switch"
        };
        let ix = bridge.id.as_str().to_owned();
        div()
            .flex_none()
            .debug_selector(move || format!("{selector}-{ix}"))
            .child(ui::switch(
                SharedString::from(format!("{selector}-{}", bridge.id.as_str())),
                ui::ChoiceAt {
                    on,
                    choice,
                    focus: &focus,
                    surface,
                },
                toggle,
                window,
                cx,
            ))
            .into_any_element()
    }

    /// An unregistered native bridge's toggle switch, in the list (`on_page` false) or on its
    /// page. Turning it on registers and starts the native bridge.
    fn native_switch(
        &mut self,
        builtin: BuiltinBridge,
        on_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self
            .native_switch_focus
            .entry((builtin, on_page))
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let on = self.enabling_native.contains(&builtin);
        let ready = store::acting("add-bridge", cx) == ButtonState::Ready
            && !self.busy_native.contains(&builtin);
        let choice = if ready {
            Choice::Ready
        } else {
            Choice::Disabled
        };
        let surface = if on_page {
            cx.theme().background
        } else {
            States::current(cx).surface.0
        };
        let this = cx.entity();
        let toggle: ui::OnChoice = Box::new(move |_, cx| {
            this.update(cx, |this, cx| {
                if !on {
                    this.enable_native(builtin, cx);
                }
            });
        });
        let selector = if on_page {
            "page-switch-native"
        } else {
            "list-switch-native"
        };
        let slug = builtin.as_str();
        div()
            .flex_none()
            .debug_selector(move || format!("{selector}-{slug}"))
            .child(ui::switch(
                SharedString::from(format!("{selector}-{slug}")),
                ui::ChoiceAt {
                    on,
                    choice,
                    focus: &focus,
                    surface,
                },
                toggle,
                window,
                cx,
            ))
            .into_any_element()
    }

    /// The detail page for an unregistered native bridge: logo, title, switch to turn it on,
    /// short description, and its Native connection facts.
    pub(super) fn native_bridge_page(
        &mut self,
        builtin: BuiltinBridge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let on = self.enabling_native.contains(&builtin);
        let line = if let Some((_, note)) = self
            .native_note
            .as_ref()
            .filter(|(kind, _)| *kind == builtin)
        {
            note.clone()
        } else if on {
            Line {
                glyph: Glyph::Working,
                words: "Starting".into(),
                ..Line::default()
            }
        } else {
            Line {
                glyph: Glyph::None,
                words: "Off".into(),
                ..Line::default()
            }
        };
        let colour = match line.glyph {
            Glyph::Good => muted,
            g => words_colour(g, cx),
        };
        let mark = glyph(line.glyph, "native-head-glyph".into(), 8., cx);
        let switch = self.native_switch(builtin, true, window, cx);
        let head = h_flex()
            .mt(px(16.))
            .mb(px(32.))
            .gap(px(16.))
            .child(ui::builtin_logo(builtin, 44., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(22., 600, fg, builtin.label())
                            .line_height(px(28.))
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .debug_selector(|| "head-line".into())
                            .mt(px(2.))
                            .gap(px(6.))
                            .min_w_0()
                            .children(mark)
                            .child(
                                text(13., 400, colour, line.words)
                                    .debug_selector(|| "head-words".into())
                                    .min_w_0()
                                    .whitespace_normal(),
                            ),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "head-switch".into())
                    .flex_none()
                    .child(switch),
            );
        let intro = group(cx).child(
            group_row(true, cx).child(
                v_flex()
                    .gap(px(4.))
                    .flex_1()
                    .min_w_0()
                    .child(text(13., 500, fg, builtin.description()).whitespace_normal())
                    .child(
                        text(
                            13.,
                            400,
                            muted,
                            format!(
                                "Turn on {} to start it and configure its settings.",
                                builtin.label()
                            ),
                        )
                        .whitespace_normal(),
                    ),
            ),
        );
        let connection_group = group(cx)
            .child(
                group_row(true, cx)
                    .child(text(13., 400, fg, "Mode").flex_none())
                    .child(
                        text(13., 400, muted, "Native")
                            .flex_1()
                            .min_w_0()
                            .text_right(),
                    ),
            )
            .child(
                group_row(false, cx)
                    .child(text(13., 400, fg, "Bridge").flex_none())
                    .child(
                        text(13., 400, muted, builtin.label())
                            .flex_1()
                            .min_w_0()
                            .text_right(),
                    ),
            );
        column()
            .child(head)
            .child(intro)
            .child(group_label_at("Connection", 24.))
            .child(connection_group)
    }

    /// Fetches the page's coverage when it is due (see [`coverage_due`]).
    pub(super) fn want_coverage(&mut self, cx: &mut Context<Self>) {
        let Page::Bridge(id) = self.page.clone() else {
            self.coverage_for = None;
            self._coverage_due = None;
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let seen: Vec<_> = store
            .read(cx)
            .client()
            .data()
            .coverage
            .iter()
            .filter(|s| s.bridge == id)
            .cloned()
            .collect();
        let new_page = self.coverage_for.as_ref() != Some(&id);
        let changed = seen != self.coverage_seen;
        self.coverage_seen = seen;
        let now = cx.background_executor().now();
        let since = self.fetched_at.map(|at| now.saturating_duration_since(at));
        match coverage_due(new_page, changed, since) {
            Due::Now => self.fetch_coverage(id, cx),
            Due::After(wait) => self.fetch_after(wait, cx),
            Due::Later => {}
        }
    }

    fn fetch_coverage(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        // Not connected, the call can't go and doesn't count: the page is new again, so it
        // fetches as soon as the connection comes up.
        if !store
            .read(cx)
            .can(armageddon_proto::local_api::Capability::Read)
        {
            self.coverage_for = None;
            self.fetched_at = None;
            self._coverage_due = None;
            return;
        }
        store.update(cx, |store, cx| store.fetch_coverage(id.clone(), cx));
        self.coverage_for = Some(id);
        self.fetched_at = Some(cx.background_executor().now());
        self.fetch_after(COVERAGE_EVERY, cx);
    }

    /// Fetches the page's coverage after `wait`, in place of any fetch already waiting.
    fn fetch_after(&mut self, wait: Duration, cx: &mut Context<Self>) {
        self._coverage_due = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                if let Page::Bridge(id) = this.page.clone() {
                    this.fetch_coverage(id, cx);
                }
            })
            .ok();
        }));
    }

    /// A bridge's page (frames `bridge-overview`, `bridge-coverage`).
    pub(super) fn bridge_page(
        &mut self,
        bridge: &Bridge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (now, tz) = now(cx);
        let at = At { now, tz: &tz };
        let head = self.head(bridge, at, window, cx);
        let report = Store::global(cx).and_then(|s| s.read(cx).coverage(&bridge.id).cloned());
        let scale = window.scale_factor();
        let hover = self.coverage_hover.clone();
        hover.borrow_mut().on_page(&bridge.id);
        let coverage = report.and_then(|r| coverage(bridge, &r, at, scale, &hover, cx));
        let has_coverage = coverage.is_some();
        let token = self.token_row(bridge, window, cx);
        let note = token.is_some().then(|| self.token_note(bridge, cx));
        let connection = connection(bridge, at, token, cx).into_any_element();
        let actions = self.actions(bridge, cx);
        let remove = self.remove(bridge, cx);
        // Frame `bridge-settings-full`'s order: Settings and What it can do between Coverage
        // and Connection, each 40 below what is above it.
        let settings = FormView::has_settings(bridge).then(|| {
            let form = self.form_of(bridge, window, cx);
            let part = form.update(cx, |form, cx| form.settings_part(window, cx));
            let top = self.settings_top.clone();
            let marker = gpui::canvas(
                move |bounds, _, _| top.set(Some(bounds.top())),
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_0();
            v_flex()
                .child(section_title("Settings", !has_coverage))
                .child(div().relative().child(marker).child(part))
        });
        let has_settings = settings.is_some();
        let facts = words::facts(bridge);
        let can_do = (!facts.is_empty()).then(|| {
            v_flex()
                .child(group_label_at("What it can do", 40.))
                .child(capabilities(&facts, cx))
        });
        let json = self
            .forms
            .get(&bridge.id)
            .cloned()
            .and_then(|form| form.update(cx, |form, cx| form.json_part(window, cx)));
        let recent = self.recent_part(bridge, at, window, cx);
        let above = has_settings || can_do.is_some() || recent.is_some();
        column()
            .child(head)
            .child(actions)
            .children(can_do)
            .children(coverage)
            .children(settings)
            .children(recent)
            .children(json)
            .child(self.connection_title(
                bridge,
                if above {
                    40.
                } else if has_coverage {
                    24.
                } else {
                    0.
                },
                cx,
            ))
            .child(connection)
            .children(note)
            .child(remove)
    }

    /// The page's head: monogram, title, its line (or Test's result), and the switch.
    fn head(
        &mut self,
        bridge: &Bridge,
        at: At,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut line = words::head_line(bridge, at);
        let showing_note = self.note.as_ref().is_some_and(|(id, _)| *id == bridge.id);
        let wrap = showing_note || words::missing_secret(bridge);
        if let Some((id, note)) = &self.note
            && *id == bridge.id
        {
            line = Line {
                after: String::new(),
                ..note.clone()
            };
        }
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let colour = match line.glyph {
            Glyph::Good => muted,
            g => words_colour(g, cx),
        };
        let mark = glyph(line.glyph, "head-glyph".into(), 8., cx);
        let switch = self.switch(bridge, true, window, cx);
        h_flex()
            .mt(px(16.))
            .mb(px(12.))
            .gap(px(16.))
            .child(ui::bridge_badge(bridge, 44., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(22., 600, fg, bridge.name.clone())
                            .line_height(px(28.))
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .debug_selector(|| "head-line".into())
                            .mt(px(2.))
                            .gap(px(6.))
                            .min_w_0()
                            .children(mark)
                            .child(
                                // Let fixed instructions wrap. Truncate arbitrary bridge
                                // messages so that " · acts as @zzz" stays whole.
                                h_flex()
                                    .min_w_0()
                                    .child(
                                        text(13., 400, colour, line.words)
                                            .debug_selector(|| "head-words".into())
                                            .min_w_0()
                                            .when(!wrap, |s| s.truncate()),
                                    )
                                    .when(!line.until.is_empty(), |s| {
                                        s.child(
                                            text(13., 400, colour, line.until)
                                                .debug_selector(|| "head-until".into())
                                                .whitespace_nowrap()
                                                .flex_none(),
                                        )
                                    })
                                    .when(!line.after.is_empty(), |s| {
                                        s.child(
                                            text(13., 400, muted, line.after)
                                                .debug_selector(|| "head-after".into())
                                                .whitespace_nowrap()
                                                .flex_none(),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "head-switch".into())
                    .flex_none()
                    .child(switch),
            )
            .into_any_element()
    }

    /// Test, Scan now, Restart (a command bridge's), and what the state asks for (frame
    /// `bridge-overview`'s row; Show log comes with M3-forms).
    fn actions(&mut self, bridge: &Bridge, cx: &mut Context<Self>) -> AnyElement {
        // A bridge being removed offers its one action, Remove, below.
        if words::action(bridge) == Some(Action::FinishRemoving) {
            return div().into_any_element();
        }
        let mut buttons = Vec::new();
        // A URL bridge's Regenerate… is under its token row; a command bridge's token is out
        // of sight, and Regenerate… shows if it is gone or unreadable.
        if words::action(bridge) == Some(Action::Regenerate) && bridge.mode.is_managed() {
            buttons.push((
                "token-regenerate",
                self.button(bridge, "token-regenerate", "Regenerate…", cx)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm(Confirming::Regenerate, window, cx)
                    })),
            ));
        }
        buttons.push((
            "bridge-test",
            self.button(bridge, "bridge-test", "Test", cx)
                .on_click(cx.listener({
                    let id = bridge.id.clone();
                    move |this, _, _, cx| this.test(id.clone(), cx)
                }))
                .tooltip("Send a test request"),
        ));
        buttons.push((
            "bridge-scan",
            self.button(bridge, "bridge-scan", "Scan now", cx)
                .on_click(cx.listener({
                    let id = bridge.id.clone();
                    move |this, _, _, cx| {
                        let params = ScanNow {
                            id: id.clone(),
                            scopes: Vec::new(),
                        };
                        this.act(id.clone(), "bridge-scan", params, cx);
                    }
                })),
        ));
        if words::can_restart(bridge) {
            buttons.push((
                "bridge-restart",
                self.button(bridge, "bridge-restart", "Restart", cx)
                    .on_click(cx.listener({
                        let id = bridge.id.clone();
                        move |this, _, _, cx| {
                            this.restart_bridge(id.clone(), cx);
                        }
                    })),
            ));
        }
        // Show log, at the left: a managed bridge's process writes the log.
        let log = bridge.mode.is_managed().then(|| {
            let id = bridge.id.clone();
            div().debug_selector(|| "show-log".into()).child(
                ui::button(
                    "show-log",
                    "Show log",
                    ButtonKind::PlainForeground,
                    ButtonHeight::Regular,
                    store::acting("show-log", cx),
                    cx,
                )
                .tooltip(if cfg!(target_os = "macos") {
                    "⌘L"
                } else {
                    "Ctrl+L"
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_log(id.clone(), window, cx);
                })),
            )
        });
        let row = h_flex()
            .mb(px(20.))
            .flex_wrap()
            .gap(px(8.))
            .children(log)
            .child(div().flex_1())
            .children(
                buttons
                    .into_iter()
                    .map(|(id, button)| div().debug_selector(move || id.into()).child(button)),
            );
        let Some(reason) = self.restart.as_ref().and_then(|r| r.reason.as_ref()) else {
            return row.into_any_element();
        };
        let color = words_colour(Glyph::Failed, cx);
        v_flex()
            .gap(px(8.))
            .child(row)
            .child(
                h_flex()
                    .justify_end()
                    .items_start()
                    .gap(px(6.))
                    .debug_selector(|| "restart-failure".into())
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .child(icon("circle-x", 14, color)),
                    )
                    .child(
                        text(13., 400, color, reason.clone())
                            .min_w_0()
                            .line_height(px(18.))
                            .whitespace_normal(),
                    ),
            )
            .into_any_element()
    }

    /// A secondary button of the page's, by its id in [`store::ACTING`]: busy while its call is
    /// out.
    fn button(
        &self,
        bridge: &Bridge,
        id: &'static str,
        label: &'static str,
        cx: &App,
    ) -> gpui_component::button::Button {
        let state = if self.busy.contains(&(bridge.id.clone(), id)) {
            ButtonState::Busy
        } else {
            store::acting(id, cx)
        };
        ui::button(
            id,
            label,
            ButtonKind::Secondary,
            ButtonHeight::Regular,
            state,
            cx,
        )
    }

    /// Remove bridge…, 32 below the actions. A removal that didn't finish is finished at once:
    /// it was confirmed before.
    fn remove(&self, bridge: &Bridge, cx: &mut Context<Self>) -> AnyElement {
        let state = if self.busy.contains(&(bridge.id.clone(), "bridge-remove")) {
            ButtonState::Busy
        } else {
            store::acting("bridge-remove", cx)
        };
        let finish = words::action(bridge) == Some(Action::FinishRemoving);
        let id = bridge.id.clone();
        h_flex()
            .mt(px(32.))
            .ml(px(-12.))
            .child(
                div().debug_selector(|| "bridge-remove".into()).child(
                    ui::button(
                        "bridge-remove",
                        words::remove_label(bridge),
                        ButtonKind::PlainDanger,
                        ButtonHeight::Regular,
                        state,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if finish {
                            this.act(
                                id.clone(),
                                "bridge-remove",
                                RemoveBridge { id: id.clone() },
                                cx,
                            );
                        } else {
                            this.confirm(Confirming::Remove, window, cx);
                        }
                    })),
                ),
            )
            .into_any_element()
    }

    /// Asks to confirm removing the page's bridge, or regenerating its token (frame `dialogs`);
    /// confirmed, it acts.
    pub fn confirm(&mut self, what: Confirming, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Bridge(id) = self.page.clone() else {
            return;
        };
        let Some(bridge) = self.bridges.iter().find(|b| b.id == id) else {
            return;
        };
        let ((title, body), action, button) = match what {
            Confirming::Remove => (words::remove_confirm(bridge), "Remove", "bridge-remove"),
            Confirming::Regenerate => (
                words::regenerate_confirm(bridge),
                "Regenerate",
                "token-regenerate",
            ),
        };
        let this = cx.weak_entity();
        let confirm = Confirm {
            title,
            body,
            action,
            state: std::rc::Rc::new(move |cx| store::acting(button, cx)),
            on_confirm: std::rc::Rc::new(move |_, cx| {
                let id = id.clone();
                this.update(cx, |this, cx| match what {
                    Confirming::Remove => {
                        this.act(id.clone(), "bridge-remove", RemoveBridge { id }, cx)
                    }
                    Confirming::Regenerate => this.regenerate(id, cx),
                })
                .ok();
            }),
        };
        dialogs::confirm(confirm, window, cx);
    }

    /// Regenerates the bridge's token. A URL bridge's row that showed the old one shows the new
    /// one; one that didn't stays masked, with nothing fetched.
    fn regenerate(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        let command = self
            .bridges
            .iter()
            .any(|b| b.id == id && b.mode.is_managed());
        let params = RegenerateToken { id: id.clone() };
        self.call(
            id,
            "token-regenerate",
            params,
            cx,
            move |this, id, result, cx| match result {
                Err(e) => {
                    use armageddon_proto::local_api::RegenerationRecovery;
                    let advice = match &e {
                        CallError::Api(error) if command => error.regeneration_recovery(),
                        _ => None,
                    };
                    let words = match advice {
                        Some(RegenerationRecovery::ReenterSecrets) => "Re-enter missing secrets in Edit connection, then regenerate the token.",
                        Some(RegenerationRecovery::RestoreItem) => "Restore this bridge’s keyring item. Removing and adding the bridge again deletes its settings and state.",
                        _ => call_error(&e),
                    };
                    this.show_note(id, Line::failed(words), cx);
                }
                Ok(_) => {
                    let shown = this.token.as_ref().is_some_and(|(t, _)| *t == id);
                    this.token = None;
                    if shown {
                        this.reveal(id, cx);
                    }
                }
            },
        );
    }

    /// Reveal: asks for the token and shows it; pressed again, hides it, and the app forgets it.
    fn reveal(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        if self.token.as_ref().is_some_and(|(t, _)| *t == id) {
            self.token = None;
            cx.notify();
            return;
        }
        let params = RevealToken { id: id.clone() };
        self.call(
            id,
            "token-reveal",
            params,
            cx,
            |this, id, result, cx| match result {
                Err(e) => this.show_note(id, Line::failed(call_error(&e)), cx),
                Ok(answer) => {
                    let token = Token::from(answer);
                    if this.page == Page::Bridge(id.clone()) {
                        this.token = Some((id, token));
                    }
                }
            },
        );
    }

    /// Copy: the token to the clipboard, asked for if the row doesn't show it, and forgotten
    /// again then. Its button shows a check for [`COPIED_SHOWN`].
    fn copy(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        if let Some((_, token)) = self.token.as_ref().filter(|(t, _)| *t == id) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(token.expose().to_owned()));
            self.show_copied(id, cx);
            return;
        }
        let params = RevealToken { id: id.clone() };
        self.call(
            id,
            "token-copy",
            params,
            cx,
            |this, id, result, cx| match result {
                Err(e) => this.show_note(id, Line::failed(call_error(&e)), cx),
                Ok(answer) => {
                    let token = Token::from(answer);
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        token.expose().to_owned(),
                    ));
                    this.show_copied(id, cx);
                }
            },
        );
    }

    fn show_copied(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        self.copied = Some(id);
        self._copied_ends = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_SHOWN).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// A URL bridge's Access token row (decision D): masked or shown, Reveal and Copy. A
    /// command bridge's token is in its environment, and has none.
    fn token_row(
        &self,
        bridge: &Bridge,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(bridge.mode, Mode::Url { .. }) {
            return None;
        }
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let surface = States::current(cx).surface.0;
        let shown = self
            .token
            .as_ref()
            .filter(|(id, _)| *id == bridge.id)
            .map(|(_, t)| t.expose().to_owned());
        // The mock's `.tokv .v`: 0.08 em apart, which GPUI's text can't space, so the mask's
        // dots are laid out one by one at JetBrains Mono's 0.6 em advance plus that.
        const DOT: f32 = 12. * (0.6 + 0.08);
        let value = match &shown {
            Some(token) => text(12., 400, fg, token.clone())
                .mono()
                .min_w_0()
                .truncate(),
            // Each at its own place, so the rounding to whole pixels doesn't add up.
            None => h_flex()
                .flex_none()
                .relative()
                .w(px(16. * DOT))
                .h(px(16.))
                .children((0..16).map(|i| {
                    div()
                        .absolute()
                        .top_0()
                        .left(px(i as f32 * DOT))
                        .child(text(12., 400, muted, "•").mono())
                })),
        }
        .debug_selector(|| "token-value".into())
        .mr(px(4.));
        let copied = self.copied.as_ref() == Some(&bridge.id);
        let buttons = [
            (
                "token-reveal",
                if shown.is_some() { "eye-off" } else { "eye" },
                if shown.is_some() { "Hide" } else { "Reveal" },
            ),
            ("token-copy", if copied { "check" } else { "copy" }, "Copy"),
        ];
        let mut row = h_flex().min_w_0().gap(px(4.)).mr(px(-4.)).child(value);
        for (ix, (button, icon, tip)) in buttons.into_iter().enumerate() {
            let ready = store::acting(button, cx) == ButtonState::Ready
                && !self.busy.contains(&(bridge.id.clone(), button));
            let body = if ready {
                let id = bridge.id.clone();
                ui::icon_button_sized(
                    button,
                    icon,
                    ui::IconSize::Small,
                    &self.token_focus[ix],
                    surface,
                    window,
                    cx,
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if ix == 0 {
                        this.reveal(id.clone(), cx);
                    } else {
                        this.copy(id.clone(), cx);
                    }
                }))
                .into_any_element()
            } else {
                ui::icon_button_disabled_sized(icon, ui::IconSize::Small, cx).into_any_element()
            };
            row = row.child(div().debug_selector(move || button.into()).child(body));
        }
        Some(row.into_any_element())
    }

    /// Under a URL bridge's Connection: where the token goes, and Regenerate….
    fn token_note(&self, bridge: &Bridge, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let state = if self.busy.contains(&(bridge.id.clone(), "token-regenerate")) {
            ButtonState::Busy
        } else {
            store::acting("token-regenerate", cx)
        };
        h_flex()
            .mt(px(8.))
            .mx(px(16.))
            .child(text(
                12.,
                400,
                muted,
                "Paste it into the bridge's settings.\u{a0}",
            ))
            .child(
                div()
                    .debug_selector(|| "token-regenerate-link".into())
                    .child(
                        ui::button(
                            "token-regenerate",
                            "Regenerate…",
                            ButtonKind::Link,
                            ButtonHeight::Small,
                            state,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm(Confirming::Regenerate, window, cx)
                        })),
                    ),
            )
            .into_any_element()
    }

    fn restart_bridge(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        if self.busy.contains(&(id.clone(), "bridge-restart")) || Store::global(cx).is_none() {
            return;
        }
        // Start listening at the press. The daemon may push the new process before it replies.
        let pressed = Clock::current(cx);
        self.restart = Some(Restart {
            id: id.clone(),
            pressed,
            reason: None,
        });
        self.call(
            id.clone(),
            "bridge-restart",
            RestartBridge { id },
            cx,
            move |this, id, result, cx| {
                // Success never reinstates a watch lost on navigation or a successful run.
                if let Err(e) = result
                    && this
                        .restart
                        .as_ref()
                        .is_some_and(|r| r.id == id && r.pressed == pressed)
                {
                    this.restart = None;
                    this.show_note(id, Line::failed(call_error(&e)), cx);
                }
            },
        );
    }

    pub(super) fn follow_restart(&mut self, cx: &App) {
        let Some(restart) = &mut self.restart else {
            return;
        };
        let Some(bridge) = self.bridges.iter().find(|b| b.id == restart.id) else {
            self.restart = None;
            return;
        };
        let fresh = |at: armageddon_proto::Timestamp| at.as_jiff() >= restart.pressed;
        match &bridge.status {
            // Starting.since can predate this process if the old one was starting too.
            BridgeStatus::Starting {
                hello_refused: Some(r),
                ..
            } if fresh(r.at) => {}
            BridgeStatus::Exited { started_at, .. } if fresh(*started_at) => {}
            BridgeStatus::Ok { .. }
            | BridgeStatus::Degraded { .. }
            | BridgeStatus::NeedsSettings { .. }
            | BridgeStatus::Error { .. }
                if fresh(
                    bridge
                        .process_started_at
                        .unwrap_or_else(|| bridge.status.since()),
                ) =>
            {
                self.restart = None;
                return;
            }
            BridgeStatus::Stopped { .. } | BridgeStatus::Removing { .. } => {
                self.restart = None;
                return;
            }
            _ => return,
        }
        let (now, tz) = now(cx);
        restart.reason = Some(words::head_line(bridge, At { now, tz: &tz }).words);
    }

    /// Calls `params` for the bridge's button `button`, which is busy until the answer. A
    /// failure shows on the head line for [`NOTE_SHOWN`].
    fn act<C: Call + 'static>(
        &mut self,
        id: BridgeId,
        button: &'static str,
        params: C,
        cx: &mut Context<Self>,
    ) {
        self.call(id, button, params, cx, |this, id, result, cx| {
            if let Err(e) = result {
                this.show_note(id, Line::failed(call_error(&e)), cx);
            }
        });
    }

    fn call<C: Call + 'static>(
        &mut self,
        id: BridgeId,
        button: &'static str,
        params: C,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, BridgeId, Result<C::Result, CallError>, &mut Context<Self>)
        + 'static,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if !self.busy.insert((id.clone(), button)) {
            return;
        }
        let answer = store.update(cx, |store, _| store.call(&params));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.busy.remove(&(id.clone(), button));
                done(this, id, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_enabled(&mut self, id: BridgeId, enabled: bool, cx: &mut Context<Self>) {
        if self.busy.contains(&(id.clone(), "bridge-enabled")) {
            return;
        }
        self.enabling.insert(id.clone(), enabled);
        let params = SetBridgeEnabled {
            id: id.clone(),
            enabled,
        };
        self.call(id, "bridge-enabled", params, cx, |this, id, result, cx| {
            this.enabling.remove(&id);
            if let Err(e) = result {
                this.show_note(id, Line::failed(call_error(&e)), cx);
            }
        });
    }

    fn enable_native(&mut self, builtin: BuiltinBridge, cx: &mut Context<Self>) {
        if let Some((_, existing)) = primary_native_bridge(&self.bridges, builtin) {
            let id = existing.id.clone();
            self.set_enabled(id, true, cx);
            return;
        }
        let Some(store) = Store::global(cx) else {
            self.show_native_note(builtin, Line::failed("Armageddon isn't running"), cx);
            return;
        };
        if !self.busy_native.insert(builtin) {
            return;
        }
        self.enabling_native.insert(builtin);
        if self
            .native_note
            .as_ref()
            .is_some_and(|(kind, _)| *kind == builtin)
        {
            self.native_note = None;
        }
        let id_taken = self
            .bridges
            .iter()
            .any(|b| b.id.as_str() == builtin.as_str());
        let params = RegisterBridge {
            id: (!id_taken)
                .then(|| BridgeId::try_from(builtin.as_str()).ok())
                .flatten(),
            name: builtin.label().to_owned(),
            mode: NewMode::Builtin { builtin },
            enabled: true,
        };
        let answer = store.update(cx, |store, _| store.call(&params));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.busy_native.remove(&builtin);
                match result {
                    Ok(registered) => {
                        if this.page == Page::NativeBridge(builtin)
                            && this.bridges.iter().any(|b| b.id == registered.id)
                        {
                            this.page = Page::Bridge(registered.id);
                            this.want_coverage(cx);
                            this.sync_recent(false, cx);
                        }
                    }
                    Err(e) => {
                        this.enabling_native.remove(&builtin);
                        this.show_native_note(builtin, Line::failed(call_error(&e)), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_native_note(&mut self, builtin: BuiltinBridge, line: Line, cx: &mut Context<Self>) {
        self.native_note = Some((builtin, line));
        self._native_note_ends = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_SHOWN).await;
            this.update(cx, |this, cx| {
                if this
                    .native_note
                    .as_ref()
                    .is_some_and(|(kind, _)| *kind == builtin)
                {
                    this.native_note = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn test(&mut self, id: BridgeId, cx: &mut Context<Self>) {
        let params = TestBridge { id: id.clone() };
        self.call(id, "bridge-test", params, cx, |this, id, result, cx| {
            this.show_note(id, words::tested(&result), cx);
        });
    }

    /// Shows `line` on the bridge's head line for [`NOTE_SHOWN`], in place of its state's.
    fn show_note(&mut self, id: BridgeId, line: Line, cx: &mut Context<Self>) {
        self.note = Some((id, line));
        self._note_ends = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_SHOWN).await;
            this.update(cx, |this, cx| {
                this.note = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

/// A part's title on a bridge's page (the mock's `.sec-title`): 15/22 semibold, 16 above what
/// it names, 40 below what is above it (8 after the head, whose 32 the margins collapse into).
fn section_title(title: &'static str, after_head: bool) -> impl IntoElement {
    div()
        .mt(px(if after_head { 8. } else { 40. }))
        .mb(px(16.))
        .text_size(px(15.))
        .line_height(px(22.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(title)
}

/// A group's label `above` below what is above it, 8 above its group.
pub(super) fn group_label_at(label: &'static str, above: f32) -> impl IntoElement {
    div()
        .mt(px(above))
        .text_size(px(15.))
        .line_height(px(20.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .mb(px(8.))
        .child(label)
}

/// What it can do (the mock's `.caps`): Reports, Can do and Answers, each a muted 120 px label
/// and its words.
fn capabilities(facts: &[(&'static str, String)], cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    group(cx)
        .debug_selector(|| "bridge-capabilities".into())
        .children(facts.iter().enumerate().map(|(ix, (label, words))| {
            group_row(ix == 0, cx)
                .items_start()
                .child(text(13., 400, muted, *label).w(px(120.)).flex_none())
                .child(text(13., 400, fg, words.clone()).flex_1().min_w_0())
        }))
}

/// A group's label: 13/20 semibold, 8 below, and 24 above unless it follows the head (whose 32
/// the mock's margins collapse into), as the mock's `.group-label`.
fn group_label(label: &'static str, after_head: bool) -> impl IntoElement {
    div()
        .when(!after_head, |s| s.mt(px(24.)))
        .text_size(px(13.))
        .line_height(px(20.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .mb(px(8.))
        .child(label)
}

/// Coverage (frames `bridge-overview`, `bridge-coverage`): a row per scope, in the order its
/// hello gave them, each with its bar over the report's range; the axis; and the legend when
/// a bar shows more than complete. `None` when the report has none of the bridge's scopes.
fn coverage(
    bridge: &Bridge,
    report: &CoverageReport,
    at: At,
    scale: f32,
    hover: &Hover,
    cx: &App,
) -> Option<AnyElement> {
    let mut scopes: Vec<&ScopeCoverage> = report
        .scopes
        .iter()
        .filter(|s| s.bridge == bridge.id)
        .collect();
    if scopes.is_empty() {
        return None;
    }
    let declared = bridge
        .hello
        .as_ref()
        .map(|h| h.scopes.as_slice())
        .unwrap_or(&[]);
    let place = |s: &ScopeCoverage| {
        declared
            .iter()
            .position(|d| d.id == s.scope)
            .unwrap_or(usize::MAX)
    };
    scopes.sort_by_key(|s| place(s));
    let (from, to) = (report.from.as_jiff(), report.to.as_jiff());
    let registered = bridge.registered_at.as_jiff();
    let mut kinds_seen = Vec::new();
    let mut rows: Vec<AnyElement> = Vec::new();
    for (ix, scope) in scopes.iter().enumerate() {
        let reports: Vec<_> = scope
            .timeline
            .iter()
            .map(|seg| {
                let status = match seg.status {
                    ScanStatus::Complete => Status::Complete,
                    ScanStatus::Partial => Status::Partial,
                    ScanStatus::Failed => Status::Failed,
                };
                (seg.from.as_jiff(), seg.to.as_jiff(), status)
            })
            .collect();
        // Whether a gap at the end may be the scan under way (`timeline::track`): a scope with
        // an interval that isn't archived scans, and the daemon says whether it is fresh.
        let scan = match (scope.interval_seconds, &scope.health) {
            (_, ScopeHealth::Archived) | (None, _) => None,
            (Some(interval), health) => Some((interval, matches!(health, ScopeHealth::Fresh))),
        };
        let pieces = timeline::track(from, to, registered, scan, &reports);
        for p in &pieces {
            if !kinds_seen.contains(&p.kind) {
                kinds_seen.push(p.kind);
            }
        }
        let declared = declared.iter().find(|d| d.id == scope.scope);
        let bar = bar(ix, &pieces, at, scale, hover, cx);
        rows.push(scope_row(ix, scope, declared, at, bar, cx));
    }
    rows.push(axis(from, to, at, cx));
    let legend = kinds_seen
        .iter()
        .any(|k| matches!(k, Kind::Partial | Kind::Failed | Kind::NoData))
        .then(|| legend(&kinds_seen, scale, cx));
    Some(
        v_flex()
            .child(group_label("Coverage", true))
            .child(group(cx).children(rows))
            .children(legend)
            .into_any_element(),
    )
}

/// A scope's row: its label, kind and interval, its state; its `bar`; its facts.
fn scope_row(
    ix: usize,
    scope: &ScopeCoverage,
    declared: Option<&armageddon_proto::hello::Scope>,
    at: At,
    bar: AnyElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, subtle) = (
        theme.foreground,
        theme.muted_foreground,
        states.foreground_subtle.0,
    );
    let label = declared
        .map(|d| d.label.clone())
        .unwrap_or_else(|| scope.scope.as_str().to_owned());
    // An archived scope is no longer declared: not scanned, nor filled by events, so its head
    // is its label and "Archived" (QA 2d4363a/02).
    let kind = match (declared, &scope.health) {
        (_, ScopeHealth::Archived) => None,
        (Some(d), _) => Some(format!(
            "{} · {}",
            words::scope_kind(&d.kind),
            words::interval(scope.interval_seconds)
        )),
        (None, _) => Some(words::interval(scope.interval_seconds)),
    };
    let state = words::scope_state(&scope.health);
    let state_colour = match state.glyph {
        Glyph::Good => states.good.foreground.0,
        g => words_colour(g, cx),
    };
    let mark = glyph(state.glyph, format!("scope-glyph-{ix}").into(), 8., cx);
    let facts = words::scope_facts(scope, at);
    let mut facts_line = h_flex().mt(px(6.)).whitespace_nowrap().tabular();
    for (i, (fact, stands_out)) in facts.into_iter().enumerate() {
        if i > 0 {
            facts_line = facts_line.child(text(12., 400, subtle, " · "));
        }
        facts_line = facts_line.child(if stands_out {
            text(12., 500, muted, fact)
        } else {
            text(12., 400, subtle, fact)
        });
    }
    let border = theme.border;
    v_flex()
        .relative()
        .px(px(16.))
        .pt(px(10.))
        .pb(px(12.))
        .when(ix > 0, |s| {
            s.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(16.))
                    .right_0()
                    .h(px(1.))
                    .bg(border),
            )
        })
        .child(
            h_flex()
                .mb(px(8.))
                .gap(px(8.))
                .min_w_0()
                // The label is the bridge's, of any length: it ends with an ellipsis, and the kind
                // (the app's few words) and the state stay whole.
                .child(
                    text(13., 500, fg, label)
                        .debug_selector(move || format!("scope-label-{ix}"))
                        .min_w_0()
                        .truncate(),
                )
                .children(kind.map(|kind| {
                    text(12., 400, subtle, kind)
                        .debug_selector(move || format!("scope-kind-{ix}"))
                        .whitespace_nowrap()
                        .flex_none()
                }))
                .child(
                    h_flex()
                        .debug_selector(move || format!("scope-state-{ix}"))
                        .ml_auto()
                        .flex_none()
                        .gap(px(6.))
                        .children(mark)
                        .child(text(12., 400, state_colour, state.words)),
                ),
        )
        .child(bar)
        .child(facts_line)
        .into_any_element()
}

/// The good fill: the dark theme's is darker than its state colour, as the mock's `.tl`.
fn complete_colour(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        gpui::rgb(0x2a9d4a).into()
    } else {
        States::current(cx).good.solid.0
    }
}

/// A scope's bar, 10 high: each stretch in its own fill, its ends rounded 4, and what isn't
/// complete saying what it is under the pointer.
/// The violet hatch over what lies under it, as the mock's `.p`: its translucent fill, a 1.5 px
/// stripe every `every` px at 135°, and its inset outline, each layer rounded by `round`.
/// GPUI draws the stripe in device pixels, 0.707 of its width, every 0.707 of width and gap.
fn hatched(
    base: gpui::Div,
    every: f32,
    scale: f32,
    round: impl Fn(gpui::Div) -> gpui::Div,
    cx: &App,
) -> gpui::Div {
    let states = States::current(cx);
    let width = 1.5 / std::f32::consts::FRAC_1_SQRT_2 * scale;
    let gap = every / std::f32::consts::FRAC_1_SQRT_2 * scale - width;
    let layer = || round(div().absolute().inset_0());
    base.child(layer().bg(states.degraded.background.0))
        .child(layer().bg(gpui::pattern_slash(states.degraded.solid.0, width, gap)))
        .child(layer().border_1().border_color(states.degraded.border.0))
}

/// The coverage stretch under the pointer, by row and piece, and where each bar was last drawn:
/// whether the bubble has room above its bar is judged from there.
#[derive(Default)]
pub(super) struct Hovered {
    bridge: Option<BridgeId>,
    pub(super) on: Option<(usize, usize)>,
    bars: std::collections::BTreeMap<usize, gpui::Bounds<gpui::Pixels>>,
}

pub(super) type Hover = std::rc::Rc<std::cell::RefCell<Hovered>>;

impl Hovered {
    /// A hover belongs to the page it was on: another bridge's page starts with none.
    fn on_page(&mut self, bridge: &BridgeId) {
        if self.bridge.as_ref() != Some(bridge) {
            *self = Hovered {
                bridge: Some(bridge.clone()),
                ..Hovered::default()
            };
        }
    }
}

/// The bar's height, and the coverage bubble's height and gap to the bar, as the mock's
/// `.tl .tipx`.
const BAR_HEIGHT: f32 = 10.;
const TIP_HEIGHT: f32 = 28.;
const TIP_GAP: f32 = 10.;
/// The caret: the mock's 8 px square turned 45°, the half outside the bubble showing.
const CARET_WIDTH: f32 = 12.;
const CARET_DEPTH: f32 = 6.;

/// Whether a bar's bubble goes below it: only where above would leave the window's top.
fn tip_below(bar: Option<gpui::Bounds<gpui::Pixels>>) -> bool {
    bar.is_some_and(|bar| bar.top() - px(TIP_GAP + TIP_HEIGHT) < px(0.))
}

/// A stretch's words in the mock's `.tip`, centred on the stretch at `mid` (0–1 along the bar),
/// with its caret pointing at the stretch. Placed by the layout of the frame it is drawn in.
fn tip(words: SharedString, mid: f32, below: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let background = theme.popover;
    let (corner, caret_corner, gap) = if below {
        (gpui::Anchor::TopCenter, gpui::Anchor::BottomCenter, TIP_GAP)
    } else {
        (
            gpui::Anchor::BottomCenter,
            gpui::Anchor::TopCenter,
            -TIP_GAP,
        )
    };
    let bubble = h_flex()
        .debug_selector(|| "coverage-tip".into())
        .h(px(TIP_HEIGHT))
        .px(px(10.))
        .rounded(px(8.))
        .bg(background)
        .shadow(dialogs::popover_shadow(theme.mode.is_dark()))
        .child(text(12., 400, theme.popover_foreground, words).whitespace_nowrap());
    let caret = gpui::canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let (base, point) = if below {
                (bounds.bottom(), bounds.top())
            } else {
                (bounds.top(), bounds.bottom())
            };
            let mut path = gpui::PathBuilder::fill();
            path.move_to(gpui::point(bounds.left(), base));
            path.line_to(gpui::point(bounds.right(), base));
            path.line_to(gpui::point(bounds.center().x, point));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, background);
            }
        },
    )
    .size_full();
    let caret = div()
        .debug_selector(|| "coverage-tip-caret".into())
        .w(px(CARET_WIDTH))
        .h(px(CARET_DEPTH + 1.))
        .child(caret);
    // The caret overlaps the bubble's edge by a pixel, over its hairline, as the mock's does.
    let caret_gap = if below { gap + 1. } else { gap - 1. };
    // A point at the stretch's middle, on the bar's edge the bubble is on.
    div()
        .absolute()
        .left(gpui::relative(mid))
        .top(px(if below { BAR_HEIGHT } else { 0. }))
        .w(px(0.))
        .h(px(0.))
        .child(
            gpui::deferred(
                gpui::anchored()
                    .anchor(corner)
                    .offset(gpui::point(px(0.), px(gap)))
                    .snap_to_window_with_margin(px(8.))
                    .child(bubble),
            )
            .with_priority(2),
        )
        .child(
            gpui::deferred(
                gpui::anchored()
                    .anchor(caret_corner)
                    .offset(gpui::point(px(0.), px(caret_gap)))
                    .child(caret),
            )
            .with_priority(3),
        )
        .into_any_element()
}

fn bar(
    row: usize,
    pieces: &[timeline::Piece],
    at: At,
    scale: f32,
    hover: &Hover,
    cx: &App,
) -> AnyElement {
    let states = States::current(cx);
    let surface = states.surface.0;
    let subtle = states.foreground_subtle.0;
    let last = pieces.len().saturating_sub(1);
    let stretches = pieces.iter().enumerate().map(|(i, piece)| {
        let round = move |s: gpui::Div| {
            s.when(i == 0, |s| s.rounded_l(px(4.)))
                .when(i == last, |s| s.rounded_r(px(4.)))
        };
        // The last stretch is placed from the track's end: a box is never narrower than its
        // border, so a No data end shorter than its two dashes grows back over the bar, not past
        // its end (QA 2d4363a/01).
        let placed = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(gpui::relative(piece.x1 - piece.x0));
        let placed = if i == last {
            placed.right(gpui::relative(1. - piece.x1))
        } else {
            placed.left(gpui::relative(piece.x0))
        };
        let base = round(placed);
        let drawn = match piece.kind {
            Kind::Before => base,
            Kind::Complete => base.bg(complete_colour(cx)),
            Kind::Failed => base.bg(states.failed.solid.0),
            // Over the green, as the mock's bar is green beneath.
            Kind::Partial => hatched(base.bg(complete_colour(cx)), 5., scale, round, cx),
            Kind::NoData => base
                .top(px(-1.))
                .bottom(px(-1.))
                .rounded(px(3.))
                // At the end, the track's round end, as the mock's `.end`.
                .when(i == last, |s| s.rounded_r(px(4.)))
                .bg(surface)
                .border(px(1.5))
                .border_dashed()
                .border_color(subtle),
        };
        // A bar's last stretch, and one ending in No data, for the tests.
        let drawn = match (i == last, piece.kind) {
            (true, Kind::NoData) => drawn.debug_selector(move || format!("scope-end-{row}")),
            (true, _) => drawn.debug_selector(move || format!("scope-last-{row}")),
            _ => drawn,
        };
        // The stretch's words show in a bubble of the page's own, above the bar: gpui's tooltip
        // can only open below the pointer.
        match words::piece_tip(piece, at) {
            Some(_) => {
                let hover = hover.clone();
                drawn
                    .id(("piece", row * 1000 + i))
                    .on_hover(move |on, window, _| {
                        let mut h = hover.borrow_mut();
                        if *on {
                            h.on = Some((row, i));
                        } else if h.on == Some((row, i)) {
                            h.on = None;
                        }
                        window.refresh();
                    })
                    .into_any_element()
            }
            None => drawn.into_any_element(),
        }
    });
    let bubble = hover
        .borrow()
        .on
        .filter(|(r, _)| *r == row)
        .and_then(|(_, i)| {
            let piece = pieces.get(i)?;
            let words = words::piece_tip(piece, at)?;
            let below = tip_below(hover.borrow().bars.get(&row).copied());
            Some(tip(words.into(), (piece.x0 + piece.x1) / 2., below, cx))
        });
    // Where the bar is, for the next bubble's side; a bar that moved under its bubble asks for
    // another frame.
    let marker = {
        let hover = hover.clone();
        gpui::canvas(
            move |bounds, window, _| {
                let mut h = hover.borrow_mut();
                if h.bars.insert(row, bounds) != Some(bounds) && h.on.is_some_and(|(r, _)| r == row)
                {
                    window.request_animation_frame();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    };
    div()
        .debug_selector(move || format!("scope-bar-{row}"))
        .relative()
        .h(px(BAR_HEIGHT))
        .children(stretches)
        .child(marker)
        .children(bubble)
        .into_any_element()
}

/// Local hours share the bar's actual bounds. Measure the same text elements
/// we paint so neither the width of the figures nor that of "Now" is assumed.
fn axis(from: jiff::Timestamp, to: jiff::Timestamp, at: At, cx: &App) -> AnyElement {
    use gpui::{AvailableSpace::MaxContent, canvas, point, size};

    let subtle = States::current(cx).foreground_subtle.0;
    let tz = at.tz.clone();
    let labels = canvas(
        move |bounds, window, cx| {
            let space = size(MaxContent, MaxContent);
            let mut now = text(12., 400, subtle, "Now")
                .debug_selector(|| "coverage-now".into())
                .into_any_element();
            let end = bounds.right() - now.layout_as_root(space, window, cx).width;
            now.prepaint_at(point(end, bounds.top()), window, cx);

            let mut labels = vec![now];
            let mut start = bounds.left();
            let gap = px(4.);
            let ticks = timeline::marks(from, to, &tz, bounds.size.width.into());
            for (i, mark) in ticks.into_iter().enumerate() {
                let mut label = text(12., 400, subtle, mark.words)
                    .tabular()
                    .debug_selector(move || format!("coverage-tick-{i}"))
                    .into_any_element();
                let width = label.layout_as_root(space, window, cx).width;
                let left = bounds.left() + px(mark.x) - width / 2.;
                if left < start || left + width + gap > end {
                    continue;
                }
                label.prepaint_at(point(left, bounds.top()), window, cx);
                labels.push(label);
                start = left + width + gap;
            }
            labels
        },
        |_, labels, window, cx| {
            for mut label in labels {
                label.paint(window, cx);
            }
        },
    );
    div()
        .px(px(16.))
        .pb(px(10.))
        .child(
            div()
                .debug_selector(|| "coverage-axis".into())
                .h(px(16.))
                .child(labels.size_full()),
        )
        .into_any_element()
}

/// The legend: complete, then each other fill a bar shows, as the mock's `.legend`.
fn legend(kinds: &[Kind], scale: f32, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let muted = cx.theme().muted_foreground;
    let swatch = |kind: Kind| {
        let base = div().w(px(16.)).h(px(8.)).rounded(px(2.)).flex_none();
        match kind {
            Kind::Complete => base.bg(complete_colour(cx)),
            Kind::Partial => hatched(base.relative(), 4., scale, |s| s.rounded(px(2.)), cx),
            Kind::Failed => base.bg(states.failed.solid.0),
            Kind::NoData | Kind::Before => base
                .border(px(1.5))
                .border_dashed()
                .border_color(states.foreground_subtle.0),
        }
    };
    let entries = [
        (Kind::Complete, "Complete"),
        (Kind::Partial, "Partial"),
        (Kind::Failed, "Failed"),
        (Kind::NoData, "No data"),
    ]
    .into_iter()
    .filter(|(k, _)| *k == Kind::Complete || kinds.contains(k))
    .map(|(k, words)| {
        h_flex()
            .gap(px(6.))
            .child(swatch(k))
            .child(text(12., 400, muted, words))
    });
    h_flex()
        .debug_selector(|| "coverage-legend".into())
        .mt(px(10.))
        .mx(px(16.))
        .gap(px(16.))
        .children(entries)
        .into_any_element()
}

/// Connection: how the bridge runs, its version, when it was last heard from or started, and a
/// URL bridge's token row.
fn connection(bridge: &Bridge, at: At, token: Option<AnyElement>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    match &bridge.mode {
        Mode::Builtin { builtin } => {
            rows.push(("Mode", "Native".into(), false));
            rows.push(("Bridge", builtin.label().into(), false));
        }
        Mode::Command(command) => {
            rows.push(("Mode", "Command".into(), false));
            rows.push((
                "Program",
                words::command_line(&command.program, &command.args),
                true,
            ));
        }
        Mode::Url { base_url } => {
            rows.push(("Mode", "URL".into(), false));
            rows.push(("Address", base_url.to_string(), true));
        }
    }
    if let Some(hello) = &bridge.hello {
        rows.push(("Version", hello.version.clone(), false));
    }
    match &bridge.mode {
        Mode::Command(_) | Mode::Builtin { .. } => {
            if let Some(started) = bridge.process_started_at
                && running(&bridge.status)
            {
                let since = when(started.as_jiff(), at.now, at.tz);
                rows.push(("Running", format!("Since {since}"), false));
            }
        }
        Mode::Url { .. } => {
            if let Some(seen) = bridge.last_seen_at {
                rows.push((
                    "Last heard from",
                    when(seen.as_jiff(), at.now, at.tz),
                    false,
                ));
            }
        }
    }
    let token = token.map(|token| {
        group_row(false, cx)
            .child(text(13., 400, fg, "Access token").flex_none())
            .child(h_flex().flex_1().min_w_0().justify_end().child(token))
    });
    group(cx)
        .children(
            rows.into_iter()
                .enumerate()
                .map(|(ix, (label, value, mono))| {
                    // The label keeps its width on one line; the value takes the rest, cut
                    // with "…" (QA c8e71eb/03: a long program left the label none).
                    // A mono value (Program, Address) cut is readable whole on hover.
                    let whole = value.clone();
                    let value = text(if mono { 12. } else { 13. }, 400, muted, value)
                        .flex_1()
                        .min_w_0()
                        .text_right()
                        .truncate()
                        .when(mono, |s| s.mono())
                        .id(("connection-value", ix))
                        .when(mono, |s| {
                            s.tooltip(ui::whole_text_tip(format!("connection-tip-{ix}"), whole))
                        });
                    group_row(ix == 0, cx)
                        .child(
                            text(13., 400, fg, label)
                                .flex_none()
                                .whitespace_nowrap()
                                .debug_selector(move || format!("connection-label-{ix}")),
                        )
                        .child(value.debug_selector(move || format!("connection-value-{ix}")))
                }),
        )
        .children(token)
}

/// Whether the process is running now: a state it is in while it runs.
fn running(status: &BridgeStatus) -> bool {
    matches!(
        status,
        BridgeStatus::Starting { .. }
            | BridgeStatus::Ok { .. }
            | BridgeStatus::Degraded { .. }
            | BridgeStatus::NeedsSettings { .. }
            | BridgeStatus::Error { .. }
            | BridgeStatus::Unreachable { .. }
    )
}

impl Line {
    fn failed(words: &str) -> Self {
        Self {
            glyph: Glyph::Failed,
            words: words.into(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::settings_window::tests::{id, states};

    #[gpui::test]
    async fn a_restart_follows_its_process_on_either_side_of_the_reply(cx: &mut TestAppContext) {
        use crate::settings_window::tests::{click, live, rooted_live, until};
        use serde_json::{Value, json};
        let dir = tempfile::tempdir().unwrap();
        let daemon = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        daemon.silence("bridges.restart");
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted_live("slack", cx).await;
        let slack = view.read_with(cx, |v, _| {
            v.bridges
                .iter()
                .find(|b| b.id == id("slack"))
                .unwrap()
                .clone()
        });
        let send = |line: Value| daemon.send(format!("{line}\n").as_bytes()).unwrap();
        let answer = |n, ok| {
            assert!(daemon.wait_for("bridges.restart", n));
            let requests = daemon.received();
            let request = requests
                .iter()
                .filter(|r| r.method == "bridges.restart")
                .nth(n - 1)
                .unwrap();
            if ok {
                send(json!({"id":request.id,"result":{}}));
            } else {
                send(
                    json!({"id":request.id, "error":{"code":"unavailable","message":"not running"}}),
                );
            }
        };
        let push = |seq, status: Value, start: &str| {
            let mut bridge = serde_json::to_value(&slack).unwrap();
            bridge["status"] = status;
            bridge["process_started_at"] = json!(start);
            send(json!({"topic":"bridges","seq":seq,"data":{"change":"changed","bridge":bridge}}));
        };
        let idle = |v: &SettingsWindow| !v.busy.contains(&(id("slack"), "bridge-restart"));
        let reason = |v: &SettingsWindow| v.restart.as_ref().and_then(|r| r.reason.clone());
        let old = "2026-12-15T11:23:00Z";
        let new = "2026-12-15T11:24:01Z";
        let exited = |start| {
            json!({"state":"exited","since":"2026-12-15T11:24:02Z",
            "started_at":start,"exit":{"kind":"code","code":78},"said_hello":false})
        };
        click(cx, "bridge-restart");
        cx.update(|_, cx| cx.set_global(Clock::Fixed("2026-12-15T11:24:03Z".parse().unwrap())));
        answer(1, true);
        until(&view, cx, idle).await;
        push(413, exited(old), old);
        until(&view, cx, |v| {
            v.bridges
                .iter()
                .any(|b| b.id == slack.id && matches!(b.status, BridgeStatus::Exited { .. }))
        })
        .await;
        assert_eq!(view.read_with(cx, |v, _| reason(v)), None);
        push(414, exited(new), new);
        until(&view, cx, |v| {
            v.bridges
                .iter()
                .any(|b| b.id == slack.id && b.process_started_at == Some(new.parse().unwrap()))
        })
        .await;
        assert_eq!(
            view.read_with(cx, |v, _| reason(v)).as_deref(),
            Some("The program says it isn't set up right")
        );
        assert!(cx.debug_bounds("restart-failure").is_some());
        push(415, json!({"state":"starting","since":new}), new);
        until(&view, cx, |v| {
            v.bridges
                .iter()
                .any(|b| b.id == slack.id && matches!(b.status, BridgeStatus::Starting { .. }))
        })
        .await;
        assert!(cx.debug_bounds("restart-failure").is_some());
        push(416, json!({"state":"ok","since":new}), new);
        until(&view, cx, |v| {
            v.bridges
                .iter()
                .any(|b| b.id == slack.id && matches!(b.status, BridgeStatus::Ok { .. }))
        })
        .await;
        assert!(view.read_with(cx, |v, _| v.restart.is_none()));
        assert!(cx.debug_bounds("restart-failure").is_none());

        let new = "2026-12-15T11:24:04Z";
        // A fresh refusal while the reply is in flight. Starting.since can still be old.
        click(cx, "bridge-restart");
        assert!(daemon.wait_for("bridges.restart", 2));
        push(
            417,
            json!({"state":"starting","since":old,"hello_refused":{"at":new,
            "problems":[{"path":"","message":"bad hello"}]}}),
            new,
        );
        until(&view, cx, |v| {
            v.bridges
                .iter()
                .any(|b| b.id == slack.id && matches!(b.status, BridgeStatus::Starting { .. }))
        })
        .await;
        answer(2, true);
        until(&view, cx, idle).await;
        assert_eq!(
            view.read_with(cx, |v, _| reason(v)).as_deref(),
            Some("Its hello was refused: bad hello")
        );
        click(cx, "bridge-restart");
        assert!(daemon.wait_for("bridges.restart", 3));
        assert_eq!(view.read_with(cx, |v, _| reason(v)), None);
        view.update_in(cx, |v, window, cx| {
            v.show(Page::Bridges, window, cx);
            v.show(Page::Bridge(id("slack")), window, cx);
        });
        answer(3, false);
        until(&view, cx, idle).await;
        assert!(view.read_with(cx, |v, _| v.restart.is_none() && v.note.is_none()));

        // A refusal on the current page still gets the usual note and ends the watch.
        click(cx, "bridge-restart");
        answer(4, false);
        until(&view, cx, idle).await;
        assert!(view.read_with(cx, |v, _| v.restart.is_none() && v.note.is_some()));
    }

    /// QA 660ae8e/notes: the fixture has GitLab's two projects, so its page draws Coverage as
    /// frame bridge-settings-full does.
    #[gpui::test]
    fn gitlabs_page_draws_its_two_projects(cx: &mut TestAppContext) {
        let (_view, cx) = states("inbox.json", Page::Bridge(id("gitlab")), cx);
        assert!(cx.debug_bounds("scope-bar-0").is_some());
        assert!(cx.debug_bounds("scope-bar-1").is_some());
        assert!(cx.debug_bounds("scope-bar-2").is_none());
    }

    /// QA c8e71eb/03: a long program, at the narrowest Settings window, leaves Connection's
    /// "Program" whole on one line; the value takes the rest and is cut.
    #[gpui::test]
    fn a_long_program_leaves_its_label_whole(cx: &mut TestAppContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("inbox.json")).unwrap()).unwrap();
        let program = format!("/home/someone/src/{}/target/debug/armctl", "a".repeat(80));
        fixture["bridges"][0]["mode"]["program"] = program.into();
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("long-program.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let (_view, cx) =
            crate::settings_window::tests::states_from(&file, Page::Bridge(id("slack")), cx);
        // The window's narrowest (app.rs: 1024 × 680), tall enough to lay Connection out.
        cx.simulate_resize(gpui::size(px(1024.), px(2400.)));
        cx.run_until_parked();
        let label = cx
            .debug_bounds("connection-label-1")
            .expect("Program's label");
        let value = cx
            .debug_bounds("connection-value-1")
            .expect("Program's value");
        assert_eq!(label.size.height, px(20.), "one line: {label:?}");
        assert!(label.size.width > px(45.), "its text's width: {label:?}");
        assert!(value.left() >= label.right(), "{label:?} {value:?}");
        assert!(value.size.height <= px(20.), "cut, not wrapped: {value:?}");
    }

    /// QA 34fbb34's note: Connection's program, cut, is readable whole on hover: mono, each
    /// line filled to the measure, inside the window at Settings' least size.
    #[gpui::test]
    fn a_cut_program_is_whole_in_its_bubble(cx: &mut TestAppContext) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut fixture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("inbox.json")).unwrap()).unwrap();
        let program = format!("/home/someone/src/{}/target/debug/armctl", "a-b".repeat(60));
        fixture["bridges"][0]["mode"]["program"] = program.clone().into();
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("long-program.json");
        std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let (view, cx) =
            crate::settings_window::tests::states_from(&file, Page::Bridge(id("slack")), cx);
        cx.simulate_resize(gpui::size(px(1024.), px(760.)));
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            v.page_scroll.set_offset(gpui::point(px(0.), px(-1e6)));
            cx.notify();
        });
        cx.run_until_parked();
        let value = cx.debug_bounds("connection-value-1").expect("Program");
        cx.simulate_mouse_move(value.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_mouse_move(
            value.center() + gpui::point(px(1.), px(0.)),
            None,
            gpui::Modifiers::none(),
        );
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tip = cx
            .debug_bounds("connection-tip-1")
            .expect("the whole program");
        let window = cx.update(|window, _| window.viewport_size());
        assert!(tip.size.width <= px(ui::TIP_MEASURE), "{tip:?}");
        assert!(
            tip.left() >= px(0.) && tip.right() <= window.width,
            "{tip:?}"
        );
        assert!(
            tip.top() >= px(0.) && tip.bottom() <= window.height,
            "{tip:?}"
        );
        let whole = cx.update(|_, cx| {
            let bridge = &crate::api::store::Store::global(cx)
                .unwrap()
                .read(cx)
                .bridges()[0];
            match &bridge.mode {
                armageddon_proto::local_api::Mode::Command(c) => {
                    crate::bridges::words::command_line(&c.program, &c.args)
                }
                _ => String::new(),
            }
        });
        assert!(whole.starts_with(&program), "{whole}");
        let per_line = cx.update(|window, _| ui::tip_line(window));
        let lines = whole.chars().count().div_ceil(per_line);
        assert!(lines > 1);
        assert_eq!(tip.size.height, px(16.) * lines as f32, "filled: {tip:?}");
        for n in 0..lines - 1 {
            let selector: &'static str = format!("connection-tip-1-{n}").leak();
            let line = cx.debug_bounds(selector).expect("a line of its own");
            let full = px(7.2) * per_line as f32;
            assert!((line.size.width - full).abs() <= px(1.), "{n}: {line:?}");
        }
    }

    const S: fn(u64) -> Option<Duration> = |s| Some(Duration::from_secs(s));

    #[test]
    fn coverage_is_fetched_on_open_after_a_change_at_most_every_ten_seconds_and_every_five_minutes()
    {
        // Each row: a page just shown, a change, time since the last fetch; when to fetch.
        let table = [
            (true, false, S(1), Due::Now),
            (false, false, None, Due::Now),
            (false, false, S(1), Due::Later),
            (false, false, S(299), Due::Later),
            (false, false, S(300), Due::Now),
            (false, true, S(10), Due::Now),
            (false, true, S(60), Due::Now),
            (false, true, S(3), Due::After(Duration::from_secs(7))),
            (false, true, S(0), Due::After(Duration::from_secs(10))),
        ];
        for (new_page, changed, since, due) in table {
            assert_eq!(
                coverage_due(new_page, changed, since),
                due,
                "{new_page} {changed} {since:?}"
            );
        }
    }
}

#[cfg(test)]
mod connection_tests {
    use crate::api::fake::FakeDaemon;
    use crate::settings_window::tests::{id, live, rooted_live, until};
    use gpui::TestAppContext;
    use serde_json::json;

    #[gpui::test]
    async fn edit_connection_is_offered_without_any_write(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.has_bridges_snapshot()).await;
        let (_view, cx) = rooted_live("gitlab", cx).await;
        assert!(cx.debug_bounds("edit-connection").is_some());
        assert!(
            !fake
                .received()
                .iter()
                .any(|r| r.method == "bridges.edit_connection")
        );
    }

    #[gpui::test]
    async fn regeneration_recovery_uses_the_reason_instead_of_the_message(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.has_bridges_snapshot()).await;
        let (view, cx) = rooted_live("gitlab", cx).await;
        for (reason, advice) in [
            ("reenter_secrets", "Re-enter"),
            ("restore_item", "settings and state"),
        ] {
            fake.answer_with("bridges.regenerate_token", serde_json::from_value(json!({
                "id":0,"error":{"code":"unavailable","message":"untrusted","regeneration_recovery":reason}
            })).unwrap());
            cx.update(|_, cx| view.update(cx, |v, cx| v.regenerate(id("gitlab"), cx)));
            until(&view, cx, |v| v.busy.is_empty()).await;
            let line = view.read_with(cx, |v, _| v.note.as_ref().unwrap().1.words.clone());
            assert!(line.contains(advice) && !line.contains("untrusted"));
        }
    }
}
