//! The active topic is authoritative. Expanding Done adds only the historical
//! heads from the separately bounded list, never replacing a current card.
use super::*;
use crate::model::WorkstreamState as Glyph;
use std::collections::HashSet;

#[path = "board_moves.rs"]
mod moves;
use moves::Pending;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Column {
    Needs,
    Doing,
    Waiting,
    Next,
    Done,
    Archived,
}

fn column(head: &WorkstreamHead) -> Column {
    if head.needs_you > 0 {
        return Column::Needs;
    }
    match head.state {
        WorkstreamState::Doing => Column::Doing,
        WorkstreamState::Waiting => Column::Waiting,
        WorkstreamState::Next => Column::Next,
        WorkstreamState::Done => Column::Done,
        WorkstreamState::Archived => Column::Archived,
    }
}

#[derive(Default)]
pub(crate) struct Board {
    pub(super) rows: Vec<WorkstreamHead>,
    pub(super) selected: Option<WorkstreamId>,
    pub(super) expanded: bool,
    known: bool,
    more: u32,
    /// The Done fold's count, as the topic last gave it.
    done: Option<DoneCount>,
    history: Option<(Version, WorkstreamList)>,
    reveal: bool,
    last_focus: Option<FocusHandle>,
    viewport: Option<gpui::Size<gpui::Pixels>>,
    // One previously opened page, in this visit only, for offline return.
    previous: Option<Workstream>,
    dragging: Option<WorkstreamId>,
    over: Option<WorkstreamState>,
    pub(super) pending: Option<Pending>,
    moves_off: bool,
    notice: Option<String>,
    pub(super) menu: Option<(WorkstreamId, WorkstreamState, Timestamp)>,
}

impl Board {
    pub(super) fn resume(&mut self, id: Option<&WorkstreamId>, cx: &App) -> Option<Workstream> {
        let id = id?;
        let page = self.previous.take()?;
        (version(cx).is_none() && &page.head.id == id).then_some(page)
    }

    pub(super) fn include(&mut self, stamp: Version, mut list: WorkstreamList, cx: &App) {
        list.workstreams
            .retain(|h| matches!(h.state, WorkstreamState::Done | WorkstreamState::Archived));
        self.history = Some((stamp, list));
        self.sync(cx);
    }

