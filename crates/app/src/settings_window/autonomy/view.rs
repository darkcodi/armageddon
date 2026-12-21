use super::super::bridge_pages::{group, group_row};
use super::*;
use crate::{
    dialogs,
    ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, icon, text},
};
use gpui::{AnyElement, Div, SharedString, div, px};
use gpui_component::{ActiveTheme as _, h_flex, scroll::ScrollableElement as _, v_flex};
use model::{level_name, request_level_name, seconds};

const LEVELS: [(&str, Level); 4] = [
    ("Never", Level::Never),
    ("Ask", Level::Ask),
    ("Countdown", Level::Countdown { seconds: 30 }),
    ("Always allow", Level::Auto),
];
#[derive(Clone)]
enum Act {
    Edit(Target),
    Pick(Target, Level),
    EditRequest(RequestTarget),
    Choose(Level),
    ChooseRequest(RequestLevel),
    Cancel,
    Apply,
}

impl Page {
    fn selected_action(&self, cx: &App) -> Option<(Target, Level)> {
        let Editor::Action(t, choice) = self.editor.as_ref()? else {
            return None;
        };
        let level = if matches!(choice, Level::Countdown { .. }) {
            Level::Countdown {
                seconds: seconds(&self.input.as_ref()?.read(cx).value())?,
            }
        } else {
            *choice
        };
        Some((t.clone(), level))
    }

    fn selected_request(&self) -> Option<(RequestTarget, RequestLevel)> {
        let Editor::Request(t, choice) = self.editor.as_ref()? else {
            return None;
        };
        Some((t.clone(), *choice))
    }

    fn act(&mut self, epoch: u64, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        if epoch != self.epoch || self.confirming || !self.editable(cx) {
            return;
        }
        let Some(s) = &self.snapshot else { return };
        self.epoch = self.epoch.wrapping_add(1);
        match act {
            Act::Edit(t) => self.edit(t, window, cx),
            Act::Pick(t, level) => {
                self.edit(t.clone(), window, cx);
                if let Some(Editor::Action(target, choice)) = &mut self.editor
                    && *target == t
                {
                    *choice = level;
                }
            }
            Act::EditRequest(t) => self.edit_request(t),
            Act::Choose(level) => {
                if let Some(Editor::Action(_, choice)) = &mut self.editor {
                    *choice = level;
                }
            }
            Act::ChooseRequest(level) => {
                if let Some(Editor::Request(_, choice)) = &mut self.editor {
                    *choice = level;
                }
            }
            Act::Cancel => {
                self.editor = None;
                self.input = None;
            }
            Act::Apply => {
                if let Some((t, level)) = self.selected_action(cx) {
                    if !s.can_apply(&t, level) {
                        return;
                    }
                    if level == Level::Auto {
                        self.confirm(t, window, cx);
                    } else {
                        self.submit(t.set(level), window, cx);
                    }
                } else if let Some((t, level)) = self.selected_request() {
                    if !s.can_apply_request(&t, level) {
                        return;
                    }
                    self.submit(t.set(level), window, cx);
                }
            }
        }
        cx.notify();
    }

