//! Settings › Bridges' pages: the list (frames `bridges`, `bridges-empty`) and a bridge's own
//! page (frames `bridge-overview`, `bridge-coverage`), and what their buttons do.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{
    RemoveBridge, RestartBridge, ScanNow, SetBridgeEnabled, TestBridge,
};
use armageddon_proto::local_api::{Bridge, BridgeStatus, Call, Mode};
use gpui::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::{NOTE_SHOWN, Page, SettingsWindow};
use crate::api::client::CallError;
use crate::api::store::{self, Store};
use crate::api::words::call_error;
use crate::assets::MONO;
use crate::bridges::words::{self, Action, At, Glyph, Line};
use crate::clock::{Clock, when};
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, Choice, StyledExt as _, dot, glyph_box, icon, text,
};

/// The settings column: 680 wide, centred, 40 a side, as the mock's `.set`.
fn column() -> gpui::Div {
    v_flex()
        .w_full()
        .max_w(px(super::COLUMN_WIDTH + 80.))
        .mx_auto()
        .px(px(40.))
        .pt(px(8.))
        .pb(px(48.))
}

/// A group of rows on the surface, rounded 12, as the mock's `.group`.
fn group(cx: &App) -> gpui::Div {
    v_flex().bg(States::current(cx).surface.0).rounded(px(12.))
}

