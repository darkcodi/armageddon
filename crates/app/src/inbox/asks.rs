//! The session bar in an Inbox card. Its controls belong to one selected
//! request from a particular snapshot, even if another occupies the same slot.
use super::*;
use armageddon_proto::local_api::agents::asks::AskWhat;

impl InboxView {
    pub(super) fn pick(&mut self, id: RowId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(inbox) = store.read(cx).inbox() else {
            return;
        };
        let Some(ix) = self.order(inbox).iter().position(|r| *r == id) else {
            return;
        };
        if let RowId::Proposal(id) = id {
            self.select(id, cx);
            return;
        }
        self.groups.leave();
        if let Some(event) = id.event(inbox).cloned() {
            self.scroll.scroll_to_item(self.item_of(inbox, ix));
            if let Some(card) = self.shown_card() {
                self.keep_draft(&card, cx);
            }
            self.at = ix;
            self.show_event(event, cx);
            cx.notify();
            return;
        }
        let Some(row) = id.ask(inbox).cloned() else {
            return;
        };
        let epoch = inbox.epoch();
        self.scroll.scroll_to_item(self.item_of(inbox, ix));
        if let Some(card) = self.shown_card() {
            self.keep_draft(&card, cx);
        }
        self.at = ix;
        self.show_ask(row, epoch, cx);
        cx.notify();
    }

    pub(super) fn show_ask(&mut self, row: AskRow, epoch: u64, cx: &mut Context<Self>) {
        if self
            .ask
            .as_ref()
            .is_some_and(|bar| bar.read(cx).row() == &row && bar.read(cx).epoch() == Some(epoch))
        {
            return;
        }
        self.clear_card();
        self.selected = Some(RowId::Ask(row.session.clone(), row.id.clone()));
        let owner = cx.weak_entity();
        let bar = cx.new(|_| AskBar::in_inbox(row, owner, epoch));
        self._card_acts = Some(cx.subscribe(
            &bar,
            |this, source, _: &crate::agents::ask::Later, cx| {
                if this.shown && this.ask.as_ref() == Some(&source) {
                    this.focus_list = true;
                    let at = this.at;
                    this.step(1, cx);
                    if this.at == at {
                        this.step(-1, cx);
                    }
                    cx.notify();
                }
            },
        ));
        self.ask = Some(bar);
    }

    pub(super) fn ask_row(&self, id: &RowId, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(store) = Store::global(cx) else {
            return div().into_any_element();
        };
        let Some(row) = store.read(cx).inbox().and_then(|i| id.ask(i)) else {
            return div().into_any_element();
        };
        let role = agent_words::role(row.role);
        let title = match &row.what {
            AskWhat::Permission(p) => agent_words::permission_title(&p.call),
            AskWhat::Question(q) => format!("Answer {role}: {}", agent_words::visible(&q.question)),
        };
        let age = words::span(Clock::current(cx).as_second() - row.asked_at.as_jiff().as_second());
        let title = cut(13., 500, cx.theme().foreground, title).flex_1();
        let right = text(12., 400, States::current(cx).foreground_subtle.0, age)
            .flex_none()
            .into_any_element();
        self.row_box(
            id.clone(),
            RowLine {
                title,
                right,
                line: format!("{role} is waiting for you"),
                cancel: None,
            },
            window,
            cx,
        )
    }

    pub(super) fn event_row(&self, id: &RowId, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(store) = Store::global(cx) else {
            return div().into_any_element();
        };
        let Some(event) = store.read(cx).inbox().and_then(|i| id.event(i)) else {
            return div().into_any_element();
        };
        let states = States::current(cx);
        let title_text = agent_words::visible(&event.title);
        let line_src = if !event.reason.trim().is_empty() {
            &event.reason
        } else {
            &event.summary
        };
        let line = agent_words::visible(line_src);
        let age =
            words::span(Clock::current(cx).as_second() - event.triaged_at.as_jiff().as_second());
        let title = h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .child(ui::dot(states.needs_you.solid.0))
            .child(cut(13., 500, cx.theme().foreground, title_text).flex_1());
        let right = text(12., 400, states.foreground_subtle.0, age)
            .flex_none()
            .into_any_element();
        self.row_box(
            id.clone(),
            RowLine {
                title,
                right,
                line,
                cancel: None,
            },
            window,
            cx,
        )
    }

    pub(super) fn held(&self, n: u32, until: jiff::Timestamp, cx: &Context<Self>) -> AnyElement {
        let period = Store::global(cx).and_then(|s| s.read(cx).inbox()?.period());
        let time = until
            .to_zoned_datetime(TimeZone::system())
            .strftime("%H:%M");
        h_flex()
            .gap(px(6.))
            .py(px(12.))
            .px(px(12.))
            .child(icon("moon", 14, cx.theme().muted_foreground))
            .child(
                ui::button(
                    format!("held-{period:?}"),
                    format!("{n} held until {time}"),
                    ButtonKind::Link,
                    ButtonHeight::Small,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector(|| "held".into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if period.is_none()
                        || period != Store::global(cx).and_then(|s| s.read(cx).inbox()?.period())
                    {
                        return;
                    }
                    this.revealed = period;
                    this.follow(cx);
                    this.focus.focus(window, cx);
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    pub(super) fn ask_card(&self, bar: &Entity<AskBar>, cx: &Context<Self>) -> AnyElement {
        let row = bar.read(cx).row();
        let request = OpenSession::Ask {
            session: row.session.clone(),
            bar: bar.entity_id(),
        };
        let title = row.workstream.as_ref().map_or_else(
            || agent_words::role(row.role).to_owned(),
            |ws| agent_words::visible(&ws.title),
        );
        let link = ui::button(
            "open-session",
            "Open session",
            ButtonKind::Link,
            ButtonHeight::Regular,
            ButtonState::Ready,
            cx,
        )
        .debug_selector(|| "open-session".into())
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.session_to_open(&request, cx).is_some() {
                cx.emit(request.clone());
            }
        }));
        h_flex()
            .w_full()
            .justify_center()
            .px(px(32.))
            .pt(px(40.))
            .pb(px(48.))
            .track_focus(&self.ask_focus)
            .when(self.triage, |v| v.key_context(keys::INBOX_ASK))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .gap(px(16.))
                    .child(
                        h_flex()
                            .gap(px(12.))
                            .w_full()
                            .child(
                                text(13., 500, cx.theme().foreground, title)
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .child(link),
                    )
                    .child(bar.clone()),
            )
            .into_any_element()
    }
}
