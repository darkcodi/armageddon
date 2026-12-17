use super::*;
use crate::agents::links::{Target, link};
use crate::inbox::words::{age, span};
use armageddon_proto::local_api::{
    agents::{
        AgentList, SessionBrief, SessionState,
        asks::{AskState, AskWhat},
    },
    proposals::AgentRole,
};

// Only the loaded part of history is available. Keep the existing
// current rows and one recent completed review for this stream.
fn sessions<'a>(
    list: &'a AgentList,
    id: &'a WorkstreamId,
) -> impl Iterator<Item = &'a SessionBrief> {
    let here = move |s: &&SessionBrief| s.workstream.as_ref().is_some_and(|ws| &ws.id == id);
    list.current
        .iter()
        .filter(here)
        .chain(list.earlier.iter().filter(here).find(|s| {
            s.automatic_review
                && s.role == AgentRole::Reviewer
                && matches!(s.state, SessionState::Done { .. })
        }))
}

fn section(name: impl Into<SharedString>, cx: &App) -> gpui::Div {
    v_flex()
        .w_full()
        .gap(px(10.))
        .child(text(13., 600, cx.theme().foreground, name))
}
fn more(n: u32, cx: &App) -> Option<gpui::Div> {
    (n > 0).then(|| {
        text(
            12.,
            400,
            cx.theme().muted_foreground,
            format!("{n} more not shown"),
        )
    })
}