    fn control(&self, id: String, body: Div, act: Act, cx: &mut Context<Self>) -> AnyElement {
        let epoch = self.epoch;
        let hover = if id == "apply" {
            cx.theme().button_primary_hover
        } else {
            cx.theme().secondary_hover
        };
        let focus = self
            .focus
            .borrow_mut()
            .entry(id.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let scroll = self.scroll.clone();
        let last = self.reveal.clone();
        let page = cx.weak_entity();
        body.id(SharedString::from(format!("{id}-{epoch}")))
            .debug_selector(move || id)
            .track_focus(&focus)
            .focus_ring(cx)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .capture_key_down(|e, w, cx| {
                if e.is_held && matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    w.prevent_default();
                    cx.stop_propagation();
                }
            })
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, w, cx| {
                if e.click_count() <= 1 {
                    this.act(epoch, act.clone(), w, cx);
                }
            }))
            .relative()
            .child(
                gpui::canvas(
                    move |b, w, cx| {
                        if !w.last_input_was_keyboard()
                            || !focus.is_focused(w)
                            || last.borrow().as_ref() == Some(&focus)
                        {
                            return;
                        }
                        last.replace(Some(focus));
                        let area = scroll.bounds();
                        let delta = if b.top() < area.top() {
                            area.top() - b.top() + px(12.)
                        } else if b.bottom() > area.bottom() {
                            area.bottom() - b.bottom() - px(12.)
                        } else {
                            return;
                        };
                        let mut offset = scroll.offset();
                        offset.y += delta;
                        scroll.set_offset(offset);
                        cx.defer(move |cx| {
                            page.update(cx, |_, cx| cx.notify()).ok();
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    fn chip(&self, shown: impl Into<SharedString>, warning: bool, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (fg, muted, danger) = (theme.foreground, theme.muted_foreground, theme.danger);
        let glyph = || icon("chevron-down", 12, muted).absolute().left(px(1.));
        let arrows = div()
            .relative()
            .w(px(14.))
            .h(px(14.))
            .child(
                glyph()
                    .top(px(-2.))
                    .with_transformation(gpui::Transformation::rotate(gpui::percentage(0.5))),
            )
            .child(glyph().bottom(px(-2.)));
        h_flex()
            .flex_none()
            .h(px(24.))
            .pl(px(10.))
            .pr(px(6.))
            .gap(px(4.))
            .rounded(px(6.))
            .bg(theme.secondary)
            .when(warning, |r| r.border_1().border_color(danger.opacity(0.45)))
            .child(text(13., 400, fg, shown))
            .child(arrows)
    }

    fn row(
        &self,
        s: &Snapshot,
        t: Target,
        (level, previous): (Level, Option<Level>),
        i: usize,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let n = s.names(&t);
        let theme = cx.theme();
        let hover = theme.list_hover;
        let (fg, muted, danger) = (theme.foreground, theme.muted_foreground, theme.danger);
        let active = s.declared(&t);
        let warning = level == Level::Auto;
        let sub = if !active {
            format!("No longer declared · {}", n.subtitle)
        } else if warning {
            n.warning
        } else {
            n.subtitle
        };
        let id = format!("level-{i}");
        let mut summary = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(text(13., 400, fg, n.title).truncate())
            .child(
                h_flex()
                    .gap(px(6.))
                    .when(warning, |r| r.child(icon("triangle-alert", 14, danger)))
                    .child(
                        text(12., 400, if warning { fg } else { muted }, sub)
                            .min_w_0()
                            .truncate(),
                    ),
            );
        let shown = level_name(level);
        if let Some(old) = previous {
            let history = format!("Previously {} · Now {shown}", level_name(old));
            let selector = format!("history-{id}");
            summary = summary.child(
                text(12., 500, fg, history)
                    .debug_selector(move || selector)
                    .whitespace_normal(),
            );
        }
        let mut row = group_row(false, cx)
            .gap(px(4.))
            .min_h(px(54.))
            .child(summary);
        if active && editable && previous.is_some() {
            row = row.child(
                self.control(
                    id,
                    text(13., 500, theme.link, "Review…")
                        .flex_none()
                        .p(px(6.))
                        .rounded(px(6.)),
                    Act::Edit(t),
                    cx,
                ),
            );
        } else if active && editable {
            for (which, (_, option)) in LEVELS.iter().enumerate() {
                if t.kind.local().is_some_and(|k| !k.allows(*option)) {
                    row = row.child(div().w(gpui::relative(0.145)));
                    continue;
                }
                let selected = std::mem::discriminant(option) == std::mem::discriminant(&level);
                let circle = h_flex()
                    .h(px(30.))
                    .w(gpui::relative(0.145))
                    .justify_center()
                    .rounded(px(6.))
                    .child(ui::radio_mark(selected, cx));
                if selected {
                    // Tab reaches the current level. Enter opens the complete keyboard editor.
                    row = row.child(self.control(id.clone(), circle, Act::Edit(t.clone()), cx));
                } else {
                    let epoch = self.epoch;
                    let change = Act::Pick(t.clone(), *option);
                    row = row.child(
                        circle
                            .id(SharedString::from(format!(
                                "action-level-{i}-{which}-{epoch}"
                            )))
                            .debug_selector(move || format!("action-level-{i}-{which}"))
                            .cursor_pointer()
                            .hover(|s| s.bg(hover))
                            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() <= 1 {
                                    this.act(epoch, change.clone(), w, cx);
                                }
                            })),
                    );
                }
            }
        } else if previous.is_none() {
            row = row.child(text(13., 400, muted, shown).flex_none());
        }
        row
    }

    fn request_row(
        &self,
        s: &Snapshot,
        t: RequestTarget,
        level: RequestLevel,
        i: usize,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let n = s.request_names(&t);
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let active = s.request_declared(&t);
        let sub = if !active {
            format!("No longer declared · {}", n.subtitle)
        } else {
            n.subtitle
        };
        let id = format!("request-{i}");
        let summary = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(text(13., 400, fg, n.title).truncate())
            .child(text(12., 400, muted, sub).min_w_0().truncate());
        let shown = request_level_name(level);
        let mut row = group_row(i == 0, cx).min_h(px(58.)).child(summary);
        if active && editable {
            let chip = self.chip(shown, false, cx);
            row = row.child(self.control(id, chip, Act::EditRequest(t), cx));
        } else {
            row = row.child(text(13., 400, muted, shown).flex_none());
        }
        row
    }

    fn option(
        &self,
        id: String,
        label: &str,
        selected: bool,
        act: Act,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = h_flex()
            .h(px(26.))
            .px(px(8.))
            .rounded(px(6.))
            .when(selected, |r| r.bg(cx.theme().secondary))
            .child(text(
                13.,
                if selected { 600 } else { 400 },
                cx.theme().foreground,
                label.to_owned(),
            ));
        self.control(id, body, act, cx)
    }

    fn editor(
        &self,
        s: &Snapshot,
        editor: &Editor,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = v_flex().gap(px(8.)).p(px(16.));
        let muted = cx.theme().muted_foreground;
        let mut buttons = h_flex().gap(px(8.)).justify_end().child(self.option(
            "cancel-edit".into(),
            "Cancel",
            false,
            Act::Cancel,
            cx,
        ));
        match editor {
            Editor::Action(t, choice) => {
                body = body.child(text(12., 400, muted, s.names(t).identity).whitespace_normal());
                let mut options = h_flex().gap(px(6.)).flex_wrap();
                for (name, level) in [
                    ("Always allow", Level::Auto),
                    ("Countdown", Level::Countdown { seconds: 30 }),
                    ("Ask", Level::Ask),
                    ("Never", Level::Never),
                ] {
                    // git.push is Ask or Never: no other level is offered for it.
                    if t.kind.local().is_some_and(|k| !k.allows(level)) {
                        continue;
                    }
                    let selected = std::mem::discriminant(&level) == std::mem::discriminant(choice);
                    options = options.child(self.option(
                        format!("choose-{name}"),
                        name,
                        selected,
                        Act::Choose(level),
                        cx,
                    ));
                }
                body = body.child(options);
                let selected = self.selected_action(cx);
                if matches!(choice, Level::Countdown { .. })
                    && let Some(input) = &self.input
                {
                    body = body.child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().w(px(84.)).debug_selector(|| "seconds".into()).child(
                                ui::text_field(
                                    input,
                                    false,
                                    ui::FieldLook::default(),
                                    None,
                                    None,
                                    window,
                                    cx,
                                ),
                            ))
                            .child(text(
                                12.,
                                400,
                                if selected.is_some() {
                                    muted
                                } else {
                                    cx.theme().danger
                                },
                                "1–3,600 seconds",
                            )),
                    );
                }
                if *choice == Level::Auto {
                    body = body.child(
                        text(
                            12.,
                            400,
                            cx.theme().danger,
                            "Always allow sends without showing you first.",
                        )
                        .whitespace_normal(),
                    );
                }
                let ready = selected.is_some_and(|(_, level)| s.can_apply(t, level));
                let label = if *choice == Level::Auto {
                    "Review…"
                } else {
                    "Apply"
                };
                buttons = buttons.child(self.apply_button(ready, label, cx));
            }
            Editor::Request(t, choice) => {
                body = body
                    .child(text(12., 400, muted, s.request_names(t).identity).whitespace_normal());
                let mut options = h_flex().gap(px(6.)).flex_wrap();
                for (name, level) in [
                    ("Always allow", RequestLevel::Auto),
                    ("Ask", RequestLevel::Ask),
                    ("Never", RequestLevel::Never),
                ] {
                    let selected = level == *choice;
                    options = options.child(self.option(
                        format!("choose-{name}"),
                        name,
                        selected,
                        Act::ChooseRequest(level),
                        cx,
                    ));
                }
                body = body.child(options);
                let ready = s.can_apply_request(t, *choice);
                buttons = buttons.child(self.apply_button(ready, "Apply", cx));
            }
        }
        body.child(buttons)
    }

    fn apply_button(&self, ready: bool, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        if ready {
            self.control(
                "apply".into(),
                h_flex()
                    .h(px(28.))
                    .px(px(12.))
                    .rounded(px(6.))
                    .bg(cx.theme().button_primary)
                    .child(text(13., 500, cx.theme().button_primary_foreground, label)),
                Act::Apply,
                cx,
            )
        } else {
            ui::button(
                "disabled-apply",
                label,
                ButtonKind::Primary,
                ButtonHeight::Regular,
                ButtonState::Disabled,
                cx,
            )
            .into_any_element()
        }
    }

    fn confirm(&mut self, t: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &self.snapshot else { return };
        let identity = s.names(&t).identity;
        let title = "Send without asking?";
        let body = "Armageddon will do this without showing you first.".to_owned();
        let action = "Set to Always allow";
        let change = t.set(Level::Auto);
        self.confirming = true;
        let epoch = self.epoch;
        let page = cx.weak_entity();
        let cancel = cx.focus_handle().tab_stop(true);
        let affirmative = cx.focus_handle().tab_stop(true);
        let first = cancel.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let ready = page.upgrade().is_some_and(|p| {
                let p = p.read(cx);
                epoch == p.epoch && p.confirming && p.editable(cx)
            });
            let finish = {
                let page = page.clone();
                let change = change.clone();
                move |yes: bool, w: &mut Window, cx: &mut App| {
                    page.update(cx, |p, cx| {
                        if !p.confirming || p.epoch != epoch {
                            return;
                        }
                        p.confirming = false;
                        p.epoch = p.epoch.wrapping_add(1);
                        w.close_dialog(cx);
                        if yes {
                            p.submit(change.clone(), w, cx);
                        }
                        cx.notify();
                    })
                    .ok();
                }
            };
            let no = finish.clone();
            let yes = finish.clone();

            let focus = affirmative.clone();
            let footer = h_flex()
                // The built-in dialog Enter binding also fires on auto-repeat.
                // Accept one fresh, unmodified press on the focused button.
                .capture_key_down(move |e, w, cx| {
                    let key = e.keystroke.key.as_str();
                    if !matches!(key, "enter" | "space" | "escape") {
                        return;
                    }
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held && e.keystroke.modifiers == gpui::Modifiers::default() {
                        finish(key != "escape" && focus.is_focused(w), w, cx);
                    }
                })
                .gap(px(8.))
                .justify_end()
                .child(
                    div().debug_selector(|| "dialog-cancel".into()).child(
                        ui::button(
                            "cancel",
                            "Cancel",
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            ButtonState::Ready,
                            cx,
                        )
                        .track_focus(&cancel)
                        .on_click(move |_, w, cx| no(false, w, cx)),
                    ),
                )
                .child(
                    div().debug_selector(|| "dialog-action".into()).child(
                        ui::button(
                            "accept",
                            action,
                            ButtonKind::Danger,
                            ButtonHeight::Regular,
                            if ready {
                                ButtonState::Ready
                            } else {
                                ButtonState::Disabled
                            },
                            cx,
                        )
                        .track_focus(&affirmative)
                        .on_click(move |e, w, cx| {
                            if e.click_count() <= 1 {
                                yes(true, w, cx)
                            }
                        }),
                    ),
                );
            dialog
                .keyboard(false)
                .w(px(440.))
                .centered()
                .close_button(false)
                .overlay_closable(false)
                .p(px(24.))
                .rounded(px(14.))
                .bg(theme.popover)
                .border_0()
                .shadow(dialogs::shadow(theme.mode.is_dark()))
                .child(
                    v_flex()
                        .gap(px(8.))
                        .debug_selector(|| "dialog-body".into())
                        .child(text(15., 600, theme.foreground, title))
                        .child(
                            text(13., 400, theme.muted_foreground, body.clone())
                                .whitespace_normal(),
                        )
                        .child(
                            div()
                                .id("confirm-identity")
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .child(
                                    text(12., 400, theme.foreground, identity.clone())
                                        .whitespace_normal(),
                                ),
                        ),
                )
                .footer(footer)
        });
        first.focus(window, cx);
    }
}

