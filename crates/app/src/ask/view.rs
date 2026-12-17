use super::*;
use crate::{agents::words, inbox::look::cut};
use armageddon_proto::local_api::agents::transcript::OutcomeStatus;
use gpui_component::input::Input;

impl Shell {
    pub(in crate::shell) fn ask_button(&self, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        h_flex()
            .id("ask-toggle")
            .debug_selector(|| "ask-toggle".into())
            .size(px(28.))
            .justify_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(self.ask_open(), |s| s.bg(t.secondary))
            .hover(|s| s.bg(t.secondary_hover))
            .child(icon(
                "message-circle",
                16,
                if self.ask_open() {
                    t.foreground
                } else {
                    t.muted_foreground
                },
            ))
            .on_mouse_down(gpui::MouseButton::Left, |_, w, cx| {
                w.prevent_default();
                cx.stop_propagation()
            })
            .on_click(cx.listener(|s, e: &gpui::ClickEvent, w, cx| {
                if e.click_count() <= 1 {
                    s.toggle_ask(w, cx)
                }
            }))
            .into_any_element()
    }

    pub(in crate::shell) fn ask_panel(&self, w: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let p = self.ask.as_ref().filter(|p| p.open)?;
        let stamp = p.stamp();
        let t = cx.theme();
        let muted = t.muted_foreground;
        let states = States::current(cx);
        let mut panel = v_flex()
            .id("ask-panel")
            .debug_selector(|| "ask-panel".into())
            .key_context("AskPanel")
            .track_focus(&p.focus)
            .tab_group()
            .tab_index(4)
            .tab_stop(false)
            .w(px(360.))
            .h_full()
            .flex_none()
            .occlude()
            .overflow_hidden()
            .when(Self::is_narrow(w), |s| {
                s.absolute().right_0().top_0().shadow_lg()
            })
            .bg(states.chrome.0)
            .border_l_1()
            .border_color(states.border_subtle.0)
            .px(px(16.))
            .pb(px(16.))
            .child(
                h_flex()
                    .flex_none()
                    .h(px(BAR_HEIGHT))
                    .pl(px(4.))
                    .child(text(15., 600, t.foreground, "Ask")),
            );
        if let Some(review) = p.review_panel(cx) {
            return Some(panel.child(review).into_any_element());
        }
        if let Some(body) = &p.evidence {
            return Some(
                panel
                    .child(
                        text(13., 500, t.primary, "Back to conversation")
                            .id("ask-back")
                            .debug_selector(|| "ask-back".into())
                            .focusable()
                            .tab_stop(true)
                            .focus_ring(cx)
                            .cursor_pointer()
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(p) = &mut s.ask {
                                    p.evidence = None;
                                    cx.notify()
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("ask-event")
                            .debug_selector(|| "ask-event".into())
                            .overflow_y_scroll()
                            .flex_1()
                            .min_h_0()
                            .pt(px(12.))
                            .child(text(13., 400, t.foreground, body.clone())),
                    )
                    .into_any_element(),
            );
        }
        if let Some(c) = &p.chip {
            let mark = if matches!(c.selection, AskSelection::Proposal { .. }) {
                "git-pull-request"
            } else {
                "layout-grid"
            };
            panel = panel.child(
                h_flex().flex_none().mb(px(16.)).child(
                    h_flex()
                        .min_w_0()
                        .h(px(24.))
                        .rounded(px(6.))
                        .pl(px(8.))
                        .gap(px(6.))
                        .bg(t.secondary)
                        .child(icon(mark, 12, muted))
                        .child(cut(12., 500, t.foreground, c.label.clone()))
                        .when(p.pending.is_none(), |r| {
                            r.child(
                                h_flex()
                                    .id("ask-clear")
                                    .debug_selector(|| "ask-clear".into())
                                    .focusable()
                                    .tab_stop(true)
                                    .focus_ring(cx)
                                    .size(px(24.))
                                    .flex_none()
                                    .rounded(px(6.))
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.secondary_hover))
                                    .child(icon("x", 12, muted))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        if let Some(p) = &mut s.ask
                                            && p.open
                                            && p.visit == stamp.visit
                                            && p.pending.is_none()
                                        {
                                            p.chip = None;
                                            p.walk = None;
                                            p.input.focus_handle(cx).focus(w, cx);
                                            cx.notify()
                                        }
                                    })),
                            )
                        }),
                ),
            )
        }
        let weak = cx.weak_entity();
        panel = panel.child(
            gpui::list(p.list.clone(), move |i, _, cx| {
                weak.update(cx, |s, cx| s.ask_item(i, cx))
                    .unwrap_or_else(|_| div().into_any_element())
            })
            .flex_1()
            .min_h_0()
            .w_full(),
        );
        let retry = p.pending.is_some() && !p.sending;
        if !p.sending && !retry {
            panel = panel.children(p.receipt_panel(cx));
        }
        let local = p.local_command(cx);
        let pending_key = p.pending.as_ref().map(|q| q.key.clone());
        let stale = p.chip.is_some() && p.chip != self.ask_context(cx) && !retry;
        let blocked = p.blocked(cx);
        let working = p.working(cx);
        let note = blocked.or(if stale {
            Some("Selection changed. Clear the context to ask without it.")
        } else if retry {
            Some(p.error.unwrap_or("Delivery uncertain."))
        } else {
            p.error.or_else(|| {
                p.read.current(cx).and_then(|a| match a.head.state {
                    SessionState::Failed { .. } => Some("The assistant couldn’t finish the turn."),
                    SessionState::Stopped => Some("Stopped"),
                    SessionState::Working { .. } if p.stopped => Some("Stopping…"),
                    _ => None,
                })
            })
        });
        let note = if local { p.command_note(cx) } else { note };
        if let Some(note) = note {
            panel = panel.child(
                text(12., 400, muted, note)
                    .debug_selector(|| "ask-note".into())
                    .when(local && !p.can_preview(cx), |n| {
                        n.debug_selector(|| "defer-denied".into())
                    })
                    .py(px(6.))
                    .flex_none(),
            )
        }
        let send = !working
            && blocked.is_none()
            && !stale
            && (retry || !p.input.read(cx).value().trim().is_empty());
        let stop = working
            && !p.stopped
            && Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate));
        let active = if local {
            p.can_preview(cx)
        } else {
            send || stop
        };
        let button = h_flex()
            .id(if local {
                "ask-review"
            } else if working {
                "ask-stop"
            } else if retry {
                "ask-retry"
            } else {
                "ask-send"
            })
            .debug_selector(|| "ask-submit".into())
            .flex_none()
            .h(px(28.))
            .rounded(px(14.))
            .justify_center()
            .bg(if active { t.primary } else { t.secondary })
            .when(active, |b| {
                b.cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .focus_ring(cx)
                    .hover(|s| s.bg(t.primary_hover))
                    .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
                        if e.click_count() > 1
                            || !s.ask.as_ref().is_some_and(|p| {
                                p.open
                                    && p.stamp() == stamp
                                    && p.local_command(cx) == local
                                    && p.pending.as_ref().map(|q| &q.key) == pending_key.as_ref()
                            })
                        {
                            return;
                        }
                        if stop && !local {
                            s.ask_stop(stamp, w, cx)
                        } else {
                            s.ask_send(retry, w, cx)
                        }
                    }))
            })
            .when_else(
                local || retry && !working,
                |b| {
                    b.px(px(10.)).child(text(
                        12.,
                        500,
                        if active { t.primary_foreground } else { muted },
                        if local { "Review" } else { "Retry" },
                    ))
                },
                |b| {
                    b.w(px(28.)).child(icon(
                        if working { "square" } else { "arrow-up" },
                        14,
                        if active { t.primary_foreground } else { muted },
                    ))
                },
            );
        if let Some(q) = p.pending.as_ref().filter(|_| retry) {
            let key = q.key.clone();
            let frozen = match &q.turn {
                AskTurn::Question { text, .. } => text.as_str(),
                AskTurn::Walkthrough { .. } => compose::WALK_TEXT,
            };
            let discard = text(13., 500, t.foreground, "Start fresh")
                .id("ask-discard")
                .debug_selector(|| "ask-discard".into())
                .key_context("AskDiscard")
                .focusable()
                .tab_stop(true)
                .focus_ring(cx)
                .cursor_pointer()
                .rounded(px(8.))
                .px(px(10.))
                .py(px(4.))
                .bg(t.secondary)
                .hover(|s| s.bg(t.secondary_hover))
                .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
                    if e.click_count() <= 1 {
                        s.ask_discard(stamp.visit, &key, w, cx)
                    }
                }));
            return Some(panel
                .child(div()
                    .id("ask-frozen")
                    .debug_selector(|| "ask-frozen".into())
                    .flex_none()
                    .max_h(px(100.))
                    .overflow_y_scroll()
                    .rounded(px(10.))
                    .p(px(10.))
                    .bg(t.background)
                    .child(text(13., 400, t.foreground, visible(frozen))))
                .child(text(12., 400, muted,
                    "Starting fresh clears this question. It won’t cancel a question already delivered.")
                    .flex_none().py(px(8.)))
                .child(h_flex().flex_none().justify_end().gap(px(8.)).child(discard).child(button))
                .into_any_element());
        }
        Some(
            panel
                .child(
                    h_flex()
                        .flex_none()
                        .mt(px(8.))
                        .h(px(40.))
                        .rounded(px(12.))
                        .pl(px(12.))
                        .pr(px(5.))
                        .gap(px(6.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.background)
                        .child(
                            div().flex_1().min_w_0().typed().child(
                                Input::new(&p.input)
                                    .appearance(false)
                                    .h(px(30.))
                                    .px_0()
                                    .py_0()
                                    .text_size(px(13.)),
                            ),
                        )
                        .child(button),
                )
                .into_any_element(),
        )
    }

    fn ask_item(&self, i: usize, cx: &Context<Self>) -> AnyElement {
        let Some(p) = self.ask.as_ref() else {
            return div().into_any_element();
        };
        let Some(page) = p.read.current(cx) else {
            return div().into_any_element();
        };
        let t = cx.theme();
        let muted = t.muted_foreground;
        let stamp = p.stamp();
        if i == 0 {
            if page.next.is_none() {
                return div().h(px(1.)).into_any_element();
            }
            return text(
                13.,
                500,
                t.primary,
                if p.read.paging {
                    "Loading…"
                } else {
                    "Older messages"
                },
            )
            .id("ask-older")
            .debug_selector(|| "ask-older".into())
            .mb(px(12.))
            .focusable()
            .tab_stop(true)
            .focus_ring(cx)
            .cursor_pointer()
            .on_click(cx.listener(move |s, _, _, cx| {
                if s.ask.as_ref().is_some_and(|p| p.matches(stamp, cx)) {
                    s.ask_older(cx)
                }
            }))
            .into_any_element();
        }
        let Some(entry) = page.entries.get(i - 1) else {
            return div().into_any_element();
        };
        let n = entry.n;
        let mut row = v_flex()
            .w_full()
            .gap(px(8.))
            .pb(px(16.))
            .debug_selector(move || format!("ask-entry-{n}"));
        row = match &entry.what {
            EntryWhat::You { text: question } => row.items_end().child(
                text(13., 400, t.foreground, visible(question))
                    .max_w(px(302.))
                    .bg(t.secondary)
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(18.)),
            ),
            EntryWhat::Words { text: answer } => {
                let mut row = row.child(self.story(n, answer, cx).unwrap_or_else(|| {
                    text(13., 400, t.foreground, visible(answer)).into_any_element()
                }));
                for (j, target) in p.citations(n).iter().enumerate() {
                    let (label, detail) = self.ask_label(target, cx);
                    let target = target.clone();
                    row = row.child(
                        h_flex()
                            .id(gpui::SharedString::from(format!("source-{n}-{j}")))
                            .debug_selector(move || format!("ask-source-{n}-{j}"))
                            .w_full()
                            .h(px(58.))
                            .px(px(12.))
                            .gap(px(8.))
                            .rounded(px(10.))
                            .bg(t.background)
                            .hover(|r| r.bg(t.accent))
                            .focusable()
                            .tab_stop(true)
                            .focus_ring(cx)
                            .cursor_pointer()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(cut(13., 500, t.foreground, label))
                                    .child(cut(12., 400, muted, detail)),
                            )
                            .child(icon("chevron-right", 14, muted))
                            .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() <= 1 {
                                    s.ask_route(stamp, n, target.clone(), w, cx)
                                }
                            })),
                    )
                }
                row
            }
            EntryWhat::Tool { call, outcome, .. } => {
                let (verb, object) = words::tool(call, outcome.is_some());
                let line = [
                    Some(verb),
                    object,
                    outcome.as_ref().and_then(|o| words::outcome(call, o)),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
                row.pb(px(6.)).child(
                    h_flex()
                        .gap(px(8.))
                        .when_else(
                            outcome.is_some(),
                            |d| {
                                let ok = outcome
                                    .as_ref()
                                    .is_some_and(|o| o.status == OutcomeStatus::Ok);
                                d.child(icon(
                                    if ok { "check" } else { "x" },
                                    14,
                                    if ok {
                                        States::current(cx).good.foreground.0
                                    } else {
                                        muted
                                    },
                                ))
                            },
                            |d| d.child(ui::spinner_sized(("ask-tool", i), t.primary, 14.)),
                        )
                        .child(cut(12., 400, muted, line.replace('\n', " "))),
                )
            }
            EntryWhat::Resumed { .. } => row.child(text(12., 400, muted, "Session resumed")),
            EntryWhat::Ask { ask } => row.child(text(12., 400, muted, words::history(ask))),
            EntryWhat::Diff(_) => row.child(text(12., 400, muted, "Diff in session history")),
        };
        row.into_any_element()
    }

    fn ask_label(&self, c: &AskCitation, cx: &App) -> (String, String) {
        match c {
            AskCitation::Event {
                bridge,
                id,
                revision,
            } => (
                visible(id.as_str()),
                format!("{} · revision {revision}", visible(bridge.as_str())),
            ),
            AskCitation::Proposal { id, revision } => {
                if let Some(store) = Store::global(cx) {
                    let s = store.read(cx);
                    if s.client().has_snapshot(&Topic::Inbox)
                        && let Some(b) = s.inbox().and_then(|i| i.rows.iter().find(|b| b.id == *id))
                        && let What::Action(a) = &b.what
                        && a.revision == *revision
                    {
                        let title = crate::inbox::list::row_title(b, s.bridges());
                        let place = b
                            .place
                            .as_ref()
                            .map_or(a.bridge.as_str(), |p| p.label.as_str());
                        return (
                            visible(&title).replace('\n', " "),
                            format!(
                                "{} · revision {revision}",
                                visible(place).replace('\n', " ")
                            ),
                        );
                    }
                }
                (id.to_string(), format!("Proposal · revision {revision}"))
            }
            AskCitation::Workstream { id } => {
                let label = self
                    .snapshot
                    .workstreams
                    .iter()
                    .find(|w| w.id == id.as_str())
                    .map(|w| visible(&w.title));
                (label.unwrap_or_else(|| "Workstream".into()), id.to_string())
            }
        }
    }
}
