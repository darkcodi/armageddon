//! Settings → Agents (v0.3.0): Categorizer (model, timing, notes), Workstream Lead, Subagents,
//! and global Totals. The daemon supplies the entire form and its revision; only Save writes it.

mod form;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use armageddon_proto::local_api::agents::settings::{
    AgentSettings, GetAgentSettings, PutAgentSettings,
};
use armageddon_proto::local_api::{ApiErrorCode, Capability};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};

use super::bridge_pages::{group, group_row};
use crate::api::{client::CallError, store::Store};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, FieldLook, StyledExt as _, text};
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
    notes: Option<Entity<TextareaState>>,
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
        let settings = self.saved.clone()?;
        let notes = self
            .notes
            .as_ref()
            .map(|n| n.read(cx).value().to_string())
            .unwrap_or_else(|| settings.categorizer.notes.clone());
        Some(form::edited(
            settings,
            |field| {
                self.inputs
                    .get(&field)
                    .map(|i| i.read(cx).value().to_string())
                    .unwrap_or_default()
            },
            notes,
        ))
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

    fn set_disabled(&self, disabled: bool, cx: &mut App) {
        for field in self.inputs.values() {
            field.update(cx, |s, cx| s.set_disabled(disabled, cx));
        }
        if let Some(notes) = &self.notes {
            notes.update(cx, |s, cx| s.set_disabled(disabled, cx));
        }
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
        self.set_disabled(true, cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                let saving = this.pending == Pending::Save;
                this.pending = Pending::Idle;
                this.set_disabled(false, cx);
                match answer {
                    Ok(settings) if form::supported(&settings) => {
                        this.install(settings, window, cx)
                    }
                    Ok(_) => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("This version can’t edit the returned agent limits.")
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => {
                        this.conflict = true
                    }
                    Err(_) if saving => {
                        this.error = Some("Couldn’t confirm the save. Your edits are still here.")
                    }
                    Err(_) => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("Couldn’t load agent settings.")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn install(&mut self, settings: AgentSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.conflict = false;
        self.error = None;
        self.inputs.clear();
        self.subscriptions.clear();
        for (field, value) in form::fields(&settings) {
            let placeholder = match field {
                TriageFastLaneCooldown => "Off",
                LeadRun | LeadDay | SubagentRun | SubagentDay | TotalDay => "No limit",
                _ => "",
            };
            let input = cx.new(|cx| {
                let mut i = InputState::new(window, cx);
                if !placeholder.is_empty() {
                    i = i.placeholder(placeholder);
                }
                i.set_value(value, window, cx);
                i
            });
            self.subscriptions
                .push(cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
            self.inputs.insert(field, input);
        }
        let notes_value = settings.categorizer.notes.clone();
        let notes = cx.new(|cx| {
            let mut area = TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("Optional instructions appended to the Categorizer prompt…");
            area.set_value(notes_value, window, cx);
            area
        });
        self.subscriptions
            .push(cx.subscribe(&notes, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        self.notes = Some(notes);
        self.saved = Some(settings);
    }

    #[allow(clippy::too_many_arguments)]
    fn field_row(
        &self,
        first: bool,
        field: Field,
        label: &'static str,
        hint: Option<&'static str>,
        problem: Option<Field>,
        disabled: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let input = &self.inputs[&field];
        let look = FieldLook {
            disabled,
            problem: problem == Some(field),
            focused: false,
        };
        group_row(first, cx)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(text(13., 500, cx.theme().foreground, label))
                    .when_some(hint, |el, h| {
                        el.child(text(12., 400, cx.theme().muted_foreground, h))
                    }),
            )
            .child(
                div()
                    .w(px(180.))
                    .flex_none()
                    .child(ui::text_field(input, false, look, None, None, window, cx)),
            )
    }
}

impl Render for Agents {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "agents-settings-page".into());

        let Some(saved) = &self.saved else {
            let msg = if self.pending == Pending::Read {
                "Loading agent settings…"
            } else {
                self.error
                    .unwrap_or("Agent settings show once Armageddon is running.")
            };
            return root.child(
                v_flex()
                    .w_full()
                    .max_w(px(super::COLUMN_WIDTH + 64.))
                    .px(px(32.))
                    .mx_auto()
                    .pt(px(16.))
                    .child(text(12., 400, cx.theme().muted_foreground, msg)),
            );
        };

        let disabled = self.pending != Pending::Idle || !can(Capability::Decide, cx);
        let Some(draft) = self.draft(cx) else {
            return root;
        };
        let problem_field = draft.as_ref().err().and_then(|p| p.field);
        let warning = draft.as_ref().ok().and_then(form::warning);
        let dirty = draft.as_ref().ok() != Some(saved);
        let states = States::current(cx);
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;

        let categorizer_group = {
            let mut g = group(cx)
                .child(self.field_row(
                    true,
                    CategorizerModel,
                    "Model",
                    Some("Model used by the persistent Categorizer."),
                    problem_field,
                    disabled,
                    window,
                    cx,
                ))
                .child(self.field_row(
                    false,
                    TriageDebounce,
                    "Wait before sorting a batch (seconds)",
                    Some("Wait window before categorizing a batch of events."),
                    problem_field,
                    disabled,
                    window,
                    cx,
                ))
                .child(self.field_row(
                    false,
                    TriageCooldown,
                    "Cooldown (s)",
                    Some("Minimum seconds between routine Categorizer runs."),
                    problem_field,
                    disabled,
                    window,
                    cx,
                ))
                .child(self.field_row(
                    false,
                    TriageFastLaneCooldown,
                    "Fast lane cooldown (s)",
                    Some("Shorter cooldown for urgent events (blank disables)."),
                    problem_field,
                    disabled,
                    window,
                    cx,
                ));
            if let Some(notes) = &self.notes {
                let look = FieldLook {
                    disabled,
                    problem: draft.as_ref().is_err_and(|p| p.field.is_none()),
                    focused: notes.focus_handle(cx).is_focused(window),
                };
                g = g.child(
                    v_flex()
                        .w_full()
                        .border_t_1()
                        .border_color(states.border_subtle.0)
                        .px(px(14.))
                        .py(px(12.))
                        .gap(px(6.))
                        .child(text(13., 500, fg, "Categorization notes"))
                        .child(text(
                            12.,
                            400,
                            muted,
                            "Guide how incoming events are grouped into proposed workstreams.",
                        ))
                        .child(
                            ui::field_box(look, cx)
                                .debug_selector(|| "categorizer-notes".into())
                                .min_h(px(108.))
                                .items_start()
                                .py(px(6.))
                                .child(
                                    div().typed().min_w_0().flex_1().child(
                                        Textarea::new(notes)
                                            .appearance(false)
                                            .disabled(disabled)
                                            .px_0()
                                            .py_0()
                                            .text_size(px(13.))
                                            .line_height(px(20.)),
                                    ),
                                ),
                        ),
                );
            }
            g
        };

        let lead_group = group(cx)
            .child(self.field_row(
                true,
                LeadModel,
                "Default model",
                Some("Default model for persistent workstream Lead sessions."),
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                LeadRun,
                "Per run ($)",
                None,
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                LeadDay,
                "Daily spend cap ($)",
                None,
                problem_field,
                disabled,
                window,
                cx,
            ));

        let subagent_group = group(cx)
            .child(self.field_row(
                true,
                SubagentModel,
                "Default model",
                Some("Default model for spawned subagent sessions."),
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                SubagentAtOnce,
                "Max concurrent",
                Some("0 disables spawning subagents."),
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                SubagentRun,
                "Per run ($)",
                None,
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                SubagentDay,
                "Daily spend cap ($)",
                None,
                problem_field,
                disabled,
                window,
                cx,
            ));

        let total_group = group(cx)
            .child(self.field_row(
                true,
                TotalAtOnce,
                "Max concurrent",
                Some("Global cap across Categorizer, Leads, and subagents."),
                problem_field,
                disabled,
                window,
                cx,
            ))
            .child(self.field_row(
                false,
                TotalDay,
                "Daily spend cap ($)",
                Some("Combined daily spend cap."),
                problem_field,
                disabled,
                window,
                cx,
            ));

        let save_state = if self.pending == Pending::Save {
            ButtonState::Busy
        } else if !disabled && !self.conflict && dirty && draft.is_ok() {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };

        let content = v_flex()
            .w_full()
            .max_w(px(super::COLUMN_WIDTH + 64.))
            .px(px(32.))
            .mx_auto()
            .pt(px(12.))
            .pb(px(56.))
            .gap(px(28.))
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(15., 600, fg, "Categorizer"))
                    .child(text(
                        13.,
                        400,
                        muted,
                        "Sorts new events into workstreams or proposes new ones.",
                    ))
                    .child(categorizer_group),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(15., 600, fg, "Workstream Lead"))
                    .child(text(
                        13.,
                        400,
                        muted,
                        "One Lead for each workstream. It sleeps when idle.",
                    ))
                    .child(lead_group),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(15., 600, fg, "Subagents"))
                    .child(subagent_group),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(15., 600, fg, "Totals"))
                    .child(total_group),
            )
            .when(self.conflict, |el| {
                el.child(
                    h_flex()
                        .gap(px(12.))
                        .items_center()
                        .child(text(
                            12.,
                            400,
                            states.failed.foreground.0,
                            "Settings changed elsewhere. Reload to continue.",
                        ))
                        .child(
                            ui::button(
                                "agents-reload",
                                "Reload",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.conflict = false;
                                    this.load(window, cx);
                                },
                            )),
                        ),
                )
            })
            .when_some(self.error, |el, msg| {
                el.child(text(12., 400, states.failed.foreground.0, msg))
            })
            .when_some(draft.as_ref().err(), |el, p| {
                el.child(text(
                    12.,
                    400,
                    states.failed.foreground.0,
                    p.message.clone(),
                ))
            })
            .when_some(warning, |el, w| {
                el.child(text(12., 400, states.degraded.foreground.0, w))
            })
            .child(
                h_flex().justify_end().child(
                    ui::button(
                        "agents-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        save_state,
                        cx,
                    )
                    .debug_selector(|| "agents-save".into())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            );

        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("agents-settings-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(content),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}
