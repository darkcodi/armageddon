//! Event Triage Replay UI (Proposal §9): dry-run by default with side-by-side Old vs New
//! decision diff, `At that time` / `Now` context toggle, `Run for real`, clickable executed runs,
//! and a direct link to Settings → Playbooks.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::triage::{
    EventRef, EventTriage, ReplayComparison, ReplayContext, ReplaySelection, ReplayTriage,
    ReplayTriageResult, WorkstreamDecision,
};
use armageddon_proto::local_api::{Method, SessionId};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use crate::agents::words as agent_words;
use crate::api::store::Store;
use crate::clock::Clock;
use crate::identity;
use crate::inbox::look::cut;
use crate::inbox::triage_audit::{outcome_label, workstream_title};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, icon, text};

/// Quick time-range presets for range-based triage replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangePreset {
    LastHour,
    Last6Hours,
    Last24Hours,
}

impl RangePreset {
    pub const ALL: [Self; 3] = [Self::LastHour, Self::Last6Hours, Self::Last24Hours];

    pub fn label(self) -> &'static str {
        match self {
            Self::LastHour => "Last hour",
            Self::Last6Hours => "Last 6 hours",
            Self::Last24Hours => "Last 24 hours",
        }
    }

    pub fn seconds(self) -> i64 {
        match self {
            Self::LastHour => 3_600,
            Self::Last6Hours => 6 * 3_600,
            Self::Last24Hours => 24 * 3_600,
        }
    }
}

/// Actions raised by [`ReplayPanel`] for its host view to route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayEvent {
    OpenSession(SessionId),
    Close,
}

impl EventEmitter<ReplayEvent> for ReplayPanel {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetMode {
    Events,
    Range(RangePreset),
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Running,
    Loaded(ReplayTriageResult),
    Error(String),
}

pub struct ReplayPanel {
    events: Vec<EventRef>,
    mode: TargetMode,
    allow_range: bool,
    bridge_filter: Option<BridgeId>,
    context: ReplayContext,
    phase: Phase,
    running_real: bool,
    _task: Option<Task<()>>,
}

/// Formats micro-dollars compactly (`$0.0012` for sub-cent, `$0.15` for cents+).
pub fn format_cost_micros(cost_micros: u64) -> String {
    const DOLLAR: u64 = 1_000_000;
    let whole = cost_micros / DOLLAR;
    let frac = cost_micros % DOLLAR;
    let digits = format!("{frac:06}");
    let trimmed = digits.trim_end_matches('0');
    if trimmed.len() <= 2 {
        format!("${whole}.{trimmed:0<2}")
    } else {
        format!("${whole}.{trimmed}")
    }
}

impl ReplayPanel {
    /// Replay one or more specific events (dry-run by default).
    pub fn for_events(events: Vec<EventRef>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            events,
            mode: TargetMode::Events,
            allow_range: false,
            bridge_filter: None,
            context: ReplayContext::AtThatTime,
            phase: Phase::Running,
            running_real: false,
            _task: None,
        };
        this.run(true, cx);
        this
    }

