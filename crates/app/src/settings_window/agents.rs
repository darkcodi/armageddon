//! Settings → Agents. The daemon supplies the entire form and its revision.
//! Keep inputs in the window across navigation. Only Save writes them.

mod form;
#[cfg(test)]
mod tests;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::agents::settings::{
    AgentSettings, GetAgentSettings, PutAgentSettings,
};
use armageddon_proto::local_api::{ApiErrorCode, Capability};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState},
    v_flex,
};
use std::collections::{BTreeSet, HashMap};

use super::bridge_pages::{group, group_row};
use crate::api::{client::CallError, store::Store};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, Choice, ChoiceAt, FieldLook, text};
use form::Field::{self, *};

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Read,
    Save,
}

#[derive(Default)]
pub(super) struct Agents {
    saved: Option<AgentSettings>,
    inputs: HashMap<Field, Entity<InputState>>,
    ask: BTreeSet<BridgeId>,
    switches: HashMap<BridgeId, FocusHandle>,
    scroll: ScrollHandle,
    online: bool,
    pending: Pending,
    conflict: bool,
    error: Option<&'static str>,
    _task: Option<Task<()>>,
    subscriptions: Vec<Subscription>,
}

fn can(capability: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(capability))
}

impl Agents {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::default();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, store, window, cx| {
                let online = store.read(cx).can(Capability::Read);
                if online && !this.online {
                    this.open(window, cx);
                }
                this.online = online;
                cx.notify();
            })
            .detach();
            this.online = store.read(cx).can(Capability::Read);
            this.open(window, cx);
        }
        this
    }

    fn draft(&self, cx: &App) -> Option<Result<AgentSettings, form::Problem>> {
        let mut settings = self.saved.clone()?;
        settings.investigator_ask = self.ask.iter().cloned().collect();
        Some(form::edited(settings, |field| {
            self.inputs[&field].read(cx).value().to_string()
        }))
    }

    fn dirty(&self, cx: &App) -> bool {
        self.draft(cx)
            .is_some_and(|d| d.as_ref().ok() != self.saved.as_ref())
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty(cx) && !self.conflict {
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
        let answer = store.update(cx, |s, _| s.call(&GetAgentSettings {}));
        self.request(Pending::Read, answer, window, cx);
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.pending != Pending::Idle || self.conflict || !can(Capability::Decide, cx) {
            return;
        }
        let Some(Ok(settings)) = self.draft(cx) else {
            return;
        };
        if Some(&settings) == self.saved.as_ref() {
            return;
        }
        let put = PutAgentSettings { settings };
        if put.check().is_err() {
            return;
        }
        let answer = store.update(cx, |s, _| s.call(&put));
        self.request(Pending::Save, answer, window, cx);
    }

    fn request(
        &mut self,
        kind: Pending,
        answer: impl Future<Output = Result<AgentSettings, CallError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending = kind;
        self.error = None;
        for field in self.inputs.values() {
            field.update(cx, |s, cx| s.set_disabled(true, cx));
        }
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                let saving = this.pending == Pending::Save;
                this.pending = Pending::Idle;
                for field in this.inputs.values() {
                    field.update(cx, |s, cx| s.set_disabled(false, cx));
                }
                match answer {
                    Ok(settings) if form::supported(&settings) => {
                        this.install(settings, window, cx)
                    }
                    Ok(_) => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("This version can’t edit the returned roles or limits.")
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => {
                        this.conflict = true
                    }
                    Err(_) if saving => {
                        this.error = Some("Couldn’t confirm the save. Your edits are still here.")
                    }
                    Err(_) => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("Couldn’t read agent settings. Try again.")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn install(&mut self, settings: AgentSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.subscriptions.clear();
        self.inputs.clear();
        self.conflict = false;
        self.error = None;
        for (field, value) in form::fields(&settings) {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if field.budget() {
                    input = input.placeholder("No limit");
                } else if field == TriageFastLaneCooldown {
                    input = input.placeholder("Off");
                }
                input.set_value(value, window, cx);
                input
            });
            self.subscriptions
                .push(cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify()
                    }
                }));
            self.inputs.insert(field, input);
        }
        self.ask = settings.investigator_ask.iter().cloned().collect();
        self.saved = Some(settings);
        cx.notify();
    }
}

fn column() -> gpui::Div {
    v_flex()
        .w_full()
        .max_w(px(super::COLUMN_WIDTH + 40.))
        .px(px(20.))
        .mx_auto()
}

fn section(title: &'static str, cx: &App) -> gpui::Div {
    text(13., 600, cx.theme().foreground, title).mb(px(8.))
}

fn caption(s: impl Into<gpui::SharedString>, cx: &App) -> gpui::Div {
    text(12., 400, cx.theme().muted_foreground, s)
}

fn sized(field: Field, narrow: bool) -> gpui::Div {
    let d = div().min_w_0();
    match field {
        Model(_) => d.flex_1(),
        AtOnce(_) => d.w(px(66.)).flex_none(),
        TriageDebounce | TriageCooldown | TriageFastLaneCooldown => d.w(px(96.)).flex_none(),
        _ if narrow => d.flex_1(),
        _ => d.w(px(116.)).flex_none(),
    }
}

