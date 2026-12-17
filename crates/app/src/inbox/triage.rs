//! Same selection, card and text input, with the list out of the layout.
use super::*;

impl InboxView {
    pub(super) fn writing_answer(&self, cx: &App) -> bool {
        self.ask.as_ref().is_some_and(|bar| bar.read(cx).writing())
    }

    pub(crate) fn set_triage(&mut self, on: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.groups.leave();
        self.triage = on;
        self.filters.menu = false;
        if let Some(c) = self.shown_card() {
            c.update(cx, |c, cx| c.set_triage(on, cx));
        }
        if !w.focused(cx).is_some_and(|f| self.card_holds(&f, w, cx)) {
            self.focus.focus(w, cx);
        }
        if !on
            && let Some(s) = Store::global(cx)
            && let Some(i) = s.read(cx).inbox()
        {
            self.scroll.scroll_to_item(self.item_of(i, self.at));
        }
        cx.notify();
    }

    pub(super) fn navigate(&mut self, by: isize, w: &mut Window, cx: &mut Context<Self>) {
        if self.filters.menu || self.writing_answer(cx) {
            return;
        }
        self.step(by, cx);
        self.focus.focus(w, cx);
    }

    // GPUI's letter bindings also dispatch on repeat. Never let a held A
    // (or the editor's approval chord) approve a newly selected card.
    pub(super) fn approval_key(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        if e.is_held || e.prefer_character_input {
            return;
        }
        let Some(card) = self.shown_card() else {
            return;
        };
        let c = card.read(cx);
        let in_card = w.focused(cx).is_some_and(|f| self.card_holds(&f, w, cx));
        let key = &e.keystroke;
        if (key.key == "a"
            && key.modifiers == gpui::Modifiers::none()
            && !c.editing()
            && (self.focus.is_focused(w) || in_card))
            || (key.key == "enter"
                && key.modifiers == gpui::Modifiers::secondary_key(cx)
                && in_card)
        {
            self.act(Act::Approve, cx);
        }
    }

    // Keep each countdown's own Cancel available even away from Needs you.
    pub(super) fn cancellations(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let rows = s.inbox()?.rows.iter().filter(|r| {
            matches!(r.state, ProposalState::CountingDown { .. }) && Some(&r.id) != self.selected()
        });
        let mut list = v_flex()
            .id("other-countdowns")
            .when(self.triage, |v| v.w(px(318.)).mx_auto())
            .max_h(px(128.))
            .overflow_y_scroll()
            .px(px(12.));
        let mut any = false;
        for row in rows {
            any = true;
            let Some((timer, button)) = self.countdown_controls(row, cx) else {
                continue;
            };
            list = list.child(
                h_flex()
                    .py(px(4.))
                    .gap(px(8.))
                    .child(
                        cut(12., 500, cx.theme().foreground, row_title(row, s.bridges())).flex_1(),
                    )
                    .child(timer)
                    .child(button),
            );
        }
        any.then(|| list.into_any_element())
    }

    pub(super) fn one_card(&mut self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(store) = Store::global(cx) else {
            return div().into_any_element();
        };
        let Some(inbox) = store.read(cx).inbox() else {
            return div().into_any_element();
        };
        let order = self.order(inbox);
        let pos = order
            .iter()
            .position(|id| Some(id) == self.selected.as_ref());
        // A running Focus replaces the moon with its remaining time. Keep
        // the navigation arrows clear of it even with Linux window controls.
        let right = if inbox.period().is_some() && crate::chrome::draws_controls(w) {
            224.
        } else {
            176.
        };
        let mut bar = self.filter_bar(w, cx).pr(px(right)).gap(px(8.));
        if !self.filters.active()
            && let Some(Entry::Held(n, until)) = self
                .entries(inbox)
                .into_iter()
                .find(|e| matches!(e, Entry::Held(..)))
        {
            bar = bar.child(self.held(n, until, cx));
        }
        let mut cancellations = self.cancellations(cx);
        if inbox
            .rows
            .iter()
            .filter(|r| matches!(r.state, ProposalState::CountingDown { .. }))
            .count()
            == 1
        {
            bar = bar.children(cancellations.take());
        }
        let mut nav = h_flex().ml_auto().gap(px(4.));
        if let Some(i) = pos {
            let suffix = if self.filters.has_next() { "+" } else { "" };
            nav = nav.child(
                text(
                    13.,
                    400,
                    cx.theme().muted_foreground,
                    format!("{} of {}{suffix}", i + 1, order.len()),
                )
                .mr(px(8.)),
            );
        }
        for (index, (name, glyph, by, enabled)) in [
            ("triage-previous", "chevron-up", -1, self.at > 0),
            (
                "triage-next",
                "chevron-down",
                1,
                self.at + usize::from(pos.is_some()) < order.len() || self.filters.more(),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = enabled && !self.writing_answer(cx);
            nav = nav.child(
                ui::icon_button(
                    name,
                    glyph,
                    &self.arrows[index],
                    cx.theme().background,
                    w,
                    cx,
                )
                .debug_selector(move || name.into())
                .tab_stop(enabled)
                .when(!enabled, |v| v.opacity(ui::DISABLED_OPACITY))
                .when(enabled, |v| {
                    v.on_click(cx.listener(move |v, _, w, cx| v.navigate(by, w, cx)))
                }),
            );
        }
        let body = self.card_pane(false, cx);
        v_flex()
            .size_full()
            .child(bar.child(nav))
            .child(div().track_focus(&self.focus).key_context(keys::INBOX_LIST))
            .children(cancellations)
            .when(
                self.filters.rows.is_empty() || self.filters.error.is_some(),
                |v| v.children(self.filter_end(cx)),
            )
            .child(body)
            .into_any_element()
    }
}
