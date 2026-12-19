use super::*;
use armageddon_proto::local_api::{events::FoundEvent, proposals::ProposalState};

// The daemon orders decisions by the state change. A proposal may have
// been created on a different day from the one on which it was sent.
pub(super) fn at(item: &TimelineItem) -> armageddon_proto::Timestamp {
    match item {
        TimelineItem::Action { proposal } => match &proposal.state {
            ProposalState::Sent { at, .. }
            | ProposalState::Failed { at, .. }
            | ProposalState::Rejected { at, .. }
            | ProposalState::Dismissed { at }
            | ProposalState::Accepted { at, .. } => *at,
            _ => proposal.created_at,
        },
        TimelineItem::Event { event } => event.event.occurred_at,
        TimelineItem::Hidden { at, .. } => *at,
    }
}

const FILTERS: [(TimelineFilter, &str); 5] = [
    (TimelineFilter::All, "All"),
    (TimelineFilter::Messages, "Messages"),
    (TimelineFilter::AsYou, "As you"),
    (TimelineFilter::Agents, "Agents"),
    (TimelineFilter::Pipelines, "Pipelines"),
];

#[derive(Default)]
pub(super) struct History {
    pub filter: Option<TimelineFilter>,
    pub(super) items: Vec<TimelineItem>,
    next: Option<Cursor>,
    pub(super) serial: u64,
    loading: bool,
    issue: Option<&'static str>,
}

