//! Promises (commitments) popover and pure state helpers for a workstream.

use armageddon_proto::Actor;
use armageddon_proto::local_api::workstreams::{
    AddCommitment, Commitment, DeleteCommitment, MAX_COMMITMENT_CHARS, UpdateCommitment,
};
use armageddon_proto::local_api::{Capability, CommitmentId, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::api::{store::Store, words::call_error};
use crate::clock::Clock;
use crate::theme::States;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

/// Emitted when commitments change so the split view refreshes its workstream page.
pub(crate) struct PromisesChanged;

/// Pure summary counts for the header button badge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PromiseCounts {
    pub active: usize,
    pub overdue: usize,
}

pub(crate) fn promise_counts(commitments: &[Commitment], today: Date) -> PromiseCounts {
    let mut counts = PromiseCounts::default();
    for c in commitments {
        if c.done_at.is_none() {
            counts.active += 1;
            if c.due.is_some_and(|d| d <= today) {
                counts.overdue += 1;
            }
        }
    }
    counts
}

/// Parse an optional civil date string (`YYYY-MM-DD`).
pub(crate) fn parse_due(raw: &str) -> Result<Option<Date>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<Date>()
        .map(Some)
        .map_err(|_| "Use YYYY-MM-DD for due date.")
}

/// Validate promise text and optional due date, returning normalized values.
pub(crate) fn validate_promise(
    text: &str,
    recipient: &str,
    due: &str,
) -> Result<(String, Option<Actor>, Option<Date>), &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Enter what you promised.");
    }
    if trimmed.chars().count() > MAX_COMMITMENT_CHARS {
        return Err("Promise text is too long.");
    }
    let to = {
        let name = recipient.trim();
        if name.is_empty() {
            None
        } else {
            let id = name
                .parse()
                .map_err(|_| "Recipient name contains invalid characters.")?;
            Some(Actor {
                id,
                name: name.to_owned(),
                display_name: Some(name.to_owned()),
                is_me: false,
                is_bot: false,
            })
        }
    };
    let date = parse_due(due)?;
    Ok((trimmed.to_owned(), to, date))
}

struct Editor {
    id: CommitmentId,
    text: Entity<InputState>,
    to: Entity<InputState>,
    due: Entity<InputState>,
}

pub(crate) struct PromisesPanel {
    workstream_id: WorkstreamId,
    commitments: Vec<Commitment>,
    add_text: Entity<InputState>,
    add_to: Entity<InputState>,
    add_due: Entity<InputState>,
    editing: Option<Editor>,
    busy: bool,
    error: Option<String>,
}

impl EventEmitter<PromisesChanged> for PromisesPanel {}

impl PromisesPanel {
    pub(crate) fn new(
        workstream_id: WorkstreamId,
        commitments: Vec<Commitment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let add_text = cx.new(|cx| InputState::new(window, cx).placeholder("What you promised…"));
        let add_to = cx.new(|cx| InputState::new(window, cx).placeholder("To (optional)"));
        let add_due = cx.new(|cx| InputState::new(window, cx).placeholder("YYYY-MM-DD"));
        Self {
            workstream_id,
            commitments,
            add_text,
            add_to,
            add_due,
            editing: None,
            busy: false,
            error: None,
        }
    }

