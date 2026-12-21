//! Per-workstream tool & MCP override popover, triggered from the workstream header's `Tools` chip.

use std::collections::BTreeMap;

use armageddon_proto::local_api::tools::{
    ConfigurableTool, DiscoveredMcpServer, GetWorkstreamTools, SetWorkstreamTools, ToolMode,
    ToolPolicyOverride, WorkstreamTools,
};
use armageddon_proto::local_api::{Capability, WorkstreamId};
use gpui::{
    App, Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::api::{store::Store, words::call_error};
use crate::settings_window::tools::{builtin_meta, mode_label};
use crate::theme::States;
use crate::ui::{ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, text};

/// Emitted when per-workstream tool overrides change so the header and split view refresh.
pub(crate) struct ToolsChanged;

/// Summary label for the workstream header `Tools` chip.
pub(crate) fn tools_summary(override_count: u32) -> String {
    if override_count == 0 {
        "Tools".to_owned()
    } else {
        format!("Tools · {override_count}")
    }
}

/// Applies a 4-state choice (`None` = inherit global default, `Some(mode)` = explicit override)
/// to a built-in tool override set.
pub(crate) fn apply_builtin_override(
    overrides: &mut ToolPolicyOverride,
    tool: ConfigurableTool,
    choice: Option<ToolMode>,
) {
    overrides.set_builtin(tool, choice);
}

/// Applies a 4-state choice (`None` = inherit global default, `Some(mode)` = explicit override)
/// to an MCP server override set.
pub(crate) fn apply_mcp_override(
    overrides: &mut ToolPolicyOverride,
    server: &str,
    choice: Option<ToolMode>,
) {
    overrides.set_mcp(server.to_owned(), choice);
}

/// Sorted union of discovered MCP servers, globally configured MCPs, and workstream overrides.
pub(crate) fn workstream_mcp_names(
    data: &WorkstreamTools,
) -> Vec<(String, Option<&DiscoveredMcpServer>)> {
    let mut rows: BTreeMap<String, Option<&DiscoveredMcpServer>> = BTreeMap::new();
    for srv in &data.discovered_mcps {
        rows.insert(srv.name.clone(), Some(srv));
    }
    for entry in &data.global.mcps {
        rows.entry(entry.server.clone()).or_insert(None);
    }
    for entry in &data.overrides.mcps {
        rows.entry(entry.server.clone()).or_insert(None);
    }
    rows.into_iter().collect()
}

pub(crate) struct ToolsPanel {
    workstream_id: WorkstreamId,
    data: Option<WorkstreamTools>,
    scroll: ScrollHandle,
    loading: bool,
    busy: bool,
    error: Option<String>,
}

impl EventEmitter<ToolsChanged> for ToolsPanel {}

impl ToolsPanel {
    pub(crate) fn new(workstream_id: WorkstreamId, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            workstream_id,
            data: None,
            scroll: ScrollHandle::new(),
            loading: false,
            busy: false,
            error: None,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            return;
        };
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let params = GetWorkstreamTools {
            id: self.workstream_id.clone(),
        };
        let fut = store.update(cx, |s, _| s.get_workstream_tools(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(data) => {
                        this.data = Some(data);
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(call_error(&e).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, next: ToolPolicyOverride, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.error = Some("Daemon connection unavailable.".into());
            cx.notify();
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let params = SetWorkstreamTools {
            id: self.workstream_id.clone(),
            overrides: next.normalized(),
        };
        let fut = store.update(cx, |s, _| s.set_workstream_tools(&params));
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(data) => {
                        this.data = Some(data);
                        this.error = None;
                        cx.emit(ToolsChanged);
                    }
                    Err(e) => {
                        this.error = Some(call_error(&e).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn pick_builtin(
        &mut self,
        tool: ConfigurableTool,
        choice: Option<ToolMode>,
        cx: &mut Context<Self>,
    ) {
        let Some(data) = &self.data else {
            return;
        };
        if data.overrides.builtin_override(tool) == choice {
            return;
        }
        let mut next = data.overrides.clone();
        apply_builtin_override(&mut next, tool, choice);
        self.save(next, cx);
    }

    fn pick_mcp(&mut self, server: &str, choice: Option<ToolMode>, cx: &mut Context<Self>) {
        let Some(data) = &self.data else {
            return;
        };
        if data.overrides.mcp_override(server) == choice {
            return;
        }
        let mut next = data.overrides.clone();
        apply_mcp_override(&mut next, server, choice);
        self.save(next, cx);
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        let Some(data) = &self.data else {
            return;
        };
        if data.overrides.is_empty() {
            return;
        }
        self.save(ToolPolicyOverride::default(), cx);
    }
}

fn override_segment(
    id_prefix: &str,
    current: Option<ToolMode>,
    disabled: bool,
    on_pick: impl Fn(Option<ToolMode>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let on_pick = std::rc::Rc::new(on_pick);
    let choices: [(Option<ToolMode>, &'static str, &'static str); 4] = [
        (None, "Default", "default"),
        (Some(ToolMode::Off), "Off", "off"),
        (Some(ToolMode::Ask), "Ask", "ask"),
        (Some(ToolMode::Allow), "Allow", "allow"),
    ];
    h_flex()
        .p(px(2.))
        .gap(px(1.))
        .rounded(px(6.))
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .flex_none()
        .children(choices.into_iter().map(|(choice, label, slug)| {
            let active = choice == current;
            let on_pick = on_pick.clone();
            let id = SharedString::from(format!("{id_prefix}-{slug}"));
            h_flex()
                .id(id.clone())
                .debug_selector(move || id.to_string())
                .h(px(22.))
                .px(px(7.))
                .rounded(px(4.))
                .justify_center()
                .items_center()
                .when(active, |el| {
                    el.bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                })
                .when(!active && !disabled, |el| el.hover(|s| s.bg(theme.accent)))
                .when(!disabled, |el| el.cursor_pointer())
                .when(disabled, |el| el.opacity(0.55))
                .child(text(
                    11.,
                    if active { 500 } else { 400 },
                    if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                    label,
                ))
                .when(!disabled, |el| {
                    el.on_click(move |_, window, cx| on_pick(choice, window, cx))
                })
        }))
}

impl Render for ToolsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let can_decide = Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Decide));
        let disabled = !can_decide || self.busy;
        let override_count = self
            .data
            .as_ref()
            .map_or(0, |d| d.overrides.override_count());

        let mut panel = v_flex()
            .id("ws-tools-popover")
            .debug_selector(|| "ws-tools-popover".into())
            .w(px(432.))
            .p(px(14.))
            .gap(px(10.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .shadow_lg()
            .occlude()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(text(13., 600, theme.foreground, "Tools & MCP overrides"))
                    .child(if can_decide && override_count > 0 {
                        button(
                            "ws-tools-reset",
                            "Reset all",
                            ButtonKind::Secondary,
                            ButtonHeight::Small,
                            if self.busy {
                                ButtonState::Busy
                            } else {
                                ButtonState::Ready
                            },
                            cx,
                        )
                        .debug_selector(|| "ws-tools-reset".into())
                        .on_click(cx.listener(|this, _, _, cx| this.reset(cx)))
                        .into_any_element()
                    } else {
                        text(
                            12.,
                            400,
                            theme.muted_foreground,
                            if override_count == 0 {
                                "Using defaults".to_owned()
                            } else {
                                format!("{override_count} overridden")
                            },
                        )
                        .into_any_element()
                    }),
            )
            .child(text(
                12.,
                400,
                theme.muted_foreground,
                "Override global Settings → Tools for this workstream’s Lead and subagents.",
            ));

        if let Some(data) = &self.data {
            let mcp_rows: Vec<(String, ToolMode, Option<ToolMode>, bool)> =
                workstream_mcp_names(data)
                    .into_iter()
                    .map(|(server, info)| {
                        let default_mode = data.global.mcp_mode(&server);
                        let ov = data.overrides.mcp_override(&server);
                        (server, default_mode, ov, info.is_some())
                    })
                    .collect();

            let mut list = v_flex().gap(px(6.));
            list = list.child(text(11., 600, theme.muted_foreground, "BUILT-IN TOOLS"));
            for tool in ConfigurableTool::ALL {
                let (name, _) = builtin_meta(tool);
                let default_mode = data.global.builtin_mode(tool);
                let current = data.overrides.builtin_override(tool);
                let entity = cx.entity().downgrade();
                let control = override_segment(
                    &format!("ws-tool-{}", tool.as_str()),
                    current,
                    disabled,
                    move |choice, _, cx| {
                        let _ = entity.update(cx, |this, cx| this.pick_builtin(tool, choice, cx));
                    },
                    cx,
                );
                list = list.child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap(px(8.))
                        .py(px(3.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(text(12., 500, theme.foreground, name))
                                .child(text(
                                    11.,
                                    400,
                                    theme.muted_foreground,
                                    format!("Default: {}", mode_label(default_mode)),
                                )),
                        )
                        .child(control),
                );
            }

            if !mcp_rows.is_empty() {
                list = list.child(
                    div()
                        .pt(px(6.))
                        .border_t_1()
                        .border_color(theme.border)
                        .child(text(11., 600, theme.muted_foreground, "MCP SERVERS")),
                );
                for (ix, (server, default_mode, current, present)) in
                    mcp_rows.into_iter().enumerate()
                {
                    let display = crate::agents::words::visible(&server);
                    let subtitle = if present {
                        format!("Default: {}", mode_label(default_mode))
                    } else {
                        format!(
                            "Default: {} · not in ~/.claude.json",
                            mode_label(default_mode)
                        )
                    };
                    let entity = cx.entity().downgrade();
                    let srv_cb = server.clone();
                    let control = override_segment(
                        &format!("ws-mcp-{ix}"),
                        current,
                        disabled,
                        move |choice, _, cx| {
                            let s = srv_cb.clone();
                            let _ = entity.update(cx, |this, cx| this.pick_mcp(&s, choice, cx));
                        },
                        cx,
                    );
                    list = list.child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap(px(8.))
                            .py(px(3.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        text(12., 500, theme.foreground, display).mono().truncate(),
                                    )
                                    .child(
                                        text(11., 400, theme.muted_foreground, subtitle).truncate(),
                                    ),
                            )
                            .child(control),
                    );
                }
            }

            panel = panel.child(
                div()
                    .id("ws-tools-scroll")
                    .max_h(px(340.))
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(list),
            );
        } else if self.loading {
            panel = panel.child(
                text(12., 400, theme.muted_foreground, "Loading tool overrides…").py(px(4.)),
            );
        }

        panel.when_some(self.error.clone(), |v, err| {
            v.child(text(12., 400, states.failed.foreground.0, err))
        })
    }
}