/// A group's row: 44 high at least, 16 a side, and from the second on a line above it that
/// starts 16 in, as the mock's `.gr`.
fn group_row(first: bool, cx: &App) -> gpui::Div {
    let border = cx.theme().border;
    h_flex()
        .relative()
        .min_h(px(44.))
        .px(px(16.))
        .py(px(10.))
        .gap(px(12.))
        .items_center()
        .when(!first, |s| {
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

/// Bridges with none yet (frame `bridges-empty`).
pub(super) fn no_bridges(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    v_flex()
        .items_center()
        .gap(px(4.))
        .child(icon("cable", 28, subtle).mb(px(12.)))
        .child(text(15., 600, theme.foreground, "No bridges yet"))
        .child(
            text(
                13.,
                400,
                theme.muted_foreground,
                "A bridge connects Armageddon to one place where your work arrives, like Slack or Jira",
            )
            .max_w(px(360.))
            .text_center(),
        )
        .child(
            div().mt(px(16.)).child(ui::button(
                "add-bridge",
                "Add bridge",
                ButtonKind::Primary,
                ButtonHeight::Main,
                store::acting("add-bridge", cx),
                cx,
            )),
        )
}

impl SettingsWindow {
    /// Settings › Bridges (frame `bridges`): a row per bridge, then Add bridge….
    pub(super) fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (now, tz) = now(cx);
        let at = At { now, tz: &tz };
        let bridges = self.bridges.clone();
        let rows: Vec<AnyElement> = bridges
            .iter()
            .enumerate()
            .map(|(ix, bridge)| self.list_row(ix, bridge, at, window, cx))
            .collect();
        column()
            .child(group(cx).children(rows))
            .child(h_flex().mt(px(12.)).justify_end().child(ui::button(
                "add-bridge",
                "Add bridge…",
                ButtonKind::Secondary,
                ButtonHeight::Regular,
                store::acting("add-bridge", cx),
                cx,
            )))
    }

    fn list_row(
        &mut self,
        ix: usize,
        bridge: &Bridge,
        at: At,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg = cx.theme().foreground;
        let subtle = States::current(cx).foreground_subtle.0;
        let line = words::list_line(bridge, at);
        let off = !self.enabled(bridge);
        // Off, the name and the monogram are dimmed, as the mock's `.br-row.off`.
        let dim = if off { 0.55 } else { 1. };
        let colour = words_colour(line.glyph, cx);
        // The list leaves well alone: no glyph for a good line.
        let mark = match line.glyph {
            Glyph::Good => None,
            g => glyph(g, format!("list-glyph-{ix}").into(), 7., cx),
        };
        let page = Page::Bridge(bridge.id.clone());
        let switch = self.switch(bridge, false, window, cx);
        group_row(ix == 0, cx)
            .id(("bridge-row", ix))
            .debug_selector(move || format!("bridge-row-{ix}"))
            .min_h(px(64.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.show(page.clone(), window, cx)))
            .child(ui::monogram(bridge.id.as_str(), 32., cx).opacity(dim))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(13., 500, fg, bridge.name.clone())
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
                                text(12., 400, colour, line.words)
                                    .debug_selector(move || format!("bridge-line-{ix}"))
                                    .truncate(),
                            ),
                    ),
            )
            .child(
                text(12., 400, subtle, words::mode_and_version(bridge))
                    .whitespace_nowrap()
                    .tabular(),
            )
            .child(switch)
            .into_any_element()
    }

    /// Whether the bridge is on, or is being turned on.
    fn enabled(&self, bridge: &Bridge) -> bool {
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
                on,
                choice,
                &focus,
                toggle,
                surface,
                window,
                cx,
            ))
            .into_any_element()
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
        let connection = connection(bridge, at, cx).into_any_element();
        let actions = self.actions(bridge, cx);
        let remove = self.remove(bridge, cx);
        column()
            .child(head)
            .child(group_label("Connection", true))
            .child(connection)
            .child(actions)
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
            .mb(px(32.))
            .gap(px(16.))
            .child(ui::monogram(bridge.id.as_str(), 44., cx))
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
                                // The words and what follows them, as one line of text.
                                h_flex()
                                    .min_w_0()
                                    .child(
                                        text(13., 400, colour, line.words)
                                            .debug_selector(|| "head-words".into())
                                            .flex_none(),
                                    )
                                    .when(!line.after.is_empty(), |s| {
                                        s.child(
                                            text(13., 400, muted, line.after)
                                                .debug_selector(|| "head-after".into())
                                                .truncate(),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(switch)
            .into_any_element()
    }

    /// Test, Scan now, Restart (a command bridge's), and what the state asks for (frame
    /// `bridge-overview`'s row; Show log comes with M3-forms).
    fn actions(&mut self, bridge: &Bridge, cx: &mut Context<Self>) -> AnyElement {
        let mut buttons = Vec::new();
        if words::action(bridge) == Some(Action::Regenerate) {
            buttons.push((
                "token-regenerate",
                self.button(bridge, "token-regenerate", "Regenerate…", cx),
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
                            let params = RestartBridge { id: id.clone() };
                            this.act(id.clone(), "bridge-restart", params, cx);
                        }
                    })),
            ));
        }
        h_flex()
            .mt(px(12.))
            .gap(px(8.))
            .justify_end()
            .children(
                buttons
                    .into_iter()
                    .map(|(id, button)| div().debug_selector(move || id.into()).child(button)),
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
                ui::button(
                    "bridge-remove",
                    "Remove bridge…",
                    ButtonKind::PlainDanger,
                    ButtonHeight::Regular,
                    state,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if finish {
                        this.act(
                            id.clone(),
                            "bridge-remove",
                            RemoveBridge { id: id.clone() },
                            cx,
                        );
                    }
                })),
            )
            .into_any_element()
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

/// A group's label: 13 semibold, 8 below, and 24 above unless it follows the head (whose 32
/// the mock's margins collapse into), as the mock's `.group-label`.
fn group_label(label: &'static str, after_head: bool) -> impl IntoElement {
    div()
        .when(!after_head, |s| s.mt(px(24.)))
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .mb(px(8.))
        .child(label)
}

/// Connection: how the bridge runs, its version, and when it was last heard from or started.
fn connection(bridge: &Bridge, at: At, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    match &bridge.mode {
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
        Mode::Command(_) => {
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
    group(cx).children(
        rows.into_iter()
            .enumerate()
            .map(|(ix, (label, value, mono))| {
                let value = text(if mono { 12. } else { 13. }, 400, muted, value)
                    .min_w_0()
                    .truncate()
                    .when(mono, |s| s.font_family(MONO));
                group_row(ix == 0, cx)
                    .child(text(13., 400, fg, label).flex_1().min_w_0())
                    .child(value)
            }),
    )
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
            after: String::new(),
        }
    }
}
