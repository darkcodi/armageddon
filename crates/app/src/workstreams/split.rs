//! Workstream header and tabs above the active view and a collapsible Lead chat on the right.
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
use super::inbox_tab::{AskLead, InboxTab};
use crate::activity::Activity;
use crate::api::store::Store;
use crate::pins::Pins;
use crate::ui::{StyledExt as _, text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorkstreamTab {
    #[default]
    Inbox,
    Agents,
    Pins,
    Activity,
}

impl WorkstreamTab {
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
    tab: WorkstreamTab,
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
            &inbox_tab,
            window,
            |this, _, event: &AskLead, window, cx| {
                if this.tab != WorkstreamTab::Inbox {
                    return;
                }
                if this.chat_collapsed {
                    this.toggle_chat(cx);
                }
                this.chat
                    .update(cx, |chat, cx| chat.prepare_question(&event.0, window, cx));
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
            tab: WorkstreamTab::Inbox,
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
    pub(crate) fn tab(&self) -> WorkstreamTab {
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

    pub(crate) fn set_tab(&mut self, tab: WorkstreamTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub(crate) fn toggle_chat(&mut self, cx: &mut Context<Self>) {
        self.chat_collapsed = !self.chat_collapsed;
        let collapsed = self.chat_collapsed;
        self.pins.update(cx, |p, cx| p.show_chat(!collapsed, cx));
        self.header
            .update(cx, |h, cx| h.set_chat_collapsed(collapsed, cx));
        cx.notify();
    }

    pub(crate) fn open_proposal(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        self.tab = WorkstreamTab::Inbox;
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
        self.tab = WorkstreamTab::Agents;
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
        let theme = cx.theme();
        let pending = self.inbox_tab.read(cx).pending_count(cx);
        let agents = self.agents_tab.read(cx).active_count(cx);
        let tab_bar = h_flex()
            .w_full()
            .h(px(39.))
            .flex_none()
            .px(px(28.))
            .gap(px(20.))
            .border_b_1()
            .border_color(theme.border)
            .children(WorkstreamTab::ALL.into_iter().map(|tab| {
                let active = self.tab == tab;
                let count = match tab {
                    WorkstreamTab::Inbox => pending,
                    WorkstreamTab::Agents => agents,
                    _ => 0,
                };
                h_flex()
                    .id(SharedString::from(format!("ws-tab-{}", tab.label())))
                    .debug_selector(move || format!("ws-tab-{}", tab.label()))
                    .h_full()
                    .gap(px(6.))
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(if active {
                        theme.foreground
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(|s| s.bg(theme.accent))
                    .child(text(
                        13.,
                        if active { 600 } else { 500 },
                        if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                        tab.label(),
                    ))
                    .when(count > 0, |r| {
                        r.child(text(13., 500, theme.muted_foreground, count.to_string()).tabular())
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            }));
        let content: gpui::AnyElement = match self.tab {
            WorkstreamTab::Inbox => self.inbox_tab.clone().into_any_element(),
            WorkstreamTab::Agents => self.agents_tab.clone().into_any_element(),
            WorkstreamTab::Pins => self.pins.clone().into_any_element(),
            WorkstreamTab::Activity => self.activity.clone().into_any_element(),
        };
        let width = f32::from(window.viewport_size().width);
        v_flex()
            .id("ws-split")
            .track_focus(&self.focus)
            .size_full()
            .child(self.header.clone())
            .child(tab_bar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .debug_selector(|| "ws-tab-content".into())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(content),
                    )
                    .when(!self.chat_collapsed, |row| {
                        row.child(
                            div()
                                .debug_selector(|| "ws-lead-chat".into())
                                .w(px(if width < 1200. { 312. } else { 340. }))
                                .flex_none()
                                .h_full()
                                .border_l_1()
                                .border_color(theme.border)
                                .child(self.chat.clone()),
                        )
                    }),
            )
    }
}
