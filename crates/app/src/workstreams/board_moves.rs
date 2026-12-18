//! Moving a card between Doing, Waiting and Next: by dragging, by ⇧← and ⇧→,
//! or from its menu. Each move names the head as displayed, so the daemon
//! refuses it if the card changed or now needs you. Nothing retries.
use super::*;
use armageddon_proto::local_api::ApiErrorCode;
use gpui::{BoxShadow, DragMoveEvent, WeakEntity, point};

/// The columns a person may move a card between, in board order.
pub(super) const LANES: [WorkstreamState; 3] = [
    WorkstreamState::Doing,
    WorkstreamState::Waiting,
    WorkstreamState::Next,
];

/// A move sent and not yet confirmed by the topic or refused.
pub(in crate::workstreams) struct Pending {
    pub(super) id: WorkstreamId,
    pub(super) from: WorkstreamState,
    pub(super) to: WorkstreamState,
    pub(super) at: Timestamp,
}

/// What a drag carries: the card as it was displayed when it was lifted.
pub(super) struct CardDrag {
    id: WorkstreamId,
    from: WorkstreamState,
    at: Timestamp,
    title: SharedString,
    updated: SharedString,
    view: WeakEntity<Workstreams>,
}

/// The lifted card under the pointer.
pub(super) struct Lifted {
    title: SharedString,
    updated: SharedString,
}

impl Render for Lifted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        v_flex()
            .w(px(268.))
            .px(px(16.))
            .py(px(12.))
            .rounded(px(12.))
            .bg(t.popover)
            .shadow(crate::dialogs::shadow(t.mode.is_dark()))
            .child(text(13., 500, t.foreground, self.title.clone()).whitespace_normal())
            .child(text(12., 400, t.muted_foreground, self.updated.clone()).mt(px(2.)))
    }
}

pub(super) fn lane(state: WorkstreamState) -> bool {
    LANES.contains(&state)
}

fn refusal(error: &CallError, title: &str) -> (String, bool) {
    match error {
        CallError::Api(e) if e.code == ApiErrorCode::Conflict => (
            format!("{title} changed. Check it before moving it."),
            false,
        ),
        CallError::Api(e) if e.code == ApiErrorCode::UnknownMethod => {
            ("Update the daemon to move workstreams.".into(), true)
        }
        CallError::Disconnected | CallError::Timeout => (
            "Couldn't confirm this change. Check the workstream before trying again.".into(),
            false,
        ),
        CallError::Api(e) if matches!(e.code, ApiErrorCode::Internal | ApiErrorCode::Other(_)) => (
            "Couldn't confirm this change. Check the workstream before trying again.".into(),
            false,
        ),
        _ => (call_error(error).into(), false),
    }
}

