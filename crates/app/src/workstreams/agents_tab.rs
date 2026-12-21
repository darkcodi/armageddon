//! Agents tab for a single workstream.
//!
//! Lists the Lead summary plus running & past subagents filtered strictly to `workstream_id`.
//! Clicking a subagent opens its `agents::session::Session` transcript using the `Sessions.open`
//! HashMap so Lead chat and subagent transcript coexist simultaneously.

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
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, text};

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

    pub(crate) fn active_count(&self, cx: &gpui::App) -> usize {
        let (lead, agents) = self.sessions(cx);
        lead.iter()
            .chain(&agents)
            .filter(|s| s.ended_at.is_none())
            .count()
    }

    fn session_row(
        &self,
        brief: &SessionBrief,
        now: jiff::Timestamp,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let status = words::status(&brief.state);
        let elapsed = list::elapsed(brief, now);
        let time = if elapsed.is_empty() {
            status.word.to_owned()
        } else {
            format!("{} · {elapsed}", status.word)
        };
        let cost = list::cost(brief);
        let label = brief
            .label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(words::visible)
            .unwrap_or_else(|| {
                if brief.kind == AgentKind::Lead {
                    "Owns this workstream".to_owned()
                } else {
                    words::role(brief.kind).to_owned()
                }
            });
        let cap = match brief.capability {
            Some(SubagentCapability::ReadOnly) => "Read-only",
            Some(SubagentCapability::WriteFolders) => "Write",
            None => "—",
        };
        let role = if brief.playbook.is_some() {
            "Playbook"
        } else {
            words::role(brief.kind)
        };
        let id = brief.id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        h_flex()
            .id(SharedString::from(format!(
                "ws-agent-row-{}",
                brief.id.as_str()
            )))
            .w_full()
            .px(px(14.))
            .py(px(12.))
            .gap(px(10.))
            .border_t_1()
            .border_color(crate::theme::States::current(cx).border_subtle.0)
            .when(selected, |d| d.bg(theme.accent))
            .when(brief.kind != AgentKind::Lead, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(theme.list_hover))
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.select_session(id.clone(), w, cx)),
                    )
            })
            .child(text(13., 500, theme.foreground, role).w(px(80.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(text(13., 400, theme.foreground, label))
                    .when_some(brief.playbook.as_ref(), |v, p| {
                        v.child(text(
                            12.,
                            400,
                            theme.muted_foreground,
                            words::visible(&p.name),
                        ))
                    }),
            )
            .child(text(13., 400, theme.muted_foreground, cap).w(px(70.)))
            .child(
                text(13., 400, list::color(status.tone, cx), time)
                    .tabular()
                    .w(px(128.)),
            )
            .child(
                text(13., 400, theme.foreground, cost)
                    .tabular()
                    .w(px(64.))
                    .text_right(),
            )
    }
}

impl Render for AgentsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let now = Clock::current(cx);
        let (lead, subagents) = self.sessions(cx);
        let fg = theme.muted_foreground;
        let table = v_flex()
            .w_full()
            .flex_none()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px(px(14.))
                    .py(px(9.))
                    .gap(px(10.))
                    .child(text(12., 500, fg, "Agent").w(px(80.)))
                    .child(text(12., 500, fg, "Task").flex_1())
                    .child(text(12., 500, fg, "Mode").w(px(70.)))
                    .child(text(12., 500, fg, "Time").w(px(128.)))
                    .child(text(12., 500, fg, "Cost").w(px(64.)).text_right()),
            )
            .when(lead.is_none() && subagents.is_empty(), |v| {
                v.child(text(13., 400, fg, "No agents yet.").p(px(16.)))
            })
            .children(
                lead.iter()
                    .chain(&subagents)
                    .map(|s| self.session_row(s, now, cx)),
            );
        let scroll = div()
            .id("ws-agent-list")
            .w_full()
            .overflow_y_scroll()
            .p(px(24.))
            .child(table);
        v_flex()
            .size_full()
            .child(if self.open_session.is_some() {
                scroll.max_h(gpui::relative(0.42))
            } else {
                scroll.flex_1()
            })
            .when_some(self.open_session.clone(), |v, session| {
                v.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            h_flex().justify_end().px(px(16.)).pt(px(6.)).child(
                                button(
                                    "ws-agent-back",
                                    "Close details",
                                    ButtonKind::Plain,
                                    ButtonHeight::Small,
                                    ButtonState::Ready,
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                            ),
                        )
                        .child(div().flex_1().min_h_0().child(session)),
                )
            })
    }
}
