//! Settings → Guidelines.
//!
//! Plain-English instructions partitioned into two scopes:
//! - **Categorizer**: injected only into the Categorizer agent.
//! - **General**: injected into Workstream Leads and Subagents (never into the Categorizer).
//!
//! Each guideline has only a name, free-text instructions, and an on/off toggle.

mod form;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use armageddon_proto::local_api::guidelines::{
    DeleteGuideline, Guideline, GuidelineList, GuidelineScope, ListGuidelines, UpdateGuideline,
};
use armageddon_proto::local_api::{Capability, GuidelineId};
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

use super::bridge_pages::group;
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
    editing: Option<GuidelineId>,
    scope: GuidelineScope,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    enabled: bool,
    enabled_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Editor {
    fn new(
        editing: Option<GuidelineId>,
        values: DraftValues,
        window: &mut Window,
        cx: &mut Context<Guidelines>,
    ) -> Self {
        let name_placeholder = match values.scope {
            GuidelineScope::Categorizer => "e.g. Group PRs with Jira tickets",
            GuidelineScope::General => "e.g. One MR per subagent",
        };
        let text_placeholder = match values.scope {
            GuidelineScope::Categorizer => {
                "Instructions for how the Categorizer groups or prioritizes incoming events"
            }
            GuidelineScope::General => "Instructions for Workstream Leads and Subagents",
        };
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(name_placeholder);
            input.set_value(values.name, window, cx);
            input
        });
        let text = cx.new(|cx| {
            let mut area = TextareaState::new(window, cx)
                .auto_grow(4, 12)
                .placeholder(text_placeholder);
            area.set_value(values.text, window, cx);
            area
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&name, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe(&text, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));

        Self {
            editing,
            scope: values.scope,
            name,
            text,
            enabled: values.enabled,
            enabled_focus: cx.focus_handle().tab_stop(true),
            _subs: subs,
        }
    }

    fn values(&self, cx: &App) -> DraftValues {
        DraftValues {
            scope: self.scope,
            name: self.name.read(cx).value().to_string(),
            text: self.text.read(cx).value().to_string(),
            enabled: self.enabled,
        }
    }

    fn set_disabled(&self, disabled: bool, cx: &mut App) {
        self.name.update(cx, |s, cx| s.set_disabled(disabled, cx));
        self.text.update(cx, |s, cx| s.set_disabled(disabled, cx));
    }
}

#[derive(Default)]
pub(super) struct Guidelines {
    list: Option<GuidelineList>,
    editor: Option<Editor>,
    row_switches: HashMap<GuidelineId, FocusHandle>,
    scroll: ScrollHandle,
    online: bool,
    pending: Pending,
    error: Option<String>,
    _task: Option<Task<()>>,
}

fn can(capability: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(capability))
}

impl Guidelines {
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

