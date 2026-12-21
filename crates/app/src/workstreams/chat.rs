//! Persistent Lead chat on the right of a workstream.
//!
//! Uses `Sessions.open` (`HashMap<SessionId, AgentSession>`) so Lead Chat and a subagent
//! transcript in the Agents tab can stay open together.

use std::collections::HashSet;

use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat, SendMessage};
use armageddon_proto::local_api::agents::{CompactAgent, GetAgent, SessionState, StopAgent};
use armageddon_proto::local_api::{Capability, ProposalId, SessionId, Topic};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::{list, session::Session, transcript, words};
use crate::api::store::Store;
use crate::inbox::{card::attribution_pill, title::row_title};
use crate::theme::States;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LeadChatEvent {
    OpenProposal(ProposalId),
    OpenSubagent(SessionId),
}

pub(crate) struct LeadChat {
    lead_session: Option<SessionId>,
    live_view: Option<Entity<Session>>,
    expanded_batches: HashSet<u64>,
    scroll: ScrollHandle,
    composer: Entity<TextareaState>,
    busy: bool,
    compacting: bool,
    notice: Option<String>,
    error: Option<String>,
}

impl EventEmitter<LeadChatEvent> for LeadChat {}

#[gpui::test]
async fn preparing_a_question_never_sends_or_overwrites_an_existing_draft(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
    });
    let (chat, cx) = cx.add_window_view(|w, cx| LeadChat::new(None, w, cx));
    cx.run_until_parked();
    cx.update(|w, cx| {
        chat.update(cx, |chat, cx| {
            chat.prepare_question("Walk me through this.", w, cx);
            assert_eq!(
                chat.composer.read(cx).value().as_ref(),
                "Walk me through this."
            );
            assert!(chat.notice.is_none());
            assert!(!chat.busy);
            chat.prepare_question("Investigate.", w, cx);
            assert_eq!(
                chat.composer.read(cx).value().as_ref(),
                "Walk me through this."
            );
            assert!(chat.notice.is_some());
            chat.notice = None;
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    chat.read_with(cx, |chat, cx| {
        assert!(chat.composer.read(cx).value().contains('\n'));
        assert!(chat.notice.is_none());
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    chat.read_with(cx, |chat, cx| {
        assert!(chat.notice.is_some());
        assert!(
            chat.composer
                .read(cx)
                .value()
                .contains("Walk me through this.")
        );
    });
}

impl LeadChat {
    pub(crate) fn new(
        lead_session: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 7)
                .placeholder("Message the Lead")
        });
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        let mut this = Self {
            lead_session: None,
            live_view: None,
            expanded_batches: HashSet::new(),
            scroll: ScrollHandle::new(),
            composer,
            busy: false,
            compacting: false,
            notice: None,
            error: None,
        };
        this.set_session(lead_session, cx);
        this
    }

    pub(crate) fn set_session(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        if self.lead_session == session {
            return;
        }
        let prev = self.lead_session.take();
        self.live_view = None;
        self.expanded_batches.clear();
        self.notice = None;
        self.error = None;
        if let Some(store) = Store::global(cx) {
            if let Some(old_id) = prev {
                store.update(cx, |s, cx| s.unwatch(&Topic::Agent(old_id), cx));
            }
            if let Some(new_id) = session.clone() {
                self.lead_session = Some(new_id.clone());
                let fut = store.update(cx, |s, _| {
                    s.call(&GetAgent {
                        session: new_id.clone(),
                    })
                });
                cx.spawn(async move |this, cx| {
                    let got = fut.await;
                    let _ = this.update(cx, |this, cx| {
                        if this.lead_session.as_ref() != Some(&new_id) {
                            return;
                        }
                        if let Some(store) = Store::global(cx) {
                            store.update(cx, |s, cx| {
                                match got {
                                    Ok(page) if page.head.id == new_id => {
                                        s.sessions_mut().session_snapshot(&new_id, Some(page));
                                    }
                                    Ok(_) => {
                                        this.error = Some("Couldn't load Lead session.".into());
                                    }
                                    Err(e) => {
                                        this.error = Some(crate::agents::error(&e));
                                    }
                                }
                                s.watch(Topic::Agent(new_id), cx);
                            });
                        }
                        this.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                })
                .detach();
            }
        } else {
            self.lead_session = session;
        }
        cx.notify();
    }

    fn toggle_batch(&mut self, n: u64, cx: &mut Context<Self>) {
        if !self.expanded_batches.remove(&n) {
            self.expanded_batches.insert(n);
        }
        cx.notify();
    }

    fn compact(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.lead_session.clone() else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.compacting {
            return;
        }
        self.compacting = true;
        self.error = None;
        let fut = store.update(cx, |s, _| s.compact_agent(&CompactAgent { session: id }));
        cx.spawn(async move |this, cx| {
            let got = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.compacting = false;
                if let Err(e) = got {
                    this.error = Some(crate::api::words::call_error(&e).to_owned());
                } else {
                    this.notice = Some("Conversation compacted.".into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.lead_session.clone() else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let fut = store.update(cx, |s, _| s.call(&StopAgent { session: id }));
        cx.spawn(async move |this, cx| {
            let got = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                if let Err(e) = got {
                    this.error = Some(crate::api::words::call_error(&e).to_owned());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.lead_session.clone() else {
            return;
        };
        let page =
            Store::global(cx).and_then(|s| s.read(cx).client().sessions.open_session(&id).cloned());
        let session_view = cx.new(|cx| Session::new(id, page, window, cx));
        self.live_view = Some(session_view);
        self.error = None;
        cx.notify();
    }

    /// From the review menu. Never send automatically or overwrite a typed message.
    pub(super) fn prepare_question(
        &mut self,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live_view = None;
        if self.composer.read(cx).value().is_empty() && !self.busy {
            self.composer
                .update(cx, |input, cx| input.set_value(prompt, window, cx));
            self.notice = None;
        } else {
            self.notice = Some("Finish your message first, then ask about the proposal.".into());
        }
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text_val = self.composer.read(cx).value().to_string();
        if text_val.trim().is_empty() {
            return;
        }
        let Some(id) = self.lead_session.clone() else {
            // Preserve the user's draft message when no Lead session exists yet.
            self.notice = Some(
                "Lead session hasn't started yet. Your message is kept here until it's ready."
                    .into(),
            );
            cx.notify();
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        self.error = None;
        let params = SendMessage {
            session: id.clone(),
            text: text_val,
        };
        let fut = store.update(cx, |s, _| s.call(&params));
        cx.spawn_in(window, async move |this, cx| {
            let got = fut.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match got {
                    Ok(entry) => {
                        // A late reply must never clear a new message.
                        if this.lead_session.as_ref() == Some(&id)
                            && this.composer.read(cx).value().as_ref() == params.text
                        {
                            this.composer
                                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        }
                        if let Some(store) = Store::global(cx) {
                            store.update(cx, |s, _| {
                                s.sessions_mut().push(
                                    &id,
                                    armageddon_proto::local_api::agents::SessionChange::Entry {
                                        entry: Box::new(entry),
                                    },
                                );
                            });
                        }
                        this.error = None;
                        this.scroll.scroll_to_bottom();
                    }
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_entry(
        &self,
        entry: &Entry,
        prev: Option<&Entry>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let vis = words::visible;
        match &entry.what {
            EntryWhat::EventBatch { events } => {
                let n = entry.n;
                let expanded = self.expanded_batches.contains(&n);
                let count = events.len();
                let header_label = if count == 1 {
                    "1 event arrived".to_owned()
                } else {
                    format!("{count} events arrived")
                };
                v_flex()
                    .w_full()
                    .rounded(px(8.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("ws-batch-{n}")))
                            .w_full()
                            .px(px(10.))
                            .py(px(7.))
                            .gap(px(6.))
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.accent))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_batch(n, cx)))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(icon("bell", 12, theme.muted_foreground))
                                    .child(text(12., 500, theme.foreground, header_label)),
                            )
                            .child(icon(
                                if expanded {
                                    "chevron-up"
                                } else {
                                    "chevron-down"
                                },
                                12,
                                theme.muted_foreground,
                            )),
                    )
                    .when(expanded, |box_el| {
                        box_el.child(v_flex().px(px(10.)).pb(px(8.)).gap(px(4.)).children(
                            events.iter().map(|ev| {
                                let title = ev
                                    .event
                                    .title
                                    .as_deref()
                                    .or_else(|| ev.event.text.as_ref().map(|t| t.as_str()))
                                    .unwrap_or_else(|| ev.event.kind.as_str());
                                let source =
                                    crate::identity::source_display_name(ev.bridge.as_str());
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(text(11., 500, theme.muted_foreground, source))
                                    .child(
                                        text(12., 400, theme.foreground, vis(title))
                                            .truncate()
                                            .flex_1()
                                            .min_w_0(),
                                    )
                            }),
                        ))
                    })
                    .into_any_element()
            }
            EntryWhat::ProposalCreated { proposal } => {
                let bridges = Store::global(cx)
                    .map(|s| s.read(cx).bridges().to_vec())
                    .unwrap_or_default();
                let title = vis(&row_title(proposal, &bridges));
                let prop_id = proposal.id.clone();
                let pill = attribution_pill(proposal);
                let needs_you = proposal.needs_you;
                h_flex()
                    .id(SharedString::from(format!("ws-prop-chip-{}", entry.n)))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.accent))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(LeadChatEvent::OpenProposal(prop_id.clone()));
                    }))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .when(needs_you, |r| {
                                r.child(crate::ui::dot(states.needs_you.solid.0))
                            })
                            .when(!needs_you, |r| {
                                r.child(icon("inbox", 14, theme.muted_foreground))
                            })
                            .child(
                                text(12., 500, theme.foreground, title)
                                    .truncate()
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .when_some(pill, |r, label| {
                                r.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(999.))
                                        .bg(theme.background)
                                        .child(text(11., 400, theme.muted_foreground, label)),
                                )
                            }),
                    )
                    .child(icon("chevron-right", 14, theme.muted_foreground))
                    .into_any_element()
            }
            EntryWhat::SubagentSpawned { session, label } => {
                let target = session.clone();
                h_flex()
                    .id(SharedString::from(format!("ws-subagent-chip-{}", entry.n)))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.accent))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(LeadChatEvent::OpenSubagent(target.clone()));
                    }))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .child(icon("square-terminal", 14, theme.muted_foreground))
                            .child(
                                text(12., 500, theme.foreground, vis(label))
                                    .truncate()
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                    .child(icon("chevron-right", 14, theme.muted_foreground))
                    .into_any_element()
            }
            EntryWhat::Compacted { summary } => v_flex()
                .w_full()
                .gap(px(4.))
                .py(px(6.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(div().flex_1().h(px(1.)).bg(theme.border))
                        .child(text(11., 500, theme.muted_foreground, "Compacted"))
                        .child(div().flex_1().h(px(1.)).bg(theme.border)),
                )
                .when_some(summary.as_deref(), |v, s| {
                    v.child(text(11., 400, theme.muted_foreground, vis(s)).whitespace_normal())
                })
                .into_any_element(),
            _ => transcript::entry(entry, prev, None, cx),
        }
    }
}

