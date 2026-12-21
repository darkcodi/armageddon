//! Write folders popover and pure path validation helpers for a workstream.

use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::workstreams::{MAX_WORKSTREAM_FOLDERS, SetWorkstreamFolders};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use crate::api::{store::Store, words::call_error};
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

/// Emitted when folders change so the split view refreshes its workstream page.
pub(crate) struct FoldersChanged;

/// Pure validation helper for adding a local write folder path.
pub(crate) fn validate_folder_path(raw: &str, existing: &[String]) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter an absolute folder path.");
    }
    if existing.len() >= MAX_WORKSTREAM_FOLDERS {
        return Err("Maximum number of folders reached.");
    }
    if !trimmed.starts_with('/')
        || trimmed.chars().any(char::is_control)
        || std::path::Path::new(trimmed)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Path must be absolute without traversal or control characters.");
    }
    if existing.iter().any(|f| f == trimmed) {
        return Err("That folder is already granted.");
    }
    Ok(trimmed.to_owned())
}

/// Remove a folder path by index, returning the updated list (or `None` if out of bounds).
pub(crate) fn remove_folder_at(existing: &[String], index: usize) -> Option<Vec<String>> {
    if index >= existing.len() {
        return None;
    }
    let mut next = existing.to_vec();
    next.remove(index);
    Some(next)
}

pub(crate) struct FoldersPanel {
    workstream_id: WorkstreamId,
    folders: Vec<String>,
    input: Entity<InputState>,
    busy: bool,
    error: Option<String>,
}

impl EventEmitter<FoldersChanged> for FoldersPanel {}

impl FoldersPanel {
    pub(crate) fn new(
        workstream_id: WorkstreamId,
        folders: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("/abs/path/to/repo"));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add(w, cx);
            }
        })
        .detach();
        Self {
            workstream_id,
            folders,
            input,
            busy: false,
            error: None,
        }
    }

    pub(crate) fn set_folders(&mut self, folders: Vec<String>, cx: &mut Context<Self>) {
        if !self.busy {
            self.folders = folders;
            cx.notify();
        }
    }

    fn save(
        &mut self,
        next: Vec<String>,
        clear_input: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            cx.notify();
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let params = SetWorkstreamFolders {
            id: self.workstream_id.clone(),
            folders: next.clone(),
        };
        if let Some(window) = clear_input {
            self.input
                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        }
        let fut = store.update(cx, |s, _| s.set_workstream_folders(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(head) => {
                        this.folders = head.folders;
                        this.error = None;
                        cx.emit(FoldersChanged);
                    }
                    Err(e) => {
                        this.error = Some(call_error(&e).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        match validate_folder_path(&raw, &self.folders) {
            Ok(path) => {
                let mut next = self.folders.clone();
                next.push(path);
                self.save(next, Some(window), cx);
            }
            Err(msg) => {
                self.error = Some(msg.to_owned());
                cx.notify();
            }
        }
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(next) = remove_folder_at(&self.folders, index) {
            self.save(next, None, cx);
        }
    }
}

impl Render for FoldersPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let can_decide = Store::global(cx).is_some_and(|s| {
            s.read(cx)
                .can(armageddon_proto::local_api::Capability::Decide)
        });
        let chips = self.folders.clone();
        v_flex()
            .id("ws-folders-popover")
            .w(px(360.))
            .p(px(14.))
            .gap(px(10.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .shadow_lg()
            .occlude()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(text(13., 600, theme.foreground, "Write folders"))
                    .child(text(
                        12.,
                        400,
                        theme.muted_foreground,
                        format!("{} granted", chips.len()),
                    )),
            )
            .child(text(
                12.,
                400,
                theme.muted_foreground,
                "Write-capable subagents may edit only inside these folders.",
            ))
            .when(chips.is_empty(), |v| {
                v.child(
                    text(12., 400, theme.muted_foreground, "No folders granted yet.").py(px(4.)),
                )
            })
            .when(!chips.is_empty(), |v| {
                v.child(
                    v_flex()
                        .gap(px(6.))
                        .children(chips.into_iter().enumerate().map(|(idx, folder)| {
                            let display = crate::agents::words::visible(&folder);
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .bg(theme.secondary)
                                .child(
                                    h_flex()
                                        .gap(px(6.))
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .child(icon("folder", 14, theme.muted_foreground))
                                        .child(
                                            text(12., 400, theme.foreground, display)
                                                .mono()
                                                .truncate()
                                                .flex_1()
                                                .min_w_0(),
                                        ),
                                )
                                .when(can_decide, |row| {
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!("ws-folder-rm-{idx}")))
                                            .p(px(2.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.accent))
                                            .child(icon("x", 12, theme.muted_foreground))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove(idx, cx);
                                            })),
                                    )
                                })
                        })),
                )
            })
            .when(can_decide, |v| {
                v.child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.input).xsmall().mono()),
                        )
                        .child(
                            button(
                                "ws-folder-add",
                                "Add",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                if self.busy {
                                    ButtonState::Busy
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(|this, _, w, cx| this.add(w, cx))),
                        ),
                )
            })
            .when_some(self.error.clone(), |v, err| {
                v.child(text(
                    12.,
                    400,
                    crate::theme::States::current(cx).failed.foreground.0,
                    err,
                ))
            })
    }
}
