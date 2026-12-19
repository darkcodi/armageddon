//! Shared Event Triage Audit component used by:
//! - Inbox `NeedsYouEvent` cards (`Mode::Card`)
//! - Workstream timeline & since-you-looked event inspector (`Mode::Inspector { closable: true }`)
//! - Command Palette search result detail (`Mode::Inspector { closable: false }`)

use armageddon_proto::local_api::agents::SessionBrief;
use armageddon_proto::local_api::triage::{
    DismissTriageEvent, EventRef, EventTriage, EventTriageDetail, GetEventTriage, NeedsYouEvent,
    TriageOutcome, WorkstreamDecision,
};
use armageddon_proto::local_api::{Method, SessionId, WorkstreamId};
use armageddon_proto::{BridgeId, EventId};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use crate::agents::words as agent_words;
use crate::api::store::Store;
use crate::clock::Clock;
use crate::inbox::look::{cut, preview_box};
use crate::inbox::replay::{ReplayEvent, ReplayPanel};
use crate::inbox::words;
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, icon, text};

/// How the shared triage audit view is presented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditMode {
    /// Full right-pane card in the Inbox for a `NeedsYouEvent`.
    Card,
    /// Compact inline/detail inspector for Workstream timeline and Command Palette.
    Inspector { closable: bool },
}

/// Actions raised by [`EventTriageInspector`] for its host view to route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditEvent {
    OpenSession(SessionId),
    OpenWorkstream(WorkstreamId),
    CreateWorkstream,
    Close,
}

#[derive(Clone, Debug, PartialEq)]
enum LoadState {
    Loading,
    Loaded(Box<EventTriageDetail>),
    Error(String),
}

pub struct EventTriageInspector {
    bridge: BridgeId,
    event_id: EventId,
    mode: AuditMode,
    fallback: Option<NeedsYouEvent>,
    state: LoadState,
    dismissing: bool,
    dismissed: bool,
    dismiss_error: Option<String>,
    replay: Option<Entity<ReplayPanel>>,
    _replay_sub: Option<Subscription>,
    focus: FocusHandle,
    _task: Option<Task<()>>,
}

impl gpui::EventEmitter<AuditEvent> for EventTriageInspector {}

impl Focusable for EventTriageInspector {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Resolves a workstream title from what the store currently knows (workstreams list or Inbox).
pub fn workstream_title(id: &WorkstreamId, cx: &App) -> Option<String> {
    let store = Store::global(cx)?;
    let data = store.read(cx).client().data();
    if let Some(ws) = data
        .workstreams
        .as_ref()
        .and_then(|list| list.workstreams.iter().find(|w| &w.id == id))
    {
        return Some(agent_words::visible(&ws.title));
    }
    if let Some(inbox) = &data.inbox {
        for ws in inbox
            .rows
            .iter()
            .filter_map(|r| r.workstream.as_ref())
            .chain(inbox.asks.iter().filter_map(|a| a.workstream.as_ref()))
        {
            if &ws.id == id {
                return Some(agent_words::visible(&ws.title));
            }
        }
    }
    None
}

/// Latest decision in `decisions`, preferring highest revision, then timestamp, then record_seq.
pub fn latest_decision(decisions: &[EventTriage]) -> Option<&EventTriage> {
    decisions
        .iter()
        .max_by_key(|d| (d.event_revision, d.at, d.record_seq.unwrap_or(0)))
}

/// Human-readable label for a [`TriageOutcome`].
pub fn outcome_label(outcome: &TriageOutcome) -> &'static str {
    match outcome {
        TriageOutcome::Decided => "Decided",
        TriageOutcome::Skipped { .. } => "Skipped",
        TriageOutcome::Fallback { .. } => "Fallback",
    }
}

/// Secondary detail on a [`TriageOutcome`] when it adds information beyond `decision.reason`.
fn outcome_note<'a>(outcome: &'a TriageOutcome, reason: &str) -> Option<&'a str> {
    let note = match outcome {
        TriageOutcome::Decided => return None,
        TriageOutcome::Skipped { reason } | TriageOutcome::Fallback { reason } => reason.trim(),
    };
    (!note.is_empty() && note != reason.trim()).then_some(note)
}

