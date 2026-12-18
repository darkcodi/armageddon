use super::*;
use crate::{
    agents::words::{role, visible},
    ui::{ButtonHeight, ButtonKind, ButtonState},
};
use armageddon_proto::{
    Actor,
    local_api::{
        agents::asks::AskWhat,
        proposals::{Cause, ProposalState},
    },
};
use gpui::{Div, WeakEntity};
use jiff::{civil::Date, tz::TimeZone};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

struct Row {
    label: String,
    detail: String,
    time: String,
    action: Option<Action>,
    unavailable: &'static str,
}

impl Row {
    fn new(label: String, action: Option<Action>) -> Self {
        Self {
            label: clean(&label),
            detail: String::new(),
            time: String::new(),
            action,
            unavailable: "No linked workstream",
        }
    }
    fn time(mut self, t: String) -> Self {
        self.time = t;
        self
    }
    fn detail(mut self, t: String) -> Self {
        self.detail = clean(&t);
        self
    }
}
fn clean(s: &str) -> String {
    visible(s).replace('\n', " ")
}
fn name(a: &Actor) -> String {
    a.display_name.as_ref().unwrap_or(&a.name).clone()
}

struct Section {
    title: &'static str,
    rows: Vec<Row>,
    omitted: u32,
    done: bool,
}

pub(super) struct Page {
    when: String,
    since: String,
    morning: bool,
    figures: [u64; 3],
    sections: Vec<Section>,
    scroll: ScrollHandle,
    pub(super) focus: RefCell<HashMap<String, FocusHandle>>,
    revealed: Rc<RefCell<Option<FocusHandle>>>,
}

fn since(at: Timestamp, start: Timestamp, zone: &TimeZone) -> String {
    let day = at.as_jiff().to_zoned_datetime(zone.clone()).date();
    let t = start.as_jiff().to_zoned_datetime(zone.clone());
    let fmt = if t.date() == day {
        "%H:%M"
    } else if day.yesterday().ok() == Some(t.date()) {
        "%H:%M yesterday"
    } else if day
        .since(t.date())
        .ok()
        .is_some_and(|s| s.get_days() > 0 && s.get_days() < 7)
    {
        "%A %H:%M"
    } else {
        "%-d %b %Y, %H:%M"
    };
    format!("Since {}", t.strftime(fmt))
}

fn due(day: Date, date: Date, morning: bool) -> String {
    if date < day {
        "Overdue".into()
    } else if date == day {
        "Today".into()
    } else if morning && day.tomorrow().ok() == Some(date) {
        "Tomorrow".into()
    } else {
        date.strftime("%a").to_string()
    }
}