impl Workstreams {
    /// Whether `h`, as displayed, may be moved now.
    pub(super) fn movable(&self, h: &WorkstreamHead, cx: &App) -> bool {
        self.id.is_none()
            && !self.board.moves_off
            && self.board.pending.is_none()
            && h.needs_you == 0
            && lane(h.state)
            && self.form.is_none()
            && Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate))
    }

    pub(super) fn drag_source(&self, h: &WorkstreamHead, cx: &Context<Self>) -> CardDrag {
        CardDrag {
            id: h.id.clone(),
            from: h.state,
            at: h.updated_at,
            title: visible(&h.title).into(),
            updated: format!("Updated {}", words::when(h.updated_at, cx)).into(),
            view: cx.entity().downgrade(),
        }
    }

    /// The lifted card, and the board's note that a drag began.
    pub(super) fn lift(d: &CardDrag, cx: &mut App) -> Entity<Lifted> {
        if let Some(view) = d.view.upgrade() {
            view.update(cx, |v, cx| {
                v.board.dragging = Some(d.id.clone());
                v.board.over = None;
                v.board.notice = None;
                v.board.menu = None;
                cx.notify();
            });
        }
        let (title, updated) = (d.title.clone(), d.updated.clone());
        cx.new(|_| Lifted { title, updated })
    }

    pub(super) fn hover_lane(
        &mut self,
        to: WorkstreamState,
        e: &DragMoveEvent<CardDrag>,
        cx: &mut Context<Self>,
    ) {
        let inside = e.bounds.contains(&e.event.position);
        let over = if inside {
            Some(to)
        } else if self.board.over == Some(to) {
            None
        } else {
            return;
        };
        if self.board.over != over {
            self.board.over = over;
            cx.notify();
        }
    }

    pub(super) fn drop_card(&mut self, d: &CardDrag, to: WorkstreamState, cx: &mut Context<Self>) {
        self.board.dragging = None;
        self.board.over = None;
        cx.notify();
        if self.unchanged(&d.id, d.from, d.at) {
            self.move_card(&d.id, to, self.generation, cx);
        }
    }

    /// The card is still displayed exactly as it was lifted or its menu opened.
    /// Other cards may have changed meanwhile.
    fn unchanged(&self, id: &WorkstreamId, from: WorkstreamState, at: Timestamp) -> bool {
        self.board
            .rows
            .iter()
            .any(|h| &h.id == id && h.state == from && h.updated_at == at)
    }

    pub(in crate::workstreams) fn open_menu(
        &mut self,
        id: &WorkstreamId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(h) = self.board.rows.iter().find(|h| &h.id == id) else {
            return;
        };
        if self.held || !self.movable(h, cx) {
            return;
        }
        self.board.menu = Some((h.id.clone(), h.state, h.updated_at));
        self.board.selected = Some(h.id.clone());
        self.board.notice = None;
        self.menu_items[0].focus(w, cx);
        cx.notify();
    }

    /// Escape or a click outside. However a menu closes, [`Self::refocus`]
    /// puts focus back on the Board.
    pub(in crate::workstreams) fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.board.menu = None;
        cx.notify();
    }

    /// The one place focus leaves a closed menu: a sync, a drag, a move or a
    /// key may close it while one of its items has focus, and that item is no
    /// longer drawn. Runs before each render, against the last drawn frame.
    pub(in crate::workstreams) fn refocus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.board.menu.is_none() && self.menu_area.contains_focused(w, cx) {
            self.focus.focus(w, cx);
        }
    }

    fn choose(&mut self, to: WorkstreamState, cx: &mut Context<Self>) {
        // A menu whose card changed is already closed, in sync.
        let Some((id, ..)) = self.board.menu.take() else {
            return;
        };
        self.close_menu(cx);
        self.move_card(&id, to, self.generation, cx);
    }

    pub(super) fn move_menu(&self, from: WorkstreamState, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let mut panel = v_flex()
            .w(px(200.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(t.popover)
            .shadow(crate::dialogs::popover_shadow(t.mode.is_dark()))
            .occlude()
            .track_focus(&self.menu_area)
            .on_mouse_down_out(cx.listener(|v, _, _, cx| v.close_menu(cx)));
        let items = self.menu_items.clone();
        panel = panel.on_key_down(cx.listener(move |_, e: &gpui::KeyDownEvent, w, cx| {
            if crate::ui::menu_key(e, &items, w, cx) {
                cx.stop_propagation();
            }
        }));
        let others = LANES.into_iter().zip(["Doing", "Waiting", "Next"]);
        for (n, (to, name)) in others.filter(|(to, _)| *to != from).enumerate() {
            let id = format!("ws-move-{}", name.to_lowercase());
            panel = panel.child(
                h_flex()
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .h(px(28.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .focusable()
                    .tab_stop(true)
                    .track_focus(&self.menu_items[n])
                    .hover(|d| d.bg(t.accent))
                    .focus_visible(|d| d.border_color(t.ring))
                    .cursor_pointer()
                    .child(text(
                        13.,
                        400,
                        t.popover_foreground,
                        format!("Move to {name}"),
                    ))
                    .on_click(cx.listener(move |v, e: &gpui::ClickEvent, _, cx| {
                        if e.click_count() <= 1 && !v.held {
                            v.choose(to, cx);
                        }
                    })),
            );
        }
        // Below the card, so the menu never hides the card it moves.
        div()
            .absolute()
            .bottom(px(-4.))
            .right_0()
            .w(px(0.))
            .h(px(0.))
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(panel),
                )
                .with_priority(2),
            )
    }

    /// ⇧← and ⇧→: the selected card to the neighbouring lane.
    pub(super) fn shift_selected(&mut self, right: bool, cx: &mut Context<Self>) {
        let Some(id) = self.board.selected.clone() else {
            return;
        };
        let Some(h) = self.board.rows.iter().find(|h| h.id == id) else {
            return;
        };
        let Some(i) = LANES.iter().position(|s| *s == h.state) else {
            return;
        };
        let to = if right {
            LANES.get(i + 1)
        } else {
            i.checked_sub(1).map(|i| &LANES[i])
        };
        if let Some(to) = to.copied() {
            self.move_card(&id, to, self.generation, cx);
        }
    }

    pub(super) fn move_card(
        &mut self,
        id: &WorkstreamId,
        to: WorkstreamState,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.held || !lane(to) || !self.shows_card(id, generation, cx) {
            return;
        }
        let Some(h) = self.board.rows.iter().find(|h| &h.id == id).cloned() else {
            return;
        };
        if h.state == to || !self.movable(&h, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let request = MoveWorkstream {
            id: h.id.clone(),
            from: h.state,
            to,
            updated_at: h.updated_at,
        };
        self.board.notice = None;
        self.board.menu = None;
        self.board.pending = Some(Pending {
            id: h.id.clone(),
            from: h.state,
            to,
            at: h.updated_at,
        });
        self.board.selected = Some(h.id.clone());
        self.board.reveal = true;
        self.board.sync(cx);
        cx.notify();
        let call = store.update(cx, |s, _| s.call(&request));
        let title = visible(&h.title).to_string();
        cx.spawn(async move |this, cx| {
            let got = call.await;
            this.update(cx, |v, cx| {
                if let Err(e) = got {
                    let (notice, off) = refusal(&e, &title);
                    v.board.notice = Some(notice);
                    v.board.moves_off |= off;
                    v.board.pending = None;
                    v.board.sync(cx);
                }
                // A success stays pending until the topic shows it.
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn drop_target(
        &self,
        column: gpui::Div,
        to: WorkstreamState,
        cx: &Context<Self>,
    ) -> gpui::Div {
        column
            .on_drag_move::<CardDrag>(
                cx.listener(move |v, e: &DragMoveEvent<CardDrag>, _, cx| v.hover_lane(to, e, cx)),
            )
            .on_drop::<CardDrag>(cx.listener(move |v, d: &CardDrag, _, cx| v.drop_card(d, to, cx)))
    }

    pub(super) fn slot(&self, cx: &Context<Self>) -> gpui::Div {
        let working = &States::current(cx).working;
        div()
            .debug_selector(|| "ws-slot".into())
            .h(px(64.))
            .w_full()
            .rounded(px(12.))
            .bg(working.background.0)
            .shadow(vec![BoxShadow {
                color: working.border.0,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(1.),
                inset: true,
            }])
    }
}
