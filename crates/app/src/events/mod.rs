//! Events view: filterable chronological list of stored bridge events with categorization status
//! and manual relinking across workstreams.

pub(crate) mod display;

use std::collections::BTreeSet;

use armageddon_proto::local_api::events::{
    EventCatStatus, EventRow, EventStatusFilter, ListEvents, RelinkEvent,
};
use armageddon_proto::local_api::workstreams::{WorkstreamHead, WorkstreamTitle};
use armageddon_proto::local_api::{Capability, Cursor, WorkstreamId};
use armageddon_proto::{BridgeId, EventId};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::words::visible;
use crate::api::{store::Store, words::call_error};
use crate::theme::States;
use crate::ui;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StatusChoice {
    #[default]
    All,
    Pending,
    Linked,
    Proposed,
    Discarded,
}

impl StatusChoice {
    pub(crate) const ALL: [Self; 5] = [
        Self::All,
        Self::Linked,
        Self::Proposed,
        Self::Pending,
        Self::Discarded,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pending => "Pending",
            Self::Linked => "Linked",
            Self::Proposed => "Proposed",
            Self::Discarded => "Discarded",
        }
    }

    pub(crate) fn as_filter(self) -> Option<EventStatusFilter> {
        match self {
            Self::All => None,
            Self::Pending => Some(EventStatusFilter::Pending),
            Self::Linked => Some(EventStatusFilter::Linked),
            Self::Proposed => Some(EventStatusFilter::Proposed),
            Self::Discarded => Some(EventStatusFilter::Discarded),
        }
    }
}

struct RelinkState {
    bridge: BridgeId,
    event_id: EventId,
    selected: BTreeSet<WorkstreamId>,
    busy: bool,
    error: Option<String>,
}

pub(crate) struct EventsView {
    workstream_id: Option<WorkstreamId>,
    bridge_filter: Option<BridgeId>,
    bridge_menu: bool,
    status_filter: StatusChoice,
    query: String,
    search_input: Option<Entity<InputState>>,
    rows: Vec<EventRow>,
    next: Option<Cursor>,
    loading: bool,
    error: Option<String>,
    relinking: Option<RelinkState>,
    request_seq: u64,
}

