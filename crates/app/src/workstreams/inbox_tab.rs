//! Right-pane Inbox tab for a single workstream.
//!
//! Shows pending proposals (`Card`) and waiting agent asks (`AskBar`) belonging strictly to
//! this workstream.

use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, AnswerUnknown, CancelCountdown, DeferProposal, DismissProposal, Proposal,
    ProposalBrief, RejectProposal, RestoreProposal,
};
use armageddon_proto::local_api::{AskId, ProposalId, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::ask::AskBar;
use crate::api::inbox::in_inbox;
use crate::api::store::Store;
use crate::inbox::card::{Act, Approval, Card, Size, attribution_pill};
use crate::inbox::title::row_title;
use crate::theme::States;
use crate::ui::{icon, text};

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedItem {
    Proposal(ProposalId),
    Ask(AskId),
}

pub(crate) struct InboxTab {
    workstream_id: WorkstreamId,
    selected: Option<SelectedItem>,
    card: Option<Entity<Card>>,
    ask_bar: Option<Entity<AskBar>>,
    loading_id: Option<ProposalId>,
    error: Option<String>,
}

impl InboxTab {
    pub(crate) fn new(workstream_id: WorkstreamId, cx: &mut Context<Self>) -> Self {
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |this, _, cx| {
                this.sync_selection(cx);
                cx.notify();
            })
            .detach();
        }
        Self {
            workstream_id,
            selected: None,
            card: None,
            ask_bar: None,
            loading_id: None,
            error: None,
        }
    }

    /// Pending proposal briefs + waiting asks for this workstream.
    pub(crate) fn items(&self, cx: &gpui::App) -> (Vec<ProposalBrief>, Vec<AskRow>) {
        let Some(store) = Store::global(cx) else {
            return (Vec::new(), Vec::new());
        };
        let Some(inbox) = store.read(cx).inbox() else {
            return (Vec::new(), Vec::new());
        };
        let proposals = inbox
            .rows
            .iter()
            .filter(|r| {
                in_inbox(&r.state)
                    && r.workstream
                        .as_ref()
                        .is_some_and(|w| w.id == self.workstream_id)
            })
            .cloned()
            .collect();
        let asks = inbox
            .asks
            .iter()
            .filter(|a| {
                a.workstream
                    .as_ref()
                    .is_some_and(|w| w.id == self.workstream_id)
            })
            .cloned()
            .collect();
        (proposals, asks)
    }

    pub(crate) fn pending_count(&self, cx: &gpui::App) -> usize {
        let (p, a) = self.items(cx);
        p.len() + a.len()
    }

    pub(crate) fn select_proposal(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        self.selected = Some(SelectedItem::Proposal(id.clone()));
        self.ask_bar = None;
        self.error = None;
        self.load_proposal(id, cx);
        cx.notify();
    }

    pub(crate) fn select_ask(&mut self, row: AskRow, cx: &mut Context<Self>) {
        self.selected = Some(SelectedItem::Ask(row.id.clone()));
        self.card = None;
        self.loading_id = None;
        self.error = None;
        self.ask_bar = Some(cx.new(|_| AskBar::new(row)));
        cx.notify();
    }

    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let (proposals, asks) = self.items(cx);
        if let Some(SelectedItem::Proposal(id)) = &self.selected
            && let Some(brief) = proposals.iter().find(|p| &p.id == id)
        {
            if let Some(card) = &self.card {
                card.update(cx, |c, cx| c.set_state(brief, cx));
            }
            return;
        }
        if let Some(SelectedItem::Ask(id)) = &self.selected
            && asks.iter().any(|a| &a.id == id)
        {
            return;
        }
        if let Some(first) = proposals.first() {
            let id = first.id.clone();
            if self.selected != Some(SelectedItem::Proposal(id.clone())) {
                self.select_proposal(id, cx);
            }
        } else if let Some(first) = asks.first() {
            self.select_ask(first.clone(), cx);
        } else {
            self.selected = None;
            self.card = None;
            self.ask_bar = None;
        }
    }

    fn load_proposal(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.loading_id.as_ref() == Some(&id) {
            return;
        }
        self.loading_id = Some(id.clone());
        let fut = store.update(cx, |s, _| s.get_proposal(&id));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.loading_id.as_ref() != Some(&id) {
                    return;
                }
                this.loading_id = None;
                if this.selected != Some(SelectedItem::Proposal(id.clone())) {
                    return;
                }
                match result {
                    Ok(proposal) => this.mount_card(proposal, cx),
                    Err(e) => {
                        this.error = Some(crate::api::words::call_error(&e).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn mount_card(&mut self, proposal: Proposal, cx: &mut Context<Self>) {
        let bridges = Store::global(cx)
            .map(|s| s.read(cx).bridges().to_vec())
            .unwrap_or_default();
        let card = cx.new(|cx| Card::new(proposal, &bridges, Size::Full, cx));
        cx.subscribe(&card, |this, card, act: &Act, cx| {
            this.handle_act(card, act.clone(), cx);
        })
        .detach();
        self.card = Some(card);
        self.ask_bar = None;
        self.error = None;
    }

    fn handle_act(&mut self, card: Entity<Card>, act: Act, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let id = card.read(cx).proposal().brief.id.clone();
        match act {
            Act::ResumeRefresh => {
                self.load_proposal(id, cx);
            }
            Act::Approve => {
                let Some(approval) = card.read(cx).approval(cx) else {
                    return;
                };
                card.update(cx, |c, cx| c.set_busy(true, cx));
                match approval {
                    Approval::Approve(params) => {
                        let fut = store.update(cx, |s, _| s.call(&params));
                        Self::finish_call(card, store, fut, cx);
                    }
                    Approval::EditAndApprove(params) => {
                        let fut = store.update(cx, |s, _| s.call(&params));
                        Self::finish_call(card, store, fut, cx);
                    }
                }
            }
            Act::Accept => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&AcceptSuggestion { id }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::Dismiss => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&DismissProposal { id }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::Reject => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&RejectProposal { id, reason: None }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::Defer(until) => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&DeferProposal { id, until }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::Restore => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&RestoreProposal { id }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::CancelCountdown => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&CancelCountdown { id }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::AnswerUnknown(posted) => {
                card.update(cx, |c, cx| c.set_busy(true, cx));
                let fut = store.update(cx, |s, _| s.call(&AnswerUnknown { id, posted }));
                Self::finish_call(card, store, fut, cx);
            }
            Act::ViewSession(_)
            | Act::Walkthrough(_)
            | Act::Investigate(_)
            | Act::OpenWorkstream(_)
            | Act::Recheck => {}
        }
    }

    fn finish_call(
        card: Entity<Card>,
        store: Entity<Store>,
        fut: impl std::future::Future<Output = Result<ProposalBrief, crate::api::client::CallError>>
        + 'static,
        cx: &mut Context<Self>,
    ) {
        let mark = store.read(cx).inbox().map_or(0, |i| i.mark());
        cx.spawn(async move |_, cx| {
            let result = fut.await;
            card.update(cx, |c, cx| {
                c.set_busy(false, cx);
                match result {
                    Ok(brief) => {
                        c.set_state(&brief, cx);
                        store.update(cx, |s, cx| s.answer_row(brief, mark, cx));
                    }
                    Err(e) => c.refused(&e, cx),
                }
            });
        })
        .detach();
    }
}

impl Render for InboxTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (proposals, asks) = self.items(cx);
        if self.selected.is_none() && (!proposals.is_empty() || !asks.is_empty()) {
            self.sync_selection(cx);
        }
        let states = States::current(cx);
        let bridges = Store::global(cx)
            .map(|s| s.read(cx).bridges().to_vec())
            .unwrap_or_default();
        let total = proposals.len() + asks.len();

        if total == 0 {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(icon("inbox", 20, theme.muted_foreground))
                .child(text(13., 500, theme.foreground, "All caught up"))
                .child(text(
                    12.,
                    400,
                    theme.muted_foreground,
                    "No pending approvals or asks for this workstream.",
                ))
                .into_any_element();
        }

        let selector_strip = (total > 1).then(|| {
            h_flex()
                .w_full()
                .flex_none()
                .flex_wrap()
                .gap(px(6.))
                .px(px(16.))
                .py(px(10.))
                .border_b_1()
                .border_color(theme.border)
                .children(proposals.iter().map(|p| {
                    let active = self.selected == Some(SelectedItem::Proposal(p.id.clone()));
                    let id = p.id.clone();
                    let label = crate::agents::words::visible(&row_title(p, &bridges));
                    let pill = attribution_pill(p);
                    h_flex()
                        .id(SharedString::from(format!(
                            "ws-inbox-item-{}",
                            p.id.as_str()
                        )))
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(6.))
                        .rounded(px(6.))
                        .bg(if active {
                            theme.accent
                        } else {
                            theme.secondary
                        })
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .items_center()
                        .max_w(px(260.))
                        .when(p.needs_you, |r| {
                            r.child(crate::ui::dot(states.needs_you.solid.0))
                        })
                        .child(text(12., 500, theme.foreground, label).truncate())
                        .when_some(pill, |r, s| {
                            r.child(text(11., 400, theme.muted_foreground, s).truncate())
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_proposal(id.clone(), cx);
                        }))
                }))
                .children(asks.iter().map(|a| {
                    let active = self.selected == Some(SelectedItem::Ask(a.id.clone()));
                    let row = a.clone();
                    h_flex()
                        .id(SharedString::from(format!("ws-ask-item-{}", a.id.as_str())))
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(6.))
                        .rounded(px(6.))
                        .bg(if active {
                            theme.accent
                        } else {
                            theme.secondary
                        })
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .items_center()
                        .child(crate::ui::dot(states.needs_you.solid.0))
                        .child(text(12., 500, theme.foreground, "Agent question"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_ask(row.clone(), cx);
                        }))
                }))
        });

        let body: gpui::AnyElement = if let Some(card) = self.card.clone() {
            div()
                .id("ws-inbox-card-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(card)
                .into_any_element()
        } else if let Some(bar) = self.ask_bar.clone() {
            div()
                .id("ws-inbox-ask-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(20.))
                .child(bar)
                .into_any_element()
        } else if let Some(err) = self.error.clone() {
            div()
                .p(px(20.))
                .child(text(13., 400, states.failed.foreground.0, err))
                .into_any_element()
        } else {
            div()
                .p(px(20.))
                .child(text(13., 400, theme.muted_foreground, "Loading…"))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .children(selector_strip)
            .child(body)
            .into_any_element()
    }
}