impl Agents {
    fn locked(&self, cx: &App) -> bool {
        self.pending != Pending::Idle || !can(Capability::Decide, cx)
    }

    fn roles(
        &self,
        settings: &AgentSettings,
        narrow: bool,
        problem: Option<Field>,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let control = |key: Field, stacked: bool| {
            let look = FieldLook {
                disabled: self.locked(cx),
                problem: problem == Some(key),
                focused: false,
            };
            sized(key, stacked)
                .when(stacked, |d| d.child(caption(key.label(), cx).mb(px(4.))))
                .child(ui::text_field(
                    &self.inputs[&key],
                    false,
                    look,
                    None,
                    None,
                    window,
                    cx,
                ))
        };
        let head = |label: &'static str| {
            text(13., 400, cx.theme().foreground, label)
                .w(px(98.))
                .flex_none()
        };
        let mut total = group(cx);
        for key in [AtOnce(None), Day(None)] {
            let label = if key == Day(None) {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(text(13., 400, cx.theme().foreground, key.label()))
                    .child(caption("All agent runs and triage", cx))
                    .into_any_element()
            } else {
                text(13., 400, cx.theme().foreground, key.label())
                    .flex_1()
                    .into_any_element()
            };
            total = total.child(
                group_row(key == AtOnce(None), cx)
                    .child(label)
                    .child(control(key, false)),
            );
        }
        let field = |key| control(key, narrow);
        let mut rows = group(cx);
        if !narrow {
            let mut headers = h_flex()
                .px(px(16.))
                .pt(px(10.))
                .pb(px(6.))
                .gap(px(12.))
                .child(caption("Role", cx).w(px(98.)).flex_none());
            for key in [Model(0), AtOnce(Some(0)), Run(0), Day(Some(0))] {
                headers = headers.child(sized(key, false).child(caption(key.label(), cx)));
            }
            rows = rows.child(headers);
        }
        for (i, r) in settings.roles.iter().enumerate() {
            let name = form::name(r.role);
            let row =
                group_row(narrow && i == 0, cx).debug_selector(move || format!("agent-role-{i}"));
            let row = if narrow {
                row.child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(8.))
                        .child(text(13., 600, cx.theme().foreground, name))
                        .child(
                            h_flex()
                                .gap(px(10.))
                                .child(field(Model(i)))
                                .child(field(AtOnce(Some(i)))),
                        )
                        .child(
                            h_flex()
                                .gap(px(10.))
                                .child(field(Run(i)))
                                .child(field(Day(Some(i)))),
                        ),
                )
            } else {
                row.child(head(name))
                    .child(field(Model(i)))
                    .child(field(AtOnce(Some(i))))
                    .child(field(Run(i)))
                    .child(field(Day(Some(i))))
            };
            rows = rows.child(row);
        }
        v_flex()
            .child(section("All roles", cx))
            .child(total)
            .child(section("Roles", cx).mt(px(24.)))
            .child(rows)
            .child(
                caption(
                    "Set At once to 0 to turn off a role. Leave a budget blank for no limit.",
                    cx,
                )
                .mt(px(8.)),
            )
    }

    fn triage_timing(
        &self,
        problem: Option<Field>,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let mut rows = group(cx);
        let items = [
            (
                TriageDebounce,
                "Debounce (seconds)",
                "Wait for related events before triaging",
                "agent-triage-debounce",
            ),
            (
                TriageCooldown,
                "Cooldown (seconds)",
                "Minimum time between triage runs",
                "agent-triage-cooldown",
            ),
            (
                TriageFastLaneCooldown,
                "Fast lane cooldown (seconds)",
                "Shorter cooldown for DMs and mentions; leave blank to turn off",
                "agent-triage-fast-lane",
            ),
        ];
        for (i, (key, title, help, selector)) in items.into_iter().enumerate() {
            let look = FieldLook {
                disabled: self.locked(cx),
                problem: problem == Some(key),
                focused: false,
            };
            rows = rows.child(
                group_row(i == 0, cx)
                    .debug_selector(move || selector.into())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(text(13., 400, cx.theme().foreground, title))
                            .child(caption(help, cx)),
                    )
                    .child(sized(key, false).child(ui::text_field(
                        &self.inputs[&key],
                        false,
                        look,
                        None,
                        None,
                        window,
                        cx,
                    ))),
            );
        }
        v_flex()
            .mt(px(24.))
            .child(section("Triage timing", cx))
            .child(rows)
    }

    fn permissions(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let mut bridges = Store::global(cx)
            .map(|s| {
                s.read(cx)
                    .bridges()
                    .iter()
                    .map(|b| (b.id.clone(), b.name.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut ids: BTreeSet<_> = bridges.iter().map(|(id, _)| id.clone()).collect();
        // Don't silently revoke a choice while the bridge list is still arriving.
        if let Some(saved) = &self.saved {
            for id in saved.investigator_ask.iter().chain(&self.ask) {
                if ids.insert(id.clone()) {
                    bridges.push((id.clone(), id.to_string()));
                }
            }
        }
        self.switches.retain(|id, _| ids.contains(id));
        let mut names = HashMap::new();
        for (_, label) in &bridges {
            *names.entry(label.clone()).or_insert(0usize) += 1;
        }
        let mut section = v_flex()
            .mt(px(24.))
            .child(section("Investigator permissions", cx))
            .child(
                caption(
                    "Ask before reading or searching a bridge when its switch is on.",
                    cx,
                )
                .mb(px(8.)),
            );
        if bridges.is_empty() {
            return section;
        }
        let mut rows = group(cx);
        let choice = if self.locked(cx) {
            Choice::Disabled
        } else {
            Choice::Ready
        };
        for (i, (id, label)) in bridges.into_iter().enumerate() {
            let label = if names[&label] > 1 || label.trim().is_empty() {
                id.to_string()
            } else {
                label
            };
            let focus = self
                .switches
                .entry(id.clone())
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
            let on = self.ask.contains(&id);
            let at = ChoiceAt {
                on,
                choice,
                focus,
                surface: States::current(cx).surface.0,
            };
            let entity = cx.entity();
            let toggle = ui::switch(
                ("agent-ask", i),
                at,
                Box::new(move |_, cx| {
                    entity.update(cx, |this, cx| {
                        if !this.locked(cx) {
                            if !this.ask.remove(&id) {
                                this.ask.insert(id.clone());
                            }
                            cx.notify();
                        }
                    })
                }),
                window,
                cx,
            );
            rows = rows.child(
                group_row(i == 0, cx)
                    .child(
                        text(13., 400, cx.theme().foreground, label)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("agent-ask-{i}"))
                            .child(toggle),
                    ),
            );
        }
        section = section.child(rows);
        section
    }

    fn footer(
        &self,
        draft: &Result<AgentSettings, form::Problem>,
        narrow: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let dirty = draft.as_ref().ok() != self.saved.as_ref();
        let state = if self.pending == Pending::Save {
            ButtonState::Busy
        } else if !self.locked(cx) && dirty && !self.conflict && draft.is_ok() {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let message = if let Err(p) = draft
            && !self.conflict
        {
            Some(p.message.clone())
        } else if let Some(error) = self.error {
            Some(error.to_owned())
        } else if self.conflict {
            Some(
                "Settings changed elsewhere. Reload to discard your edits and see the latest."
                    .into(),
            )
        } else if !can(Capability::Decide, cx) {
            Some("Saving is unavailable on this connection.".into())
        } else {
            draft.as_ref().ok().and_then(form::warning)
        };
        let note = if let Some(message) = message {
            text(12., 400, States::current(cx).failed.foreground.0, message)
        } else {
            caption("New runs use these models and limits.", cx)
        };
        let reload = self.conflict;
        let other = if self.pending == Pending::Idle
            && if reload {
                can(Capability::Read, cx)
            } else {
                dirty
            } {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let buttons = h_flex()
            .gap(px(8.))
            .flex_none()
            .justify_end()
            .child(
                div()
                    .debug_selector(|| "agent-settings-revert".into())
                    .child(
                        ui::button(
                            "agent-settings-revert",
                            if reload { "Reload" } else { "Revert" },
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            other,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this.pending != Pending::Idle {
                                    return;
                                }
                                if reload {
                                    this.load(window, cx)
                                } else if let Some(saved) = this.saved.clone() {
                                    this.install(saved, window, cx)
                                }
                            },
                        )),
                    ),
            )
            .child(
                div().debug_selector(|| "agent-settings-save".into()).child(
                    ui::button(
                        "agent-settings-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        state,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            );
        let row = if narrow {
            v_flex().child(note)
        } else {
            h_flex().child(note.flex_1().min_w_0())
        };
        div()
            .flex_none()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(column().py(px(12.)).child(row.gap(px(12.)).child(buttons)))
    }
}

impl Render for Agents {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "agent-settings-page".into());
        let Some(draft) = self.draft(cx) else {
            let message = if self.pending == Pending::Read {
                "Loading agent settings…"
            } else {
                self.error
                    .unwrap_or("Settings show once Armageddon is running.")
            };
            return root.child(column().pt(px(16.)).child(
                h_flex().gap(px(12.)).child(caption(message, cx)).when(
                    self.pending == Pending::Idle && can(Capability::Read, cx),
                    |row| {
                        row.child(
                            ui::button(
                                "agent-settings-retry",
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
        };
        let narrow = f32::from(window.viewport_size().width)
            < super::SIDEBAR_WIDTH + super::COLUMN_WIDTH + 40.;
        let mut content = column().pt(px(12.)).pb(px(28.)).flex_none();
        if let Some(saved) = &self.saved {
            let problem = draft.as_ref().err().map(|e| e.field);
            content = content
                .child(self.roles(saved, narrow, problem, window, cx))
                .child(self.triage_timing(problem, window, cx));
        }
        content = content.child(self.permissions(window, cx));
        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("agent-settings-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(content),
                )
                .vertical_scrollbar(&self.scroll),
        )
        .child(self.footer(&draft, narrow, cx))
    }
}