    pub(super) fn sync(&mut self, cx: &App) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(active) = &store.read(cx).client().data().workstreams else {
            return;
        };
        if let Some(stamp) = version(cx)
            && self.history.as_ref().is_some_and(|(old, _)| stamp != *old)
        {
            self.history = None;
        }
        let before = self.position();
        self.more = active.more;
        self.done = active.done;
        // A move shows in its new column until the topic confirms it, and
        // stops showing the moment the card is seen changed in any other way.
        if let Some(p) = &self.pending
            && !active
                .workstreams
                .iter()
                .any(|h| h.id == p.id && h.state == p.from && h.updated_at == p.at)
        {
            self.pending = None;
        }
        let mut seen = HashSet::new();
        let pending = self.pending.as_ref();
        self.rows = active
            .workstreams
            .iter()
            .filter(|h| self.expanded || column(h) < Column::Done)
            .filter(|h| seen.insert(h.id.clone()))
            .map(|h| {
                let mut h = h.clone();
                if let Some(p) = pending.filter(|p| p.id == h.id) {
                    h.state = p.to;
                }
                h
            })
            .collect();
        if self.expanded
            && let Some((_, list)) = &self.history
        {
            self.rows.extend(
                list.workstreams
                    .iter()
                    .filter(|h| seen.insert(h.id.clone()))
                    .cloned(),
            );
        }
        // Match sidebar ordering. Positions are never used for activation.
        // A moved card lands at the end of its column, as the topic will put it.
        let moved = self.pending.as_ref().map(|p| p.id.clone());
        self.rows.sort_by_key(|h| {
            (
                column(h),
                std::cmp::Reverse(h.needs_you),
                Some(&h.id) == moved.as_ref(),
                h.updated_at,
            )
        });
        if !self.known && self.selected.is_none() {
            self.selected = self.rows.first().map(|h| h.id.clone());
        } else if (!self.expanded || self.history.is_some())
            && self.selected.as_ref().is_some_and(|id| !seen.contains(id))
        {
            // The active snapshot alone cannot confirm removal from history.
            // During its refresh, shows_card still requires a displayed row.
            self.selected = None;
        }
        // A menu for a card that changed or left offers nothing.
        if let Some((id, from, at)) = &self.menu
            && !self
                .rows
                .iter()
                .any(|h| &h.id == id && h.state == *from && h.updated_at == *at)
        {
            self.menu = None;
        }
        self.known = true;
        self.reveal |= before != self.position();
    }

    fn position(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|h| Some(&h.id) == self.selected.as_ref())
    }

    fn step(&mut self, key: &str) -> bool {
        let rows = &self.rows;
        let Some(last) = rows.len().checked_sub(1) else {
            return false;
        };
        let at = self.position();
        let next = match key {
            "home" => 0,
            "end" => last,
            "j" | "down" => at.map_or(0, |i| (i + 1).min(last)),
            "k" | "up" => at.map_or(last, |i| i.saturating_sub(1)),
            "left" | "right" => {
                let i = at.unwrap_or(0);
                let here = column(&rows[i]);
                let start = rows.partition_point(|h| column(h) < here);
                let end = rows.partition_point(|h| column(h) <= here);
                let target = if key == "left" {
                    start.saturating_sub(1)
                } else {
                    end.min(last)
                };
                let there = column(&rows[target]);
                let first = rows.partition_point(|h| column(h) < there);
                let past = rows.partition_point(|h| column(h) <= there);
                (first + i - start).min(past - 1)
            }
            _ => return false,
        };
        self.selected = Some(rows[next].id.clone());
        self.reveal = true;
        true
    }
}

impl Workstreams {
    pub(crate) fn leave_board_or_page(&mut self, to: Option<&WorkstreamId>) -> Board {
        let mut board = std::mem::take(&mut self.board);
        board.selected = to.or(self.id.as_ref()).cloned().or(board.selected);
        board.reveal = true;
        if to.is_none() && self.id.is_some() {
            board.previous = self.page.take();
        }
        board
    }

    pub(crate) fn shows_card(&self, id: &WorkstreamId, generation: u64, cx: &App) -> bool {
        self.id.is_none()
            && self.generation == generation
            && version(cx) == self.observed
            && self.board.rows.iter().any(|h| &h.id == id)
    }

    fn open_card(&mut self, id: &WorkstreamId, generation: u64, cx: &mut Context<Self>) {
        if self.held || !self.shows_card(id, generation, cx) {
            return;
        }
        let cached = self
            .board
            .previous
            .as_ref()
            .is_some_and(|p| &p.head.id == id);
        if version(cx).is_none() && !cached {
            self.issue = Some("Details will be available when Armageddon reconnects.".into());
            cx.notify();
            return;
        }
        cx.emit(Open::Card(id.clone(), generation));
    }

    pub(super) fn board_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if matches!(key, "enter" | "space") {
            if let Some(id) = self.board.selected.clone() {
                self.open_card(&id, self.generation, cx);
            }
        } else if let Some(right) = match key {
            "shift-left" => Some(false),
            "shift-right" => Some(true),
            _ => None,
        } {
            self.shift_selected(right, cx);
        } else if self.board.step(key) {
            cx.notify();
        } else {
            return false;
        }
        true
    }
}

