use armageddon_proto::local_api::{
    Capability, SessionId, Topic,
    agents::{AgentList, ListAgents, RetryAgent, SessionBrief, SessionState},
};
use gpui::{AnyElement, App, Context, Hsla, IntoElement, SharedString, div, list, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::{
    Agents, state,
    words::{self, Glyph, Tone},
};
use crate::{
    api::store::Store,
    clock::Clock,
    inbox::look::cut,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, StyledExt as _, text},
};

pub fn color(t: Tone, cx: &App) -> Hsla {
    let states = States::current(cx);
    match t {
        Tone::Needs => states.needs_you.foreground.0,
        Tone::Accent => states.working.foreground.0,
        Tone::Failed => states.failed.foreground.0,
        Tone::Muted => cx.theme().muted_foreground,
    }
}

pub fn glyph(g: Glyph, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let muted = states.foreground_subtle.0;
    let image = match g {
        Glyph::Dot => ui::dot(states.needs_you.solid.0).into_any_element(),
        Glyph::Spinner => ui::spinner("working", states.working.solid.0).into_any_element(),
        Glyph::Hollow => div()
            .size(px(8.))
            .rounded_full()
            .border_1()
            .border_color(muted)
            .into_any_element(),
        Glyph::Done => ui::icon("circle-check", 16, states.good.foreground.0).into_any_element(),
        Glyph::Failed => ui::icon("circle-x", 16, states.failed.foreground.0).into_any_element(),
        Glyph::Live => ui::icon("keyboard", 16, muted).into_any_element(),
        Glyph::Paused => ui::icon("circle-pause", 16, muted).into_any_element(),
    };
    ui::glyph_box().child(image).into_any_element()
}

fn elapsed(s: &SessionBrief, now: jiff::Timestamp) -> String {
    let extra = s.running_since.as_ref().map_or(0, |t| {
        now.as_millisecond()
            .saturating_sub(t.as_jiff().as_millisecond())
            .max(0) as u64
    });
    let minutes = s.ran_ms.saturating_add(extra) / 60_000;
    if minutes == 0 {
        String::new()
    } else {
        format!("{minutes} min")
    }
}

fn cost(s: &SessionBrief) -> String {
    s.cost_micros.map_or_else(String::new, |n| {
        let cents = n.saturating_add(5000) / 10000;
        format!("${}.{:02}", cents / 100, cents % 100)
    })
}

fn heading(list: &AgentList, i: usize, now: jiff::Timestamp) -> Option<String> {
    let tz = TimeZone::system();
    let date = |s: &SessionBrief| {
        s.ended_at
            .as_ref()
            .map(|t| t.as_jiff().to_zoned_datetime(tz.clone()).date())
    };
    let day = date(list.earlier.get(i)?)?;
    if i > 0 && date(&list.earlier[i - 1]) == Some(day) {
        return None;
    }
    let today = now.to_zoned_datetime(tz).date();
    Some(if day == today {
        "Earlier today".into()
    } else {
        day.strftime(if day.year() == today.year() {
            "%-d %b"
        } else {
            "%-d %b %Y"
        })
        .to_string()
    })
}