impl EventTriageInspector {
    /// Inbox card for a `NeedsYouEvent`, fetching `events.triage` while showing fallback info.
    pub fn for_inbox(event: NeedsYouEvent, cx: &mut Context<Self>) -> Self {
        let bridge = event.bridge.clone();
        let event_id = event.event_id.clone();
        let mut this = Self {
            bridge,
            event_id,
            mode: AuditMode::Card,
            fallback: Some(event),
            state: LoadState::Loading,
            dismissing: false,
            dismissed: false,
            dismiss_error: None,
            replay: None,
            _replay_sub: None,
            focus: cx.focus_handle(),
            _task: None,
        };
        this.fetch(cx);
        this
    }

    /// Compact audit inspector for any event (Workstream timeline or Command Palette).
    pub fn for_event(
        bridge: BridgeId,
        event_id: EventId,
        closable: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            bridge,
            event_id,
            mode: AuditMode::Inspector { closable },
            fallback: None,
            state: LoadState::Loading,
            dismissing: false,
            dismissed: false,
            dismiss_error: None,
            replay: None,
            _replay_sub: None,
            focus: cx.focus_handle(),
            _task: None,
        };
        this.fetch(cx);
        this
    }

    pub fn key(&self) -> (&BridgeId, &EventId) {
        (&self.bridge, &self.event_id)
    }

    fn toggle_replay(&mut self, cx: &mut Context<Self>) {
        if self.replay.is_some() {
            self.replay = None;
            self._replay_sub = None;
            cx.notify();
            return;
        }
        let target = EventRef {
            bridge: self.bridge.clone(),
            id: self.event_id.clone(),
        };
        let panel = cx.new(|cx| ReplayPanel::for_events(vec![target], cx));
        self._replay_sub = Some(cx.subscribe(
            &panel,
            |this, _, event: &ReplayEvent, cx| match event {
                ReplayEvent::OpenSession(session) => {
                    cx.emit(AuditEvent::OpenSession(session.clone()));
                }
                ReplayEvent::Close => {
                    this.replay = None;
                    this._replay_sub = None;
                    cx.notify();
                }
            },
        ));
        self.replay = Some(panel);
        cx.notify();
    }

    /// Updates fallback info when a push refreshes the `NeedsYouEvent` in the Inbox.
    pub fn update_fallback(&mut self, event: NeedsYouEvent, cx: &mut Context<Self>) {
        let revised = self
            .fallback
            .as_ref()
            .is_none_or(|old| old.event_revision != event.event_revision);
        self.fallback = Some(event);
        if revised {
            self.fetch(cx);
        } else {
            cx.notify();
        }
    }

    /// The workstream linked to this event, if any (from the loaded decision or fallback).
    pub fn linked_workstream(&self) -> Option<WorkstreamId> {
        if let LoadState::Loaded(detail) = &self.state
            && let Some(decision) = latest_decision(&detail.decisions)
        {
            match &decision.workstream {
                WorkstreamDecision::Linked { workstream }
                | WorkstreamDecision::Created { workstream } => return Some(workstream.clone()),
                WorkstreamDecision::None => {}
            }
        }
        self.fallback.as_ref().and_then(|e| e.workstream.clone())
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.state = LoadState::Error("Offline".into());
            return;
        };
        self.state = LoadState::Loading;
        let req = GetEventTriage {
            bridge: self.bridge.clone(),
            id: self.event_id.clone(),
        };
        let call = store.update(cx, |s, _| s.call(&req));
        self._task = Some(cx.spawn(async move |this, cx| {
            let reply = call.await;
            let _ = this.update(cx, |this, cx| {
                this.state = match reply {
                    Ok(detail) => LoadState::Loaded(Box::new(detail)),
                    Err(e) => LoadState::Error(crate::api::words::call_error(&e).into()),
                };
                cx.notify();
            });
        }));
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.dismissing || self.dismissed {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        if !store.read(cx).can(Method::TriageDismissEvent.capability()) {
            return;
        }
        self.dismissing = true;
        self.dismiss_error = None;
        let req = DismissTriageEvent {
            bridge: self.bridge.clone(),
            id: self.event_id.clone(),
        };
        let call = store.update(cx, |s, _| s.call(&req));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let reply = call.await;
            let _ = this.update(cx, |this, cx| {
                this.dismissing = false;
                match reply {
                    Ok(_) => this.dismissed = true,
                    Err(e) => this.dismiss_error = Some(crate::api::words::call_error(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn source_name(&self, cx: &App) -> String {
        Store::global(cx).map_or_else(
            || self.bridge.to_string(),
            |s| words::name(&self.bridge, s.read(cx).bridges()),
        )
    }

    fn render_decision_section(&self, decision: &EventTriage, cx: &Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let outcome = match outcome_note(&decision.outcome, &decision.reason) {
            Some(note) => format!(
                "{} · {}",
                outcome_label(&decision.outcome),
                agent_words::visible(note)
            ),
            None => outcome_label(&decision.outcome).to_owned(),
        };
        let playbook = decision
            .playbook
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(agent_words::visible)
            .unwrap_or_else(|| "None".to_owned());
        let (ws_label, ws_link) = match &decision.workstream {
            WorkstreamDecision::None => ("None".to_owned(), None),
            WorkstreamDecision::Linked { workstream } => {
                let name =
                    workstream_title(workstream, cx).unwrap_or_else(|| workstream.to_string());
                (format!("Linked · {name}"), Some(workstream.clone()))
            }
            WorkstreamDecision::Created { workstream } => {
                let name =
                    workstream_title(workstream, cx).unwrap_or_else(|| workstream.to_string());
                (format!("Created · {name}"), Some(workstream.clone()))
            }
        };
        let needs_active = decision.needs_you && !decision.dismissed && !self.dismissed;
        let needs_el = if needs_active {
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(ui::dot(states.needs_you.solid.0))
                .child(text(13., 500, states.needs_you.foreground.0, "Yes"))
                .into_any_element()
        } else if decision.dismissed || self.dismissed {
            text(13., 400, theme.muted_foreground, "Dismissed").into_any_element()
        } else {
            text(13., 400, theme.muted_foreground, "No").into_any_element()
        };

        let ws_el = if let Some(ws_id) = ws_link {
            ui::button(
                SharedString::from(format!("triage-ws-{ws_id}")),
                ws_label,
                ButtonKind::Link,
                ButtonHeight::Small,
                ButtonState::Ready,
                cx,
            )
            .debug_selector(|| "triage-audit-workstream".into())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(AuditEvent::OpenWorkstream(ws_id.clone()));
            }))
            .into_any_element()
        } else {
            text(13., 400, theme.muted_foreground, ws_label).into_any_element()
        };

        let mut rows = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(states.surface.0)
            .debug_selector(|| "triage-audit-decision".into())
            .child(fact_row(
                true,
                "Outcome",
                text(13., 500, theme.foreground, outcome).into_any_element(),
                cx,
            ))
            .child(fact_row(
                false,
                "Playbook",
                text(
                    13.,
                    400,
                    if decision.playbook.is_some() {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                    playbook,
                )
                .into_any_element(),
                cx,
            ))
            .child(fact_row(false, "Workstream", ws_el, cx))
            .child(fact_row(false, "Needs you", needs_el, cx));

        let reason = agent_words::visible(&decision.reason);
        if !reason.is_empty() {
            rows = rows.child(
                v_flex()
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(4.))
                    .border_t_1()
                    .border_color(theme.border)
                    .debug_selector(|| "triage-audit-reason".into())
                    .child(text(12., 500, theme.muted_foreground, "Reason"))
                    .child(text(13., 400, theme.foreground, reason)),
            );
        }
        rows
    }

    fn render_fallback_decision(&self, event: &NeedsYouEvent, cx: &Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let playbook = event
            .playbook
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(agent_words::visible)
            .unwrap_or_else(|| "None".to_owned());
        let ws_label = match &event.workstream {
            Some(ws) => {
                let name = workstream_title(ws, cx).unwrap_or_else(|| ws.to_string());
                format!("Linked · {name}")
            }
            None => "None".to_owned(),
        };
        let needs_el = if self.dismissed {
            text(13., 400, theme.muted_foreground, "Dismissed").into_any_element()
        } else {
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(ui::dot(states.needs_you.solid.0))
                .child(text(13., 500, states.needs_you.foreground.0, "Yes"))
                .into_any_element()
        };
        let mut rows = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(states.surface.0)
            .debug_selector(|| "triage-audit-decision".into())
            .child(fact_row(
                true,
                "Playbook",
                text(13., 400, theme.muted_foreground, playbook).into_any_element(),
                cx,
            ))
            .child(fact_row(
                false,
                "Workstream",
                text(13., 400, theme.muted_foreground, ws_label).into_any_element(),
                cx,
            ))
            .child(fact_row(false, "Needs you", needs_el, cx));
        let reason = agent_words::visible(&event.reason);
        if !reason.is_empty() {
            rows = rows.child(
                v_flex()
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(4.))
                    .border_t_1()
                    .border_color(theme.border)
                    .debug_selector(|| "triage-audit-reason".into())
                    .child(text(12., 500, theme.muted_foreground, "Reason"))
                    .child(text(13., 400, theme.foreground, reason)),
            );
        }
        rows
    }

    fn render_runs(
        &self,
        runs: &[SessionBrief],
        extra_ids: &[SessionId],
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        let missing_ids: Vec<&SessionId> = extra_ids
            .iter()
            .filter(|id| !runs.iter().any(|r| &r.id == *id))
            .collect();
        if runs.is_empty() && missing_ids.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let states = States::current(cx);
        let now = Clock::current(cx);
        let mut list = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(states.surface.0)
            .debug_selector(|| "triage-audit-runs".into());

        let mut index = 0usize;
        for run in runs {
            let role = agent_words::role(run.role);
            let status = agent_words::status(&run.state);
            let age = words::span(now.as_second() - run.started_at.as_jiff().as_second());
            let detail = match &run.state {
                armageddon_proto::local_api::agents::SessionState::Done {
                    summary: Some(summary),
                } if !summary.trim().is_empty() => {
                    format!("{} · {}", status.word, agent_words::visible(summary))
                }
                _ => status.word.to_owned(),
            };
            let session_id = run.id.clone();
            let id_key = SharedString::from(format!("triage-run-{}", run.id));
            let row = h_flex()
                .id(id_key)
                .debug_selector(move || format!("triage-run-{index}"))
                .w_full()
                .min_h(px(44.))
                .px(px(14.))
                .py(px(8.))
                .gap(px(10.))
                .items_center()
                .cursor_pointer()
                .when(index > 0, |d| d.border_t_1().border_color(theme.border))
                .hover(|s| s.bg(theme.list_hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(AuditEvent::OpenSession(session_id.clone()));
                }))
                .child(icon("square-terminal", 14, theme.muted_foreground))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(cut(13., 500, theme.foreground, role))
                        .child(cut(12., 400, theme.muted_foreground, detail)),
                )
                .child(text(12., 400, states.foreground_subtle.0, age).flex_none())
                .child(icon("chevron-right", 14, theme.muted_foreground));
            list = list.child(row);
            index += 1;
        }
        for id in missing_ids {
            let session_id = id.clone();
            let id_key = SharedString::from(format!("triage-run-{id}"));
            let label = id.to_string();
            let row = h_flex()
                .id(id_key)
                .debug_selector(move || format!("triage-run-{index}"))
                .w_full()
                .min_h(px(44.))
                .px(px(14.))
                .py(px(8.))
                .gap(px(10.))
                .items_center()
                .cursor_pointer()
                .when(index > 0, |d| d.border_t_1().border_color(theme.border))
                .hover(|s| s.bg(theme.list_hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(AuditEvent::OpenSession(session_id.clone()));
                }))
                .child(icon("square-terminal", 14, theme.muted_foreground))
                .child(cut(13., 500, theme.foreground, label).flex_1())
                .child(icon("chevron-right", 14, theme.muted_foreground));
            list = list.child(row);
            index += 1;
        }

        Some(
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(text(13., 600, theme.foreground, "Runs"))
                .child(list),
        )
    }

    fn render_audit_body(&self, cx: &Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let mut body = v_flex().w_full().gap(px(14.));
        match &self.state {
            LoadState::Loading => {
                if let Some(fallback) = &self.fallback {
                    body = body
                        .child(self.render_fallback_decision(fallback, cx))
                        .children(self.render_runs(&[], &fallback.runs, cx));
                }
                body = body.child(
                    text(12., 400, theme.muted_foreground, "Loading triage details…")
                        .debug_selector(|| "triage-audit-loading".into()),
                );
            }
            LoadState::Error(msg) => {
                if let Some(fallback) = &self.fallback {
                    body = body
                        .child(self.render_fallback_decision(fallback, cx))
                        .children(self.render_runs(&[], &fallback.runs, cx));
                }
                body = body.child(
                    text(12., 400, states.failed.foreground.0, msg.clone())
                        .debug_selector(|| "triage-audit-error".into()),
                );
            }
            LoadState::Loaded(detail) => {
                if let Some(decision) = latest_decision(&detail.decisions) {
                    body = body.child(self.render_decision_section(decision, cx));
                    body = body.children(self.render_runs(&detail.runs, &decision.runs, cx));
                } else if let Some(fallback) = &self.fallback {
                    body = body
                        .child(self.render_fallback_decision(fallback, cx))
                        .children(self.render_runs(&detail.runs, &fallback.runs, cx));
                } else {
                    body = body.child(
                        v_flex()
                            .w_full()
                            .rounded(px(12.))
                            .bg(states.surface.0)
                            .px(px(14.))
                            .py(px(12.))
                            .gap(px(2.))
                            .debug_selector(|| "triage-audit-empty".into())
                            .child(text(13., 500, theme.foreground, "Not triaged yet"))
                            .child(text(12., 400, theme.muted_foreground, "History event")),
                    );
                }
            }
        }
        body
    }

    fn render_card(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let now = Clock::current(cx);
        let tz = TimeZone::system();

        let loaded_event = match &self.state {
            LoadState::Loaded(detail) => detail.event.as_ref(),
            _ => None,
        };
        let title = loaded_event
            .and_then(|e| {
                e.event
                    .title
                    .as_deref()
                    .or(e.event.subject_title.as_deref())
            })
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.fallback.as_ref().map(|f| f.title.as_str()))
            .map(agent_words::visible)
            .unwrap_or_else(|| self.event_id.to_string());

        let occurred_at = loaded_event
            .map(|e| e.event.occurred_at)
            .or_else(|| self.fallback.as_ref().map(|f| f.occurred_at));

        let mut meta_parts = vec![self.source_name(cx)];
        if let Some(loc) = loaded_event.and_then(|e| e.event.location.as_ref())
            && !loc.label.trim().is_empty()
        {
            meta_parts.push(agent_words::visible(&loc.label));
        }
        if let Some(at) = occurred_at {
            meta_parts.push(crate::clock::when(at.into(), now, &tz));
        }
        let meta = meta_parts.join(" · ");

        let body_text = loaded_event
            .and_then(|e| e.event.text.as_ref().map(|t| t.as_str()))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.fallback
                    .as_ref()
                    .map(|f| f.summary.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .map(agent_words::visible);

        let can_dismiss = !self.dismissed
            && !self.dismissing
            && Store::global(cx)
                .is_some_and(|s| s.read(cx).can(Method::TriageDismissEvent.capability()));
        let dismiss_state = if self.dismissing {
            ButtonState::Busy
        } else if can_dismiss {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };

        let linked_ws = self.linked_workstream();
        let can_create_ws = crate::workstreams::create::can_create(cx);
        let ws_button = if let Some(ws_id) = linked_ws {
            ui::button(
                "event-open-workstream",
                "Open workstream",
                ButtonKind::Secondary,
                ButtonHeight::Main,
                ButtonState::Ready,
                cx,
            )
            .debug_selector(|| "event-open-workstream".into())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(AuditEvent::OpenWorkstream(ws_id.clone()));
            }))
        } else {
            ui::button(
                "event-create-workstream",
                "Create workstream",
                ButtonKind::Secondary,
                ButtonHeight::Main,
                if can_create_ws {
                    ButtonState::Ready
                } else {
                    ButtonState::Disabled
                },
                cx,
            )
            .debug_selector(|| "event-create-workstream".into())
            .on_click(cx.listener(|_, _, _, cx| {
                cx.emit(AuditEvent::CreateWorkstream);
            }))
        };

        let dismiss_button = ui::button(
            "event-dismiss",
            if self.dismissed {
                "Dismissed"
            } else {
                "Dismiss"
            },
            ButtonKind::Primary,
            ButtonHeight::Main,
            dismiss_state,
            cx,
        )
        .debug_selector(|| "event-dismiss".into())
        .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)));

        let mut col = v_flex()
            .w_full()
            .max_w(px(680.))
            .gap(px(16.))
            .debug_selector(|| "event-triage-card".into())
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(text(22., 600, theme.foreground, title))
                    .child(text(12., 400, theme.muted_foreground, meta)),
            );

        if let Some(body) = body_text {
            col = col.child(preview_box(false, cx).child(text(14., 400, theme.foreground, body)));
        }

        col = col.child(
            h_flex()
                .w_full()
                .justify_end()
                .gap(px(8.))
                .child(ws_button)
                .child(dismiss_button),
        );

        if let Some(err) = &self.dismiss_error {
            col = col.child(text(12., 400, states.failed.foreground.0, err.clone()));
        }

        col = col.child(
            v_flex()
                .w_full()
                .mt(px(8.))
                .gap(px(8.))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(text(13., 600, theme.foreground, "Triage decision"))
                        .child(
                            ui::button(
                                "triage-audit-replay",
                                "Replay triage",
                                ButtonKind::Plain,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .debug_selector(|| "triage-audit-replay".into())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_replay(cx))),
                        ),
                )
                .child(self.render_audit_body(cx))
                .children(self.replay.clone()),
        );

        h_flex()
            .w_full()
            .justify_center()
            .px(px(40.))
            .pt(px(28.))
            .pb(px(48.))
            .track_focus(&self.focus)
            .child(col)
            .into_any_element()
    }

    fn render_inspector(&self, closable: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mut actions = h_flex().gap(px(4.)).items_center().child(
            ui::button(
                "triage-audit-replay",
                "Replay triage",
                ButtonKind::Plain,
                ButtonHeight::Small,
                ButtonState::Ready,
                cx,
            )
            .debug_selector(|| "triage-audit-replay".into())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_replay(cx))),
        );
        if closable {
            actions = actions.child(
                ui::button(
                    "triage-inspector-close",
                    "Close",
                    ButtonKind::Plain,
                    ButtonHeight::Small,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector(|| "triage-inspector-close".into())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AuditEvent::Close))),
            );
        }
        let head = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .child(text(12., 600, theme.muted_foreground, "Triage decision"))
            .child(actions);
        v_flex()
            .w_full()
            .gap(px(10.))
            .pt(px(8.))
            .debug_selector(|| "event-triage-inspector".into())
            .child(head)
            .child(self.render_audit_body(cx))
            .children(self.replay.clone())
            .into_any_element()
    }
}