impl Workstreams {
    fn index(&self, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let mut list = v_flex().w_full().gap(px(4.));
        for h in &self.heads.workstreams {
            let id = h.id.clone();
            let sel = self.selected.as_ref() == Some(&id);
            list = list.child(
                h_flex()
                    .id(SharedString::from(id.to_string()))
                    .w_full()
                    .h(px(44.))
                    .px(px(12.))
                    .rounded(px(8.))
                    .when(sel, |v| v.bg(States::current(cx).selected_row.0))
                    .hover(|v| v.bg(t.accent))
                    .focusable()
                    .tab_stop(true)
                    .focus_ring(cx)
                    .child(
                        look::cut(14., 500, t.foreground, visible(&h.title))
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(text(13., 400, t.muted_foreground, words::state(h)))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("ws-{id}")
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.heads.workstreams.iter().any(|h| h.id == id) {
                            cx.emit(Open::Stream(Some(id.clone())));
                        }
                    })),
            );
        }
        v_flex()
            .w_full()
            .gap(px(16.))
            .child(
                h_flex()
                    .justify_between()
                    .child(text(22., 600, t.foreground, "Workstreams").flex_1())
                    .child(
                        div().debug_selector(|| "ws-include".into()).child(
                            button(
                                "ws-include",
                                if self.all {
                                    "Active only"
                                } else {
                                    "Include done and archived"
                                },
                                ButtonKind::Plain,
                                ButtonHeight::Regular,
                                if version(cx).is_some() {
                                    ButtonState::Ready
                                } else {
                                    ButtonState::Disabled
                                },
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.all = !v.all;
                                v.reload(cx);
                            })),
                        ),
                    )
                    .when(create::can_create(cx), |row| {
                        row.child(
                            h_flex()
                                .id("ws-new")
                                .debug_selector(|| "ws-new".into())
                                .ml(px(8.))
                                .size(px(32.))
                                .rounded(px(8.))
                                .justify_center()
                                .bg(t.secondary)
                                .hover(|d| d.bg(t.accent))
                                .focusable()
                                .tab_stop(true)
                                .focus_ring(cx)
                                .child(icon("plus", 16, t.foreground))
                                .on_click(cx.listener(|v, e: &gpui::ClickEvent, _, cx| {
                                    if e.click_count() <= 1 && !v.held {
                                        cx.emit(Open::New);
                                    }
                                })),
                        )
                    }),
            )
            .child(list)
            .when(self.heads.workstreams.is_empty() && self.fresh(cx), |r| {
                r.child(text(13., 400, t.muted_foreground, "No workstreams"))
            })
            .children(more(self.heads.more, cx))
    }

    fn head(&self, p: &Workstream, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let h = &p.head;
        let needs = h.needs_you > 0 && h.state != WorkstreamState::Archived;
        let amber = &States::current(cx).needs_you;
        let mut title = h_flex().w_full().gap(px(10.)).child(
            text(22., 600, t.foreground, visible(&h.title))
                .flex_1()
                .min_w_0(),
        );
        if self.form.is_none()
            && h.state != WorkstreamState::Archived
            && Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate))
        {
            title =
                title.child(
                    self.action("ws-menu", "⋯", ButtonKind::Plain, cx, |v, _, cx| {
                        v.menu = !v.menu;
                        cx.notify();
                    }),
                );
        }
        let mut head = v_flex()
            .w_full()
            .gap(px(6.))
            .debug_selector(|| "ws-head".into())
            .child(title)
            .child(
                h_flex()
                    .gap(px(8.))
                    .when(needs, |r| r.child(ui::dot(amber.solid.0)))
                    .child(text(
                        13.,
                        500,
                        if needs {
                            amber.foreground.0
                        } else {
                            t.muted_foreground
                        },
                        words::state(h),
                    ))
                    .children(h.priority.map(|priority| {
                        text(
                            13.,
                            400,
                            t.muted_foreground,
                            match priority {
                                Priority::High => "·  High priority",
                                Priority::Normal => "·  Normal priority",
                                Priority::Low => "·  Low priority",
                            },
                        )
                    })),
            );
        if self.menu {
            head = head.child(self.actions(p, cx));
        }
        if let Some(goal) = p.goal.as_deref().filter(|g| !g.trim().is_empty()) {
            head = head.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(8.))
                    .child(text(13., 500, t.muted_foreground, "Goal").flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "ws-goal".into())
                            .child(words::plain(goal, cx)),
                    ),
            );
        }
        let mut links = h_flex().w_full().flex_wrap().gap(px(8.)).mt(px(10.));
        for (i, l) in p.links.iter().enumerate() {
            let url = l.url.as_ref().and_then(|u| u.web()).map(str::to_owned);
            let chip = h_flex()
                .px(px(8.))
                .py(px(5.))
                .max_w_full()
                .gap(px(6.))
                .bg(States::current(cx).surface.0)
                .rounded(px(6.))
                .child(icon(
                    if l.r#ref.ref_type() == "msg" {
                        "message-square"
                    } else {
                        "file-text"
                    },
                    14,
                    t.muted_foreground,
                ))
                .child(look::cut(12., 400, t.foreground, words::link(l)).min_w_0());
            links = if let Some(url) = url {
                links.child(
                    chip.id(("ws-link", i))
                        .focusable()
                        .tab_stop(true)
                        .focus_ring(cx)
                        .hover(|s| s.bg(t.accent))
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            } else {
                links.child(chip)
            };
        }
        head.child(links)
    }

    pub(crate) fn shows_agent(&self, generation: u64, target: &Target, cx: &App) -> bool {
        self.generation == generation
            && !self.editing()
            && self.current_head(cx).is_some_and(|h| {
                Store::global(cx).is_some_and(|s| {
                    s.read(cx)
                        .client()
                        .sessions
                        .list
                        .as_ref()
                        .is_some_and(|list| {
                            sessions(list, &h.id).any(|a| {
                                a.id == target.id && Target::head(a, cx).as_ref() == Some(target)
                            })
                        })
                })
            })
    }

    fn facts(&self, p: &Workstream, narrow: bool, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let mut facts = if narrow {
            h_flex()
                .w_full()
                .items_start()
                .gap(px(32.))
                .pb(px(20.))
                .border_b_1()
                .border_color(t.border)
        } else {
            v_flex().w(px(224.)).flex_none().gap(px(24.))
        };
        let block = |label: &'static str| {
            v_flex()
                .min_w_0()
                .when(narrow, |s| s.flex_1())
                .gap(px(8.))
                .child(text(13., 500, t.muted_foreground, label))
        };
        let row = |glyph: &'static str, body: &str, meta: String| {
            h_flex()
                .w_full()
                .items_start()
                .gap(px(8.))
                .child(icon(glyph, 16, t.muted_foreground))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(words::plain(body, cx))
                        .when(!meta.is_empty(), |r| {
                            r.child(text(12., 400, t.muted_foreground, visible(&meta)))
                        }),
                )
        };
        if !p.waiting_on.is_empty() || p.waiting_on_more != 0 {
            let mut waits = block("Waiting on");
            for watch in &p.waiting_on {
                let w = &watch.watch;
                let mut bits = vec![];
                if let Some(a) = &w.by {
                    bits.push(words::name(a));
                }
                bits.push(if w.kinds.is_empty() {
                    "Any event".into()
                } else {
                    w.kinds
                        .iter()
                        .map(|k| k.as_str().replace(['.', '_'], " "))
                        .collect::<Vec<_>>()
                        .join(", ")
                });
                let subject = p
                    .links
                    .iter()
                    .find(|l| l.r#ref == w.subject)
                    .map_or(w.subject.as_str(), |l| &l.label);
                waits = waits.child(row("clock", &bits.join(" · "), subject.to_owned()));
            }
            facts = facts.child(waits.children(more(p.waiting_on_more, cx)));
        }
        if !p.commitments.is_empty() || p.commitments_more != 0 {
            let mut promises = block("Promised");
            for c in &p.commitments {
                let who =
                    c.to.as_ref()
                        .map(|a| format!("{} · ", words::name(a)))
                        .unwrap_or_default();
                let due = c
                    .due
                    .map(|d| format!("Due {}", d.strftime("%a %-d %b %Y")))
                    .unwrap_or_default();
                promises = promises.child(row("handshake", &format!("{who}{}", c.text), due));
            }
            facts = facts.child(promises.children(more(p.commitments_more, cx)));
        }
        if let Some(s) = Store::global(cx)
            && let Some(list) = &s.read(cx).client().sessions.list
        {
            let mut agents = block("Agents");
            let mut any = false;
            for session in sessions(list, &p.head.id) {
                let body = row(
                    "circle",
                    agent::role(session.role),
                    agent::status(&session.state).word.to_owned(),
                );
                let generation = self.generation;
                agents = if self.fresh(cx)
                    && !self.editing()
                    && let Some(target) = Target::head(session, cx)
                {
                    agents.child(link(
                        body,
                        format!("ws-agent-{}", target.id),
                        generation,
                        cx,
                        move |v, cx| {
                            if !v.held && v.shows_agent(generation, &target, cx) {
                                cx.emit(Open::Agent(generation, target.clone()));
                            }
                        },
                    ))
                } else {
                    agents.child(body)
                };
                any = true;
            }
            if any {
                facts = facts.child(agents);
            }
        }
        facts
    }

    fn decisions(&self, p: &Workstream, cx: &Context<Self>) -> gpui::Div {
        let mut rows = vec![];
        let now = Clock::current(cx);
        let mut hidden = 0;
        let store = Store::global(cx);
        let inbox = store.as_ref().and_then(|s| s.read(cx).inbox());
        let focused = inbox.is_some_and(|i| i.summary.focus.is_some());
        let bridges = store.as_ref().map_or(&[][..], |s| s.read(cx).bridges());
        for d in &p.decisions {
            if d.workstream.as_ref().is_none_or(|w| w.id != p.head.id)
                || (focused && !crate::inbox::list::through(d))
            {
                hidden += 1;
                continue;
            }
            let title = words::title(d, cx);
            let meta = crate::inbox::words::quiet_line(
                d,
                &title,
                bridges,
                now,
                &jiff::tz::TimeZone::system(),
            );
            rows.push((
                Decision::Proposal(Box::new(d.clone())),
                title,
                meta,
                age(d, now),
            ));
        }
        if let Some(inbox) = inbox {
            for a in inbox.asks.iter().filter(|a| {
                a.workstream.as_ref().is_some_and(|w| w.id == p.head.id)
                    && matches!(a.state, AskState::Waiting)
                    && a.needs_you
            }) {
                if focused {
                    hidden += 1;
                    continue;
                }
                let title = match &a.what {
                    AskWhat::Permission(q) => agent::permission_title(&q.call),
                    AskWhat::Question(q) => q.question.clone(),
                };
                rows.push((
                    Decision::Ask(Box::new(a.clone())),
                    title,
                    format!("{} is waiting for you", agent::role(a.role)),
                    span(now.as_second() - a.asked_at.as_jiff().as_second()),
                ));
            }
        }
        let t = cx.theme();
        let n = rows.len();
        let mut list = v_flex()
            .w_full()
            .bg(States::current(cx).surface.0)
            .rounded(px(12.));
        let generation = self.generation;
        for (i, (d, title, meta, age)) in rows.into_iter().enumerate() {
            let key = match d.id() {
                RowId::Proposal(id) => id.to_string(),
                RowId::Ask(session, id) => format!("{session}-{id}"),
            };
            let row = h_flex()
                .w_full()
                .h(px(52.))
                .px(px(16.))
                .gap(px(12.))
                .when(i > 0, |s| s.border_t_1().border_color(t.border))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(look::cut(14., 500, t.foreground, visible(&title)))
                        .child(look::cut(12., 400, t.muted_foreground, visible(&meta))),
                )
                .child(text(12., 400, t.muted_foreground, age))
                .child(icon("chevron-right", 14, t.muted_foreground));
            if self.fresh(cx) && !self.busy {
                list = list.child(
                    row.id(SharedString::from(format!("{generation}-{key}")))
                        .debug_selector(move || format!("ws-decision-{key}"))
                        .rounded(px(8.))
                        .focusable()
                        .tab_stop(true)
                        .focus_ring(cx)
                        .hover(|s| s.bg(t.accent))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.generation == generation
                                && !v.held
                                && v.fresh(cx)
                                && v.form.is_none()
                                && !v.busy
                            {
                                cx.emit(Open::Inbox(d.clone()));
                            }
                        })),
                );
            } else {
                list = list.child(row);
            }
        }
        let unseen = (p.head.needs_you as usize).saturating_sub(n);
        let mut block = v_flex().gap(px(10.)).w_full();
        if n > 0 {
            block = block
                .child(text(
                    13.,
                    600,
                    t.foreground,
                    if n == 1 {
                        "1 decision".into()
                    } else {
                        format!("{n} decisions")
                    },
                ))
                .child(list);
        }
        if unseen > 0 || hidden > 0 || p.decisions_more > 0 {
            block = block.child(text(
                12.,
                400,
                t.muted_foreground,
                "Some decisions aren't shown. Check the Inbox and Focus.",
            ));
        }
        block
    }

    fn main_column(&self, p: &Workstream, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let mut col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(32.))
            .child(self.decisions(p, cx));
        if !p.since_looked.is_empty() || p.since_looked_more > 0 {
            let mut top = h_flex().w_full().justify_between().child(text(
                13.,
                600,
                t.foreground,
                "Since you last looked",
            ));
            if let Some(shown) = self.displayed(cx) {
                let n = shown.shown.len();
                let label = match (n, n == p.since_looked.len()) {
                    (1, true) => "Mark this seen".to_string(),
                    (_, true) => format!("Mark these {n} seen"),
                    (1, false) => "Mark 1 complete event seen".to_string(),
                    (_, false) => format!("Mark {n} complete events seen"),
                };
                let serial = self.history.serial;
                top = top.child(div().id(format!("seen-{}-{serial}", cx.entity_id())).child(
                    self.action("ws-seen", label, ButtonKind::Plain, cx, move |v, _, cx| {
                        v.mark_seen(&shown, serial, cx)
                    }),
                ));
            }
            col = col.child(
                v_flex()
                    .w_full()
                    .gap(px(12.))
                    .child(top)
                    .children(
                        p.since_looked
                            .iter()
                            .map(|e| timeline::event_line(e, false, cx)),
                    )
                    .children(more(p.since_looked_more, cx)),
            );
        }
        let mut notes = section("Notes", cx);
        for n in &p.notes {
            notes = notes.child(
                v_flex()
                    .w_full()
                    .rounded(px(10.))
                    .bg(States::current(cx).surface.0)
                    .gap(px(8.))
                    .p(px(14.))
                    .child(words::plain(&n.text, cx))
                    .child(text(
                        12.,
                        400,
                        t.muted_foreground,
                        format!("{} · {}", words::author(&n.by), words::when(n.at, cx)),
                    )),
            );
        }
        notes = notes.children(more(p.notes_more, cx));
        if !self.menu && self.can_change(cx) {
            notes = notes.child(self.add_note(cx));
        }
        col.child(self.history(p, cx)).child(notes)
    }
}

