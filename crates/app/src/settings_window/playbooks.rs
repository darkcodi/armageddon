//! Settings → Playbooks.
//! Plain-English playbooks with a single unified `Prompt`, explicit Permissions / Autonomy
//! (`Propose only` | `Auto read subagents` | `Auto write subagents`), optional model, per-playbook
//! rate/spend budgets, and starter presets.

mod form;
#[cfg(test)]
mod tests;

use armageddon_proto::local_api::playbooks::{
    DeletePlaybook, ListPlaybooks, Playbook, PlaybookAutonomy, PlaybookList, PlaybookPreset,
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
    presets_open: bool,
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
                if let Some(editor) = &this.editor {
                    editor.set_disabled(this.locked(cx), cx);
                }
                cx.notify();
            })
            .detach();
            this.online = store.read(cx).can(Capability::Read);
            this.open(window, cx);
        }
        this
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_edits(cx) {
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
        if let Some(editor) = &self.editor {
            editor.set_disabled(true, cx);
        }
        let call = store.update(cx, |s, _| s.call(&ListPlaybooks {}));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(list) => {
                        let selected = this.editor.take().and_then(|ed| ed.editing);
                        let active = list
                            .playbooks
                            .iter()
                            .find(|pb| Some(&pb.id) == selected.as_ref())
                            .or_else(|| list.playbooks.first())
                            .cloned();
                        this.list = Some(list);
                        this.error = None;
                        if let Some(active) = active {
                            this.start_edit(&active, window, cx);
                        }
                    }
                    Err(e) => {
                        if let Some(editor) = &this.editor {
                            editor.set_disabled(this.locked(cx), cx);
                        }
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn has_edits(&self, cx: &App) -> bool {
        let Some(ed) = self.editor.as_ref() else {
            return false;
        };
        let saved = ed
            .editing
            .as_ref()
            .and_then(|id| self.list.as_ref()?.playbooks.iter().find(|pb| &pb.id == id));
        saved.is_none_or(|pb| DraftValues::from_playbook(pb) != ed.values(cx))
    }

    fn start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) || self.has_edits(cx) {
            return;
        }
        self.presets_open = false;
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
        if self.locked(cx) || self.has_edits(cx) {
            return;
        }
        self.presets_open = false;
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
        if self.pending != Pending::Idle || self.has_edits(cx) {
            return;
        }
        self.error = None;
        let editor = Editor::new(
            Some(playbook.id.clone()),
            DraftValues::from_playbook(playbook),
            window,
            cx,
        );
        editor.set_disabled(self.locked(cx), cx);
        self.editor = Some(editor);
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
        if self.locked(cx) || !self.has_edits(cx) {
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
                    ed.set_disabled(this.locked(cx), cx);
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

    fn delete(&mut self, id: PlaybookId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) {
            return;
        }
        self.pending = Pending::Saving;
        self.error = None;
        if let Some(editor) = &self.editor {
            editor.set_disabled(true, cx);
        }
        let call = store.update(cx, |s, _| s.call(&DeletePlaybook { id: id.clone() }));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = Pending::Idle;
                if let Some(editor) = &this.editor {
                    editor.set_disabled(this.locked(cx), cx);
                }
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
        let mut permissions = v_flex()
            .w_full()
            .gap(px(8.))
            .child(field_label("Permissions", cx));
        for (i, (level, description)) in autonomy_choices
            .into_iter()
            .zip([
                "It drafts proposals and starts nothing.",
                "It may start read-only subagents without asking.",
                "It may also start subagents that edit files in write folders.",
            ])
            .enumerate()
        {
            let selected = level == editor.autonomy;
            permissions = permissions.child(
                h_flex()
                    .id(("playbook-permission", i))
                    .debug_selector(move || format!("playbook-permission-{i}"))
                    .w_full()
                    .items_start()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if selected {
                        theme.foreground
                    } else {
                        theme.border
                    })
                    .child(ui::radio_mark(selected, cx).mt(px(3.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(text(
                                13.,
                                500,
                                theme.foreground,
                                form::autonomy_label(level),
                            ))
                            .child(text(13., 400, theme.muted_foreground, description)),
                    )
                    .when(!disabled, |r| {
                        r.cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .when(selected, |s| {
                                s.track_focus(&editor.autonomy_focus)
                                    .focus_ring(cx)
                                    .on_key_down(cx.listener(
                                        move |this, e: &gpui::KeyDownEvent, _, cx| {
                                            let next = match e.keystroke.key.as_str() {
                                                "up" | "left" => i.saturating_sub(1),
                                                "right" | "down" => (i + 1).min(2),
                                                _ => return,
                                            };
                                            if !this.locked(cx)
                                                && let Some(ed) = &mut this.editor
                                            {
                                                ed.autonomy = autonomy_choices[next];
                                                cx.notify();
                                            }
                                            cx.stop_propagation();
                                        },
                                    ))
                            })
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if !this.locked(cx)
                                    && let Some(ed) = &mut this.editor
                                {
                                    ed.autonomy = level;
                                    ed.autonomy_focus.focus(w, cx);
                                    cx.notify();
                                }
                            }))
                    }),
            );
        }

        let save_state = if self.pending == Pending::Saving {
            ButtonState::Busy
        } else if !disabled && self.has_edits(cx) && validation.is_ok() {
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
                            .child(field_label("Runs per hour", cx))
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
                            .child(field_label("Open per subject", cx))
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
                            .child(field_label("Max $ per run", cx))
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
            ).child(permissions);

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

        let dirty = self.has_edits(cx);
        let ready = if disabled || dirty {
            ButtonState::Disabled
        } else {
            ButtonState::Ready
        };
        let header = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(10.))
            .child(
                text(
                    14.,
                    400,
                    theme.muted_foreground,
                    "Your instructions for when agents should act and what to do.",
                )
                .min_w(px(200.))
                .flex_1(),
            )
            .when(!presets.is_empty(), |r| {
                r.child(
                    ui::button(
                        "playbook-presets",
                        "From a preset",
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        ready,
                        cx,
                    )
                    .debug_selector(|| "playbook-presets".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.locked(cx) && !this.has_edits(cx) {
                            this.presets_open = !this.presets_open;
                            cx.notify();
                        }
                    })),
                )
            })
            .child(
                ui::button(
                    "playbook-new",
                    "New playbook",
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    ready,
                    cx,
                )
                .debug_selector(|| "playbook-new".into())
                .on_click(cx.listener(|this, _, window, cx| this.start_new(window, cx))),
            );
        let mut col = v_flex().w_full().gap(px(20.)).child(header);
        if self.presets_open && !presets.is_empty() {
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

        let mut rows = group(cx).p(px(6.)).gap(px(2.));
        if playbooks.is_empty() {
            rows =
                rows.child(text(13., 400, theme.muted_foreground, "No playbooks yet.").p(px(12.)));
        }
        for (i, pb) in playbooks.into_iter().enumerate() {
            let active = self.editor.as_ref().and_then(|e| e.editing.as_ref()) == Some(&pb.id);
            let name = agent_words::visible(&pb.name);
            rows = rows.child(
                h_flex()
                    .id(("playbook-row", i))
                    .debug_selector(move || format!("playbook-row-{i}"))
                    .w_full()
                    .min_h(px(40.))
                    .rounded(px(8.))
                    .gap(px(8.))
                    .px(px(10.))
                    .when(active, |r| r.bg(states.selected_row.0))
                    .child(
                        text(13., if active { 500 } else { 400 }, theme.foreground, name)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(text(
                        12.,
                        400,
                        theme.muted_foreground,
                        if pb.enabled { "On" } else { "Off" },
                    ))
                    .when(!active && !dirty && self.pending == Pending::Idle, |r| {
                        r.focusable()
                            .tab_stop(true)
                            .focus_ring(cx)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.start_edit(&pb, w, cx)),
                            )
                    }),
            );
        }
        if dirty {
            rows = rows.child(
                text(
                    12.,
                    400,
                    theme.muted_foreground,
                    "Save or cancel before switching playbooks.",
                )
                .p(px(10.)),
            );
        }
        let wide = f32::from(window.viewport_size().width)
            - crate::sidebars::settings_width(window, cx)
            >= 798.;
        col.child(
            div()
                .flex()
                .when(!wide, |d| d.flex_col())
                .w_full()
                .gap(px(24.))
                .items_start()
                .child(
                    rows.when(wide, |d| d.w(px(240.)).flex_none())
                        .when(!wide, |d| d.w_full()),
                )
                .when_some(self.render_editor(window, cx), |d, ed| {
                    d.child(ed.when(wide, |v| v.flex_1().min_w_0()))
                }),
        )
    }
}

fn column() -> gpui::Div {
    v_flex().w_full().px(px(32.)).mx_auto()
}

fn field_label(label: &'static str, cx: &App) -> gpui::Div {
    text(13., 500, cx.theme().foreground, label)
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
