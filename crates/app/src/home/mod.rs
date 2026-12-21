//! Home view: pending Categorizer workstream proposals and workstreams needing attention.

pub(crate) mod proposal_card;

use std::collections::{HashMap, HashSet};

use armageddon_proto::local_api::wire::ApiErrorCode;
use armageddon_proto::local_api::workstreams::{
    ApproveWorkstreamProposal, DiscardWorkstreamProposal, MAX_WORKSTREAM_FOLDERS,
    MergeWorkstreamProposal, Priority, WorkstreamHead, WorkstreamProposal,
};
use armageddon_proto::local_api::{WorkstreamId, WorkstreamProposalId};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use self::proposal_card::{
    ProposalCardProps, current_home_dir, format_proposal_error, render_proposal_card,
};
use crate::agents::words::visible;
use crate::api::{client::CallError, store::Store};
use crate::clock::Clock;
use crate::model::priority_rank;
use crate::theme::States;
use crate::ui::{icon, text};

/// Navigation event emitted when Home wants the shell to open a workstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeEvent {
    OpenWorkstream(WorkstreamId),
}

impl EventEmitter<HomeEvent> for HomeView {}

// Approval can start a Lead and move events. Give Undo a window before those
// side effects, then only show success after the daemon confirms creation.
const UNDO_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

struct QueuedApproval {
    params: ApproveWorkstreamProposal,
    snapshot: WorkstreamProposal,
    connection: u64,
    _timer: gpui::Task<()>,
}

struct ProposalDraft {
    title: String,
    title_input: Entity<InputState>,
    priority: Priority,
    priority_focus: FocusHandle,
    folders: Vec<String>,
    new_folder_input: Entity<InputState>,
    events_focus: FocusHandle,
    expanded: bool,
    editing: bool,
    merging: bool,
    busy: bool,
    approval: Option<QueuedApproval>,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct HomeView {
    drafts: HashMap<WorkstreamProposalId, ProposalDraft>,
    initialized: HashSet<WorkstreamProposalId>,
    created: Option<(WorkstreamId, String)>,
}

impl HomeView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        Self {
            drafts: HashMap::new(),
            initialized: HashSet::new(),
            created: None,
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

        for (index, p) in proposals.iter().enumerate() {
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
                cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/repo"));

            let pid_title = p.id.clone();
            let title_sub = cx.subscribe_in(
                &title_input,
                window,
                move |this, input, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        if let Some(draft) = this.drafts.get_mut(&pid_title) {
                            draft.title = input.read(cx).value().to_string();
                            if !draft.title.trim().is_empty()
                                && draft.error.as_deref() == Some("Title cannot be empty.")
                            {
                                draft.error = None;
                            }
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(draft) = this.drafts.get_mut(&pid_title) {
                            draft.title = input.read(cx).value().to_string();
                            draft.editing = false;
                            cx.notify();
                        }
                    }
                    _ => {}
                },
            );

