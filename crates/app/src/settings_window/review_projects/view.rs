use super::super::bridge_pages::{group, group_label_at, group_row};
use super::*;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, text};
use gpui::Focusable as _;
use gpui::{AnyElement, Div, SharedString, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

const CONSENT: &str = "Future review requests let Reviewer read files at the requested commit and send their contents to the configured model.";
const REMOVE: &str =
    "Stop future reviews for this project? Your local files will stay where they are.";

#[derive(Clone)]
enum Action {
    Add,
    Remove(ReviewProject),
    Reload,
    Cancel,
    Review,
    Confirm,
    Edit,
}

impl SettingsWindow {
    fn project_button(&mut self, action: Action, cx: &mut Context<Self>) -> AnyElement {
        let p = &mut self.projects;
        let (id, label, kind) = match &action {
            Action::Add => ("project-add", "Connect a project…", ButtonKind::Secondary),
            Action::Remove(_) => ("project-remove", "Disconnect", ButtonKind::PlainDanger),
            Action::Reload => ("project-reload", "Reload", ButtonKind::Secondary),
            Action::Cancel => ("project-cancel", "Cancel", ButtonKind::Secondary),
            Action::Edit => ("project-edit", "Edit", ButtonKind::Plain),
            Action::Review => ("project-review", "Review", ButtonKind::Primary),
            Action::Confirm if p.editor.as_ref().is_some_and(|e| e.fields.is_some()) => {
                ("project-confirm", "Connect", ButtonKind::Primary)
            }
            Action::Confirm => ("project-confirm", "Disconnect", ButtonKind::Danger),
        };
        let key = match &action {
            Action::Remove(row) => format!("{id}-{}", row.id),
            _ => id.to_owned(),
        };
        let focus = match (&p.editor, &action) {
            (Some(e), Action::Cancel) => e.cancel.clone(),
            (Some(e), Action::Review | Action::Confirm | Action::Reload) => e.submit.clone(),
            _ => p
                .focus
                .entry(key.clone())
                .or_insert_with(|| cx.focus_handle().tab_stop(true))
                .clone(),
        };
        let small = !p.editing() || matches!(action, Action::Add | Action::Remove(_));
        let epoch = p.epoch;
        let view = cx.weak_entity();
        let act = move |w: &mut Window, cx: &mut App| {
            view.update(cx, |v, cx| {
                if v.projects.epoch == epoch {
                    v.project_action(action.clone(), w, cx)
                }
            })
            .ok();
        };
        let press = act.clone();
        div()
            .debug_selector(move || id.into())
            .flex_none()
            .capture_key_down(move |e, w, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !e.is_held && e.keystroke.modifiers == gpui::Modifiers::default() {
                        press(w, cx)
                    }
                }
            })
            .child(
                ui::button(
                    SharedString::from(format!("{key}-{epoch}")),
                    label,
                    kind,
                    if small {
                        ButtonHeight::Small
                    } else {
                        ButtonHeight::Regular
                    },
                    if p.pending == Pending::Write {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .track_focus(&focus)
                .on_click(move |e, w, cx| {
                    if e.click_count() <= 1 {
                        act(w, cx)
                    }
                }),
            )
            .into_any_element()
    }

    pub(in crate::settings_window) fn projects_part(
        &mut self,
        b: &Bridge,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = &self.projects;
        let rows = p
            .snapshot
            .as_ref()
            .map(|s| s.projects.clone())
            .unwrap_or_default();
        // Without a current hello there can still be mappings to remove.
        // A failed read tells us nothing about whether the list is empty.
        let needs_read = p.owner.is_some() && matches!(p.note, Some(READ_FAILED | UNKNOWN));
        if !declares(b) && rows.is_empty() && !needs_read {
            return None;
        }
        let ready = p.ready();
        let note = if p.owner.is_none() {
            Some("Connect with Decide permission to manage projects.")
        } else if p.pending != Pending::Idle {
            Some("Checking review projects…")
        } else if p.note.is_some() {
            p.note
        } else if rows.len() == MAX_REVIEW_PROJECTS {
            Some("Disconnect a project to add another.")
        } else if !available(b) {
            Some("This bridge can’t accept new projects right now.")
        } else {
            None
        };
        let can_reload = !p.editing()
            && p.owner.is_some()
            && p.pending == Pending::Idle
            && p.note.is_some()
            && p.note != Some(UNSUPPORTED);
        let mut list = group(cx);
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        for (i, row) in rows.iter().enumerate() {
            let summary = v_flex()
                .flex_1()
                .min_w_0()
                .child(text(13., 500, fg, row.project.to_string()).truncate())
                .child(
                    text(12., 400, muted, row.directory.as_str().to_owned())
                        .mono()
                        .truncate(),
                );
            list = list.child(group_row(i == 0, cx).child(summary).when(ready, |r| {
                r.child(self.project_button(Action::Remove(row.clone()), cx))
            }));
        }
        let mut footer = group_row(rows.is_empty(), cx);
        if let Some(note) = note {
            footer = footer.child(
                text(13., 400, muted, note)
                    .min_w_0()
                    .flex_1()
                    .whitespace_normal(),
            );
            if can_reload {
                footer = footer.child(self.project_button(Action::Reload, cx))
            }
        } else if ready {
            footer = footer.child(self.project_button(Action::Add, cx));
        }
        Some(
            v_flex()
                .debug_selector(|| "review-projects".into())
                .child(group_label_at("Review projects", 40.))
                .child(list.child(footer)),
        )
    }

    fn project_action(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(action, Action::Cancel) {
            if self.projects.pending != Pending::Write {
                self.close_project(w, cx)
            }
            return;
        }
        if !self.project_current(self.projects.epoch, cx) {
            return;
        }
        let p = &mut self.projects;
        if matches!(action, Action::Reload) {
            if !p.editor.as_ref().is_some_and(|e| e.replaced) {
                self.read_projects(None, w, cx);
            }
            return;
        }
        if !p.ready() {
            return;
        }
        let Some(page) = p.snapshot.as_ref() else {
            return;
        };
        let Some((_, source)) = &p.owner else { return };
        match action {
            Action::Add if available(source) && page.projects.len() < MAX_REVIEW_PROJECTS => {
                self.open_project(None, w, cx)
            }
            Action::Remove(row) if page.projects.contains(&row) => {
                self.open_project(Some(row), w, cx)
            }
            Action::Review => {
                let Some(e) = &mut p.editor else { return };
                let Some([project, path]) = &e.fields else {
                    return;
                };
                let project = Ref::try_from(project.read(cx).value().to_string());
                let directory = ReviewDirectory::try_from(path.read(cx).value().to_string());
                match (project, directory) {
                    (Ok(project), _) if page.projects.iter().any(|r| r.project == project) => {
                        e.error = Some("This project is already connected.")
                    }
                    (Ok(project), dir)
                        if is_review_project(&project)
                            && source
                                .hello
                                .as_ref()
                                .is_some_and(|h| project.system() == h.system.as_str()) =>
                    {
                        if let Ok(directory) = dir {
                            e.change = Some(ReviewProjectChange::Connect { project, directory });
                            e.error = None;
                            p.epoch += 1;
                            e.cancel.focus(w, cx);
                        } else {
                            e.error =
                                Some("Enter an absolute directory without . or .. components.")
                        }
                    }
                    _ => e.error = Some("Enter a complete project ref for this bridge."),
                }
            }
            Action::Edit => {
                if let Some(e) = &mut p.editor
                    && let Some(fields) = &e.fields
                {
                    e.change = None;
                    p.epoch += 1;
                    fields[0].focus_handle(cx).focus(w, cx);
                }
            }
            Action::Confirm => {
                if let Some(e) = &p.editor
                    && !e.replaced
                    && let Some(change) = e.change.clone()
                {
                    self.read_projects(Some(change), w, cx)
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn open_project(&mut self, row: Option<ReviewProject>, w: &mut Window, cx: &mut Context<Self>) {
        if self.projects.editing() || w.has_active_dialog(cx) {
            return;
        }
        let Some((_, source)) = self.projects.owner.clone() else {
            return;
        };
        let fields = row
            .is_none()
            .then(|| std::array::from_fn(|_| cx.new(|cx| InputState::new(w, cx))));
        let change = row.map(|p| ReviewProjectChange::Disconnect {
            project: p.project,
            id: p.id,
        });
        let view = cx.weak_entity();
        let dialog = w.open_dialog(cx, move |dialog, w, cx| {
            let body = view
                .update(cx, |v, cx| v.project_dialog(w, cx))
                .unwrap_or_else(|_| div());
            let t = cx.theme();
            dialog
                .keyboard(false)
                .centered()
                .w(px(480.))
                .p_0()
                .border_0()
                .rounded(px(14.))
                .bg(t.popover)
                .shadow(crate::dialogs::shadow(t.mode.is_dark()))
                .overlay_closable(false)
                .close_button(false)
                .child(body)
        });
        let cancel = cx.focus_handle().tab_stop(true);
        if let Some([field, _]) = &fields {
            field.focus_handle(cx).focus(w, cx)
        } else {
            cancel.focus(w, cx)
        }
        self.projects.epoch += 1;
        self.projects.editor = Some(Editor {
            dialog,
            source,
            fields,
            change,
            cancel,
            submit: cx.focus_handle().tab_stop(true),
            error: None,
            replaced: false,
        });
    }

    pub(super) fn close_project(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let p = &mut self.projects;
        if let Some(e) = p.editor.take() {
            p.epoch += 1;
            p.pending = Pending::Idle;
            w.close_dialog_by_id(e.dialog, cx);
            if e.replaced && p.owner.is_some() {
                self.read_projects(None, w, cx)
            }
            cx.notify();
        }
    }

    fn project_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.projects;
        let Some(e) = &p.editor else { return div() };
        let t = cx.theme();
        let (fg, muted) = (t.foreground, t.muted_foreground);
        let connect = e.fields.is_some();
        let mut body = v_flex()
            .p(px(24.))
            .gap(px(10.))
            .capture_key_down(cx.listener(|v, event: &gpui::KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape" {
                    w.prevent_default();
                    cx.stop_propagation();
                    if !event.is_held {
                        v.project_action(Action::Cancel, w, cx)
                    }
                }
            }))
            .child(text(
                15.,
                600,
                fg,
                if connect {
                    "Connect a project"
                } else {
                    "Disconnect project?"
                },
            ))
            .child(text(13., 400, muted, format!("Bridge · {}", e.source.id)));
        if let Some(change) = &e.change {
            let summary = match change {
                ReviewProjectChange::Connect { project, directory } => Some((project, directory)),
                ReviewProjectChange::Disconnect { project, id } => p
                    .snapshot
                    .as_ref()
                    .and_then(|s| {
                        s.projects
                            .iter()
                            .find(|r| r.id == *id && r.project == *project)
                    })
                    .map(|r| (&r.project, &r.directory)),
            };
            if let Some((project, dir)) = summary {
                body = body
                    .child(
                        div()
                            .id("project-identity")
                            .max_h(px(180.))
                            .overflow_y_scroll()
                            .child(text(13., 500, fg, project.to_string()).whitespace_normal())
                            .child(
                                text(12., 400, fg, dir.as_str().to_owned())
                                    .mono()
                                    .whitespace_normal(),
                            ),
                    )
                    .child(
                        text(13., 400, muted, if connect { CONSENT } else { REMOVE })
                            .whitespace_normal()
                            .debug_selector(|| "project-consent".into()),
                    );
            }
        } else if let Some([project, path]) = &e.fields {
            let system = e.source.hello.as_ref().map_or("", |h| h.system.as_str());
            body = body
                .child(text(13., 500, fg, "Project ref"))
                .child(
                    ui::text_field(project, true, Default::default(), None, None, w, cx)
                        .debug_selector(|| "project-ref".into()),
                )
                .child(text(
                    12.,
                    400,
                    muted,
                    format!("Example · {system}:project:pay/api"),
                ))
                .child(text(13., 500, fg, "Local bare repository"))
                .child(
                    ui::text_field(path, true, Default::default(), None, None, w, cx)
                        .debug_selector(|| "project-directory".into()),
                )
                .child(
                    text(
                        12.,
                        400,
                        muted,
                        "Enter the full path to the bare repository on this computer.",
                    )
                    .whitespace_normal(),
                );
        }
        let note = if e.replaced {
            Some("This bridge changed. Cancel and reopen the project list.")
        } else if p.owner.is_none() && p.note != Some(UNKNOWN) {
            Some("Reconnect with Decide permission to continue.")
        } else if p.pending == Pending::Write {
            Some("Saving…")
        } else if p.pending != Pending::Idle {
            Some("Checking review projects…")
        } else if !connect && e.change.is_none() && p.note == Some(REFUSED) {
            Some(
                "The daemon refused to disconnect this project. Reload and check the project list.",
            )
        } else {
            p.note.or(e.error)
        };
        if let Some(note) = note {
            body = body.child(
                text(13., 400, fg, note)
                    .whitespace_normal()
                    .debug_selector(|| "project-note".into()),
            )
        }
        let action = if !connect && e.change.is_none()
            || e.replaced
            || p.pending != Pending::Idle
            || p.owner.is_none()
        {
            None
        } else if p.note.is_some() {
            (p.note != Some(UNSUPPORTED)).then_some(Action::Reload)
        } else if e.change.is_some() {
            Some(Action::Confirm)
        } else {
            Some(Action::Review)
        };
        let mut footer = h_flex().justify_end().mt(px(10.)).gap(px(8.));
        if connect && e.change.is_some() && p.ready() {
            footer = footer.child(self.project_button(Action::Edit, cx))
        }
        footer = footer.child(self.project_button(Action::Cancel, cx));
        if let Some(action) = action {
            footer = footer.child(self.project_button(action, cx))
        }
        body.child(footer)
    }
}
