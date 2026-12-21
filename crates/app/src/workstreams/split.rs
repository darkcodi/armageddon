//! Full Option B Workstream Split View:
//! - Header bar (`header.rs`): inline-editable title, state & priority selectors, Promises
//!   popover (`promises.rs`), Write Folders popover (`folders.rs`), overflow Delete menu.
//! - Left pane (`chat.rs`): persistent Lead Chat (collapsible on `< 1360px`), clickable Proposal
//!   and Subagent chips routed directly to the right pane.
//! - Right pane: 4 tabs — Inbox (`inbox_tab.rs`), Agents (`agents_tab.rs`), Pins (`pins/mod.rs`),
//!   and Activity (`activity/mod.rs`).

use armageddon_proto::local_api::workstreams::{GetWorkstream, Workstream};
use armageddon_proto::local_api::{ProposalId, SessionId, Topic, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::agents_tab::AgentsTab;
use super::chat::{LeadChat, LeadChatEvent};
use super::header::{HeaderEvent, WorkstreamHeader};
use super::inbox_tab::InboxTab;
use crate::activity::Activity;
use crate::api::store::Store;
use crate::pins::Pins;
use crate::theme::States;
use crate::ui::{self, text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RightTab {
    #[default]
    Inbox,
    Agents,
    Pins,
    Activity,
}

impl RightTab {
    pub(crate) const ALL: [Self; 4] = [Self::Inbox, Self::Agents, Self::Pins, Self::Activity];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Agents => "Agents",
            Self::Pins => "Pins",
            Self::Activity => "Activity",
        }
    }
}

pub(crate) enum WorkstreamEvent {
    Deleted,
}

impl EventEmitter<WorkstreamEvent> for WorkstreamSplit {}

pub(crate) struct WorkstreamSplit {
    id: WorkstreamId,
    tab: RightTab,
    chat_collapsed: bool,
    page: Option<Workstream>,
    header: Entity<WorkstreamHeader>,
    chat: Entity<LeadChat>,
    inbox_tab: Entity<InboxTab>,
    agents_tab: Entity<AgentsTab>,
    pins: Entity<Pins>,
    activity: Entity<Activity>,
    last_version: Option<super::Version>,
    focus: FocusHandle,
}

impl WorkstreamSplit {
    pub(crate) fn new(id: WorkstreamId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_head = Store::global(cx).and_then(|store| {
            store
                .read(cx)
                .workstream_heads()
                .iter()
                .find(|w| w.id == id)
                .cloned()
        });
        let initial_lead = initial_head.as_ref().and_then(|h| h.lead_session.clone());

        let header = cx.new(|cx| WorkstreamHeader::new(id.clone(), initial_head, cx));
        let chat = cx.new(|cx| LeadChat::new(initial_lead, window, cx));
        let inbox_tab = cx.new(|cx| InboxTab::new(id.clone(), cx));
        let agents_tab = cx.new(|cx| AgentsTab::new(id.clone(), cx));
        let pins = cx.new(|cx| Pins::for_workstream(id.clone(), cx));
        let activity = cx.new(|cx| Activity::for_workstream(id.clone(), cx));

        cx.subscribe_in(
            &header,
            window,
            |this, _, event: &HeaderEvent, _, cx| match event {
                HeaderEvent::Changed => this.refresh_page(cx),
                HeaderEvent::Deleted => cx.emit(WorkstreamEvent::Deleted),
                HeaderEvent::ToggleChat => this.toggle_chat(cx),
            },
        )
        .detach();

        cx.subscribe_in(
            &chat,
            window,
            |this, _, event: &LeadChatEvent, window, cx| match event {
                LeadChatEvent::OpenProposal(prop_id) => {
                    this.open_proposal(prop_id.clone(), cx);
                }
                LeadChatEvent::OpenSubagent(session_id) => {
                    this.open_subagent(session_id.clone(), window, cx);
                }
            },
        )
        .detach();

        if let Some(store) = Store::global(cx) {
            store.update(cx, |s, cx| s.watch(Topic::Inbox, cx));
            cx.observe(&store, |this, _, cx| {
                let current = super::version(cx);
                if current != this.last_version {
                    this.last_version = current;
                    this.sync_head_from_store(cx);
                    this.refresh_page(cx);
                }
                cx.notify();
            })
            .detach();
        }

        let mut this = Self {
            id,
            tab: RightTab::Inbox,
            chat_collapsed: false,
            page: None,
            header,
            chat,
            inbox_tab,
            agents_tab,
            pins,
            activity,
            last_version: super::version(cx),
            focus: cx.focus_handle(),
        };
        this.refresh_page(cx);
        this
    }

    pub(crate) fn id(&self) -> &WorkstreamId {
        &self.id
    }