    pub(crate) fn set_commitments(&mut self, commitments: Vec<Commitment>, cx: &mut Context<Self>) {
        if !self.busy {
            self.commitments = commitments;
            cx.notify();
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            cx.notify();
            return;
        };
        if self.busy {
            return;
        }
        let raw_text = self.add_text.read(cx).value().to_string();
        let raw_to = self.add_to.read(cx).value().to_string();
        let raw_due = self.add_due.read(cx).value().to_string();
        let (text_val, to, due) = match validate_promise(&raw_text, &raw_to, &raw_due) {
            Ok(v) => v,
            Err(msg) => {
                self.error = Some(msg.to_owned());
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.error = None;
        let params = AddCommitment {
            workstream: self.workstream_id.clone(),
            to,
            text: text_val,
            due,
        };
        let fut = store.update(cx, |s, _| s.add_commitment(&params));
        self.add_text
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.add_to
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.add_due
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(c) => {
                        this.commitments.push(c);
                        this.error = None;
                        cx.emit(PromisesChanged);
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

    fn start_edit(&mut self, c: &Commitment, window: &mut Window, cx: &mut Context<Self>) {
        let initial_text = c.text.clone();
        let initial_to =
            c.to.as_ref()
                .map(|a| a.display_name.clone().unwrap_or_else(|| a.name.clone()))
                .unwrap_or_default();
        let initial_due = c.due.map(|d| d.to_string()).unwrap_or_default();
        let text = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("What you promised…");
            s.set_value(initial_text, window, cx);
            s
        });
        let to = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("To (optional)");
            s.set_value(initial_to, window, cx);
            s
        });
        let due = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("YYYY-MM-DD");
            s.set_value(initial_due, window, cx);
            s
        });
        self.editing = Some(Editor {
            id: c.id.clone(),
            text,
            to,
            due,
        });
        self.error = None;
        cx.notify();
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editing else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            cx.notify();
            return;
        };
        if self.busy {
            return;
        }
        let raw_text = editor.text.read(cx).value().to_string();
        let raw_to = editor.to.read(cx).value().to_string();
        let raw_due = editor.due.read(cx).value().to_string();
        let (text_val, to, due) = match validate_promise(&raw_text, &raw_to, &raw_due) {
            Ok(v) => v,
            Err(msg) => {
                self.error = Some(msg.to_owned());
                cx.notify();
                return;
            }
        };
        let id = editor.id.clone();
        self.busy = true;
        self.error = None;
        let params = UpdateCommitment {
            id: id.clone(),
            to: Some(to),
            text: Some(text_val),
            due: Some(due),
            done: None,
        };
        let fut = store.update(cx, |s, _| s.update_commitment(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(updated) => {
                        if let Some(slot) = this.commitments.iter_mut().find(|c| c.id == id) {
                            *slot = updated;
                        }
                        this.editing = None;
                        this.error = None;
                        cx.emit(PromisesChanged);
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

    fn toggle_done(&mut self, id: CommitmentId, currently_done: bool, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let params = UpdateCommitment {
            id: id.clone(),
            to: None,
            text: None,
            due: None,
            done: Some(!currently_done),
        };
        let fut = store.update(cx, |s, _| s.update_commitment(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(updated) => {
                        if let Some(slot) = this.commitments.iter_mut().find(|c| c.id == id) {
                            *slot = updated;
                        }
                        cx.emit(PromisesChanged);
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

    fn delete(&mut self, id: CommitmentId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let params = DeleteCommitment { id: id.clone() };
        let fut = store.update(cx, |s, _| s.delete_commitment(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        this.commitments.retain(|c| c.id != id);
                        if this.editing.as_ref().is_some_and(|e| e.id == id) {
                            this.editing = None;
                        }
                        cx.emit(PromisesChanged);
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
}

impl Render for PromisesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let can_operate = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
        let today = Clock::current(cx)
            .to_zoned_datetime(TimeZone::system())
            .date();
        let items = self.commitments.clone();
        let vis = crate::agents::words::visible;
        let editing_id = self.editing.as_ref().map(|e| e.id.clone());

        v_flex()
            .id("ws-promises-popover")
            .w(px(380.))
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
                    .child(text(13., 600, theme.foreground, "Promises"))
                    .child(text(
                        12.,
                        400,
                        theme.muted_foreground,
                        format!("{} total", items.len()),
                    )),
            )
            .when(items.is_empty(), |v| {
                v.child(
                    text(12., 400, theme.muted_foreground, "No promises tracked yet.").py(px(4.)),
                )
            })
            .when(!items.is_empty(), |v| {
                v.child(
                    v_flex()
                        .gap(px(6.))
                        .children(items.into_iter().enumerate().map(|(idx, c)| {
                            let is_editing = editing_id.as_ref() == Some(&c.id);
                            if is_editing && let Some(editor) = &self.editing {
                                return v_flex()
                                    .w_full()
                                    .p(px(8.))
                                    .gap(px(6.))
                                    .rounded(px(8.))
                                    .bg(theme.secondary)
                                    .child(Input::new(&editor.text).xsmall().typed())
                                    .child(
                                        h_flex()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Input::new(&editor.to).xsmall().typed()),
                                            )
                                            .child(
                                                div()
                                                    .w(px(120.))
                                                    .child(Input::new(&editor.due).xsmall().mono()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_end()
                                            .gap(px(6.))
                                            .child(
                                                button(
                                                    "ws-promise-edit-cancel",
                                                    "Cancel",
                                                    ButtonKind::Plain,
                                                    ButtonHeight::Small,
                                                    ButtonState::Ready,
                                                    cx,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.editing = None;
                                                    this.error = None;
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                button(
                                                    "ws-promise-edit-save",
                                                    "Save",
                                                    ButtonKind::Primary,
                                                    ButtonHeight::Small,
                                                    if self.busy {
                                                        ButtonState::Busy
                                                    } else {
                                                        ButtonState::Ready
                                                    },
                                                    cx,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_edit(cx);
                                                })),
                                            ),
                                    )
                                    .into_any_element();
                            }
                            let done = c.done_at.is_some();
                            let overdue = !done && c.due.is_some_and(|d| d <= today);
                            let mut meta_parts = Vec::new();
                            if let Some(to) = &c.to {
                                meta_parts
                                    .push(vis(to.display_name.as_deref().unwrap_or(&to.name)));
                            }
                            if let Some(due) = c.due {
                                meta_parts.push(format!("by {due}"));
                            }
                            let id_toggle = c.id.clone();
                            let id_del = c.id.clone();
                            let c_edit = c.clone();
                            h_flex()
                                .w_full()
                                .items_start()
                                .gap(px(8.))
                                .p(px(8.))
                                .rounded(px(8.))
                                .bg(theme.secondary)
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ws-promise-toggle-{idx}")))
                                        .mt(px(2.))
                                        .cursor_pointer()
                                        .child(icon(
                                            if done { "circle-check" } else { "circle" },
                                            16,
                                            if done {
                                                states.good.foreground.0
                                            } else if overdue {
                                                states.needs_you.foreground.0
                                            } else {
                                                theme.muted_foreground
                                            },
                                        ))
                                        .when(can_operate, |el| {
                                            el.on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_done(id_toggle.clone(), done, cx);
                                            }))
                                        }),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(
                                            text(
                                                13.,
                                                400,
                                                if done {
                                                    theme.muted_foreground
                                                } else {
                                                    theme.foreground
                                                },
                                                vis(&c.text),
                                            )
                                            .whitespace_normal(),
                                        )
                                        .when(!meta_parts.is_empty(), |v| {
                                            v.child(text(
                                                11.,
                                                400,
                                                if overdue {
                                                    states.needs_you.foreground.0
                                                } else {
                                                    theme.muted_foreground
                                                },
                                                meta_parts.join(" · "),
                                            ))
                                        }),
                                )
                                .when(can_operate, |row| {
                                    row.child(
                                        h_flex()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "ws-promise-edit-{idx}"
                                                    )))
                                                    .p(px(4.))
                                                    .rounded(px(4.))
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(theme.accent))
                                                    .child(icon(
                                                        "pencil",
                                                        12,
                                                        theme.muted_foreground,
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, w, cx| {
                                                            this.start_edit(&c_edit, w, cx);
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "ws-promise-del-{idx}"
                                                    )))
                                                    .p(px(4.))
                                                    .rounded(px(4.))
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(theme.accent))
                                                    .child(icon(
                                                        "trash",
                                                        12,
                                                        theme.muted_foreground,
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.delete(id_del.clone(), cx);
                                                        },
                                                    )),
                                            ),
                                    )
                                })
                                .into_any_element()
                        })),
                )
            })
            .when(can_operate, |v| {
                v.child(div().h(px(1.)).bg(theme.border)).child(
                    v_flex()
                        .gap(px(6.))
                        .child(Input::new(&self.add_text).xsmall().typed())
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.add_to).xsmall().typed()),
                                )
                                .child(
                                    div()
                                        .w(px(116.))
                                        .child(Input::new(&self.add_due).xsmall().mono()),
                                )
                                .child(
                                    button(
                                        "ws-promise-add",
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
                        ),
                )
            })
            .when_some(self.error.clone(), |v, err| {
                v.child(text(12., 400, states.failed.foreground.0, err))
            })
    }
}
