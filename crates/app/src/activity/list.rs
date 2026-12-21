use super::*;
use crate::{
    clock::Clock,
    inbox::look::cut,
    keys,
    shell::{BAR_HEIGHT, PAST_TOGGLE, Shell},
    theme::States,
    ui::{self, StyledExt as _, text},
};
use gpui::{AnyElement, SharedString, div, list};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

/// The filter menu's items: each filter, and Include archived.
pub(super) const MENU_ITEMS: usize = FILTERS.len() + 1;

const FILTERS: [(ActivityFilter, &str); 4] = [
    (ActivityFilter::All, "All"),
    (ActivityFilter::AsYou, "Sent as you"),
    (ActivityFilter::Agents, "Agents"),
    (ActivityFilter::Rules, "Rules"),
];

fn heading(items: &[ActivityItem], index: usize, now: jiff::Timestamp) -> Option<String> {
    let tz = TimeZone::system();
    let date = |row: &ActivityItem| row.at.as_jiff().to_zoned_datetime(tz.clone()).date();
    let day = date(&items[index]);
    if index > 0 && date(&items[index - 1]) == day {
        return None;
    }
    let today = now.to_zoned_datetime(tz).date();
    Some(if day == today {
        "Today".into()
    } else if today.yesterday().ok() == Some(day) {
        "Yesterday".into()
    } else {
        day.strftime(if today.year() == day.year() {
            "%-d %b"
        } else {
            "%-d %b %Y"
        })
        .to_string()
    })
}

impl Activity {
    fn step(&mut self, by: isize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self
            .page
            .items
            .iter()
            .position(|r| Some(&r.id) == self.selected.as_ref())
        else {
            return;
        };
        let Some(next) = i
            .checked_add_signed(by)
            .and_then(|n| self.page.items.get(n))
        else {
            if by > 0 {
                self.more(cx);
            }
            return;
        };
        self.select(next.id.clone(), cx);
        self.focus.focus(w, cx);
    }

    fn row(&self, i: usize, w: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(row) = self.page.items.get(i) else {
            return div().into_any_element();
        };
        let now = Clock::current(cx);
        let mut line = words::line(row, now);
        let id = row.id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        if selected && let Some(Ok(history)) = &self.detail {
            line.title = history.title(line.title);
        }
        let label = format!("activity-{}", id.as_str());
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let states = States::current(cx);
        let icon_color = if line.icon == "circle-x" {
            states.failed.foreground.0
        } else {
            muted
        };
        let time = row
            .at
            .as_jiff()
            .to_zoned_datetime(TimeZone::system())
            .strftime("%H:%M")
            .to_string();
        if self.embedded {
            let head = heading(&self.page.items, i, now);
            let last =
                i + 1 == self.page.items.len() || heading(&self.page.items, i + 1, now).is_some();
            let row = h_flex()
                .id(SharedString::from(label.clone()))
                .debug_selector(move || label)
                .w_full()
                .px(px(14.))
                .py(px(11.))
                .gap(px(12.))
                .items_start()
                .focusable()
                .tab_stop(true)
                .focus_ring(cx)
                .cursor_pointer()
                .border_x_1()
                .border_b_1()
                .border_color(theme.border)
                .when(last, |s| s.rounded_b(px(10.)))
                .when(selected, |s| s.bg(states.selected_row.0))
                .hover(|s| s.bg(theme.list_hover))
                .child(text(13., 400, muted, time).tabular().w(px(52.)))
                .child(
                    text(13., 400, theme.foreground, line.title)
                        .flex_1()
                        .min_w_0(),
                )
                .child(text(13., 400, muted, line.meta).w(gpui::relative(0.24)))
                .child(text(13., 400, icon_color, line.state).w(gpui::relative(0.24)))
                .on_click(cx.listener(move |a, _, w, cx| {
                    a.select(id.clone(), cx);
                    a.focus.focus(w, cx);
                }));
            return v_flex()
                .w_full()
                .when_some(head, |v, h| {
                    v.child(text(13., 600, muted, h).mt(px(16.)).mb(px(8.)))
                        .child(
                            h_flex()
                                .w_full()
                                .rounded_t(px(10.))
                                .border_1()
                                .border_color(theme.border)
                                .px(px(14.))
                                .py(px(8.))
                                .gap(px(12.))
                                .child(text(12., 500, muted, "Time").w(px(52.)))
                                .child(text(12., 500, muted, "Action").flex_1())
                                .child(text(12., 500, muted, "How").w(gpui::relative(0.24)))
                                .child(text(12., 500, muted, "Outcome").w(gpui::relative(0.24))),
                        )
                })
                .child(row)
                .into_any_element();
        }
        let body = h_flex()
            .id(SharedString::from(label.clone()))
            .debug_selector(move || label)
            .w_full()
            .gap(px(12.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(8.))
            .focusable()
            .tab_stop(!self.menu)
            .focus_ring(cx)
            .cursor_pointer()
            .when(selected, |v| v.bg(states.selected_row.0))
            .when(selected && ui::ring_shown(&self.focus, w), |v| {
                v.child(ui::focus_ring_over(8., states.selected_row.0, cx))
            })
            .when(!selected, |v| v.hover(|s| s.bg(theme.list_hover)))
            .on_click(cx.listener(move |a, _, w, cx| {
                a.select(id.clone(), cx);
                a.focus.focus(w, cx);
            }))
            .child(
                div()
                    .self_start()
                    .mt(px(2.))
                    .child(ui::icon(line.icon, 16, icon_color)),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .w_full()
                            .child(cut(13., 400, theme.foreground, line.title).flex_1())
                            .child(text(12., 400, muted, time).flex_none()),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .w_full()
                            .child(cut(12., 400, muted, line.meta).flex_1())
                            .child(cut(12., 400, muted, line.state).max_w(px(142.))),
                    ),
            );
        v_flex()
            .w_full()
            .when_some(heading(&self.page.items, i, now), |v, h| {
                v.child(text(12., 500, muted, h).px(px(12.)).pt(px(16.)).pb(px(4.)))
            })
            .child(body)
            .into_any_element()
    }

