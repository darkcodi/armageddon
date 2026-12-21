//! Settings → Playbooks.
//! Plain-English playbooks with a single unified `Prompt`, explicit Permissions / Autonomy
//! (`Propose only` | `Auto read subagents` | `Auto write subagents`), optional model, per-playbook
//! rate/spend budgets, and starter presets.

mod form;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use armageddon_proto::local_api::playbooks::{
    DeletePlaybook, ListPlaybooks, Playbook, PlaybookAutonomy, PlaybookList, PlaybookPreset,
    UpdatePlaybook,
};
use armageddon_proto::local_api::{Capability, PlaybookId};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};

use super::bridge_pages::{group, group_row};
use crate::agents::words as agent_words;
use crate::api::store::Store;
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, Choice, ChoiceAt, FieldLook, StyledExt as _, text,
};
use form::{DraftValues, Field, FormProblem};

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Loading,
    Saving,
}

struct Editor {
    editing: Option<PlaybookId>,
    preset: Option<String>,
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    autonomy: PlaybookAutonomy,
    autonomy_focus: FocusHandle,
    model: Entity<InputState>,
    max_runs_per_hour: Entity<InputState>,
    max_open_per_subject: Entity<InputState>,
    per_run_dollars: Entity<InputState>,
    enabled: bool,
    enabled_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Editor {
    fn new(
        editing: Option<PlaybookId>,
        values: DraftValues,
        window: &mut Window,
        cx: &mut Context<Playbooks>,
    ) -> Self {
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("e.g. Reply drafting");
            input.set_value(values.name, window, cx);
            input
        });
        let prompt = cx.new(|cx| {
            let mut area = TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("Describe when to act and what to do");
            area.set_value(values.prompt, window, cx);
            area
        });
        let model = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Default");
            input.set_value(values.model, window, cx);
            input
        });
        let max_runs_per_hour = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(values.max_runs_per_hour, window, cx);
            input
        });
        let max_open_per_subject = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(values.max_open_per_subject, window, cx);
            input
        });
        let per_run_dollars = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("No limit");
            input.set_value(values.per_run_dollars, window, cx);
            input
        });

        let mut subs = Vec::new();
        for input in [
            &name,
            &model,
            &max_runs_per_hour,
            &max_open_per_subject,
            &per_run_dollars,
        ] {
            subs.push(cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(&prompt, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));

        Self {
            editing,
            preset: values.preset,
            name,
            prompt,
            autonomy: values.autonomy,
            autonomy_focus: cx.focus_handle().tab_stop(true),
            model,
            max_runs_per_hour,
            max_open_per_subject,
            per_run_dollars,
            enabled: values.enabled,
            enabled_focus: cx.focus_handle().tab_stop(true),
            _subs: subs,
        }
    }

    fn values(&self, cx: &App) -> DraftValues {
        DraftValues {
            name: self.name.read(cx).value().to_string(),
            prompt: self.prompt.read(cx).value().to_string(),
            autonomy: self.autonomy,
            model: self.model.read(cx).value().to_string(),
            max_runs_per_hour: self.max_runs_per_hour.read(cx).value().to_string(),
            max_open_per_subject: self.max_open_per_subject.read(cx).value().to_string(),
            per_run_dollars: self.per_run_dollars.read(cx).value().to_string(),
            enabled: self.enabled,
            preset: self.preset.clone(),
        }
    }

    fn set_disabled(&self, disabled: bool, cx: &mut App) {
        for input in [
            &self.name,
            &self.model,
            &self.max_runs_per_hour,
            &self.max_open_per_subject,
            &self.per_run_dollars,
        ] {
            input.update(cx, |s, cx| s.set_disabled(disabled, cx));
        }
        self.prompt.update(cx, |s, cx| s.set_disabled(disabled, cx));
    }
}

#[derive(Default)]
pub(super) struct Playbooks {
    list: Option<PlaybookList>,
    editor: Option<Editor>,
    switches: HashMap<PlaybookId, FocusHandle>,
    scroll: ScrollHandle,
    online: bool,
    pending: Pending,
    error: Option<String>,
    _task: Option<Task<()>>,
}

fn can(capability: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(capability))
}