impl Workstreams {
    pub(super) fn timeline(&mut self, filter: TimelineFilter, more: bool, cx: &mut Context<Self>) {
        let (Some(id), Some(store)) = (self.id.clone(), Store::global(cx)) else {
            return;
        };
        if !self.fresh(cx)
            || more
                && (self.history.loading
                    || self.history.next.is_none()
                    || self.history.filter != Some(filter))
        {
            return;
        }
        let h = &mut self.history;
        h.serial += 1;
        h.loading = true;
        h.issue = None;
        let serial = h.serial;
        if !more {
            h.items.clear();
            h.next = None;
            h.filter = Some(filter);
        }
        let generation = self.generation;
        let before = h.next.clone();
        let call = store.update(cx, |s, _| {
            s.call(&GetTimeline {
                id,
                filter,
                before: before.clone(),
                limit: Some(20),
            })
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let reply = call.await;
            this.update(cx, |v, cx| {
                if v.history.serial != serial || !v.fresh(cx) || v.generation != generation {
                    return;
                }
                let h = &mut v.history;
                h.loading = false;
                match reply {
                    Ok(page) if before.is_some() && before == page.next => {
                        h.issue = Some("Couldn't load older events.")
                    }
                    Ok(page) => {
                        h.items.extend(page.items);
                        h.next = page.next;
                    }
                    Err(e) => h.issue = Some(call_error(&e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn history(&self, p: &Workstream, cx: &Context<Self>) -> gpui::Div {
        let h = &self.history;
        let theme = cx.theme();
        let mut top =
            h_flex()
                .justify_between()
                .child(text(13., 600, theme.foreground, "Timeline"));
        let state = if self.fresh(cx) {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let mut right = h_flex().gap(px(6.)).items_center().child(
            div().debug_selector(|| "ws-timeline-replay".into()).child(
                button(
                    "ws-replay",
                    "Replay",
                    ButtonKind::Plain,
                    ButtonHeight::Small,
                    state,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| v.toggle_timeline_replay(cx))),
            ),
        );
        if let Some(filter) = h.filter {
            let mut bar = h_flex().rounded(px(8.)).bg(theme.secondary).p(px(2.));
            for (i, (f, name)) in FILTERS.iter().copied().enumerate() {
                let style = if f == filter {
                    ButtonKind::PlainForeground
                } else {
                    ButtonKind::Plain
                };
                bar = bar.child(
                    div()
                        .debug_selector(move || format!("ws-filter-{i}"))
                        .rounded(px(6.))
                        .when(filter == f, |d| d.bg(theme.background))
                        .child(
                            button(("timeline", i), name, style, ButtonHeight::Small, state, cx)
                                .on_click(cx.listener(move |v, _, _, cx| v.timeline(f, false, cx))),
                        ),
                );
            }
            right = right.child(bar);
        } else {
            right = right.child(
                div().debug_selector(|| "ws-show-all".into()).child(
                    button(
                        "ws-all",
                        "Show all",
                        ButtonKind::Plain,
                        ButtonHeight::Small,
                        state,
                        cx,
                    )
                    .on_click(
                        cx.listener(|v, _, _, cx| v.timeline(TimelineFilter::All, false, cx)),
                    ),
                ),
            );
        }
        top = top.child(right);
        let mut panel = v_flex()
            .w_full()
            .gap(px(10.))
            .child(top)
            .children(self.replay_panel.clone());
        let items = if h.filter.is_some() {
            &h.items[..]
        } else {
            &p.timeline[..p.timeline.len().min(3)]
        };
        let mut day = None;
        let tz = jiff::tz::TimeZone::system();
        let today = Clock::current(cx).to_zoned_datetime(tz.clone()).date();
        for (index, item) in items.iter().enumerate() {
            let at = at(item);
            let time = at.as_jiff().to_zoned_datetime(tz.clone());
            if h.filter.is_some() && day != Some(time.date()) {
                let date = time.date();
                let label = if date == today {
                    "Today".into()
                } else if Some(date) == today.yesterday().ok() {
                    "Yesterday".into()
                } else {
                    date.strftime("%a %-d %b %Y").to_string()
                };
                panel = panel.child(text(12., 500, theme.muted_foreground, label));
                day = Some(date);
            }
            panel = panel.child(match item {
                TimelineItem::Event { event } => self.event_line(event, true, "tl", index, cx),
                TimelineItem::Action { proposal } => {
                    let (glyph, label) = match &proposal.state {
                        ProposalState::Sent { .. } => ("send", "Sent as you"),
                        ProposalState::Rejected { .. } => ("file-text", "Rejected"),
                        ProposalState::Failed { .. } => ("file-text", "Failed"),
                        ProposalState::Dismissed { .. } => ("file-text", "Dismissed"),
                        ProposalState::Accepted { .. } => ("check", "Accepted"),
                        _ => ("pen-line", "Proposal"),
                    };
                    line(
                        Some(glyph),
                        format!("{label} · {}", words::title(proposal, cx)),
                        words::when(at, cx),
                        cx,
                    )
                }
                TimelineItem::Hidden { count, .. } => line(
                    Some("eye-off"),
                    format!("{count} hidden"),
                    words::when(at, cx),
                    cx,
                ),
            });
        }
        if h.loading && self.fresh(cx) {
            panel = panel.child(text(13., 400, theme.muted_foreground, "Loading…"));
        } else if let Some(msg) = h.issue {
            panel = panel.child(text(13., 400, States::current(cx).failed.foreground.0, msg));
        } else if items.is_empty() {
            panel = panel.child(text(13., 400, theme.muted_foreground, "No entries"));
        }
        if !h.loading
            && (h.next.is_some() || h.issue.is_some())
            && let Some(filter) = h.filter
        {
            let serial = h.serial;
            let more = h.next.is_some();
            panel = panel.child(
                div().debug_selector(|| "ws-older".into()).child(
                    button(
                        "ws-earlier",
                        if h.issue.is_some() {
                            "Try again"
                        } else {
                            "Show older"
                        },
                        ButtonKind::Plain,
                        ButtonHeight::Regular,
                        state,
                        cx,
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if serial == v.history.serial {
                            v.timeline(filter, more, cx);
                        }
                    })),
                ),
            );
        }
        panel
    }
    pub(super) fn event_line(
        &self,
        e: &FoundEvent,
        timeline: bool,
        prefix: &'static str,
        index: usize,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let icon = match e.event.kind.as_str() {
            "change.approved" => "thumbs-up",
            "change.opened" => "git-pull-request",
            "ticket.assigned" => "user-round-plus",
            "pipeline.succeeded" => "check",
            kind if kind.starts_with("message.") => "message-square",
            _ => "file-text",
        };
        let selected = self
            .triage_inspector
            .as_ref()
            .is_some_and(|(s, b, id, _)| *s == prefix && *b == e.bridge && *id == e.event.id);
        let bridge = e.bridge.clone();
        let event_id = e.event.id.clone();
        let mut clickable = v_flex()
            .id((prefix, index))
            .debug_selector(move || format!("ws-event-{prefix}-{index}"))
            .gap(px(4.))
            .w_full()
            .rounded(px(8.))
            .px(px(6.))
            .py(px(4.))
            .mx(px(-6.))
            .cursor_pointer()
            .when(selected, |d| d.bg(States::current(cx).selected_row.0))
            .when(!selected, |d| d.hover(|s| s.bg(cx.theme().list_hover)))
            .on_click(cx.listener(move |v, _, _, cx| {
                v.inspect_event(prefix, bridge.clone(), event_id.clone(), cx);
            }))
            .child(line(
                timeline.then_some(icon),
                words::event(e),
                words::when(e.event.occurred_at, cx),
                cx,
            ));
        if !e.event.deleted
            && let Some(body) = &e.event.text
        {
            clickable = clickable.child(div().pl(px(if timeline { 26. } else { 0. })).child(
                look::rich(
                    &words::literal(body.as_str()),
                    13.,
                    cx.theme().muted_foreground,
                    cx,
                ),
            ));
        }
        let mut container = v_flex().w_full().gap(px(6.)).child(clickable);
        if let Some((s, b, id, inspector)) = &self.triage_inspector
            && *s == prefix
            && *b == e.bridge
            && *id == e.event.id
        {
            container = container.child(
                div()
                    .pl(px(if timeline { 26. } else { 0. }))
                    .child(inspector.clone()),
            );
        }
        container
    }
}

fn line(glyph: Option<&'static str>, title: String, time: String, cx: &App) -> gpui::Div {
    h_flex()
        .items_start()
        .gap(px(10.))
        .w_full()
        .children(glyph.map(|g| icon(g, 16, cx.theme().muted_foreground)))
        .child(div().flex_1().min_w_0().child(words::plain(&title, cx)))
        .child(text(12., 400, cx.theme().muted_foreground, time).flex_none())
}
