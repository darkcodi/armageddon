//! Needs you is the live Inbox. The other lists come from the daemon,
//! never by filtering a bounded snapshot or the cache of open cards.
use super::*;
use crate::ui::StyledExt as _;
use armageddon_proto::local_api::{
    Cursor,
    proposals::{ListProposals, ProposalFilter as Filter},
};

const OPTIONS: [(Filter, &str, &str); 4] = [
    (Filter::NeedsYou, "Needs you", "filter-needs-you"),
    (Filter::Deferred, "Deferred", "filter-deferred"),
    (Filter::Hidden, "Hidden by rules", "filter-hidden"),
    (Filter::Decided, "Decided", "filter-decided"),
];

pub(super) struct Filters {
    kind: Filter,
    pub(super) menu: bool,
    focus: FocusHandle,
    pub(in crate::inbox) options: [FocusHandle; OPTIONS.len()],
    pub(super) rows: Vec<ProposalBrief>,
    next: Option<Cursor>,
    task: Option<Task<()>>,
    requested: Option<u64>,
    mark: Option<u64>,
    pub(super) error: Option<String>,
    previous: Option<RowId>,
}

impl Filters {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            kind: Filter::NeedsYou,
            menu: false,
            focus: cx.focus_handle().tab_stop(true),
            options: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            rows: Vec::new(),
            next: None,
            task: None,
            requested: None,
            mark: None,
            error: None,
            previous: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.kind != Filter::NeedsYou
    }

    fn matches(filter: Filter, state: &ProposalState) -> bool {
        use ProposalState as S;
        matches!(
            (filter, state),
            (Filter::Deferred, S::Deferred { .. })
                | (Filter::Hidden, S::Hidden { .. })
                | (
                    Filter::Decided,
                    S::Sent { .. } | S::Dismissed { .. } | S::Accepted { .. } | S::Rejected { .. }
                )
        )
    }

    pub(super) fn has_next(&self) -> bool {
        self.next.is_some()
    }
    pub(super) fn more(&self) -> bool {
        self.next.is_some() && self.task.is_none()
    }

    pub(super) fn fresh(&self, cx: &App) -> bool {
        self.mark.is_some() && self.mark == fresh_mark(cx)
    }
}

fn fresh_mark(cx: &App) -> Option<u64> {
    let s = Store::global(cx)?;
    let s = s.read(cx);
    if !s.has_inbox_snapshot() || !s.can(Capability::Read) {
        return None;
    }
    Some(s.inbox()?.mark())
}

impl InboxView {
    pub(crate) fn notice_decided(
        page: &armageddon_proto::local_api::proposals::ProposalPage,
        id: &ProposalId,
    ) -> bool {
        page.rows
            .iter()
            .all(|r| !r.needs_you && Filters::matches(Filter::Decided, &r.state))
            && page.rows.iter().filter(|r| r.id == *id).count() == 1
    }

    /// Install the verified selection atomically. Switching filters first
    /// would briefly open the first row, even on a miss.
    pub(crate) fn notice_select(
        &mut self,
        destination: crate::notifications::Destination,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::notifications::Destination;
        // A group can open while View is waiting for a Decided page.
        if self.groups.open()
            || self.writing_answer(cx)
            || self.filters.menu
            || self
                .shown_card()
                .is_some_and(|c| c.read(cx).editing() || c.read(cx).busy())
        {
            return false;
        }
        let Some(mark) = fresh_mark(cx) else {
            return false;
        };
        let mut filter = Filters::new(cx);
        let id = match destination {
            Destination::Bridge(_) => return false,
            Destination::Inbox(id) => id,
            Destination::Decided(id, page) => {
                filter.kind = Filter::Decided;
                filter.rows = page.rows;
                filter.next = page.next;
                filter.mark = Some(mark);
                filter.requested = Some(mark);
                filter.previous = if self.filters.active() {
                    self.filters.previous.clone()
                } else {
                    self.selected.clone()
                };
                RowId::Proposal(id)
            }
        };
        if let Some(card) = self.shown_card() {
            self.keep_draft(&card, cx)
        }
        self.clear_card();
        self.scroll = ScrollHandle::new();
        self.filters = filter;
        self.pick(id, cx);
        cx.notify();
        true
    }

