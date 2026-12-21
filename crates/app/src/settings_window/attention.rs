//! Settings → Attention. Only the explicit Save applies the edited interruption policy.
mod form;
mod people;
#[cfg(test)]
mod tests;

use super::bridge_pages::{group, group_row};
use crate::{
    api::{client::CallError, store::Store},
    theme::States,
    ui::{
        self, ButtonHeight, ButtonKind, ButtonState, Choice, ChoiceAt, FieldLook, StyledExt as _,
        text,
    },
};
use armageddon_proto::{
    events::Severity,
    local_api::{ApiErrorCode, Capability, attention::*},
};
use form::Field::{self, *};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, ScrollHandle, Subscription, Task, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Panel {
    Outside,
    Duration,
    Alerts,
    People,
    #[allow(dead_code)]
    Am,
    #[allow(dead_code)]
    Pm,
}

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Read,
    Save,
}

#[derive(PartialEq)]
struct Revealed {
    focus: FocusHandle,
    panel: Option<Panel>,
    height: gpui::Pixels,
}

#[derive(Default)]
pub(super) struct Page {
    saved: Option<Attention>,
    draft: Attention,
    inputs: HashMap<Field, Entity<InputState>>,
    subscriptions: Vec<Subscription>,
    focus: HashMap<&'static str, FocusHandle>,
    panel: Option<Panel>,
    search: people::Search,
    scroll: ScrollHandle,
    scopes: RefCell<HashMap<(&'static str, usize), FocusHandle>>,
    revealed: Rc<RefCell<Option<Revealed>>>,
    online: bool,
    pending: Pending,
    conflict: bool,
    error: Option<&'static str>,
    task: Option<Task<()>>,
}

fn can(cap: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(cap))
}

