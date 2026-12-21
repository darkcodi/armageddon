//! Right-pane Agents tab for a single workstream.
//!
//! Lists the Lead summary plus running & past subagents filtered strictly to `workstream_id`.
//! Clicking a subagent opens its `agents::session::Session` transcript using the `Sessions.open`
//! HashMap so Lead Chat (left pane) and subagent transcript (right pane) coexist simultaneously.

use armageddon_proto::local_api::agents::SessionBrief;
use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};
use armageddon_proto::local_api::{SessionId, WorkstreamId};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::{list, session::Session, words};
use crate::api::store::Store;
use crate::clock::Clock;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, button, icon, text};

pub(crate) struct AgentsTab {
    workstream_id: WorkstreamId,
    selected: Option<SessionId>,
    open_session: Option<Entity<Session>>,
}

impl AgentsTab {
    pub(crate) fn new(workstream_id: WorkstreamId, cx: &mut Context<Self>) -> Self {
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        Self {
            workstream_id,
            selected: None,
            open_session: None,
        }
    }

    pub(crate) fn select_session(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() == Some(&id) && self.open_session.is_some() {
            return;
        }
        let page =
            Store::global(cx).and_then(|s| s.read(cx).client().sessions.open_session(&id).cloned());
        let view = cx.new(|cx| Session::new(id.clone(), page, window, cx));
        self.selected = Some(id);
        self.open_session = Some(view);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn selected_id(&self) -> Option<&SessionId> {
        self.selected.as_ref()
    }

    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.open_session = None;
        cx.notify();
    }

    fn sessions(&self, cx: &gpui::App) -> (Option<SessionBrief>, Vec<SessionBrief>) {
        let Some(store) = Store::global(cx) else {
            return (None, Vec::new());
        };
        let Some(agent_list) = &store.read(cx).client().sessions.list else {
            return (None, Vec::new());
        };
        let matches_ws = |s: &SessionBrief| {
            s.workstream_id.as_ref() == Some(&self.workstream_id)
                || s.workstream
                    .as_ref()
                    .is_some_and(|w| w.id == self.workstream_id)
        };
        let mut lead = None;
        let mut subagents = Vec::new();
        for s in agent_list.current.iter().chain(&agent_list.earlier) {
            if !matches_ws(s) {
                continue;
            }
            if s.kind == AgentKind::Lead && lead.is_none() {
                lead = Some(s.clone());
            } else if s.kind == AgentKind::Subagent {
                subagents.push(s.clone());
            }
        }
        (lead, subagents)
    }

    fn session_row(
        &self,
        brief: &SessionBrief,
        clickable: bool,
        now: jiff::Timestamp,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let status = words::status(&brief.state);
        let label = brief
            .label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(words::visible)
            .unwrap_or_else(|| words::role(brief.kind).to_owned());
        let elapsed = list::elapsed(brief, now);
        let cost = list::cost(brief);
        let mut meta = vec![status.word.to_owned()];
        if !elapsed.is_empty() {
            meta.push(elapsed);
        }
        if !cost.is_empty() {
            meta.push(cost);
        }
        let id = brief.id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        let cap_label = brief.capability.map(|c| match c {
            SubagentCapability::ReadOnly => "Read-only",
            SubagentCapability::WriteFolders => "Write",
        });
        let playbook_label = brief
            .playbook
            .as_ref()
            .map(|p| format!("via \"{}\"", words::visible(&p.name)));
        h_flex()
            .id(SharedString::from(format!(
                "ws-agent-row-{}",
                brief.id.as_str()
            )))
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .gap(px(10.))
            .rounded(px(8.))
            .bg(if selected {
                theme.accent
            } else {
                theme.secondary
            })
            .border_1()
            .border_color(theme.border)
            .items_center()
            .when(clickable, |r| {
                r.cursor_pointer()
                    .hover(|s| s.bg(theme.accent))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.select_session(id.clone(), w, cx);
                    }))
            })
            .child(list::glyph(status.glyph, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .flex_wrap()
                            .items_center()
                            .child(text(13., 500, theme.foreground, label).truncate())
                            .when_some(cap_label, |row, cap| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(999.))
                                        .bg(theme.background)
                                        .child(text(11., 500, theme.muted_foreground, cap)),
                                )
                            })
                            .when_some(playbook_label, |row, pb| {
                                row.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(999.))
                                        .bg(theme.background)
                                        .child(text(11., 400, theme.muted_foreground, pb)),
                                )
                            }),
                    )
                    .child(text(12., 400, theme.muted_foreground, meta.join(" · "))),
            )
            .when(clickable, |r| {
                r.child(icon("chevron-right", 14, theme.muted_foreground))
            })
            .into_any_element()
    }
}

impl Render for AgentsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if let Some(session_view) = self.open_session.clone() {
            return v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h(px(40.))
                        .flex_none()
                        .px(px(14.))
                        .border_b_1()
                        .border_color(theme.border)
                        .items_center()
                        .gap(px(8.))
                        .child(
                            button(
                                "ws-agent-back",
                                "All agents",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                        ),
                )
                .child(div().flex_1().min_h_0().child(session_view))
                .into_any_element();
        }

        let now = Clock::current(cx);
        let (lead, subagents) = self.sessions(cx);
        if lead.is_none() && subagents.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(icon("square-terminal", 20, theme.muted_foreground))
                .child(text(13., 500, theme.foreground, "No subagents yet"))
                .child(text(
                    12.,
                    400,
                    theme.muted_foreground,
                    "Subagents spawned by Lead or playbooks appear here.",
                ))
                .into_any_element();
        }

        v_flex()
            .id("ws-agents-scroll")
            .size_full()
            .overflow_y_scroll()
            .p(px(16.))
            .gap(px(16.))
            .when_some(lead, |v, l| {
                v.child(
                    v_flex()
                        .gap(px(8.))
                        .child(text(12., 500, theme.muted_foreground, "Lead"))
                        .child(self.session_row(&l, false, now, cx)),
                )
            })
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(
                        12.,
                        500,
                        theme.muted_foreground,
                        format!("Subagents ({})", subagents.len()),
                    ))
                    .when(subagents.is_empty(), |v| {
                        v.child(text(
                            12.,
                            400,
                            theme.muted_foreground,
                            "No subagents have run for this workstream yet.",
                        ))
                    })
                    .children(subagents.iter().map(|s| self.session_row(s, true, now, cx))),
            )
            .into_any_element()
    }
}