impl Render for LeadChat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let failed_color = States::current(cx).failed.foreground.0;

        if let Some(live) = self.live_view.clone() {
            return v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h(px(40.))
                        .px(px(12.))
                        .border_b_1()
                        .border_color(theme.border)
                        .justify_between()
                        .items_center()
                        .child(text(12., 600, theme.foreground, "Lead session"))
                        .child(
                            button(
                                "ws-lead-back-chat",
                                "Back to chat",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.live_view = None;
                                cx.notify();
                            })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(live))
                .into_any_element();
        }

        let (head_state, entries) = match (&self.lead_session, Store::global(cx)) {
            (Some(id), Some(store)) => {
                let s = store.read(cx);
                match s.client().sessions.open_session(id) {
                    Some(page) => (Some(page.head.state.clone()), page.entries.clone()),
                    None => (None, Vec::new()),
                }
            }
            _ => (None, Vec::new()),
        };

        let is_working = matches!(head_state, Some(SessionState::Working { .. }));
        let can_operate = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
        let can_decide = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Decide));
        let has_session = self.lead_session.is_some();

        let status_strip = match &head_state {
            Some(st) => {
                let status = words::status(st);
                h_flex()
                    .gap(px(6.))
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .child(list::glyph(status.glyph, cx))
                    .child(text(13., 600, theme.foreground, "Lead").flex_none())
                    .child(
                        text(12., 400, list::color(status.tone, cx), status.word)
                            .min_w_0()
                            .truncate(),
                    )
                    .into_any_element()
            }
            None => h_flex()
                .gap(px(6.))
                .min_w_0()
                .flex_1()
                .items_center()
                .child(icon("message-square", 14, theme.muted_foreground))
                .child(text(13., 600, theme.foreground, "Lead").flex_none())
                .child(
                    text(
                        12.,
                        400,
                        theme.muted_foreground,
                        if has_session {
                            "Loading…"
                        } else {
                            "Not started"
                        },
                    )
                    .min_w_0()
                    .truncate(),
                )
                .into_any_element(),
        };

        let rendered_entries: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let prev = i.checked_sub(1).and_then(|idx| entries.get(idx));
                self.render_entry(e, prev, cx)
            })
            .collect();

        v_flex()
            .id("ws-lead-chat")
            .size_full()
            .child(
                h_flex()
                    .h(px(52.))
                    .flex_none()
                    .px(px(16.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(theme.border)
                    .justify_between()
                    .items_center()
                    .child(status_strip)
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .items_center()
                            .when(has_session && can_operate, |row| {
                                row.child(
                                    button(
                                        "ws-lead-compact",
                                        "Compact",
                                        ButtonKind::Plain,
                                        ButtonHeight::Small,
                                        if self.compacting {
                                            ButtonState::Busy
                                        } else {
                                            ButtonState::Ready
                                        },
                                        cx,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.compact(cx))),
                                )
                            })
                            .when(has_session && can_decide, |row| {
                                row.child(
                                    h_flex()
                                        .id("ws-lead-open-live")
                                        .h(px(26.))
                                        .px(px(8.))
                                        .gap(px(4.))
                                        .rounded(px(6.))
                                        .border_1().border_color(theme.border)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.accent))
                                        .items_center()
                                        .child(icon("square-terminal", 12, theme.foreground))
                                        .child(text(11., 500, theme.foreground, "Open live"))
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            this.open_live(w, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id("ws-lead-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(14.))
                    .py(px(12.))
                    .child(if rendered_entries.is_empty() {
                        v_flex()
                            .w_full()
                            .py(px(32.))
                            .gap(px(6.))
                            .items_center()
                            .child(icon("message-square", 20, theme.muted_foreground))
                            .child(text(
                                13.,
                                500,
                                theme.foreground,
                                if has_session {
                                    "No messages yet"
                                } else {
                                    "Start a conversation with Lead"
                                },
                            ))
                            .child(
                                text(
                                    12.,
                                    400,
                                    theme.muted_foreground,
                                    "Ask for context, draft replies, or spawn subagents for this workstream.",
                                )
                                .whitespace_normal(),
                            )
                            .into_any_element()
                    } else {
                        v_flex()
                            .w_full()
                            .gap(px(10.))
                            .children(rendered_entries)
                            .into_any_element()
                    }),
            )
            .when_some(self.notice.clone(), |v, msg| {
                v.child(
                    div()
                        .px(px(14.))
                        .py(px(6.))
                        .bg(theme.secondary)
                        .border_t_1()
                        .border_color(theme.border)
                        .child(text(12., 400, theme.muted_foreground, msg).whitespace_normal()),
                )
            })
            .when_some(self.error.clone(), |v, err| {
                v.child(
                    div()
                        .px(px(14.))
                        .py(px(6.))
                        .bg(theme.secondary)
                        .border_t_1()
                        .border_color(theme.border)
                        .child(text(12., 400, failed_color, err).whitespace_normal()),
                )
            })
            .child(
                v_flex()
                    .flex_none()
                    .p(px(14.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        crate::ui::field_box(crate::ui::FieldLook {
                            focused: self.composer.focus_handle(cx).is_focused(window),
                            ..Default::default()
                        }, cx)
                            .debug_selector(|| "ws-message".into())
                            .min_h(px(80.))
                            .items_start()
                            .py(px(8.))
                            .capture_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, w, cx| {
                                if e.keystroke.key == "enter" && e.keystroke.modifiers == gpui::Modifiers::secondary_key(cx) {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    if !e.is_held && !e.prefer_character_input {
                                        this.send(w, cx);
                                    }
                                }
                            }))
                            .child(div().typed().min_w_0().flex_1().child(
                                Textarea::new(&self.composer).appearance(false).px_0().py_0()
                                    .text_size(px(13.)).line_height(px(20.)),
                            )),
                    )
                    .child(h_flex().justify_end().gap(px(8.))
                    .when(is_working && can_operate, |row| {
                        row.child(
                            button(
                                "ws-lead-stop",
                                "Stop",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                if self.busy {
                                    ButtonState::Busy
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .child(
                        button(
                            "ws-lead-send",
                            "Send",
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            if self.busy {
                                ButtonState::Busy
                            } else {
                                ButtonState::Ready
                            },
                            cx,
                        )
                        .on_click(cx.listener(|this, _, w, cx| this.send(w, cx))),
                    )),
            )
            .into_any_element()
    }
}
