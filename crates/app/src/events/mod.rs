//! Events view: filterable chronological list of stored bridge events with categorization status
//! and manual relinking across workstreams.

use std::collections::BTreeSet;

use armageddon_proto::local_api::events::{
    EventCatStatus, EventRow, EventStatusFilter, ListEvents, RelinkEvent,
};
use armageddon_proto::local_api::{Cursor, WorkstreamId};
use armageddon_proto::{BridgeId, EventId};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::api::{store::Store, words::call_error};
use crate::theme::States;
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
        Self::Pending,
        Self::Linked,
        Self::Proposed,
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
    bridge_filter: Option<BridgeId>,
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
            bridge_filter: None,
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

    pub(crate) fn list_params(&self, before: Option<Cursor>) -> ListEvents {
        ListEvents {
            bridge: self.bridge_filter.clone(),
            workstream_id: None,
            status: self.status_filter.as_filter(),
            query: (!self.query.is_empty()).then(|| self.query.clone()),
            before,
            limit: Some(50),
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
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
                    if let Some(existing) = this.rows.iter_mut().find(|r| {
                        r.event.bridge == updated.event.bridge
                            && r.event.event.id == updated.event.event.id
                    }) {
                        *existing = updated;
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

pub(crate) fn status_pill_label(status: &EventCatStatus) -> String {
    match status {
        EventCatStatus::Pending => "Pending".into(),
        EventCatStatus::Linked { workstreams } => {
            if workstreams.is_empty() {
                "Linked".into()
            } else if workstreams.len() == 1 {
                format!("Linked to {}", workstreams[0].title)
            } else {
                format!(
                    "Linked to {} (+{})",
                    workstreams[0].title,
                    workstreams.len() - 1
                )
            }
        }
        EventCatStatus::Proposed { title, .. } => format!("In proposal: {title}"),
        EventCatStatus::Discarded => "Discarded".into(),
    }
}

impl Render for EventsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (bridges, workstreams) = Store::global(cx)
            .map(|store| {
                let s = store.read(cx);
                (
                    s.bridges().iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
                    s.workstream_heads().to_vec(),
                )
            })
            .unwrap_or_default();

        let theme = cx.theme();
        let states = States::current(cx);
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let card_bg = theme.background;
        let subtle_bg = theme.muted;
        let amber = states.needs_you.foreground.0;
        let amber_bg = states.needs_you.background.0;

        // Bridge filter chips
        let mut bridge_row = h_flex().gap(px(4.)).items_center().flex_wrap();
        bridge_row = bridge_row.child(
            div()
                .id("events-bridge-all")
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight(if self.bridge_filter.is_none() {
                    500.
                } else {
                    400.
                }))
                .border_1()
                .border_color(if self.bridge_filter.is_none() {
                    fg
                } else {
                    border
                })
                .text_color(if self.bridge_filter.is_none() {
                    fg
                } else {
                    muted
                })
                .child("All bridges")
                .on_click(cx.listener(|this, _, _, cx| this.set_bridge_filter(None, cx))),
        );
        for b in &bridges {
            let selected = self.bridge_filter.as_ref() == Some(b);
            let b_clone = b.clone();
            bridge_row = bridge_row.child(
                div()
                    .id(SharedString::from(format!("events-bridge-{b}")))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight(if selected { 500. } else { 400. }))
                    .border_1()
                    .border_color(if selected { fg } else { border })
                    .text_color(if selected { fg } else { muted })
                    .child(b.as_str().to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_bridge_filter(Some(b_clone.clone()), cx);
                    })),
            );
        }

        // Status filter chips
        let mut status_row = h_flex().gap(px(4.)).items_center();
        for choice in StatusChoice::ALL {
            let selected = self.status_filter == choice;
            status_row = status_row.child(
                div()
                    .id(SharedString::from(format!("events-status-{choice:?}")))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight(if selected { 500. } else { 400. }))
                    .bg(if selected {
                        theme.secondary
                    } else {
                        gpui::transparent_black()
                    })
                    .border_1()
                    .border_color(if selected { fg } else { border })
                    .text_color(if selected { fg } else { muted })
                    .child(choice.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_status_filter(choice, cx);
                    })),
            );
        }

        // Rows
        let mut list = v_flex().w_full().gap(px(8.));
        if self.rows.is_empty() && !self.loading {
            list = list.child(
                div()
                    .w_full()
                    .p(px(20.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(text(13., 400, muted, "No events match these filters.")),
            );
        }
        for row in &self.rows {
            let row_key = format!("{}-{}", row.event.bridge, row.event.event.id);
            let actor = row
                .event
                .event
                .actor
                .as_ref()
                .map(|a| a.display_name.as_deref().unwrap_or(&a.name).to_string())
                .unwrap_or_else(|| "Unknown".into());
            let snippet = row
                .event
                .event
                .title
                .as_deref()
                .or_else(|| row.event.event.text.as_ref().map(|t| t.as_str()))
                .unwrap_or(row.event.event.kind.as_str())
                .to_string();
            let ts = row.event.event.occurred_at.to_string();
            let pill = status_pill_label(&row.status);
            let is_proposed = matches!(row.status, EventCatStatus::Proposed { .. });
            let is_relinking = self
                .relinking
                .as_ref()
                .is_some_and(|r| r.bridge == row.event.bridge && r.event_id == row.event.event.id);
            let row_for_relink = row.clone();

            let mut item = v_flex()
                .w_full()
                .p(px(12.))
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(subtle_bg)
                                .text_size(px(11.))
                                .font_weight(gpui::FontWeight(500.))
                                .text_color(fg)
                                .child(row.event.bridge.as_str().to_string()),
                        )
                        .child(text(12., 500, fg, actor))
                        .child(text(12., 400, muted, ts))
                        .child(div().flex_1())
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(1.))
                                .rounded(px(999.))
                                .bg(if is_proposed { amber_bg } else { subtle_bg })
                                .text_size(px(11.))
                                .font_weight(gpui::FontWeight(500.))
                                .text_color(if is_proposed { amber } else { muted })
                                .child(pill),
                        )
                        .child(
                            button(
                                SharedString::from(format!("events-relink-{row_key}")),
                                "Relink…",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.start_relink(&row_for_relink, cx);
                                },
                            )),
                        ),
                )
                .child(div().text_size(px(13.)).text_color(fg).child(snippet));

            if let Some(why) = &row.why {
                item = item.child(text(12., 400, muted, why.clone()));
            }

            if is_relinking && let Some(relink) = &self.relinking {
                let mut picker = v_flex()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(border)
                    .bg(subtle_bg)
                    .child(text(12., 500, muted, "Link event to workstreams:"));
                if workstreams.is_empty() {
                    picker = picker.child(text(12., 400, muted, "No active workstreams."));
                } else {
                    for ws in &workstreams {
                        let checked = relink.selected.contains(&ws.id);
                        let wsid = ws.id.clone();
                        picker = picker.child(
                            h_flex()
                                .id(SharedString::from(format!(
                                    "events-relink-ws-{row_key}-{}",
                                    ws.id
                                )))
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
                                    ws.title.clone(),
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
                picker = picker.child(
                    h_flex()
                        .gap(px(8.))
                        .pt(px(4.))
                        .child(
                            button(
                                SharedString::from(format!("events-relink-save-{row_key}")),
                                "Save links",
                                ButtonKind::Primary,
                                ButtonHeight::Small,
                                if relink.busy {
                                    ButtonState::Busy
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.save_relink(cx))),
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

        div()
            .id("events-scroll")
            .size_full()
            .overflow_y_scroll()
            .pt(px(crate::shell::BAR_HEIGHT + 16.))
            .pb(px(32.))
            .px(px(28.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(840.))
                    .gap(px(16.))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                v_flex()
                                    .gap(px(4.))
                                    .child(text(22., 600, fg, "Events"))
                                    .child(text(
                                        13.,
                                        400,
                                        muted,
                                        "Every stored bridge event and its categorization status.",
                                    )),
                            )
                            .child(
                                button(
                                    "events-refresh",
                                    "Refresh",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Small,
                                    if self.loading {
                                        ButtonState::Busy
                                    } else {
                                        ButtonState::Ready
                                    },
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(8.))
                            .when_some(self.search_input.clone(), |el, input| {
                                el.child(Input::new(&input).typed())
                            })
                            .child(bridge_row)
                            .child(status_row),
                    )
                    .when_some(self.error.clone(), |el, err| {
                        el.child(text(12., 400, states.failed.foreground.0, err))
                    })
                    .child(list),
            )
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
            "In proposal: Auth outage"
        );
        assert_eq!(
            status_pill_label(&EventCatStatus::Linked {
                workstreams: vec![WorkstreamTitle {
                    id: "ws_01JFAX3K6Q0W8M9V2B7N4C5D1E".parse().unwrap(),
                    title: "PAY-42".into(),
                }],
            }),
            "Linked to PAY-42"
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
}