impl Render for Workstreams {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = crate::shell::Shell::is_narrow(w);
        let mut body = v_flex()
            .w_full()
            .max_w(px(960.))
            .flex_none()
            .gap(px(28.))
            .pt(px(28.))
            .pb(px(56.));
        if let Some(error) = self.read_error.as_deref().or(self.issue.as_deref()) {
            body = body.child(
                h_flex()
                    .gap(px(12.))
                    .child(text(
                        13.,
                        400,
                        States::current(cx).failed.foreground.0,
                        error.to_owned(),
                    ))
                    .when(self.read_error.is_some(), |d| {
                        d.child(
                            button(
                                "ws-refresh",
                                "Refresh",
                                ButtonKind::Plain,
                                ButtonHeight::Regular,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|v, _, _, cx| v.reload(cx))),
                        )
                    }),
            );
        } else if self.busy || self.reading && self.page.is_none() {
            body = body.child(text(
                13.,
                400,
                cx.theme().muted_foreground,
                if self.busy { "Saving…" } else { "Loading…" },
            ));
        } else if version(cx).is_none() {
            body = body.child(text(
                13.,
                400,
                cx.theme().muted_foreground,
                "Waiting for workstreams…",
            ));
        }
        if let Some(p) = &self.page {
            body = body.child(self.head(p, cx));
            if let Some(f) = &self.form {
                body = body.child(self.form_panel(f, p, w, cx));
            } else if narrow {
                body = body
                    .child(self.facts(p, true, cx))
                    .child(self.main_column(p, cx).flex_none().w_full());
            } else {
                body = body.child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(64.))
                        .child(self.main_column(p, cx))
                        .child(self.facts(p, false, cx)),
                );
            }
        } else if self.id.is_none() {
            body = body.child(self.index(cx));
        }
        v_flex()
            .size_full()
            .pt(px(crate::shell::BAR_HEIGHT))
            .id("workstreams")
            .track_focus(&self.focus)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|v, _, _, _| v.held = false),
            )
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, _, _| {
                v.held = e.is_held || e.prefer_character_input
            }))
            .on_action(cx.listener(|v, _: &crate::keys::Dismiss, w, cx| {
                if v.form.is_some() || v.menu {
                    v.cancel(w, cx);
                } else if v.id.is_some() {
                    cx.emit(Open::Stream(None));
                } else {
                    cx.propagate();
                }
            }))
            .on_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                if !v.focus.is_focused(w) || e.keystroke.modifiers.modified() {
                    return;
                }
                let key = e.keystroke.key.as_str();
                if v.id.is_none()
                    && let Some(i) = v
                        .heads
                        .workstreams
                        .iter()
                        .position(|h| Some(&h.id) == v.selected.as_ref())
                {
                    match key {
                        "enter" if !e.is_held => cx.emit(Open::Stream(v.selected.clone())),
                        "j" | "down" | "k" | "up" => {
                            let next = if matches!(key, "k" | "up") {
                                i.saturating_sub(1)
                            } else {
                                (i + 1).min(v.heads.workstreams.len() - 1)
                            };
                            v.selected = Some(v.heads.workstreams[next].id.clone());
                            // The header and rows share one scroll container.
                            let top = px(72. + 48. * next as f32);
                            let mut at = v.scroll.offset();
                            if top + at.y < px(0.) {
                                at.y = -top;
                            }
                            let overlap = top + px(48.) + at.y - v.scroll.bounds().size.height;
                            if overlap > px(0.) {
                                at.y -= overlap;
                            }
                            v.scroll.set_offset(at);
                            cx.notify();
                        }
                        _ => return,
                    }
                } else {
                    let mut at = v.scroll.offset();
                    let page = v.scroll.bounds().size.height - px(32.);
                    match key {
                        "end" => at.y = -v.scroll.max_offset().y,
                        "home" => at.y = px(0.),
                        "pagedown" => at.y -= page,
                        "pageup" => at.y += page,
                        "down" | "j" => at.y -= px(44.),
                        "up" | "k" => at.y += px(44.),
                        _ => return,
                    }
                    v.scroll.set_offset(at);
                    w.refresh();
                }
                cx.stop_propagation();
            }))
            .child(
                v_flex()
                    .id("ws-body")
                    .size_full()
                    .items_center()
                    .px(px(40.))
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(body),
            )
    }
}