impl Agents {
    pub(super) fn next_page(&mut self, cx: &mut Context<Self>) {
        if self.paging {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let client = store.read(cx).client();
        if !client.has_snapshot(&Topic::Agents) {
            return;
        }
        let Some(before) = client.sessions.list.as_ref().and_then(|l| l.next.clone()) else {
            return;
        };
        let epoch = client.sessions.list_epoch;
        self.paging = true;
        self.error = None;
        let result = store.update(cx, |s, _| {
            s.call(&ListAgents {
                before: Some(before),
                limit: Some(50),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |a, cx| {
                a.paging = false;
                if store.read(cx).client().sessions.list_epoch == epoch {
                    match result {
                        Ok(page) => store.update(cx, |s, _| s.sessions_mut().earlier(page)),
                        Err(e) => a.error = Some(super::error(&e)),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn retry(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.retrying.is_some() || super::live::blocked(&id, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let s = store.read(cx);
        if !s.can(Capability::Decide)
            || !s.client().has_snapshot(&Topic::Agents)
            || !s.client().sessions.list.as_ref().is_some_and(|l| {
                l.earlier.iter().any(|r| {
                    r.id == id && matches!(r.state, SessionState::Failed { retry: true, .. })
                })
            })
        {
            return;
        }
        self.retrying = Some(id.clone());
        self.error = None;
        cx.notify();
        let result = store.update(cx, |s, _| s.call(&RetryAgent { session: id }));
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |a, cx| {
                a.retrying = None;
                a.error = result.err().map(|e| super::error(&e));
                cx.notify();
            });
        })
        .detach();
    }

    fn row(&self, s: &SessionBrief, can: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let subtle = States::current(cx).foreground_subtle.0;
        let status = words::status(&s.state);
        let id = s.id.clone();
        let open_id = id.clone();
        let label = format!("session-{}", id.as_str());
        let ended = s.state.ended();
        let title = h_flex()
            .gap(px(4.))
            .min_w_0()
            .child(
                text(
                    13.,
                    if ended { 400 } else { 500 },
                    theme.foreground,
                    words::role(s.role),
                )
                .flex_none(),
            )
            .when_some(s.workstream.as_ref(), |t, ws| {
                t.child(cut(
                    13.,
                    400,
                    muted,
                    format!("· {}", words::visible(&ws.title)),
                ))
            });
        let line = h_flex()
            .mt(px(2.))
            .gap(px(4.))
            .min_w_0()
            .child(text(12., 400, color(status.tone, cx), status.word).flex_none())
            .when(!status.detail.is_empty(), |l| {
                l.child(cut(12., 400, muted, format!("· {}", status.detail)))
            })
            .when_some(status.code, |l, c| l.child(cut(12., 400, muted, c).mono()))
            .when(
                matches!(s.state, SessionState::Failed { retry: true, .. }),
                |l| {
                    l.child(text(12., 400, muted, "·")).child(
                        div()
                            .id("retry-hit")
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                ui::button(
                                    SharedString::from(format!("retry-{}", id.as_str())),
                                    "Retry",
                                    ButtonKind::Link,
                                    ButtonHeight::Small,
                                    state(
                                        self.retrying.as_ref() == Some(&id),
                                        can && self.retrying.is_none()
                                            && !super::live::blocked(&id, cx),
                                    ),
                                    cx,
                                )
                                .debug_selector(|| "retry-session".into())
                                .on_click(cx.listener(
                                    move |a, _, _, cx| {
                                        cx.stop_propagation();
                                        a.retry(id.clone(), cx)
                                    },
                                )),
                            ),
                    )
                },
            );
        h_flex()
            .id(SharedString::from(label.clone()))
            .debug_selector(move || label)
            .focusable()
            .tab_stop(true)
            // An opaque next row would paint over the bottom of the focus ring.
            .focus_ring(cx)
            .w_full()
            .py(px(9.))
            .px(px(12.))
            .gap(px(12.))
            .rounded(px(8.))
            .hover(|s| s.bg(theme.accent))
            .cursor_pointer()
            .on_click(cx.listener(move |a, _, w, cx| a.open(open_id.clone(), w, cx)))
            .child(div().self_start().mt(px(2.)).child(glyph(status.glyph, cx)))
            .child(v_flex().flex_1().min_w_0().child(title).child(line))
            .child(
                text(12., 400, subtle, elapsed(s, Clock::current(cx)))
                    .w(px(64.))
                    .text_right(),
            )
            .child(text(12., 400, subtle, cost(s)).w(px(56.)).text_right())
            .into_any_element()
    }

    fn item(&self, i: usize, cx: &Context<Self>) -> AnyElement {
        let Some(store) = Store::global(cx) else {
            return div().into_any_element();
        };
        let s = store.read(cx);
        let Some(list) = &s.client().sessions.list else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        if i == 0 {
            return v_flex()
                .pt(px(40.))
                .pb(px(24.))
                .px(px(12.))
                .child(text(22., 600, cx.theme().foreground, "Agents"))
                .when(list.current_more > 0, |v| {
                    v.child(text(
                        12.,
                        400,
                        muted,
                        format!("{} more active sessions", list.current_more),
                    ))
                })
                .into_any_element();
        }
        let index = i - 1;
        let j = index.checked_sub(list.current.len());
        let Some(row) = list.current.get(index).or_else(|| list.earlier.get(j?)) else {
            return v_flex()
                .p(px(12.))
                .when(list.next.is_some(), |v| {
                    v.child(
                        ui::button(
                            "earlier",
                            "Earlier sessions",
                            ButtonKind::Link,
                            ButtonHeight::Regular,
                            state(self.paging, s.client().has_snapshot(&Topic::Agents)),
                            cx,
                        )
                        .debug_selector(|| "earlier".into())
                        .on_click(cx.listener(|a, _, _, cx| a.next_page(cx))),
                    )
                })
                .when(i == 1 && list.next.is_none(), |v| {
                    v.child(text(13., 400, muted, "No sessions yet"))
                })
                .into_any_element();
        };
        v_flex()
            .w_full()
            .when_some(
                j.and_then(|j| heading(list, j, Clock::current(cx))),
                |v, h| v.child(text(12., 500, muted, h).pt(px(24.)).pb(px(8.)).pl(px(12.))),
            )
            .child(self.row(
                row,
                s.can(Capability::Decide) && s.client().has_snapshot(&Topic::Agents),
                cx,
            ))
            .into_any_element()
    }

    pub(super) fn list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let store = Store::global(cx);
        let client = store.as_ref().map(|s| s.read(cx).client());
        let Some(rows) = client.and_then(|c| c.sessions.list.as_ref()) else {
            let message = match client {
                Some(c) if c.refused(&Topic::Agents).is_some() => {
                    "Couldn't load sessions. Trying again…"
                }
                Some(c) if c.live() => "Loading sessions…",
                _ => "Sessions show once Armageddon is running",
            };
            return text(13., 400, cx.theme().muted_foreground, message)
                .p(px(40.))
                .into_any_element();
        };
        let n = rows.current.len() + rows.earlier.len() + 2;
        // Appending a page must not reset the first visible row.
        let old = self.rows.item_count();
        let keep = n.min(old);
        if old != n {
            self.rows.splice(keep..old, n - keep);
        }
        self.rows.remeasure();
        let weak = cx.weak_entity();
        let list = list(self.rows.clone(), move |i, _, cx| {
            weak.update(cx, |a, cx| a.item(i, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        // The list clips outside its bounds. Leave room for the 4 px ring.
        .px(px(4.))
        .size_full();
        v_flex()
            .size_full()
            .items_center()
            .px(px(28.))
            .when_some(self.error.as_ref(), |v, s| {
                v.child(ui::field_problem(s.clone(), cx))
            })
            .child(
                div()
                    .w_full()
                    .max_w(px(992.))
                    .flex_1()
                    .min_h_0()
                    .child(list),
            )
            .into_any_element()
    }
}
