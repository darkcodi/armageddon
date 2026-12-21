//! Home view: pending Categorizer workstream proposals and an overview of workstreams needing
//! attention and due promises.

use std::collections::{HashMap, HashSet};

use armageddon_proto::local_api::workstreams::{
    ApproveWorkstreamProposal, DiscardWorkstreamProposal, MergeWorkstreamProposal, Priority,
    WorkstreamHead, WorkstreamProposal,
};
use armageddon_proto::local_api::{WorkstreamId, WorkstreamProposalId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use crate::api::{store::Store, words::call_error};
use crate::model::priority_rank;
use crate::theme::States;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};

/// Navigation event emitted when Home wants the shell to open a workstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeEvent {
    OpenWorkstream(WorkstreamId),
}

impl EventEmitter<HomeEvent> for HomeView {}

#[derive(Default)]
struct ProposalDraft {
    title: String,
    title_input: Option<Entity<InputState>>,
    priority: Priority,
    folders: Vec<String>,
    new_folder_input: Option<Entity<InputState>>,
    expanded: bool,
    merging: bool,
    busy: bool,
    error: Option<String>,
}

pub(crate) struct HomeView {
    drafts: HashMap<WorkstreamProposalId, ProposalDraft>,
    initialized: HashSet<WorkstreamProposalId>,
    error: Option<String>,
}

