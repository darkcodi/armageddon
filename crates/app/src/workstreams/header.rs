//! Workstream Split View header bar: inline-editable title, state & priority selectors,
//! Promises popover trigger, Write Folders chip/popover trigger, and overflow Delete menu.

use armageddon_proto::local_api::workstreams::{
    Commitment, DeleteWorkstream, Priority, UpdateWorkstream, WorkstreamHead, WorkstreamState,
};
use armageddon_proto::local_api::{Capability, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::folders::{FoldersChanged, FoldersPanel};
use super::promises::{PromisesChanged, PromisesPanel, promise_counts};
use super::tools::{ToolsChanged, ToolsPanel, tools_summary};
use crate::api::{store::Store, words::call_error};
use crate::clock::Clock;
use crate::dialogs;
use crate::theme::States;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

pub(crate) enum HeaderEvent {
    Changed,
    Deleted,
    ToggleChat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenMenu {
    State,
    Priority,
    Promises,
    Folders,
    Tools,
    Overflow,
}

const STATES: [(WorkstreamState, &str); 5] = [
    (WorkstreamState::Next, "Next"),
    (WorkstreamState::Doing, "Doing"),
    (WorkstreamState::Waiting, "Waiting"),
    (WorkstreamState::Done, "Done"),
    (WorkstreamState::Archived, "Archived"),
];

const PRIORITIES: [(Priority, &str); 4] = [
    (Priority::Urgent, "Urgent"),
    (Priority::High, "High"),
    (Priority::Normal, "Normal"),
    (Priority::Low, "Low"),
];

pub(crate) fn state_name(state: WorkstreamState) -> &'static str {
    STATES
        .iter()
        .find(|(s, _)| *s == state)
        .map_or("Next", |(_, n)| *n)
}

pub(crate) fn priority_name(priority: Priority) -> &'static str {
    PRIORITIES
        .iter()
        .find(|(p, _)| *p == priority)
        .map_or("Normal", |(_, n)| *n)
}

pub(crate) struct WorkstreamHeader {
    id: WorkstreamId,
    head: Option<WorkstreamHead>,
    commitments: Vec<Commitment>,
    editing_title: bool,
    title_input: Option<Entity<InputState>>,
    open_menu: Option<OpenMenu>,
    promises_panel: Option<Entity<PromisesPanel>>,
    folders_panel: Option<Entity<FoldersPanel>>,
    tools_panel: Option<Entity<ToolsPanel>>,
    chat_collapsed: bool,
    busy: bool,
    error: Option<String>,
}

impl EventEmitter<HeaderEvent> for WorkstreamHeader {}

impl WorkstreamHeader {
    pub(crate) fn new(
        id: WorkstreamId,
        head: Option<WorkstreamHead>,
        cx: &mut Context<Self>,
    ) -> Self {
        let _ = cx;
        Self {
            id,
            head,
            commitments: Vec::new(),
            editing_title: false,
            title_input: None,
            open_menu: None,
            promises_panel: None,
            folders_panel: None,
            tools_panel: None,
            chat_collapsed: false,
            busy: false,
            error: None,
        }
    }

    pub(crate) fn sync(
        &mut self,
        head: Option<WorkstreamHead>,
        commitments: Vec<Commitment>,
        cx: &mut Context<Self>,
    ) {
        let folders = head.as_ref().map(|h| h.folders.clone()).unwrap_or_default();
        self.head = head;
        self.commitments = commitments.clone();
        if let Some(panel) = &self.promises_panel {
            panel.update(cx, |p, cx| p.set_commitments(commitments, cx));
        }
        if let Some(panel) = &self.folders_panel {
            panel.update(cx, |p, cx| p.set_folders(folders, cx));
        }
        cx.notify();
    }

