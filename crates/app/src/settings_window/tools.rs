//! Settings → Tools: global defaults for optional Claude Code built-in tools (`Bash`, `Edit`,
//! `Write`, `WebSearch`, `WebFetch`) and pre-configured user-level MCP servers discovered from
//! `~/.claude.json`. The daemon supplies the policy, revision, and secret-free MCP list; only
//! Save (or ⌘S) writes changes.

use std::collections::BTreeMap;

use armageddon_proto::local_api::tools::{
    ConfigurableTool, DiscoveredMcpServer, GetToolSettings, McpTransport, PutToolSettings,
    ToolMode, ToolPolicy, ToolSettings,
};
use armageddon_proto::local_api::{ApiErrorCode, Capability};
use gpui::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::bridge_pages::{group, group_row};
use crate::api::{client::CallError, store::Store};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, text};

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Read,
    Refresh,
    Save,
}

#[derive(Default)]
pub(super) struct Tools {
    saved: Option<ToolSettings>,
    draft: ToolPolicy,
    scroll: ScrollHandle,
    online: bool,
    pending: Pending,
    conflict: bool,
    error: Option<&'static str>,
    _task: Option<Task<()>>,
}

fn can(capability: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(capability))
}

pub(crate) fn builtin_meta(tool: ConfigurableTool) -> (&'static str, &'static str) {
    match tool {
        ConfigurableTool::Bash => ("Bash", "Run shell commands inside the OS sandbox."),
        ConfigurableTool::Edit => (
            "Edit",
            "Modify existing files inside granted write folders.",
        ),
        ConfigurableTool::Write => (
            "Write",
            "Create or overwrite files inside granted write folders.",
        ),
        ConfigurableTool::WebSearch => (
            "WebSearch",
            "Search the web for documentation and current facts.",
        ),
        ConfigurableTool::WebFetch => ("WebFetch", "Fetch public web pages over HTTP(S)."),
    }
}

pub(crate) fn mode_label(mode: ToolMode) -> &'static str {
    match mode {
        ToolMode::Off => "Off",
        ToolMode::Ask => "Ask",
        ToolMode::Allow => "Allow",
    }
}

pub(crate) fn transport_label(transport: McpTransport) -> &'static str {
    match transport {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "http",
        McpTransport::Sse => "sse",
        McpTransport::Other => "mcp",
    }
}

pub(crate) fn mcp_subtitle(discovered: Option<&DiscoveredMcpServer>) -> String {
    let Some(info) = discovered else {
        return "Not in ~/.claude.json".to_owned();
    };
    let kind = transport_label(info.transport);
    let summary = crate::agents::words::visible(&info.summary);
    if summary.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind} · {summary}")
    }
}

/// Union of discovered MCPs and any saved/draft MCP names, sorted by server name.
pub(crate) fn merged_mcp_rows<'a>(
    discovered: &'a [DiscoveredMcpServer],
    saved: &ToolPolicy,
    draft: &ToolPolicy,
) -> Vec<(String, Option<&'a DiscoveredMcpServer>)> {
    let mut rows: BTreeMap<String, Option<&'a DiscoveredMcpServer>> = BTreeMap::new();
    for srv in discovered {
        rows.insert(srv.name.clone(), Some(srv));
    }
    for entry in &saved.mcps {
        rows.entry(entry.server.clone()).or_insert(None);
    }
    for entry in &draft.mcps {
        rows.entry(entry.server.clone()).or_insert(None);
    }
    rows.into_iter().collect()
}