    fn options(&self, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        let mut menu = v_flex()
            .id("activity-filters")
            .absolute()
            .right(px(12.))
            .top(px(44.))
            .w(px(198.))
            .p(px(4.))
            .bg(t.popover)
            .shadow_lg()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .occlude()
            .on_mouse_down_out(cx.listener(|a, _, _, cx| {
                a.menu = false;
                cx.notify();
            }))
            .on_key_down({
                let items = self.menu_items.clone();
                cx.listener(move |_, e: &gpui::KeyDownEvent, w, cx| {
                    if ui::menu_key(e, &items, w, cx) {
                        cx.stop_propagation();
                    }
                })
            });
        for i in 0..MENU_ITEMS {
            let mut query = self.query.clone();
            let (name, on) = if let Some(&(filter, name)) = FILTERS.get(i) {
                query.filter = filter;
                (name, self.query.filter == filter)
            } else {
                query.archived = !query.archived;
                menu = menu.child(div().h(px(1.)).my(px(4.)).bg(t.border));
                ("Include archived", self.query.archived)
            };
            let label = format!("activity-filter-{i}");
            menu = menu.child(
                h_flex()
                    .id(SharedString::from(label.clone()))
                    .debug_selector(move || label)
                    .track_focus(&self.menu_items[i])
                    .focus_ring(cx)
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .bg(t.popover)
                    .hover(|s| s.bg(t.accent))
                    .cursor_pointer()
                    .justify_between()
                    .child(text(13., 400, t.foreground, name))
                    .when(on, |v| v.child(ui::icon("check", 14, t.foreground)))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.filter(query.clone(), cx);
                        a.focus.focus(w, cx);
                    })),
            );
        }
        menu.into_any_element()
    }
}