impl Page {
    // Reveal a newly focused group (or one row in a long picker). Leave manual
    // scrolling alone until focus moves, a panel opens or Save changes the viewport.
    fn reveal(
        &self,
        key: (&'static str, usize),
        row: gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let scope = self
            .scopes
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let scroll = self.scroll.clone();
        let page = cx.weak_entity();
        let last = self.revealed.clone();
        let panel = self.panel;
        row.relative().track_focus(&scope).child(
            gpui::canvas(
                move |bounds, window, cx| {
                    if !window.last_input_was_keyboard() || !scope.contains_focused(window, cx) {
                        return;
                    }
                    let Some(focus) = window.focused(cx) else {
                        return;
                    };
                    let area = scroll.bounds();
                    if bounds.size.height > area.size.height {
                        return;
                    }
                    let key = Revealed {
                        focus,
                        panel,
                        height: area.size.height,
                    };
                    if last.borrow().as_ref() == Some(&key) {
                        return;
                    }
                    last.replace(Some(key));
                    let delta = if bounds.top() < area.top() {
                        area.top() + px(8.) - bounds.top()
                    } else if bounds.bottom() > area.bottom() {
                        area.bottom() - px(8.) - bounds.bottom()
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
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::default();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, s, window, cx| {
                let online = s.read(cx).can(Capability::Read);
                if online && !this.online {
                    this.open(window, cx);
                }
                if !online {
                    this.search.clear();
                }
                this.online = online;
                cx.notify();
            })
            .detach();
            this.online = can(Capability::Read, cx);
            this.open(window, cx);
        }
        this
    }

    pub(super) fn leave(&mut self) {
        self.search.clear();
        self.panel = None;
    }

    fn locked(&self, cx: &App) -> bool {
        self.pending != Pending::Idle || !can(Capability::Decide, cx)
    }
    fn value(&self, key: Field, cx: &App) -> String {
        self.inputs[&key].read(cx).value().to_string()
    }
    fn checked(&self, cx: &App) -> Result<Attention, &'static str> {
        form::checked(self.draft.clone(), |key| self.value(key, cx))
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.conflict
            && self
                .saved
                .as_ref()
                .is_none_or(|s| self.checked(cx).as_ref().ok() == Some(s))
        {
            self.load(window, cx);
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.pending != Pending::Idle || !can(Capability::Read, cx) {
            return;
        }
        let reply = store.update(cx, |s, _| s.call(&GetAttention {}));
        self.request(Pending::Read, reply, window, cx);
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) || self.conflict || self.saved.is_none() {
            return;
        }
        let Ok(attention) = self.checked(cx) else {
            return;
        };
        if Some(&attention) == self.saved.as_ref() {
            return;
        }
        let reply = store.update(cx, |s, _| s.call(&SetAttention { attention }));
        self.request(Pending::Save, reply, window, cx);
    }

    fn request(
        &mut self,
        kind: Pending,
        reply: impl Future<Output = Result<Attention, CallError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending = kind;
        self.error = None;
        self.search.clear();
        for field in self.inputs.values() {
            field.update(cx, |s, cx| s.set_disabled(true, cx));
        }
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = reply.await;
            this.update_in(cx, |this, window, cx| {
                let saving = this.pending == Pending::Save;
                this.pending = Pending::Idle;
                for field in this.inputs.values() {
                    field.update(cx, |s, cx| s.set_disabled(false, cx));
                }
                match answer {
                    Ok(a)
                        if (SetAttention {
                            attention: a.clone(),
                        })
                        .check()
                        .is_ok() =>
                    {
                        this.install(a, window, cx)
                    }
                    Err(CallError::Api(e)) if saving && e.code == ApiErrorCode::Conflict => {
                        this.conflict = true
                    }
                    Err(_) if saving => {
                        this.error = Some("Couldn’t confirm the save. Your edits are still here.")
                    }
                    _ => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("Couldn’t load Attention settings. Try again.");
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn install(&mut self, a: Attention, window: &mut Window, cx: &mut Context<Self>) {
        self.leave();
        self.conflict = false;
        self.error = None;
        self.subscriptions.clear();
        self.inputs.clear();
        for key in [From, To, Length, Query] {
            let field = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if key == Query {
                    input = input.placeholder("Search people");
                }
                input.set_value(key.initial(&a), window, cx);
                input
            });
            self.subscriptions.push(cx.subscribe(
                &field,
                move |this, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        if key == Query {
                            this.search.clear();
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } if key == Query => this.find(None, cx),
                    _ => {}
                },
            ));
            self.inputs.insert(key, field);
        }
        self.saved = Some(a.clone());
        self.draft = a;
        cx.notify();
    }
}

fn column() -> gpui::Div {
    v_flex().w_full().max_w(px(820.)).px(px(32.)).mx_auto()
}
fn caption(s: impl Into<gpui::SharedString>, cx: &App) -> gpui::Div {
    text(12., 400, cx.theme().muted_foreground, s)
}
fn label(s: &'static str, cx: &App) -> gpui::Div {
    text(13., 400, cx.theme().foreground, s).min_w_0().flex_1()
}

impl Page {
    fn state(&self, cx: &App) -> ButtonState {
        if self.locked(cx) {
            ButtonState::Disabled
        } else {
            ButtonState::Ready
        }
    }

    fn input(&self, key: Field, window: &Window, cx: &App) -> gpui::Div {
        let look = FieldLook {
            disabled: self.locked(cx),
            ..Default::default()
        };
        div()
            .debug_selector(move || format!("attention-{key:?}"))
            .when(key != Query, |s| s.w(px(84.)))
            .when(key == Query, |s| s.flex_1().min_w_0())
            .child(ui::text_field(
                &self.inputs[&key],
                false,
                look,
                None,
                None,
                window,
                cx,
            ))
    }

    fn switch(
        &mut self,
        id: &'static str,
        flag: fn(&mut Attention) -> &mut bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let choice = if self.locked(cx) {
            Choice::Disabled
        } else {
            Choice::Ready
        };
        let focus = self
            .focus
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_stop(true));
        let at = ChoiceAt {
            on: *flag(&mut self.draft),
            choice,
            focus,
            surface: States::current(cx).surface.0,
        };
        let page = cx.entity();
        div().debug_selector(move || id.into()).child(ui::switch(
            id,
            at,
            Box::new(move |_, cx| {
                page.update(cx, |this, cx| {
                    if !this.locked(cx) {
                        let value = flag(&mut this.draft);
                        *value = !*value;
                        cx.notify();
                    }
                })
            }),
            window,
            cx,
        ))
    }

    fn trigger(&self, panel: Panel, body: gpui::Div, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("attention-{panel:?}");
        let hover = cx.theme().secondary_hover;
        body.id(gpui::SharedString::from(id.clone()))
            .debug_selector(move || id)
            .when(!self.locked(cx), |s| {
                s.focusable()
                    .tab_stop(true)
                    .focus_ring(cx)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.locked(cx) {
                            return;
                        }
                        this.search.clear();
                        this.panel = (this.panel != Some(panel)).then_some(panel);
                        cx.notify();
                    }))
            })
            .into_any_element()
    }

    fn selector(&self, panel: Panel, shown: String, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let glyph = || ui::icon("chevron-down", 12, muted).absolute().left(px(1.));
        let arrows = div()
            .relative()
            .w(px(14.))
            .h(px(14.))
            .flex_none()
            .child(
                glyph()
                    .top(px(-2.))
                    .with_transformation(gpui::Transformation::rotate(gpui::percentage(0.5))),
            )
            .child(glyph().bottom(px(-2.)));
        self.trigger(
            panel,
            h_flex()
                .h(px(24.))
                .rounded(px(6.))
                .bg(cx.theme().secondary)
                .pl(px(10.))
                .pr(px(6.))
                .gap(px(4.))
                .max_w(px(288.))
                .child(
                    text(13., 400, cx.theme().foreground, shown)
                        .min_w_0()
                        .truncate(),
                )
                .child(arrows),
            cx,
        )
    }
}
fn options() -> gpui::Div {
    h_flex().flex_wrap().gap(px(6.)).px(px(16.)).pb(px(12.))
}
const NOTICES: [(Show, &str); 4] = [
    (Show::BannerAndSound, "Banner and sound"),
    (Show::Banner, "Banner"),
    (Show::InApp, "In the app"),
    (Show::CollectQuietly, "Collect quietly"),
];