    /// Replay a time range (dry-run by default).
    pub fn for_range(
        preset: RangePreset,
        bridge_filter: Option<BridgeId>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            events: Vec::new(),
            mode: TargetMode::Range(preset),
            allow_range: true,
            bridge_filter,
            context: ReplayContext::AtThatTime,
            phase: Phase::Running,
            running_real: false,
            _task: None,
        };
        this.run(true, cx);
        this
    }

    /// Replay from a workstream timeline: offers replaying the visible events or switching to
    /// time-range presets (`Last hour`, `Last 6 hours`, `Last 24 hours`).
    pub fn for_workstream(events: Vec<EventRef>, cx: &mut Context<Self>) -> Self {
        let mode = if events.is_empty() {
            TargetMode::Range(RangePreset::Last6Hours)
        } else {
            TargetMode::Events
        };
        let mut this = Self {
            events,
            mode,
            allow_range: true,
            bridge_filter: None,
            context: ReplayContext::AtThatTime,
            phase: Phase::Running,
            running_real: false,
            _task: None,
        };
        this.run(true, cx);
        this
    }

    fn build_selection(&self, cx: &App) -> ReplaySelection {
        match self.mode {
            TargetMode::Events => ReplaySelection::Events {
                events: self.events.clone(),
            },
            TargetMode::Range(preset) => {
                let now = Clock::current(cx);
                let from = now
                    .checked_sub(jiff::Span::new().seconds(preset.seconds()))
                    .unwrap_or(now);
                ReplaySelection::Range {
                    from: from.into(),
                    to: now.into(),
                    bridge: self.bridge_filter.clone(),
                    limit: None,
                }
            }
        }
    }

    fn run(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.phase = Phase::Error("Armageddon isn’t running.".into());
            return;
        };
        let req = ReplayTriage {
            selection: self.build_selection(cx),
            context: self.context,
            dry_run,
        };
        if let Err(problems) = req.check() {
            let msg = problems
                .into_iter()
                .next()
                .map_or_else(|| "Nothing selected to replay.".into(), |p| p.message);
            self.phase = Phase::Error(msg);
            cx.notify();
            return;
        }
        self.phase = Phase::Running;
        self.running_real = !dry_run;
        let call = store.update(cx, |s, _| s.call(&req));
        self._task = Some(cx.spawn(async move |this, cx| {
            let reply = call.await;
            let _ = this.update(cx, |this, cx| {
                this.running_real = false;
                this.phase = match reply {
                    Ok(result) => Phase::Loaded(result),
                    Err(e) => Phase::Error(crate::api::words::call_error(&e).into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_context(&mut self, context: ReplayContext, cx: &mut Context<Self>) {
        if self.context == context {
            return;
        }
        self.context = context;
        self.run(true, cx);
    }

    fn set_mode(&mut self, mode: TargetMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.run(true, cx);
    }

    fn cycle_bridge(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<BridgeId> = Store::global(cx)
            .map(|s| s.read(cx).bridges().iter().map(|b| b.id.clone()).collect())
            .unwrap_or_default();
        self.bridge_filter = match &self.bridge_filter {
            None => ids.first().cloned(),
            Some(current) => ids
                .iter()
                .position(|id| id == current)
                .and_then(|ix| ids.get(ix + 1))
                .cloned(),
        };
        self.run(true, cx);
    }

    fn render_decision_col(
        &self,
        heading: &'static str,
        decision: Option<&EventTriage>,
        selector: String,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let mut col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .rounded(px(8.))
            .bg(theme.background)
            .p(px(10.))
            .debug_selector(move || selector)
            .child(text(11., 600, states.foreground_subtle.0, heading));

        let Some(d) = decision else {
            return col.child(text(12., 400, theme.muted_foreground, "Not triaged"));
        };

        let playbook = d
            .playbook
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(agent_words::visible)
            .unwrap_or_else(|| "None".into());
        let ws = match &d.workstream {
            WorkstreamDecision::None => "None".to_owned(),
            WorkstreamDecision::Linked { workstream } => {
                let name =
                    workstream_title(workstream, cx).unwrap_or_else(|| workstream.to_string());
                format!("Linked · {name}")
            }
            WorkstreamDecision::Created { workstream } => {
                let name =
                    workstream_title(workstream, cx).unwrap_or_else(|| workstream.to_string());
                format!("Created · {name}")
            }
        };

        let needs_el = if d.needs_you {
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(ui::dot(states.needs_you.solid.0))
                .child(text(12., 500, states.needs_you.foreground.0, "Needs you"))
                .into_any_element()
        } else {
            text(12., 400, theme.muted_foreground, "Quiet").into_any_element()
        };

        col = col
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(text(12., 500, theme.foreground, outcome_label(&d.outcome)))
                    .child(text(12., 400, theme.muted_foreground, "·"))
                    .child(needs_el),
            )
            .child(kv("Playbook", playbook, cx))
            .child(kv("Workstream", ws, cx));

        let reason = agent_words::visible(&d.reason);
        if !reason.is_empty() {
            col = col.child(text(12., 400, theme.muted_foreground, reason).mt(px(2.)));
        }
        col
    }

    fn render_comparison(
        &self,
        index: usize,
        item: &ReplayComparison,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let now = Clock::current(cx);
        let tz = TimeZone::system();
        let source = Store::global(cx).map_or_else(
            || identity::source_display_name(item.bridge.as_str()),
            |s| identity::display_name_for(&item.bridge, s.read(cx).bridges()),
        );
        let when = crate::clock::when(item.occurred_at.into(), now, &tz);
        let status_label = if item.changed { "Changed" } else { "Unchanged" };
        let status_color = if item.changed {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let status_weight: u16 = if item.changed { 600 } else { 400 };

        v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(states.surface.0)
            .p(px(12.))
            .gap(px(8.))
            .debug_selector(move || format!("replay-item-{index}"))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        cut(
                            13.,
                            500,
                            theme.foreground,
                            agent_words::visible(&item.event_title),
                        )
                        .flex_1(),
                    )
                    .child(text(
                        12.,
                        400,
                        theme.muted_foreground,
                        format!("{source} · {when}"),
                    ))
                    .child(
                        text(12., status_weight, status_color, status_label).debug_selector(
                            move || {
                                if item.changed {
                                    format!("replay-changed-{index}")
                                } else {
                                    format!("replay-unchanged-{index}")
                                }
                            },
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(self.render_decision_col(
                        "Before",
                        item.old.as_ref(),
                        format!("replay-old-{index}"),
                        cx,
                    ))
                    .child(self.render_decision_col(
                        "After",
                        Some(&item.new),
                        format!("replay-new-{index}"),
                        cx,
                    )),
            )
    }

    fn render_executed_runs(&self, runs: &[SessionId], cx: &Context<Self>) -> Option<gpui::Div> {
        if runs.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let states = States::current(cx);
        let mut list = v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(states.surface.0)
            .debug_selector(|| "replay-runs".into());

        for (i, id) in runs.iter().enumerate() {
            let session_id = id.clone();
            let label = id.to_string();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("replay-run-{id}")))
                    .debug_selector(move || format!("replay-run-{i}"))
                    .w_full()
                    .min_h(px(40.))
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .cursor_pointer()
                    .when(i > 0, |d| d.border_t_1().border_color(theme.border))
                    .hover(|s| s.bg(theme.list_hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ReplayEvent::OpenSession(session_id.clone()));
                    }))
                    .child(icon("square-terminal", 14, theme.muted_foreground))
                    .child(cut(13., 500, theme.foreground, label).flex_1())
                    .child(icon("chevron-right", 14, theme.muted_foreground)),
            );
        }

        Some(
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(text(12., 600, theme.foreground, "Started runs"))
                .child(list),
        )
    }

    fn render_controls(&self, cx: &Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let busy = matches!(self.phase, Phase::Running);
        let btn_state = if busy {
            ButtonState::Disabled
        } else {
            ButtonState::Ready
        };

        let ctx_btn = |id: &'static str, label: &'static str, ctx: ReplayContext| {
            let active = self.context == ctx;
            div()
                .rounded(px(6.))
                .when(active, |d| d.bg(theme.background))
                .child(
                    ui::button(
                        id,
                        label,
                        if active {
                            ButtonKind::PlainForeground
                        } else {
                            ButtonKind::Plain
                        },
                        ButtonHeight::Small,
                        btn_state,
                        cx,
                    )
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_context(ctx, cx))),
                )
        };

        let ctx_toggle = h_flex()
            .rounded(px(8.))
            .bg(theme.secondary)
            .p(px(2.))
            .child(ctx_btn(
                "replay-ctx-at-that-time",
                "At that time",
                ReplayContext::AtThatTime,
            ))
            .child(ctx_btn("replay-ctx-now", "Now", ReplayContext::Now));

        let mut bar = h_flex().w_full().flex_wrap().gap(px(8.)).items_center();
        bar = bar.child(ctx_toggle);

        if self.allow_range {
            let mut range_bar = h_flex().rounded(px(8.)).bg(theme.secondary).p(px(2.));
            if !self.events.is_empty() {
                let active = self.mode == TargetMode::Events;
                range_bar = range_bar.child(
                    div()
                        .rounded(px(6.))
                        .when(active, |d| d.bg(theme.background))
                        .child(
                            ui::button(
                                "replay-mode-events",
                                format!("Shown ({})", self.events.len()),
                                if active {
                                    ButtonKind::PlainForeground
                                } else {
                                    ButtonKind::Plain
                                },
                                ButtonHeight::Small,
                                btn_state,
                                cx,
                            )
                            .debug_selector(|| "replay-mode-events".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_mode(TargetMode::Events, cx);
                            })),
                        ),
                );
            }
            for preset in RangePreset::ALL {
                let active = self.mode == TargetMode::Range(preset);
                let id = match preset {
                    RangePreset::LastHour => "replay-range-1h",
                    RangePreset::Last6Hours => "replay-range-6h",
                    RangePreset::Last24Hours => "replay-range-24h",
                };
                range_bar = range_bar.child(
                    div()
                        .rounded(px(6.))
                        .when(active, |d| d.bg(theme.background))
                        .child(
                            ui::button(
                                id,
                                preset.label(),
                                if active {
                                    ButtonKind::PlainForeground
                                } else {
                                    ButtonKind::Plain
                                },
                                ButtonHeight::Small,
                                btn_state,
                                cx,
                            )
                            .debug_selector(move || id.into())
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.set_mode(TargetMode::Range(preset), cx);
                                },
                            )),
                        ),
                );
            }
            bar = bar.child(range_bar);

            if matches!(self.mode, TargetMode::Range(_)) {
                let bridge_label = match &self.bridge_filter {
                    None => "All bridges".to_owned(),
                    Some(id) => Store::global(cx).map_or_else(
                        || identity::source_display_name(id.as_str()),
                        |s| identity::display_name_for(id, s.read(cx).bridges()),
                    ),
                };
                bar = bar.child(
                    ui::button(
                        "replay-bridge-filter",
                        bridge_label,
                        ButtonKind::Secondary,
                        ButtonHeight::Small,
                        btn_state,
                        cx,
                    )
                    .debug_selector(|| "replay-bridge-filter".into())
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_bridge(cx))),
                );
            }
        }

        bar
    }
}