impl HomeView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        Self {
            drafts: HashMap::new(),
            initialized: HashSet::new(),
            error: None,
        }
    }

    fn sync_drafts(
        &mut self,
        proposals: &[WorkstreamProposal],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active: HashSet<WorkstreamProposalId> =
            proposals.iter().map(|p| p.id.clone()).collect();
        self.drafts.retain(|id, _| active.contains(id));
        self.initialized.retain(|id| active.contains(id));

        for p in proposals {
            if self.initialized.contains(&p.id) {
                continue;
            }
            self.initialized.insert(p.id.clone());
            let title_initial = p.title.clone();
            let title_input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("Workstream title");
                state.set_value(title_initial, window, cx);
                state
            });
            let new_folder_input =
                cx.new(|cx| InputState::new(window, cx).placeholder("/abs/path/to/repo"));
            self.drafts.insert(
                p.id.clone(),
                ProposalDraft {
                    title: p.title.clone(),
                    title_input: Some(title_input),
                    priority: p.priority,
                    folders: p.folders.clone(),
                    new_folder_input: Some(new_folder_input),
                    expanded: false,
                    merging: false,
                    busy: false,
                    error: None,
                },
            );
        }
    }

    fn set_priority(
        &mut self,
        id: &WorkstreamProposalId,
        priority: Priority,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.priority = priority;
            cx.notify();
        }
    }

    fn add_folder(
        &mut self,
        id: &WorkstreamProposalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        let Some(input) = draft.new_folder_input.clone() else {
            return;
        };
        let path = input.read(cx).value().trim().to_string();
        if path.is_empty() {
            return;
        }
        if !path.starts_with('/') {
            draft.error = Some("Folder path must be absolute (start with /).".into());
            cx.notify();
            return;
        }
        if !draft.folders.iter().any(|f| f == &path) {
            draft.folders.push(path);
        }
        draft.error = None;
        input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn remove_folder(&mut self, id: &WorkstreamProposalId, idx: usize, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id)
            && idx < draft.folders.len()
        {
            draft.folders.remove(idx);
            cx.notify();
        }
    }

    fn toggle_events(&mut self, id: &WorkstreamProposalId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.expanded = !draft.expanded;
            cx.notify();
        }
    }

    fn toggle_merge(&mut self, id: &WorkstreamProposalId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.merging = !draft.merging;
            draft.error = None;
            cx.notify();
        }
    }

    fn approve(&mut self, proposal: &WorkstreamProposal, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let id = proposal.id.clone();
        let (title, priority, folders) = match self.drafts.get_mut(&id) {
            Some(draft) => {
                if draft.busy {
                    return;
                }
                let edited_title = draft
                    .title_input
                    .as_ref()
                    .map(|i| i.read(cx).value().trim().to_string())
                    .unwrap_or_else(|| draft.title.clone());
                if edited_title.is_empty() {
                    draft.error = Some("Title cannot be empty.".into());
                    cx.notify();
                    return;
                }
                draft.busy = true;
                draft.error = None;
                (edited_title, draft.priority, draft.folders.clone())
            }
            None => return,
        };
        cx.notify();

        let params = ApproveWorkstreamProposal {
            id: id.clone(),
            title: Some(title),
            goal: None,
            priority: Some(priority),
            folders: Some(folders),
        };
        let fut = store.update(cx, |s, _| s.approve_workstream_proposal(&params));
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(head) => {
                    this.drafts.remove(&id);
                    this.initialized.remove(&id);
                    cx.emit(HomeEvent::OpenWorkstream(head.id));
                    cx.notify();
                }
                Err(e) => {
                    if let Some(d) = this.drafts.get_mut(&id) {
                        d.busy = false;
                        d.error = Some(call_error(&e).to_string());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn merge(
        &mut self,
        id: WorkstreamProposalId,
        workstream_id: WorkstreamId,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if let Some(draft) = self.drafts.get_mut(&id) {
            if draft.busy {
                return;
            }
            draft.busy = true;
            draft.error = None;
            cx.notify();
        }
        let params = MergeWorkstreamProposal {
            id: id.clone(),
            workstream_id: workstream_id.clone(),
        };
        let fut = store.update(cx, |s, _| s.merge_workstream_proposal(&params));
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(_) => {
                    this.drafts.remove(&id);
                    this.initialized.remove(&id);
                    cx.emit(HomeEvent::OpenWorkstream(workstream_id));
                    cx.notify();
                }
                Err(e) => {
                    if let Some(d) = this.drafts.get_mut(&id) {
                        d.busy = false;
                        d.error = Some(call_error(&e).to_string());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn discard(&mut self, id: WorkstreamProposalId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if let Some(draft) = self.drafts.get_mut(&id) {
            if draft.busy {
                return;
            }
            draft.busy = true;
            draft.error = None;
            cx.notify();
        }
        let params = DiscardWorkstreamProposal { id: id.clone() };
        let fut = store.update(cx, |s, _| s.discard_workstream_proposal(&params));
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(_) => {
                    this.drafts.remove(&id);
                    this.initialized.remove(&id);
                    cx.notify();
                }
                Err(e) => {
                    if let Some(d) = this.drafts.get_mut(&id) {
                        d.busy = false;
                        d.error = Some(call_error(&e).to_string());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(crate) fn priority_label(priority: Priority) -> &'static str {
    match priority {
        Priority::Urgent => "Urgent",
        Priority::High => "High",
        Priority::Normal => "Normal",
        Priority::Low => "Low",
    }
}

pub(crate) fn sort_attention_workstreams(heads: &[WorkstreamHead]) -> Vec<WorkstreamHead> {
    let mut rows: Vec<WorkstreamHead> = heads
        .iter()
        .filter(|h| h.needs_you > 0 || h.promises_due > 0)
        .cloned()
        .collect();
    rows.sort_by(|a, b| {
        b.needs_you
            .cmp(&a.needs_you)
            .then(b.promises_due.cmp(&a.promises_due))
            .then(priority_rank(a.priority).cmp(&priority_rank(b.priority)))
            .then(b.updated_at.cmp(&a.updated_at))
    });
    rows
}

impl Render for HomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (proposals, workstreams, has_snapshot) = Store::global(cx)
            .map(|store| {
                let s = store.read(cx);
                (
                    s.home_proposals().to_vec(),
                    s.workstream_heads().to_vec(),
                    s.has_home_snapshot(),
                )
            })
            .unwrap_or_default();

        self.sync_drafts(&proposals, window, cx);

        let theme = cx.theme();
        let states = States::current(cx);
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let card_bg = theme.background;
        let subtle_bg = theme.muted;
        let amber = states.needs_you.foreground.0;
        let amber_bg = states.needs_you.background.0;

        let attention = sort_attention_workstreams(&workstreams);

        let proposals_section = if proposals.is_empty() {
            div()
                .w_full()
                .p(px(20.))
                .rounded(px(10.))
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .child(
                    v_flex()
                        .gap(px(4.))
                        .child(text(
                            13.,
                            500,
                            fg,
                            if has_snapshot {
                                "No proposed workstreams"
                            } else {
                                "Connecting to daemon…"
                            },
                        ))
                        .child(text(
                            12.,
                            400,
                            muted,
                            if has_snapshot {
                                "When the Categorizer groups new incoming events into a workstream, it will appear here for review."
                            } else {
                                "Pending workstream proposals appear here once connected."
                            },
                        )),
                )
                .into_any_element()
        } else {
            let mut list = v_flex().w_full().gap(px(12.));
            for p in &proposals {
                let Some(draft) = self.drafts.get(&p.id) else {
                    continue;
                };
                let pid = p.id.clone();
                let pid_events = p.id.clone();
                let pid_merge = p.id.clone();
                let pid_discard = p.id.clone();
                let pid_add = p.id.clone();
                let proposal_for_approve = p.clone();
                let busy = draft.busy;
                let expanded = draft.expanded;
                let merging = draft.merging;
                let current_priority = draft.priority;
                let folders = draft.folders.clone();
                let error = draft.error.clone();
                let title_input = draft.title_input.clone();
                let new_folder_input = draft.new_folder_input.clone();

                let mut priority_row = h_flex().gap(px(4.)).items_center();
                for pr in [
                    Priority::Urgent,
                    Priority::High,
                    Priority::Normal,
                    Priority::Low,
                ] {
                    let selected = current_priority == pr;
                    let pid_p = pid.clone();
                    priority_row = priority_row.child(
                        div()
                            .id(SharedString::from(format!("home-pr-{}-{pr:?}", p.id)))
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
                            .child(priority_label(pr))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_priority(&pid_p, pr, cx);
                            })),
                    );
                }

                let mut folders_col = v_flex().gap(px(6.));
                if !folders.is_empty() {
                    let mut chips = h_flex().flex_wrap().gap(px(6.));
                    for (idx, folder) in folders.iter().enumerate() {
                        let pid_rm = pid.clone();
                        chips = chips.child(
                            h_flex()
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(6.))
                                .bg(subtle_bg)
                                .gap(px(6.))
                                .items_center()
                                .child(icon("folder", 12, muted))
                                .child(
                                    div()
                                        .mono()
                                        .text_size(px(12.))
                                        .text_color(fg)
                                        .child(folder.clone()),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "home-rm-folder-{}-{idx}",
                                            p.id
                                        )))
                                        .cursor_pointer()
                                        .child(icon("x", 12, muted))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_folder(&pid_rm, idx, cx);
                                        })),
                                ),
                        );
                    }
                    folders_col = folders_col.child(chips);
                }
                if let Some(input) = new_folder_input {
                    folders_col = folders_col.child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(div().flex_1().child(Input::new(&input).small().mono()))
                            .child(
                                button(
                                    SharedString::from(format!("home-add-folder-{}", p.id)),
                                    "Add folder",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Small,
                                    ButtonState::Ready,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.add_folder(&pid_add, window, cx);
                                    },
                                )),
                            ),
                    );
                }

                let events_toggle = h_flex()
                    .id(SharedString::from(format!("home-events-{}", p.id)))
                    .gap(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        14,
                        muted,
                    ))
                    .child(text(
                        12.,
                        500,
                        muted,
                        format!(
                            "{} grouped event{}",
                            p.event_count,
                            if p.event_count == 1 { "" } else { "s" }
                        ),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_events(&pid_events, cx);
                    }));

                let mut events_box = v_flex().gap(px(6.)).child(events_toggle);
                if expanded {
                    let mut rows = v_flex()
                        .gap(px(4.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(subtle_bg);
                    for ev in &p.events {
                        let summary = ev
                            .event
                            .title
                            .as_deref()
                            .or_else(|| ev.event.text.as_ref().map(|t| t.as_str()))
                            .unwrap_or(ev.event.kind.as_str());
                        rows = rows.child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(text(12., 500, muted, ev.bridge.as_str().to_string()))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(fg)
                                        .child(summary.to_string()),
                                ),
                        );
                    }
                    if p.events.is_empty() {
                        rows = rows.child(text(12., 400, muted, "No event previews included."));
                    }
                    events_box = events_box.child(rows);
                }

                let mut card = v_flex()
                    .w_full()
                    .p(px(16.))
                    .gap(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border)
                    .bg(card_bg);

                // Title & amber "Proposed" label (no thin colored left bar)
                card = card.child(
                    h_flex()
                        .gap(px(10.))
                        .items_center()
                        .child(if let Some(input) = title_input {
                            div()
                                .flex_1()
                                .child(Input::new(&input).typed())
                                .into_any_element()
                        } else {
                            text(15., 600, fg, p.title.clone()).into_any_element()
                        })
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(999.))
                                .bg(amber_bg)
                                .text_size(px(12.))
                                .font_weight(gpui::FontWeight(500.))
                                .text_color(amber)
                                .child("Proposed"),
                        ),
                );

                // Categorizer why line
                card = card.child(text(13., 400, muted, p.why.clone()));

                // Priority selector
                card = card.child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(text(12., 500, muted, "Priority"))
                        .child(priority_row),
                );

                // Folders
                card = card.child(
                    v_flex()
                        .gap(px(4.))
                        .child(text(12., 500, muted, "Suggested write folders"))
                        .child(folders_col),
                );

                // Events
                card = card.child(events_box);

                if let Some(err) = error {
                    card = card.child(text(12., 400, states.failed.foreground.0, err));
                }

                // Actions
                card = card.child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .pt(px(4.))
                        .child(
                            button(
                                SharedString::from(format!("home-approve-{}", p.id)),
                                "Approve",
                                ButtonKind::Primary,
                                ButtonHeight::Small,
                                if busy {
                                    ButtonState::Busy
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.approve(&proposal_for_approve, cx);
                                },
                            )),
                        )
                        .child(
                            button(
                                SharedString::from(format!("home-merge-{}", p.id)),
                                "Merge into…",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                if busy {
                                    ButtonState::Disabled
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_merge(&pid_merge, cx);
                                },
                            )),
                        )
                        .child(div().flex_1())
                        .child(
                            button(
                                SharedString::from(format!("home-discard-{}", p.id)),
                                "Discard",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                if busy {
                                    ButtonState::Disabled
                                } else {
                                    ButtonState::Ready
                                },
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.discard(pid_discard.clone(), cx);
                                },
                            )),
                        ),
                );

                if merging {
                    let mut picker = v_flex()
                        .gap(px(4.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .bg(subtle_bg)
                        .child(text(12., 500, muted, "Merge events into workstream:"));
                    if workstreams.is_empty() {
                        picker = picker.child(text(12., 400, muted, "No existing workstreams."));
                    } else {
                        for ws in &workstreams {
                            let pid_m = p.id.clone();
                            let wsid = ws.id.clone();
                            picker = picker.child(
                                h_flex()
                                    .id(SharedString::from(format!(
                                        "home-merge-target-{}-{}",
                                        p.id, ws.id
                                    )))
                                    .px(px(8.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_hover))
                                    .justify_between()
                                    .items_center()
                                    .child(text(13., 500, fg, ws.title.clone()))
                                    .child(text(12., 400, muted, priority_label(ws.priority)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.merge(pid_m.clone(), wsid.clone(), cx);
                                    })),
                            );
                        }
                    }
                    card = card.child(picker);
                }

                list = list.child(card);
            }
            list.into_any_element()
        };

        let mut overview = v_flex().w_full().gap(px(8.));
        if attention.is_empty() {
            overview = overview.child(text(
                12.,
                400,
                muted,
                "No workstreams currently waiting on you or with due promises.",
            ));
        } else {
            for ws in &attention {
                let wsid = ws.id.clone();
                let mut badges = h_flex().gap(px(8.)).items_center();
                if ws.needs_you > 0 {
                    badges = badges.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(999.))
                            .bg(amber_bg)
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight(500.))
                            .text_color(amber)
                            .child(format!("{} needs you", ws.needs_you)),
                    );
                }
                if ws.promises_due > 0 {
                    badges = badges.child(text(
                        12.,
                        400,
                        muted,
                        format!(
                            "{} promise{} due",
                            ws.promises_due,
                            if ws.promises_due == 1 { "" } else { "s" }
                        ),
                    ));
                }
                overview = overview.child(
                    h_flex()
                        .id(SharedString::from(format!("home-ws-{}", ws.id)))
                        .w_full()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(border)
                        .bg(card_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_hover))
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(text(13., 500, fg, ws.title.clone()))
                                .child(text(12., 400, muted, priority_label(ws.priority))),
                        )
                        .child(badges)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(HomeEvent::OpenWorkstream(wsid.clone()));
                        })),
                );
            }
        }

        div()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .pt(px(crate::shell::BAR_HEIGHT + 16.))
            .pb(px(32.))
            .px(px(28.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .gap(px(24.))
                    .child(
                        v_flex()
                            .gap(px(4.))
                            .child(text(22., 600, fg, "Home"))
                            .child(text(
                                13.,
                                400,
                                muted,
                                "Review proposed workstreams and see what needs your attention.",
                            )),
                    )
                    .when_some(self.error.clone(), |el, err| {
                        el.child(text(12., 400, states.failed.foreground.0, err))
                    })
                    .child(
                        v_flex()
                            .gap(px(10.))
                            .child(text(15., 600, fg, "Proposed workstreams"))
                            .child(proposals_section),
                    )
                    .child(
                        v_flex()
                            .gap(px(10.))
                            .child(text(15., 600, fg, "Needs attention & promises due"))
                            .child(overview),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::local_api::workstreams::WorkstreamState;

    fn ws(
        id: &str,
        title: &str,
        priority: Priority,
        needs_you: u32,
        promises_due: u32,
        ts: &str,
    ) -> WorkstreamHead {
        WorkstreamHead {
            id: id.parse().unwrap(),
            title: title.into(),
            state: WorkstreamState::Doing,
            needs_you,
            priority,
            updated_at: ts.parse().unwrap(),
            line: None,
            agent: None,
            lead_session: None,
            folders: Vec::new(),
            promises_due,
        }
    }

    #[test]
    fn attention_overview_filters_and_sorts_needs_you_then_promises_then_priority() {
        let heads = vec![
            ws(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
                "Quiet",
                Priority::Urgent,
                0,
                0,
                "2026-12-15T10:00:00Z",
            ),
            ws(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D02",
                "Promise low",
                Priority::Low,
                0,
                1,
                "2026-12-15T10:00:00Z",
            ),
            ws(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D03",
                "Promise urgent",
                Priority::Urgent,
                0,
                1,
                "2026-12-15T09:00:00Z",
            ),
            ws(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D04",
                "Needs 1",
                Priority::Normal,
                1,
                0,
                "2026-12-15T08:00:00Z",
            ),
            ws(
                "ws_01JFAX3K6Q0W8M9V2B7N4C5D05",
                "Needs 3",
                Priority::Low,
                3,
                0,
                "2026-12-15T08:00:00Z",
            ),
        ];
        let sorted = sort_attention_workstreams(&heads);
        let titles: Vec<&str> = sorted.iter().map(|w| w.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Needs 3", "Needs 1", "Promise urgent", "Promise low"]
        );
    }
}