impl Page {
    pub(super) fn build(p: Briefing, cx: &App) -> Self {
        let store = Store::global(cx);
        let bridges = store.as_ref().map_or(&[][..], |s| s.read(cx).bridges());
        let zone = TimeZone::system();
        let at = p.at.as_jiff().to_zoned_datetime(zone.clone());
        let time = |t: Timestamp| crate::clock::when(t.as_jiff(), p.at.as_jiff(), &zone);
        let morning = p.kind == BriefingKind::Morning;
        let figures = if morning {
            [p.needs_you.total(), u64::from(p.new_events), p.gaps.total()]
        } else {
            [p.done.total(), p.waiting_on.total(), p.promises.total()]
        };
        let mut sections = Vec::new();
        let mut add = |title, rows: Vec<Row>, omitted, done| {
            if !rows.is_empty() || omitted != 0 {
                sections.push(Section {
                    title,
                    rows,
                    omitted,
                    done,
                });
            }
        };
        use crate::workstreams::Decision;
        let promises = Section {
            title: if morning {
                "Promises due"
            } else {
                "Due tomorrow"
            },
            done: false,
            omitted: p.promises.more,
            rows: p
                .promises
                .rows
                .into_iter()
                .map(|r| {
                    let c = r.commitment;
                    let who =
                        c.to.as_ref()
                            .map(|a| format!("{}: ", name(a)))
                            .unwrap_or_default();
                    let by = c
                        .due
                        .map(|d| format!(" by {}", d.strftime("%a %-d %b")))
                        .unwrap_or_default();
                    Row::new(
                        format!("{who}{}{by}", c.text),
                        r.workstream.map(|w| Action::Stream(w.id)),
                    )
                    .time(
                        c.due
                            .map(|d| due(at.date(), d, morning))
                            .unwrap_or_default(),
                    )
                })
                .collect(),
        };
        let waiting = p
            .waiting_on
            .rows
            .into_iter()
            .map(|r| {
                let who = r
                    .watch
                    .watch
                    .by
                    .as_ref()
                    .map(name)
                    .unwrap_or_else(|| r.watch.watch.subject.to_string());
                let when = since(p.at, r.watch.created_at, &zone);
                Row::new(who, Some(Action::Stream(r.workstream.id)))
                    .detail(r.workstream.title)
                    .time(if when.ends_with(" yesterday") {
                        "Since yesterday".into()
                    } else {
                        when
                    })
            })
            .collect();
        if morning {
            add(
                "Needs you",
                p.needs_you
                    .rows
                    .into_iter()
                    .map(|n| match n {
                        NeedsYou::Proposal { proposal: b } => {
                            let detail = match &b.cause {
                                Some(
                                    Cause::Asked { by, at } | Cause::ReviewRequested { by, at },
                                ) => format!("{} asked at {}", name(by), time(*at)),
                                _ => b.why_now.clone().unwrap_or_default(),
                            };
                            Row::new(
                                crate::inbox::list::row_title(&b, bridges),
                                Some(Action::Decision(Decision::Proposal(b))),
                            )
                            .detail(detail)
                        }
                        NeedsYou::Ask { ask } => {
                            let what = match &ask.what {
                                AskWhat::Permission(p) => {
                                    crate::agents::words::permission_title(&p.call)
                                }
                                AskWhat::Question(q) => q.question.clone(),
                            };
                            Row::new(
                                format!("{} · {what}", role(ask.role)),
                                Some(Action::Decision(Decision::Ask(ask))),
                            )
                        }
                    })
                    .collect(),
                p.needs_you.more,
                false,
            );
            add(
                "Changed in your workstreams",
                p.changed
                    .rows
                    .into_iter()
                    .map(|c| {
                        let e = c.event.event;
                        let title = e
                            .title
                            .or(e.subject_title)
                            .unwrap_or_else(|| e.subject.to_string());
                        Row::new(title, Some(Action::Stream(c.workstream.id)))
                            .time(time(e.occurred_at))
                            .detail(
                                c.agent
                                    .map(|r| format!("{} is on it", role(r)))
                                    .unwrap_or(c.workstream.title),
                            )
                    })
                    .collect(),
                p.changed.more,
                false,
            );
            add(promises.title, promises.rows, promises.omitted, false);
            add("Waiting on others", waiting, p.waiting_on.more, false);
            add(
                "Sources with gaps",
                p.gaps
                    .rows
                    .into_iter()
                    .map(|g| {
                        let b = bridges
                            .iter()
                            .find(|b| b.id == g.bridge && b.registered_at <= g.from);
                        let source = b.map_or_else(|| g.bridge.to_string(), |b| b.name.clone());
                        let min = (g.to.as_jiff().as_second() - g.from.as_jiff().as_second()) / 60;
                        let span = if min == 0 {
                            "less than a minute".into()
                        } else {
                            format!("{min} min")
                        };
                        let mut row = Row::new(
                            format!("{source} missed {span}"),
                            b.map(|b| Action::Bridge(b.id.clone(), b.registered_at)),
                        )
                        .detail(format!(
                            "{} to {}{}",
                            time(g.from),
                            time(g.to),
                            g.scope.map(|s| format!(" · {s}")).unwrap_or_default()
                        ));
                        row.unavailable = "Bridge unavailable";
                        row
                    })
                    .collect(),
                p.gaps.more,
                false,
            );
        } else {
            add(
                "Done today",
                p.done
                    .rows
                    .into_iter()
                    .map(|b| {
                        let at = match b.state {
                            ProposalState::Sent { at, .. } => time(at),
                            _ => String::new(),
                        };
                        Row::new(
                            crate::inbox::list::row_title(&b, bridges),
                            b.workstream.map(|w| Action::Stream(w.id)),
                        )
                        .time(at)
                    })
                    .collect(),
                p.done.more,
                true,
            );
            add("Waiting on others", waiting, p.waiting_on.more, false);
            add(promises.title, promises.rows, promises.omitted, false);
        }
        Self {
            when: at.strftime("%A %-d %B · %H:%M").to_string(),
            since: since(p.at, p.since, &zone),
            morning,
            figures,
            sections,
            scroll: Default::default(),
            focus: Default::default(),
            revealed: Default::default(),
        }
    }
}