            let pid_folder = p.id.clone();
            let folder_sub = cx.subscribe_in(
                &new_folder_input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.add_folder(&pid_folder, window, cx);
                    }
                },
            );

            self.drafts.insert(
                p.id.clone(),
                ProposalDraft {
                    title: p.title.clone(),
                    title_input,
                    priority: p.priority,
                    priority_focus: cx.focus_handle().tab_stop(true),
                    folders: p.folders.clone(),
                    new_folder_input,
                    events_focus: cx.focus_handle().tab_stop(true),
                    expanded: index == 0,
                    editing: false,
                    merging: false,
                    busy: false,
                    approval: None,
                    error: None,
                    _subscriptions: vec![title_sub, folder_sub],
                },
            );
        }
    }

    pub(super) fn set_priority(
        &mut self,
        id: &WorkstreamProposalId,
        priority: Priority,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.drafts.get_mut(id) {
            if draft.busy {
                return;
            }
            draft.priority = priority;
            cx.notify();
        }
    }

    pub(super) fn add_folder(
        &mut self,
        id: &WorkstreamProposalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        if draft.busy {
            return;
        }
        let input = draft.new_folder_input.clone();
        let path = input.read(cx).value().trim().to_string();
        if path.is_empty() {
            return;
        }
        if let Some(why) = armageddon_proto::local_action::folder_path_problem(&path) {
            draft.error = Some(format!("Folder path {why}"));
            cx.notify();
            return;
        }
        if !draft.folders.iter().any(|f| f == &path) {
            if draft.folders.len() >= MAX_WORKSTREAM_FOLDERS {
                draft.error = Some("Maximum number of folders reached.".into());
                cx.notify();
                return;
            }
            draft.folders.push(path);
        }
        draft.error = None;
        input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.notify();
    }

    pub(super) fn remove_folder(
        &mut self,
        id: &WorkstreamProposalId,
        idx: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.drafts.get_mut(id)
            && !draft.busy
            && idx < draft.folders.len()
        {
            draft.folders.remove(idx);
            cx.notify();
        }
    }

    pub(super) fn toggle_events(&mut self, id: &WorkstreamProposalId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.expanded = !draft.expanded;
            cx.notify();
        }
    }

    pub(super) fn toggle_edit(
        &mut self,
        id: &WorkstreamProposalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_input = match self.drafts.get_mut(id) {
            Some(draft) => {
                if draft.busy {
                    return;
                }
                draft.editing = !draft.editing;
                if draft.editing {
                    draft.merging = false;
                    draft.error = None;
                    Some(draft.title_input.clone())
                } else {
                    None
                }
            }
            None => return,
        };
        if let Some(input) = focus_input {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn toggle_merge(&mut self, id: &WorkstreamProposalId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            if draft.busy {
                return;
            }
            draft.merging = !draft.merging;
            if draft.merging {
                draft.editing = false;
            }
            draft.error = None;
            cx.notify();
        }
    }

    pub(super) fn approve(&mut self, proposal: &WorkstreamProposal, cx: &mut Context<Self>) {
        let Some(connection) = Store::global(cx).and_then(|s| s.read(cx).client().connection())
        else {
            return;
        };
        let id = proposal.id.clone();
        let Some(draft) = self.drafts.get_mut(&id) else {
            return;
        };
        if draft.busy {
            return;
        }
        let title = draft.title_input.read(cx).value().trim().to_string();
        if title.is_empty() {
            draft.error = Some("Title cannot be empty.".into());
            cx.notify();
            return;
        }
        let params = ApproveWorkstreamProposal {
            id: id.clone(),
            title: Some(title),
            goal: None,
            priority: Some(draft.priority),
            folders: Some(draft.folders.clone()),
        };
        draft.busy = true;
        draft.error = None;
        let delay = cx.background_executor().timer(UNDO_WINDOW);
        draft.approval = Some(QueuedApproval {
            params,
            snapshot: proposal.clone(),
            connection,
            _timer: cx.spawn(async move |this, cx| {
                delay.await;
                let _ = this.update(cx, |this, cx| this.finish_approval(&id, true, cx));
            }),
        });
        cx.notify();
    }

    fn finish_approval(&mut self, id: &WorkstreamProposalId, commit: bool, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        let Some(queued) = draft.approval.take() else {
            return;
        };
        cx.notify();
        if !commit {
            draft.busy = false;
            return;
        }
        let Some(store) = Store::global(cx).filter(|s| {
            let store = s.read(cx);
            store.client().connection() == Some(queued.connection)
                && store.has_home_snapshot()
                && store.home_proposals().contains(&queued.snapshot)
        }) else {
            draft.busy = false;
            draft.error = Some("The proposal or connection changed. Review it again.".into());
            return;
        };
        let params = queued.params;
        let id = params.id.clone();
        let fut = store.update(cx, |s, _| s.approve_workstream_proposal(&params));
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(head) => {
                    this.drafts.remove(&id);
                    this.initialized.remove(&id);
                    this.created = Some((head.id, head.title));
                    cx.notify();
                }
                Err(e) => {
                    if let Some(d) = this.drafts.get_mut(&id) {
                        d.busy = false;
                        d.error = Some(format_proposal_error(&e, &d.folders));
                        if matches!(
                            &e,
                            CallError::Api(api) if api.code == ApiErrorCode::InvalidParams
                        ) {
                            d.editing = true;
                            d.merging = false;
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn merge(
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
                        d.error = Some(format_proposal_error(&e, &d.folders));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn discard(&mut self, id: WorkstreamProposalId, cx: &mut Context<Self>) {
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
                        d.error = Some(format_proposal_error(&e, &d.folders));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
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

fn overview(proposals: usize, attention: usize) -> String {
    let mut parts = vec![];
    match proposals {
        0 => {}
        1 => parts.push("One new workstream to review.".to_owned()),
        n => parts.push(format!("{n} new workstreams to review.")),
    }
    match attention {
        0 => {}
        1 => parts.push("One workstream waits for you.".to_owned()),
        n => parts.push(format!("{n} workstreams wait for you.")),
    }
    if parts.is_empty() {
        "Nothing waiting for review.".to_owned()
    } else {
        parts.join(" ")
    }
}

fn attention_reason(ws: &WorkstreamHead, cx: &gpui::App) -> String {
    use armageddon_proto::local_api::workstreams::{AskOf, Line};
    match &ws.line {
        Some(Line::Asks { kind, of }) => {
            let agent = crate::identity::source_display_name(kind.as_str());
            let action = match of {
                AskOf::Question => "has a question",
                AskOf::Command => "asks to run a command",
                AskOf::File => "asks to edit a file",
                AskOf::Request { .. } => "asks to read a source",
                AskOf::Tool | AskOf::Other => "asks for permission",
            };
            format!("{agent} {action}")
        }
        Some(Line::Decision { cause } | Line::Started { cause }) => {
            let store = Store::global(cx);
            let bridges = store.as_ref().map_or(&[][..], |s| s.read(cx).bridges());
            visible(&crate::inbox::words::cause_words(
                cause,
                bridges,
                Clock::current(cx),
                &jiff::tz::TimeZone::system(),
            ))
        }
        _ => match ws.needs_you {
            0 => "Check your promises".into(),
            1 => "One decision waiting".into(),
            n => format!("{n} decisions waiting"),
        },
    }
}

fn render_attention_section(attention: &[WorkstreamHead], cx: &mut Context<HomeView>) -> gpui::Div {
    let t = cx.theme();
    let st = States::current(cx);
    let mut group = v_flex()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(t.border)
        .bg(if t.mode.is_dark() {
            st.surface.0
        } else {
            t.background
        })
        .overflow_hidden()
        .debug_selector(|| "home-attention-list".to_owned());
    for (idx, ws) in attention.iter().enumerate() {
        let wsid = ws.id.clone();
        group = group.child(
            h_flex()
                .id(SharedString::from(format!("home-ws-{}", ws.id)))
                .w_full()
                .px(px(16.))
                .py(px(14.))
                .gap(px(16.))
                .when(idx > 0, |r| r.border_t_1().border_color(st.border_subtle.0))
                .cursor_pointer()
                .hover(|s| s.bg(t.list_hover))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(text(14., 500, t.foreground, visible(&ws.title)).truncate())
                        .child(
                            text(13., 400, t.muted_foreground, attention_reason(ws, cx)).truncate(),
                        ),
                )
                .when(ws.promises_due > 0, |row| {
                    let n = ws.promises_due;
                    row.child(
                        text(
                            12.,
                            400,
                            st.needs_you.foreground.0,
                            format!("{n} promise{} due", if n == 1 { "" } else { "s" }),
                        )
                        .flex_none(),
                    )
                })
                .child(icon("chevron-right", 16, st.foreground_subtle.0))
                .on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(HomeEvent::OpenWorkstream(wsid.clone()))
                    }),
                ),
        );
    }
    v_flex()
        .w_full()
        .gap(px(12.))
        .child(text(13., 600, t.muted_foreground, "Needs attention"))
        .child(group)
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

        let now = Clock::current(cx);
        let home_dir = current_home_dir();
        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let attention = sort_attention_workstreams(&workstreams);
        let summary = if !has_snapshot {
            "Connecting to the background service…".to_owned()
        } else if proposals.is_empty()
            && attention.is_empty()
            && Store::global(cx).is_some_and(|s| {
                s.read(cx)
                    .snapshot(&Default::default())
                    .health_line()
                    .is_some()
            })
        {
            "Some sources are behind. New work may be missing.".to_owned()
        } else {
            overview(proposals.len(), attention.len())
        };
        let proposals_section = if proposals.is_empty() {
            None
        } else {
            let header = text(13., 600, muted, "Proposed workstreams");
            let mut list = v_flex().w_full().gap(px(12.));
            for (index, p) in proposals.iter().enumerate() {
                let Some(draft) = self.drafts.get(&p.id) else {
                    continue;
                };
                let title = draft.title.clone();
                let title_input = draft.title_input.clone();
                let priority = draft.priority;
                let priority_focus = draft.priority_focus.clone();
                let folders = draft.folders.clone();
                let new_folder_input = draft.new_folder_input.clone();
                let events_focus = draft.events_focus.clone();
                let expanded = draft.expanded;
                let editing = draft.editing;
                let merging = draft.merging;
                let busy = draft.busy;
                let error = draft.error.clone();

                let card = render_proposal_card(
                    ProposalCardProps {
                        proposal: p,
                        first: index == 0,
                        title: &title,
                        title_input,
                        priority,
                        priority_focus,
                        folders: &folders,
                        new_folder_input,
                        events_focus,
                        expanded,
                        editing,
                        merging,
                        busy,
                        queued: draft.approval.is_some(),
                        error: error.as_deref(),
                        workstreams: &workstreams,
                        now,
                        home_dir: home_dir.as_deref(),
                    },
                    window,
                    cx,
                );
                list = list.child(card);
            }

            Some(v_flex().w_full().gap(px(12.)).child(header).child(list))
        };

        div()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(bg)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(880.))
                    .mx_auto()
                    .pt(px(40.))
                    .pb(px(64.))
                    .px(px(32.))
                    .gap(px(40.))
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(text(24., 600, fg, "What needs you"))
                            .child(text(14., 400, muted, summary)),
                    )
                    .when_some(self.created.clone(), |col, (id, title)| {
                        use crate::ui::{ButtonHeight, ButtonKind, ButtonState, button};
                        col.child(
                            h_flex()
                                .gap(px(8.))
                                .w_full()
                                .debug_selector(|| "home-created".into())
                                .child(
                                    text(
                                        13.,
                                        500,
                                        fg,
                                        format!("Workstream created · {}", visible(&title)),
                                    )
                                    .truncate()
                                    .flex_1()
                                    .min_w_0(),
                                )
                                .child(
                                    button(
                                        "home-open-created",
                                        "Open it",
                                        ButtonKind::Secondary,
                                        ButtonHeight::Regular,
                                        ButtonState::Ready,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.created = None;
                                            cx.emit(HomeEvent::OpenWorkstream(id.clone()));
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "home-dismiss-created",
                                        "Dismiss",
                                        ButtonKind::Plain,
                                        ButtonHeight::Regular,
                                        ButtonState::Ready,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.created = None;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                    })
                    .children(proposals_section)
                    .when(!attention.is_empty(), |col| {
                        col.child(render_attention_section(&attention, cx))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;
    use std::time::Duration;

    use armageddon_proto::Problem;
    use armageddon_proto::events::{Actor, Event, Location};
    use armageddon_proto::local_action::MAX_FOLDER_PATH_BYTES;
    use armageddon_proto::local_api::events::FoundEvent;
    use armageddon_proto::local_api::wire::{ApiError, ErrorDetails, Response};
    use armageddon_proto::local_api::workstreams::{
        WorkstreamList, WorkstreamProposalList, WorkstreamState,
    };
    use armageddon_proto::local_api::{Subscribed, Topic};
    use armageddon_proto::text::Text;
    use gpui::{TestAppContext, px};
    use gpui_component::{Theme, ThemeMode};

    use super::proposal_card::{
        display_folder_path, distinct_sources, event_actor_label, event_snippet,
        priority_from_index, priority_index, source_names_hint, workstream_state,
    };
    use super::*;
    use crate::api::fake::FakeDaemon;
    use crate::api::store::{Config, Store, StoreHandle, tests::until};
    use crate::assets::{MONO, SANS};
    use crate::model::WorkstreamState as UiWorkstreamState;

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
            tool_overrides_count: 0,
        }
    }

    fn found_event(
        bridge: &str,
        id: &str,
        title: Option<&str>,
        text: Option<&str>,
        actor: Option<(&str, Option<&str>)>,
        location: Option<&str>,
        occurred_at: &str,
    ) -> FoundEvent {
        let ts: armageddon_proto::Timestamp = occurred_at.parse().unwrap();
        let event = Event {
            id: format!("{bridge}:msg:{id}").parse().unwrap(),
            kind: "message.channel".parse().unwrap(),
            occurred_at: ts,
            observed_at: None,
            scope: Some("channel:C1".parse().unwrap()),
            subject: format!("{bridge}:item:{id}").parse().unwrap(),
            subject_title: None,
            title: title.map(str::to_owned),
            text: text.map(|t| Text::try_from(t.to_owned()).unwrap()),
            text_format: None,
            actor: actor.map(|(name, display)| Actor {
                id: format!("u_{name}").parse().unwrap(),
                name: name.to_owned(),
                display_name: display.map(str::to_owned),
                is_me: false,
                is_bot: false,
            }),
            mentions_me: false,
            location: location.map(|label| Location {
                label: label.to_owned(),
                r#ref: None,
                url: None,
            }),
            url: None,
            context: Default::default(),
            refs: Default::default(),
            fields: Default::default(),
            attachments: Default::default(),
            scan_id: None,
            request_id: None,
            edited_at: None,
            deleted: false,
            truncated: false,
            raw: None,
        };
        FoundEvent {
            bridge: bridge.parse().unwrap(),
            event,
            observed_at: ts,
            received_at: ts,
            revised_at: ts,
            revision: 1,
            late: false,
        }
    }

    #[test]
    fn home_summary_counts_only_actionable_work() {
        assert_eq!(overview(0, 0), "Nothing waiting for review.");
        assert_eq!(
            overview(1, 2),
            "One new workstream to review. 2 workstreams wait for you."
        );
        assert_eq!(overview(2, 0), "2 new workstreams to review.");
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

    #[test]
    fn display_folder_path_shortens_home_prefix_cleanly() {
        assert_eq!(
            display_folder_path("/home/alice/src/api", Some("/home/alice")),
            "~/src/api"
        );
        assert_eq!(
            display_folder_path("/home/alice/src/api", Some("/home/alice/")),
            "~/src/api"
        );
        assert_eq!(display_folder_path("/home/alice", Some("/home/alice")), "~");
        // Must not strip a partial sibling directory name.
        assert_eq!(
            display_folder_path("/home/alice-work/api", Some("/home/alice")),
            "/home/alice-work/api"
        );
        assert_eq!(
            display_folder_path("/opt/repos/api", Some("/home/alice")),
            "/opt/repos/api"
        );
        assert_eq!(display_folder_path("/tmp/repo", Some("/")), "/tmp/repo");
        assert_eq!(display_folder_path("/tmp/repo", None), "/tmp/repo");
        assert_eq!(
            display_folder_path("/home/alice/dir\u{202e}x", Some("/home/alice")),
            "~/dir\\u{202e}x"
        );
    }

    #[test]
    fn distinct_sources_and_source_names_hint_preserve_order_and_deduplicate() {
        let events = vec![
            found_event(
                "slack",
                "ev1",
                Some("a"),
                None,
                None,
                None,
                "2026-12-15T11:00:00Z",
            ),
            found_event(
                "sentry",
                "ev2",
                Some("b"),
                None,
                None,
                None,
                "2026-12-15T11:05:00Z",
            ),
            found_event(
                "slack",
                "ev3",
                Some("c"),
                None,
                None,
                None,
                "2026-12-15T11:06:00Z",
            ),
            found_event(
                "gitlab",
                "ev4",
                Some("d"),
                None,
                None,
                None,
                "2026-12-15T11:07:00Z",
            ),
            found_event(
                "jira",
                "ev5",
                Some("e"),
                None,
                None,
                None,
                "2026-12-15T11:08:00Z",
            ),
        ];

        assert_eq!(
            distinct_sources(&events, 3),
            vec!["slack", "sentry", "gitlab"]
        );
        assert_eq!(distinct_sources(&events, 2), vec!["slack", "sentry"]);
        assert_eq!(distinct_sources(&events, 0), Vec::<&str>::new());
        assert_eq!(distinct_sources(&[], 3), Vec::<&str>::new());

        assert_eq!(
            source_names_hint(&events[..3]),
            Some("Slack, Sentry".to_owned())
        );
        assert_eq!(source_names_hint(&[]), None);
    }

    #[test]
    fn event_snippet_collapses_whitespace_escapes_bidi_and_falls_back() {
        let multiline = found_event(
            "slack",
            "ev1",
            None,
            Some("First line\n\tsecond   line\r\nthird \u{202e}spoof"),
            Some(("dana", Some("Dana Chen"))),
            Some("#checkout-oncall"),
            "2026-12-15T11:00:00Z",
        );
        assert_eq!(
            event_snippet(&multiline),
            "First line second line third \\u{202e}spoof"
        );
        assert_eq!(event_actor_label(&multiline), "Dana Chen");

        let titled = found_event(
            "sentry",
            "ev2",
            Some("  502 spike\nin checkout  "),
            Some("ignored body"),
            Some(("sentry-bot", None)),
            None,
            "2026-12-15T11:00:00Z",
        );
        assert_eq!(event_snippet(&titled), "502 spike in checkout");
        assert_eq!(event_actor_label(&titled), "sentry-bot");

        let bare = found_event(
            "jira",
            "ev3",
            Some("   \n\t "),
            None,
            None,
            None,
            "2026-12-15T11:00:00Z",
        );
        assert_eq!(event_snippet(&bare), "message.channel");
        assert_eq!(event_actor_label(&bare), "Jira");
    }

    #[test]
    fn workstream_state_and_priority_mapping() {
        let mut head = ws(
            "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
            "Checkout",
            Priority::High,
            2,
            0,
            "2026-12-15T10:00:00Z",
        );
        assert_eq!(workstream_state(&head), UiWorkstreamState::NeedsYou);
        head.needs_you = 0;
        assert_eq!(workstream_state(&head), UiWorkstreamState::Working);
        head.state = WorkstreamState::Waiting;
        assert_eq!(workstream_state(&head), UiWorkstreamState::Waiting);
        head.state = WorkstreamState::Next;
        assert_eq!(workstream_state(&head), UiWorkstreamState::Next);
        head.state = WorkstreamState::Done;
        assert_eq!(workstream_state(&head), UiWorkstreamState::Done);

        for pr in [
            Priority::Urgent,
            Priority::High,
            Priority::Normal,
            Priority::Low,
        ] {
            assert_eq!(priority_from_index(priority_index(pr)), pr);
        }
    }

    /// Test wrapper that sets `rem_size` like `gpui_component::Root` does in real windows.
    struct HomeHarness {
        home: Entity<HomeView>,
    }

    impl Render for HomeHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            window.set_rem_size(cx.theme().font_size);
            div().size_full().child(self.home.clone())
        }
    }

    #[gpui::test]
    async fn home_view_renders_serene_card_events_edit_drawer_and_merge_picker(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        });

        const PID: &str = "wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        let pid: WorkstreamProposalId = PID.parse().unwrap();
        let proposal = WorkstreamProposal {
            id: pid.clone(),
            title: "Investigate checkout 502 spike".into(),
            goal: Some("Identify the root cause and ship a rollback or fix.".into()),
            priority: Priority::High,
            folders: vec!["/home/dev/pay-api".into()],
            events: vec![
                found_event(
                    "sentry",
                    "ev1",
                    Some("Checkout 502 error rate > 5%"),
                    None,
                    None,
                    Some("prod-checkout"),
                    "2026-12-15T11:10:00Z",
                ),
                found_event(
                    "slack",
                    "ev2",
                    None,
                    Some("Seeing 502s right after v2.31.0 rolled out"),
                    Some(("dana", Some("Dana Chen"))),
                    Some("#checkout-oncall"),
                    "2026-12-15T11:18:00Z",
                ),
            ],
            event_count: 2,
            why: "Sentry alert and Slack thread refer to the same v2.31.0 deploy.".into(),
            created_at: "2026-12-15T11:19:00Z".parse().unwrap(),
            updated_at: "2026-12-15T11:20:00Z".parse().unwrap(),
        };
        let existing_ws = ws(
            "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
            "Checkout latency after v2.31.0",
            Priority::Urgent,
            2,
            1,
            "2026-12-15T11:15:00Z",
        );

        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let proposals_snapshot = WorkstreamProposalList {
            proposals: vec![proposal.clone()],
        };
        let created = existing_ws.clone();
        fake.handle("workstream_proposals.approve", move |req| {
            Some((Response::ok(req.id, &created).unwrap(), Vec::new()))
        });
        let workstreams_snapshot = WorkstreamList {
            workstreams: vec![existing_ws],
            more: 0,
            done: None,
        };
        fake.handle("subscribe", move |req| {
            let topic = req.params["topic"].as_str()?;
            match topic {
                "home" => {
                    let sub = Subscribed {
                        topic: Topic::Home,
                        seq: 1,
                        snapshot: serde_json::to_value(&proposals_snapshot).unwrap(),
                    };
                    Some((Response::ok(req.id, &sub).unwrap(), Vec::new()))
                }
                "workstreams" => {
                    let sub = Subscribed {
                        topic: Topic::Workstreams,
                        seq: 1,
                        snapshot: serde_json::to_value(&workstreams_snapshot).unwrap(),
                    };
                    Some((Response::ok(req.id, &sub).unwrap(), Vec::new()))
                }
                _ => None,
            }
        });

        let config = Config {
            socket: Ok(dir.path().join("api.sock")),
            cache: None,
            backoff: vec![Duration::from_millis(50)],
            start_patience: Duration::from_secs(2),
            starter: Arc::new(|| Err(io::Error::other("no daemon"))),
            binary: None,
        };
        let store = cx.update(|cx| {
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store.clone()));
            store
        });
        until(&store, cx, |s| {
            s.has_home_snapshot()
                && !s.home_proposals().is_empty()
                && !s.workstream_heads().is_empty()
        })
        .await;

        let (harness, visual) = cx.add_window_view(|_, cx| HomeHarness {
            home: cx.new(HomeView::new),
        });
        visual.run_until_parked();
        let home = harness.read_with(visual, |h, _| h.home.clone());

        const CARD_SEL: &str = "home-proposal-card-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const EVENTS_TOGGLE_SEL: &str = "home-events-toggle-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const EVENTS_LIST_SEL: &str = "home-events-list-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const EDIT_BTN_SEL: &str = "home-btn-edit-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const EDIT_DRAWER_SEL: &str = "home-edit-drawer-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const EDIT_PRIO_SEL: &str = "home-edit-priority-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const MERGE_BTN_SEL: &str = "home-btn-merge-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        const MERGE_PICKER_SEL: &str = "home-merge-picker-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";

        // The leading card exposes its events. Edit and Merge start closed.
        assert!(visual.debug_bounds(CARD_SEL).is_some());
        assert!(visual.debug_bounds("home-attention-list").is_some());
        assert!(visual.debug_bounds(EVENTS_TOGGLE_SEL).is_some());
        assert!(visual.debug_bounds(EVENTS_LIST_SEL).is_some());
        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_none());
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_none());

        let surface = visual.update(|_, cx| {
            if cx.theme().mode.is_dark() {
                States::current(cx).surface.0
            } else {
                cx.theme().background
            }
        });
        assert_eq!(crate::ui::tests::fill(visual, CARD_SEL), Some(surface));
        assert_eq!(
            crate::ui::tests::fill(visual, "home-attention-list"),
            Some(surface)
        );

        // 2. Click events disclosure -> inset event list closes.
        let toggle_center = visual.debug_bounds(EVENTS_TOGGLE_SEL).unwrap().center();
        visual.simulate_click(toggle_center, gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds(EVENTS_LIST_SEL).is_none());

        // 3. Click Edit -> inline customize drawer opens with ui::text_field & ui::segmented.
        let edit_center = visual.debug_bounds(EDIT_BTN_SEL).unwrap().center();
        visual.simulate_click(edit_center, gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_some());

        let (title_input, folder_input) = home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            (d.title_input.clone(), d.new_folder_input.clone())
        });
        assert_eq!(
            crate::ui::tests::face_of(&title_input),
            Some((SANS.into(), Some(false))),
            "title field must render via ui::text_field (typed sans)"
        );
        assert_eq!(
            crate::ui::tests::face_of(&folder_input),
            Some((MONO.into(), Some(false))),
            "folder field must render via ui::text_field (mono)"
        );

        // Click left edge of ui::segmented -> switches priority to Urgent.
        let seg_bounds = visual.debug_bounds(EDIT_PRIO_SEL).unwrap();
        let urgent_pt = gpui::point(seg_bounds.left() + px(16.), seg_bounds.center().y);
        visual.simulate_click(urgent_pt, gpui::Modifiers::none());
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            assert_eq!(h.drafts.get(&pid).unwrap().priority, Priority::Urgent);
        });

        // 4. Click Merge into… -> merge picker opens and edit drawer closes.
        let merge_center = visual.debug_bounds(MERGE_BTN_SEL).unwrap().center();
        visual.simulate_click(merge_center, gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_some());
        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_none());

        // 5. Clicking the title toggles edit mode, and folder add/remove validates paths.
        const TITLE_SEL: &str = "home-title-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10";
        let title_center = visual.debug_bounds(TITLE_SEL).unwrap().center();
        visual.simulate_click(title_center, gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_some());
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_none());

        visual.update(|window, cx| {
            folder_input.update(cx, |s, cx| s.set_value("relative/path", window, cx));
            home.update(cx, |h, cx| h.add_folder(&pid, window, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(
                d.error.as_deref(),
                Some("Folder path must be an absolute path")
            );
            assert_eq!(d.folders, vec!["/home/dev/pay-api"]);
        });

        visual.update(|window, cx| {
            folder_input.update(cx, |s, cx| s.set_value("/home/dev/../etc", window, cx));
            home.update(cx, |h, cx| h.add_folder(&pid, window, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(
                d.error.as_deref(),
                Some("Folder path must not contain '..' traversal")
            );
            assert_eq!(d.folders, vec!["/home/dev/pay-api"]);
        });

        visual.update(|window, cx| {
            folder_input.update(cx, |s, cx| s.set_value("/home/dev/bad\x07path", window, cx));
            home.update(cx, |h, cx| h.add_folder(&pid, window, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(
                d.error.as_deref(),
                Some("Folder path must not contain control characters or null bytes")
            );
            assert_eq!(d.folders, vec!["/home/dev/pay-api"]);
        });

        let too_long = format!("/{}", "a".repeat(MAX_FOLDER_PATH_BYTES));
        visual.update(|window, cx| {
            folder_input.update(cx, |s, cx| s.set_value(too_long.clone(), window, cx));
            home.update(cx, |h, cx| h.add_folder(&pid, window, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(
                d.error.as_deref(),
                Some("Folder path too long (max 4096 bytes)")
            );
            assert_eq!(d.folders, vec!["/home/dev/pay-api"]);
        });

        visual.update(|window, cx| {
            folder_input.update(cx, |s, cx| {
                s.set_value("/home/dev/checkout-web", window, cx)
            });
            home.update(cx, |h, cx| h.add_folder(&pid, window, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(d.error, None);
            assert_eq!(
                d.folders,
                vec!["/home/dev/pay-api", "/home/dev/checkout-web"]
            );
        });

        visual.update(|_, cx| {
            home.update(cx, |h, cx| h.remove_folder(&pid, 0, cx));
        });
        visual.run_until_parked();
        home.read_with(visual, |h, _| {
            assert_eq!(
                h.drafts.get(&pid).unwrap().folders,
                vec!["/home/dev/checkout-web"]
            );
        });

        // 6. Render cleanly in both Light and Dark themes.
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            visual.update(|window, cx| {
                Theme::change(mode, Some(window), cx);
                window.refresh();
            });
            visual.run_until_parked();
            let expected_surface = visual.update(|_, cx| {
                if mode.is_dark() {
                    States::current(cx).surface.0
                } else {
                    cx.theme().background
                }
            });
            assert_eq!(
                crate::ui::tests::fill(visual, CARD_SEL),
                Some(expected_surface),
                "{mode:?}"
            );
        }
        // Create now skips the delay, reports success and consumes the timer.
        visual.update(|_, cx| home.update(cx, |h, cx| h.approve(&proposal, cx)));
        visual.run_until_parked();
        let create = visual
            .debug_bounds("home-btn-create-wsp_01JFAX3K6Q0W8M9V2B7N4C5D10")
            .unwrap()
            .center();
        visual.simulate_click(create, gpui::Modifiers::none());
        until_home(&home, visual, |h| h.created.is_some()).await;
        visual.executor().advance_clock(UNDO_WINDOW);
        visual.run_until_parked();
        assert!(visual.debug_bounds("home-created").is_some());
        assert_eq!(
            fake.received()
                .iter()
                .filter(|r| r.method == "workstream_proposals.approve")
                .count(),
            1
        );
    }

    #[gpui::test]
    fn empty_home_hides_attention_section_and_renders_quietly(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        });
        let (_, visual) = cx.add_window_view(|_, cx| HomeHarness {
            home: cx.new(HomeView::new),
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("home-attention-list").is_none());
    }

    #[test]
    fn format_proposal_error_surfaces_field_problems_and_safe_messages() {
        let relative_folder = CallError::Api(ApiError::with(
            ApiErrorCode::InvalidParams,
            "invalid params",
            ErrorDetails {
                problems: vec![Problem::new("folders[0]", "must be an absolute path")],
                ..Default::default()
            },
        ));
        let formatted = format_proposal_error(&relative_folder, &["some-repo".into()]);
        assert_eq!(
            formatted,
            "Write folder \"some-repo\": must be an absolute path"
        );
        assert_ne!(formatted, "Something in that isn't right");

        // Missing folder index falls back to unindexed label.
        assert_eq!(
            format_proposal_error(&relative_folder, &[]),
            "Write folder: must be an absolute path"
        );

        let title_err = CallError::Api(ApiError::with(
            ApiErrorCode::InvalidParams,
            "invalid params",
            ErrorDetails {
                problems: vec![Problem::new("title", "at least 1 character")],
                ..Default::default()
            },
        ));
        assert_eq!(
            format_proposal_error(&title_err, &[]),
            "Title: at least 1 character"
        );

        let multi_err = CallError::Api(ApiError::with(
            ApiErrorCode::InvalidParams,
            "invalid params",
            ErrorDetails {
                problems: vec![
                    Problem::new("folders", "at most 20"),
                    Problem::new("goal", "too long"),
                    Problem::new("priority", "invalid\u{202e}value"),
                ],
                ..Default::default()
            },
        ));
        assert_eq!(
            format_proposal_error(&multi_err, &[]),
            "Write folders: at most 20; Goal: too long; priority: invalid\\u{202e}value"
        );

        let conflict = CallError::Api(ApiError::new(
            ApiErrorCode::Conflict,
            "  proposal was already merged  ",
        ));
        assert_eq!(
            format_proposal_error(&conflict, &[]),
            "proposal was already merged"
        );

        let not_found = CallError::Api(ApiError::new(
            ApiErrorCode::NotFound,
            "proposal no longer exists",
        ));
        assert_eq!(
            format_proposal_error(&not_found, &[]),
            "proposal no longer exists"
        );

        let blank_invalid = CallError::Api(ApiError::new(ApiErrorCode::InvalidParams, "   "));
        assert_eq!(
            format_proposal_error(&blank_invalid, &[]),
            "Something in that isn't right"
        );

        // Internal/Forbidden/Unavailable/Other never leak private daemon diagnostics.
        let internal = CallError::Api(ApiError::new(
            ApiErrorCode::Internal,
            "sqlite disk I/O error at /var/lib/armageddon/private.db",
        ));
        assert_eq!(
            format_proposal_error(&internal, &[]),
            "Something went wrong in Armageddon"
        );

        let forbidden = CallError::Api(ApiError::new(
            ApiErrorCode::Forbidden,
            "connection lacks operate capability",
        ));
        assert_eq!(
            format_proposal_error(&forbidden, &[]),
            "Armageddon was updated. Restart it to make this change"
        );

        assert_eq!(
            format_proposal_error(&CallError::Offline, &[]),
            "Armageddon isn't running"
        );
        assert_eq!(
            format_proposal_error(&CallError::Timeout, &[]),
            "Armageddon didn't answer"
        );
    }

    async fn until_home(
        home: &Entity<HomeView>,
        cx: &mut TestAppContext,
        done: impl Fn(&HomeView) -> bool,
    ) {
        let (tx, rx) = flume::unbounded();
        let _changes = cx.update(|cx| {
            cx.observe(home, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            if home.read_with(cx, |h, _| done(h)) {
                return;
            }
            let _ = rx.recv_async().await;
        }
    }

    #[gpui::test]
    async fn approve_relative_folder_failure_shows_real_error_and_opens_edit_drawer(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        });

        const PID: &str = "wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        let pid: WorkstreamProposalId = PID.parse().unwrap();
        let proposal = WorkstreamProposal {
            id: pid.clone(),
            title: "Fix checkout retries".into(),
            goal: Some("Eliminate duplicate retries.".into()),
            priority: Priority::High,
            folders: vec!["some-repo".into()],
            events: Vec::new(),
            event_count: 0,
            why: "Two alerts pointed at checkout retries.".into(),
            created_at: "2026-12-15T11:19:00Z".parse().unwrap(),
            updated_at: "2026-12-15T11:20:00Z".parse().unwrap(),
        };
        let existing_ws = ws(
            "ws_01JFAX3K6Q0W8M9V2B7N4C5D01",
            "Checkout reliability",
            Priority::Normal,
            0,
            0,
            "2026-12-15T11:15:00Z",
        );

        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let proposals_snapshot = WorkstreamProposalList {
            proposals: vec![proposal],
        };
        let workstreams_snapshot = WorkstreamList {
            workstreams: vec![existing_ws],
            more: 0,
            done: None,
        };
        fake.handle("subscribe", move |req| {
            let topic = req.params["topic"].as_str()?;
            match topic {
                "home" => {
                    let sub = Subscribed {
                        topic: Topic::Home,
                        seq: 1,
                        snapshot: serde_json::to_value(&proposals_snapshot).unwrap(),
                    };
                    Some((Response::ok(req.id, &sub).unwrap(), Vec::new()))
                }
                "workstreams" => {
                    let sub = Subscribed {
                        topic: Topic::Workstreams,
                        seq: 1,
                        snapshot: serde_json::to_value(&workstreams_snapshot).unwrap(),
                    };
                    Some((Response::ok(req.id, &sub).unwrap(), Vec::new()))
                }
                _ => None,
            }
        });
        fake.handle("workstream_proposals.approve", |req| {
            let params: ApproveWorkstreamProposal =
                serde_json::from_value(req.params.clone()).unwrap();
            let problems = params.check().unwrap_err();
            let err = ApiError::with(
                ApiErrorCode::InvalidParams,
                "invalid parameters",
                ErrorDetails {
                    problems,
                    ..Default::default()
                },
            );
            Some((Response::error(req.id, err), Vec::new()))
        });
        fake.handle("workstream_proposals.discard", |req| {
            let err = ApiError::new(ApiErrorCode::Conflict, "proposal was already decided");
            Some((Response::error(req.id, err), Vec::new()))
        });

        let config = Config {
            socket: Ok(dir.path().join("api.sock")),
            cache: None,
            backoff: vec![Duration::from_millis(50)],
            start_patience: Duration::from_secs(2),
            starter: Arc::new(|| Err(io::Error::other("no daemon"))),
            binary: None,
        };
        let store = cx.update(|cx| {
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store.clone()));
            store
        });
        until(&store, cx, |s| {
            s.has_home_snapshot()
                && !s.home_proposals().is_empty()
                && !s.workstream_heads().is_empty()
        })
        .await;

        let (harness, visual) = cx.add_window_view(|_, cx| HomeHarness {
            home: cx.new(HomeView::new),
        });
        visual.run_until_parked();
        let home = harness.read_with(visual, |h, _| h.home.clone());

        const CARD_SEL: &str = "home-proposal-card-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        const EDIT_DRAWER_SEL: &str = "home-edit-drawer-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        const MERGE_BTN_SEL: &str = "home-btn-merge-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        const MERGE_PICKER_SEL: &str = "home-merge-picker-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        const APPROVE_BTN_SEL: &str = "home-btn-approve-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";
        const DISCARD_BTN_SEL: &str = "home-btn-discard-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11";

        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_none());
        assert!(visual.debug_bounds("field-problem").is_none());

        // Open merge picker first so we verify InvalidParams closes it and opens edit mode.
        let merge_center = visual.debug_bounds(MERGE_BTN_SEL).unwrap().center();
        visual.simulate_click(merge_center, gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_some());
        assert!(visual.debug_bounds(EDIT_DRAWER_SEL).is_none());

        // Undo must prevent the request altogether, including after the timeout.
        let approve_center = visual.debug_bounds(APPROVE_BTN_SEL).unwrap().center();
        visual.simulate_click(approve_center, gpui::Modifiers::none());
        visual.run_until_parked();
        let undo = visual
            .debug_bounds("home-btn-undo-wsp_01JFAX3K6Q0W8M9V2B7N4C5D11")
            .unwrap()
            .center();
        visual.simulate_click(undo, gpui::Modifiers::none());
        visual.executor().advance_clock(UNDO_WINDOW);
        visual.run_until_parked();
        assert!(
            !fake
                .received()
                .iter()
                .any(|r| r.method == "workstream_proposals.approve")
        );
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_some());

        // Approve again and let the timer expire. The daemon rejects "some-repo".
        visual.simulate_click(approve_center, gpui::Modifiers::none());
        visual.run_until_parked();
        visual.executor().advance_clock(UNDO_WINDOW);
        until_home(&home, visual, |h| {
            h.drafts
                .get(&pid)
                .is_some_and(|d| !d.busy && d.error.is_some())
        })
        .await;
        visual.run_until_parked();

        home.read_with(visual, |h, _| {
            let d = h.drafts.get(&pid).unwrap();
            assert_eq!(
                d.error.as_deref(),
                Some("Write folder \"some-repo\": must be an absolute path")
            );
            assert!(d.editing, "InvalidParams on approve must open edit drawer");
            assert!(
                !d.merging,
                "InvalidParams on approve must close merge picker"
            );
        });

        let card_bounds = visual.debug_bounds(CARD_SEL).unwrap();
        let edit_bounds = visual
            .debug_bounds(EDIT_DRAWER_SEL)
            .expect("edit drawer rendered after InvalidParams");
        assert!(visual.debug_bounds(MERGE_PICKER_SEL).is_none());
        let err_bounds = visual
            .debug_bounds("field-problem")
            .expect("real error rendered on card via ui::field_problem");
        assert!(err_bounds.size.width > px(0.) && err_bounds.size.height > px(0.));
        assert!(
            card_bounds.left() <= err_bounds.left() && err_bounds.right() <= card_bounds.right()
        );
        assert!(
            edit_bounds.bottom() <= err_bounds.top() && err_bounds.bottom() <= card_bounds.bottom()
        );

        // Discard returning Conflict also surfaces the real conflict message on the card.
        let discard_center = visual.debug_bounds(DISCARD_BTN_SEL).unwrap().center();
        visual.simulate_click(discard_center, gpui::Modifiers::none());
        until_home(&home, visual, |h| {
            h.drafts.get(&pid).is_some_and(|d| {
                !d.busy && d.error.as_deref() == Some("proposal was already decided")
            })
        })
        .await;
        visual.run_until_parked();
        assert!(visual.debug_bounds("field-problem").is_some());
    }
}