impl EventsView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(None, window, cx)
    }

    pub(crate) fn for_workstream(
        workstream_id: WorkstreamId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(Some(workstream_id), window, cx)
    }

    fn build(
        workstream_id: Option<WorkstreamId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search events…"));
        cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next_q = input.read(cx).value().trim().to_string();
                if next_q != this.query {
                    this.query = next_q;
                    this.reload(cx);
                }
            }
        })
        .detach();
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        let mut this = Self {
            workstream_id,
            bridge_filter: None,
            bridge_menu: false,
            status_filter: StatusChoice::All,
            query: String::new(),
            search_input: Some(search_input),
            rows: Vec::new(),
            next: None,
            loading: false,
            error: None,
            relinking: None,
            request_seq: 0,
        };
        this.reload(cx);
        this
    }

    pub(crate) fn is_relinking(&self) -> bool {
        self.relinking.is_some()
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[EventRow] {
        &self.rows
    }

    #[cfg(test)]
    pub(crate) fn workstream_id(&self) -> Option<&WorkstreamId> {
        self.workstream_id.as_ref()
    }

    pub(crate) fn list_params(&self, before: Option<Cursor>) -> ListEvents {
        ListEvents {
            bridge: self.bridge_filter.clone(),
            workstream_id: self.workstream_id.clone(),
            status: if self.workstream_id.is_some() {
                None
            } else {
                self.status_filter.as_filter()
            },
            query: (!self.query.is_empty()).then(|| self.query.clone()),
            before,
            limit: Some(50),
        }
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.request_seq += 1;
        let seq = self.request_seq;
        self.loading = true;
        self.error = None;
        let params = self.list_params(None);
        let fut = store.update(cx, |s, _| s.list_events(&params));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.request_seq != seq {
                    return;
                }
                this.loading = false;
                match res {
                    Ok(page) => {
                        this.rows = page.items;
                        this.next = page.next;
                        if let Some(relink) = &this.relinking
                            && !relink.busy
                            && !this.rows.iter().any(|r| {
                                r.event.bridge == relink.bridge
                                    && r.event.event.id == relink.event_id
                            })
                        {
                            this.relinking = None;
                        }
                    }
                    Err(e) => {
                        this.error = Some(call_error(&e).to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let (Some(store), Some(cursor)) = (Store::global(cx), self.next.clone()) else {
            return;
        };
        if self.loading {
            return;
        }
        let seq = self.request_seq;
        self.loading = true;
        let params = self.list_params(Some(cursor));
        let fut = store.update(cx, |s, _| s.list_events(&params));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.request_seq != seq {
                    return;
                }
                this.loading = false;
                match res {
                    Ok(page) => {
                        this.rows.extend(page.items);
                        this.next = page.next;
                    }
                    Err(e) => {
                        this.error = Some(call_error(&e).to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_bridge_filter(&mut self, bridge: Option<BridgeId>, cx: &mut Context<Self>) {
        self.bridge_menu = false;
        cx.notify();
        if self.bridge_filter != bridge {
            self.bridge_filter = bridge;
            self.reload(cx);
        }
    }

    fn set_status_filter(&mut self, status: StatusChoice, cx: &mut Context<Self>) {
        if self.status_filter != status {
            self.status_filter = status;
            self.reload(cx);
        }
    }

    fn start_relink(&mut self, row: &EventRow, cx: &mut Context<Self>) {
        let key = (&row.event.bridge, &row.event.event.id);
        if self
            .relinking
            .as_ref()
            .is_some_and(|r| (&r.bridge, &r.event_id) == key)
        {
            self.relinking = None;
            cx.notify();
            return;
        }
        let selected = match &row.status {
            EventCatStatus::Linked { workstreams } => {
                workstreams.iter().map(|w| w.id.clone()).collect()
            }
            _ => BTreeSet::new(),
        };
        self.relinking = Some(RelinkState {
            bridge: row.event.bridge.clone(),
            event_id: row.event.event.id.clone(),
            selected,
            busy: false,
            error: None,
        });
        cx.notify();
    }

    fn toggle_relink_ws(&mut self, id: WorkstreamId, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.relinking {
            if !state.selected.remove(&id) {
                state.selected.insert(id);
            }
            cx.notify();
        }
    }

    fn save_relink(&mut self, cx: &mut Context<Self>) {
        let (Some(store), Some(state)) = (Store::global(cx), self.relinking.as_mut()) else {
            return;
        };
        if state.busy {
            return;
        }
        state.busy = true;
        state.error = None;
        let params = RelinkEvent {
            bridge: state.bridge.clone(),
            event_id: state.event_id.clone(),
            workstream_ids: state.selected.iter().cloned().collect(),
        };
        let fut = store.update(cx, |s, _| s.relink_event(&params));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(updated) => {
                    let keep = match &this.workstream_id {
                        Some(ws_id) => is_linked_to(&updated.status, ws_id),
                        None => true,
                    };
                    if keep {
                        if let Some(existing) = this.rows.iter_mut().find(|r| {
                            r.event.bridge == updated.event.bridge
                                && r.event.event.id == updated.event.event.id
                        }) {
                            *existing = updated;
                        }
                    } else {
                        this.rows.retain(|r| {
                            !(r.event.bridge == updated.event.bridge
                                && r.event.event.id == updated.event.event.id)
                        });
                    }
                    this.relinking = None;
                    cx.notify();
                }
                Err(e) => {
                    if let Some(s) = &mut this.relinking {
                        s.busy = false;
                        s.error = Some(call_error(&e).to_string());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(crate) fn is_linked_to(status: &EventCatStatus, workstream_id: &WorkstreamId) -> bool {
    matches!(
        status,
        EventCatStatus::Linked { workstreams }
            if workstreams.iter().any(|w| &w.id == workstream_id)
    )
}

pub(crate) fn relink_workstream_options(
    heads: &[WorkstreamHead],
    status: &EventCatStatus,
) -> Vec<WorkstreamTitle> {
    let mut options: Vec<WorkstreamTitle> = heads
        .iter()
        .map(|w| WorkstreamTitle {
            id: w.id.clone(),
            title: w.title.clone(),
        })
        .collect();
    if let EventCatStatus::Linked { workstreams } = status {
        for linked in workstreams {
            if !options.iter().any(|o| o.id == linked.id) {
                options.push(linked.clone());
            }
        }
    }
    options
}

pub(crate) fn status_pill_label(status: &EventCatStatus) -> String {
    match status {
        EventCatStatus::Pending => "Pending".into(),
        EventCatStatus::Linked { workstreams } => {
            if workstreams.is_empty() {
                "Linked".into()
            } else if workstreams.len() == 1 {
                format!("Linked · {}", workstreams[0].title)
            } else {
                format!(
                    "Linked · {} (+{})",
                    workstreams[0].title,
                    workstreams.len() - 1
                )
            }
        }
        EventCatStatus::Proposed { title, .. } => format!("Proposed · {title}"),
        EventCatStatus::Discarded => "Discarded".into(),
    }
}

impl Render for EventsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (bridges, workstreams, behind, can_operate) = Store::global(cx)
            .map(|store| {
                let s = store.read(cx);
                (
                    s.bridges().iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
                    s.workstream_heads().to_vec(),
                    s.snapshot(&Default::default()).health_line(),
                    s.can(Capability::Operate),
                )
            })
            .unwrap_or_default();
        let embedded = self.workstream_id.is_some();

        let theme = cx.theme();
        let states = States::current(cx);
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let card_bg = theme.background;
        let subtle_bg = theme.muted;
        let amber = states.needs_you.foreground.0;
        let label = |id: Option<&BridgeId>| {
            id.map_or_else(
                || "All bridges".to_owned(),
                |b| crate::identity::source_display_name(b.as_str()).to_string(),
            )
        };
        let mut bridge_row = div().relative().w(px(142.)).child(
            ui::select_box(
                Some(label(self.bridge_filter.as_ref()).into()),
                "",
                Default::default(),
                cx,
            )
            .id("events-bridge")
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.bridge_menu = !this.bridge_menu;
                cx.notify();
            })),
        );
        if self.bridge_menu {
            let mut menu = v_flex()
                .id("events-bridges")
                .absolute()
                .top(px(38.))
                .right_0()
                .w(px(172.))
                .max_h(px(300.))
                .overflow_y_scroll()
                .occlude()
                .rounded(px(10.))
                .p(px(4.))
                .border_1()
                .border_color(border)
                .bg(theme.popover)
                .shadow_lg()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.bridge_menu = false;
                    cx.notify();
                }));
            for id in std::iter::once(None).chain(bridges.into_iter().map(Some)) {
                let selected = self.bridge_filter == id;
                menu = menu.child(
                    h_flex()
                        .id(SharedString::from(format!("events-bridge-{id:?}")))
                        .w_full()
                        .gap(px(8.))
                        .px(px(8.))
                        .h(px(32.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .when_some(id.as_ref(), |d, b| {
                            d.child(ui::source_badge(b.as_str(), 18., cx))
                        })
                        .child(text(13., 400, fg, label(id.as_ref())).truncate().flex_1())
                        .when(selected, |d| d.child(icon("check", 14, fg)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_bridge_filter(id.clone(), cx)
                        })),
                );
            }
            bridge_row = bridge_row.child(gpui::deferred(menu).with_priority(1));
        }
        let mut filters = h_flex().flex_none().p(px(3.)).rounded(px(8.)).bg(subtle_bg);
        for choice in StatusChoice::ALL {
            let selected = self.status_filter == choice;
            filters = filters.child(
                div()
                    .id(SharedString::from(format!("events-status-{choice:?}")))
                    .rounded(px(6.))
                    .px(px(11.))
                    .py(px(5.))
                    .cursor_pointer()
                    .when(selected, |s| s.bg(card_bg).shadow_sm())
                    .hover(|s| s.bg(card_bg))
                    .child(text(
                        13.,
                        if selected { 500 } else { 400 },
                        if selected { fg } else { muted },
                        choice.label(),
                    ))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_status_filter(choice, cx)),
                    ),
            );
        }

        let now = crate::clock::Clock::current(cx);
        let zone = jiff::tz::TimeZone::system();
        let mut list = v_flex()
            .debug_selector(|| "events-table".into())
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(border)
            .bg(card_bg)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px(px(14.))
                    .py(px(8.))
                    .gap(px(14.))
                    .child(text(12., 500, muted, "Time").w(px(78.)))
                    .child(text(12., 500, muted, "Event").flex_1())
                    .child(text(12., 500, muted, "Status").w(gpui::relative(0.28)))
                    .child(div().w(px(64.))),
            );
        if self.rows.is_empty() {
            let empty = if self.loading {
                "Loading events…"
            } else if embedded && self.bridge_filter.is_none() && self.query.is_empty() {
                "No events linked to this workstream yet."
            } else {
                "No events match these filters."
            };
            list = list.child(
                text(13., 400, muted, empty)
                    .p(px(20.))
                    .border_t_1()
                    .border_color(border),
            );
        }
        for (index, row) in self.rows.iter().enumerate() {
            let row_key = format!("{}-{}", row.event.bridge, row.event.event.id);
            let event = &row.event.event;
            let ts = crate::clock::when(event.occurred_at.into(), now, &zone);
            let is_relinking = self
                .relinking
                .as_ref()
                .is_some_and(|r| r.bridge == row.event.bridge && r.event_id == event.id);
            let status_color = match row.status {
                EventCatStatus::Proposed { .. } => amber,
                EventCatStatus::Discarded => states.foreground_subtle.0,
                _ => muted,
            };
            let row_for_relink = row.clone();
            let mut item = v_flex()
                .w_full()
                .gap(px(8.))
                .px(px(14.))
                .py(px(10.))
                .border_t_1()
                .border_color(if index == 0 {
                    border
                } else {
                    states.border_subtle.0
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(14.))
                        .items_start()
                        .child(
                            text(12., 400, muted, ts)
                                .w(px(78.))
                                .line_height(px(22.))
                                .tabular(),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_start()
                                .gap(px(10.))
                                .child(ui::source_badge(row.event.bridge.as_str(), 22., cx))
                                .child(display::render_event_body(&row.event, &row_key, cx)),
                        )
                        .child(
                            v_flex()
                                .w(gpui::relative(0.28))
                                .min_w_0()
                                .child(
                                    text(
                                        13.,
                                        400,
                                        status_color,
                                        visible(&status_pill_label(&row.status)),
                                    )
                                    .line_height(px(22.)),
                                )
                                .when_some(row.why.as_ref(), |d, why| {
                                    d.child(text(12., 400, muted, visible(why)))
                                }),
                        )
                        .child(
                            div().w(px(64.)).child(
                                button(
                                    SharedString::from(format!("events-relink-{row_key}")),
                                    "Relink…",
                                    ButtonKind::Plain,
                                    ButtonHeight::Small,
                                    if can_operate {
                                        ButtonState::Ready
                                    } else {
                                        ButtonState::Disabled
                                    },
                                    cx,
                                )
                                .debug_selector({
                                    let id = format!("events-relink-{row_key}");
                                    move || id.clone()
                                })
                                .when(can_operate, |b| {
                                    b.on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_relink(&row_for_relink, cx)
                                    }))
                                }),
                            ),
                        ),
                );
            if is_relinking && let Some(relink) = &self.relinking {
                let options = relink_workstream_options(&workstreams, &row.status);
                let mut picker = v_flex()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(border)
                    .bg(subtle_bg)
                    .child(text(12., 500, muted, "Link event to workstreams:"));
                if options.is_empty() {
                    picker = picker.child(text(12., 400, muted, "No active workstreams."));
                } else {
                    for ws in &options {
                        let checked = relink.selected.contains(&ws.id);
                        let wsid = ws.id.clone();
                        let toggle_id = format!("events-relink-ws-{row_key}-{}", ws.id);
                        picker = picker.child(
                            h_flex()
                                .id(SharedString::from(toggle_id.clone()))
                                .debug_selector(move || toggle_id.clone())
                                .gap(px(8.))
                                .items_center()
                                .px(px(6.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.list_hover))
                                .child(icon(
                                    if checked { "square" } else { "circle" },
                                    14,
                                    if checked { fg } else { muted },
                                ))
                                .child(text(
                                    13.,
                                    if checked { 500 } else { 400 },
                                    fg,
                                    visible(&ws.title),
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_relink_ws(wsid.clone(), cx);
                                })),
                        );
                    }
                }
                if let Some(err) = &relink.error {
                    picker = picker.child(text(12., 400, states.failed.foreground.0, err.clone()));
                }
                let save_id = format!("events-relink-save-{row_key}");
                let save_state = if relink.busy {
                    ButtonState::Busy
                } else if can_operate {
                    ButtonState::Ready
                } else {
                    ButtonState::Disabled
                };
                picker = picker.child(
                    h_flex()
                        .gap(px(8.))
                        .pt(px(4.))
                        .child(
                            button(
                                SharedString::from(save_id.clone()),
                                "Save links",
                                ButtonKind::Primary,
                                ButtonHeight::Small,
                                save_state,
                                cx,
                            )
                            .debug_selector(move || save_id.clone())
                            .when(save_state == ButtonState::Ready, |b| {
                                b.on_click(cx.listener(|this, _, _, cx| this.save_relink(cx)))
                            }),
                        )
                        .child(
                            button(
                                SharedString::from(format!("events-relink-cancel-{row_key}")),
                                "Cancel",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.relinking = None;
                                cx.notify();
                            })),
                        ),
                );
                item = item.child(picker);
            }

            list = list.child(item);
        }

        if self.next.is_some() {
            list = list.child(
                button(
                    "events-load-more",
                    "Load more",
                    ButtonKind::Secondary,
                    ButtonHeight::Small,
                    if self.loading {
                        ButtonState::Busy
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
            );
        }

        let refresh_btn = button(
            "events-refresh",
            "Refresh",
            ButtonKind::Secondary,
            ButtonHeight::Regular,
            if self.loading {
                ButtonState::Busy
            } else {
                ButtonState::Ready
            },
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| this.reload(cx)));

        let content = if embedded {
            v_flex()
                .w_full()
                .gap(px(16.))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(px(10.))
                        .when_some(self.search_input.clone(), |d, input| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w(px(160.))
                                    .max_w(px(320.))
                                    .child(Input::new(&input).typed()),
                            )
                        })
                        .child(div().flex_1())
                        .child(text(13., 400, muted, "Bridge"))
                        .child(bridge_row)
                        .child(refresh_btn),
                )
                .when_some(self.error.clone(), |v, err| {
                    v.child(ui::field_problem(err, cx))
                })
                .child(list)
        } else {
            v_flex()
                .w_full()
                .gap(px(16.))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .child(text(22., 600, fg, "Events"))
                        .child(refresh_btn),
                )
                .when_some(behind, |v, line| {
                    v.child(
                        h_flex()
                            .w_full()
                            .px(px(14.))
                            .py(px(10.))
                            .gap(px(10.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(states.needs_you.border.0)
                            .bg(states.needs_you.background.0)
                            .child(text(13., 500, amber, line).flex_1())
                            .child(
                                button(
                                    "events-open-bridges",
                                    "Check bridges",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Regular,
                                    ButtonState::Ready,
                                    cx,
                                )
                                .on_click(|_, w, cx| {
                                    w.dispatch_action(Box::new(crate::keys::OpenBridges), cx)
                                }),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(px(10.))
                        .child(filters)
                        .child(div().flex_1())
                        .when_some(self.search_input.clone(), |d, input| {
                            d.child(div().w(px(166.)).child(Input::new(&input).typed()))
                        })
                        .child(text(13., 400, muted, "Bridge"))
                        .child(bridge_row),
                )
                .when_some(self.error.clone(), |v, err| {
                    v.child(ui::field_problem(err, cx))
                })
                .child(list)
        };

        div()
            .id("events-scroll")
            .size_full()
            .overflow_y_scroll()
            .when(embedded, |d| d.p(px(24.)))
            .when(!embedded, |d| d.py(px(24.)).px(px(28.)))
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::local_api::workstreams::WorkstreamTitle;

    #[test]
    fn status_pill_formats_all_variants() {
        assert_eq!(status_pill_label(&EventCatStatus::Pending), "Pending");
        assert_eq!(status_pill_label(&EventCatStatus::Discarded), "Discarded");
        assert_eq!(
            status_pill_label(&EventCatStatus::Proposed {
                proposal_id: "wsp_01JFAX3K6Q0W8M9V2B7N4C5D1E".parse().unwrap(),
                title: "Auth outage".into(),
            }),
            "Proposed · Auth outage"
        );
        assert_eq!(
            status_pill_label(&EventCatStatus::Linked {
                workstreams: vec![WorkstreamTitle {
                    id: "ws_01JFAX3K6Q0W8M9V2B7N4C5D1E".parse().unwrap(),
                    title: "PAY-42".into(),
                }],
            }),
            "Linked · PAY-42"
        );
    }

    #[test]
    fn status_choice_maps_to_proto_filter() {
        assert_eq!(StatusChoice::All.as_filter(), None);
        assert_eq!(
            StatusChoice::Pending.as_filter(),
            Some(EventStatusFilter::Pending)
        );
        assert_eq!(
            StatusChoice::Linked.as_filter(),
            Some(EventStatusFilter::Linked)
        );
        assert_eq!(
            StatusChoice::Proposed.as_filter(),
            Some(EventStatusFilter::Proposed)
        );
        assert_eq!(
            StatusChoice::Discarded.as_filter(),
            Some(EventStatusFilter::Discarded)
        );
    }

    #[test]
    fn is_linked_to_and_relink_options_preserve_non_active_linked_workstreams() {
        let ws_active: WorkstreamId = "ws_01JFAX3K6Q0W8M9V2B7N4C5D1E".parse().unwrap();
        let ws_done: WorkstreamId = "ws_01JFAX3K6Q0W8M9V2B7N4C5D1F".parse().unwrap();
        let status = EventCatStatus::Linked {
            workstreams: vec![
                WorkstreamTitle {
                    id: ws_active.clone(),
                    title: "PAY-42".into(),
                },
                WorkstreamTitle {
                    id: ws_done.clone(),
                    title: "PAY-38 (Done)".into(),
                },
            ],
        };
        assert!(is_linked_to(&status, &ws_active));
        assert!(is_linked_to(&status, &ws_done));
        assert!(!is_linked_to(&EventCatStatus::Discarded, &ws_active));

        let head: WorkstreamHead = serde_json::from_value(serde_json::json!({
            "id": ws_active,
            "title": "PAY-42",
            "state": "doing",
            "updated_at": "2026-12-15T10:00:00Z"
        }))
        .unwrap();
        let opts = relink_workstream_options(&[head], &status);
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].id, ws_active);
        assert_eq!(opts[1].id, ws_done);
    }

    #[gpui::test]
    fn events_view_renders_and_opens_gitlab_mr_commits_and_slack_channel_thread_links(
        cx: &mut gpui::TestAppContext,
    ) {
        use armageddon_proto::local_api::wire::Response;
        use gpui::{AppContext as _, size};
        use serde_json::json;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        cx.executor().allow_parking();

        let dir = tempfile::tempdir().unwrap();
        let fake = crate::api::fake::FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();

        let rows = json!([
            {
                "event": {
                    "bridge": "gitlab",
                    "event": {
                        "id": "gitlab:version:pay/api!118:12",
                        "kind": "change.updated",
                        "occurred_at": "2026-12-15T09:53:00Z",
                        "scope": "reviews",
                        "subject": "gitlab:mr:pay/api!118",
                        "subject_title": "!118 Retry budget for the payment client",
                        "title": "New commits",
                        "actor": {"id": "12", "name": "sam", "display_name": "Sam Patel"},
                        "location": {
                            "ref": "gitlab:project:pay/api",
                            "label": "pay/api",
                            "url": "https://gitlab.example.com/pay/api"
                        },
                        "url": "https://gitlab.example.com/pay/api/-/merge_requests/118/diffs?diff_id=12",
                        "fields": {
                            "head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                            "commits": [
                                "1111aaaa",
                                "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"
                            ]
                        }
                    },
                    "observed_at": "2026-12-15T09:53:05Z",
                    "received_at": "2026-12-15T09:53:05Z",
                    "revised_at": "2026-12-15T09:53:05Z",
                    "revision": 1
                },
                "status": {"status": "pending"}
            },
            {
                "event": {
                    "bridge": "slack",
                    "event": {
                        "id": "slack:msg:C0123:1734259200.000100",
                        "kind": "message.mention",
                        "occurred_at": "2026-12-15T09:21:00Z",
                        "scope": "mentions",
                        "subject": "slack:msg:C0123:1734259000.000050",
                        "subject_title": "#team-payments: release planning",
                        "text": "@zzz can you look at PAY-42?",
                        "actor": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"},
                        "location": {
                            "ref": "slack:channel:C0123",
                            "label": "#team-payments",
                            "url": "https://acme.slack.com/archives/C0123"
                        },
                        "url": "https://acme.slack.com/archives/C0123/p1734259200000100?thread_ts=1734259000.000050&cid=C0123"
                    },
                    "observed_at": "2026-12-15T09:21:40Z",
                    "received_at": "2026-12-15T09:21:42Z",
                    "revised_at": "2026-12-15T09:21:42Z",
                    "revision": 1
                },
                "status": {"status": "pending"}
            },
            {
                "event": {
                    "bridge": "slack",
                    "event": {
                        "id": "slack:msg:C0123:1734199920.000300",
                        "kind": "message.channel",
                        "occurred_at": "2026-12-14T16:12:00Z",
                        "scope": "channel:C0123",
                        "subject": "slack:msg:C0123:1734199920.000300",
                        "text": "Top level note",
                        "actor": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"},
                        "location": {
                            "ref": "slack:channel:C0123",
                            "label": "#team-payments",
                            "url": "https://acme.slack.com/archives/C0123"
                        },
                        "url": "https://acme.slack.com/archives/C0123/p1734199920000300"
                    },
                    "observed_at": "2026-12-14T16:12:01Z",
                    "received_at": "2026-12-14T16:12:01Z",
                    "revised_at": "2026-12-14T16:12:01Z",
                    "revision": 1
                },
                "status": {"status": "pending"}
            }
        ]);
        fake.handle("events.list", move |r| {
            Some((Response::ok(r.id, &json!({"items": rows})).ok()?, vec![]))
        });

        let config = crate::api::store::Config {
            socket: Ok(fake.path().to_owned()),
            cache: None,
            backoff: vec![Duration::from_secs(1)],
            start_patience: Duration::from_secs(10),
            starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
            binary: None,
        };
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(crate::clock::Clock::Fixed(
                "2026-12-15T11:24:00Z".parse().unwrap(),
            ));
            let store = cx.new(|cx| crate::api::store::Store::live(config, cx));
            cx.set_global(crate::api::store::StoreHandle(store));
        });
        let (view, cx) = cx.add_window_view(EventsView::new);
        cx.simulate_resize(size(px(1280.), px(720.)));
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            cx.run_until_parked();
            if cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().connected()) {
                break;
            }
            assert!(Instant::now() < deadline, "store did not connect");
            std::thread::sleep(Duration::from_millis(20));
        }
        view.update(cx, |v, cx| v.reload(cx));
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            cx.run_until_parked();
            if view.read_with(cx, |v, _| v.rows().len() == 3) {
                break;
            }
            assert!(Instant::now() < deadline, "events did not load");
            std::thread::sleep(Duration::from_millis(20));
        }

        let gl_mr_bounds = cx
            .debug_bounds("event-gitlab-link-gitlab-gitlab:version:pay/api!118:12")
            .expect("GitLab MR link rendered");
        let commit1_bounds = cx
            .debug_bounds("event-commit-gitlab-gitlab:version:pay/api!118:12-1111aaaa")
            .expect("first commit SHA link rendered");
        let commit2_bounds = cx
            .debug_bounds("event-commit-gitlab-gitlab:version:pay/api!118:12-a41c9e2f")
            .expect("second commit SHA link rendered");
        let sl_ch_bounds = cx
            .debug_bounds("event-slack-channel-slack-slack:msg:C0123:1734259200.000100")
            .expect("Slack channel link rendered");
        let sl_th_bounds = cx
            .debug_bounds("event-slack-thread-slack-slack:msg:C0123:1734259200.000100")
            .expect("Slack thread link rendered");
        assert!(
            cx.debug_bounds("event-slack-channel-slack-slack:msg:C0123:1734199920.000300")
                .is_some(),
            "top-level Slack channel link rendered"
        );
        assert!(
            cx.debug_bounds("event-slack-thread-slack-slack:msg:C0123:1734199920.000300")
                .is_none(),
            "top-level Slack message must not render a thread link"
        );

        cx.simulate_click(gl_mr_bounds.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://gitlab.example.com/pay/api/-/merge_requests/118")
        );

        cx.simulate_click(commit1_bounds.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://gitlab.example.com/pay/api/-/commit/1111aaaa")
        );

        cx.simulate_click(commit2_bounds.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some(
                "https://gitlab.example.com/pay/api/-/commit/a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"
            )
        );

        cx.simulate_click(sl_ch_bounds.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://acme.slack.com/archives/C0123")
        );

        cx.simulate_click(sl_th_bounds.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some(
                "https://acme.slack.com/archives/C0123/p1734259200000100?thread_ts=1734259000.000050&cid=C0123"
            )
        );
    }
}