fn fact_row(first: bool, label: &'static str, value: AnyElement, cx: &App) -> gpui::Div {
    h_flex()
        .w_full()
        .min_h(px(36.))
        .px(px(14.))
        .py(px(6.))
        .gap(px(12.))
        .items_center()
        .when(!first, |d| d.border_t_1().border_color(cx.theme().border))
        .child(
            text(12., 500, cx.theme().muted_foreground, label)
                .w(px(96.))
                .flex_none(),
        )
        .child(div().flex_1().min_w_0().child(value))
}

impl Render for EventTriageInspector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.mode {
            AuditMode::Card => self.render_card(cx),
            AuditMode::Inspector { closable } => self.render_inspector(closable, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use armageddon_proto::local_api::wire::Response;
    use gpui::{Entity, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::api::fake::FakeDaemon;
    use crate::api::store::{Config, StoreHandle};

    async fn wait_for<T: 'static>(
        entity: &Entity<T>,
        cx: &mut TestAppContext,
        done: impl Fn(&T) -> bool,
    ) {
        let (tx, rx) = flume::unbounded();
        let _obs = cx.update(|cx| {
            cx.observe(entity, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            if entity.read_with(cx, |e, _| done(e)) {
                return;
            }
            let _ = rx.recv_async().await;
        }
    }

    async fn live_store(dir: &std::path::Path, cx: &mut TestAppContext) -> Entity<Store> {
        let sock = dir.join("api.sock");
        cx.executor().allow_parking();
        let store = cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            crate::keys::bind(cx);
            cx.set_global(Clock::Fixed("2026-12-15T11:25:00Z".parse().unwrap()));
            let store = cx.new(|cx| {
                Store::live(
                    Config {
                        socket: Ok(sock),
                        cache: None,
                        backoff: vec![std::time::Duration::from_millis(10)],
                        start_patience: std::time::Duration::from_secs(1),
                        starter: std::sync::Arc::new(|| Ok(0)),
                        binary: None,
                    },
                    cx,
                )
            });
            cx.set_global(StoreHandle(store.clone()));
            store
        });
        wait_for(&store, cx, |s| s.client().live()).await;
        store
    }

    fn mount(
        view: Entity<EventTriageInspector>,
        cx: &mut TestAppContext,
    ) -> &mut VisualTestContext {
        let (_, vcx) = cx.add_window_view(|window, cx| gpui_component::Root::new(view, window, cx));
        vcx.simulate_resize(size(px(900.), px(700.)));
        vcx.run_until_parked();
        vcx
    }

    #[gpui::test]
    async fn inspector_fetches_triage_detail_opens_run_and_dismisses(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let _store = live_store(dir.path(), cx).await;

        let event = NeedsYouEvent {
            bridge: "source-a".parse().unwrap(),
            event_id: "source-a:msg:1".parse().unwrap(),
            event_revision: 1,
            occurred_at: "2026-12-15T09:21:00Z".parse().unwrap(),
            triaged_at: "2026-12-15T09:21:45Z".parse().unwrap(),
            subject: "source-a:msg:1".parse().unwrap(),
            title: "Direct question".into(),
            summary: "Can you check this before release?".into(),
            workstream: None,
            reason: "Needs direct attention".into(),
            playbook: None,
            runs: Vec::new(),
        };

        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let inspector = cx.update(|cx| {
            let v = cx.new(|cx| EventTriageInspector::for_inbox(event, cx));
            cx.subscribe(&v, move |_, act: &AuditEvent, _| {
                seen.borrow_mut().push(act.clone());
            })
            .detach();
            v
        });

        wait_for(&inspector, cx, |i| matches!(i.state, LoadState::Loaded(_))).await;
        let vcx = mount(inspector.clone(), cx);
        assert!(daemon.wait_for("events.triage", 1));

        assert!(vcx.debug_bounds("triage-audit-decision").is_some());
        assert!(vcx.debug_bounds("triage-audit-reason").is_some());
        assert!(vcx.debug_bounds("triage-audit-runs").is_some());

        // Clicking a started run emits OpenSession with the session id from events.triage.
        let run_at = vcx.debug_bounds("triage-run-0").unwrap().center();
        vcx.simulate_click(run_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(
            events
                .borrow()
                .iter()
                .any(|e| matches!(e, AuditEvent::OpenSession(_))),
            "expected clicking run row to emit OpenSession"
        );

        // Clicking Replay triage opens ReplayPanel and fires triage.replay.
        let replay_at = vcx.debug_bounds("triage-audit-replay").unwrap().center();
        vcx.simulate_click(replay_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(daemon.wait_for("triage.replay", 1));
        assert!(vcx.debug_bounds("replay-panel").is_some());

        // Clicking Dismiss calls triage.dismiss_event.
        let dismiss_at = vcx.debug_bounds("event-dismiss").unwrap().center();
        vcx.simulate_click(dismiss_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(daemon.wait_for("triage.dismiss_event", 1));
    }

    #[gpui::test]
    async fn inspector_renders_empty_state_when_event_not_triaged(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let empty = EventTriageDetail {
            event: None,
            decisions: Vec::new(),
            runs: Vec::new(),
        };
        daemon.answer_with("events.triage", Response::ok(0, &empty).unwrap());
        let _store = live_store(dir.path(), cx).await;

        let inspector = cx.update(|cx| {
            cx.new(|cx| {
                EventTriageInspector::for_event(
                    "source-a".parse().unwrap(),
                    "source-a:msg:history".parse().unwrap(),
                    true,
                    cx,
                )
            })
        });
        wait_for(&inspector, cx, |i| matches!(i.state, LoadState::Loaded(_))).await;
        let vcx = mount(inspector, cx);
        assert!(daemon.wait_for("events.triage", 1));
        assert!(vcx.debug_bounds("triage-audit-empty").is_some());
        assert!(vcx.debug_bounds("triage-audit-decision").is_none());
    }
}