impl Page {
    fn option(
        &self,
        id: (&'static str, usize),
        name: &'static str,
        chosen: bool,
        change: impl Fn(&mut Attention) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let kind = if chosen {
            ButtonKind::Secondary
        } else {
            ButtonKind::PlainForeground
        };
        let title = if chosen {
            format!("✓ {name}")
        } else {
            name.into()
        };
        div()
            .debug_selector(move || format!("{}-{}", id.0, id.1))
            .child(
                ui::button(id, title, kind, ButtonHeight::Small, self.state(cx), cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if this.locked(cx) {
                            return;
                        }
                        change(&mut this.draft);
                        cx.notify();
                    }),
                ),
            )
    }

    fn hours(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let days = &self.draft.working_hours.days;
        let mut choices = options()
            .pt(px(16.))
            .debug_selector(|| "attention-Hours".into());
        for (i, (day, name)) in Weekday::ALL.into_iter().zip(form::DAYS).enumerate() {
            let selected = days.contains(&day);
            choices = choices.child(
                ui::button(
                    ("weekday", i),
                    name,
                    if selected {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    },
                    ButtonHeight::Regular,
                    self.state(cx),
                    cx,
                )
                .debug_selector(move || format!("weekday-{i}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.locked(cx) {
                        form::toggle(&mut this.draft.working_hours.days, day);
                        this.draft.working_hours.days.sort();
                        cx.notify();
                    }
                })),
            );
        }
        let mut rows = group(cx).child(choices).child(
            options()
                .gap(px(10.))
                .child(caption("From", cx))
                .child(self.input(From, window, cx))
                .child(caption("to", cx))
                .child(self.input(To, window, cx)),
        );
        let quiet = self.draft.outside_hours == OutsideHours::CollectQuietly;
        let outside = if quiet { "Collect quietly" } else { "As usual" };
        rows = rows.child(
            group_row(false, cx)
                .child(label("Outside working hours", cx))
                .child(self.selector(Panel::Outside, outside.into(), cx)),
        );
        if self.panel == Some(Panel::Outside) {
            rows = rows.child(
                options()
                    .child(self.option(
                        ("outside", 0),
                        "Collect quietly",
                        quiet,
                        |a| a.outside_hours = OutsideHours::CollectQuietly,
                        cx,
                    ))
                    .child(self.option(
                        ("outside", 1),
                        "As usual",
                        !quiet,
                        |a| a.outside_hours = OutsideHours::AsUsual,
                        cx,
                    )),
            );
        }
        rows
    }

    fn rule(
        &self,
        panel: Panel,
        title: &'static str,
        detail: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.trigger(
            panel,
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .rounded(px(4.))
                .child(text(13., 400, cx.theme().foreground, title))
                .child(caption(detail, cx).truncate()),
            cx,
        )
    }

    fn focus_group(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let length = form::duration(&self.value(Length, cx));
        let mut rows = group(cx).child(
            group_row(true, cx)
                .child(label("Default length", cx))
                .child(self.selector(Panel::Duration, length, cx)),
        );
        if self.panel == Some(Panel::Duration) {
            rows = rows.child(
                options()
                    .child(caption("Minutes", cx))
                    .child(self.input(Length, window, cx)),
            );
        }
        let levels = &self.draft.focus.alerts.severities;
        let title = if levels.contains(&Severity::High)
            && levels.contains(&Severity::Critical)
            && levels.len() == 2
        {
            "Let high-severity alerts through"
        } else {
            "Let alerts through"
        };
        rows = rows.child(
            group_row(false, cx)
                .child(self.rule(Panel::Alerts, title, form::alerts(levels), cx))
                .child(self.switch("alerts-on", |a| &mut a.focus.alerts.on, window, cx)),
        );
        if self.panel == Some(Panel::Alerts) {
            let mut choices = options();
            for (i, (s, name)) in form::LEVELS.into_iter().enumerate() {
                choices = choices.child(self.option(
                    ("severity", i),
                    name,
                    self.draft.focus.alerts.severities.contains(&s),
                    move |a| form::toggle(&mut a.focus.alerts.severities, s),
                    cx,
                ));
            }
            rows = rows.child(choices);
        }
        rows = rows.child(
            group_row(false, cx)
                .child(self.rule(
                    Panel::People,
                    "Let direct messages through",
                    people::names(&self.draft.focus.people.people),
                    cx,
                ))
                .child(self.switch("people-on", |a| &mut a.focus.people.on, window, cx)),
        );
        if self.panel == Some(Panel::People) {
            rows = rows.child(self.picker(window, cx));
        }
        rows.child(
            group_row(false, cx)
                .child(label("Let promises due today through", cx))
                .child(self.switch("promises", |a| &mut a.focus.promises_due, window, cx)),
        )
    }

    fn notifications(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        type Notice = fn(&mut NotificationSettings) -> &mut Show;
        let notices: [(&str, &str, Notice); 4] = [
            ("Decisions", "A decision waits for you", |n| {
                &mut n.decisions
            }),
            ("Asks", "An agent asks a question or a permission", |n| {
                &mut n.asks
            }),
            ("Actions", "An action is sent or fails", |n| &mut n.actions),
            ("Health", "A bridge falls behind or fails", |n| {
                &mut n.bridge_health
            }),
        ];
        let muted = cx.theme().muted_foreground;
        let mut rows = group(cx).child(
            group_row(true, cx)
                .gap(px(4.))
                .child(text(12., 500, muted, "When").flex_1())
                .children(NOTICES.map(|(_, title)| {
                    text(12., 500, muted, title)
                        .text_center()
                        .w(gpui::relative(0.157))
                })),
        );
        for (id, title, setting) in notices {
            let selected = *setting(&mut self.draft.notifications);
            let mut row = group_row(false, cx)
                .gap(px(4.))
                .id(gpui::SharedString::from(format!("attention-{id}")))
                .debug_selector(move || format!("attention-{id}"))
                .child(label(title, cx))
                .when(!self.locked(cx), |r| {
                    r.focusable()
                        .tab_stop(true)
                        .focus_ring(cx)
                        .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
                            if this.locked(cx) || e.keystroke.modifiers != Default::default() {
                                return;
                            }
                            let choice = setting(&mut this.draft.notifications);
                            let Some(index) = NOTICES.iter().position(|(show, _)| show == choice)
                            else {
                                return;
                            };
                            let next = match e.keystroke.key.as_str() {
                                "left" => index.saturating_sub(1),
                                "right" => (index + 1).min(NOTICES.len() - 1),
                                _ => return,
                            };
                            *choice = NOTICES[next].0;
                            cx.stop_propagation();
                            cx.notify();
                        }))
                });
            for (i, (show, _)) in NOTICES.into_iter().enumerate() {
                row = row.child(
                    h_flex()
                        .id(("notice", i))
                        .debug_selector(move || format!("notice-{id}-{i}"))
                        .w(gpui::relative(0.157))
                        .h(px(30.))
                        .rounded(px(6.))
                        .justify_center()
                        .child(ui::radio_mark(show == selected, cx))
                        .when(!self.locked(cx), |d| {
                            d.cursor_pointer()
                                .hover(|s| s.bg(cx.theme().list_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.locked(cx) {
                                        *setting(&mut this.draft.notifications) = show;
                                        cx.notify();
                                    }
                                }))
                        }),
                );
            }
            rows = rows.child(row);
        }
        rows
    }
    fn footer(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let checked = self.checked(cx);
        let dirty = checked.as_ref().ok() != self.saved.as_ref();
        if !dirty && !self.conflict && self.error.is_none() {
            return None;
        }
        let note = if self.conflict {
            self.error
                .or(Some("Changed elsewhere. Reload discards your edits."))
        } else if !can(Capability::Decide, cx) {
            Some("Saving is unavailable on this connection.")
        } else {
            checked.as_ref().err().copied().or(self.error)
        };
        let save = if self.pending == Pending::Save {
            ButtonState::Busy
        } else if !dirty || checked.is_err() || self.conflict {
            ButtonState::Disabled
        } else {
            self.state(cx)
        };
        let reload = self.conflict;
        let other = if self.pending == Pending::Idle && (!reload || can(Capability::Read, cx)) {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let mut buttons = h_flex().justify_end().gap(px(8.)).flex_none();
        buttons = buttons.child(
            div().debug_selector(|| "attention-revert".into()).child(
                ui::button(
                    "attention-revert",
                    if reload { "Reload" } else { "Revert" },
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    other,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.pending != Pending::Idle {
                        return;
                    }
                    if reload {
                        this.load(window, cx)
                    } else if let Some(a) = this.saved.clone() {
                        this.install(a, window, cx);
                    }
                })),
            ),
        );
        buttons = buttons.child(
            div().debug_selector(|| "attention-save".into()).child(
                ui::button(
                    "attention-save",
                    "Save",
                    ButtonKind::Primary,
                    ButtonHeight::Regular,
                    save,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            ),
        );
        Some(
            div()
                .flex_none()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    column().py(px(12.)).child(
                        h_flex()
                            .gap(px(12.))
                            .child(
                                text(
                                    12.,
                                    400,
                                    States::current(cx).failed.foreground.0,
                                    note.unwrap_or(""),
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(buttons),
                    ),
                ),
        )
    }
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "attention-page".into());
        if self.saved.is_none() {
            let note = if self.pending == Pending::Read {
                "Loading Attention settings…"
            } else {
                self.error
                    .unwrap_or("Settings show once Armageddon is running.")
            };
            return root.child(column().pt(px(12.)).child(
                h_flex().gap(px(12.)).child(caption(note, cx)).when(
                    self.pending == Pending::Idle && can(Capability::Read, cx),
                    |s| {
                        s.child(
                            ui::button(
                                "retry-attention",
                                "Retry",
                                ButtonKind::Secondary,
                                ButtonHeight::Regular,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
                        )
                    },
                ),
            ));
        }
        let mut body = column().pt(px(12.)).pb(px(32.)).flex_none();
        for (title, rows) in [
            ("Notifications", self.notifications(cx)),
            ("Working hours", self.hours(window, cx)),
            ("Focus", self.focus_group(window, cx)),
        ] {
            body = body
                .child(
                    text(15., 600, cx.theme().foreground, title)
                        .when(title != "Notifications", |s| s.mt(px(28.)))
                        .mb(px(8.)),
                )
                .when(title == "Focus", |section| {
                    let keys = if cfg!(target_os = "macos") { "⌘⇧F" } else { "Ctrl+Shift+F" };
                    section.child(caption(format!("Focus collects notifications quietly, with the exceptions below. Open Focus with {keys}."), cx).mb(px(12.)))
                })
                .child(self.reveal((title, 0), rows, cx));
        }
        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("attention-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(body),
                )
                .vertical_scrollbar(&self.scroll),
        )
        .children(self.footer(cx))
    }
}