    fn filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filters.menu = false;
        cx.notify();
        if !self.shown
            || self.writing_answer(cx)
            || (filter == Filter::NeedsYou && !self.filters.active())
        {
            return;
        }
        if !self.filters.active() {
            self.filters.previous = self.selected.clone();
            if let Some(card) = self.shown_card() {
                self.keep_draft(&card, cx);
            }
        }
        self.groups.leave();
        let previous = self.filters.previous.take();
        self.filters = Filters::new(cx);
        self.filters.kind = filter;
        self.clear_card();
        self.scroll = ScrollHandle::new();
        self.at = 0;
        if self.filters.active() {
            self.filters.previous = previous;
        } else if let Some(id) = previous {
            self.pick(id, cx);
        }
        self.follow(cx);
    }

    pub(super) fn follow_filter(&mut self, cx: &mut Context<Self>) {
        let mark = self.shown.then(|| fresh_mark(cx)).flatten();
        if mark.is_none() {
            self.filters.requested = None;
            self.filters.mark = None;
            self.filters.task = None;
            self.fetching = None;
            self.filters.error = None;
        } else if mark != self.filters.requested {
            self.page(false, cx);
        }
    }

    // A new snapshot, change, or visit replaces the task, including its
    // cursor. Re-read as far as the page that held the selection.
    pub(super) fn page(&mut self, more: bool, cx: &mut Context<Self>) {
        let (Some(store), Some(mark)) = (Store::global(cx), fresh_mark(cx)) else {
            return;
        };
        if !self.shown
            || !self.filters.active()
            || (more && (!self.filters.more() || !self.filters.fresh(cx)))
        {
            return;
        }
        let mut before = if more {
            self.filters.next.clone()
        } else {
            None
        };
        let filter = self.filters.kind;
        let start = self.selected.clone();
        let count = if more { 0 } else { self.filters.rows.len() };
        if !more {
            if let Some(card) = self.shown_card() {
                card.update(cx, |c, cx| c.set_busy(true, cx));
            }
            self.fetching = None;
            self.filters.mark = None;
        }
        self.filters.error = None;
        self.filters.requested = Some(mark);
        self.filters.task = Some(cx.spawn(async move |this, cx| {
            let mut rows = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let result = loop {
                let request = ListProposals {
                    filter,
                    workstream: None,
                    before: before.clone(),
                    limit: None,
                };
                let answer = store.update(cx, |store, _| store.call(&request)).await;
                let page = match answer {
                    Err(e) => break Err(words::refused(&e)),
                    Ok(page) => page,
                };
                if page
                    .rows
                    .iter()
                    .any(|r| !Filters::matches(filter, &r.state) || r.needs_you)
                    || page.next.as_ref().is_some_and(|next| {
                        Some(next) == before.as_ref()
                            || page.rows.is_empty()
                            || !seen.insert(next.clone())
                    })
                {
                    break Err("Couldn’t verify this page.".into());
                }
                rows.extend(page.rows);
                before = page.next;
                if before.is_none() || rows.len() >= count {
                    break Ok(before);
                }
            };
            this.update(cx, |v, cx| {
                v.filters.task = None;
                cx.notify();
                if !v.shown || v.filters.kind != filter || fresh_mark(cx) != Some(mark) {
                    return;
                }
                let next = match result {
                    Ok(next) => next,
                    Err(e) => {
                        v.filters.error = Some(e);
                        return;
                    }
                };
                v.filters.mark = Some(mark);
                if !more {
                    v.filters.rows.clear();
                }
                let first = v.filters.rows.len();
                let mut ids: std::collections::HashSet<_> =
                    v.filters.rows.iter().map(|r| r.id.clone()).collect();
                v.filters
                    .rows
                    .extend(rows.into_iter().filter(|r| ids.insert(r.id.clone())));
                v.filters.next = next;
                if more && v.selected != start {
                    return;
                }
                let ix = if more {
                    first
                } else {
                    v.filters
                        .rows
                        .iter()
                        .position(|r| Some(&r.id) == v.selected())
                        .unwrap_or(v.at)
                };
                if let Some(row) = v
                    .filters
                    .rows
                    .get(ix.min(v.filters.rows.len().saturating_sub(1)))
                {
                    v.select_filtered(row.id.clone(), cx);
                } else {
                    v.clear_card();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn select_filtered(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        let Some(ix) = self.filters.rows.iter().position(|r| r.id == id) else {
            return;
        };
        if !self.filters.fresh(cx) {
            return;
        }
        let row = self.filters.rows[ix].clone();
        self.clear_card();
        self.at = ix;
        self.scroll.scroll_to_item(ix);
        self.selected = Some(RowId::Proposal(id.clone()));
        let checked = id.clone();
        let task = self.read(id.clone(), cx, move |v, got, cx| {
            if !v.filters.fresh(cx)
                || v.selected() != Some(&checked)
                || v.row_of(&checked, cx).as_ref() != Some(&row)
            {
                return;
            }
            v.fetching = None;
            let proposal = got.map_err(|e| words::refused(&e)).and_then(|p| {
                let unavailable =
                    "This proposal has changed. Choose the filter again to refresh.".to_owned();
                if p.brief.id != row.id || p.brief.state != row.state || p.brief.what != row.what {
                    return Err(unavailable);
                }
                if matches!(row.state, ProposalState::Sent { .. }) {
                    return crate::activity::sent(&row, p)
                        .ok_or_else(|| "The approved revision is unavailable.".into());
                }
                Ok(p)
            });
            match proposal {
                Ok(p) => {
                    let bridges = Store::global(cx)
                        .map(|s| s.read(cx).bridges().to_vec())
                        .unwrap_or_default();
                    let card = cx.new(|cx| {
                        Card::new(
                            p,
                            if matches!(row.state, ProposalState::Sent { .. }) {
                                &[]
                            } else {
                                &bridges
                            },
                            CardSize::Full,
                            cx,
                        )
                    });
                    if v.restoring.contains(&checked) {
                        card.update(cx, |c, cx| c.set_busy(true, cx));
                    }
                    v.put_card(checked, card, cx);
                }
                Err(e) => v.failed = Some((checked, e)),
            }
            cx.notify();
        });
        self.fetching = task.map(|t| (id, t));
        cx.notify();
    }

    // A refresh or another visit can replace this card while the call
    // is outstanding. A second Restore of that ID must still wait.
    pub(super) fn restore_filtered(
        &mut self,
        id: ProposalId,
        card: Entity<Card>,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = Store::global(cx) else {
            return;
        };
        let Some(mark) = fresh_mark(cx) else {
            return;
        };
        if !self.restoring.insert(id.clone()) {
            return;
        }
        card.update(cx, |c, cx| c.set_busy(true, cx));
        let call = s.update(cx, |s, _| s.call(&RestoreProposal { id: id.clone() }));
        cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |v, cx| {
                v.restoring.remove(&id);
                let error = match result {
                    Ok(row) if row.id == id => {
                        s.update(cx, |s, cx| s.answer_row(row, mark, cx));
                        if v.filters.active() && v.filters.fresh(cx) {
                            v.page(false, cx);
                        }
                        return;
                    }
                    Ok(_) => None,
                    Err(e) => Some(e),
                };
                if v.filters.active()
                    && v.selected() == Some(&id)
                    && v.filters.fresh(cx)
                    && let Some(current) = v.shown_card()
                {
                    current.update(cx, |c, cx| {
                        c.set_busy(false, cx);
                        if current == card {
                            match error {
                                Some(e) => c.refused(&e, cx),
                                None => {
                                    c.set_refusal(Some("Couldn’t confirm the restore.".into()), cx)
                                }
                            }
                        }
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn move_option(&self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.writing_answer(cx) {
            return;
        }
        let options = &self.filters.options;
        let from = options.iter().position(|f| f.is_focused(w));
        let to = if forward {
            from.map_or(0, |i| (i + 1) % options.len())
        } else {
            (from.unwrap_or(0) + options.len() - 1) % options.len()
        };
        options[to].focus(w, cx);
        cx.notify();
    }

    pub(super) fn filter_bar(&self, w: &Window, cx: &Context<Self>) -> gpui::Div {
        let bar = self.bar(cx);
        if Store::global(cx).is_none_or(|s| s.read(cx).inbox().is_none()) {
            return bar;
        }
        bar.justify_between().child(
            ui::icon_button(
                "inbox-filter",
                "list-filter",
                &self.filters.focus,
                cx.theme().background,
                w,
                cx,
            )
            .debug_selector(|| "inbox-filter".into())
            .on_click(cx.listener(|v, _, w, cx| {
                v.filters.menu = !v.filters.menu;
                v.filters.focus.focus(w, cx);
                cx.notify();
            })),
        )
    }

    pub(super) fn filter_menu(&self, narrow: bool, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        let Some(s) = Store::global(cx) else {
            return div().into_any_element();
        };
        let Some(inbox) = s.read(cx).inbox() else {
            return div().into_any_element();
        };
        let c = &inbox.summary.counts;
        let counts = [
            inbox.summary.needs_you.to_string(),
            c.deferred.to_string(),
            c.hidden.to_string(),
            format!("{} today", c.decided_today),
        ];
        let width = if narrow {
            NARROW_LIST_WIDTH
        } else {
            LIST_WIDTH
        };
        let mut menu = v_flex()
            .id("inbox-filters")
            .absolute()
            .top(px(46.))
            .left(px(width - 244.))
            .w(px(232.))
            .p(px(4.))
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                v.filters.menu = false;
                cx.notify();
            }));
        if self.writing_answer(cx) {
            menu = menu.child(
                text(
                    13.,
                    400,
                    t.muted_foreground,
                    "Finish your answer or press Esc before switching lists.",
                )
                .p(px(8.)),
            );
        } else {
            for (index, ((kind, name, label), count)) in OPTIONS.into_iter().zip(counts).enumerate()
            {
                menu = menu.child(
                    h_flex()
                        .id(label)
                        .debug_selector(move || label.into())
                        .track_focus(&self.filters.options[index])
                        .focus_ring(cx)
                        .h(px(29.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .bg(t.popover)
                        .hover(|s| s.bg(t.accent))
                        .cursor_pointer()
                        .gap(px(6.))
                        .child(div().w(px(14.)).when(kind == self.filters.kind, |v| {
                            v.child(icon("check", 14, t.foreground))
                        }))
                        .child(text(13., 400, t.foreground, name).flex_1())
                        .child(text(12., 400, t.muted_foreground, count))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if v.filters.menu {
                                v.filter(kind, cx);
                                v.focus.focus(w, cx);
                            }
                        })),
                );
            }
        }
        menu.into_any_element()
    }

    pub(super) fn filter_title(&self) -> &'static str {
        OPTIONS
            .iter()
            .find(|(k, _, _)| *k == self.filters.kind && self.filters.active())
            .map_or("Inbox", |(_, name, _)| name)
    }

    pub(super) fn filter_end(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let f = &self.filters;
        if !f.active() {
            return None;
        }
        let line = if let Some(error) = &f.error {
            error.as_str()
        } else if f.task.is_some() {
            "Loading…"
        } else if !f.fresh(cx) {
            "Offline"
        } else if f.more() {
            ""
        } else if f.rows.is_empty() {
            "Nothing here"
        } else {
            return None;
        };
        Some(
            v_flex()
                .p(px(12.))
                .items_center()
                .when(!line.is_empty(), |v| {
                    v.child(text(13., 400, cx.theme().muted_foreground, line.to_owned()))
                })
                .when(f.error.is_some() || line.is_empty(), |v| {
                    let more = f.more() && f.fresh(cx);
                    v.child(
                        ui::button(
                            "filter-page",
                            if f.error.is_some() {
                                "Try again"
                            } else {
                                "Load more"
                            },
                            ButtonKind::Link,
                            ButtonHeight::Small,
                            ButtonState::Ready,
                            cx,
                        )
                        .debug_selector(|| "filter-page".into())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.page(more, cx);
                            v.focus.focus(w, cx);
                        })),
                    )
                })
                .into_any_element(),
        )
    }
}
