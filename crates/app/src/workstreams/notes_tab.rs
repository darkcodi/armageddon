//! Notes tab for a single workstream.
//!
//! Displays notes written by you, the Lead, or subagents (newest first, from `workstreams.get`)
//! and lets you add new notes via `workstreams.note`.

use armageddon_proto::local_api::proposals::Author;
use armageddon_proto::local_api::workstreams::{AddNote, MAX_NOTE_CHARS, MAX_NOTES, Note};
use armageddon_proto::local_api::{Capability, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement as _,
    IntoElement, KeyDownEvent, Modifiers, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use crate::agents::words::visible;
use crate::api::{store::Store, words::call_error};
use crate::clock::{self, Clock};
use crate::inbox::look;
use crate::inbox::markdown::{Block, Look, Piece};
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, FieldLook, StyledExt as _, button, icon, text,
};

/// Emitted after a note is added so the workstream split view refreshes from the daemon.
pub(crate) struct NotesChanged;

impl EventEmitter<NotesChanged> for NotesTab {}

/// Display name for a note's author.
pub(crate) fn author_label(by: &Author) -> String {
    match by {
        Author::You => "You".into(),
        Author::Lead { .. } => "Lead".into(),
        Author::Subagent { label, .. } => {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                "Subagent".into()
            } else {
                visible(trimmed)
            }
        }
        Author::Categorizer => "Categorizer".into(),
        Author::Dev => "Dev".into(),
    }
}

/// Validates and trims note text against [`MAX_NOTE_CHARS`].
pub(crate) fn validate_note(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a note.");
    }
    if trimmed.chars().count() > MAX_NOTE_CHARS {
        return Err("Enter a note of up to 4,000 characters.");
    }
    Ok(trimmed.to_owned())
}

/// Splits literal note text into plain paragraphs with control/bidi characters escaped.
fn plain_paragraphs(s: &str) -> Vec<Block> {
    visible(s)
        .split("\n\n")
        .map(|part| {
            Block::Text(vec![Piece {
                text: part.into(),
                look: Look::default(),
            }])
        })
        .collect()
}

pub(crate) struct NotesTab {
    workstream_id: WorkstreamId,
    notes: Vec<Note>,
    notes_more: u32,
    loaded: bool,
    load_error: Option<String>,
    composer: Entity<TextareaState>,
    busy: bool,
    error: Option<String>,
}