    fn row_switch_focus(&mut self, id: &GuidelineId, cx: &mut Context<Self>) -> FocusHandle {
        self.row_switches
            .entry(id.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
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
        let call = store.update(cx, |s, _| s.call(&ListGuidelines {}));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(list) => {
                        let selected = this.editor.take().and_then(|ed| ed.editing);
                        let active = list
                            .guidelines
                            .iter()
                            .find(|g| Some(&g.id) == selected.as_ref())
                            .or_else(|| list.guidelines.first())
                            .cloned();
                        this.row_switches
                            .retain(|id, _| list.guidelines.iter().any(|g| &g.id == id));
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
            .and_then(|id| self.list.as_ref()?.guidelines.iter().find(|g| &g.id == id));
        saved.is_none_or(|g| DraftValues::from_guideline(g) != ed.values(cx))
    }

    fn start_new(&mut self, scope: GuidelineScope, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked(cx) || self.has_edits(cx) {
            return;
        }
        self.error = None;
        self.editor = Some(Editor::new(None, DraftValues::for_scope(scope), window, cx));
        cx.notify();
    }

    fn start_edit(&mut self, guideline: &Guideline, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending != Pending::Idle || self.has_edits(cx) {
            return;
        }
        self.error = None;
        let editor = Editor::new(
            Some(guideline.id.clone()),
            DraftValues::from_guideline(guideline),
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

    fn toggle_enabled(
        &mut self,
        guideline: Guideline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.locked(cx) || self.has_edits(cx) {
            return;
        }
        let req = UpdateGuideline {
            id: guideline.id.clone(),
            scope: guideline.scope,
            name: guideline.name,
            text: guideline.text,
            enabled: !guideline.enabled,
        };
        self.pending = Pending::Saving;
        self.error = None;
        if let Some(editor) = &self.editor {
            editor.set_disabled(true, cx);
        }
        let call = store.update(cx, |s, _| s.call(&req));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = call.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.pending = Pending::Idle;
                match reply {
                    Ok(saved) => {
                        if let Some(list) = &mut this.list
                            && let Some(slot) =
                                list.guidelines.iter_mut().find(|g| g.id == saved.id)
                        {
                            *slot = saved.clone();
                        }
                        if let Some(ed) = &mut this.editor
                            && ed.editing.as_ref() == Some(&saved.id)
                        {
                            ed.enabled = saved.enabled;
                        }
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).into());
                    }
                }
                if let Some(editor) = &this.editor {
                    editor.set_disabled(this.locked(cx), cx);
                }
                cx.notify();
            });
        }));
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
                        let saved_id = saved.id.clone();
                        if let Some(list) = &mut this.list {
                            if let Some(slot) =
                                list.guidelines.iter_mut().find(|g| g.id == saved.id)
                            {
                                *slot = saved;
                            } else {
                                list.guidelines.push(saved);
                            }
                        }
                        if let Some(ed) = &mut this.editor {
                            ed.editing = Some(saved_id);
                        }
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

    fn delete(&mut self, id: GuidelineId, window: &mut Window, cx: &mut Context<Self>) {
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
        let call = store.update(cx, |s, _| s.call(&DeleteGuideline { id: id.clone() }));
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
                            list.guidelines.retain(|g| g.id != id);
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

        let title = match (editor.editing.is_some(), editor.scope) {
            (true, GuidelineScope::Categorizer) => "Edit categorizer guideline",
            (false, GuidelineScope::Categorizer) => "New categorizer guideline",
            (true, GuidelineScope::General) => "Edit general guideline",
            (false, GuidelineScope::General) => "New general guideline",
        };

        let enabled_switch = {
            let entity = cx.entity();
            div()
                .debug_selector(|| "guideline-editor-enabled".into())
                .child(ui::switch(
                    "guideline-editor-enabled",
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
                ))
        };

        let text_area = ui::field_box(
            look_for(Field::Text, editor.text.focus_handle(cx).is_focused(window)),
            cx,
        )
        .debug_selector(|| "guideline-field-text".into())
        .min_h(px(160.))
        .items_start()
        .py(px(6.))
        .child(
            div().typed().min_w_0().flex_1().child(
                Textarea::new(&editor.text)
                    .appearance(false)
                    .disabled(disabled)
                    .px_0()
                    .py_0()
                    .text_size(px(13.))
                    .line_height(px(20.)),
            ),
        );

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
                    "guideline-editor-delete",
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
                .debug_selector(|| "guideline-editor-delete".into())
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
                        "guideline-cancel",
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
                    .debug_selector(|| "guideline-cancel".into())
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                )
                .child(
                    ui::button(
                        "guideline-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        save_state,
                        cx,
                    )
                    .debug_selector(|| "guideline-save".into())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
        );

        let mut panel = v_flex()
            .w_full()
            .gap(px(14.))
            .debug_selector(|| "guideline-editor".into())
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
                v_flex().gap(px(4.)).child(field_label("Name", cx)).child(
                    ui::text_field(
                        &editor.name,
                        false,
                        look_for(Field::Name, false),
                        None,
                        None,
                        window,
                        cx,
                    )
                    .debug_selector(|| "guideline-field-name".into()),
                ),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(field_label("Text", cx))
                    .child(text_area),
            );

        if let Err(problem) = &validation {
            panel = panel.child(
                text(
                    12.,
                    400,
                    states.failed.foreground.0,
                    problem.message.clone(),
                )
                .debug_selector(|| "guideline-validation-error".into()),
            );
        }
        panel = panel.child(actions);
        Some(panel)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_section(
        &mut self,
        scope: GuidelineScope,
        heading: &'static str,
        subtitle: &'static str,
        empty_label: &'static str,
        items: Vec<Guideline>,
        dirty: bool,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme().clone();
        let selected_bg = States::current(cx).selected_row.0;
        let surface_bg = States::current(cx).surface.0;
        let slug = scope.as_str();
        let ready = if disabled || dirty {
            ButtonState::Disabled
        } else {
            ButtonState::Ready
        };

        let mut rows = group(cx).p(px(6.)).gap(px(2.));
        if items.is_empty() {
            rows = rows.child(text(13., 400, theme.muted_foreground, empty_label).p(px(12.)));
        }
        for (i, g) in items.into_iter().enumerate() {
            let active = self.editor.as_ref().and_then(|e| e.editing.as_ref()) == Some(&g.id);
            let name = agent_words::visible(&g.name);
            let row_sel = format!("guideline-row-{slug}-{i}");
            let toggle_id = SharedString::from(format!("guideline-toggle-{slug}-{i}"));
            let toggle_sel = format!("guideline-toggle-{slug}-{i}");
            let focus = self.row_switch_focus(&g.id, cx);
            let toggle_choice = if disabled || dirty {
                Choice::Disabled
            } else {
                Choice::Ready
            };
            let entity = cx.entity();
            let for_toggle = g.clone();
            let switch = div()
                .debug_selector(move || toggle_sel.clone())
                .child(ui::switch(
                    toggle_id,
                    ChoiceAt {
                        on: g.enabled,
                        choice: toggle_choice,
                        focus: &focus,
                        surface: if active { selected_bg } else { surface_bg },
                    },
                    Box::new(move |window, cx| {
                        let item = for_toggle.clone();
                        entity.update(cx, |this, cx| this.toggle_enabled(item, window, cx));
                    }),
                    window,
                    cx,
                ));

            let name_color = if g.enabled {
                theme.foreground
            } else {
                theme.muted_foreground
            };

            rows = rows.child(
                h_flex()
                    .id(SharedString::from(row_sel.clone()))
                    .debug_selector(move || row_sel.clone())
                    .w_full()
                    .min_h(px(40.))
                    .rounded(px(8.))
                    .gap(px(8.))
                    .px(px(10.))
                    .items_center()
                    .when(active, |r| r.bg(selected_bg))
                    .child(
                        text(13., if active { 500 } else { 400 }, name_color, name)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(switch)
                    .when(!active && !dirty && self.pending == Pending::Idle, |r| {
                        r.focusable()
                            .tab_stop(true)
                            .focus_ring(cx)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_hover))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.start_edit(&g, w, cx);
                            }))
                    }),
            );
        }

        let new_id = SharedString::from(format!("guideline-new-{slug}"));
        let new_sel = format!("guideline-new-{slug}");
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(text(14., 600, theme.foreground, heading))
                    .child(
                        ui::button(
                            new_id,
                            "New",
                            ButtonKind::Secondary,
                            ButtonHeight::Small,
                            ready,
                            cx,
                        )
                        .debug_selector(move || new_sel.clone())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.start_new(scope, window, cx);
                            },
                        )),
                    ),
            )
            .child(caption(subtitle, cx))
            .child(rows)
    }

    fn render_list(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let disabled = self.locked(cx);
        let theme = cx.theme().clone();
        let all = self
            .list
            .as_ref()
            .map(|l| l.guidelines.clone())
            .unwrap_or_default();
        let (categorizer, general): (Vec<Guideline>, Vec<Guideline>) = all
            .into_iter()
            .partition(|g| g.scope == GuidelineScope::Categorizer);
        let dirty = self.has_edits(cx);

        let mut sections = v_flex()
            .w_full()
            .gap(px(20.))
            .child(self.render_section(
                GuidelineScope::Categorizer,
                "Categorizer",
                "Injected only into the Categorizer.",
                "No categorizer guidelines yet.",
                categorizer,
                dirty,
                disabled,
                window,
                cx,
            ))
            .child(self.render_section(
                GuidelineScope::General,
                "General",
                "Injected into Workstream Leads and Subagents.",
                "No general guidelines yet.",
                general,
                dirty,
                disabled,
                window,
                cx,
            ));

        if dirty {
            sections = sections.child(text(
                12.,
                400,
                theme.muted_foreground,
                "Save or cancel before switching guidelines.",
            ));
        }

        let wide = f32::from(window.viewport_size().width)
            - crate::sidebars::settings_width(window, cx)
            >= 798.;

        div()
            .flex()
            .when(!wide, |d| d.flex_col())
            .w_full()
            .gap(px(24.))
            .items_start()
            .child(
                sections
                    .when(wide, |d| d.w(px(280.)).flex_none())
                    .when(!wide, |d| d.w_full()),
            )
            .when_some(self.render_editor(window, cx), |d, ed| {
                d.child(ed.when(wide, |v| v.flex_1().min_w_0()))
            })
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

impl Render for Guidelines {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "guidelines-settings-page".into());

        if self.list.is_none() {
            let message = if self.pending == Pending::Loading {
                "Loading guidelines…".to_owned()
            } else {
                self.error
                    .clone()
                    .unwrap_or_else(|| "Guidelines show once Armageddon is running.".into())
            };
            return root.child(column().pt(px(16.)).child(
                h_flex().gap(px(12.)).child(caption(message, cx)).when(
                    self.pending == Pending::Idle && can(Capability::Read, cx),
                    |row| {
                        row.child(
                            ui::button(
                                "guidelines-retry",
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
                        .id("guidelines-settings-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(content),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}
