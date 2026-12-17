use super::super::bridge_pages::{group, group_label_at, group_row};
use super::*;
use crate::{
    bridges::words::At,
    theme::States,
    ui::{self, StyledExt as _, icon, text},
};
use gpui::{AnyElement, SharedString, Window, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use model::State;

enum Act {
    Page(&'static str, Option<Cursor>),
    Check(Row),
    Receipt(Row),
}

fn when(row: &Row, at: At<'_>) -> String {
    let date = at.tz.to_datetime(at.now).date();
    let t = at.tz.to_datetime(row.at.as_jiff());
    if t.date() == date {
        format!("{:02}:{:02}", t.hour(), t.minute())
    } else if date.yesterday().ok() == Some(t.date()) {
        "Yesterday".into()
    } else {
        t.date().to_string()
    }
}

impl SettingsWindow {
    fn recent_button(&self, act: Act, cx: &mut Context<Self>) -> AnyElement {
        let epoch = self.recent.epoch;
        let (id, label) = match &act {
            Act::Page(label, _) => (*label, *label),
            Act::Check(row) => (row.key.id(), "Check"),
            Act::Receipt(row) => (row.key.id(), "Receipt"),
        };
        let focus = self
            .recent
            .focus
            .borrow_mut()
            .entry(if id == label {
                label.into()
            } else {
                format!("{label}/{id}")
            })
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let scroll = self.page_scroll.clone();
        let last = self.recent.reveal.clone();
        let page = cx.weak_entity();
        let hover = cx.theme().secondary_hover;
        let mut body = h_flex()
            .h(px(24.))
            .flex_none()
            .justify_center()
            .rounded(px(6.));
        let mut tip = None;
        if let Act::Receipt(row) = &act {
            tip = row.receipt.clone();
            body = body
                .w(px(24.))
                .child(icon("arrow-up-right", 14, cx.theme().muted_foreground));
        } else {
            body = body.px(px(8.)).bg(cx.theme().secondary).child(text(
                12.,
                500,
                cx.theme().foreground,
                label,
            ));
        }
        body.id(SharedString::from(format!("recent-{epoch}-{label}-{id}")))
            .debug_selector(move || format!("recent-{label}"))
            .track_focus(&focus)
            .focus_ring(cx)
            .when_some(tip, |s, url| {
                s.tooltip(ui::whole_text_tip("receipt-url".into(), url))
            })
            .when(self.recent.busy, |s| s.opacity(0.6))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .capture_key_down(|e, w, cx| {
                if e.is_held && matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    w.prevent_default();
                    cx.stop_propagation();
                }
            })
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                if e.click_count() > 1
                    || this.recent.busy
                    || this.current_recent(epoch, cx).is_none()
                {
                    return;
                }
                match &act {
                    Act::Page(_, before) => this.read_recent(before.clone(), None, cx),
                    Act::Check(row)
                        if this.recent.rows.contains(row) && row.unknown().is_some() =>
                    {
                        this.read_recent(this.recent.before.clone(), Some(row.clone()), cx);
                    }
                    Act::Receipt(row) if this.recent.rows.contains(row) => {
                        if let Some(url) = &row.receipt {
                            cx.open_url(url);
                        }
                    }
                    _ => {}
                }
            }))
            .relative()
            .child(
                gpui::canvas(
                    move |b, w, cx| {
                        if !focus.is_focused(w) {
                            if last.borrow().as_ref() == Some(&focus) {
                                last.replace(None);
                            }
                            return;
                        }
                        if !w.last_input_was_keyboard() || last.borrow().as_ref() == Some(&focus) {
                            return;
                        }
                        last.replace(Some(focus));
                        let area = scroll.bounds();
                        let delta = if b.top() < area.top() {
                            area.top() - b.top() + px(12.)
                        } else if b.bottom() > area.bottom() {
                            area.bottom() - b.bottom() - px(12.)
                        } else {
                            return;
                        };
                        let mut offset = scroll.offset();
                        offset.y += delta;
                        scroll.set_offset(offset);
                        cx.defer(move |cx| {
                            page.update(cx, |_, cx| cx.notify()).ok();
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    fn recent_row(
        &self,
        i: usize,
        row: &Row,
        compact: bool,
        can_check: bool,
        at: At<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let subtle = States::current(cx).foreground_subtle.0;
        let glyph = match row.state {
            State::Action(ActionState::Unknown) => h_flex()
                .w(px(14.))
                .justify_center()
                .child(ui::dot(States::current(cx).needs_you.solid.0))
                .into_any_element(),
            State::Request(RequestState::Completed) => icon("check", 14, muted).into_any_element(),
            State::Action(ActionState::Succeeded) => {
                icon("circle-check", 14, muted).into_any_element()
            }
            State::Request(RequestState::Failed) if row.outcome == "Rate-limited" => {
                icon("circle-dashed", 14, muted).into_any_element()
            }
            State::Request(RequestState::Pending) | State::Action(ActionState::Pending) => {
                icon("circle-dashed", 14, muted).into_any_element()
            }
            _ => icon("circle-x", 14, muted).into_any_element(),
        };
        let what = text(13., 400, fg, row.what.clone())
            .truncate()
            .min_w_0()
            .id(("what", i))
            .tooltip(ui::whole_text_tip(
                format!("recent-what-{i}"),
                row.what.clone(),
            ));
        let who = text(12., 400, muted, row.who).flex_none();
        let state = h_flex().gap(px(6.)).child(glyph).min_w_0().child(
            text(12., 400, muted, row.outcome.clone())
                .tabular()
                .min_w_0()
                .truncate(),
        );
        let time = text(12., 400, subtle, when(row, at))
            .whitespace_nowrap()
            .min_w(px(88.))
            .text_right()
            .tabular()
            .flex_none()
            .debug_selector(move || format!("recent-time-{i}"));
        let mut end = h_flex().flex_none().justify_end().w(px(56.));
        if can_check
            && row
                .unknown()
                .is_some_and(|k| !self.recent.checking.contains(k))
        {
            end = end.child(self.recent_button(Act::Check(row.clone()), cx));
        } else if row.receipt.is_some() {
            end = end.child(self.recent_button(Act::Receipt(row.clone()), cx));
        } else if let Some(detail) = &row.detail {
            end = end.child(
                h_flex()
                    .id(("recent-error", i))
                    .size(px(24.))
                    .justify_center()
                    .child(icon("info", 14, muted))
                    .tooltip(ui::whole_text_tip(
                        format!("recent-detail-{i}"),
                        detail.clone(),
                    )),
            );
        }
        let line = group_row(i == 0, cx);
        if compact {
            line.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(h_flex().gap(px(8.)).child(what.flex_1()).child(end))
                    .child(
                        h_flex()
                            .gap(px(12.))
                            .child(who)
                            .child(state.flex_1())
                            .child(time),
                    ),
            )
            .into_any_element()
        } else {
            line.child(what.flex_1())
                .child(who.w(px(88.)))
                .child(state.w(px(120.)))
                .child(time)
                .child(end)
                .into_any_element()
        }
    }

    pub(in crate::settings_window) fn recent_part(
        &self,
        bridge: &Bridge,
        at: At<'_>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let r = &self.recent;
        let owner = r.owner.as_ref()?;
        if owner.bridge.id != bridge.id {
            return None;
        }
        let can_check = owner.operate && bridge.enabled;
        let compact = window.viewport_size().width < px(940.);
        let muted = cx.theme().muted_foreground;
        let rows = r
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| self.recent_row(i, row, compact, can_check, at, cx))
            .collect::<Vec<_>>();
        let mut content = group(cx).children(rows);
        if r.rows.is_empty() && r.note.is_none() {
            content = content.child(group_row(true, cx).child(text(
                13.,
                400,
                muted,
                if r.loaded {
                    "No recent calls"
                } else {
                    "Loading…"
                },
            )));
        }
        if let Some(note) = r.note {
            content = content.child(
                group_row(r.rows.is_empty(), cx)
                    .child(text(13., 400, muted, note).flex_1())
                    .child(self.recent_button(Act::Page("Refresh", r.before.clone()), cx)),
            );
        }
        if r.before.is_some() || r.next.is_some() {
            content = content.child(
                group_row(false, cx)
                    .when(r.before.is_some(), |s| {
                        s.child(self.recent_button(Act::Page("Newest", None), cx))
                    })
                    .child(div().flex_1())
                    .when_some(r.next.clone(), |s, next| {
                        s.child(self.recent_button(Act::Page("Older", Some(next)), cx))
                    }),
            );
        }
        Some(
            v_flex()
                .debug_selector(|| "bridge-recent".into())
                .child(group_label_at("Recent", 40.))
                .child(content)
                .into_any_element(),
        )
    }
}