impl Render for Activity {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let narrow = Shell::is_narrow(w);
        let active = FILTERS
            .iter()
            .find(|(f, _)| *f == self.query.filter)
            .map_or("All", |(_, title)| *title);
        let heading = if self.query.archived {
            format!("{active} · including archived")
        } else if self.query.filter == ActivityFilter::All {
            "Activity".to_owned()
        } else {
            format!("Activity · {active}")
        };
        let bar = h_flex()
            .h(px(if self.embedded { 40. } else { BAR_HEIGHT }))
            .flex_none()
            .justify_between()
            .pl(px(if self.embedded {
                16.
            } else if self.after_toggle {
                PAST_TOGGLE
            } else {
                20.
            }))
            .pr(px(12.))
            .child(cut(
                if self.embedded { 13. } else { 15. },
                600,
                t.foreground,
                heading,
            ))
            .when(self.online, |v| {
                v.child(
                    ui::icon_button(
                        "activity-filter",
                        "funnel",
                        &self.filter_focus,
                        t.background,
                        w,
                        cx,
                    )
                    .debug_selector(|| "activity-filter".into())
                    .on_click(cx.listener(|a, _, w, cx| {
                        a.menu = !a.menu;
                        // Open, the focus goes to its first item, as in every menu.
                        if a.menu {
                            a.menu_items[0].focus(w, cx);
                        } else {
                            a.filter_focus.focus(w, cx);
                        }
                        cx.notify();
                    })),
                )
            });
        let bar = if self.embedded {
            let mut options = h_flex()
                .w_full()
                .px(px(24.))
                .pt(px(16.))
                .gap(px(4.))
                .flex_wrap()
                .flex_none();
            for i in 0..MENU_ITEMS {
                let mut query = self.query.clone();
                let (name, on) = if let Some(&(filter, name)) = FILTERS.get(i) {
                    query.filter = filter;
                    (name, self.query.filter == filter)
                } else {
                    query.archived = !query.archived;
                    options = options.child(div().flex_1());
                    ("Include archived", self.query.archived)
                };
                options = options.child(
                    h_flex()
                        .id(("activity-option", i))
                        .track_focus(&self.menu_items[i])
                        .focus_ring(cx)
                        .gap(px(6.))
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .when(on && i < FILTERS.len(), |s| s.bg(t.secondary))
                        .when(i == FILTERS.len(), |s| {
                            s.child(
                                div()
                                    .size(px(14.))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(t.muted_foreground)
                                    .when(on, |c| {
                                        c.bg(t.foreground).child(ui::icon(
                                            "check",
                                            12,
                                            t.background,
                                        ))
                                    }),
                            )
                        })
                        .child(text(
                            13.,
                            if on { 500 } else { 400 },
                            if on { t.foreground } else { t.muted_foreground },
                            name,
                        ))
                        .when(self.online, |d| {
                            d.cursor_pointer()
                                .hover(|s| s.bg(t.list_hover))
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.filter(query.clone(), cx);
                                    a.focus.focus(w, cx);
                                }))
                        }),
                );
            }
            options
        } else {
            bar
        };
        let weak = cx.weak_entity();
        let rows = list(self.rows.clone(), move |i, w, cx| {
            weak.update(cx, |a, cx| a.row(i, w, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full()
        .px(px(if self.embedded { 24. } else { 8. }));
        let empty = if !self.online {
            if Store::global(cx).is_some_and(|s| s.read(cx).client().offline()) {
                "Activity is offline"
            } else {
                "Loading…"
            }
        } else if self.paging {
            "Loading…"
        } else {
            "No activity"
        };
        let pane = v_flex()
            .relative()
            .h_full()
            .when(self.embedded, |v| {
                v.flex_1().min_w_0().min_h_0().w_full().h_auto()
            })
            .when(!self.embedded, |v| {
                v.flex_none().w(px(if narrow { 320. } else { 420. }))
            })
            .when(!self.embedded, |v| v.border_r_1().border_color(t.border))
            .child(bar)
            .when(self.page.items.is_empty() && self.error.is_none(), |v| {
                v.child(text(13., 400, t.muted_foreground, empty).p(px(20.)))
            })
            .child(
                div()
                    .id("activity-rows")
                    .track_focus(&self.focus)
                    .key_context(keys::ACTIVITY)
                    .on_action(cx.listener(|a, _: &keys::NextCard, w, cx| a.step(1, w, cx)))
                    .on_action(cx.listener(|a, _: &keys::PreviousCard, w, cx| a.step(-1, w, cx)))
                    .on_action(cx.listener(|a, _: &keys::OpenCard, w, cx| {
                        if a.focus.is_focused(w) && a.selected.is_some() {
                            a.detail_focus.focus(w, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .flex_1()
                    .min_h_0()
                    .child(rows),
            )
            .when_some(self.error, |v, error| {
                v.child(
                    h_flex()
                        .px(px(16.))
                        .justify_between()
                        .child(text(13., 400, t.muted_foreground, error))
                        .when(self.online, |v| {
                            v.child(
                                ui::button(
                                    "retry-activity",
                                    "Try again",
                                    ui::ButtonKind::Link,
                                    ui::ButtonHeight::Small,
                                    ui::ButtonState::Ready,
                                    cx,
                                )
                                .on_click(cx.listener(|a, _, _, cx| a.refresh(cx))),
                            )
                        }),
                )
            })
            .when(self.menu, |v| v.child(self.options(cx)));
        let show_detail = !self.embedded || self.selected.is_some();
        div()
            .flex()
            .when(self.embedded, |d| d.flex_col())
            .size_full()
            .on_action(cx.listener(|a, _: &keys::Dismiss, w, cx| {
                // Escape closes the menu back to its button.
                if a.menu {
                    a.filter_focus.focus(w, cx);
                } else {
                    a.focus.focus(w, cx);
                }
                a.menu = false;
                cx.notify();
            }))
            .child(pane)
            .when(show_detail, |h| h.child(self.detail(w, cx)))
    }
}