impl NotesTab {
    pub(crate) fn new(
        workstream_id: WorkstreamId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let can_operate = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
        let composer = cx.new(|cx| {
            let mut area = TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Add a note…");
            area.set_disabled(!can_operate, cx);
            area
        });
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |this, store, cx| {
                let disabled = this.busy || !store.read(cx).can(Capability::Operate);
                this.composer
                    .update(cx, |area, cx| area.set_disabled(disabled, cx));
                cx.notify();
            })
            .detach();
        }
        Self {
            workstream_id,
            notes: Vec::new(),
            notes_more: 0,
            loaded: false,
            load_error: None,
            composer,
            busy: false,
            error: None,
        }
    }

    pub(crate) fn sync(&mut self, notes: Vec<Note>, notes_more: u32, cx: &mut Context<Self>) {
        self.notes = notes;
        self.notes_more = notes_more;
        self.loaded = true;
        self.load_error = None;
        cx.notify();
    }

    pub(crate) fn set_load_error(&mut self, err: String, cx: &mut Context<Self>) {
        if !self.loaded {
            self.load_error = Some(err);
            cx.notify();
        }
    }

    pub(crate) fn total_count(&self) -> usize {
        self.notes.len().saturating_add(self.notes_more as usize)
    }

    #[cfg(test)]
    pub(crate) fn notes(&self) -> &[Note] {
        &self.notes
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn composer(&self) -> &Entity<TextareaState> {
        &self.composer
    }

    fn set_composer_disabled(&self, disabled: bool, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |area, cx| area.set_disabled(disabled, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            cx.notify();
            return;
        };
        if !store.read(cx).can(Capability::Operate) {
            return;
        }
        let raw = self.composer.read(cx).value().to_string();
        let text_val = match validate_note(&raw) {
            Ok(v) => v,
            Err(msg) => {
                self.error = Some(msg.to_owned());
                cx.notify();
                return;
            }
        };
        let params = AddNote {
            id: self.workstream_id.clone(),
            text: text_val,
        };
        if params.check().is_err() {
            self.error = Some("Enter a note of up to 4,000 characters.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        self.set_composer_disabled(true, cx);
        let fut = store.update(cx, |s, _| s.call(&params));
        cx.spawn_in(window, async move |this, cx| {
            let result = fut.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let can_operate =
                    Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
                this.set_composer_disabled(!can_operate, cx);
                match result {
                    Ok(note) => {
                        if this.composer.read(cx).value().as_ref() == raw {
                            this.composer
                                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        }
                        if !this.notes.iter().any(|existing| existing.id == note.id) {
                            this.notes.insert(0, note);
                            if this.notes.len() > MAX_NOTES {
                                this.notes.truncate(MAX_NOTES);
                                this.notes_more = this.notes_more.saturating_add(1);
                            }
                        }
                        this.loaded = true;
                        this.load_error = None;
                        this.error = None;
                        cx.emit(NotesChanged);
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

impl Render for NotesTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let store = Store::global(cx);
        let has_store = store.is_some();
        let can_operate = store.is_some_and(|s| s.read(cx).can(Capability::Operate));
        let now = Clock::current(cx);
        let zone = TimeZone::system();

        let canvas_bg = if theme.mode.is_dark() {
            theme.background
        } else {
            states.surface.0
        };
        let card_bg = if theme.mode.is_dark() {
            states.surface.0
        } else {
            theme.background
        };

        let body = if !self.notes.is_empty() {
            let mut list = v_flex().w_full().gap(px(12.));
            for note in &self.notes {
                let id = note.id.as_str().to_owned();
                let author = author_label(&note.by);
                let at = clock::when(note.at.into(), now, &zone);
                list = list.child(
                    v_flex()
                        .id(SharedString::from(format!("ws-note-{id}")))
                        .debug_selector(move || format!("ws-note-{id}"))
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(12.))
                        .bg(card_bg)
                        .px(px(16.))
                        .py(px(14.))
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap(px(12.))
                                .child(
                                    text(12., 500, theme.foreground, author)
                                        .truncate()
                                        .min_w_0(),
                                )
                                .child(
                                    text(12., 400, theme.muted_foreground, at)
                                        .tabular()
                                        .flex_none(),
                                ),
                        )
                        .child(look::rich(
                            &plain_paragraphs(&note.text),
                            13.,
                            theme.foreground,
                            cx,
                        )),
                );
            }
            if self.notes_more > 0 {
                list = list.child(
                    text(
                        12.,
                        400,
                        theme.muted_foreground,
                        format!(
                            "{} older note{} not shown",
                            self.notes_more,
                            if self.notes_more == 1 { "" } else { "s" }
                        ),
                    )
                    .px(px(4.)),
                );
            }
            div()
                .id("ws-notes-scroll")
                .debug_selector(|| "ws-notes-list".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .bg(canvas_bg)
                .px(px(24.))
                .py(px(20.))
                .child(list)
                .into_any_element()
        } else if let Some(err) = self.load_error.clone() {
            v_flex()
                .debug_selector(|| "ws-notes-error".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .px(px(24.))
                .child(icon("circle-alert", 20, states.failed.foreground.0))
                .child(text(13., 500, theme.foreground, "Couldn't load notes"))
                .child(
                    text(12., 400, theme.muted_foreground, err)
                        .whitespace_normal()
                        .text_center(),
                )
                .into_any_element()
        } else if !self.loaded && has_store {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .child(text(13., 400, theme.muted_foreground, "Loading…"))
                .into_any_element()
        } else {
            v_flex()
                .debug_selector(|| "ws-notes-empty".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .px(px(24.))
                .child(icon("file-text", 20, theme.muted_foreground))
                .child(text(13., 500, theme.foreground, "No notes yet"))
                .child(
                    text(
                        12.,
                        400,
                        theme.muted_foreground,
                        "Notes added by you or agents on this workstream appear here.",
                    )
                    .whitespace_normal()
                    .text_center(),
                )
                .into_any_element()
        };

        let save_state = if !can_operate {
            ButtonState::Disabled
        } else if self.busy {
            ButtonState::Busy
        } else {
            ButtonState::Ready
        };

        v_flex()
            .size_full()
            .child(body)
            .when_some(self.error.clone(), |v, err| {
                v.child(
                    div()
                        .debug_selector(|| "ws-note-error".into())
                        .px(px(24.))
                        .py(px(8.))
                        .bg(theme.secondary)
                        .border_t_1()
                        .border_color(theme.border)
                        .child(text(12., 400, states.failed.foreground.0, err).whitespace_normal()),
                )
            })
            .child(
                v_flex()
                    .flex_none()
                    .px(px(24.))
                    .py(px(14.))
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        ui::field_box(
                            FieldLook {
                                focused: self.composer.focus_handle(cx).is_focused(window),
                                disabled: !can_operate || self.busy,
                                ..Default::default()
                            },
                            cx,
                        )
                        .debug_selector(|| "ws-note-input".into())
                        .min_h(px(64.))
                        .items_start()
                        .py(px(8.))
                        .capture_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| {
                            if e.keystroke.key == "enter"
                                && e.keystroke.modifiers == Modifiers::secondary_key(cx)
                            {
                                w.prevent_default();
                                cx.stop_propagation();
                                if !e.is_held && !e.prefer_character_input {
                                    this.submit(w, cx);
                                }
                            }
                        }))
                        .child(
                            div().typed().min_w_0().flex_1().child(
                                Textarea::new(&self.composer)
                                    .appearance(false)
                                    .px_0()
                                    .py_0()
                                    .text_size(px(13.))
                                    .line_height(px(20.)),
                            ),
                        ),
                    )
                    .child(
                        h_flex().justify_end().child(
                            button(
                                "ws-note-save",
                                "Add note",
                                ButtonKind::Primary,
                                ButtonHeight::Regular,
                                save_state,
                                cx,
                            )
                            .debug_selector(|| "ws-note-save".into())
                            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                        ),
                    ),
            )
    }
}