impl Playbooks {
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

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_none() {
            self.load(window, cx);
        }
    }

    fn locked(&self, cx: &App) -> bool {
        self.pending != Pending::Idle || !can(Capability::Decide, cx)
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.pending != Pending::Idle || !can(Capability::Read, cx) {
            return;
        }
        self.pending = Pending::Loading;
        self.error = None;
        let call = store.update(cx, |s, _| s.call(&ListPlaybooks {}));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(list) => {
                        this.list = Some(list);
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        self.error = None;
        self.editor = Some(Editor::new(None, DraftValues::default(), window, cx));
        cx.notify();
    }

    fn start_preset(
        &mut self,
        preset: PlaybookPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked(cx) {
            return;
        }
        self.error = None;
        self.editor = Some(Editor::new(
            None,
            DraftValues::from_preset(&preset),
            window,
            cx,
        ));
        cx.notify();
    }

    fn start_edit(&mut self, playbook: &Playbook, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        self.error = None;
        self.editor = Some(Editor::new(
            Some(playbook.id.clone()),
            DraftValues::from_playbook(playbook),
            window,
            cx,
        ));
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if self.pending != Pending::Idle {
            return;
        }
        self.editor = None;
        self.error = None;
        cx.notify();
    }

    fn validate_editor(&self, cx: &App) -> Option<Result<(), FormProblem>> {
        let editor = self.editor.as_ref()?;
        let values = editor.values(cx);
        let res = match &editor.editing {
            Some(id) => form::to_update(id.clone(), &values).map(|_| ()),
            None => form::to_create(&values).map(|_| ()),
        };
        Some(res)
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) {
            return;
        }
        let Some(editor) = &self.editor else {
            return;
        };
        let values = editor.values(cx);
        let editing = editor.editing.clone();
        let req = match editing {
            Some(id) => match form::to_update(id, &values) {
                Ok(update) => futures::future::Either::Right(update),
                Err(_) => return,
            },
            None => match form::to_create(&values) {
                Ok(create) => futures::future::Either::Left(create),
                Err(_) => return,
            },
        };
        self.pending = Pending::Saving;
        self.error = None;
        editor.set_disabled(true, cx);
        let call = match req {
            futures::future::Either::Left(create) => {
                futures::future::Either::Left(store.update(cx, |s, _| s.call(&create)))
            }
            futures::future::Either::Right(update) => {
                futures::future::Either::Right(store.update(cx, |s, _| s.call(&update)))
            }
        };
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = match call {
                futures::future::Either::Left(f) => f.await,
                futures::future::Either::Right(f) => f.await,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = Pending::Idle;
                if let Some(ed) = &this.editor {
                    ed.set_disabled(false, cx);
                }
                match reply {
                    Ok(saved) => {
                        if let Some(list) = &mut this.list {
                            if let Some(slot) = list.playbooks.iter_mut().find(|p| p.id == saved.id)
                            {
                                *slot = saved;
                            } else {
                                list.playbooks.push(saved);
                            }
                        }
                        this.editor = None;
                        this.error = None;
                        this.load(window, cx);
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_enabled(&mut self, pb: Playbook, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) {
            return;
        }
        let req = UpdatePlaybook {
            id: pb.id.clone(),
            name: pb.name,
            enabled: !pb.enabled,
            prompt: pb.prompt,
            autonomy: pb.autonomy,
            model: pb.model,
            budget: pb.budget,
        };
        self.pending = Pending::Saving;
        self.error = None;
        let call = store.update(cx, |s, _| s.call(&req));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(updated) => {
                        if let Some(list) = &mut this.list
                            && let Some(slot) =
                                list.playbooks.iter_mut().find(|p| p.id == updated.id)
                        {
                            *slot = updated;
                        }
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn delete(&mut self, id: PlaybookId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) {
            return;
        }
        self.pending = Pending::Saving;
        self.error = None;
        let call = store.update(cx, |s, _| s.call(&DeletePlaybook { id: id.clone() }));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(_) => {
                        if let Some(list) = &mut this.list {
                            list.playbooks.retain(|p| p.id != id);
                        }
                        if this
                            .editor
                            .as_ref()
                            .is_some_and(|e| e.editing.as_ref() == Some(&id))
                        {
                            this.editor = None;
                        }
                        this.load(window, cx);
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_editor(&self, window: &Window, cx: &Context<Self>) -> Option<gpui::Div> {
        let editor = self.editor.as_ref()?;
        let validation = self.validate_editor(cx)?;
        let problem_field = validation.as_ref().err().map(|p| p.field);
        let disabled = self.locked(cx);
        let theme = cx.theme();
        let states = States::current(cx);

        let look_for = |field: Field, focused: bool| FieldLook {
            disabled,
            problem: problem_field == Some(field),
            focused,
        };

        let title = if editor.editing.is_some() {
            "Edit playbook"
        } else {
            "New playbook"
        };

        let enabled_switch = {
            let entity = cx.entity();
            ui::switch(
                "playbook-editor-enabled",
                ChoiceAt {
                    on: editor.enabled,
                    choice: if disabled {
                        Choice::Disabled
                    } else {
                        Choice::Ready
                    },
                    focus: &editor.enabled_focus,
                    surface: states.surface.0,
                },
                Box::new(move |_, cx| {
                    entity.update(cx, |this, cx| {
                        if !this.locked(cx)
                            && let Some(ed) = &mut this.editor
                        {
                            ed.enabled = !ed.enabled;
                            cx.notify();
                        }
                    });
                }),
                window,
                cx,
            )
        };

        let prompt_area = ui::field_box(
            look_for(
                Field::Prompt,
                editor.prompt.focus_handle(cx).is_focused(window),
            ),
            cx,
        )
        .debug_selector(|| "playbook-field-prompt".into())
        .min_h(px(120.))
        .items_start()
        .py(px(6.))
        .child(
            div().typed().min_w_0().flex_1().child(
                Textarea::new(&editor.prompt)
                    .appearance(false)
                    .disabled(disabled)
                    .px_0()
                    .py_0()
                    .text_size(px(13.))
                    .line_height(px(20.)),
            ),
        );

        let autonomy_choices = [
            PlaybookAutonomy::ProposeOnly,
            PlaybookAutonomy::AutonomousReadSubagents,
            PlaybookAutonomy::AutonomousWriteSubagents,
        ];
        let this_entity = cx.entity();
        let autonomy_strip = ui::segmented(
            "playbook-autonomy",
            &[
                "Propose only",
                "Auto read subagents",
                "Auto write subagents",
            ],
            autonomy_choices
                .iter()
                .position(|a| *a == editor.autonomy)
                .unwrap_or(0),
            &editor.autonomy_focus,
            move |ix, _, cx| {
                this_entity.update(cx, |this, cx| {
                    if !this.locked(cx)
                        && let Some(ed) = &mut this.editor
                    {
                        ed.autonomy = autonomy_choices[ix];
                        cx.notify();
                    }
                });
            },
            window,
            cx,
        );

        let save_state = if self.pending == Pending::Saving {
            ButtonState::Busy
        } else if !disabled && validation.is_ok() {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };

        let mut actions = h_flex().w_full().gap(px(8.)).items_center();
        if let Some(id) = editor.editing.clone() {
            actions = actions.child(
                ui::button(
                    "playbook-editor-delete",
                    "Delete",
                    ButtonKind::Plain,
                    ButtonHeight::Regular,
                    if disabled {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .debug_selector(|| "playbook-editor-delete".into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.delete(id.clone(), window, cx);
                })),
            );
        }
        actions = actions.child(
            h_flex()
                .ml_auto()
                .gap(px(8.))
                .child(
                    ui::button(
                        "playbook-cancel",
                        "Cancel",
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        if self.pending == Pending::Idle {
                            ButtonState::Ready
                        } else {
                            ButtonState::Disabled
                        },
                        cx,
                    )
                    .debug_selector(|| "playbook-cancel".into())
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                )
                .child(
                    ui::button(
                        "playbook-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        save_state,
                        cx,
                    )
                    .debug_selector(|| "playbook-save".into())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
        );

        let mut panel = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(states.surface.0)
            .p(px(16.))
            .gap(px(14.))
            .debug_selector(|| "playbook-editor".into())
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(text(14., 600, theme.foreground, title))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(caption("Enabled", cx))
                            .child(enabled_switch),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(field_label("Name", cx))
                    .child(
                        ui::text_field(
                            &editor.name,
                            false,
                            look_for(Field::Name, false),
                            None,
                            None,
                            window,
                            cx,
                        )
                        .debug_selector(|| "playbook-field-name".into()),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(field_label("Prompt", cx))
                    .child(prompt_area)
                    .child(caption(
                        "One plain-English instruction telling the Lead agent when to act and what to do.",
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(field_label("Permissions / Autonomy", cx))
                    .child(h_flex().child(autonomy_strip))
                    .child(caption(
                        "Outbound bridge actions and git push always require approval rules.",
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(field_label("Model", cx))
                            .child(
                                ui::text_field(
                                    &editor.model,
                                    false,
                                    look_for(Field::Model, false),
                                    None,
                                    None,
                                    window,
                                    cx,
                                )
                                .debug_selector(|| "playbook-field-model".into()),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(120.))
                            .flex_none()
                            .gap(px(4.))
                            .child(field_label("Max runs / hour", cx))
                            .child(
                                ui::text_field(
                                    &editor.max_runs_per_hour,
                                    false,
                                    look_for(Field::MaxRunsPerHour, false),
                                    None,
                                    None,
                                    window,
                                    cx,
                                )
                                .debug_selector(|| "playbook-field-max-runs".into()),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(132.))
                            .flex_none()
                            .gap(px(4.))
                            .child(field_label("Max open / subject", cx))
                            .child(
                                ui::text_field(
                                    &editor.max_open_per_subject,
                                    false,
                                    look_for(Field::MaxOpenPerSubject, false),
                                    None,
                                    None,
                                    window,
                                    cx,
                                )
                                .debug_selector(|| "playbook-field-max-open".into()),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(110.))
                            .flex_none()
                            .gap(px(4.))
                            .child(field_label("Max $ / run", cx))
                            .child(
                                ui::text_field(
                                    &editor.per_run_dollars,
                                    false,
                                    look_for(Field::PerRunDollars, false),
                                    None,
                                    None,
                                    window,
                                    cx,
                                )
                                .debug_selector(|| "playbook-field-per-run".into()),
                            ),
                    ),
            );

        if let Err(problem) = &validation {
            panel = panel.child(
                text(
                    12.,
                    400,
                    states.failed.foreground.0,
                    problem.message.clone(),
                )
                .debug_selector(|| "playbook-validation-error".into()),
            );
        }
        panel = panel.child(actions);
        Some(panel)
    }

    fn render_list(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let disabled = self.locked(cx);
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let playbooks = self
            .list
            .as_ref()
            .map(|l| l.playbooks.clone())
            .unwrap_or_default();
        let presets = self
            .list
            .as_ref()
            .map(|l| l.presets.clone())
            .unwrap_or_default();

        let ids: std::collections::HashSet<_> = playbooks.iter().map(|p| p.id.clone()).collect();
        self.switches.retain(|id, _| ids.contains(id));

        let mut col = v_flex().w_full().gap(px(20.));
        if let Some(editor) = self.render_editor(window, cx) {
            col = col.child(editor);
        }

        let mut head = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .child(text(13., 600, theme.foreground, "Your playbooks"));
        if self.editor.is_none() {
            head = head.child(
                ui::button(
                    "playbook-new",
                    "New playbook",
                    ButtonKind::Primary,
                    ButtonHeight::Regular,
                    if disabled {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .debug_selector(|| "playbook-new".into())
                .on_click(cx.listener(|this, _, window, cx| this.start_new(window, cx))),
            );
        }

        let mut pb_section = v_flex().w_full().gap(px(8.)).child(head);
        if playbooks.is_empty() {
            pb_section = pb_section.child(caption(
                "No playbooks yet. Create one above or start from a preset below.",
                cx,
            ));
        } else {
            let mut rows = group(cx);
            let choice = if disabled {
                Choice::Disabled
            } else {
                Choice::Ready
            };
            for (i, pb) in playbooks.into_iter().enumerate() {
                let focus = self
                    .switches
                    .entry(pb.id.clone())
                    .or_insert_with(|| cx.focus_handle().tab_stop(true));
                let toggle_pb = pb.clone();
                let entity = cx.entity();
                let toggle = ui::switch(
                    ("playbook-toggle", i),
                    ChoiceAt {
                        on: pb.enabled,
                        choice,
                        focus,
                        surface: states.surface.0,
                    },
                    Box::new(move |window, cx| {
                        entity.update(cx, |this, cx| {
                            this.toggle_enabled(toggle_pb.clone(), window, cx);
                        });
                    }),
                    window,
                    cx,
                );
                let model_label = pb.model.as_ref().map_or("Default", |m| m.as_str());
                let meta = format!(
                    "{} · {} · {}",
                    form::autonomy_label(pb.autonomy),
                    agent_words::visible(model_label),
                    form::budget_summary(&pb.budget)
                );
                let edit_pb = pb.clone();
                let delete_id = pb.id.clone();
                let btn_state = if disabled {
                    ButtonState::Disabled
                } else {
                    ButtonState::Ready
                };
                rows = rows.child(
                    group_row(i == 0, cx)
                        .debug_selector(move || format!("playbook-row-{i}"))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(text(
                                    13.,
                                    500,
                                    theme.foreground,
                                    agent_words::visible(&pb.name),
                                ))
                                .child(caption(meta, cx)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap(px(6.))
                                .items_center()
                                .child(
                                    ui::button(
                                        SharedString::from(format!("playbook-edit-{i}")),
                                        "Edit",
                                        ButtonKind::Plain,
                                        ButtonHeight::Small,
                                        btn_state,
                                        cx,
                                    )
                                    .debug_selector(move || format!("playbook-edit-{i}"))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.start_edit(&edit_pb, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    ui::button(
                                        SharedString::from(format!("playbook-delete-{i}")),
                                        "Delete",
                                        ButtonKind::Plain,
                                        ButtonHeight::Small,
                                        btn_state,
                                        cx,
                                    )
                                    .debug_selector(move || format!("playbook-delete-{i}"))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.delete(delete_id.clone(), window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || format!("playbook-switch-{i}"))
                                        .child(toggle),
                                ),
                        ),
                );
            }
            pb_section = pb_section.child(rows);
        }
        col = col.child(pb_section);

        if !presets.is_empty() {
            let mut preset_rows = group(cx);
            let btn_state = if disabled {
                ButtonState::Disabled
            } else {
                ButtonState::Ready
            };
            for (i, preset) in presets.into_iter().enumerate() {
                let model_label = preset.model.as_ref().map_or("Default", |m| m.as_str());
                let meta = format!(
                    "{} · {} · {}",
                    form::autonomy_label(preset.autonomy),
                    agent_words::visible(model_label),
                    form::budget_summary(&preset.budget)
                );
                let chosen = preset.clone();
                preset_rows = preset_rows.child(
                    group_row(i == 0, cx)
                        .debug_selector(move || format!("playbook-preset-{i}"))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(text(
                                    13.,
                                    500,
                                    theme.foreground,
                                    agent_words::visible(&preset.name),
                                ))
                                .child(caption(agent_words::visible(&preset.description), cx))
                                .child(caption(meta, cx)),
                        )
                        .child(
                            ui::button(
                                SharedString::from(format!("playbook-use-preset-{i}")),
                                "Use preset",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                btn_state,
                                cx,
                            )
                            .debug_selector(move || format!("playbook-use-preset-{i}"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.start_preset(chosen.clone(), window, cx);
                                },
                            )),
                        ),
                );
            }
            col = col.child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(text(13., 600, theme.foreground, "Presets"))
                    .child(preset_rows),
            );
        }

        col
    }
}

fn column() -> gpui::Div {
    v_flex()
        .w_full()
        .max_w(px(super::COLUMN_WIDTH + 40.))
        .px(px(20.))
        .mx_auto()
}

fn field_label(label: &'static str, cx: &App) -> gpui::Div {
    text(12., 500, cx.theme().foreground, label)
}

fn caption(s: impl Into<SharedString>, cx: &App) -> gpui::Div {
    text(12., 400, cx.theme().muted_foreground, s)
}

impl Render for Playbooks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "playbooks-settings-page".into());

        if self.list.is_none() {
            let message = if self.pending == Pending::Loading {
                "Loading playbooks…".to_owned()
            } else {
                self.error
                    .clone()
                    .unwrap_or_else(|| "Playbooks show once Armageddon is running.".into())
            };
            return root.child(column().pt(px(16.)).child(
                h_flex().gap(px(12.)).child(caption(message, cx)).when(
                    self.pending == Pending::Idle && can(Capability::Read, cx),
                    |row| {
                        row.child(
                            ui::button(
                                "playbooks-retry",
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

        let mut content = column().pt(px(12.)).pb(px(32.)).flex_none().gap(px(12.));
        if let Some(err) = &self.error {
            content = content.child(text(
                12.,
                400,
                States::current(cx).failed.foreground.0,
                err.clone(),
            ));
        }
        content = content.child(self.render_list(window, cx));

        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("playbooks-settings-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(content),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}