fn kv(label: &'static str, value: String, cx: &App) -> AnyElement {
    h_flex()
        .gap(px(6.))
        .items_baseline()
        .child(text(12., 500, cx.theme().muted_foreground, label).flex_none())
        .child(cut(12., 400, cx.theme().foreground, value).flex_1())
        .into_any_element()
}

impl Render for ReplayPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let busy = matches!(self.phase, Phase::Running);
        let can_replay =
            Store::global(cx).is_some_and(|s| s.read(cx).can(Method::TriageReplay.capability()));

        let header = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .gap(px(8.))
            .child(text(14., 600, theme.foreground, "Replay triage"))
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        ui::button(
                            "replay-edit-playbooks",
                            "Edit playbooks",
                            ButtonKind::Link,
                            ButtonHeight::Small,
                            ButtonState::Ready,
                            cx,
                        )
                        .debug_selector(|| "replay-edit-playbooks".into())
                        .on_click(|_, _, cx| {
                            crate::app::open_settings(
                                Some(crate::settings_window::Page::Playbooks),
                                cx,
                            );
                        }),
                    )
                    .child(
                        ui::button(
                            "replay-close",
                            "Close",
                            ButtonKind::Plain,
                            ButtonHeight::Small,
                            ButtonState::Ready,
                            cx,
                        )
                        .debug_selector(|| "replay-close".into())
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ReplayEvent::Close))),
                    ),
            );

        let mut body = v_flex().w_full().gap(px(10.));
        match &self.phase {
            Phase::Running => {
                body = body.child(
                    text(
                        13.,
                        400,
                        theme.muted_foreground,
                        if self.running_real {
                            "Running replay for real…"
                        } else {
                            "Running dry-run replay…"
                        },
                    )
                    .debug_selector(|| "replay-loading".into()),
                );
            }
            Phase::Error(msg) => {
                body = body.child(
                    text(13., 400, states.failed.foreground.0, msg.clone())
                        .debug_selector(|| "replay-error".into()),
                );
            }
            Phase::Loaded(result) => {
                let changed = result.items.iter().filter(|i| i.changed).count();
                let mode_word = if result.dry_run {
                    "Dry run"
                } else {
                    "Executed"
                };
                let count_word = if result.items.len() == 1 {
                    "1 event".to_owned()
                } else {
                    format!("{} events", result.items.len())
                };
                let mut summary = format!("{mode_word} · {count_word} · {changed} changed");
                if result.cost_micros > 0 {
                    summary.push_str(&format!(" · {}", format_cost_micros(result.cost_micros)));
                }
                body = body.child(
                    text(12., 400, theme.muted_foreground, summary)
                        .debug_selector(|| "replay-summary".into()),
                );
                if result.items.is_empty() {
                    body = body.child(
                        text(
                            13.,
                            400,
                            theme.muted_foreground,
                            "No events matched this selection",
                        )
                        .debug_selector(|| "replay-empty".into()),
                    );
                } else {
                    for (i, item) in result.items.iter().enumerate() {
                        body = body.child(self.render_comparison(i, item, cx));
                    }
                }
                if !result.dry_run {
                    body = body.children(self.render_executed_runs(&result.executed_runs, cx));
                }
            }
        }

        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(8.))
            .child(
                ui::button(
                    "replay-dry-run",
                    "Re-run dry run",
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    if busy || !can_replay {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .debug_selector(|| "replay-dry-run".into())
                .on_click(cx.listener(|this, _, _, cx| this.run(true, cx))),
            )
            .child(
                ui::button(
                    "replay-run-real",
                    "Run for real",
                    ButtonKind::Primary,
                    ButtonHeight::Regular,
                    if self.running_real {
                        ButtonState::Busy
                    } else if busy || !can_replay {
                        ButtonState::Disabled
                    } else {
                        ButtonState::Ready
                    },
                    cx,
                )
                .debug_selector(|| "replay-run-real".into())
                .on_click(cx.listener(|this, _, _, cx| this.run(false, cx))),
            );

        v_flex()
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(14.))
            .gap(px(12.))
            .debug_selector(|| "replay-panel".into())
            .child(header)
            .child(self.render_controls(cx))
            .child(body)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use armageddon_proto::local_api::wire::Response;
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, size};
    use serde_json::json;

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

    fn mount(view: Entity<ReplayPanel>, cx: &mut TestAppContext) -> &mut VisualTestContext {
        let (_, vcx) = cx.add_window_view(|window, cx| gpui_component::Root::new(view, window, cx));
        vcx.simulate_resize(size(px(960.), px(800.)));
        vcx.run_until_parked();
        vcx
    }

    #[test]
    fn cost_micros_formats_sub_cent_and_dollar_values() {
        assert_eq!(format_cost_micros(1_200), "$0.0012");
        assert_eq!(format_cost_micros(10_000), "$0.01");
        assert_eq!(format_cost_micros(1_250_000), "$1.25");
    }

    #[gpui::test]
    async fn replay_panel_runs_dry_run_toggles_context_and_runs_for_real(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let real_session = "ses_01JFN0000000000000REPLAY01";
        daemon.handle("triage.replay", move |req| {
            let dry_run = req.params["dry_run"].as_bool().unwrap_or(true);
            let mut result = json!({
                "items": [{
                    "bridge": "source-a",
                    "event_id": "source-a:msg:1",
                    "event_title": "Release question",
                    "occurred_at": "2026-12-15T09:21:00Z",
                    "old": {
                        "at": "2026-12-15T09:21:45Z",
                        "bridge": "source-a",
                        "event_id": "source-a:msg:1",
                        "event_revision": 1,
                        "outcome": { "kind": "skipped", "reason": "no matching playbook" },
                        "workstream": { "kind": "none" },
                        "reason": "No matching playbook."
                    },
                    "new": {
                        "at": "2026-12-15T11:24:00Z",
                        "bridge": "source-a",
                        "event_id": "source-a:msg:1",
                        "event_revision": 1,
                        "outcome": { "kind": "decided" },
                        "playbook": "reply",
                        "workstream": { "kind": "none" },
                        "needs_you": true,
                        "reason": "Matches Reply drafting playbook."
                    },
                    "changed": true
                }],
                "dry_run": dry_run,
                "cost_micros": 1200
            });
            if !dry_run {
                result["executed_runs"] = json!([real_session]);
            }
            Some((Response::ok(req.id, &result).ok()?, vec![]))
        });

        let _store = live_store(dir.path(), cx).await;
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let panel = cx.update(|cx| {
            let v = cx.new(|cx| {
                ReplayPanel::for_events(
                    vec![EventRef {
                        bridge: "source-a".parse().unwrap(),
                        id: "source-a:msg:1".parse().unwrap(),
                    }],
                    cx,
                )
            });
            cx.subscribe(&v, move |_, act: &ReplayEvent, _| {
                seen.borrow_mut().push(act.clone());
            })
            .detach();
            v
        });

        // 1. Dry-run fires automatically with context = at_that_time and dry_run = true.
        wait_for(&panel, cx, |p| matches!(p.phase, Phase::Loaded(_))).await;
        let vcx = mount(panel.clone(), cx);
        assert!(daemon.wait_for("triage.replay", 1));
        assert!(vcx.debug_bounds("replay-summary").is_some());
        assert!(vcx.debug_bounds("replay-old-0").is_some());
        assert!(vcx.debug_bounds("replay-new-0").is_some());
        assert!(vcx.debug_bounds("replay-changed-0").is_some());

        let first = daemon
            .received()
            .into_iter()
            .find(|r| r.method == "triage.replay")
            .unwrap();
        assert_eq!(first.params["context"], json!("at_that_time"));
        assert_eq!(first.params["dry_run"], json!(true));

        // 2. Switching context to "Now" re-runs dry-run with context = now.
        let now_at = vcx.debug_bounds("replay-ctx-now").unwrap().center();
        vcx.simulate_click(now_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(daemon.wait_for("triage.replay", 2));
        let second = daemon
            .received()
            .into_iter()
            .filter(|r| r.method == "triage.replay")
            .nth(1)
            .unwrap();
        assert_eq!(second.params["context"], json!("now"));
        assert_eq!(second.params["dry_run"], json!(true));

        // Wait for second dry-run response to settle so Run for real is enabled.
        for _ in 0..50 {
            if panel.read_with(vcx, |p, _| matches!(p.phase, Phase::Loaded(_))) {
                break;
            }
            vcx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 3. Clicking "Run for real" sends dry_run = false and renders clickable executed runs.
        let real_at = vcx.debug_bounds("replay-run-real").unwrap().center();
        vcx.simulate_click(real_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(daemon.wait_for("triage.replay", 3));
        let third = daemon
            .received()
            .into_iter()
            .filter(|r| r.method == "triage.replay")
            .nth(2)
            .unwrap();
        assert_eq!(third.params["dry_run"], json!(false));

        for _ in 0..50 {
            vcx.run_until_parked();
            if vcx.debug_bounds("replay-run-0").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let run_at = vcx.debug_bounds("replay-run-0").unwrap().center();
        vcx.simulate_click(run_at, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(
            events
                .borrow()
                .iter()
                .any(|e| matches!(e, ReplayEvent::OpenSession(id) if id.as_str() == real_session)),
            "clicking executed run must emit OpenSession"
        );
    }
}