    #[cfg(test)]
    pub(crate) fn tab(&self) -> RightTab {
        self.tab
    }

    #[cfg(test)]
    pub(crate) fn chat_collapsed(&self) -> bool {
        self.chat_collapsed
    }

    #[cfg(test)]
    pub(crate) fn agents_tab(&self) -> &Entity<AgentsTab> {
        &self.agents_tab
    }

    pub(crate) fn set_tab(&mut self, tab: RightTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub(crate) fn toggle_chat(&mut self, cx: &mut Context<Self>) {
        self.chat_collapsed = !self.chat_collapsed;
        let collapsed = self.chat_collapsed;
        self.header
            .update(cx, |h, cx| h.set_chat_collapsed(collapsed, cx));
        cx.notify();
    }

    pub(crate) fn open_proposal(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        self.tab = RightTab::Inbox;
        self.inbox_tab
            .update(cx, |tab, cx| tab.select_proposal(id, cx));
        cx.notify();
    }

    pub(crate) fn open_subagent(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab = RightTab::Agents;
        self.agents_tab
            .update(cx, |tab, cx| tab.select_session(id, window, cx));
        cx.notify();
    }

    fn sync_head_from_store(&mut self, cx: &mut Context<Self>) {
        let Some(head) = Store::global(cx).and_then(|store| {
            store
                .read(cx)
                .workstream_heads()
                .iter()
                .find(|w| w.id == self.id)
                .cloned()
        }) else {
            return;
        };
        let lead = head.lead_session.clone();
        let commitments = self
            .page
            .as_ref()
            .map(|p| p.commitments.clone())
            .unwrap_or_default();
        self.header
            .update(cx, |h, cx| h.sync(Some(head), commitments, cx));
        if lead.is_some() {
            self.chat.update(cx, |c, cx| c.set_session(lead, cx));
        }
    }

    fn refresh_page(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let id = self.id.clone();
        let fut = store.update(cx, |s, _| s.call(&GetWorkstream { id }));
        cx.spawn(async move |this, cx| {
            let Ok(page) = fut.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if page.head.id != this.id {
                    return;
                }
                let lead = page
                    .lead_session
                    .clone()
                    .or_else(|| page.head.lead_session.clone());
                let mut head = page.head.clone();
                if head.folders.is_empty() && !page.folders.is_empty() {
                    head.folders = page.folders.clone();
                }
                let commitments = page.commitments.clone();
                this.page = Some(page);
                this.header
                    .update(cx, |h, cx| h.sync(Some(head), commitments, cx));
                this.chat.update(cx, |c, cx| c.set_session(lead, cx));
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for WorkstreamSplit {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let narrow = f32::from(window.viewport_size().width) < 1360.;
        let show_chat = !self.chat_collapsed;
        let pending = self.inbox_tab.read(cx).pending_count(cx);

        let tab_bar = h_flex()
            .h(px(40.))
            .flex_none()
            .px(px(14.))
            .gap(px(4.))
            .border_b_1()
            .border_color(theme.border)
            .items_center()
            .children(RightTab::ALL.into_iter().map(|tab| {
                let active = self.tab == tab;
                let badge = (tab == RightTab::Inbox && pending > 0).then_some(pending);
                h_flex()
                    .id(SharedString::from(format!("ws-tab-{}", tab.label())))
                    .h(px(28.))
                    .px(px(10.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .bg(if active {
                        theme.secondary
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(|s| s.bg(theme.accent))
                    .child(text(
                        12.,
                        if active { 600 } else { 500 },
                        if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                        tab.label(),
                    ))
                    .when_some(badge, |r, count| {
                        r.child(
                            h_flex()
                                .gap(px(4.))
                                .items_center()
                                .child(ui::dot(states.needs_you.solid.0))
                                .child(text(
                                    11.,
                                    600,
                                    states.needs_you.foreground.0,
                                    count.to_string(),
                                )),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            }));

        let right_content: gpui::AnyElement = match self.tab {
            RightTab::Inbox => self.inbox_tab.clone().into_any_element(),
            RightTab::Agents => self.agents_tab.clone().into_any_element(),
            RightTab::Pins => self.pins.clone().into_any_element(),
            RightTab::Activity => self.activity.clone().into_any_element(),
        };

        v_flex()
            .id("ws-split")
            .track_focus(&self.focus)
            .size_full()
            .child(self.header.clone())
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(show_chat, |row| {
                        row.child(
                            div()
                                .w(px(if narrow { 340. } else { 420. }))
                                .flex_none()
                                .h_full()
                                .border_r_1()
                                .border_color(theme.border)
                                .child(self.chat.clone()),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(tab_bar)
                            .child(div().flex_1().min_h_0().child(right_content)),
                    ),
            )
    }
}