#[derive(Clone)]
struct Controls {
    shell: WeakEntity<Shell>,
    serial: u64,
}

impl Controls {
    fn fire(&self, action: Action, w: &mut Window, cx: &mut App) {
        self.shell
            .update(cx, |s, cx| s.act(self.serial, action, w, cx))
            .ok();
    }
    fn row(&self, page: &Page, row: &Row, id: String, done: bool, cx: &App) -> AnyElement {
        let t = cx.theme();
        let muted = t.muted_foreground;
        let hover = t.secondary_hover;
        let subtle = States::current(cx).foreground_subtle.0;
        let tip = if row.detail.is_empty() {
            row.label.clone()
        } else {
            format!("{} · {}", row.label, row.detail)
        };
        let mut body = h_flex()
            .h(px(32.))
            .flex_shrink_0()
            .gap(px(10.))
            .px(px(8.))
            .rounded(px(6.))
            .when(matches!(row.action, Some(Action::Expand)), |d| {
                d.child(icon("chevron-right", 14, muted))
            })
            .when(done, |d| {
                d.child(icon("check", 14, States::current(cx).good.foreground.0))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.))
                    .overflow_hidden()
                    .child(
                        text(
                            13.,
                            400,
                            if matches!(row.action, Some(Action::Expand)) {
                                muted
                            } else {
                                t.foreground
                            },
                            row.label.clone(),
                        )
                        .truncate(),
                    )
                    .when(!row.detail.is_empty(), |d| {
                        d.child(text(13., 400, muted, format!("· {}", row.detail)).truncate())
                    }),
            )
            .when(!row.time.is_empty(), |d| {
                d.child(
                    text(12., 400, subtle, row.time.clone())
                        .tabular()
                        .flex_shrink_0(),
                )
            })
            .id(SharedString::from(id.clone()))
            .debug_selector({
                let id = id.clone();
                move || id
            })
            .tooltip(ui::whole_text_tip("briefing-text".into(), tip));
        if let Some(action) = row.action.clone() {
            let click = self.clone();
            let key = self.clone();
            let pressed = action.clone();
            let focus = page
                .focus
                .borrow_mut()
                .entry(id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true))
                .clone();
            let scroll = page.scroll.clone();
            let last = page.revealed.clone();
            body = body
                .when(
                    row.time.is_empty() && !matches!(row.action, Some(Action::Expand)),
                    |d| d.child(icon("chevron-right", 14, subtle)),
                )
                .track_focus(&focus)
                .relative()
                .child(
                    gpui::canvas(
                        move |bounds, w, cx| {
                            // Only reveal on a focus change, so the wheel remains usable.
                            if !w.last_input_was_keyboard()
                                || !focus.is_focused(w)
                                || last.borrow().as_ref() == Some(&focus)
                            {
                                return;
                            }
                            last.replace(Some(focus.clone()));
                            let area = scroll.bounds();
                            let delta = if bounds.top() < area.top() {
                                area.top() + px(4.) - bounds.top()
                            } else if bounds.bottom() > area.bottom() {
                                area.bottom() - px(4.) - bounds.bottom()
                            } else {
                                return;
                            };
                            let mut at = scroll.offset();
                            at.y += delta;
                            scroll.set_offset(at);
                            w.defer(cx, |w, _| w.refresh());
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .focus_ring(cx)
                .cursor_pointer()
                .hover(move |d| d.bg(hover))
                .on_click(move |e, w, cx| {
                    if e.click_count() == 1 {
                        click.fire(action.clone(), w, cx)
                    }
                })
                // In capture, so GPUI never also clicks the row on the key's release.
                .capture_key_down(move |e, w, cx| {
                    if matches!(e.keystroke.key.as_str(), "space" | "enter") {
                        w.prevent_default();
                        cx.stop_propagation();
                        if plain(e) {
                            key.fire(pressed.clone(), w, cx)
                        }
                    }
                });
        } else {
            body = body.child(text(12., 400, muted, row.unavailable).flex_shrink_0());
        }
        body.into_any_element()
    }

    fn body(&self, p: &Page, expanded: bool, cx: &App) -> Div {
        let t = cx.theme();
        let muted = t.muted_foreground;
        let colors = States::current(cx);
        let labels = if p.morning {
            [
                "Need you",
                "New events",
                if p.figures[2] == 1 {
                    "Coverage gap"
                } else {
                    "Coverage gaps"
                },
            ]
        } else {
            ["Done", "Waiting on others", "Due tomorrow"]
        };
        let mut figures = h_flex().gap(px(16.)).mt(px(28.)).flex_shrink_0();
        for (i, label) in labels.into_iter().enumerate() {
            let needs = p.morning && i == 0 && p.figures[i] > 0;
            let mut sub = h_flex().gap(px(6.));
            match (p.morning, i) {
                (true, 0) if needs => sub = sub.child(ui::dot(colors.needs_you.solid.0)),
                (true, 2) if p.figures[2] > 0 => {
                    sub = sub.child(icon("circle-dashed", 14, colors.degraded.foreground.0))
                }
                (false, 0) => sub = sub.child(icon("check", 14, colors.good.foreground.0)),
                (false, 1) => sub = sub.child(icon("clock", 14, muted)),
                _ => {}
            }
            figures = figures.child(
                v_flex()
                    .flex_1()
                    .gap(px(4.))
                    .child(
                        text(
                            if p.figures[i] > 99999999 { 20. } else { 28. },
                            600,
                            if needs {
                                colors.needs_you.foreground.0
                            } else {
                                t.foreground
                            },
                            p.figures[i].to_string(),
                        )
                        .tabular(),
                    )
                    .child(sub.child(text(12., 400, muted, label))),
            );
        }
        let mut body = v_flex()
            .px(px(40.))
            .pt(px(40.))
            .pb(px(6.)) // let the keyboard ring clear the fixed footer
            .child(
                v_flex()
                    .px(px(8.))
                    .gap(px(4.))
                    .flex_shrink_0()
                    .child(text(12., 400, muted, p.when.clone()))
                    .child(text(
                        22.,
                        600,
                        t.foreground,
                        if p.morning {
                            "While you were away"
                        } else {
                            "End of day"
                        },
                    ))
                    .child(text(13., 400, muted, p.since.clone())),
            )
            .child(figures.mx(px(8.)));
        for (i, sec) in p.sections.iter().enumerate() {
            body = body.child(
                text(13., 600, t.foreground, sec.title)
                    .mt(px(24.))
                    .mb(px(4.))
                    .mx(px(8.))
                    .flex_shrink_0(),
            );
            let show = if sec.done && !expanded {
                4
            } else {
                sec.rows.len()
            };
            for (j, row) in sec.rows.iter().take(show).enumerate() {
                body = body.child(self.row(p, row, format!("briefing-row-{i}-{j}"), sec.done, cx));
            }
            let left = sec.rows.len().saturating_sub(show);
            if left > 0 {
                let more = Row::new(
                    format!("{} more", left as u64 + u64::from(sec.omitted)),
                    Some(Action::Expand),
                );
                body = body.child(self.row(p, &more, "briefing-more".into(), false, cx));
            } else if sec.omitted > 0 {
                body = body.child(
                    text(13., 400, muted, format!("{} more not shown", sec.omitted))
                        .mx(px(8.))
                        .flex_shrink_0(),
                );
            }
        }
        if p.sections.is_empty() {
            body = body.child(
                text(13., 400, muted, "Nothing else to report.")
                    .mt(px(24.))
                    .mx(px(8.)),
            );
        }
        body
    }
}

fn plain(e: &gpui::KeyDownEvent) -> bool {
    !e.is_held && e.keystroke.modifiers == gpui::Modifiers::default()
}

impl Shell {
    pub(super) fn open_sheet(
        &mut self,
        review: Review,
        page: Page,
        coverage: Option<u64>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary = cx.focus_handle().tab_stop(true);
        let first = primary.clone();
        let shell = cx.weak_entity();
        self.briefing.serial += 1;
        let dialog = w.open_dialog(cx, move |dialog, w, cx| {
            let Some(owner) = shell.upgrade() else {
                return dialog;
            };
            let state = &owner.read(cx).briefing;
            let Some(sheet) = state.sheet.as_ref().filter(|s| s.primary == first) else {
                return dialog;
            };
            let controls = Controls {
                shell: shell.clone(),
                serial: state.serial,
            };
            let keys = controls.clone();
            let focus = first.clone();
            let theme = cx.theme();
            let page = &sheet.page;
            if first.is_focused(w) {
                page.revealed.replace(None);
            }
            let finish = if !sheet.review.decide || sheet.attempted && !sheet.sending {
                "Dismiss"
            } else if page.morning {
                "Start"
            } else {
                "Close"
            };
            let status = sheet.error.or_else(|| {
                (!sheet.review.decide)
                    .then_some("Read only. Dismissing won’t mark this briefing seen.")
            });
            let mut footer = h_flex()
                .px(px(48.))
                .pt(px(20.))
                .pb(px(24.))
                .gap(px(12.))
                .justify_end()
                .flex_shrink_0();
            if let Some(msg) = status {
                footer = footer.child(
                    text(12., 400, theme.muted_foreground, msg)
                        .flex_1()
                        .whitespace_normal(),
                );
            }
            let body = controls.body(page, sheet.expanded, cx);
            let start = controls.clone();
            dialog
                .keyboard(false)
                .centered()
                .w(px(600.))
                .p_0()
                .border_0()
                .rounded(px(14.))
                .bg(theme.popover)
                .shadow(crate::dialogs::shadow(theme.mode.is_dark()))
                .close_button(false)
                .overlay_closable(false)
                .child(
                    v_flex()
                        .window_text(cx)
                        .h(w.viewport_size().height - px(80.))
                        .debug_selector(|| "briefing-sheet".into())
                        .capture_key_down(move |e, w, cx| {
                            let key = e.keystroke.key.as_str();
                            if key == "escape"
                                || (matches!(key, "enter" | "space") && focus.is_focused(w))
                            {
                                w.prevent_default();
                                cx.stop_propagation();
                                if plain(e) {
                                    keys.fire(
                                        if key == "escape" {
                                            Action::Escape
                                        } else {
                                            Action::Finish
                                        },
                                        w,
                                        cx,
                                    );
                                }
                            }
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .id("briefing-body")
                                .overflow_y_scroll()
                                .track_scroll(&page.scroll)
                                .child(body),
                        )
                        .child(
                            footer.child(
                                div().debug_selector(|| "briefing-finish".into()).child(
                                    ui::button(
                                        "briefing-primary",
                                        finish,
                                        ButtonKind::Primary,
                                        ButtonHeight::Main,
                                        if sheet.sending {
                                            ButtonState::Busy
                                        } else {
                                            ButtonState::Ready
                                        },
                                        cx,
                                    )
                                    .track_focus(&first)
                                    .on_click(
                                        move |e, w, cx| {
                                            if e.click_count() == 1 {
                                                start.fire(Action::Finish, w, cx)
                                            }
                                        },
                                    ),
                                ),
                            ),
                        ),
                )
        });
        self.briefing.sheet = Some(Sheet {
            review,
            dialog,
            primary: primary.clone(),
            page,
            coverage,
            expanded: false,
            error: None,
            opening_bridge: false,
            sending: false,
            attempted: false,
        });
        primary.focus(w, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_weekend_has_an_explicit_since_and_overnight_uses_yesterday() {
        let t = |day| Timestamp::parse(&format!("2026-12-{day}T18:10:00Z")).unwrap();
        assert_eq!(since(t(14), t(11), &TimeZone::UTC), "Since Friday 18:10");
        assert_eq!(since(t(15), t(14), &TimeZone::UTC), "Since 18:10 yesterday");
    }
    #[gpui::test]
    fn totals_include_omissions_and_labels_are_one_line(cx: &mut gpui::TestAppContext) {
        cx.update(|cx|{
            let p:Briefing=serde_json::from_value(serde_json::json!({
                "kind":"morning","at":"2026-12-15T08:45:00Z","since":"2026-12-14T18:10:00Z",
                "needs_you":{"more":3},"new_events":31,"gaps":{"more":u32::MAX,
                "rows":[{"bridge":"splunk","scope":"abc","from":"2026-12-14T23:40:00Z","to":"2026-12-15T00:20:00Z"}]}
            })).unwrap();
            let page=Page::build(p,cx);
            assert_eq!(page.figures,[3,31,1+u64::from(u32::MAX)]);
            let gap=&page.sections[1].rows[0];
            assert!(gap.label.contains("40 min"));
            assert!(gap.action.is_none());
            assert!(!clean("a\nb\u{202e}c").contains(['\n','\u{202e}']));
        });
    }
}