impl Tools {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::default();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, store, window, cx| {
                let online = store.read(cx).can(Capability::Read);
                if online && !this.online {
                    this.open(window, cx);
                }
                this.online = online;
                cx.notify();
            })
            .detach();
            this.online = store.read(cx).can(Capability::Read);
            this.open(window, cx);
        }
        this
    }

    fn dirty(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|s| self.draft.normalized() != s.policy.normalized())
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty() && !self.conflict {
            self.load(Pending::Read, window, cx);
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = if self.dirty() {
            Pending::Refresh
        } else {
            Pending::Read
        };
        self.load(kind, window, cx);
    }

    fn load(&mut self, kind: Pending, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.pending != Pending::Idle || !can(Capability::Read, cx) {
            return;
        }
        let answer = store.update(cx, |s, _| s.call(&GetToolSettings {}));
        self.request(kind, answer, window, cx);
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.pending != Pending::Idle || self.conflict || !can(Capability::Decide, cx) {
            return;
        }
        let Some(saved) = &self.saved else {
            return;
        };
        let policy = self.draft.normalized();
        if policy == saved.policy.normalized() {
            return;
        }
        let put = PutToolSettings {
            revision: saved.revision,
            policy,
        };
        if put.check().is_err() {
            return;
        }
        let answer = store.update(cx, |s, _| s.call(&put));
        self.request(Pending::Save, answer, window, cx);
    }

    fn request(
        &mut self,
        kind: Pending,
        answer: impl Future<Output = Result<ToolSettings, CallError>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending = kind;
        self.error = None;
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, _, cx| {
                let was = std::mem::take(&mut this.pending);
                match answer {
                    Ok(settings) if was == Pending::Refresh => {
                        let rev_changed = this
                            .saved
                            .as_ref()
                            .is_some_and(|s| s.revision != settings.revision);
                        if let Some(saved) = this.saved.as_mut() {
                            saved.discovered_mcps = settings.discovered_mcps;
                            saved.claude_config_found = settings.claude_config_found;
                        } else {
                            this.draft = settings.policy.normalized();
                            this.saved = Some(settings);
                        }
                        if rev_changed {
                            this.conflict = true;
                        }
                    }
                    Ok(settings) => {
                        this.conflict = false;
                        this.error = None;
                        this.draft = settings.policy.normalized();
                        this.saved = Some(settings);
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => {
                        this.conflict = true;
                    }
                    Err(_) if was == Pending::Save => {
                        this.error = Some("Couldn’t confirm the save. Your edits are still here.");
                    }
                    Err(_) => {
                        this.conflict = this.saved.is_some();
                        this.error = Some("Couldn’t load tool settings.");
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set_builtin(&mut self, tool: ConfigurableTool, mode: ToolMode, cx: &mut Context<Self>) {
        self.draft.set_builtin(tool, mode);
        cx.notify();
    }

    fn set_mcp(&mut self, server: String, mode: ToolMode, cx: &mut Context<Self>) {
        self.draft.set_mcp(server, mode);
        cx.notify();
    }
}

fn mode_segment(
    id_prefix: &str,
    current: ToolMode,
    disabled: bool,
    on_pick: impl Fn(ToolMode, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let on_pick = std::rc::Rc::new(on_pick);
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(7.))
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .flex_none()
        .children(
            [ToolMode::Off, ToolMode::Ask, ToolMode::Allow]
                .into_iter()
                .map(|mode| {
                    let active = mode == current;
                    let on_pick = on_pick.clone();
                    let label = mode_label(mode);
                    let id = SharedString::from(format!("{id_prefix}-{}", mode.as_str()));
                    h_flex()
                        .id(id.clone())
                        .debug_selector(move || id.to_string())
                        .h(px(24.))
                        .px(px(10.))
                        .rounded(px(5.))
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
                            12.,
                            if active { 500 } else { 400 },
                            if active {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            },
                            label,
                        ))
                        .when(!disabled, |el| {
                            el.on_click(move |_, window, cx| on_pick(mode, window, cx))
                        })
                }),
        )
}

impl Render for Tools {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "tools-settings-page".into());

        let Some(saved) = &self.saved else {
            let msg = if self.pending == Pending::Read {
                "Loading tool settings…"
            } else {
                self.error
                    .unwrap_or("Tool settings show once Armageddon is running.")
            };
            return root.child(
                v_flex()
                    .w_full()
                    .max_w(px(super::COLUMN_WIDTH + 64.))
                    .px(px(32.))
                    .mx_auto()
                    .pt(px(16.))
                    .child(text(12., 400, cx.theme().muted_foreground, msg)),
            );
        };

        let disabled = self.pending != Pending::Idle || !can(Capability::Decide, cx);
        let dirty = self.dirty();
        let states = States::current(cx);
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;

        let mut builtins_group = group(cx);
        for (ix, &tool) in ConfigurableTool::ALL.iter().enumerate() {
            let (name, desc) = builtin_meta(tool);
            let mode = self.draft.builtin_mode(tool);
            let entity = cx.entity().downgrade();
            let control = mode_segment(
                &format!("tools-builtin-{}", tool.as_str()),
                mode,
                disabled,
                move |next, _, cx| {
                    let _ = entity.update(cx, |this, cx| this.set_builtin(tool, next, cx));
                },
                cx,
            );
            builtins_group = builtins_group.child(
                group_row(ix == 0, cx)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(text(13., 500, fg, name))
                            .child(text(12., 400, muted, desc)),
                    )
                    .child(control),
            );
        }

        let mcp_rows = merged_mcp_rows(&saved.discovered_mcps, &saved.policy, &self.draft);
        let mcp_group = if mcp_rows.is_empty() {
            let empty_msg = if saved.claude_config_found {
                "No user-level MCP servers configured in ~/.claude.json."
            } else {
                "No ~/.claude.json found on this machine."
            };
            group(cx).child(group_row(true, cx).child(text(12., 400, muted, empty_msg)))
        } else {
            let mut g = group(cx);
            for (ix, (server, info)) in mcp_rows.into_iter().enumerate() {
                let mode = self.draft.mcp_mode(&server);
                let subtitle = mcp_subtitle(info);
                let display_name = crate::agents::words::visible(&server);
                let entity = cx.entity().downgrade();
                let server_for_cb = server.clone();
                let control = mode_segment(
                    &format!("tools-mcp-{ix}"),
                    mode,
                    disabled,
                    move |next, _, cx| {
                        let srv = server_for_cb.clone();
                        let _ = entity.update(cx, |this, cx| this.set_mcp(srv, next, cx));
                    },
                    cx,
                );
                g = g.child(
                    group_row(ix == 0, cx)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(text(13., 500, fg, display_name).mono().truncate())
                                .child(text(12., 400, muted, subtitle).truncate()),
                        )
                        .child(control),
                );
            }
            g
        };

        let refresh_state = if matches!(self.pending, Pending::Read | Pending::Refresh) {
            ButtonState::Busy
        } else if self.pending == Pending::Idle && can(Capability::Read, cx) {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };

        let save_state = if self.pending == Pending::Save {
            ButtonState::Busy
        } else if !disabled && !self.conflict && dirty {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };

        let content = v_flex()
            .w_full()
            .max_w(px(super::COLUMN_WIDTH + 64.))
            .px(px(32.))
            .mx_auto()
            .pt(px(12.))
            .pb(px(56.))
            .gap(px(28.))
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(text(15., 600, fg, "Built-in tools"))
                    .child(text(
                        13.,
                        400,
                        muted,
                        "Read, Grep, and Glob are always available. Choose defaults for Leads and subagents; override per workstream from its header.",
                    ))
                    .child(builtins_group),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap(px(12.))
                            .child(text(15., 600, fg, "Claude Code MCP servers"))
                            .child(
                                ui::button(
                                    "tools-refresh",
                                    "Refresh",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Small,
                                    refresh_state,
                                    cx,
                                )
                                .debug_selector(|| "tools-refresh".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh(window, cx);
                                })),
                            ),
                    )
                    .child(text(
                        13.,
                        400,
                        muted,
                        "User-level servers from ~/.claude.json. Credentials stay local and are never sent to the app.",
                    ))
                    .child(mcp_group),
            )
            .when(self.conflict, |el| {
                el.child(
                    h_flex()
                        .gap(px(12.))
                        .items_center()
                        .child(text(
                            12.,
                            400,
                            states.failed.foreground.0,
                            "Settings changed elsewhere. Reload to continue.",
                        ))
                        .child(
                            ui::button(
                                "tools-reload",
                                "Reload",
                                ButtonKind::Secondary,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.conflict = false;
                                this.load(Pending::Read, window, cx);
                            })),
                        ),
                )
            })
            .when_some(self.error, |el, msg| {
                el.child(text(12., 400, states.failed.foreground.0, msg))
            })
            .child(
                h_flex().justify_end().child(
                    ui::button(
                        "tools-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        save_state,
                        cx,
                    )
                    .debug_selector(|| "tools-save".into())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            );

        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("tools-settings-scroll")
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(content),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::local_api::tools::{BuiltinToolSetting, McpServerSetting};

    #[test]
    fn merged_mcp_rows_combines_discovered_and_stale_sorted() {
        let discovered = vec![
            DiscoveredMcpServer {
                name: "linear".into(),
                transport: McpTransport::Http,
                summary: "https://mcp.linear.app".into(),
            },
            DiscoveredMcpServer {
                name: "github".into(),
                transport: McpTransport::Stdio,
                summary: "mcp-github".into(),
            },
        ];
        let saved = ToolPolicy {
            builtins: Vec::new(),
            mcps: vec![McpServerSetting {
                server: "stale-srv".into(),
                mode: ToolMode::Ask,
            }],
        };
        let draft = ToolPolicy::default();
        let rows = merged_mcp_rows(&discovered, &saved, &draft);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, "github");
        assert_eq!(mcp_subtitle(rows[0].1), "stdio · mcp-github");
        assert_eq!(rows[1].0, "linear");
        assert_eq!(mcp_subtitle(rows[1].1), "http · https://mcp.linear.app");
        assert_eq!(rows[2].0, "stale-srv");
        assert_eq!(mcp_subtitle(rows[2].1), "Not in ~/.claude.json");
    }

    #[gpui::test]
    async fn tools_page_loads_edits_and_saves_to_daemon(cx: &mut gpui::TestAppContext) {
        use crate::api::fake::FakeDaemon;
        use crate::settings_window::{
            Page,
            tests::{click, live, rooted, until},
        };

        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted(Page::Tools, cx);
        let page = view.read_with(cx, |v, _| v.tools.clone()).unwrap();
        until(&page, cx, |p| p.saved.is_some() || p.error.is_some()).await;

        cx.simulate_resize(gpui::size(px(1440.), px(1200.)));
        cx.run_until_parked();

        // Click Bash -> Allow, verify draft becomes dirty without writing yet.
        click(cx, "tools-builtin-bash-allow");
        page.read_with(cx, |p, _| {
            assert_eq!(
                p.draft.builtin_mode(ConfigurableTool::Bash),
                ToolMode::Allow
            );
            assert!(p.dirty());
        });
        assert!(
            !fake
                .received()
                .iter()
                .any(|r| r.method == "tools.settings_put")
        );

        // Click Save and verify tools.settings_put is sent with the expected policy.
        click(cx, "tools-save");
        assert!(fake.wait(|rs| rs.iter().any(|r| r.method == "tools.settings_put")));
        let put_req = fake
            .received()
            .into_iter()
            .find(|r| r.method == "tools.settings_put")
            .unwrap();
        let put: PutToolSettings = serde_json::from_value(put_req.params).unwrap();
        assert_eq!(
            put.policy.builtins,
            vec![
                BuiltinToolSetting {
                    tool: ConfigurableTool::Bash,
                    mode: ToolMode::Allow,
                },
                BuiltinToolSetting {
                    tool: ConfigurableTool::WebSearch,
                    mode: ToolMode::Allow,
                },
            ]
        );
    }
}