fn heading(label: &'static str, first: bool, cx: &App) -> Div {
    text(15., 600, cx.theme().foreground, label)
        .mt(px(if first { 4. } else { 26. }))
        .mb(px(8.))
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex()
            .w_full()
            .max_w(px(820.))
            .px(px(32.))
            .pt(px(12.))
            .pb(px(36.))
            .mx_auto();
        let mut note = if self.pending == Pending::Write {
            Some("Saving…")
        } else if !self.live(cx) {
            Some("Autonomy is available when the daemon is connected.")
        } else if self.pending == Pending::Read {
            Some("Loading Autonomy…")
        } else if self.pending == Pending::Check {
            Some("Checking the current settings…")
        } else if self.unsupported == self.connection {
            Some(LEGACY)
        } else if !self.decide {
            Some("Read only. This connection can’t change Autonomy.")
        } else {
            None
        };
        if self.pending == Pending::Idle && self.error.is_some() {
            note = self.error;
        }
        if let Some(note) = note {
            body = body.child(
                h_flex()
                    .gap(px(8.))
                    .mb(px(8.))
                    .child(
                        text(13., 400, muted, note)
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal(),
                    )
                    .when(
                        self.live(cx)
                            && self.pending == Pending::Idle
                            && self.error.is_some()
                            && self.unsupported != self.connection,
                        |r| {
                            r.child(
                                div().debug_selector(|| "reload".into()).child(
                                    ui::button(
                                        "reload",
                                        "Reload",
                                        ButtonKind::Secondary,
                                        ButtonHeight::Regular,
                                        ButtonState::Ready,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        |p, _, w, cx| {
                                            if p.pending == Pending::Idle {
                                                p.error = None;
                                                p.refresh(w, cx)
                                            }
                                        },
                                    )),
                                ),
                            )
                        },
                    ),
            );
        }
        let editable = self.editable(cx);
        if let Some(s) = &self.snapshot {
            let review = s.rules.kinds.iter().any(|r| r.previous_level.is_some());
            if review {
                let intro = "The previous sender couldn’t be verified. Review each affected rule and apply the level you want to keep.";
                body = body.child(
                    text(13., 400, muted, intro)
                        .debug_selector(move || intro.into())
                        .whitespace_normal(),
                );
            }
            body = body
                .child(text(
                    14.,
                    400,
                    muted,
                    "How each action goes out. New actions start at Ask.",
                ))
                .child(
                    div().grid().grid_cols(2).gap(px(12.)).mt(px(16.)).children(
                        [
                            ("Never", "Agents can’t propose it."),
                            ("Ask", "You approve each one."),
                            ("Countdown", "Sends when its timer ends unless you cancel."),
                            ("Always allow", "Sends without asking."),
                        ]
                        .map(|(name, meaning)| {
                            v_flex()
                                .gap(px(2.))
                                .child(text(13., 600, cx.theme().foreground, name))
                                .child(text(13., 400, muted, meaning))
                        }),
                    ),
                );
            if s.rules.kinds.is_empty() {
                body = body.child(text(
                    13.,
                    400,
                    muted,
                    "No bridge has declared an action yet.",
                ));
            } else {
                let mut groups: Vec<(&_, Vec<_>)> = Vec::new();
                for (i, r) in s.rules.kinds.iter().enumerate() {
                    if let Some((_, rules)) =
                        groups.iter_mut().find(|(bridge, _)| *bridge == &r.bridge)
                    {
                        rules.push((i, r));
                    } else {
                        groups.push((&r.bridge, vec![(i, r)]));
                    }
                }
                for (bridge, rows) in groups {
                    let label = s
                        .bridge(&Target::base(rows[0].1))
                        .map(crate::identity::bridge_display_name)
                        .unwrap_or_else(|| model::visible(bridge.as_str()));
                    let mut kinds = group(cx).child(
                        group_row(true, cx)
                            .gap(px(4.))
                            .child(text(12., 500, muted, "Action").flex_1())
                            .children(LEVELS.map(|(name, _)| {
                                text(12., 500, muted, name)
                                    .w(gpui::relative(0.145))
                                    .text_center()
                            })),
                    );
                    for (i, r) in rows {
                        let t = Target::base(r);
                        kinds = kinds.child(self.row(
                            s,
                            t.clone(),
                            (r.level, r.previous_level),
                            i,
                            editable,
                            cx,
                        ));
                        if let Some(e @ Editor::Action(target, _)) = &self.editor
                            && *target == t
                        {
                            kinds = kinds.child(self.editor(s, e, window, cx));
                        }
                    }
                    body = body
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .mt(px(24.))
                                .mb(px(10.))
                                .child(ui::source_badge(bridge.as_str(), 22., cx))
                                .child(text(15., 600, cx.theme().foreground, label)),
                        )
                        .child(kinds);
                }
            }
            body = body.child(heading("Requests", false, cx));
            if s.rules.requests.is_empty() {
                body = body.child(text(
                    13.,
                    400,
                    muted,
                    "No bridge has declared a request yet.",
                ));
            } else {
                let mut requests = group(cx);
                for (i, r) in s.rules.requests.iter().enumerate() {
                    let t = RequestTarget::of(r);
                    requests =
                        requests.child(self.request_row(s, t.clone(), r.level, i, editable, cx));
                    if let Some(e @ Editor::Request(target, _)) = &self.editor
                        && *target == t
                    {
                        requests = requests.child(self.editor(s, e, window, cx));
                    }
                }
                body = body.child(requests);
            }
        }
        div()
            .size_full()
            .min_w_0()
            .relative()
            .debug_selector(|| "autonomy-page".into())
            .on_key_down(cx.listener(|page, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" && page.editor.is_some() {
                    page.act(page.epoch, Act::Cancel, w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .id("autonomy-scroll")
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(body),
            )
            .vertical_scrollbar(&self.scroll)
    }
}