    pub(crate) fn set_chat_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.chat_collapsed = collapsed;
        cx.notify();
    }

    fn begin_edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .head
            .as_ref()
            .map(|h| h.title.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Workstream title");
            s.set_value(current, window, cx);
            s.focus(window, cx);
            s
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_title(cx);
            }
        })
        .detach();
        self.title_input = Some(input);
        self.editing_title = true;
        self.open_menu = None;
        cx.notify();
    }

    fn save_title(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.title_input else {
            return;
        };
        let next = input.read(cx).value().trim().to_owned();
        if next.is_empty() {
            self.error = Some("Title cannot be empty.".into());
            cx.notify();
            return;
        }
        self.editing_title = false;
        self.title_input = None;
        if self.head.as_ref().is_some_and(|h| h.title == next) {
            self.error = None;
            cx.notify();
            return;
        }
        self.update(
            UpdateWorkstream {
                id: self.id.clone(),
                title: Some(next),
                goal: None,
                state: None,
                priority: None,
            },
            cx,
        );
    }

    fn update(&mut self, params: UpdateWorkstream, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.open_menu = None;
        let fut = store.update(cx, |s, _| s.update_workstream(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(head) => {
                        this.head = Some(head);
                        this.error = None;
                        cx.emit(HeaderEvent::Changed);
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

    fn toggle_promises(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_menu == Some(OpenMenu::Promises) {
            self.open_menu = None;
        } else {
            let id = self.id.clone();
            let commitments = self.commitments.clone();
            let panel = cx.new(|cx| PromisesPanel::new(id, commitments, window, cx));
            cx.subscribe(&panel, |_, _, _: &PromisesChanged, cx| {
                cx.emit(HeaderEvent::Changed);
            })
            .detach();
            self.promises_panel = Some(panel);
            self.open_menu = Some(OpenMenu::Promises);
        }
        cx.notify();
    }

    fn toggle_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_menu == Some(OpenMenu::Folders) {
            self.open_menu = None;
        } else {
            let id = self.id.clone();
            let folders = self
                .head
                .as_ref()
                .map(|h| h.folders.clone())
                .unwrap_or_default();
            let panel = cx.new(|cx| FoldersPanel::new(id, folders, window, cx));
            cx.subscribe(&panel, |_, _, _: &FoldersChanged, cx| {
                cx.emit(HeaderEvent::Changed);
            })
            .detach();
            self.folders_panel = Some(panel);
            self.open_menu = Some(OpenMenu::Folders);
        }
        cx.notify();
    }

    fn toggle_tools(&mut self, cx: &mut Context<Self>) {
        if self.open_menu == Some(OpenMenu::Tools) {
            self.open_menu = None;
        } else {
            let id = self.id.clone();
            let panel = cx.new(|cx| ToolsPanel::new(id, cx));
            cx.subscribe(&panel, |_, _, _: &ToolsChanged, cx| {
                cx.emit(HeaderEvent::Changed);
            })
            .detach();
            self.tools_panel = Some(panel);
            self.open_menu = Some(OpenMenu::Tools);
        }
        cx.notify();
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = None;
        let title = self
            .head
            .as_ref()
            .map(|h| crate::agents::words::visible(&h.title))
            .unwrap_or_else(|| "this workstream".into());
        let id = self.id.clone();
        let weak = cx.weak_entity();
        dialogs::confirm(
            dialogs::Confirm {
                title: format!("Delete “{title}”?"),
                body: "This removes the workstream and its promises from Armageddon.".into(),
                action: "Delete",
                state: std::rc::Rc::new(|cx| {
                    if Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate)) {
                        ButtonState::Ready
                    } else {
                        ButtonState::Disabled
                    }
                }),
                on_confirm: std::rc::Rc::new(move |_, cx| {
                    let Some(store) = Store::global(cx) else {
                        return;
                    };
                    let params = DeleteWorkstream { id: id.clone() };
                    let fut = store.update(cx, |s, _| s.delete_workstream(&params));
                    let weak = weak.clone();
                    cx.spawn(async move |cx| {
                        let result = fut.await;
                        let _ = weak.update(cx, |this, cx| match result {
                            Ok(_) => cx.emit(HeaderEvent::Deleted),
                            Err(e) => {
                                this.error = Some(call_error(&e).to_owned());
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }),
            },
            window,
            cx,
        );
        cx.notify();
    }
}

impl Render for WorkstreamHeader {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let can_operate = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
        let head = self.head.clone();
        let title_text = head
            .as_ref()
            .map(|h| crate::agents::words::visible(&h.title))
            .unwrap_or_else(|| "Workstream".into());
        let current_state = head.as_ref().map_or(WorkstreamState::Next, |h| h.state);
        let current_priority = head.as_ref().map_or(Priority::Normal, |h| h.priority);
        let folder_count = head.as_ref().map_or(0, |h| h.folders.len());
        let today = Clock::current(cx)
            .to_zoned_datetime(TimeZone::system())
            .date();
        let counts = promise_counts(&self.commitments, today);
        let overdue_count = counts
            .overdue
            .max(head.as_ref().map_or(0, |h| h.promises_due as usize));
        let open_menu = self.open_menu;

        let title_el = if self.editing_title
            && let Some(input) = &self.title_input
        {
            h_flex()
                .gap(px(6.))
                .items_center()
                .min_w(px(220.))
                .child(div().flex_1().child(Input::new(input).xsmall().typed()))
                .child(
                    button(
                        "ws-title-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Small,
                        ButtonState::Ready,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.save_title(cx))),
                )
                .child(
                    button(
                        "ws-title-cancel",
                        "Cancel",
                        ButtonKind::Plain,
                        ButtonHeight::Small,
                        ButtonState::Ready,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.editing_title = false;
                        this.title_input = None;
                        this.error = None;
                        cx.notify();
                    })),
                )
                .into_any_element()
        } else {
            h_flex()
                .id("ws-title-btn")
                .gap(px(6.))
                .items_center()
                .min_w_0()
                .when(can_operate, |el| {
                    el.cursor_pointer()
                        .rounded(px(6.))
                        .px(px(6.))
                        .py(px(2.))
                        .ml(px(-6.))
                        .hover(|s| s.bg(theme.accent))
                        .on_click(cx.listener(|this, _, w, cx| this.begin_edit_title(w, cx)))
                })
                .child(
                    text(22., 600, theme.foreground, title_text)
                        .truncate()
                        .min_w_0(),
                )
                .into_any_element()
        };

        let chip = |id: &'static str, label: String, active: bool| {
            h_flex()
                .id(id)
                .h(px(28.))
                .px(px(10.))
                .gap(px(5.))
                .rounded(px(6.))
                .bg(if active {
                    theme.accent
                } else {
                    theme.background
                })
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(|s| s.bg(theme.accent))
                .items_center()
                .child(
                    text(13., 400, theme.foreground, label)
                        .truncate()
                        .max_w(px(260.))
                        .when(id == "ws-folders-btn" && folder_count > 0, |t| t.mono()),
                )
        };

        let state_menu = (open_menu == Some(OpenMenu::State)).then(|| {
            v_flex()
                .id("ws-state-menu")
                .absolute()
                .top(px(32.))
                .left_0()
                .w(px(150.))
                .p(px(4.))
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .rounded(px(8.))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.open_menu = None;
                    cx.notify();
                }))
                .children(STATES.into_iter().map(|(st, label)| {
                    let selected = st == current_state;
                    h_flex()
                        .id(SharedString::from(format!("ws-state-{label}")))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.accent))
                        .child(text(13., 400, theme.foreground, label))
                        .when(selected, |r| r.child(icon("check", 14, theme.foreground)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update(
                                UpdateWorkstream {
                                    id: this.id.clone(),
                                    title: None,
                                    goal: None,
                                    state: Some(st),
                                    priority: None,
                                },
                                cx,
                            );
                        }))
                }))
        });

        let priority_menu = (open_menu == Some(OpenMenu::Priority)).then(|| {
            v_flex()
                .id("ws-priority-menu")
                .absolute()
                .top(px(32.))
                .left_0()
                .w(px(140.))
                .p(px(4.))
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .rounded(px(8.))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.open_menu = None;
                    cx.notify();
                }))
                .children(PRIORITIES.into_iter().map(|(prio, label)| {
                    let selected = prio == current_priority;
                    h_flex()
                        .id(SharedString::from(format!("ws-priority-{label}")))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.accent))
                        .child(text(13., 400, theme.foreground, label))
                        .when(selected, |r| r.child(icon("check", 14, theme.foreground)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update(
                                UpdateWorkstream {
                                    id: this.id.clone(),
                                    title: None,
                                    goal: None,
                                    state: None,
                                    priority: Some(prio),
                                },
                                cx,
                            );
                        }))
                }))
        });

        let overflow_menu = (open_menu == Some(OpenMenu::Overflow)).then(|| {
            v_flex()
                .id("ws-overflow-menu")
                .absolute()
                .top(px(32.))
                .right_0()
                .w(px(190.))
                .p(px(4.))
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .rounded(px(8.))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.open_menu = None;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .id("ws-delete-action")
                        .h(px(30.))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(6.))
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.accent))
                        .child(icon("trash", 14, states.failed.foreground.0))
                        .child(text(
                            13.,
                            400,
                            states.failed.foreground.0,
                            "Delete workstream",
                        ))
                        .on_click(cx.listener(|this, _, w, cx| this.confirm_delete(w, cx))),
                )
        });

        v_flex()
            .w_full()
            .flex_none()
            .px(px(28.))
            .pt(px(18.))
            .pb(px(12.))
            .gap(px(12.))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.))
                    .child(div().flex_1().min_w_0().child(title_el))
                    .child(
                        h_flex()
                            .id("ws-search")
                            .size(px(32.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .justify_center()
                            .hover(|s| s.bg(theme.accent))
                            .child(icon("search", 16, theme.muted_foreground))
                            .on_click(|_, w, cx| {
                                w.dispatch_action(Box::new(crate::keys::ShowPalette), cx)
                            }),
                    )
                    .child(
                        button(
                            "ws-chat-toggle",
                            if self.chat_collapsed {
                                "Show chat"
                            } else {
                                "Hide chat"
                            },
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            ButtonState::Ready,
                            cx,
                        )
                        .debug_selector(|| "ws-chat-toggle".into())
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HeaderEvent::ToggleChat))),
                    )
                    .when(can_operate, |row| {
                        row.child(
                            div()
                                .relative()
                                .child(
                                    h_flex()
                                        .id("ws-overflow-btn")
                                        .size(px(32.))
                                        .border_1()
                                        .border_color(theme.border)
                                        .rounded(px(6.))
                                        .justify_center()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.accent))
                                        .child(icon("ellipsis", 16, theme.muted_foreground))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_menu =
                                                if this.open_menu == Some(OpenMenu::Overflow) {
                                                    None
                                                } else {
                                                    Some(OpenMenu::Overflow)
                                                };
                                            cx.notify();
                                        })),
                                )
                                .children(
                                    overflow_menu.map(|m| gpui::deferred(m).with_priority(2)),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        div()
                            .relative()
                            .child(
                                chip(
                                    "ws-state-btn",
                                    state_name(current_state).to_owned(),
                                    open_menu == Some(OpenMenu::State),
                                )
                                .child(icon("chevron-down", 12, theme.muted_foreground))
                                .when(can_operate, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| {
                                        this.open_menu = if this.open_menu == Some(OpenMenu::State)
                                        {
                                            None
                                        } else {
                                            Some(OpenMenu::State)
                                        };
                                        cx.notify();
                                    }))
                                }),
                            )
                            .children(state_menu.map(|m| gpui::deferred(m).with_priority(2))),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                chip(
                                    "ws-priority-btn",
                                    priority_name(current_priority).to_owned(),
                                    open_menu == Some(OpenMenu::Priority),
                                )
                                .child(icon("chevron-down", 12, theme.muted_foreground))
                                .when(can_operate, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| {
                                        this.open_menu =
                                            if this.open_menu == Some(OpenMenu::Priority) {
                                                None
                                            } else {
                                                Some(OpenMenu::Priority)
                                            };
                                        cx.notify();
                                    }))
                                }),
                            )
                            .children(priority_menu.map(|m| gpui::deferred(m).with_priority(2))),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                chip(
                                    "ws-promises-btn",
                                    if counts.active == 0 {
                                        "Promises".to_owned()
                                    } else {
                                        format!(
                                            "{} promise{}",
                                            counts.active,
                                            if counts.active == 1 { "" } else { "s" }
                                        )
                                    },
                                    open_menu == Some(OpenMenu::Promises),
                                )
                                .when(overdue_count > 0, |el| {
                                    el.child(text(
                                        13.,
                                        400,
                                        states.needs_you.foreground.0,
                                        format!("· {overdue_count} due"),
                                    ))
                                })
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.toggle_promises(w, cx);
                                    },
                                )),
                            )
                            .when(open_menu == Some(OpenMenu::Promises), |d| {
                                d.children(self.promises_panel.clone().map(|panel| {
                                    gpui::deferred(
                                        div()
                                            .absolute()
                                            .top(px(32.))
                                            .left_0()
                                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                                this.open_menu = None;
                                                cx.notify();
                                            }))
                                            .child(panel),
                                    )
                                    .with_priority(2)
                                }))
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                chip(
                                    "ws-folders-btn",
                                    folder_summary(
                                        head.as_ref().map_or(&[], |h| h.folders.as_slice()),
                                    ),
                                    open_menu == Some(OpenMenu::Folders),
                                )
                                .when(folder_count == 0, |d| {
                                    d.child(icon("folder", 12, theme.muted_foreground))
                                })
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.toggle_folders(w, cx);
                                    },
                                )),
                            )
                            .when(open_menu == Some(OpenMenu::Folders), |d| {
                                d.children(self.folders_panel.clone().map(|panel| {
                                    gpui::deferred(
                                        div()
                                            .absolute()
                                            .top(px(32.))
                                            .left_0()
                                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                                this.open_menu = None;
                                                cx.notify();
                                            }))
                                            .child(panel),
                                    )
                                    .with_priority(2)
                                }))
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .child({
                                let override_count =
                                    head.as_ref().map_or(0, |h| h.tool_overrides_count);
                                chip(
                                    "ws-tools-btn",
                                    tools_summary(override_count),
                                    open_menu == Some(OpenMenu::Tools),
                                )
                                .debug_selector(|| "ws-tools-btn".into())
                                .when(override_count == 0, |d| {
                                    d.child(icon("terminal", 12, theme.muted_foreground))
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.toggle_tools(cx);
                                    },
                                ))
                            })
                            .when(open_menu == Some(OpenMenu::Tools), |d| {
                                d.children(self.tools_panel.clone().map(|panel| {
                                    gpui::deferred(
                                        div()
                                            .absolute()
                                            .top(px(32.))
                                            .left_0()
                                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                                this.open_menu = None;
                                                cx.notify();
                                            }))
                                            .child(panel),
                                    )
                                    .with_priority(2)
                                }))
                            }),
                    ),
            )
            .when_some(self.error.clone(), |v, err| {
                v.child(
                    h_flex()
                        .px(px(20.))
                        .py(px(6.))
                        .bg(theme.secondary)
                        .child(text(12., 400, states.failed.foreground.0, err)),
                )
            })
    }
}

fn folder_summary(folders: &[String]) -> String {
    let Some(first) = folders.first() else {
        return "Folders".into();
    };
    let home = crate::home::proposal_card::current_home_dir();
    let folder = crate::home::proposal_card::display_folder_path(first, home.as_deref());
    if folders.len() > 1 {
        format!("{folder} +{}", folders.len() - 1)
    } else {
        folder
    }
}
