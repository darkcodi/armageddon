//! The full ask is the unit of display and decision. No conversion from AskBrief.
use super::{
    SessionBrief, SessionState, session, state,
    words::{self, visible},
};
use crate::{
    api::store::Store,
    clock::Clock,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, FieldLook, StyledExt as _, text},
};
use armageddon_proto::local_api::agents::asks::{
    AlwaysAllow, Answer, AnswerPermission, AnswerQuestion, AskRow, AskWhat, Call, Permission,
    PermissionChoice, QuestionAnswer,
};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window,
    prelude::*, px,
};
use gpui_component::{ActiveTheme as _, h_flex, input::InputState, v_flex};

pub(crate) use super::session::Later;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Interactive,
    Search,
    Unavailable,
}

/// The worker only offers a single bridge search. A brief may have cut
/// the JSON at 200 characters. Always validate and display the full row.
pub(super) fn exact_search<'a>(
    row: &AskRow,
    heads: impl Iterator<Item = &'a SessionBrief>,
) -> bool {
    use armageddon_proto::{
        ScopeId,
        local_api::{
            agents::{
                asks::{AskBrief, MAX_CALL_CHARS},
                incident::{IncidentQuery, SEARCH_LIMIT},
            },
            proposals::AgentRole,
        },
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Search {
        limit: u32,
        #[serde(rename = "query")]
        _query: IncidentQuery,
        #[serde(rename = "scope")]
        _scope: ScopeId,
    }
    let AskWhat::Permission(p) = &row.what else {
        return false;
    };
    let Call::Bridge {
        kind, params, why, ..
    } = &p.call
    else {
        return false;
    };
    let Some(stream) = &row.workstream else {
        return false;
    };
    if row.role != AgentRole::Investigator
        || !row.needs_you
        || !row.state.needs_you()
        || p.always_allow.is_some()
        || p.tool.is_cut()
        || p.tool.text != "mcp__armageddon__bridge_request"
        || kind.as_str() != "search"
        || why.is_cut()
        || params.chars().count() > MAX_CALL_CHARS
        || !serde_json::from_str::<Search>(params).is_ok_and(|s| s.limit == SEARCH_LIMIT)
    {
        return false;
    }
    let brief = AskBrief::of(row);
    let mut heads = heads.peekable();
    heads.peek().is_some()
        && heads.all(|head| {
            head.automatic_incident
                && !head.automatic_review
                && head.id == row.session
                && head.role == row.role
                && head.workstream.as_ref().is_some_and(|w| w.id == stream.id)
                && matches!(&head.state, SessionState::NeedsYou {ask} if **ask == brief)
        })
}

pub struct AskBar {
    session: Option<gpui::WeakEntity<session::Session>>,
    inbox: Option<(gpui::WeakEntity<crate::inbox::list::InboxView>, u64)>,
    row: AskRow,

    menu: bool,
    field: Option<Entity<InputState>>,
    problem: Option<String>,
}
impl EventEmitter<Later> for AskBar {}

/// Only the wire's explanatory fields can be cut. The input stays whole, even
/// when a bridge supplies JSON with spaces or a command spans many lines.
pub(super) fn call_text(p: &Permission) -> String {
    match &p.call {
        Call::Bash { command, .. } => format!("{}\n{}", visible(&p.tool.text), visible(command)),
        Call::File {
            path,
            old_chars,
            new_chars,
        } => {
            let size = old_chars.map_or_else(
                || format!("{new_chars} characters"),
                |n| format!("{n} → {new_chars} characters"),
            );
            format!("{}\n{}\n{size}", visible(&p.tool.text), visible(path))
        }
        Call::Bridge {
            bridge,
            kind,
            params,
            ..
        } => format!(
            "{}\n{} {}\n{}",
            visible(&p.tool.text),
            bridge.as_str(),
            kind.as_str(),
            visible(params)
        ),
        Call::Other { input } => format!("{}\n{}", visible(&p.tool.text), visible(input)),
    }
}

pub(super) fn explanation(call: &Call) -> Option<String> {
    match call {
        Call::Bash {
            blocked_path,
            reason,
            ..
        } => {
            let mut lines = Vec::new();
            if let Some(path) = blocked_path {
                lines.push(format!(
                    "Outside the working folders · {}",
                    visible(&path.text)
                ));
            }
            if let Some(why) = reason {
                lines.push(visible(&why.text));
            }
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        Call::Bridge { why, .. } if !why.text.is_empty() => Some(visible(&why.text)),
        _ => None,
    }
}

fn scope(rule: &AlwaysAllow) -> String {
    match rule {
        AlwaysAllow::Bash { prefix } => format!(
            "Commands starting with {}",
            visible(&serde_json::json!(prefix).to_string())
        ),
        AlwaysAllow::Edit => "Edits in this worktree".into(),
        AlwaysAllow::Write => "Writes in this worktree".into(),
        AlwaysAllow::BridgeRequest { bridge, kind } => {
            format!("All {} requests to {}", kind.as_str(), bridge.as_str())
        }
    }
}

impl AskBar {
    pub fn new(row: AskRow) -> Self {
        Self {
            row,
            session: None,
            inbox: None,
            menu: false,
            field: None,
            problem: None,
        }
    }

    pub(super) fn in_session(row: AskRow, owner: gpui::WeakEntity<session::Session>) -> Self {
        Self {
            session: Some(owner),
            ..Self::new(row)
        }
    }

    pub(crate) fn in_inbox(
        row: AskRow,
        owner: gpui::WeakEntity<crate::inbox::list::InboxView>,
        epoch: u64,
    ) -> Self {
        Self {
            inbox: Some((owner, epoch)),
            ..Self::new(row)
        }
    }

    pub(crate) fn menu_open(&self) -> bool {
        self.menu
    }

    pub(crate) fn writing(&self) -> bool {
        self.field.is_some()
    }
    pub(crate) fn row(&self) -> &AskRow {
        &self.row
    }
    pub(crate) fn epoch(&self) -> Option<u64> {
        self.inbox.as_ref().map(|(_, epoch)| *epoch)
    }

    fn access(&self, cx: &Context<Self>) -> Access {
        let Some(store) = Store::global(cx) else {
            return Access::Unavailable;
        };
        let sessions = &store.read(cx).client().sessions;
        let id = &self.row.session;
        if !sessions.heads(id).any(super::automatic) {
            return Access::Interactive;
        }
        // A list push may precede the detail push or vice versa. Neither
        // can grant an answer against a contradictory head or an ended ask.
        if exact_search(&self.row, sessions.heads(id))
            && sessions
                .open
                .as_ref()
                .is_none_or(|p| p.head.id != *id || sessions.waiting(id, &self.row.id))
        {
            Access::Search
        } else {
            Access::Unavailable
        }
    }

    fn current(&self, cx: &Context<Self>) -> bool {
        if super::live::blocked(&self.row.session, cx) {
            return false;
        }
        match &self.inbox {
            None => {
                session::current(&self.row, cx)
                    && self.session.as_ref().is_none_or(|owner| {
                        owner
                            .upgrade()
                            .is_some_and(|s| s.read(cx).owns_bar(cx.entity_id()))
                    })
            }
            Some((owner, epoch)) => owner.upgrade().is_some_and(|view| {
                view.read(cx)
                    .can_answer(cx.entity_id(), *epoch, &self.row, cx)
            }),
        }
    }

    fn busy(&self, cx: &Context<Self>) -> bool {
        Store::global(cx).is_some_and(|store| store.read(cx).answering.contains_key(&self.row.id))
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.menu || self.field.is_some() {
            self.menu = false;
            self.field = None;
            self.problem = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn write(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if super::restricted(&self.row.session, cx) || !self.current(cx) {
            return;
        }
        self.menu = false;
        let field = cx.new(|cx| InputState::new(w, cx));
        field.update(cx, |input, cx| input.focus(w, cx));
        self.field = Some(field);
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(field) = &self.field else { return };
        let text = field.read(cx).value().to_string();
        let answer = match self.row.what {
            AskWhat::Permission(_) => {
                Answer::Permission(PermissionChoice::DenyAndExplain { words: text })
            }
            AskWhat::Question(_) => Answer::Question(QuestionAnswer::Words { text }),
        };
        self.answer(answer, cx);
    }

    pub(super) fn answer(&mut self, answer: Answer, cx: &mut Context<Self>) {
        if self.busy(cx) || !self.current(cx) {
            return;
        }
        match (self.access(cx), &answer) {
            (Access::Interactive, _)
            | (
                Access::Search,
                Answer::Permission(PermissionChoice::AllowOnce | PermissionChoice::Deny),
            ) => {}
            _ => return,
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let ask = self.row.id.clone();
        let invalid = |this: &mut Self, cx: &mut Context<Self>| {
            this.problem = Some("Enter 1 to 2,000 characters".into());
            cx.notify();
        };
        let result = match (&self.row.what, answer) {
            (AskWhat::Permission(p), Answer::Permission(choice)) => {
                if choice == PermissionChoice::AlwaysAllow && p.always_allow.is_none() {
                    return;
                }
                if p.tool.is_cut()
                    && matches!(
                        choice,
                        PermissionChoice::AllowOnce | PermissionChoice::AlwaysAllow
                    )
                {
                    return;
                }
                let call = AnswerPermission { ask, choice };
                if call.check().is_err() {
                    return invalid(self, cx);
                }
                futures::future::Either::Left(store.update(cx, |s, _| s.call(&call)))
            }
            (AskWhat::Question(q), Answer::Question(answer)) => {
                if matches!(answer,QuestionAnswer::Choice{index} if index as usize>=q.choices.len())
                {
                    return;
                }
                let call = AnswerQuestion { ask, answer };
                if call.check().is_err() {
                    return invalid(self, cx);
                }
                futures::future::Either::Right(store.update(cx, |s, _| s.call(&call)))
            }
            _ => return,
        };
        self.problem = None;
        let sender = cx.entity_id();
        let id = self.row.id.clone();
        store.update(cx, |s, cx| {
            s.answering.insert(id.clone(), sender);
            cx.notify();
        });
        self.menu = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            // A successful answer leaves this bar busy until the push changes the
            // waiting id. A later ask owns a new entity, even within one session.
            if let Err(e) = result.await {
                let ours = store.update(cx, |s, cx| {
                    if s.answering.get(&id) != Some(&sender) {
                        return false;
                    }
                    s.answering.remove(&id);
                    cx.notify();
                    true
                });
                if !ours {
                    return;
                }
                let _ = this.update(cx, |bar, cx| {
                    bar.problem = Some(super::error(&e));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn permission(
        &self,
        p: &Permission,
        enabled: bool,
        incident: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let allowed = enabled && !p.tool.is_cut();
        let cut = match &p.call {
            Call::Bash {
                reason,
                blocked_path,
                ..
            } => reason.iter().chain(blocked_path).any(|c| c.is_cut()),
            Call::Bridge { why, .. } => why.is_cut(),
            _ => false,
        };
        let b = v_flex()
            .w_full()
            .gap(px(12.))
            .child(
                text(12., 400, theme.foreground, call_text(p))
                    .mono()
                    .w_full()
                    .line_height(px(20.))
                    .bg(States::current(cx).code_background.0)
                    .rounded(px(8.))
                    .py(px(10.))
                    .px(px(14.))
                    .debug_selector(|| "permission-call".into()),
            )
            .when_some(explanation(&p.call), |v, reason| {
                v.child(text(13., 400, theme.muted_foreground, reason))
            })
            .when(cut, |v| {
                v.child(text(
                    12.,
                    400,
                    theme.muted_foreground,
                    "Part of the explanation was left out",
                ))
            })
            .when(p.tool.is_cut(), |v| {
                v.child(ui::field_problem("The tool name is incomplete", cx))
            });
        if !incident && self.field.is_some() {
            return b.into_any_element();
        }
        b.child(
            h_flex()
                .mt(px(4.))
                .w_full()
                .justify_end()
                .gap(px(8.))
                .children((!incident).then(|| {
                    ui::button(
                        "permission-menu",
                        "…",
                        ButtonKind::Plain,
                        ButtonHeight::Main,
                        state(false, enabled),
                        cx,
                    )
                    .debug_selector(|| "permission-menu".into())
                    .on_click(cx.listener(|b, _, _, cx| {
                        if b.current(cx) && !super::restricted(&b.row.session, cx) {
                            b.menu = !b.menu;
                            cx.notify();
                        }
                    }))
                }))
                .child(
                    ui::button(
                        "deny",
                        "Deny",
                        ButtonKind::Secondary,
                        ButtonHeight::Main,
                        state(false, enabled),
                        cx,
                    )
                    .debug_selector(|| "deny".into())
                    .on_click(cx.listener(|b, _, _, cx| {
                        b.answer(Answer::Permission(PermissionChoice::Deny), cx)
                    })),
                )
                .child(
                    ui::button(
                        "allow-once",
                        "Allow once",
                        ButtonKind::Primary,
                        ButtonHeight::Main,
                        state(false, allowed),
                        cx,
                    )
                    .debug_selector(|| "allow-once".into())
                    .on_click(cx.listener(|b, _, _, cx| {
                        b.answer(Answer::Permission(PermissionChoice::AllowOnce), cx)
                    })),
                ),
        )
        .when(!incident && self.menu, |v| {
            v.child(
                v_flex()
                    .items_end()
                    .gap(px(4.))
                    .when_some(p.always_allow.as_ref(), |v, rule| {
                        v.child(text(12., 400, theme.muted_foreground, scope(rule)))
                            .child(
                                ui::button(
                                    "allow-always",
                                    "Always allow in this workstream",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Regular,
                                    state(false, allowed),
                                    cx,
                                )
                                .debug_selector(|| "allow-always".into())
                                .on_click(cx.listener(
                                    |b, _, _, cx| {
                                        b.answer(
                                            Answer::Permission(PermissionChoice::AlwaysAllow),
                                            cx,
                                        )
                                    },
                                )),
                            )
                    })
                    .child(
                        ui::button(
                            "deny-explain",
                            "Deny and explain",
                            ButtonKind::Secondary,
                            ButtonHeight::Regular,
                            state(false, enabled),
                            cx,
                        )
                        .debug_selector(|| "deny-explain".into())
                        .on_click(cx.listener(|b, _, w, cx| b.write(w, cx))),
                    ),
            )
        })
        .into_any_element()
    }

    fn question(
        &self,
        q: &armageddon_proto::local_api::agents::asks::Question,
        enabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let hover = theme.accent;
        let choices = v_flex()
            .w_full()
            .gap(px(8.))
            .children(q.choices.iter().enumerate().map(|(i, c)| {
                let label = format!("choice-{i}");
                v_flex()
                    .w_full()
                    .id(SharedString::from(label.clone()))
                    .debug_selector(move || label)
                    .bg(theme.background)
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.border)
                    .py(px(9.))
                    .px(px(13.))
                    .gap(px(2.))
                    .child(text(13., 500, theme.foreground, visible(&c.title)))
                    .when_some(c.detail.as_ref(), |v, d| {
                        v.child(text(12., 400, theme.muted_foreground, visible(d)))
                    })
                    .when(enabled, |v| {
                        v.focusable()
                            .tab_stop(true)
                            .focus_ring(cx)
                            .cursor_pointer()
                            .hover(move |v| v.bg(hover))
                            .on_click(cx.listener(move |b, _, _, cx| {
                                b.answer(
                                    Answer::Question(QuestionAnswer::Choice { index: i as u32 }),
                                    cx,
                                )
                            }))
                    })
            }));
        v_flex()
            .w_full()
            .gap(px(16.))
            .child(text(15., 400, theme.foreground, visible(&q.question)))
            .when(self.field.is_none(), |v| {
                v.when(!q.choices.is_empty(), |v| v.child(choices)).child(
                    h_flex()
                        .gap(px(8.))
                        .w_full()
                        .justify_end()
                        .child(
                            ui::button(
                                "later",
                                "Later",
                                ButtonKind::Plain,
                                ButtonHeight::Main,
                                state(false, !self.busy(cx)),
                                cx,
                            )
                            .debug_selector(|| "later".into())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Later))),
                        )
                        .child(
                            ui::button(
                                "write-answer",
                                "Write…",
                                ButtonKind::Secondary,
                                ButtonHeight::Main,
                                state(false, enabled),
                                cx,
                            )
                            .debug_selector(|| "write-answer".into())
                            .on_click(cx.listener(|b, _, w, cx| b.write(w, cx))),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for AskBar {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let access = self.access(cx);
        if access != Access::Interactive {
            self.menu = false;
        }
        if access == Access::Unavailable {
            return ui::field_problem("Couldn’t verify the request", cx).into_any_element();
        }
        let field = self
            .field
            .as_ref()
            .filter(|_| access == Access::Interactive);
        let enabled = !self.busy(cx) && self.current(cx);
        let theme = cx.theme();
        let tokens = States::current(cx);
        let role = words::role(self.row.role);
        let (label, body, send) = match &self.row.what {
            AskWhat::Permission(p) => (
                format!("{role} wants to {}", words::permission(&p.call)),
                self.permission(p, enabled, access == Access::Search, cx),
                "Deny",
            ),
            AskWhat::Question(q) => (
                format!("{role} asks"),
                self.question(q, enabled, cx),
                "Send",
            ),
        };
        let age = crate::inbox::words::span(
            Clock::current(cx).as_second() - self.row.asked_at.as_jiff().as_second(),
        );
        // Keep focus and pending keyboard presses scoped to this one ask.
        v_flex()
            .id(("ask", cx.entity_id()))
            .w_full()
            .rounded(px(12.))
            .bg(tokens.surface.0)
            .pt(px(16.))
            .pb(px(20.))
            .px(px(20.))
            .gap(px(if matches!(self.row.what, AskWhat::Permission(_)) {
                12.
            } else {
                8.
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(ui::dot(tokens.needs_you.solid.0))
                    .child(text(13., 500, theme.foreground, label).flex_1())
                    .child(text(12., 400, tokens.foreground_subtle.0, age)),
            )
            .child(body)
            .when_some(field, |v, field| {
                v.child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            ui::text_field(
                                field,
                                false,
                                FieldLook {
                                    disabled: !enabled,
                                    ..Default::default()
                                },
                                None,
                                None,
                                w,
                                cx,
                            )
                            .flex_1(),
                        )
                        .child(
                            ui::button(
                                "ask-cancel",
                                "Cancel",
                                ButtonKind::Plain,
                                ButtonHeight::Regular,
                                state(false, !self.busy(cx)),
                                cx,
                            )
                            .debug_selector(|| "ask-cancel".into())
                            .on_click(cx.listener(|b, _, _, cx| {
                                b.dismiss(cx);
                            })),
                        )
                        .child(
                            ui::button(
                                "ask-submit",
                                send,
                                ButtonKind::Primary,
                                ButtonHeight::Regular,
                                state(false, enabled),
                                cx,
                            )
                            .debug_selector(|| "ask-submit".into())
                            .on_click(cx.listener(|b, _, _, cx| b.submit(cx))),
                        ),
                )
            })
            .when(self.busy(cx), |v| {
                v.child(
                    text(13., 400, theme.muted_foreground, "Sending…")
                        .debug_selector(|| "ask-busy".into()),
                )
            })
            .when_some(self.problem.as_ref(), |v, s| {
                v.child(ui::field_problem(s.clone(), cx))
            })
            .into_any_element()
    }
}