impl Workstreams {
    fn card(&self, h: &WorkstreamHead, w: &Window, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let state = States::current(cx);
        let id = h.id.clone();
        let label = format!("ws-{id}");
        let generation = self.generation;
        let selected = self.board.selected.as_ref() == Some(&id) && self.focus.is_focused(w);
        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .id(SharedString::from(format!("{label}-{generation}")))
            .debug_selector(move || label.clone())
            .px(px(16.))
            .py(px(12.))
            .rounded(px(12.))
            .bg(state.surface.0)
            .cursor_pointer()
            .hover(|s| s.bg(t.accent))
            .when(selected && w.last_input_was_keyboard(), |d| {
                d.shadow(ui::ring_shadows(t.ring, t.background))
            })
            .child(
                text(13., 500, t.foreground, visible(&h.title))
                    .w_full()
                    .whitespace_normal(),
            )
            .children(card_line(h, cx).map(|words| {
                text(12., 400, t.muted_foreground, words.clone())
                    .debug_selector(move || words)
                    .mt(px(2.))
                    .w_full()
                    .whitespace_normal()
            }))
            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, _, cx| {
                if e.click_count() <= 1 {
                    v.open_card(&id, generation, cx);
                }
            }))
            .when(self.movable(h, cx), |d| {
                d.on_drag(self.drag_source(h, cx), |d, _, _, cx| Self::lift(d, cx))
            })
            .when(
                self.board.pending.as_ref().is_some_and(|p| p.id == h.id),
                |d| d.opacity(0.6),
            )
            .on_mouse_down(gpui::MouseButton::Right, {
                let id = h.id.clone();
                cx.listener(move |v, _, w, cx| {
                    w.prevent_default();
                    v.open_menu(&id, w, cx);
                })
            })
            .when(
                self.board.menu.as_ref().is_some_and(|(id, ..)| id == &h.id),
                |d| d.relative().child(self.move_menu(h.state, cx)),
            );
        let chip = lines::chip(h.agent.as_ref());
        if h.needs_you > 0 || chip.is_some() {
            // The frame's foot: 12 between its parts.
            let mut line = h_flex().flex_wrap().gap(px(12.)).mt(px(12.));
            if h.needs_you > 0 {
                let n = h.needs_you;
                let word = if n == 1 { "decision" } else { "decisions" };
                line = line.child(
                    h_flex()
                        .gap(px(6.))
                        .child(ui::dot(state.needs_you.solid.0))
                        .child(
                            text(
                                12.,
                                400,
                                state.needs_you.foreground.0,
                                format!("{n} {word}"),
                            )
                            .debug_selector({
                                let s = format!("ws-{}-decisions", h.id);
                                move || s
                            }),
                        ),
                );
            }
            match chip {
                Some(lines::Chip::Working(label)) => {
                    let blue = state.working.foreground.0;
                    line = line.child(
                        h_flex()
                            .gap(px(6.))
                            .child(ui::spinner("board-working", blue))
                            .child(
                                text(12., 400, blue, label.clone()).debug_selector(move || label),
                            ),
                    );
                }
                Some(paused @ (lines::Chip::Paused | lines::Chip::Queued)) => {
                    let muted = t.muted_foreground;
                    let words = if paused == lines::Chip::Paused {
                        "Paused"
                    } else {
                        "Queued"
                    };
                    line = line.child(
                        h_flex()
                            .gap(px(6.))
                            .child(icon("square-terminal", 14, muted))
                            .child(
                                text(12., 400, muted, words).debug_selector(move || words.into()),
                            ),
                    );
                }
                None => {}
            }
            card = card.child(line);
        }
        card.when(selected && self.board.reveal, |d| {
            d.relative().child(self.reveal_control())
        })
    }

    fn reveal_control(&self) -> impl IntoElement {
        let scroll = self.scroll.clone();
        gpui::canvas(
            move |bounds, w, cx| {
                let page = scroll.bounds();
                let delta = if bounds.top() < page.top() + px(4.) {
                    page.top() + px(4.) - bounds.top()
                } else if bounds.bottom() > page.bottom() - px(4.) {
                    page.bottom() - px(4.) - bounds.bottom()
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
        .inset_0()
    }

    pub(super) fn board_view(&mut self, w: &Window, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let muted = t.muted_foreground;
        // A drag that ended anywhere but a column leaves nothing behind.
        if self.board.dragging.is_some() && !cx.has_active_drag() {
            self.board.dragging = None;
            self.board.over = None;
        }
        let lifted = self.board.dragging.clone();
        let from = lifted
            .as_ref()
            .and_then(|id| self.board.rows.iter().find(|h| &h.id == id))
            .map(|h| h.state);
        // Reveal on keyboard navigation or resize. Never fight wheel scrolling.
        let focus = w.focused(cx);
        let changed =
            focus != self.board.last_focus || self.board.viewport != Some(w.viewport_size());
        self.board.last_focus = focus;
        self.board.viewport = Some(w.viewport_size());
        let reveal = changed && w.last_input_was_keyboard();
        self.board.reveal |= reveal;
        let mut board = v_flex()
            .flex_none()
            .w_full()
            .pt(px(28.))
            .pb(px(32.))
            .min_h(w.viewport_size().height - px(crate::shell::BAR_HEIGHT))
            .child(
                h_flex()
                    .h(px(32.))
                    .mb(px(24.))
                    .child(text(22., 600, t.foreground, "Workstreams").flex_1())
                    .when(create::can_create(cx), |row| {
                        row.child(
                            h_flex()
                                .id("ws-new")
                                .debug_selector(|| "ws-new".into())
                                .size(px(32.))
                                .rounded(px(8.))
                                .justify_center()
                                .bg(t.secondary)
                                .hover(|d| d.bg(t.accent))
                                .track_focus(&self.new_button)
                                .when(reveal && self.new_button.is_focused(w), |d| {
                                    d.relative().child(self.reveal_control())
                                })
                                .focus_ring(cx)
                                .cursor_pointer()
                                .tooltip(ui::whole_text_tip(
                                    "ws-new-tip".into(),
                                    "New workstream  N",
                                ))
                                .child(icon("plus", 16, t.foreground))
                                .on_click(cx.listener(|v, e: &gpui::ClickEvent, _, cx| {
                                    if e.click_count() <= 1 && !v.held {
                                        cx.emit(Open::New);
                                    }
                                })),
                        )
                    }),
            );
        if !self.board.known {
            return board.child(text(13., 400, muted, "Waiting for workstreams…"));
        }
        // Columns reach down to the fold, so a short one is still a target.
        let mut cols = h_flex().w_full().flex_1().items_stretch().gap(px(16.));
        for (lane, title, glyph, target) in [
            (Column::Needs, "Needs you", Glyph::NeedsYou, None),
            (
                Column::Doing,
                "Doing",
                Glyph::Working,
                Some(WorkstreamState::Doing),
            ),
            (
                Column::Waiting,
                "Waiting",
                Glyph::Waiting,
                Some(WorkstreamState::Waiting),
            ),
            (
                Column::Next,
                "Next",
                Glyph::Next,
                Some(WorkstreamState::Next),
            ),
        ] {
            let cards = self
                .board
                .rows
                .iter()
                .filter(|h| column(h) == lane && Some(&h.id) != lifted.as_ref());
            let count = cards.clone().count();
            let header = h_flex()
                .h(px(28.))
                .px(px(4.))
                .gap(px(8.))
                .debug_selector(move || format!("{title}-{count}"))
                .child(ui::state_glyph(glyph, cx))
                .child(text(13., 600, t.foreground, title))
                .child(
                    text(
                        13.,
                        400,
                        States::current(cx).foreground_subtle.0,
                        count.to_string(),
                    )
                    .tabular(),
                );
            let mut col = v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(header)
                .children(cards.map(|h| self.card(h, w, cx)));
            if let Some(to) = target {
                if lifted.is_some() && self.board.over == Some(to) && from != Some(to) {
                    col = col.child(self.slot(cx));
                }
                col = self.drop_target(col, to, cx);
            }
            cols = cols.child(col);
        }
        board = board.child(cols);
        if self.board.more > 0 {
            let more = self.board.more;
            board = board.child(
                text(
                    12.,
                    400,
                    muted,
                    format!("{} more active workstreams not shown", self.board.more),
                )
                .mt(px(12.))
                .debug_selector(move || format!("ws-more-{more}")),
            );
        } else if self.board.rows.is_empty() {
            board = board.child(text(13., 400, muted, "No active workstreams").mt(px(12.)));
        }
        if let Some(issue) = &self.issue {
            board = board.child(text(13., 400, muted, issue.clone()).mt(px(12.)));
        }
        if let Some(notice) = &self.board.notice {
            board = board.child(
                text(13., 400, muted, notice.clone())
                    .mt(px(12.))
                    .debug_selector(|| "ws-move-notice".into()),
            );
        }
        let expanded = self.board.expanded;
        let enabled = version(cx).is_some() || self.board.history.is_some() || expanded;
        board = board.child(div().min_h(px(24.))).child(
            h_flex().child(
                h_flex()
                    .id("ws-include")
                    .debug_selector(|| "ws-include".into())
                    .h(px(28.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .bg(t.background)
                    .child(ui::state_glyph(Glyph::Done, cx))
                    .child({
                        let words = lines::done(
                            self.board.done.as_ref(),
                            Clock::current(cx),
                            &jiff::tz::TimeZone::system(),
                        );
                        text(13., 400, muted, words.clone()).debug_selector(move || words)
                    })
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        14,
                        muted,
                    ))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .track_focus(&self.done_button)
                            .when(reveal && self.done_button.is_focused(w), |d| {
                                d.relative().child(self.reveal_control())
                            })
                            .focus_ring(cx)
                            .hover(|s| s.bg(t.accent))
                            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                if !v.held && e.click_count() <= 1 && v.board.expanded == expanded {
                                    v.board.expanded = !expanded;
                                    v.reload(cx);
                                    if !w.last_input_was_keyboard() {
                                        v.focus.focus(w, cx);
                                    }
                                    if !expanded {
                                        v.scroll.scroll_to_bottom();
                                    }
                                }
                            }))
                    }),
            ),
        );
        if expanded {
            if self.reading {
                board = board.child(text(13., 400, muted, "Loading history…"));
            } else if let Some(error) = &self.read_error {
                board = board.child(text(13., 400, muted, error.clone()));
            }
            for (lane, title) in [(Column::Done, "Done"), (Column::Archived, "Archived")] {
                let cards = self.board.rows.iter().filter(|h| column(h) == lane);
                if cards.clone().next().is_some() {
                    if lane == Column::Archived {
                        board = board.child(text(13., 600, muted, title).mt(px(16.)));
                    }
                    board = board.child(
                        v_flex()
                            .mt(px(8.))
                            .gap(px(8.))
                            .children(cards.map(|h| self.card(h, w, cx))),
                    );
                }
            }
            if let Some((_, list)) = &self.board.history {
                if list.more > 0 {
                    let n = list.more;
                    board = board.child(
                        text(12., 400, muted, format!("{n} omitted from the full list"))
                            .debug_selector(move || format!("ws-history-more-{n}")),
                    );
                } else if !self.board.rows.iter().any(|h| column(h) >= Column::Done) {
                    board = board.child(text(13., 400, muted, "No done or archived workstreams"));
                }
            }
        }
        self.board.reveal = false;
        board
    }
}

/// A card's line, in the app's words: none when the daemon gives none.
fn card_line(h: &WorkstreamHead, cx: &App) -> Option<String> {
    let store = Store::global(cx)?;
    let client = store.read(cx).client();
    let bridges = &client.data().bridges;
    lines::line(
        h.line.as_ref()?,
        bridges,
        Clock::current(cx),
        &jiff::tz::TimeZone::system(),
    )
}
