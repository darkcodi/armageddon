//! Workstream header and tabs above the active view and a resizable, collapsible Lead chat
//! sidebar on the right.
use armageddon_proto::local_api::workstreams::{GetWorkstream, Workstream};
use armageddon_proto::local_api::{ProposalId, SessionId, Topic, WorkstreamId};
use gpui::{
    App, AppContext as _, Axis, Context, DragMoveEvent, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, InteractiveElementExt as _, h_flex, resize_handle, v_flex};

use super::agents_tab::AgentsTab;
use super::chat::{LeadChat, LeadChatEvent};
use super::header::{HeaderEvent, WorkstreamHeader};
use super::inbox_tab::{AskLead, InboxTab};
use super::notes_tab::{NotesChanged, NotesTab};
use crate::activity::Activity;
use crate::api::{store::Store, words::call_error};
use crate::events::EventsView;
use crate::pins::Pins;
use crate::sidebars::{self, LeadChatDrag, Sidebars};
use crate::ui::{StyledExt as _, text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorkstreamTab {
    #[default]
    Inbox,
    Events,
    Notes,
    Agents,
    Pins,
    Activity,
}

impl WorkstreamTab {
    pub(crate) const ALL: [Self; 6] = [
        Self::Inbox,
        Self::Events,
        Self::Notes,
        Self::Agents,
        Self::Pins,
        Self::Activity,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Events => "Events",
            Self::Notes => "Notes",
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
    /// Width occupied beside this view by the main window's left sidebar (0 when hidden/narrow).
    rail_width: f32,
    /// Pointer offset from the Lead chat seam when a resize press begins.
    chat_drag_offset: f32,
    /// Whether the Lead chat sidebar's resize handle is actively being dragged.
    dragging_chat: bool,
    page: Option<Workstream>,
    header: Entity<WorkstreamHeader>,
    chat: Entity<LeadChat>,
    inbox_tab: Entity<InboxTab>,
    events_tab: Entity<EventsView>,
    notes_tab: Entity<NotesTab>,
    agents_tab: Entity<AgentsTab>,
    pins: Entity<Pins>,
    activity: Entity<Activity>,
    last_version: Option<super::Version>,
    page_request: u64,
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
        let events_tab = cx.new(|cx| EventsView::for_workstream(id.clone(), window, cx));
        let notes_tab = cx.new(|cx| NotesTab::new(id.clone(), window, cx));
        let agents_tab = cx.new(|cx| AgentsTab::new(id.clone(), cx));
        let pins = cx.new(|cx| Pins::for_workstream(id.clone(), cx));
        let activity = cx.new(|cx| Activity::for_workstream(id.clone(), cx));

        cx.subscribe(&notes_tab, |this, _, _: &NotesChanged, cx| {
            this.refresh_page(cx);
        })
        .detach();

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
                    if this.tab == WorkstreamTab::Events && !this.events_tab.read(cx).is_relinking()
                    {
                        this.events_tab.update(cx, |e, cx| e.reload(cx));
                    }
                }
                cx.notify();
            })
            .detach();
        }

        let mut this = Self {
            id,
            tab: WorkstreamTab::Inbox,
            chat_collapsed: false,
            rail_width: 0.,
            chat_drag_offset: 0.,
            dragging_chat: false,
            page: None,
            header,
            chat,
            inbox_tab,
            events_tab,
            notes_tab,
            agents_tab,
            pins,
            activity,
            last_version: super::version(cx),
            page_request: 0,
            focus: cx.focus_handle(),
        };
        this.refresh_page(cx);
        this
    }

    pub(crate) fn id(&self) -> &WorkstreamId {
        &self.id
    }

    pub(crate) fn rail_width(&self) -> f32 {
        self.rail_width
    }

    pub(crate) fn set_rail_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if (self.rail_width - width).abs() > f32::EPSILON {
            self.rail_width = width;
            cx.notify();
        }
    }

    fn split_width(&self, window: &Window) -> f32 {
        (f32::from(window.viewport_size().width) - self.rail_width).max(0.)
    }

    fn chat_width(&self, window: &Window, cx: &App) -> f32 {
        sidebars::lead_chat_width(window, self.split_width(window), cx)
    }

    fn sync_pins_layout(&self, chat_width: f32, cx: &mut Context<Self>) {
        let chat = if self.chat_collapsed { 0. } else { chat_width };
        let (cur_rail, cur_chat) = self.pins.read(cx).layout();
        if (cur_rail - self.rail_width).abs() > f32::EPSILON
            || (cur_chat - chat).abs() > f32::EPSILON
        {
            self.pins
                .update(cx, |p, cx| p.set_layout(self.rail_width, chat, cx));
        }
    }

    fn resize_chat_to(
        &mut self,
        pointer_x: Pixels,
        right: f32,
        split_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let seam_x = f32::from(pointer_x) - self.chat_drag_offset;
        let requested = right - seam_x;
        let viewport = f32::from(window.viewport_size().width);
        let clamped = sidebars::clamp_lead_chat(Some(requested), viewport, split_width);
        Sidebars::set_lead_chat(Some(clamped), false, cx);
        self.sync_pins_layout(clamped, cx);
        cx.notify();
    }

    fn on_chat_drag_move(
        &mut self,
        event: &DragMoveEvent<LeadChatDrag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging_chat = true;
        let right = f32::from(event.bounds.right());
        let split_w = f32::from(event.bounds.size.width);
        self.resize_chat_to(event.event.position.x, right, split_w, window, cx);
    }

    fn finish_chat_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging_chat {
            self.dragging_chat = false;
            Sidebars::flush(cx);
        }
    }

    fn reset_chat_width(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.dragging_chat = false;
        Sidebars::set_lead_chat(None, true, cx);
        let chat_w = self.chat_width(window, cx);
        self.sync_pins_layout(chat_w, cx);
        cx.notify();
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

    #[cfg(test)]
    pub(crate) fn events_tab(&self) -> &Entity<EventsView> {
        &self.events_tab
    }

    #[cfg(test)]
    pub(crate) fn notes_tab(&self) -> &Entity<NotesTab> {
        &self.notes_tab
    }

    pub(crate) fn set_tab(&mut self, tab: WorkstreamTab, cx: &mut Context<Self>) {
        let changed = self.tab != tab;
        self.tab = tab;
        if changed && tab == WorkstreamTab::Events && !self.events_tab.read(cx).is_relinking() {
            self.events_tab.update(cx, |e, cx| e.reload(cx));
        }
        if changed && tab == WorkstreamTab::Notes {
            self.refresh_page(cx);
        }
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
        self.page_request = self.page_request.wrapping_add(1);
        let seq = self.page_request;
        let id = self.id.clone();
        let fut = store.update(cx, |s, _| s.call(&GetWorkstream { id }));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.page_request != seq {
                    return;
                }
                match result {
                    Ok(page) => {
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
                        let notes = page.notes.clone();
                        let notes_more = page.notes_more;
                        this.page = Some(page);
                        this.header
                            .update(cx, |h, cx| h.sync(Some(head), commitments, cx));
                        this.notes_tab
                            .update(cx, |n, cx| n.sync(notes, notes_more, cx));
                        this.chat.update(cx, |c, cx| c.set_session(lead, cx));
                        cx.notify();
                    }
                    Err(e) => {
                        let msg = call_error(&e).to_owned();
                        this.notes_tab.update(cx, |n, cx| n.set_load_error(msg, cx));
                    }
                }
            });
        })
        .detach();
    }
}

impl Render for WorkstreamSplit {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let pending = self.inbox_tab.read(cx).pending_count(cx);
        let notes = self.notes_tab.read(cx).total_count();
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
                    WorkstreamTab::Notes => notes,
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
            WorkstreamTab::Events => self.events_tab.clone().into_any_element(),
            WorkstreamTab::Notes => self.notes_tab.clone().into_any_element(),
            WorkstreamTab::Agents => self.agents_tab.clone().into_any_element(),
            WorkstreamTab::Pins => self.pins.clone().into_any_element(),
            WorkstreamTab::Activity => self.activity.clone().into_any_element(),
        };
        let chat_width = self.chat_width(window, cx);
        self.sync_pins_layout(chat_width, cx);
        let viewport_w = f32::from(window.viewport_size().width);
        let chat_seam = viewport_w - chat_width;
        let chat_handle = resize_handle("ws-lead-chat-resize", Axis::Horizontal)
            .debug_selector(|| "ws-lead-chat-resize".into())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, _| {
                    this.chat_drag_offset = sidebars::grab_offset(e.position.x, chat_seam);
                }),
            )
            .on_drag(LeadChatDrag, {
                let entity = cx.entity();
                move |drag, _, window, cx| {
                    let pointer_x = window.mouse_position().x;
                    let viewport_w = f32::from(window.viewport_size().width);
                    entity.update(cx, |this, cx| {
                        this.dragging_chat = true;
                        let split_w = this.split_width(window);
                        this.resize_chat_to(pointer_x, viewport_w, split_w, window, cx);
                    });
                    cx.new(|_| *drag)
                }
            })
            .on_double_click(cx.listener(|this, _, window, cx| {
                this.reset_chat_width(window, cx);
            }));
        v_flex()
            .id("ws-split")
            .track_focus(&self.focus)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_chat_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_chat_drag(cx)),
            )
            .size_full()
            .child(self.header.clone())
            .child(tab_bar)
            .child(
                h_flex()
                    .id("ws-split-body")
                    .on_drag_move(cx.listener(Self::on_chat_drag_move))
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
                                .id("ws-lead-chat-pane")
                                .debug_selector(|| "ws-lead-chat".into())
                                .relative()
                                .w(px(chat_width))
                                .pl(px(1.))
                                .flex_none()
                                .h_full()
                                .child(self.chat.clone())
                                .child(chat_handle),
                        )
                    }),
            )
    }
}
